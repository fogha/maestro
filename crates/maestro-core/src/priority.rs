use serde::Serialize;
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use tokio::sync::oneshot;

/// Request priority tiers, highest to lowest.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PriorityTier {
    Critical,
    High,
    #[default]
    Normal,
}

impl PriorityTier {
    fn ordinal(self) -> u8 {
        match self {
            Self::Critical => 2,
            Self::High => 1,
            Self::Normal => 0,
        }
    }

    /// Parse from the `X-Maestro-Priority` header value (case-insensitive).
    pub fn from_header(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "critical" => Some(Self::Critical),
            "high" => Some(Self::High),
            "normal" => Some(Self::Normal),
            _ => None,
        }
    }
}

impl std::fmt::Display for PriorityTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Critical => f.write_str("critical"),
            Self::High => f.write_str("high"),
            Self::Normal => f.write_str("normal"),
        }
    }
}

/// Auto-classify priority based on request shape when no explicit header is set.
pub fn auto_classify(prompt_chars: usize) -> PriorityTier {
    if prompt_chars <= 50 {
        PriorityTier::High
    } else {
        PriorityTier::Normal
    }
}

// ── Priority queue ─────────────────────────────────────────────────────

struct QueueEntry {
    priority: PriorityTier,
    sequence: u64,
    sender: oneshot::Sender<()>,
}

impl PartialEq for QueueEntry {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority && self.sequence == other.sequence
    }
}

impl Eq for QueueEntry {}

impl PartialOrd for QueueEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for QueueEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        self.priority
            .ordinal()
            .cmp(&other.priority.ordinal())
            .then_with(|| other.sequence.cmp(&self.sequence))
    }
}

/// A bounded priority queue that sits in front of the concurrency semaphore.
///
/// When all stream slots are busy, callers `enqueue` and receive a future that
/// resolves once they are next in line and a semaphore permit becomes available.
pub struct PriorityQueue {
    inner: parking_lot::Mutex<BinaryHeap<QueueEntry>>,
    sequence: AtomicU64,
    capacity: usize,
}

impl PriorityQueue {
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: parking_lot::Mutex::new(BinaryHeap::with_capacity(capacity)),
            sequence: AtomicU64::new(0),
            capacity,
        }
    }

    /// Current number of entries waiting in the queue.
    pub fn len(&self) -> usize {
        self.inner.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.lock().is_empty()
    }

    pub fn is_full(&self) -> bool {
        self.inner.lock().len() >= self.capacity
    }

    /// Insert a request into the queue. Returns a receiver that resolves when
    /// this entry reaches the front and is dispatched.
    ///
    /// Returns `None` if the queue is at capacity.
    pub fn enqueue(&self, priority: PriorityTier) -> Option<oneshot::Receiver<()>> {
        let mut heap = self.inner.lock();
        if heap.len() >= self.capacity {
            return None;
        }
        let seq = self.sequence.fetch_add(1, AtomicOrdering::Relaxed);
        let (tx, rx) = oneshot::channel();
        heap.push(QueueEntry {
            priority,
            sequence: seq,
            sender: tx,
        });
        Some(rx)
    }

    /// Pop and wake the highest-priority waiter. Call this when a semaphore
    /// permit becomes available.
    pub fn dispatch_next(&self) -> bool {
        let mut heap = self.inner.lock();
        if let Some(entry) = heap.pop() {
            let _ = entry.sender.send(());
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier_from_header() {
        assert_eq!(
            PriorityTier::from_header("critical"),
            Some(PriorityTier::Critical)
        );
        assert_eq!(PriorityTier::from_header("HIGH"), Some(PriorityTier::High));
        assert_eq!(
            PriorityTier::from_header(" Normal "),
            Some(PriorityTier::Normal)
        );
        assert_eq!(PriorityTier::from_header("unknown"), None);
    }

    #[test]
    fn auto_classify_short_is_high() {
        assert_eq!(auto_classify(10), PriorityTier::High);
        assert_eq!(auto_classify(50), PriorityTier::High);
    }

    #[test]
    fn auto_classify_long_is_normal() {
        assert_eq!(auto_classify(51), PriorityTier::Normal);
        assert_eq!(auto_classify(5000), PriorityTier::Normal);
    }

    #[test]
    fn queue_capacity_enforced() {
        let q = PriorityQueue::new(2);
        assert!(q.enqueue(PriorityTier::Normal).is_some());
        assert!(q.enqueue(PriorityTier::Normal).is_some());
        assert!(q.enqueue(PriorityTier::Normal).is_none());
    }

    #[tokio::test]
    async fn queue_dispatches_highest_priority_first() {
        let q = PriorityQueue::new(10);

        let rx_normal = q.enqueue(PriorityTier::Normal).unwrap();
        let rx_critical = q.enqueue(PriorityTier::Critical).unwrap();
        let rx_high = q.enqueue(PriorityTier::High).unwrap();

        assert!(q.dispatch_next());
        assert!(rx_critical.await.is_ok());

        assert!(q.dispatch_next());
        assert!(rx_high.await.is_ok());

        assert!(q.dispatch_next());
        assert!(rx_normal.await.is_ok());

        assert!(!q.dispatch_next());
    }

    #[tokio::test]
    async fn queue_fifo_within_same_priority() {
        let q = PriorityQueue::new(10);

        let rx1 = q.enqueue(PriorityTier::Normal).unwrap();
        let rx2 = q.enqueue(PriorityTier::Normal).unwrap();

        assert!(q.dispatch_next());
        assert!(rx1.await.is_ok());

        assert!(q.dispatch_next());
        assert!(rx2.await.is_ok());
    }

    #[test]
    fn queue_len() {
        let q = PriorityQueue::new(10);
        assert_eq!(q.len(), 0);
        q.enqueue(PriorityTier::Normal);
        assert_eq!(q.len(), 1);
        q.dispatch_next();
        assert_eq!(q.len(), 0);
    }
}
