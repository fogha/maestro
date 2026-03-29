#!/usr/bin/env bash
set -euo pipefail

# ── Maestro Eval Harness ────────────────────────────────────────────────
#
# Usage: ./eval/run.sh [--base-url URL] [--pack PACK]
#
# Runs scenario packs against a running maestrod instance and reports
# pass/fail for each assertion.

BASE_URL="${MAESTRO_URL:-http://127.0.0.1:8080}"
PACK="all"
PASS=0
FAIL=0
TOTAL=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        --base-url) BASE_URL="$2"; shift 2 ;;
        --pack) PACK="$2"; shift 2 ;;
        *) echo "Unknown option: $1"; exit 1 ;;
    esac
done

# ── Discover default model from running daemon ─────────────────────────

DEFAULT_MODEL=$(curl -s "${BASE_URL}/status" 2>/dev/null | python3 -c "import sys,json; print(json.load(sys.stdin).get('default_model','unknown'))" 2>/dev/null || echo "unknown")

# ── Helpers ─────────────────────────────────────────────────────────────

pass() {
    TOTAL=$((TOTAL + 1))
    PASS=$((PASS + 1))
    echo "  ✓ $1"
}

fail() {
    TOTAL=$((TOTAL + 1))
    FAIL=$((FAIL + 1))
    echo "  ✗ $1"
    if [[ -n "${2:-}" ]]; then
        echo "    → $2"
    fi
}

assert_status() {
    local label="$1" url="$2" expected="$3"
    local status
    status=$(curl -s -o /dev/null -w "%{http_code}" "$url" 2>/dev/null || echo "000")
    if [[ "$status" == "$expected" ]]; then
        pass "$label (HTTP $status)"
    else
        fail "$label" "expected HTTP $expected, got $status"
    fi
}

assert_json_field() {
    local label="$1" url="$2" field="$3" expected="$4"
    local body
    body=$(curl -s "$url" 2>/dev/null || echo "{}")
    local actual
    actual=$(echo "$body" | python3 -c "import sys,json; print(json.load(sys.stdin).get('$field',''))" 2>/dev/null || echo "")
    if [[ "$actual" == "$expected" ]]; then
        pass "$label ($field=$actual)"
    else
        fail "$label" "expected $field=$expected, got $field=$actual"
    fi
}

assert_header() {
    local label="$1" header="$2" expected="$3"
    shift 3
    local headers
    headers=$(curl -s -D - -o /dev/null "$@" 2>/dev/null || echo "")
    local actual
    actual=$(echo "$headers" | grep -i "^${header}:" | head -1 | cut -d: -f2- | tr -d '[:space:]' || echo "")
    if [[ "$actual" == "$expected" ]]; then
        pass "$label ($header=$actual)"
    else
        fail "$label" "expected $header=$expected, got $header=$actual"
    fi
}

chat_post() {
    curl -s -N \
        -H "Content-Type: application/json" \
        "$@" \
        "${BASE_URL}/v1/chat/completions"
}

chat_post_headers() {
    curl -s -D - -N \
        -H "Content-Type: application/json" \
        "$@" \
        "${BASE_URL}/v1/chat/completions"
}

# ── Pack A: Health & Operational ────────────────────────────────────────

pack_health() {
    echo ""
    echo "Pack A: Health & Operational"
    echo "─────────────────────────────"

    assert_status "GET /health returns 200" "${BASE_URL}/health" "200"
    assert_json_field "health status is ok" "${BASE_URL}/health" "status" "ok"
    assert_status "GET /version returns 200" "${BASE_URL}/version" "200"
    assert_status "GET /status returns 200" "${BASE_URL}/status" "200"
    assert_status "GET /metrics returns 200" "${BASE_URL}/metrics" "200"
}

# ── Pack B: Validation ──────────────────────────────────────────────────

pack_validation() {
    echo ""
    echo "Pack B: Validation"
    echo "──────────────────"

    local status
    status=$(curl -s -o /dev/null -w "%{http_code}" -X POST \
        -H "Content-Type: application/json" \
        -d '{"messages":[]}' \
        "${BASE_URL}/v1/chat/completions" 2>/dev/null)
    if [[ "$status" == "400" ]]; then
        pass "empty messages returns 400"
    else
        fail "empty messages returns 400" "got $status"
    fi

    status=$(curl -s -o /dev/null -w "%{http_code}" -X POST \
        -H "Content-Type: application/json" \
        -d '{"messages":[{"role":"user","content":"  "}]}' \
        "${BASE_URL}/v1/chat/completions" 2>/dev/null)
    if [[ "$status" == "400" ]]; then
        pass "blank content returns 400"
    else
        fail "blank content returns 400" "got $status"
    fi
}

# ── Pack C: OpenAI Compatibility ────────────────────────────────────────

pack_openai_compat() {
    echo ""
    echo "Pack C: OpenAI Compatibility"
    echo "────────────────────────────"

    local body
    body=$(chat_post -d "{\"model\":\"${DEFAULT_MODEL}\",\"messages\":[{\"role\":\"user\",\"content\":\"hello\"}],\"max_tokens\":3,\"temperature\":0.7,\"stream\":true}")
    if echo "$body" | grep -q "\[DONE\]"; then
        pass "standard OpenAI body with max_tokens works"
    else
        fail "standard OpenAI body with max_tokens works" "no [DONE] in response"
    fi

    body=$(chat_post -d '{"messages":[{"role":"user","content":"hello"}],"max_tokens":2,"stop":["\\n"]}')
    if echo "$body" | grep -q "\[DONE\]"; then
        pass "stop sequences accepted"
    else
        fail "stop sequences accepted" "no [DONE] in response"
    fi
}

# ── Pack D: Streaming & Traces ──────────────────────────────────────────

pack_streaming() {
    echo ""
    echo "Pack D: Streaming & Traces"
    echo "──────────────────────────"

    local headers_body
    headers_body=$(chat_post_headers -d '{"messages":[{"role":"user","content":"hello"}],"max_tokens":3}')

    local trace_id
    trace_id=$(echo "$headers_body" | grep -i "x-maestro-trace-id:" | head -1 | cut -d: -f2- | tr -d '[:space:]')
    if [[ -n "$trace_id" ]]; then
        pass "x-maestro-trace-id header present ($trace_id)"
    else
        fail "x-maestro-trace-id header present" "header missing"
        return
    fi

    local mode
    mode=$(echo "$headers_body" | grep -i "x-maestro-mode:" | head -1 | cut -d: -f2- | tr -d '[:space:]')
    if [[ "$mode" == "normal" || "$mode" == "safe" ]]; then
        pass "x-maestro-mode header present ($mode)"
    else
        fail "x-maestro-mode header present" "got: $mode"
    fi

    local engine
    engine=$(echo "$headers_body" | grep -i "x-maestro-engine:" | head -1 | cut -d: -f2- | tr -d '[:space:]')
    if [[ -n "$engine" ]]; then
        pass "x-maestro-engine header present ($engine)"
    else
        fail "x-maestro-engine header present" "header missing"
    fi

    if echo "$headers_body" | grep -q "chat.completion.chunk"; then
        pass "SSE chunks contain chat.completion.chunk"
    else
        fail "SSE chunks contain chat.completion.chunk"
    fi

    if echo "$headers_body" | grep -q "\[DONE\]"; then
        pass "stream terminates with [DONE]"
    else
        fail "stream terminates with [DONE]"
    fi

    # Fetch trace
    sleep 0.5
    local trace_status
    trace_status=$(curl -s -o /dev/null -w "%{http_code}" "${BASE_URL}/trace/${trace_id}" 2>/dev/null)
    if [[ "$trace_status" == "200" ]]; then
        pass "trace retrievable via /trace/{id}"
    else
        fail "trace retrievable via /trace/{id}" "got HTTP $trace_status"
    fi
}

# ── Pack E: Priority Scheduling ─────────────────────────────────────────

pack_priority() {
    echo ""
    echo "Pack E: Priority Scheduling"
    echo "───────────────────────────"

    local headers_body
    headers_body=$(curl -s -D - -N \
        -H "Content-Type: application/json" \
        -H "X-Maestro-Priority: critical" \
        -d '{"messages":[{"role":"user","content":"hello"}],"max_tokens":2}' \
        "${BASE_URL}/v1/chat/completions" 2>/dev/null)

    local priority
    priority=$(echo "$headers_body" | grep -i "x-maestro-priority:" | head -1 | cut -d: -f2- | tr -d '[:space:]')
    if [[ "$priority" == "critical" ]]; then
        pass "explicit priority header reflected ($priority)"
    else
        fail "explicit priority header reflected" "got: $priority"
    fi

    headers_body=$(chat_post_headers -d '{"messages":[{"role":"user","content":"hi"}],"max_tokens":2}')
    priority=$(echo "$headers_body" | grep -i "x-maestro-priority:" | head -1 | cut -d: -f2- | tr -d '[:space:]')
    if [[ "$priority" == "high" ]]; then
        pass "short prompt auto-classified as high ($priority)"
    else
        fail "short prompt auto-classified as high" "got: $priority"
    fi
}

# ── Pack F: Metrics ─────────────────────────────────────────────────────

pack_metrics() {
    echo ""
    echo "Pack F: Metrics"
    echo "───────────────"

    local metrics
    metrics=$(curl -s "${BASE_URL}/metrics" 2>/dev/null)

    for m in maestro_requests_total maestro_requests_inflight maestro_queue_depth \
             maestro_ttft_ms maestro_stream_duration_ms maestro_tokens_out_total \
             maestro_priority_dispatches_total maestro_model_cold_starts_total \
             maestro_models_resident maestro_request_overhead_ms; do
        if echo "$metrics" | grep -q "$m"; then
            pass "metric $m present"
        else
            fail "metric $m present"
        fi
    done
}

# ── Pack G: Model Residency ────────────────────────────────────────────

pack_residency() {
    echo ""
    echo "Pack G: Model Residency"
    echo "───────────────────────"

    # /status should have models section
    local status_body
    status_body=$(curl -s "${BASE_URL}/status" 2>/dev/null)
    local has_models
    has_models=$(echo "$status_body" | python3 -c "import sys,json; d=json.load(sys.stdin); print('yes' if 'models' in d else 'no')" 2>/dev/null || echo "no")
    if [[ "$has_models" == "yes" ]]; then
        pass "/status contains models section"
    else
        fail "/status contains models section"
    fi

    local max_resident
    max_resident=$(echo "$status_body" | python3 -c "import sys,json; print(json.load(sys.stdin).get('models',{}).get('max_resident_models',''))" 2>/dev/null || echo "")
    if [[ -n "$max_resident" && "$max_resident" != "None" ]]; then
        pass "models.max_resident_models reported ($max_resident)"
    else
        fail "models.max_resident_models reported" "got: $max_resident"
    fi

    # x-maestro-model-state header should be present in chat response
    local headers_body
    headers_body=$(chat_post_headers -d '{"messages":[{"role":"user","content":"hello"}],"max_tokens":2}')
    local model_state
    model_state=$(echo "$headers_body" | grep -i "x-maestro-model-state:" | head -1 | cut -d: -f2- | tr -d '[:space:]')
    if [[ "$model_state" == "hot" || "$model_state" == "cold_start" ]]; then
        pass "x-maestro-model-state header present ($model_state)"
    else
        fail "x-maestro-model-state header present" "got: $model_state"
    fi

    # cold start metric should exist
    local metrics
    metrics=$(curl -s "${BASE_URL}/metrics" 2>/dev/null)
    if echo "$metrics" | grep -q "maestro_model_cold_starts_total"; then
        pass "maestro_model_cold_starts_total metric present"
    else
        fail "maestro_model_cold_starts_total metric present"
    fi

    if echo "$metrics" | grep -q "maestro_models_resident"; then
        pass "maestro_models_resident metric present"
    else
        fail "maestro_models_resident metric present"
    fi
}

# ── Pack H: Engine Registry ────────────────────────────────────────────

pack_registry() {
    echo ""
    echo "Pack H: Engine Registry"
    echo "───────────────────────"

    local status_body
    status_body=$(curl -s "${BASE_URL}/status" 2>/dev/null)

    # /status should list engines array
    local has_engines
    has_engines=$(echo "$status_body" | python3 -c "import sys,json; d=json.load(sys.stdin); print('yes' if isinstance(d.get('engines'), list) and len(d['engines']) > 0 else 'no')" 2>/dev/null || echo "no")
    if [[ "$has_engines" == "yes" ]]; then
        pass "/status contains engines array"
    else
        fail "/status contains engines array"
    fi

    # At least one engine should be marked as default
    local has_default
    has_default=$(echo "$status_body" | python3 -c "import sys,json; d=json.load(sys.stdin); print('yes' if any(e.get('default') for e in d.get('engines',[])) else 'no')" 2>/dev/null || echo "no")
    if [[ "$has_default" == "yes" ]]; then
        pass "default engine marked in engines list"
    else
        fail "default engine marked in engines list"
    fi

    # routing key should exist (even if empty)
    local has_routing
    has_routing=$(echo "$status_body" | python3 -c "import sys,json; d=json.load(sys.stdin); print('yes' if 'routing' in d else 'no')" 2>/dev/null || echo "no")
    if [[ "$has_routing" == "yes" ]]; then
        pass "/status contains routing key"
    else
        fail "/status contains routing key"
    fi

    # default_model should be present
    local default_model
    default_model=$(echo "$status_body" | python3 -c "import sys,json; print(json.load(sys.stdin).get('default_model',''))" 2>/dev/null || echo "")
    if [[ -n "$default_model" ]]; then
        pass "default_model reported ($default_model)"
    else
        fail "default_model reported"
    fi
}

pack_models() {
    echo ""
    echo "Pack I: /v1/models (OpenAI drop-in)"
    echo "────────────────────────────────────"

    local resp
    resp=$(curl -s -w '\n%{http_code}' "${BASE_URL}/v1/models" 2>/dev/null)
    local http_code body
    http_code=$(echo "$resp" | tail -1)
    body=$(echo "$resp" | sed '$d')

    if [[ "$http_code" == "200" ]]; then
        pass "GET /v1/models returns 200"
    else
        fail "GET /v1/models returns 200 (got $http_code)"
    fi

    local obj
    obj=$(echo "$body" | python3 -c "import sys,json; print(json.load(sys.stdin).get('object',''))" 2>/dev/null || echo "")
    if [[ "$obj" == "list" ]]; then
        pass "/v1/models has object=list"
    else
        fail "/v1/models has object=list (got $obj)"
    fi

    local count
    count=$(echo "$body" | python3 -c "import sys,json; print(len(json.load(sys.stdin).get('data',[])))" 2>/dev/null || echo "0")
    if [[ "$count" -gt 0 ]]; then
        pass "/v1/models returns $count models"
    else
        fail "/v1/models returns at least 1 model (got $count)"
    fi

    local first_id
    first_id=$(echo "$body" | python3 -c "import sys,json; d=json.load(sys.stdin).get('data',[]); print(d[0]['id'] if d else '')" 2>/dev/null || echo "")
    if [[ -n "$first_id" ]]; then
        pass "first model has id ($first_id)"
    else
        fail "first model has id"
    fi

    local first_obj
    first_obj=$(echo "$body" | python3 -c "import sys,json; d=json.load(sys.stdin).get('data',[]); print(d[0].get('object','') if d else '')" 2>/dev/null || echo "")
    if [[ "$first_obj" == "model" ]]; then
        pass "model entries have object=model"
    else
        fail "model entries have object=model (got $first_obj)"
    fi
}

# ── Runner ──────────────────────────────────────────────────────────────

echo "╔══════════════════════════════════════════════╗"
echo "║        Maestro Eval Harness                  ║"
echo "╚══════════════════════════════════════════════╝"
echo ""
echo "Target: ${BASE_URL}"

case "$PACK" in
    all)
        pack_health
        pack_validation
        pack_openai_compat
        pack_streaming
        pack_priority
        pack_metrics
        pack_residency
        pack_registry
        pack_models
        ;;
    health) pack_health ;;
    validation) pack_validation ;;
    openai) pack_openai_compat ;;
    streaming) pack_streaming ;;
    priority) pack_priority ;;
    metrics) pack_metrics ;;
    residency) pack_residency ;;
    registry) pack_registry ;;
    models) pack_models ;;
    *) echo "Unknown pack: $PACK"; exit 1 ;;
esac

echo ""
echo "════════════════════════════════════════════════"
echo "Results: $PASS passed, $FAIL failed ($TOTAL total)"
echo "════════════════════════════════════════════════"

if [[ $FAIL -gt 0 ]]; then
    exit 1
fi
