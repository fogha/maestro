# Maestro

**Maestro** is a local-first LLM control plane. It sits between your applications and inference engines (Ollama, llama.cpp) and makes local AI feel production-grade — safe, observable, and stable under real laptop constraints.

Maestro does **not** run models. It controls the engines that do.

```
Your app  ──HTTP──▸  Maestro  ──▸  Ollama / llama.cpp  ──▸  Model
                    (schedule,     (run inference)
                     protect,
                     observe)
```

## Why

Running LLMs locally is fragile in ways that are invisible until they hurt:

- One long generation can push your machine into swap and freeze everything.
- Two concurrent requests can compete for the same GPU/memory and crash.
- "Cancel" in your UI cancels the HTTP request but the GPU keeps working.
- There's no way to know why a response was slow (cold start? memory pressure? queue wait?).
- Switching between Ollama and llama.cpp means rewriting your client code.

Cloud LLM platforms solve all of this with control planes. Maestro brings that to your laptop.

## What you get

- **Drop-in OpenAI API** — `/v1/chat/completions` and `/v1/models`, works with any OpenAI-compatible client
- **Machine protection** — memory/swap monitoring, safe mode under pressure, automatic token clamping
- **Scheduling** — priority queue (critical/high/normal), bounded concurrency, backpressure with 429s
- **Model management** — warm/cold tracking, LRU eviction, VRAM budgeting, cold start detection
- **Explainability** — every response includes `x-maestro-*` headers explaining what Maestro did and why
- **Observability** — Prometheus metrics, request traces, time-to-first-token histograms
- **Engine abstraction** — swap between Ollama and llama.cpp without changing client code
- **Multi-engine routing** — route different models to different backends

---

## Quickstart

**Prerequisites:** [Rust toolchain](https://rustup.rs) and [Ollama](https://ollama.com) with at least one model pulled.

```bash
# Pull a model (if you haven't already)
ollama pull llama3.2:3b

# Clone, build, and start
git clone https://github.com/fogha/maestro.git
cd maestro
cargo build --release
cp configs/maestro.example.toml maestro.toml
./target/release/maestrod --config maestro.toml
```

Maestro is now running on `http://127.0.0.1:8080`. Try it:

```bash
# List available models
curl -s http://127.0.0.1:8080/v1/models | python3 -m json.tool

# Chat (streaming)
curl -N http://127.0.0.1:8080/v1/chat/completions \
  -H 'Content-Type: application/json' \
  -d '{"model":"llama3.2:3b","messages":[{"role":"user","content":"Hello!"}],"max_tokens":100}'

# See what Maestro decided and why
curl -s http://127.0.0.1:8080/status | python3 -m json.tool
```

### Install globally

```bash
make install
# Installs maestrod and maestroctl to ~/.cargo/bin
```

---

## Using Maestro as a drop-in

Maestro speaks the OpenAI API. Any tool that lets you set a custom base URL works without changes.

### Python (openai SDK)

```python
from openai import OpenAI

client = OpenAI(
    base_url="http://127.0.0.1:8080/v1",
    api_key="unused",
)

for m in client.models.list():
    print(m.id)

stream = client.chat.completions.create(
    model="llama3.2:3b",
    messages=[{"role": "user", "content": "Hello!"}],
    stream=True,
)
for chunk in stream:
    if chunk.choices[0].delta.content:
        print(chunk.choices[0].delta.content, end="")
```

### curl

```bash
curl -N http://127.0.0.1:8080/v1/chat/completions \
  -H 'Content-Type: application/json' \
  -d '{"model":"llama3.2:3b","messages":[{"role":"user","content":"Hello!"}],"max_tokens":128}'
```

### Continue (VS Code)

```json
{
  "models": [{
    "provider": "openai",
    "title": "Maestro",
    "model": "llama3.2:3b",
    "apiBase": "http://127.0.0.1:8080/v1",
    "apiKey": "unused"
  }]
}
```

### Open WebUI

Set the OpenAI API base URL to `http://127.0.0.1:8080/v1` in Settings → Connections. The `/v1/models` endpoint populates the model picker automatically.

### Any OpenAI-compatible tool

```bash
export OPENAI_API_BASE=http://127.0.0.1:8080/v1
export OPENAI_API_KEY=unused
```

---

## maestroctl

A CLI for inspecting a running Maestro daemon.

```bash
maestroctl health                          # liveness check
maestroctl status                          # engines, models, pressure, scheduler
maestroctl models                          # list available models
maestroctl metrics                         # Prometheus metrics dump
maestroctl trace <trace-id>                # fetch a request trace
maestroctl validate --config maestro.toml  # validate config without starting

# Point at a different daemon
maestroctl --url http://192.168.1.10:8080 status

# Or use an env var
MAESTRO_URL=http://192.168.1.10:8080 maestroctl status
```

---

## HTTP API

| Endpoint | Method | Description |
|---|---|---|
| `/health` | GET | Liveness probe (`{"status":"ok"}`) |
| `/version` | GET | Daemon version |
| `/status` | GET | Engines, models, pressure, scheduler snapshot |
| `/metrics` | GET | Prometheus exposition format |
| `/v1/models` | GET | Available models (OpenAI format) |
| `/v1/chat/completions` | POST | Streaming chat (OpenAI format) |
| `/trace/{id}` | GET | Request trace by ID |

### Request format

```json
{
  "model": "llama3.2:3b",
  "messages": [
    {"role": "system", "content": "You are helpful."},
    {"role": "user", "content": "Hello!"}
  ],
  "max_tokens": 256,
  "temperature": 0.7,
  "top_p": 0.9,
  "stop": ["\n\n"],
  "stream": true
}
```

### Response headers

Every streaming response includes headers explaining Maestro's decisions:

| Header | Example | Meaning |
|---|---|---|
| `x-maestro-trace-id` | `trc_abc123` | Unique ID — pass to `/trace/{id}` for full details |
| `x-maestro-mode` | `normal` / `safe` | Whether safe mode was active |
| `x-maestro-reasons` | `MEM_LOW,CAP_CLAMPED` | Why Maestro made specific decisions |
| `x-maestro-priority` | `high` | Priority tier (set via `X-Maestro-Priority` header or auto-classified) |
| `x-maestro-model-state` | `hot` / `cold_start` | Whether the model was already loaded |
| `x-first-chunk-ms` | `342` | Time to first token in milliseconds |

---

## Configuration

See [`configs/maestro.example.toml`](configs/maestro.example.toml) for a fully annotated reference.

### Minimal config

```toml
[server]
host = "127.0.0.1"
port = 8080

[engine]
kind = "ollama"
base_url = "http://127.0.0.1:11434"
model = "llama3.2:3b"

[limits]
max_prompt_chars = 12000
default_max_new_tokens = 256
max_new_tokens_hard = 1024

[scheduler]
max_active_streams = 1
max_queue = 16
```

### Multi-engine routing

```toml
[engine]
kind = "ollama"
base_url = "http://127.0.0.1:11434"
model = "llama3.2:3b"

[[engines]]
name = "llama_cpp"
kind = "llama_cpp"
base_url = "http://127.0.0.1:8081"

[[routing]]
model = "codellama:7b"
engine = "llama_cpp"
```

### Model residency

```toml
[residency]
max_resident_models = 3
max_resident_mb = 8192
idle_timeout_secs = 300
```

### Resource thresholds

```toml
[resource]
yellow_mem_available_mb = 2000
red_mem_available_mb = 500

[planner]
safe_mode_mem_available_mb = 1500
safe_mode_token_clamp_factor = 0.5
```

---

## How Maestro works

### Request lifecycle

1. **Request arrives** at `/v1/chat/completions`
2. **Validation** — check message format, prompt size, token limits
3. **Priority classification** — from header or auto-classified by prompt length
4. **Admission** — if all stream slots are busy, enqueue in priority queue (or 429 if queue full)
5. **Planning** — planner checks memory pressure, decides mode (normal/safe), clamps tokens if needed
6. **Model residency** — check if model is hot (loaded) or cold (needs loading), record cold starts
7. **Engine dispatch** — route to correct engine via registry, start streaming
8. **Streaming** — SSE tokens flow back through Maestro with cancellation support
9. **Recording** — trace record saved with timings, token counts, reason codes, outcome

### Pressure levels

| Level | Meaning | Behavior |
|---|---|---|
| **Green** | Plenty of memory | Normal operation |
| **Yellow** | Memory getting low or swap rising | Warning state, monitored closely |
| **Red** | Critical memory shortage | Safe mode: clamp tokens, reject heavy requests |

### Reason codes

Stable labels attached to responses explaining decisions:

| Code | Meaning |
|---|---|
| `MEM_LOW` | Available memory below threshold |
| `SWAP_RISING` | Swap usage increasing |
| `CAP_CLAMPED` | Token cap reduced by safe mode |
| `QUEUE_FULL` | Request queue at capacity |
| `ENGINE_UNAVAILABLE` | Engine process unreachable |
| `ENGINE_NO_HARD_CANCEL` | Engine doesn't support cooperative cancel |
| `FALLBACK_ATTEMPTED` | Retry after engine failure |
| `HEAVY_REQUEST_REJECTED` | Request too heavy under pressure |
| `MODEL_COLD_START` | Model was not resident in memory |
| `RESIDENCY_EVICTION` | Model evicted due to residency policy |

---

## Metrics

Exposed at `/metrics` in Prometheus format. Scrape with Prometheus/Grafana or read with `maestroctl metrics`.

| Metric | Type | Description |
|---|---|---|
| `maestro_requests_total` | counter | Total requests by result (`ok`, `rejected`, `attempted`) |
| `maestro_requests_inflight` | gauge | Currently active streams |
| `maestro_queue_depth` | gauge | Requests waiting in priority queue |
| `maestro_ttft_ms` | histogram | Time to first token |
| `maestro_stream_duration_ms` | histogram | Total stream duration |
| `maestro_request_overhead_ms` | histogram | Maestro's own overhead before engine call |
| `maestro_tokens_out_total` | counter | Total tokens streamed |
| `maestro_model_cold_starts_total` | counter | Cold start model loads |
| `maestro_models_resident` | gauge | Currently loaded models |
| `maestro_safe_mode_activations_total` | counter | Safe mode activations |
| `maestro_priority_dispatches_total` | counter | Dispatches by priority tier |
| `maestro_cancellations_total` | counter | Cancellations by outcome |
| `maestro_fallback_total` | counter | Fallback retry attempts |
| `maestro_engine_errors_total` | counter | Engine errors by code |

---

## Supported engines

| Engine | Capabilities |
|---|---|
| **Ollama** | Streaming, cooperative cancel, model management, loaded model reporting |
| **llama.cpp** (server mode) | SSE streaming, beneficial parallelism |

Adding a new engine means implementing the `Engine` trait in `maestro-core` — see `engine/ollama.rs` for reference.

---

## Project layout

```
maestro/
  Cargo.toml                    # workspace root
  Makefile                      # fmt, clippy, test, build, install, bench, demo, smoke, ci
  configs/
    maestro.example.toml        # annotated example config
  crates/
    maestro-core/               # shared library — config, engine trait, planning, metrics
      src/engine/
        mod.rs                  # Engine trait + stream types
        ollama.rs               # Ollama adapter (NDJSON streaming)
        llamacpp.rs             # llama.cpp adapter (SSE streaming)
        fake.rs                 # deterministic engine for tests
        registry.rs             # multi-engine routing
      src/
        planner.rs              # LLM-aware execution planner
        resource.rs             # memory/swap monitor (macOS + Linux)
        model_store.rs          # model residency + lifecycle tracking
        eviction.rs             # LRU and idle eviction
        priority.rs             # priority queue + auto-classification
        metrics.rs              # Prometheus metrics registry
        trace.rs                # request trace store + reason codes
        errors.rs               # structured error types
      benches/
        hot_path.rs             # Criterion benchmarks
    maestrod/                   # HTTP daemon (Axum)
    maestroctl/                 # CLI (health, status, models, metrics, trace, validate)
  eval/
    run.sh                      # acceptance test harness (9 scenario packs)
  scripts/
    demo.sh                     # one-command demo with Ollama
    smoke.sh                    # automated binary smoke test
```

---

## Development

```bash
make all          # format + clippy + test
make ci           # full CI (fmt check, clippy, test, unwrap check)
make bench        # Criterion benchmarks for hot paths
make smoke        # build release, start daemon, verify endpoints, tear down
make demo         # full demo with Ollama + eval harness
make install      # install maestrod + maestroctl to ~/.cargo/bin
```

### Code standards

See [BEST_PRACTICES.md](BEST_PRACTICES.md) for full coding standards. Key rules:

- No `.unwrap()` in production code — use `.expect()` or `?`
- `thiserror` for libraries, `anyhow` for applications
- `cargo clippy -- -D warnings` must pass
- Zero unsafe code

---

## Architecture

```
┌─────────────────────────────────────────────────────────┐
│                    Client / Tool                         │
│         (curl, Python, Continue, Open WebUI)             │
└────────────────────────┬────────────────────────────────┘
                         │ HTTP + SSE
┌────────────────────────▼────────────────────────────────┐
│                      maestrod                            │
│                                                          │
│  ┌────────────┐  ┌────────────┐  ┌───────────────────┐  │
│  │  Admission  │  │  Priority   │  │ Resource Monitor  │  │
│  │  (validate, │──│  Queue +    │  │ (mem, swap,       │  │
│  │   limits)   │  │  Semaphore  │  │  pressure level)  │  │
│  └──────┬─────┘  └──────┬─────┘  └─────────┬─────────┘  │
│         │               │                   │            │
│  ┌──────▼───────────────▼───────────────────▼─────────┐  │
│  │                    Planner                          │  │
│  │  (safe mode, token clamping, heavy request reject)  │  │
│  └──────────────────────┬─────────────────────────────┘  │
│                         │                                │
│  ┌──────────────────────▼─────────────────────────────┐  │
│  │                  Model Store                        │  │
│  │       (hot/cold/warming, LRU eviction, budget)      │  │
│  └──────────────────────┬─────────────────────────────┘  │
│                         │                                │
│  ┌──────────────────────▼─────────────────────────────┐  │
│  │               Engine Registry                       │  │
│  │  ┌──────────┐  ┌───────────┐  ┌──────────────────┐ │  │
│  │  │  Ollama   │  │ llama.cpp │  │  (future engines) │ │  │
│  │  └──────────┘  └───────────┘  └──────────────────┘ │  │
│  └────────────────────────────────────────────────────┘  │
│                                                          │
│  ┌────────────────────────────────────────────────────┐  │
│  │            Trace Store + Metrics                    │  │
│  │    (reason codes, timings, Prometheus counters)      │  │
│  └────────────────────────────────────────────────────┘  │
└──────────────────────────────────────────────────────────┘
```

---

## Contributing

Contributions welcome. Some high-value areas:

- Engine adapters (vLLM, SGLang, TensorRT-LLM)
- Resource monitors (Linux PSI, Windows)
- Grafana dashboard templates
- Documentation and examples

Before submitting:

- Run `make ci` — must pass
- Add tests for new behavior
- Keep the OpenAI API contract stable

---

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
