<p align="center">
  <strong>Maestro</strong><br>
  The control plane for local LLM inference.
</p>

<p align="center">
  <a href="https://github.com/fogha/maestro/actions"><img src="https://img.shields.io/github/actions/workflow/status/fogha/maestro/ci.yml?branch=develop&style=flat-square&label=CI" alt="CI"></a>
  <a href="https://github.com/fogha/maestro"><img src="https://img.shields.io/badge/license-MIT%2FApache--2.0-blue?style=flat-square" alt="License"></a>
  <a href="https://github.com/fogha/maestro"><img src="https://img.shields.io/badge/platform-macOS%20%7C%20Linux-lightgrey?style=flat-square" alt="Platform"></a>
</p>

<p align="center">
  Inference engines (Ollama, llama.cpp, embedded GGUF) handle tokens.<br>
  Maestro handles <strong>everything else</strong>: scheduling, priority, backpressure, cancellation,<br>
  resource protection, and observability — for any engine, any model, any workload.
</p>

```
Your app ──HTTP──▶  Maestro           ──▶  Ollama / llama.cpp / native
                    ├ schedule              (inference engine — unchanged)
                    ├ prioritise
                    ├ protect memory
                    ├ cancel cleanly
                    └ observe & trace
```

---

### Quick links

[Why Maestro?](#why) · [Quickstart](#quickstart) · [Drop-in usage](#using-maestro-as-a-drop-in) · [CLI & TUI](#maestroctl) · [HTTP API](#http-api) · [Auto-routing](#auto-routing) · [Configuration](#configuration) · [How it works](#how-maestro-works) · [Metrics](#metrics) · [Contributing](#contributing)

---

## Why

A control plane is the layer in a system that makes decisions — about routing, scheduling, admission, and health — so the components it governs don't have to. Cloud providers have had one for LLM inference from day one.

Local inference doesn't. The result is fragile in ways that are invisible until they hurt:

| Gap | What happens without a control plane |
|---|---|
| **No admission control** | Any request hits the GPU immediately — two simultaneous prompts fight for memory and crash |
| **No resource awareness** | One long generation pushes the machine into swap; everything freezes for minutes |
| **No real cancellation** | Closing your UI drops the HTTP connection, but the GPU keeps churning the full generation |
| **No scheduling** | All requests are equal; a 50-token ping waits behind an hour-long batch job |
| **No observability** | A response is slow and you have no idea why — cold start? pressure? queue? engine crash? |
| **No engine abstraction** | Switching from Ollama to llama.cpp means rewriting every client |

**Maestro is that control plane — for your laptop.**

Running multiple models, multi-agent pipelines, and priority routing are natural consequences of having one. But a single app hitting a single model also benefits: cleaner cancellation, memory safety, and a trace for every request.

---

## What you get

| Capability | Details |
|---|---|
| **OpenAI-compatible API** | `/v1/chat/completions`, `/v1/models` — works with any OpenAI SDK or tool |
| **Smart auto-routing** | Send `"model":"auto"` — Maestro picks the best model based on what's hot, system pressure, and load |
| **Machine protection** | Real-time memory/swap/GPU monitoring, safe mode under pressure, automatic token clamping |
| **Scheduling** | Priority queue (critical / high / normal), bounded concurrency, backpressure (429s) |
| **Model lifecycle** | Hot/warm/cold tracking, LRU eviction, idle timeout, VRAM budgeting, cold-start detection |
| **Explainability** | Every response carries `x-maestro-*` headers telling you exactly what Maestro decided and why |
| **Observability** | Prometheus metrics, per-request traces, TTFT histograms |
| **Engine abstraction** | One API, multiple backends — swap Ollama ↔ llama.cpp without changing client code |
| **Terminal UI** | Full dashboard + chat — monitor pressure, manage models, talk to LLMs from one terminal |

---

## Quickstart

**Prerequisites:** [Rust toolchain](https://rustup.rs) and [Ollama](https://ollama.com) running locally.

### 1. Pull a model

```bash
ollama pull llama3.2:3b
```

### 2. Build and start Maestro

```bash
git clone https://github.com/fogha/maestro.git
cd maestro
cargo build --release
cp configs/maestro.example.toml maestro.toml
./target/release/maestrod --config maestro.toml
```

### 3. Try it

```bash
# List models
curl -s http://127.0.0.1:8080/v1/models | python3 -m json.tool

# Chat
curl -N http://127.0.0.1:8080/v1/chat/completions \
  -H 'Content-Type: application/json' \
  -d '{"model":"llama3.2:3b","messages":[{"role":"user","content":"Hello!"}],"max_tokens":100}'

# Let Maestro pick the best model
curl -N http://127.0.0.1:8080/v1/chat/completions \
  -H 'Content-Type: application/json' \
  -d '{"model":"auto","messages":[{"role":"user","content":"Hello!"}],"max_tokens":100}'

# Check system status
curl -s http://127.0.0.1:8080/status | python3 -m json.tool
```

### 4. Install globally (optional)

```bash
make install
# Installs maestrod and maestroctl to ~/.cargo/bin
```

---

## Using Maestro as a drop-in

Maestro speaks the OpenAI API. Point any compatible tool at `http://127.0.0.1:8080/v1` and it works.

<details>
<summary><strong>Python (openai SDK)</strong></summary>

```python
from openai import OpenAI

client = OpenAI(
    base_url="http://127.0.0.1:8080/v1",
    api_key="unused",
)

# Auto-routing — let Maestro choose
stream = client.chat.completions.create(
    model="auto",
    messages=[{"role": "user", "content": "Hello!"}],
    stream=True,
)
for chunk in stream:
    if chunk.choices[0].delta.content:
        print(chunk.choices[0].delta.content, end="")
```

</details>

<details>
<summary><strong>curl</strong></summary>

```bash
curl -N http://127.0.0.1:8080/v1/chat/completions \
  -H 'Content-Type: application/json' \
  -d '{"model":"auto","messages":[{"role":"user","content":"Hello!"}],"max_tokens":128}'
```

</details>

<details>
<summary><strong>Continue (VS Code)</strong></summary>

```json
{
  "models": [{
    "provider": "openai",
    "title": "Maestro",
    "model": "auto",
    "apiBase": "http://127.0.0.1:8080/v1",
    "apiKey": "unused"
  }]
}
```

</details>

<details>
<summary><strong>Open WebUI</strong></summary>

Set the OpenAI API base URL to `http://127.0.0.1:8080/v1` in Settings → Connections. The `/v1/models` endpoint populates the model picker automatically.

</details>

<details>
<summary><strong>Any OpenAI-compatible tool</strong></summary>

```bash
export OPENAI_API_BASE=http://127.0.0.1:8080/v1
export OPENAI_API_KEY=unused
```

</details>

---

## maestroctl

CLI for inspecting and controlling a running Maestro daemon.

```bash
maestroctl health                          # liveness check
maestroctl status                          # full system snapshot
maestroctl models                          # list available models
maestroctl metrics                         # Prometheus metrics dump
maestroctl trace <trace-id>                # inspect a request trace
maestroctl validate --config maestro.toml  # validate config without starting
maestroctl tui                             # interactive terminal dashboard
```

**Model management:**

```bash
maestroctl pull   llama3.2:3b              # download from registry
maestroctl load   llama3.2:3b              # warm into engine memory
maestroctl unload llama3.2:3b              # evict from memory
maestroctl delete llama3.2:3b              # remove from engine entirely
```

**Remote daemon:**

```bash
maestroctl --url http://192.168.1.10:8080 status
MAESTRO_URL=http://192.168.1.10:8080 maestroctl status
```

### Terminal dashboard (`maestroctl tui`)

A full terminal interface for monitoring and interacting with Maestro.

**Layout:**

```
┌─────────────────────────────────────────────────────────────────┐
│  MAESTRO  │ healthy │ pressure: green │ mem: 6200/16384MB │ ... │
├──────────────┬──────────────────────────────────────────────────┤
│  Models      │  Chat                                           │
│              │                                                  │
│  ▸ auto      │  you: What is Rust?                             │
│    (smart)   │                                                  │
│              │  llama3.2:3b: Rust is a systems programming     │
│  llama3.2:3b │  language focused on safety and performance...  │
│    hot 2048MB│                                                  │
│              │  ── trc_abc │ mode=normal │ ttft=142ms │ hot ── │
│  qwen2.5:3b  │                                                  │
│    cold      │                                                  │
├──────────────┤                                                  │
│  Scheduler   │                                                  │
│  Active: 0/1 │                                                  │
│  Queued: 0/16│                                                  │
├──────────────┴──────────────────────────────────────────────────┤
│  [auto] ▸ _                                                     │
├─────────────────────────────────────────────────────────────────┤
│  Tab model  Enter send  ^P pull  ^L load  ^U unload  ^C quit   │
└─────────────────────────────────────────────────────────────────┘
```

**Key features:**

- **Per-model chat history** — each model (including "auto") has its own conversation. Switching models with Tab preserves and restores each chat.
- **Auto-routing** — defaults to "auto" mode. Maestro picks the best model and the assistant label shows which one actually responded.
- **Live monitoring** — pressure, memory, swap, GPU, scheduler depth refresh every 3 seconds.
- **In-line model management** — pull, load, and unload models without leaving the TUI.

**Keybindings:**

| Key | Action |
|---|---|
| `Tab` | Cycle models: **auto** → model1 → model2 → ... → auto |
| `Enter` | Send message |
| `Ctrl+P` | Pull a new model (enters name prompt) |
| `Ctrl+L` | Load selected model into memory |
| `Ctrl+U` | Unload selected model from memory |
| `Esc` | Cancel stream / exit pull prompt |
| `Ctrl+C` | Quit |

---

## HTTP API

| Endpoint | Method | Description |
|---|---|---|
| `/health` | GET | Liveness probe (`{"status":"ok"}`) |
| `/version` | GET | Daemon version |
| `/status` | GET | Full system snapshot — engines, models, pressure, scheduler |
| `/metrics` | GET | Prometheus exposition format |
| `/v1/models` | GET | Available models (OpenAI-compatible list) |
| `/v1/models` | DELETE | Remove a model from the engine |
| `/v1/models/pull` | POST | Download a model (SSE progress stream) |
| `/v1/models/load` | POST | Load a model into engine memory |
| `/v1/models/unload` | POST | Evict a model from engine memory |
| `/v1/chat/completions` | POST | Streaming chat completions (OpenAI-compatible) |
| `/trace/{id}` | GET | Fetch a request trace by ID |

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

### Auto-routing

Set `"model": "auto"` (or omit the model field) and Maestro selects the best available model:

| Signal | Effect |
|---|---|
| **Residency** | Hot models strongly preferred (no cold-start penalty) |
| **Active load** | Models with fewer in-flight requests chosen first |
| **Size under pressure** | Smaller models favored when memory is tight |
| **State** | Warming > cooling > cold |

The `x-maestro-model` response header tells you which model was selected.

### Response headers

Every response includes explainability headers:

| Header | Example | What it tells you |
|---|---|---|
| `x-maestro-trace-id` | `trc_abc123` | Unique ID for `/trace/{id}` lookup |
| `x-maestro-model` | `llama3.2:3b` | Which model served this request |
| `x-maestro-mode` | `normal` / `safe` | Whether safe mode was active |
| `x-maestro-reasons` | `MEM_LOW,CAP_CLAMPED` | Why specific decisions were made |
| `x-maestro-priority` | `high` | Request priority tier |
| `x-maestro-model-state` | `hot` / `cold_start` | Whether the model was already loaded |
| `x-first-chunk-ms` | `342` | Time to first token (ms) |

---

## Configuration

Copy the example config and edit to taste:

```bash
cp configs/maestro.example.toml maestro.toml
```

See [`configs/maestro.example.toml`](configs/maestro.example.toml) for the fully annotated reference. Key sections:

<details>
<summary><strong>Minimal config</strong></summary>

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

</details>

<details>
<summary><strong>Multi-engine routing</strong></summary>

Route specific models to different backends:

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

</details>

<details>
<summary><strong>Model residency</strong></summary>

```toml
[residency]
max_resident_models = 3
max_resident_mb = 8192
idle_timeout_secs = 300
```

</details>

<details>
<summary><strong>Resource thresholds</strong></summary>

```toml
[resource]
yellow_mem_available_mb = 2000
red_mem_available_mb = 500

[planner]
safe_mode_mem_available_mb = 1500
safe_mode_token_clamp_factor = 0.5
```

</details>

---

## How Maestro works

### Request lifecycle

```
Request ──▸ Validate ──▸ Resolve model ──▸ Classify priority ──▸ Admit
                              │
                        (auto-route?)
                              │
     ┌────────────────────────┘
     ▼
   Plan ──▸ Check residency ──▸ Dispatch to engine ──▸ Stream SSE ──▸ Record trace
     │           │
  (safe mode?)  (cold start? → eager load)
```

1. **Validate** — message format, prompt size, token limits
2. **Resolve model** — if `"auto"`, score all models by residency, load, and pressure
3. **Classify priority** — from `X-Maestro-Priority` header or auto-classified by prompt length
4. **Admit** — acquire semaphore slot or enqueue in priority queue (429 if full)
5. **Plan** — read pressure snapshot, decide mode (normal/safe), clamp tokens if needed
6. **Check residency** — hot → proceed; cold → evict LRU if needed, then eager-load
7. **Dispatch** — route to engine via registry, open streaming connection
8. **Stream** — SSE tokens flow back with cancellation support
9. **Record** — trace saved with timings, token count, reason codes, outcome

### Pressure levels

| Level | Trigger | Behavior |
|---|---|---|
| **Green** | Memory available, swap stable | Normal operation |
| **Yellow** | Memory below threshold or swap rising | Close monitoring, warnings |
| **Red** | Critical memory shortage | Safe mode: clamp tokens, reject heavy requests |

Pressure is sampled every 5 seconds using platform-native APIs (macOS Mach/Metal, Linux `/proc` + PSI). Hysteresis prevents flapping — escalation is instant, de-escalation requires consecutive stable samples.

### Reason codes

Labels attached to responses explaining decisions:

| Code | Meaning |
|---|---|
| `MEM_LOW` | Memory below threshold |
| `SWAP_RISING` | Swap usage increasing |
| `CAP_CLAMPED` | Token cap reduced by safe mode |
| `QUEUE_FULL` | Request queue at capacity |
| `ENGINE_UNAVAILABLE` | Engine process unreachable |
| `ENGINE_NO_HARD_CANCEL` | Engine lacks cooperative cancel |
| `FALLBACK_ATTEMPTED` | Retry after engine error |
| `HEAVY_REQUEST_REJECTED` | Request too heavy under current pressure |
| `MODEL_COLD_START` | Model was not loaded in memory |
| `RESIDENCY_EVICTION` | Model evicted by residency policy |

---

## Metrics

Exposed at `/metrics` in Prometheus format. Scrape with Prometheus/Grafana or read with `maestroctl metrics`.

| Metric | Type | Description |
|---|---|---|
| `maestro_requests_total` | counter | Requests by result (`ok`, `rejected`, `attempted`) |
| `maestro_requests_inflight` | gauge | Currently active streams |
| `maestro_queue_depth` | gauge | Requests in priority queue |
| `maestro_ttft_ms` | histogram | Time to first token |
| `maestro_stream_duration_ms` | histogram | Total stream duration |
| `maestro_request_overhead_ms` | histogram | Maestro overhead before engine call |
| `maestro_tokens_out_total` | counter | Total tokens generated |
| `maestro_model_cold_starts_total` | counter | Cold-start model loads |
| `maestro_models_resident` | gauge | Models currently loaded |
| `maestro_safe_mode_activations_total` | counter | Safe mode activations |
| `maestro_priority_dispatches_total` | counter | Dispatches by priority tier |
| `maestro_cancellations_total` | counter | Cancellations by type |
| `maestro_fallback_total` | counter | Fallback retry attempts |
| `maestro_engine_errors_total` | counter | Engine errors by code |

---

## Supported engines

| Engine | Streaming | Cancel | Model mgmt | Parallelism |
|---|---|---|---|---|
| **Ollama** | NDJSON | Cooperative | Pull / load / unload / delete | — |
| **llama.cpp** (server) | SSE | — | — | Continuous batching |

Adding a new engine: implement the `Engine` trait in `maestro-core`. See `engine/ollama.rs` for a complete reference.

---

## Project layout

```
maestro/
├── Cargo.toml                       # workspace root
├── Makefile                         # fmt, clippy, test, build, install, bench, ci
├── configs/
│   └── maestro.example.toml         # annotated config reference
├── crates/
│   ├── maestro-core/                # shared library
│   │   ├── src/engine/              # Engine trait, Ollama, llama.cpp, fake, registry
│   │   ├── src/planner.rs           # LLM-aware execution planner
│   │   ├── src/resource.rs          # platform-native memory/swap/GPU monitor
│   │   ├── src/model_store.rs       # model residency + lifecycle
│   │   ├── src/priority.rs          # priority queue + classification
│   │   ├── src/metrics.rs           # Prometheus metrics
│   │   ├── src/trace.rs             # request traces + reason codes
│   │   └── benches/hot_path.rs      # Criterion benchmarks
│   ├── maestrod/                    # HTTP daemon (Axum)
│   └── maestroctl/                  # CLI + TUI
├── eval/run.sh                      # acceptance test harness
└── scripts/                         # demo.sh, smoke.sh
```

---

## Development

```bash
make all          # format + clippy + test
make ci           # full CI pipeline
make bench        # Criterion benchmarks
make smoke        # build release → start daemon → verify endpoints → tear down
make demo         # full demo with Ollama
make install      # install to ~/.cargo/bin
```

**Code standards** — see [BEST_PRACTICES.md](BEST_PRACTICES.md):

- No `.unwrap()` in production — `.expect()` or `?`
- `thiserror` for libraries, `anyhow` for applications
- `cargo clippy -- -D warnings` must pass
- Zero unsafe code

---

## Contributing

Contributions welcome. High-value areas:

- **Engine adapters** — vLLM, SGLang, TensorRT-LLM
- **Platform support** — Windows resource monitoring
- **Observability** — Grafana dashboard templates
- **Documentation** — guides, examples, tutorials

Before submitting:

1. Run `make ci` — must pass
2. Add tests for new behavior
3. Keep the OpenAI API contract stable

---

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your option.
