<p align="center">
  <img src="https://github.com/fogha/maestro/raw/main/docs/logo-placeholder.svg" alt="Maestro" width="200">
</p>

<h1 align="center">Maestro</h1>

<p align="center">
  The control plane for local LLM inference.
</p>

<p align="center">
  <a href="https://github.com/fogha/maestro/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/fogha/maestro/ci.yml?branch=main&style=flat-square&label=CI" alt="CI"></a>
  <a href="https://github.com/fogha/maestro/releases/latest"><img src="https://img.shields.io/github/v/release/fogha/maestro?style=flat-square&label=release" alt="Latest Release"></a>
  <a href="https://github.com/fogha/maestro"><img src="https://img.shields.io/badge/license-MIT%2FApache--2.0-blue?style=flat-square" alt="License"></a>
  <a href="https://github.com/fogha/maestro"><img src="https://img.shields.io/badge/platform-macOS%20%7C%20Linux-lightgrey?style=flat-square" alt="Platform"></a>
</p>

<p align="center">
  Inference engines handle tokens. Maestro handles <strong>everything else</strong>:<br>
  scheduling, priority, backpressure, cancellation, resource protection, and observability.
</p>

```
Your app ──▶  Maestro  ──▶  Ollama / llama.cpp / native GGUF
              ├ schedule
              ├ prioritise
              ├ protect memory
              ├ cancel cleanly
              └ observe & trace
```

## Highlights

- **OpenAI-compatible API** — `/v1/chat/completions` and `/v1/models`, streaming and non-streaming. Works with any OpenAI SDK, Continue, Open WebUI, or `curl`.
- **Smart auto-routing** — send `"model":"auto"` and Maestro picks the best loaded model based on residency, pressure, and load.
- **Machine protection** — real-time memory/swap/GPU monitoring with automatic safe mode, token clamping, and backpressure (429s).
- **Priority scheduling** — critical / high / normal tiers with bounded concurrency and a priority queue.
- **Model lifecycle** — hot/warm/cold tracking, LRU eviction, idle timeout, VRAM budgeting, cold-start detection.
- **Explainability** — every response carries `x-maestro-*` headers explaining exactly what Maestro decided and why.
- **Observability** — Prometheus metrics, per-request traces with reason codes, TTFT histograms.
- **Engine abstraction** — one API, multiple backends. Swap Ollama, llama.cpp server, or embedded GGUF without changing client code.
- **Terminal dashboard** — full TUI with live monitoring, chat, and model management.

## Install

Install the latest release for your platform:

```bash
# macOS (Apple Silicon)
curl -LO https://github.com/fogha/maestro/releases/latest/download/maestro-darwin-arm64.tar.gz
tar -xzf maestro-darwin-arm64.tar.gz && cd maestro-darwin-arm64
./install.sh

# macOS (Intel)
curl -LO https://github.com/fogha/maestro/releases/latest/download/maestro-darwin-x86_64.tar.gz

# Linux x86-64
curl -LO https://github.com/fogha/maestro/releases/latest/download/maestro-linux-x86_64.tar.gz
```

<details>
<summary>Build from source</summary>

Requires the [Rust toolchain](https://rustup.rs) and `cmake`.

```bash
# macOS
brew install cmake

# Ubuntu / Debian
sudo apt-get install -y cmake build-essential pkg-config libssl-dev
```

```bash
git clone https://github.com/fogha/maestro.git && cd maestro
cargo build --release
make install    # copies maestrod + maestroctl to ~/.cargo/bin
```

</details>

## Quickstart

```bash
# 1. Pull a model (using Ollama as the engine)
ollama pull llama3.2:3b

# 2. Configure
cp configs/maestro.example.toml maestro.toml
# Edit maestro.toml — set engine.kind and engine.model

# 3. Start the daemon
maestrod --config maestro.toml

# 4. Chat
curl -s http://127.0.0.1:8080/v1/chat/completions \
  -H 'Content-Type: application/json' \
  -d '{"model":"auto","messages":[{"role":"user","content":"Hello!"}]}'

# 5. Open the terminal dashboard
maestroctl tui
```

## Drop-in compatibility

Maestro speaks the OpenAI API. Point any compatible tool at `http://127.0.0.1:8080/v1`:

<details>
<summary><strong>Python (openai SDK)</strong></summary>

```python
from openai import OpenAI

client = OpenAI(base_url="http://127.0.0.1:8080/v1", api_key="unused")

# Non-streaming
resp = client.chat.completions.create(
    model="auto",
    messages=[{"role": "user", "content": "Hello!"}],
)
print(resp.choices[0].message.content)

# Streaming
for chunk in client.chat.completions.create(
    model="auto",
    messages=[{"role": "user", "content": "Hello!"}],
    stream=True,
):
    print(chunk.choices[0].delta.content or "", end="", flush=True)
```

</details>

<details>
<summary><strong>curl</strong></summary>

```bash
curl -N http://127.0.0.1:8080/v1/chat/completions \
  -H 'Content-Type: application/json' \
  -d '{"model":"auto","messages":[{"role":"user","content":"Hello!"}],"stream":true}'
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

## CLI

```bash
maestroctl health                          # liveness check
maestroctl status                          # full system snapshot
maestroctl models                          # list available models
maestroctl metrics                         # Prometheus metrics dump
maestroctl trace <trace-id>               # inspect a request trace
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
```

## Terminal dashboard

`maestroctl tui` — a full terminal interface for monitoring and interacting with Maestro.

```
┌─────────────────────────────────────────────────────────────────┐
│  MAESTRO  │ healthy │ pressure: green │ mem: 6200/16384MB       │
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

- Per-model chat history — switching models preserves each conversation
- Auto-routing — defaults to `auto`, assistant label shows which model responded
- Live monitoring — pressure, memory, swap, GPU, scheduler refresh every 3s
- In-line model management — pull, load, unload without leaving the TUI

| Key | Action |
|---|---|
| `Tab` | Cycle models |
| `Enter` | Send message |
| `Ctrl+P` | Pull a new model |
| `Ctrl+L` / `Ctrl+U` | Load / unload selected model |
| `Esc` | Cancel stream / exit prompt |
| `Ctrl+C` | Quit |

## HTTP API

| Endpoint | Method | Description |
|---|---|---|
| `/health` | GET | Liveness probe |
| `/version` | GET | Daemon version |
| `/status` | GET | System snapshot — engines, models, pressure, scheduler |
| `/metrics` | GET | Prometheus exposition format |
| `/v1/models` | GET | Available models (OpenAI-compatible) |
| `/v1/models/detail` | GET | Rich model metadata across all engines |
| `/v1/models` | DELETE | Remove a model |
| `/v1/models/pull` | POST | Download a model (SSE progress) |
| `/v1/models/load` | POST | Load a model into memory |
| `/v1/models/unload` | POST | Evict a model from memory |
| `/v1/chat/completions` | POST | Chat completions (streaming or buffered) |
| `/trace/{id}` | GET | Fetch a request trace |

<details>
<summary><strong>Request format</strong></summary>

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

Set `"model": "auto"` or omit it to let Maestro pick the best model. The `x-maestro-model` response header shows which model was selected.

</details>

<details>
<summary><strong>Response headers (explainability)</strong></summary>

| Header | Example | Meaning |
|---|---|---|
| `x-maestro-trace-id` | `trc_abc123` | Unique trace ID for `/trace/{id}` lookup |
| `x-maestro-model` | `llama3.2:3b` | Which model served this request |
| `x-maestro-mode` | `normal` / `safe` | Whether safe mode was active |
| `x-maestro-reasons` | `MEM_LOW,CAP_CLAMPED` | Why specific decisions were made |
| `x-maestro-priority` | `high` | Request priority tier |
| `x-maestro-model-state` | `hot` / `cold_start` | Whether the model was already loaded |
| `x-first-chunk-ms` | `342` | Time to first token (ms) |

</details>

## Configuration

Copy the example config and edit:

```bash
cp configs/maestro.example.toml maestro.toml
```

See [`configs/maestro.example.toml`](configs/maestro.example.toml) for the fully annotated reference.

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
<summary><strong>Native embedded engine (no Ollama needed)</strong></summary>

```toml
[engine]
kind = "native"
model = "/path/to/llama-3.2-3b-instruct-q4_k_m.gguf"
n_gpu_layers = 99      # 0 = CPU only, 99 = all layers on Metal/CUDA
context_size = 4096
hardware = "gpu"
```

</details>

<details>
<summary><strong>Multi-engine routing</strong></summary>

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
<summary><strong>Model residency & resource thresholds</strong></summary>

```toml
[residency]
max_resident_models = 3
max_resident_mb = 8192
idle_timeout_secs = 300

[resource]
yellow_mem_available_mb = 2000
red_mem_available_mb = 500

[planner]
safe_mode_mem_available_mb = 1500
safe_mode_token_clamp_factor = 0.5
```

</details>

## How it works

```
Request ──▸ Validate ──▸ Resolve model ──▸ Classify priority ──▸ Admit
                              │
                        (auto-route?)
                              │
     ┌────────────────────────┘
     ▼
   Plan ──▸ Check residency ──▸ Dispatch to engine ──▸ Stream ──▸ Record trace
     │           │
  (safe mode?)  (cold start? → eager load)
```

1. **Validate** — message format, prompt size, token limits
2. **Resolve model** — if `"auto"`, score models by residency, load, and pressure
3. **Classify priority** — from `X-Maestro-Priority` header or auto-classified by prompt length
4. **Admit** — acquire semaphore slot or enqueue in priority queue (429 if full)
5. **Plan** — read pressure snapshot, decide mode (normal/safe), clamp tokens if needed
6. **Dispatch** — route to engine, open streaming connection with cancellation support
7. **Record** — trace saved with timings, token count, reason codes, outcome

<details>
<summary><strong>Pressure levels</strong></summary>

| Level | Trigger | Behavior |
|---|---|---|
| **Green** | Memory available, swap stable | Normal operation |
| **Yellow** | Memory below threshold or swap rising | Close monitoring, warnings |
| **Red** | Critical memory shortage | Safe mode: clamp tokens, reject heavy requests |

Pressure is sampled every 5 seconds using platform-native APIs (macOS Mach/Metal, Linux `/proc` + PSI). Hysteresis prevents flapping.

</details>

<details>
<summary><strong>Reason codes</strong></summary>

| Code | Meaning |
|---|---|
| `MEM_LOW` | Memory below threshold |
| `SWAP_RISING` | Swap usage increasing |
| `CAP_CLAMPED` | Token cap reduced by safe mode |
| `QUEUE_FULL` | Request queue at capacity |
| `ENGINE_UNAVAILABLE` | Engine process unreachable |
| `HEAVY_REQUEST_REJECTED` | Request too heavy under current pressure |
| `MODEL_COLD_START` | Model was not loaded in memory |
| `RESIDENCY_EVICTION` | Model evicted by residency policy |
| `CPU_SPILLOVER` | Request routed to CPU engine under GPU pressure |

</details>

## Engines

| Engine | Streaming | Cancel | Model mgmt | Notes |
|---|---|---|---|---|
| **Ollama** | NDJSON | Cooperative | Full | Pull, load, unload, delete |
| **llama.cpp server** | SSE | Cooperative | — | Continuous batching |
| **Native (embedded GGUF)** | Token-by-token | Cooperative | — | No external process, Metal GPU |

Adding a new engine: implement the `Engine` trait in `maestro-core/src/engine/`. See `ollama.rs` for a complete reference.

## Metrics

`GET /metrics` — Prometheus exposition format. Scrape with Prometheus/Grafana or read with `maestroctl metrics`.

<details>
<summary><strong>Full metric list</strong></summary>

| Metric | Type | Description |
|---|---|---|
| `maestro_requests_total` | counter | Requests by result |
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

</details>

## Project layout

```
maestro/
├── crates/
│   ├── maestro-core/        Engine trait, planner, resource monitor, model store,
│   │                        priority queue, metrics, traces, eviction
│   ├── maestro-native/      Embedded llama.cpp engine (GGUF, Metal GPU)
│   ├── maestrod/            HTTP daemon (Axum)
│   └── maestroctl/          CLI + terminal dashboard (Ratatui)
├── configs/
│   └── maestro.example.toml
├── eval/                    Acceptance test harness
└── scripts/                 Demo, smoke test, stress test
```

## Development

```bash
make all       # format + clippy + test
make ci        # full CI pipeline
make bench     # Criterion benchmarks
make smoke     # build → start daemon → verify endpoints → tear down
make demo      # full demo with Ollama
```

## Contributing

Contributions welcome. High-value areas:

- **Engine adapters** — vLLM, SGLang, TensorRT-LLM
- **Platform support** — Windows resource monitoring
- **Observability** — Grafana dashboard templates

Before submitting: run `make ci`, add tests for new behavior, keep the OpenAI API contract stable.

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your option.
