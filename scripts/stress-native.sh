#!/usr/bin/env bash
# scripts/stress-native.sh
# ──────────────────────────────────────────────────────────────────────────────
# Native engine stress test — fires concurrent chat completions at a running
# maestrod and reports latency, throughput, cancellation, and error rates.
#
# Prerequisites:
#   - maestrod running with a native engine
#   - curl, jq, bc (brew install jq bc on macOS)
#
# Usage:
#   ./scripts/stress-native.sh [BASE_URL] [CONCURRENCY] [REQUESTS_PER_WORKER]
#
# Defaults:
#   BASE_URL             http://127.0.0.1:8080
#   CONCURRENCY          4
#   REQUESTS_PER_WORKER  3
#
# Examples:
#   ./scripts/stress-native.sh
#   ./scripts/stress-native.sh http://localhost:8080 8 5
# ──────────────────────────────────────────────────────────────────────────────
set -euo pipefail

BASE="${1:-http://127.0.0.1:8080}"
CONCURRENCY="${2:-4}"
RPW="${3:-3}"          # requests per worker

BOLD="\033[1m"
RED="\033[31m"
GREEN="\033[32m"
YELLOW="\033[33m"
CYAN="\033[36m"
RESET="\033[0m"

TMPDIR_STRESS="$(mktemp -d)"
trap 'rm -rf "$TMPDIR_STRESS"' EXIT

# ── Helpers ────────────────────────────────────────────────────────────────────

log()    { echo -e "${CYAN}[stress]${RESET} $*"; }
ok()     { echo -e "${GREEN}  ✓${RESET} $*"; }
warn()   { echo -e "${YELLOW}  ⚠${RESET} $*"; }
fail()   { echo -e "${RED}  ✗${RESET} $*"; }

secs_since() {
    local start="$1"
    # Works on macOS (BSD date) and Linux (GNU date).
    local now
    now=$(date +%s%3N 2>/dev/null || python3 -c "import time; print(int(time.time()*1000))")
    echo "scale=3; ($now - $start) / 1000" | bc
}

epoch_ms() {
    date +%s%3N 2>/dev/null || python3 -c "import time; print(int(time.time()*1000))"
}

# ── Health check ───────────────────────────────────────────────────────────────

log "checking maestrod at $BASE ..."
STATUS=$(curl -sf "$BASE/health" 2>&1 || true)
if [[ -z "$STATUS" ]]; then
    fail "maestrod is not reachable at $BASE — start it with: make restart"
    exit 1
fi
ok "maestrod is up"

# Check that a native engine is registered.
DETAIL=$(curl -sf "$BASE/v1/models/detail" 2>/dev/null || echo '{"models":[]}')
NATIVE_COUNT=$(echo "$DETAIL" | jq '[.models[] | select(.engine | test("native"))] | length' 2>/dev/null || echo 0)
if [[ "$NATIVE_COUNT" -eq 0 ]]; then
    warn "no native engine found in /v1/models/detail — results may reflect an Ollama/llama.cpp backend"
else
    ok "found $NATIVE_COUNT native engine model(s)"
    echo "$DETAIL" | jq -r '.models[] | "    \(.id)  state=\(.state)  hw=\(.hardware)  size=\(.size_display // "?")"' 2>/dev/null || true
fi

echo

# ── Prompt bank ───────────────────────────────────────────────────────────────

PROMPTS=(
    "Reply with exactly: pong"
    "What is 2+2? Reply with just the number."
    "Name three colours. One word each, comma-separated."
    "Is the sky blue? Yes or no."
    "Finish the sentence: The quick brown fox"
    "Give a one-word synonym for fast."
    "What comes after 99?"
    "Translate 'hello' to French."
)

pick_prompt() {
    echo "${PROMPTS[$((RANDOM % ${#PROMPTS[@]}))]}"
}

# ── Worker function ────────────────────────────────────────────────────────────

# Each worker fires RPW sequential requests and appends timing to a result file.
worker() {
    local worker_id="$1"
    local result_file="$TMPDIR_STRESS/w${worker_id}.txt"
    local req_num

    for (( req_num=1; req_num<=RPW; req_num++ )); do
        local prompt
        prompt=$(pick_prompt)
        local t_start
        t_start=$(epoch_ms)

        local payload
        payload=$(printf '{"model":"auto","messages":[{"role":"user","content":"%s"}],"max_tokens":48}' \
            "$(echo "$prompt" | sed 's/"/\\"/g')")

        local http_status tokens ttft_header total_ms
        local out
        out=$(curl -sS -w "\nHTTP_STATUS:%{http_code}\nTTFT:%header{x-maestro-ttft-ms}\n" \
            -X POST "$BASE/v1/chat/completions" \
            -H "Content-Type: application/json" \
            -H "Accept: text/event-stream" \
            --max-time 60 \
            -d "$payload" 2>&1 || echo "CURL_FAIL")

        local t_end
        t_end=$(epoch_ms)
        total_ms=$(( t_end - t_start ))

        if echo "$out" | grep -q "CURL_FAIL"; then
            echo "FAIL worker=$worker_id req=$req_num total_ms=$total_ms reason=curl_error" >> "$result_file"
            continue
        fi

        http_status=$(echo "$out" | grep "HTTP_STATUS:" | cut -d: -f2 || echo "0")
        ttft_header=$(echo "$out" | grep "^TTFT:" | cut -d: -f2 | tr -d ' ' || echo "")

        # Count tokens from SSE data lines.
        tokens=$(echo "$out" | grep '^data:' | grep -v '^\[DONE\]' | wc -l | tr -d ' ')

        if [[ "$http_status" == "200" ]]; then
            echo "OK worker=$worker_id req=$req_num total_ms=$total_ms ttft=${ttft_header:-?} tokens=$tokens" >> "$result_file"
        elif [[ "$http_status" == "429" ]]; then
            echo "QUEUE worker=$worker_id req=$req_num total_ms=$total_ms" >> "$result_file"
        else
            echo "FAIL worker=$worker_id req=$req_num total_ms=$total_ms reason=http_$http_status" >> "$result_file"
        fi
    done
}

# ── Run workers ───────────────────────────────────────────────────────────────

TOTAL_REQUESTS=$(( CONCURRENCY * RPW ))
log "launching $CONCURRENCY concurrent workers × $RPW requests = $TOTAL_REQUESTS total"
echo

T_SUITE_START=$(epoch_ms)

PIDS=()
for (( w=1; w<=CONCURRENCY; w++ )); do
    worker "$w" &
    PIDS+=($!)
done

# Progress spinner while workers run.
SPIN='⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏'
i=0
while true; do
    # Check if all workers are done.
    all_done=true
    for pid in "${PIDS[@]}"; do
        if kill -0 "$pid" 2>/dev/null; then
            all_done=false
            break
        fi
    done
    if $all_done; then break; fi

    printf "\r  %s  running..." "${SPIN:$(( i++ % ${#SPIN} )):1}"
    sleep 0.1
done
printf "\r                  \r"

# Wait for all workers to finish cleanly.
for pid in "${PIDS[@]}"; do
    wait "$pid" 2>/dev/null || true
done

T_SUITE_END=$(epoch_ms)
SUITE_S="$(echo "scale=1; ($T_SUITE_END - $T_SUITE_START) / 1000" | bc)"

# ── Parse results ─────────────────────────────────────────────────────────────

echo
log "── Results ──────────────────────────────────────────────────────────────"
echo

cat "$TMPDIR_STRESS"/w*.txt 2>/dev/null | sort || true
echo

# Aggregate.
OK_COUNT=$(   grep -h "^OK "    "$TMPDIR_STRESS"/w*.txt 2>/dev/null | wc -l | tr -d ' ')
FAIL_COUNT=$( grep -h "^FAIL "  "$TMPDIR_STRESS"/w*.txt 2>/dev/null | wc -l | tr -d ' ')
QUEUE_COUNT=$(grep -h "^QUEUE " "$TMPDIR_STRESS"/w*.txt 2>/dev/null | wc -l | tr -d ' ')

# Average and p99 latency from OK results.
if [[ "$OK_COUNT" -gt 0 ]]; then
    LATENCIES=$(grep -h "^OK " "$TMPDIR_STRESS"/w*.txt | grep -oE 'total_ms=[0-9]+' | cut -d= -f2 | sort -n)
    AVG_MS=$(echo "$LATENCIES" | awk '{s+=$1; c++} END {printf "%.0f", s/c}')
    P50_IDX=$(( OK_COUNT / 2 ))
    P99_IDX=$(( OK_COUNT * 99 / 100 ))
    P50_MS=$(echo "$LATENCIES" | sed -n "${P50_IDX}p")
    P99_MS=$(echo "$LATENCIES" | sed -n "${P99_IDX}p")
    TOTAL_TOKS=$(grep -h "^OK " "$TMPDIR_STRESS"/w*.txt | grep -oE 'tokens=[0-9]+' | cut -d= -f2 | awk '{s+=$1} END {print s+0}')
    TPS=$(echo "scale=1; $TOTAL_TOKS / ($T_SUITE_END - $T_SUITE_START) * 1000" | bc 2>/dev/null || echo "?")
else
    AVG_MS="-"; P50_MS="-"; P99_MS="-"; TOTAL_TOKS=0; TPS="-"
fi

echo -e "${BOLD}Summary${RESET}"
echo "  Total requests:   $TOTAL_REQUESTS"
echo "  ✓  Successful:    $OK_COUNT"
echo "  ⚠  Queued (429):  $QUEUE_COUNT"
echo "  ✗  Failed:        $FAIL_COUNT"
echo ""
echo "  Latency (wall):   avg=${AVG_MS}ms  p50=${P50_MS}ms  p99=${P99_MS}ms"
echo "  Tokens generated: $TOTAL_TOKS"
echo "  Throughput:       ~${TPS} tok/s"
echo "  Total suite time: ${SUITE_S}s"
echo

# ── Cancellation smoke test ───────────────────────────────────────────────────

log "── Cancellation test ────────────────────────────────────────────────────"

CANCEL_PAYLOAD='{"model":"auto","messages":[{"role":"user","content":"Write a very long poem about the sea."}],"max_tokens":2048}'

# Start a long request, then kill it after 1 s; measure how quickly the server responds.
CANCEL_T=$(epoch_ms)
curl -sS -X POST "$BASE/v1/chat/completions" \
    -H "Content-Type: application/json" \
    -H "Accept: text/event-stream" \
    -d "$CANCEL_PAYLOAD" \
    --max-time 1 \
    -o /dev/null 2>/dev/null || true
CANCEL_ELAPSED=$(echo "scale=2; ($(epoch_ms) - $CANCEL_T) / 1000" | bc)

ok "sent cancel after ~1s  (elapsed: ${CANCEL_ELAPSED}s)"

# Verify daemon is still responsive after cancellation.
sleep 0.5
HEALTH=$(curl -sf "$BASE/health" 2>/dev/null || echo "down")
if echo "$HEALTH" | grep -q "ok\|healthy\|up"; then
    ok "maestrod is still healthy after cancellation"
else
    warn "maestrod health check returned: $HEALTH"
fi

# ── Resource check ────────────────────────────────────────────────────────────

log "── Resource snapshot ────────────────────────────────────────────────────"

STATUS_JSON=$(curl -sf "$BASE/status" 2>/dev/null || echo '{}')
echo "$STATUS_JSON" | jq '{
  pressure: .pressure.level,
  mem_available_mb: .pressure.mem_available_mb,
  swap_used_mb: .pressure.swap_used_mb,
  gpu_available_mb: .pressure.gpu_available_mb,
  active_requests: .scheduler.active,
  queue_depth: .scheduler.queue_depth
}' 2>/dev/null || echo "$STATUS_JSON"

echo
if [[ "$FAIL_COUNT" -eq 0 ]]; then
    ok "stress test passed  ($OK_COUNT ok, $QUEUE_COUNT queued, $FAIL_COUNT failed)"
    exit 0
else
    fail "stress test found $FAIL_COUNT failure(s)"
    exit 1
fi
