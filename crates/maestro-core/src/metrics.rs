use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Atomic counter for monotonically increasing values.
#[derive(Debug)]
pub struct Counter {
    value: AtomicU64,
}

impl Counter {
    pub fn new() -> Self {
        Self {
            value: AtomicU64::new(0),
        }
    }

    pub fn inc(&self) {
        self.value.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_by(&self, n: u64) {
        self.value.fetch_add(n, Ordering::Relaxed);
    }

    pub fn get(&self) -> u64 {
        self.value.load(Ordering::Relaxed)
    }
}

impl Default for Counter {
    fn default() -> Self {
        Self::new()
    }
}

/// Atomic gauge for values that go up and down.
#[derive(Debug)]
pub struct Gauge {
    value: AtomicU64,
}

impl Gauge {
    pub fn new() -> Self {
        Self {
            value: AtomicU64::new(0),
        }
    }

    pub fn set(&self, v: u64) {
        self.value.store(v, Ordering::Relaxed);
    }

    pub fn inc(&self) {
        self.value.fetch_add(1, Ordering::Relaxed);
    }

    pub fn dec(&self) {
        self.value.fetch_sub(1, Ordering::Relaxed);
    }

    pub fn get(&self) -> u64 {
        self.value.load(Ordering::Relaxed)
    }
}

impl Default for Gauge {
    fn default() -> Self {
        Self::new()
    }
}

/// Fixed-bucket histogram for latency distributions.
#[derive(Debug)]
pub struct Histogram {
    buckets: Vec<(f64, AtomicU64)>,
    sum: Mutex<f64>,
    count: AtomicU64,
}

const DEFAULT_BUCKETS: &[f64] = &[
    10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1000.0, 2500.0, 5000.0, 10000.0,
];

impl Histogram {
    pub fn new() -> Self {
        Self::with_buckets(DEFAULT_BUCKETS)
    }

    pub fn with_buckets(bounds: &[f64]) -> Self {
        let buckets = bounds.iter().map(|&b| (b, AtomicU64::new(0))).collect();
        Self {
            buckets,
            sum: Mutex::new(0.0),
            count: AtomicU64::new(0),
        }
    }

    pub fn observe(&self, value: f64) {
        for (bound, count) in &self.buckets {
            if value <= *bound {
                count.fetch_add(1, Ordering::Relaxed);
            }
        }
        *self.sum.lock() += value;
        self.count.fetch_add(1, Ordering::Relaxed);
    }

    pub fn count(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }

    fn render(&self, name: &str) -> String {
        let mut out = String::new();
        for (bound, count) in &self.buckets {
            out.push_str(&format!(
                "{name}_bucket{{le=\"{bound}\"}} {}\n",
                count.load(Ordering::Relaxed)
            ));
        }
        out.push_str(&format!(
            "{name}_bucket{{le=\"+Inf\"}} {}\n",
            self.count.load(Ordering::Relaxed)
        ));
        out.push_str(&format!("{name}_sum {}\n", *self.sum.lock()));
        out.push_str(&format!(
            "{name}_count {}\n",
            self.count.load(Ordering::Relaxed)
        ));
        out
    }
}

impl Default for Histogram {
    fn default() -> Self {
        Self::new()
    }
}

/// Labeled counter family: a set of counters keyed by label values.
#[derive(Debug)]
pub struct LabeledCounter {
    label_name: String,
    counters: Mutex<HashMap<String, Arc<Counter>>>,
}

impl LabeledCounter {
    pub fn new(label_name: impl Into<String>) -> Self {
        Self {
            label_name: label_name.into(),
            counters: Mutex::new(HashMap::new()),
        }
    }

    pub fn inc(&self, label_value: &str) {
        let counters = self.counters.lock();
        if let Some(c) = counters.get(label_value) {
            c.inc();
        } else {
            drop(counters);
            let mut counters = self.counters.lock();
            let c = counters
                .entry(label_value.to_string())
                .or_insert_with(|| Arc::new(Counter::new()));
            c.inc();
        }
    }

    fn render(&self, name: &str) -> String {
        let counters = self.counters.lock();
        let mut out = String::new();
        for (label_val, counter) in counters.iter() {
            out.push_str(&format!(
                "{name}{{{}=\"{label_val}\"}} {}\n",
                self.label_name,
                counter.get()
            ));
        }
        out
    }
}

/// Central metrics registry for Maestro.
#[derive(Debug)]
pub struct Metrics {
    pub requests_total: LabeledCounter,
    pub requests_inflight: Gauge,
    pub queue_depth: Gauge,
    pub cancellations_total: LabeledCounter,
    pub fallback_total: Counter,
    pub engine_errors_total: LabeledCounter,
    pub safe_mode_activations_total: Counter,
    pub priority_dispatches_total: LabeledCounter,
    pub model_cold_starts_total: Counter,
    pub models_resident: Gauge,
    pub ttft_ms: Histogram,
    pub stream_duration_ms: Histogram,
    pub tokens_out_total: Counter,
    /// Time spent in Maestro overhead (planning + admission) before engine call.
    pub request_overhead_ms: Histogram,
}

impl Metrics {
    pub fn new() -> Self {
        Self {
            requests_total: LabeledCounter::new("result"),
            requests_inflight: Gauge::new(),
            queue_depth: Gauge::new(),
            cancellations_total: LabeledCounter::new("outcome"),
            fallback_total: Counter::new(),
            engine_errors_total: LabeledCounter::new("code"),
            safe_mode_activations_total: Counter::new(),
            priority_dispatches_total: LabeledCounter::new("tier"),
            model_cold_starts_total: Counter::new(),
            models_resident: Gauge::new(),
            ttft_ms: Histogram::new(),
            stream_duration_ms: Histogram::new(),
            tokens_out_total: Counter::new(),
            request_overhead_ms: Histogram::with_buckets(&[
                0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 25.0, 50.0,
            ]),
        }
    }

    /// Render all metrics in Prometheus exposition format.
    pub fn render(&self) -> String {
        let mut out = String::with_capacity(2048);

        out.push_str("# HELP maestro_requests_total Total requests by result.\n");
        out.push_str("# TYPE maestro_requests_total counter\n");
        out.push_str(&self.requests_total.render("maestro_requests_total"));

        out.push_str("# HELP maestro_requests_inflight Currently active streams.\n");
        out.push_str("# TYPE maestro_requests_inflight gauge\n");
        out.push_str(&format!(
            "maestro_requests_inflight {}\n",
            self.requests_inflight.get()
        ));

        out.push_str("# HELP maestro_queue_depth Current queue depth.\n");
        out.push_str("# TYPE maestro_queue_depth gauge\n");
        out.push_str(&format!("maestro_queue_depth {}\n", self.queue_depth.get()));

        out.push_str("# HELP maestro_cancellations_total Total cancellations by outcome.\n");
        out.push_str("# TYPE maestro_cancellations_total counter\n");
        out.push_str(
            &self
                .cancellations_total
                .render("maestro_cancellations_total"),
        );

        out.push_str("# HELP maestro_fallback_total Total fallback attempts.\n");
        out.push_str("# TYPE maestro_fallback_total counter\n");
        out.push_str(&format!(
            "maestro_fallback_total {}\n",
            self.fallback_total.get()
        ));

        out.push_str("# HELP maestro_engine_errors_total Engine errors by code.\n");
        out.push_str("# TYPE maestro_engine_errors_total counter\n");
        out.push_str(
            &self
                .engine_errors_total
                .render("maestro_engine_errors_total"),
        );

        out.push_str("# HELP maestro_safe_mode_activations_total Total safe mode activations.\n");
        out.push_str("# TYPE maestro_safe_mode_activations_total counter\n");
        out.push_str(&format!(
            "maestro_safe_mode_activations_total {}\n",
            self.safe_mode_activations_total.get()
        ));

        out.push_str("# HELP maestro_priority_dispatches_total Priority dispatches by tier.\n");
        out.push_str("# TYPE maestro_priority_dispatches_total counter\n");
        out.push_str(
            &self
                .priority_dispatches_total
                .render("maestro_priority_dispatches_total"),
        );

        out.push_str("# HELP maestro_model_cold_starts_total Total cold start loads.\n");
        out.push_str("# TYPE maestro_model_cold_starts_total counter\n");
        out.push_str(&format!(
            "maestro_model_cold_starts_total {}\n",
            self.model_cold_starts_total.get()
        ));

        out.push_str("# HELP maestro_models_resident Currently loaded models.\n");
        out.push_str("# TYPE maestro_models_resident gauge\n");
        out.push_str(&format!(
            "maestro_models_resident {}\n",
            self.models_resident.get()
        ));

        out.push_str("# HELP maestro_ttft_ms Time to first token in milliseconds.\n");
        out.push_str("# TYPE maestro_ttft_ms histogram\n");
        out.push_str(&self.ttft_ms.render("maestro_ttft_ms"));

        out.push_str("# HELP maestro_stream_duration_ms Total stream duration in milliseconds.\n");
        out.push_str("# TYPE maestro_stream_duration_ms histogram\n");
        out.push_str(&self.stream_duration_ms.render("maestro_stream_duration_ms"));

        out.push_str("# HELP maestro_tokens_out_total Total tokens streamed out.\n");
        out.push_str("# TYPE maestro_tokens_out_total counter\n");
        out.push_str(&format!(
            "maestro_tokens_out_total {}\n",
            self.tokens_out_total.get()
        ));

        out.push_str(
            "# HELP maestro_request_overhead_ms Maestro overhead before engine call in ms.\n",
        );
        out.push_str("# TYPE maestro_request_overhead_ms histogram\n");
        out.push_str(
            &self
                .request_overhead_ms
                .render("maestro_request_overhead_ms"),
        );

        out
    }
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_increments() {
        let c = Counter::new();
        assert_eq!(c.get(), 0);
        c.inc();
        c.inc();
        assert_eq!(c.get(), 2);
    }

    #[test]
    fn gauge_up_and_down() {
        let g = Gauge::new();
        g.inc();
        g.inc();
        g.dec();
        assert_eq!(g.get(), 1);
    }

    #[test]
    fn histogram_observe_and_count() {
        let h = Histogram::new();
        h.observe(5.0);
        h.observe(100.0);
        h.observe(5000.0);
        assert_eq!(h.count(), 3);
    }

    #[test]
    fn labeled_counter_tracks_labels() {
        let lc = LabeledCounter::new("code");
        lc.inc("ok");
        lc.inc("ok");
        lc.inc("err");
        let rendered = lc.render("test_counter");
        assert!(rendered.contains("ok"));
        assert!(rendered.contains("err"));
    }

    #[test]
    fn metrics_render_produces_exposition_format() {
        let m = Metrics::new();
        m.requests_total.inc("ok");
        m.requests_inflight.inc();
        let output = m.render();
        assert!(output.contains("maestro_requests_total"));
        assert!(output.contains("maestro_requests_inflight 1"));
    }
}
