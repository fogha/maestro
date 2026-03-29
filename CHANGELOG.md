# Changelog

All notable changes to Maestro are documented in this file.

## [0.1.0] - 2026-03-26

Initial release.

### Core

- OpenAI-compatible HTTP API: `/v1/chat/completions` (SSE streaming) and `/v1/models`
- LLM-aware execution planner with safe mode, token budgets, and complexity heuristics
- Priority scheduling (Critical / High / Normal) with auto-classification and bounded queue
- Platform-native resource monitoring (macOS `vm_stat`/`sysctl`, Linux `/proc`)
- Pressure-level system (Green / Yellow / Red) with automatic safe mode activation
- Model residency management: warm/cold lifecycle tracking, LRU eviction, idle timeout, VRAM budgeting
- Request traces with reason codes, timings, and full lifecycle recording
- Structured error types with hints and stable error codes

### Engines

- Ollama adapter — NDJSON streaming, cooperative cancel, model management, loaded model reporting
- llama.cpp server adapter — OpenAI-compatible SSE, beneficial parallelism support
- Fake engine — deterministic output for testing and CI
- Engine registry — multi-backend routing with per-model dispatch rules

### Observability

- Prometheus-compatible `/metrics` endpoint with 14 metric families
- Time-to-first-token and stream duration histograms
- Request overhead histogram (planning + admission latency)
- Model cold start and residency counters
- Priority dispatch and cancellation tracking
- Explainability headers on every response: `x-maestro-trace-id`, `x-maestro-mode`, `x-maestro-reasons`, `x-maestro-priority`, `x-maestro-model-state`, `x-first-chunk-ms`

### API

- `GET /health` — liveness probe
- `GET /version` — daemon version
- `GET /status` — engines, models, pressure, scheduler snapshot
- `GET /metrics` — Prometheus exposition format
- `GET /v1/models` — OpenAI-compatible model listing (queries all engines)
- `POST /v1/chat/completions` — OpenAI-compatible streaming chat
- `GET /trace/{id}` — request trace retrieval
- `X-Maestro-Priority` header for explicit priority control
- OpenAI parameter support: `model`, `max_tokens`, `temperature`, `top_p`, `stop`, `stream`

### CLI (maestroctl)

- `maestroctl health` — daemon liveness check
- `maestroctl status` — engine, model, pressure, scheduler snapshot
- `maestroctl models` — list available models from all engines
- `maestroctl metrics` — dump Prometheus metrics
- `maestroctl trace <id>` — fetch request trace
- `maestroctl validate --config <path>` — validate configuration file
- `--url` flag and `MAESTRO_URL` env var for remote daemon access

### Tooling

- Makefile: `fmt`, `clippy`, `test`, `build`, `install`, `bench`, `demo`, `smoke`, `ci`
- Criterion benchmarks for planner, priority queue, and metrics hot paths
- Eval harness with 9 scenario packs (health, validation, OpenAI compat, streaming, priority, metrics, residency, registry, models)
- Smoke test script for automated binary verification
- Demo script for one-command showcase with Ollama

### Configuration

- TOML-based configuration with validation via `maestroctl validate`
- Multi-engine support via `[[engines]]` array
- Per-model routing via `[[routing]]` rules
- Residency tuning: `max_resident_models`, `max_resident_mb`, `idle_timeout_secs`
- Planner threshold overrides: `safe_mode_mem_available_mb`, `safe_mode_token_clamp_factor`, `heavy_request_prompt_chars`
- Resource monitor threshold overrides: `yellow_mem_available_mb`, `red_mem_available_mb`, `swap_rising_threshold_mb`
- Annotated example config: `configs/maestro.example.toml`
