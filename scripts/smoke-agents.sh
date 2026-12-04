# AI agent and MCP monitoring (sourced by smoke.sh; uses its VAKA, A, M, JAR, j and fail).
GPROJ=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects" -d "{\"name\":\"$SLUG-agents\",\"platform\":\"node\"}")
GKEY=$(echo "$GPROJ" | j 'd["ingest_key"]'); GSLUG=$(echo "$GPROJ" | j 'd["slug"]')
GTID=7a3f00000000000000000000000000a1
GMCP=7a3f00000000000000000000000000b2
NS=$(python3 -c 'import time; print(time.time_ns())')
GTRACES=$(python3 - "$NS" "$GTID" "$GMCP" <<'PY'
import json, sys
ns, tid, mtid = int(sys.argv[1]), sys.argv[2], sys.argv[3]
kv = lambda k, v: {"key": k, "value": {"intValue": str(v)} if isinstance(v, int) else {"stringValue": v}}
ms = lambda n: str(ns - 10_000_000_000 + n * 1_000_000)
res = {"attributes": [kv("service.name", "support-agent"), kv("service.version", "a1"), kv("telemetry.sdk.language", "python")]}
def span(sid, parent, name, start, end, attrs, kind=1, status=0, trace=tid):
    s = {"traceId": trace, "spanId": sid, "name": name, "kind": kind, "startTimeUnixNano": ms(start), "endTimeUnixNano": ms(end), "attributes": attrs, "status": {"code": status}}
    if parent:
        s["parentSpanId"] = parent
    return s
spans = [
  span("a000000000000001", None, "invoke_agent triage", 0, 5000, [kv("gen_ai.operation.name", "invoke_agent"), kv("gen_ai.agent.name", "triage"), kv("gen_ai.conversation.id", "conv-1")]),
  span("a000000000000002", "a000000000000001", "chat claude-test-1", 10, 1500, [kv("gen_ai.operation.name", "chat"), kv("gen_ai.provider.name", "anthropic"), kv("gen_ai.request.model", "claude-test-1"),
       kv("gen_ai.usage.input_tokens", 1000), kv("gen_ai.usage.output_tokens", 200), kv("gen_ai.usage.cache_read.input_tokens", 400), kv("gen_ai.input.messages", "secret prompt text")], kind=3),
  span("a000000000000003", "a000000000000001", "execute_tool search_docs", 1600, 1900, [kv("gen_ai.operation.name", "execute_tool"), kv("gen_ai.tool.name", "search_docs")]),
  span("a000000000000004", "a000000000000001", "execute_tool fetch_url", 2000, 4000, [kv("gen_ai.operation.name", "execute_tool"), kv("gen_ai.tool.name", "fetch_url"), kv("error.type", "timeout")], status=2),
  span("a000000000000005", "a000000000000001", "chat claude-test-1", 4100, 4900, [kv("gen_ai.operation.name", "chat"), kv("gen_ai.provider.name", "anthropic"), kv("gen_ai.response.model", "claude-test-1"),
       kv("gen_ai.usage.input_tokens", 1500), kv("gen_ai.usage.output_tokens", 100), kv("gen_ai.response.finish_reasons", "end_turn")], kind=3),
  span("b000000000000001", None, "tools/call get_weather", 100, 400, [kv("mcp.method.name", "tools/call"), kv("gen_ai.tool.name", "get_weather"), kv("mcp.session.id", "sess-1"), kv("error.type", "tool_error")], kind=2, trace=mtid),
  span("b000000000000002", None, "resources/read file:///docs", 500, 520, [kv("mcp.method.name", "resources/read"), kv("mcp.resource.uri", "file:///docs"), kv("mcp.session.id", "sess-1")], kind=2, trace=mtid),
]
print(json.dumps({"resourceSpans": [{"resource": res, "scopeSpans": [{"scope": {"name": "smoke"}, "spans": spans}]}]}))
PY
)
[ "$(curl -sf -X POST "$VAKA/ingest/otlp/v1/traces" -H "x-vaka-key: $GKEY" -H 'content-type: application/json' -d "$GTRACES")" = "{}" ] || fail "agents otlp"
# A native span item with GenAI attributes and no op.
curl -sf -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $GKEY" -H 'content-type: application/json' \
  -d '{"items":[{"type":"span","trace_id":"7a3f00000000000000000000000000c3","name":"chat gpt-test","duration_ms":800,"attributes":{"gen_ai.operation.name":"chat","gen_ai.request.model":"gpt-test","gen_ai.usage.input_tokens":50,"gen_ai.usage.output_tokens":5}}]}' >/dev/null || fail "agents native span"
# Prices with a write token; prompt capture needs an admin.
curl -sf "${M[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"update_ai_settings\",\"arguments\":{\"project\":\"$GSLUG\",\"prices\":{\"claude-test\":{\"input\":3,\"output\":15,\"cached_input\":0.3}}}}}" \
  | j 'd["result"]["structuredContent"]["prices"]["claude-test"]["output"]' | grep -qx 15.0 || fail "update_ai_settings"
[ "$(curl -s -o /dev/null -w '%{http_code}' "${A[@]}" -X PATCH "$VAKA/api/v1/projects/$GSLUG/agents/settings" -d '{"capture_content":true}')" = "403" ] || fail "capture_content needs admin"
[ "$(curl -sf -b "$JAR" -H 'content-type: application/json' -X PATCH "$VAKA/api/v1/projects/$GSLUG/agents/settings" -d '{"capture_content":false}' | j 'd["capture_content"]')" = "False" ] || fail "admin settings"
sleep 2
GR=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GSLUG/agents/runs?since=1h")
[ "$(echo "$GR" | j 'len(d["runs"])')" = "2" ] || fail "agent runs: $GR"
[ "$(echo "$GR" | j '[(r["agents"], r["llm_calls"], r["tool_calls"], r["tool_errors"], r["input_tokens"], r["output_tokens"], r["cached_tokens"], r["cost_usd"], r["conversation_id"]) for r in d["runs"] if r["trace_id"] == "'$GTID'"]')" = "[(['triage'], 2, 2, 1, 2500, 300, 400, 0.01092, 'conv-1')]" ] || fail "agent run row: $GR"
echo "$GR" | j 'd["pricing_note"]' | grep -q gpt-test || fail "pricing note: $GR"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GSLUG/agents/runs?since=1h&agent=triage&sort=cost" | j 'len(d["runs"])')" = "1" ] || fail "runs by agent"
GRUN=$(curl -sf "${M[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"get_agent_run\",\"arguments\":{\"project\":\"$GSLUG\",\"trace_id\":\"$GTID\"}}}")
echo "$GRUN" | j 'd["result"]["structuredContent"]["transcript"]' | grep -q 'tool fetch_url.*\[error: timeout\]' || fail "run transcript: $GRUN"
[ "$(echo "$GRUN" | j '[s["kind"] for s in d["result"]["structuredContent"]["steps"]]')" = "['agent', 'llm', 'tool', 'tool', 'llm']" ] || fail "run steps: $GRUN"
echo "$GRUN" | grep -q 'secret prompt text' && fail "prompt content stored without capture_content"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GSLUG/traces/$GTID" | j 'd["spans"][0]["op"]')" = "gen_ai.invoke_agent" ] || fail "genai op"
GT=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GSLUG/agents/tools?since=1h")
[ "$(echo "$GT" | j 'sorted((t["tool"], t["calls"], t["errors"], t["error_types"]) for t in d["tools"] if t["errors"])')" = "[('fetch_url', 1, 1, ['timeout']), ('get_weather', 1, 1, ['tool_error'])]" ] || fail "tool failures: $GT"
GU=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GSLUG/agents/usage?since=1h&interval=hour")
[ "$(echo "$GU" | j '[(g["key"], g["calls"], g["input_tokens"], g["cost_usd"]) for g in d["groups"]]')" = "[('claude-test-1', 2, 2500, 0.01092), ('gpt-test', 1, 50, 0.0)]" ] || fail "llm usage: $GU"
[ "$(echo "$GU" | j 'd["totals"]["output_tokens"]')" = "305" ] || fail "llm usage totals: $GU"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GSLUG/agents/usage?since=1h&group_by=agent" | j '[(g["key"], g["calls"]) for g in d["groups"]]')" = "[('triage', 2), ('', 1)]" ] || fail "usage by agent"
GM=$(curl -sf "${M[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"mcp_server_summary\",\"arguments\":{\"project\":\"$GSLUG\",\"since\":\"1h\"}}}")
[ "$(echo "$GM" | j 'sorted((o["method"], o["target"], o["calls"], o["errors"], o["sessions"]) for o in d["result"]["structuredContent"]["operations"])')" = "[('resources/read', 'file:///docs', 1, 0, 1), ('tools/call', 'get_weather', 1, 1, 1)]" ] || fail "mcp summary: $GM"
# With capture_content on (admin), prompt text is stored, scrubbed and truncated.
curl -sf -b "$JAR" -H 'content-type: application/json' -X PATCH "$VAKA/api/v1/projects/$GSLUG/agents/settings" -d '{"capture_content":true}' >/dev/null || fail "enable capture"
curl -sf -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $GKEY" -H 'content-type: application/json' \
  -d '{"items":[{"type":"span","trace_id":"7a3f00000000000000000000000000d4","name":"chat claude-test-1","duration_ms":10,"attributes":{"gen_ai.request.model":"claude-test-1","gen_ai.input.messages":"mail me at bob@example.com"}}]}' >/dev/null || fail "content span"
sleep 2
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GSLUG/agents/runs/7a3f00000000000000000000000000d4" | j 'd["steps"][0]["content"]["gen_ai.input.messages"]')" = "mail me at [email]" ] || fail "captured content"
# Alerts: ai_spend (tokens in 24 h) and tool_error_rate; rule tests evaluate the current numbers.
SPEND=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/alert-rules" -d "{\"project\":\"$GSLUG\",\"trigger\":\"ai_spend\",\"channel\":\"webhook\",\"target\":\"http://127.0.0.1:$HOOK_PORT/ai\",\"threshold\":1000,\"filters\":{\"unit\":\"tokens\"}}" | j 'd["id"]') || fail "ai_spend rule"
TOOLR=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/alert-rules" -d "{\"project\":\"$GSLUG\",\"trigger\":\"tool_error_rate\",\"channel\":\"webhook\",\"target\":\"http://127.0.0.1:$HOOK_PORT/ai\",\"threshold\":50,\"filters\":{\"min_calls\":1,\"tool\":\"fetch_*\"}}" | j 'd["id"]') || fail "tool_error_rate rule"
curl -s "${A[@]}" -X POST "$VAKA/api/v1/alert-rules" -d '{"trigger":"tool_error_rate","channel":"webhook","target":"http://x","threshold":150}' | grep -q 'percent' || fail "tool_error_rate threshold validation"
curl -s "${A[@]}" -X POST "$VAKA/api/v1/alert-rules" -d '{"trigger":"ai_spend","channel":"webhook","target":"http://x","filters":{"unit":"eur"}}' | grep -q 'usd or tokens' || fail "ai_spend unit validation"
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/alert-rules/$SPEND/test" >/dev/null || fail "ai_spend test"
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/alert-rules/$TOOLR/test" >/dev/null || fail "tool_error_rate test"
for i in $(seq 1 10); do [ "$(grep -c '^/ai ' "$HOOKS")" -ge 2 ] && break; sleep 0.5; done
grep '^/ai ai_spend ' "$HOOKS" | grep -q '"value":2855' || fail "ai_spend payload: $(grep '^/ai' "$HOOKS" | head -c 800)"
grep '^/ai tool_error_rate ' "$HOOKS" | grep '"tool":"fetch_url"' | grep -q '"error_types":\["timeout"\]' || fail "tool_error_rate payload: $(grep '^/ai' "$HOOKS" | head -c 800)"
