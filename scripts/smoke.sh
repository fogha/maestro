#!/usr/bin/env bash
set -euo pipefail

# ── Maestro Smoke Test ─────────────────────────────────────────────────
#
# Builds a release binary, starts it with Ollama, verifies core
# endpoints respond correctly, and tears down.
#
# Prerequisites: Ollama running with at least one model pulled.
#
# Usage: ./scripts/smoke.sh
#
# Exit codes:
#   0 — all checks passed
#   1 — one or more checks failed

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
PORT=18090
BASE_URL="http://127.0.0.1:${PORT}"
MAESTROD_PID=""
DEMO_CONFIG=""
PASS=0
FAIL=0
MODEL="${MAESTRO_MODEL:-llama3.2:1b}"

cleanup() {
    if [[ -n "$MAESTROD_PID" ]]; then
        kill "$MAESTROD_PID" 2>/dev/null || true
        wait "$MAESTROD_PID" 2>/dev/null || true
    fi
    [[ -n "$DEMO_CONFIG" ]] && rm -f "$DEMO_CONFIG"
}
trap cleanup EXIT

pass() {
    PASS=$((PASS + 1))
    echo "  ✓ $1"
}

fail() {
    FAIL=$((FAIL + 1))
    echo "  ✗ $1"
    [[ -n "${2:-}" ]] && echo "    → $2"
}

echo "╔══════════════════════════════════════════════╗"
echo "║         Maestro Smoke Test                   ║"
echo "╚══════════════════════════════════════════════╝"
echo ""

# ── 0. Pre-flight ──────────────────────────────────────────────────────

if ! curl -sf http://127.0.0.1:11434/ >/dev/null 2>&1; then
    echo "ERROR: Ollama is not running on localhost:11434"
    echo "Start it with: brew services start ollama"
    exit 1
fi
echo "Ollama: running"
echo "Model:  ${MODEL}"
echo ""

# ── 1. Build ────────────────────────────────────────────────────────────

echo "Building release binary..."
cd "$ROOT_DIR"
cargo build --release --bin maestrod 2>&1 | tail -1

BINARY="$ROOT_DIR/target/release/maestrod"
if [[ -x "$BINARY" ]]; then
    pass "maestrod binary built"
else
    fail "maestrod binary built" "not found at $BINARY"
    exit 1
fi

VERSION_OUT=$("$BINARY" --version 2>&1 || true)
if echo "$VERSION_OUT" | grep -q "maestrod"; then
    pass "maestrod --version prints name"
else
    fail "maestrod --version prints name" "got: $VERSION_OUT"
fi

# ── 2. Start daemon ────────────────────────────────────────────────────

DEMO_CONFIG=$(mktemp /tmp/maestro-smoke-XXXXXX.toml)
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

"$BINARY" --config "$DEMO_CONFIG" &
MAESTROD_PID=$!

for i in $(seq 1 15); do
    if curl -sf "${BASE_URL}/health" >/dev/null 2>&1; then
        pass "daemon started (${i}s)"
        break
    fi
    if [[ $i -eq 15 ]]; then
        fail "daemon started" "did not respond within 15s"
        exit 1
    fi
    sleep 1
done

# ── 3. Endpoint checks ─────────────────────────────────────────────────

echo ""
echo "Checking endpoints..."

# Health
STATUS=$(curl -s -o /dev/null -w "%{http_code}" "${BASE_URL}/health")
[[ "$STATUS" == "200" ]] && pass "GET /health → 200" || fail "GET /health → 200" "got $STATUS"

# Version
STATUS=$(curl -s -o /dev/null -w "%{http_code}" "${BASE_URL}/version")
[[ "$STATUS" == "200" ]] && pass "GET /version → 200" || fail "GET /version → 200" "got $STATUS"

# Status
STATUS_BODY=$(curl -s "${BASE_URL}/status")
if echo "$STATUS_BODY" | python3 -c "import sys,json; d=json.load(sys.stdin); assert d['status']=='running'" 2>/dev/null; then
    pass "GET /status → running"
else
    fail "GET /status → running"
fi

# Engines listed in status
if echo "$STATUS_BODY" | python3 -c "import sys,json; d=json.load(sys.stdin); assert isinstance(d['engines'], list) and len(d['engines'])>0" 2>/dev/null; then
    pass "/status has engines array"
else
    fail "/status has engines array"
fi

# Metrics
STATUS=$(curl -s -o /dev/null -w "%{http_code}" "${BASE_URL}/metrics")
[[ "$STATUS" == "200" ]] && pass "GET /metrics → 200" || fail "GET /metrics → 200" "got $STATUS"

# /v1/models
MODELS_STATUS=$(curl -s -o /dev/null -w "%{http_code}" "${BASE_URL}/v1/models")
[[ "$MODELS_STATUS" == "200" ]] && pass "GET /v1/models → 200" || fail "GET /v1/models → 200" "got $MODELS_STATUS"

MODELS_BODY=$(curl -s "${BASE_URL}/v1/models")
if echo "$MODELS_BODY" | python3 -c "import sys,json; d=json.load(sys.stdin); assert d['object']=='list' and len(d['data'])>0" 2>/dev/null; then
    pass "/v1/models lists models"
else
    fail "/v1/models lists models"
fi

# Chat completion (real LLM — allow longer timeout)
CHAT_STATUS=$(curl -s -o /dev/null -w "%{http_code}" --max-time 60 \
    -H "Content-Type: application/json" \
    -d "{\"messages\":[{\"role\":\"user\",\"content\":\"Say hi\"}],\"max_tokens\":5}" \
    "${BASE_URL}/v1/chat/completions")
[[ "$CHAT_STATUS" == "200" ]] && pass "POST /v1/chat/completions → 200" || fail "POST /v1/chat/completions → 200" "got $CHAT_STATUS"

# Explainability headers
HEADERS=$(curl -s -D - --max-time 60 \
    -H "Content-Type: application/json" \
    -d "{\"messages\":[{\"role\":\"user\",\"content\":\"hi\"}],\"max_tokens\":3}" \
    "${BASE_URL}/v1/chat/completions" -o /dev/null 2>/dev/null)

if echo "$HEADERS" | grep -qi "x-maestro-trace-id"; then
    pass "x-maestro-trace-id header present"
else
    fail "x-maestro-trace-id header present"
fi

if echo "$HEADERS" | grep -qi "x-maestro-model-state"; then
    pass "x-maestro-model-state header present"
else
    fail "x-maestro-model-state header present"
fi

# ── 4. Report ───────────────────────────────────────────────────────────

echo ""
TOTAL=$((PASS + FAIL))
echo "════════════════════════════════════════════════"
echo "Smoke: $PASS passed, $FAIL failed ($TOTAL total)"
echo "════════════════════════════════════════════════"

if [[ $FAIL -gt 0 ]]; then
    exit 1
fi
