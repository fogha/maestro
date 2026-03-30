use crate::priority::PriorityTier;
use parking_lot::RwLock;
use serde::Serialize;
use std::collections::VecDeque;

/// Reason codes attached to planner and scheduler decisions.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub enum ReasonCode {
    MemLow,
    SwapRising,
    CapClamped,
    QueueFull,
    EngineUnavailable,
    EngineNoHardCancel,
    FallbackAttempted,
    HeavyRequestRejected,
    ModelColdStart,
    ResidencyEviction,
    /// Request was a Normal-priority and the GPU was saturated or under
    /// memory pressure, so it was routed to the CPU engine instead of
    /// queuing behind higher-priority GPU work.
    CpuSpillover,
}

impl ReasonCode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::MemLow => "MEM_LOW",
            Self::SwapRising => "SWAP_RISING",
            Self::CapClamped => "CAP_CLAMPED",
            Self::QueueFull => "QUEUE_FULL",
            Self::EngineUnavailable => "ENGINE_UNAVAILABLE",
            Self::EngineNoHardCancel => "ENGINE_NO_HARD_CANCEL",
            Self::FallbackAttempted => "FALLBACK_ATTEMPTED",
            Self::HeavyRequestRejected => "HEAVY_REQUEST_REJECTED",
            Self::ModelColdStart => "MODEL_COLD_START",
            Self::ResidencyEviction => "RESIDENCY_EVICTION",
            Self::CpuSpillover => "CPU_SPILLOVER",
        }
    }
}

impl std::fmt::Display for ReasonCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Execution mode determined by the planner.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ExecutionMode {
    Normal,
    Safe,
}

impl std::fmt::Display for ExecutionMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Normal => f.write_str("normal"),
            Self::Safe => f.write_str("safe"),
        }
    }
}

/// The execution plan produced by the planner for a request.
#[derive(Debug, Clone, Serialize)]
pub struct ExecutionPlan {
    pub mode: ExecutionMode,
    pub effective_max_new_tokens: usize,
    pub selected_engine: String,
    pub fallback_allowed: bool,
    pub reason_codes: Vec<ReasonCode>,
    pub priority: PriorityTier,
}

/// Cancellation outcome recorded in a trace.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CancelOutcome {
    NotCancelled,
    SoftCancelled,
    HardCancelled,
    QueuedCancelled,
    CancelNotSupported,
}

/// Final outcome of a request.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RequestOutcome {
    Completed,
    Cancelled,
    Error,
    Rejected,
}

/// Summary of the original request (redacted: no full prompt).
#[derive(Debug, Clone, Serialize)]
pub struct RequestSummary {
    pub prompt_chars: usize,
    pub requested_max_new_tokens: Option<usize>,
    pub engine_preference: Option<String>,
}

/// Timing information for a request.
#[derive(Debug, Clone, Serialize)]
pub struct TraceTiming {
    pub queued_ms: Option<u64>,
    pub ttft_ms: Option<u64>,
    pub total_ms: u64,
}

/// A complete trace record for one request.
#[derive(Debug, Clone, Serialize)]
pub struct TraceRecord {
    pub trace_id: String,
    pub created_at: String,
    pub model_name: String,
    pub request: RequestSummary,
    pub plan: ExecutionPlan,
    pub timings: TraceTiming,
    pub cancel_outcome: CancelOutcome,
    pub outcome: RequestOutcome,
    pub tokens_generated: u64,
}

/// Bounded in-memory ring buffer for recent trace records.
pub struct TraceStore {
    capacity: usize,
    records: RwLock<VecDeque<TraceRecord>>,
}

impl TraceStore {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            records: RwLock::new(VecDeque::with_capacity(capacity)),
        }
    }

    pub fn insert(&self, record: TraceRecord) {
        let mut records = self.records.write();
        if records.len() >= self.capacity {
            records.pop_front();
        }
        records.push_back(record);
    }

    pub fn get(&self, trace_id: &str) -> Option<TraceRecord> {
        let records = self.records.read();
        records.iter().find(|r| r.trace_id == trace_id).cloned()
    }

    pub fn len(&self) -> usize {
        self.records.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.read().is_empty()
    }

    pub fn recent(&self, limit: usize) -> Vec<TraceRecord> {
        let records = self.records.read();
        records.iter().rev().take(limit).cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_trace(id: &str) -> TraceRecord {
        TraceRecord {
            trace_id: id.to_string(),
            created_at: "2026-03-23T12:00:00Z".to_string(),
            model_name: "test-model".to_string(),
            request: RequestSummary {
                prompt_chars: 42,
                requested_max_new_tokens: Some(128),
                engine_preference: None,
            },
            plan: ExecutionPlan {
                mode: ExecutionMode::Normal,
                effective_max_new_tokens: 128,
                selected_engine: "fake".to_string(),
                fallback_allowed: false,
                reason_codes: vec![],
                priority: PriorityTier::Normal,
            },
            timings: TraceTiming {
                queued_ms: None,
                ttft_ms: Some(50),
                total_ms: 200,
            },
            cancel_outcome: CancelOutcome::NotCancelled,
            outcome: RequestOutcome::Completed,
            tokens_generated: 10,
        }
    }

    #[test]
    fn insert_and_retrieve() {
        let store = TraceStore::new(10);
        store.insert(sample_trace("trc_1"));
        assert_eq!(store.len(), 1);
        let found = store.get("trc_1");
        assert!(found.is_some());
        assert_eq!(found.expect("just checked").trace_id, "trc_1");
    }

    #[test]
    fn evicts_oldest_when_full() {
        let store = TraceStore::new(3);
        store.insert(sample_trace("a"));
        store.insert(sample_trace("b"));
        store.insert(sample_trace("c"));
        store.insert(sample_trace("d"));
        assert_eq!(store.len(), 3);
        assert!(store.get("a").is_none());
        assert!(store.get("d").is_some());
    }

    #[test]
    fn recent_returns_newest_first() {
        let store = TraceStore::new(10);
        store.insert(sample_trace("a"));
        store.insert(sample_trace("b"));
        store.insert(sample_trace("c"));
        let recent = store.recent(2);
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].trace_id, "c");
        assert_eq!(recent[1].trace_id, "b");
    }

    #[test]
    fn reason_code_display() {
        assert_eq!(ReasonCode::MemLow.as_str(), "MEM_LOW");
        assert_eq!(ReasonCode::CapClamped.as_str(), "CAP_CLAMPED");
    }
}
