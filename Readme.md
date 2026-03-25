# Maestro

**Maestro** is a **local-first LLM control plane**: a small daemon that sits in front of inference backends (Ollama first) and makes local inference feel **cloud-like**—safe, explainable, observable, and stable under real laptop constraints.

Maestro does **not** replace inference runtimes. It controls them.

**Core outcomes:**
- Your machine stays responsive under load (no “swap death”)
- Streaming feels smooth (fast TTFT, stable output)
- Cancelling a request actually cancels the work
- You can explain *why* Maestro behaved a certain way
- You can swap engines without rewriting the control plane

---

## Why Maestro exists

Local LLM usage is exploding, but local inference is fragile:

- One accidental long prompt + large output can push a laptop into swap and make everything unusable.
- Concurrency is chaotic: two generations at once can freeze the system.
- “Cancel” often only cancels the client, not the compute.
- Debugging performance issues is guesswork (no traces, no pressure signal, no reason codes).
- Each runtime has different streaming formats and failure behavior.

Cloud serving stacks solve this with control planes (schedulers, quotas, observability).  
Maestro brings those fundamentals to **everyday machines**.

---

## What Maestro is (and isn’t)

### ✅ Maestro is
A **control plane** for local LLM inference that provides:

- **Stable API** for apps/tools (OpenAI-ish streaming endpoints)
- **LLM-aware planning** (token budgets, complexity heuristics, safe mode)
- **Backpressure** (bounded concurrency + bounded queue)
- **Cancellation semantics** (disconnect → stop work, free resources)
- **Explainability** (reason codes + request traces)
- **Observability** (metrics + status snapshots)
- **Evaluation harness** (prove smoothness with tests: TTFT, cancels, overload)

### ❌ Maestro is not
Maestro does **not**:
- Implement inference kernels (attention, KV cache, CUDA kernels)
- Replace runtimes like Ollama / llama.cpp / vLLM / TensorRT-LLM
- Train or fine-tune models
- Dictate model formats (GGUF / safetensors) or quantization details (engine territory)
- Aim to be a multi-GPU distributed serving platform (v1)

---

## The boundary (simple rule)

**Engines produce tokens. Maestro decides when, how many, and under what conditions token generation is allowed.**

- Engine = “run the model”
- Maestro = “protect the machine, schedule work, normalize streams, explain decisions”

---

## LLM-aware orchestration (Maestro’s “brain”)

Maestro is engine-agnostic, but **LLM-aware**. It uses LLM-shaped signals to make decisions:

- **Token-aware budgeting**
  - estimate prompt size (tokens/chars)
  - clamp output caps (`max_new_tokens`) safely
  - handle truncation intentionally with reason codes

- **Complexity-aware routing (policy)**
  - choose a “plan” based on prompt shape (chat vs code vs long context)
  - tighten caps under pressure
  - optionally select between small vs large default models

- **Fallback planning**
  - bounded retries when the engine fails
  - optional fallback to a safer plan (smaller output, stricter caps)

- **Normalized streaming**
  - different engines stream differently; Maestro presents one consistent stream model

- **LLM observability**
  - TTFT (time-to-first-token) estimate
  - tokens/sec estimate
  - cancel success
  - truncation / safe-mode activations
  - fallback counts

Maestro does not do kernels—it does the control logic *around* kernels.

---

## Features

### Streaming API
- token/chunk streaming responses
- OpenAI-ish endpoint naming (adapted for local)

### Cancellation that matters
- client disconnect triggers cancellation
- cancellation recorded in trace (soft vs hard cancel capabilities per engine)

### Backpressure + bounded queue
- concurrency capped by a semaphore
- queue bounded; overload returns **429**, not machine meltdown

### Safe Mode (resource-aware)
- reads a local resource snapshot (macOS-first)
- under rising swap / low memory, Maestro tightens caps and concurrency

### Explainability
- `x-maestro-trace-id`
- `x-maestro-mode`: `normal | safe`
- `x-maestro-reasons`: reason codes like `SWAP_RISING,MEM_LOW,CAP_CLAMPED`
- `GET /trace/{id}` shows snapshot → plan → outcome

### Observability
- `/status`: resource snapshot + pressure signal + queue state
- `/metrics`: Prometheus counters/gauges/histograms

### Evaluation harness
- prompt suites + load scripts
- burst tests, cancellation tests, safe-mode tests
- compare behavior across engines

---

## Project layout

```
/maestro
├── Cargo.toml
├── Readme.md
├── maestro.toml                  # local config (usually gitignored)
├── configs/
│   └── maestro.example.toml      # checked-in template
├── crates/
│   ├── maestro-core/             # config, planning primitives, shared types
│   ├── maestrod/                 # daemon (Axum server, scheduler, policies)
│   ├── maestroctl/               # CLI (validate, trace, status, etc.)
│   └── maestro-engine-ollama/     # adapter (optional crate if you split it)
├── docs/                         # design notes, ADRs, diagrams
├── eval/                         # prompt suites + results
└── scripts/                      # smoke tests, load tests
```

---

## Quickstart (macOS)

### 1) Install prerequisites

**Xcode command line tools**
```bash
xcode-select --install
```

**Rust**
```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
rustup update
```

### 2) Install and run Ollama (engine)

```bash
ollama --version
curl http://127.0.0.1:11434/api/tags
ollama pull llama3.2:3b
```

### 3) Configure Maestro

```bash
cp configs/maestro.example.toml maestro.toml
```

### 4) Validate config

```bash
cargo run -p maestroctl -- validate --config maestro.toml
```

### 5) Run the daemon

```bash
cargo run -p maestrod -- --config maestro.toml
```

### 6) Sanity check endpoints

```bash
curl http://127.0.0.1:8080/health
curl http://127.0.0.1:8080/version
curl http://127.0.0.1:8080/status
curl http://127.0.0.1:8080/metrics
```

### 7) Make a streaming request

```bash
curl -N http://127.0.0.1:8080/v1/chat/completions \
  -H 'content-type: application/json' \
  -d '{"prompt":"Write 3 bullet points about local LLMs.","max_new_tokens":128}'
```

### 8) Test cancellation

Run the request again and hit `Ctrl+C` mid-stream.
Expected:

* stream stops quickly
* cancellation is recorded (trace + metric)

---

## Configuration

Maestro uses a TOML config.

### Minimal example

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

### Validation rules (v1)

* port must be 1–65535
* engine.kind must be supported
* engine.base_url and engine.model must be non-empty
* max tokens/limits must be positive
* default max cannot exceed hard max
* max_active_streams must be >= 1
* max_queue must be >= 0 (or >=1 depending on policy)

---

## HTTP API

### Endpoints

* `GET /health`
* `GET /version`
* `GET /status` — resource snapshot + pressure signal + queue state
* `GET /metrics` — Prometheus metrics
* `POST /v1/chat/completions` — streaming inference
* `GET /trace/{id}` — request trace

### Response headers (explainability)

* `x-maestro-trace-id`: trace id for debugging
* `x-maestro-mode`: `normal | safe`
* `x-maestro-reasons`: comma-separated reason codes

---

## Reason codes (examples)

Reason codes are stable, searchable labels explaining decisions:

* `MEM_LOW`
* `SWAP_RISING`
* `CAP_CLAMPED`
* `QUEUE_FULL`
* `ENGINE_UNAVAILABLE`
* `ENGINE_NO_HARD_CANCEL`
* `FALLBACK_ATTEMPTED`

---

## Metrics (examples)

Typical metrics (names may evolve):

* `requests_total`
* `requests_inflight`
* `queue_depth`
* `cancellations_total`
* `fallback_total`
* `engine_errors_total{code="..."}`
* `ttft_ms_bucket` (rough estimate)
* `tokens_out_total` (optional)

---

## Development workflow

### Quick commands

We provide a `Makefile` with common development tasks:

```bash
# Run all checks (format, clippy, tests)
make all

# Format code
make fmt

# Run clippy with warnings as errors
make clippy

# Run tests
make test

# Build all crates
make build

# Pre-commit checks (format + clippy + tests)
make pre-commit

# Full CI check (includes format verification and unwrap checking)
make ci
```

### Code standards

**See [BEST_PRACTICES.md](BEST_PRACTICES.md)** for detailed coding standards including:

- **Unwrap discipline**: No `.unwrap()` in production code (use `.expect()` with messages or `?`)
- **Error handling**: `thiserror` for libraries, `anyhow` for applications
- **Clippy compliance**: Code must pass `cargo clippy -- -D warnings`
- **Zero-cost abstractions**: Prefer iterators and closures over manual loops
- **No unsafe code** (currently zero unsafe blocks in codebase)

### Manual commands

```bash
# Build
cargo build

# Test
cargo test

# Format & lint
cargo fmt
cargo clippy -- -D warnings

# Check for unwraps in production code
make check-unwraps
```

---

## Roadmap (incremental)

**Milestone A (first demo)**

* config validate + daemon boot
* fake streaming endpoint + cancellation
* bounded queue + 429 overload
* `/status` + `/metrics`
* traces + reason codes

**Milestone B (engine integration)**

* Ollama adapter with real streaming
* failure handling when engine is down
* basic evaluation harness

**Milestone C (LLM-aware planner)**

* safe mode thresholds wired to policies
* prompt complexity heuristics
* plan explainability via headers + trace

**Milestone D (engine-agnostic proof)**

* add a second adapter (llama.cpp server or vLLM OpenAI server)
* ensure planner/scheduler unchanged

---

## Contributing

Contributions welcome:

* engine adapters
* better cancellation integration
* improved resource monitors (Linux/Windows)
* better eval harness + dashboards
* docs and demos

Expectations:

* keep APIs stable
* add tests for behavior
* document engine differences in traces/ADRs

---

## License

Licensed under either of

* Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
* MIT license ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.

