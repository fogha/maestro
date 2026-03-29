use criterion::{Criterion, black_box, criterion_group, criterion_main};
use maestro_core::{
    LimitsConfig,
    metrics::{Counter, Gauge, Histogram, LabeledCounter, Metrics},
    planner::{Planner, PlannerInput, PlannerThresholds},
    priority::{self, PriorityQueue, PriorityTier},
    resource::{PressureLevel, ResourceSnapshot},
};

fn healthy_snapshot() -> ResourceSnapshot {
    ResourceSnapshot {
        captured_at: "2026-01-01T00:00:00Z".to_string(),
        mem_available_mb: 8000,
        swap_used_mb: 0,
        swap_delta_mb: 0,
        pressure_level: PressureLevel::Green,
    }
}

fn limits() -> LimitsConfig {
    LimitsConfig {
        max_prompt_chars: 12000,
        default_max_new_tokens: 256,
        max_new_tokens_hard: 1024,
    }
}

fn bench_planner(c: &mut Criterion) {
    let planner = Planner::new(PlannerThresholds::default());
    let snapshot = healthy_snapshot();
    let lim = limits();

    c.bench_function("planner_plan_normal", |b| {
        b.iter(|| {
            planner.plan(
                black_box(&PlannerInput {
                    prompt_chars: 500,
                    requested_max_new_tokens: Some(128),
                    engine_preference: None,
                    model_state: None,
                }),
                &snapshot,
                &lim,
                "test-model",
            )
        })
    });

    let pressure_snapshot = ResourceSnapshot {
        captured_at: "2026-01-01T00:00:00Z".to_string(),
        mem_available_mb: 500,
        swap_used_mb: 2000,
        swap_delta_mb: 100,
        pressure_level: PressureLevel::Red,
    };

    c.bench_function("planner_plan_under_pressure", |b| {
        b.iter(|| {
            planner.plan(
                black_box(&PlannerInput {
                    prompt_chars: 5000,
                    requested_max_new_tokens: Some(512),
                    engine_preference: None,
                    model_state: None,
                }),
                &pressure_snapshot,
                &lim,
                "test-model",
            )
        })
    });
}

fn bench_priority_queue(c: &mut Criterion) {
    c.bench_function("priority_queue_enqueue_dispatch_100", |b| {
        b.iter(|| {
            let q = PriorityQueue::new(128);
            for i in 0..100 {
                let tier = match i % 3 {
                    0 => PriorityTier::Critical,
                    1 => PriorityTier::High,
                    _ => PriorityTier::Normal,
                };
                let _ = q.enqueue(tier);
            }
            for _ in 0..100 {
                q.dispatch_next();
            }
        })
    });

    c.bench_function("auto_classify_priority", |b| {
        b.iter(|| {
            black_box(priority::auto_classify(black_box(500)));
        })
    });
}

fn bench_metrics(c: &mut Criterion) {
    let counter = Counter::new();
    c.bench_function("counter_inc", |b| b.iter(|| counter.inc()));

    let gauge = Gauge::new();
    c.bench_function("gauge_inc_dec", |b| {
        b.iter(|| {
            gauge.inc();
            gauge.dec();
        })
    });

    let histogram = Histogram::new();
    c.bench_function("histogram_observe", |b| {
        b.iter(|| histogram.observe(black_box(42.0)))
    });

    let labeled = LabeledCounter::new("tier");
    labeled.inc("normal");
    c.bench_function("labeled_counter_inc_existing", |b| {
        b.iter(|| labeled.inc(black_box("normal")))
    });

    let metrics = Metrics::new();
    metrics.requests_total.inc("ok");
    metrics.requests_inflight.inc();
    c.bench_function("metrics_render", |b| {
        b.iter(|| {
            let s = metrics.render();
            black_box(s);
        })
    });
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(50);
    targets = bench_planner, bench_priority_queue, bench_metrics
}
criterion_main!(benches);
