#!/usr/bin/env bash
set -euo pipefail

# ── Maestro Demo ────────────────────────────────────────────────────────
#
# One-command demo: builds, starts maestrod with Ollama, runs eval
# harness, and reports results.
#
# Prerequisites: Ollama running with llama3.2:1b pulled
#
# Usage: ./scripts/demo.sh

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
PORT=18080
BASE_URL="http://127.0.0.1:${PORT}"
MAESTROD_PID=""
DEMO_CONFIG="$ROOT_DIR/configs/demo.toml"
MODEL="${MAESTRO_MODEL:-llama3.2:1b}"

cleanup() {
    if [[ -n "$MAESTROD_PID" ]]; then
        echo ""
        echo "Stopping maestrod (pid $MAESTROD_PID)..."
        kill "$MAESTROD_PID" 2>/dev/null || true
        wait "$MAESTROD_PID" 2>/dev/null || true
    fi
    rm -f "$DEMO_CONFIG"
}
trap cleanup EXIT

echo "╔══════════════════════════════════════════════╗"
echo "║            Maestro Demo                      ║"
echo "╚══════════════════════════════════════════════╝"
echo ""

# ── 0. Pre-flight checks ───────────────────────────────────────────────

if ! curl -sf http://127.0.0.1:11434/ >/dev/null 2>&1; then
    echo "ERROR: Ollama is not running on localhost:11434"
    echo "Start it with: brew services start ollama"
    exit 1
fi
echo "Ollama: running"

if ! ollama list 2>/dev/null | grep -q "${MODEL}"; then
    echo "WARNING: model '${MODEL}' not found locally, Ollama will pull on first request"
fi
echo "Model: ${MODEL}"
echo ""

# ── 1. Build ────────────────────────────────────────────────────────────

echo "Building maestrod..."
cd "$ROOT_DIR"
cargo build --release --bin maestrod 2>&1 | tail -1

# ── 2. Generate config ─────────────────────────────────────────────────

cat > "$DEMO_CONFIG" <<EOF
[server]
host = "127.0.0.1"
port = $PORT

[engine]
kind = "ollama"
base_url = "http://127.0.0.1:11434"
model = "$MODEL"

[limits]
max_prompt_chars = 12000
default_max_new_tokens = 256
max_new_tokens_hard = 1024

[scheduler]
max_active_streams = 2
max_queue = 8

[residency]
max_resident_models = 3
max_resident_mb = 8192
idle_timeout_secs = 300
EOF

echo "Using config: $DEMO_CONFIG"

# ── 3. Start daemon ────────────────────────────────────────────────────

echo "Starting maestrod on port $PORT..."
"$ROOT_DIR/target/release/maestrod" --config "$DEMO_CONFIG" &
MAESTROD_PID=$!

for i in $(seq 1 30); do
    if curl -s "${BASE_URL}/health" >/dev/null 2>&1; then
        echo "maestrod ready (took ${i}s)"
        break
    fi
    if [[ $i -eq 30 ]]; then
        echo "ERROR: maestrod did not start within 30s"
        exit 1
    fi
    sleep 1
done

# ── 4. Quick smoke test ────────────────────────────────────────────────

echo ""
echo "── Smoke Test ──────────────────────────────────"
echo ""

echo "Health:"
curl -s "${BASE_URL}/health" | python3 -m json.tool 2>/dev/null || curl -s "${BASE_URL}/health"
echo ""

echo "Version:"
curl -s "${BASE_URL}/version" | python3 -m json.tool 2>/dev/null || curl -s "${BASE_URL}/version"
echo ""

echo "Status:"
curl -s "${BASE_URL}/status" | python3 -m json.tool 2>/dev/null || curl -s "${BASE_URL}/status"
echo ""

echo "Chat completion (streaming):"
curl -s -N \
    -H "Content-Type: application/json" \
    -H "X-Maestro-Priority: high" \
    -d "{\"messages\":[{\"role\":\"user\",\"content\":\"Say hello in exactly 5 words.\"}],\"max_tokens\":20,\"temperature\":0.7}" \
    "${BASE_URL}/v1/chat/completions" 2>/dev/null | head -30
echo ""

# ── 5. Run eval harness ────────────────────────────────────────────────

echo ""
echo "── Eval Harness ────────────────────────────────"

bash "$ROOT_DIR/eval/run.sh" --base-url "${BASE_URL}"

echo ""
echo "Demo complete."
