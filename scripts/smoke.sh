#!/usr/bin/env bash
# End-to-end smoke test against a running Vaka instance.
# Usage: VAKA=http://localhost:8080 EMAIL=... PASSWORD=... scripts/smoke.sh
set -euo pipefail
VAKA=${VAKA:-http://localhost:8080}
EMAIL=${EMAIL:-erik@example.com}
PASSWORD=${PASSWORD:-ci-smoke-Passw0rd}
JAR=$(mktemp)
fail() { echo "FAIL: $*" >&2; exit 1; }
j() { python3 -c "import sys,json; d=json.load(sys.stdin); print(eval(sys.argv[1]))" "$1"; }

curl -sf -c "$JAR" -o /dev/null -X POST "$VAKA/ui/login" -d "email=$EMAIL&password=$PASSWORD" || fail login
TOKEN=$(curl -sf -b "$JAR" -X POST "$VAKA/api/v1/tokens" -H 'content-type: application/json' -d '{"name":"smoke","scope":"write"}' | j 'd["token"]')
A=(-H "authorization: Bearer $TOKEN" -H 'content-type: application/json')
SLUG="smoke-$RANDOM"
PROJ=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects" -d "{\"name\":\"$SLUG\",\"platform\":\"javascript\"}")
KEY=$(echo "$PROJ" | j 'd["ingest_key"]')
SLUG=$(echo "$PROJ" | j 'd["slug"]')
echo "project $SLUG key $KEY"
# Platform can be changed after creation (REST and MCP); unknown platforms are rejected.
curl -sf "${A[@]}" -X PATCH "$VAKA/api/v1/projects/$SLUG" -d '{"platform":"macos"}' | j 'd["platform"]' | grep -qx macos || fail project-platform-patch
[ "$(curl -s -o /dev/null -w '%{http_code}' "${A[@]}" -X PATCH "$VAKA/api/v1/projects/$SLUG" -d '{"platform":"amiga"}')" = 400 ] || fail project-platform-invalid
curl -sf "${A[@]}" -H 'accept: application/json, text/event-stream' -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"update_project\",\"arguments\":{\"project\":\"$SLUG\",\"platform\":\"javascript\"}}}" | j 'd["result"]["structuredContent"]["platform"]' | grep -qx javascript || fail mcp-update-project

NOW=$(date -u +%Y-%m-%dT%H:%M:%SZ)
send() { curl -sf -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $KEY" -H 'user-agent: Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36' -H 'content-type: application/json' -d "$1"; local r=$?; echo; return $r; }
send '{"sdk":{"name":"smoke","version":"1"},"items":[
 {"type":"error","release":"1.0.0","user":{"id":"u1"},"exception":{"type":"TypeError","value":"x is undefined for user bob@example.com","stacktrace":[{"function":"render","filename":"app.js","lineno":10,"in_app":true},{"function":"main","filename":"app.js","lineno":2}]},"breadcrumbs":[{"category":"ui.click","message":"button#buy"}]},
 {"type":"error","release":"1.0.0","exception":{"type":"TypeError","value":"x is undefined","stacktrace":[{"function":"render","filename":"app.js","lineno":11,"in_app":true},{"function":"main","filename":"app.js","lineno":2}]}},
 {"type":"error","release":"1.1.0","message":"payment failed after 3 retries"},
 {"type":"session","session_id":"s1","status":"ok","release":"1.0.0","anon_id":"a1"},
 {"type":"session","session_id":"s2","status":"crashed","release":"1.0.0","anon_id":"a2"},
 {"type":"event","name":"pageview","url":"https://shop.example.com/pricing?utm_source=hn","referrer":"https://news.ycombinator.com/item?id=1"},
 {"type":"event","name":"pageview","url":"https://shop.example.com/"},
 {"type":"event","name":"signup","url":"https://shop.example.com/","props":{"plan":"pro"}}
]}'
send '{"type":"bogus"}' && fail 'batch without items accepted' || true
sleep 2.5

ISSUES=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/issues?since=1h")
N=$(echo "$ISSUES" | j 'len(d["issues"])')
[ "$N" = "2" ] || fail "expected 2 issues, got $N: $ISSUES"
SHORT=$(echo "$ISSUES" | j '[i for i in d["issues"] if i["title"].startswith("TypeError")][0]["short_id"]')
echo "issue $SHORT"
ISSUE=$(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$SHORT")
curl -sf "${A[@]}" "$VAKA/api/v1/issues/$SHORT/events" | grep -q '\[email\]' || fail "scrubbing"
[ "$(echo "$ISSUE" | j 'd["times_seen"]')" = "2" ] || fail "times_seen"

SUM=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/analytics/summary?since=1h")
[ "$(echo "$SUM" | j 'd["totals"]["pageviews"]')" = "2" ] || fail "pageviews: $SUM"
REF=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/analytics/breakdown?dimension=referrer&since=1h")
echo "$REF" | grep -q news.ycombinator.com || fail "referrer breakdown: $REF"
PROPS=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/analytics/breakdown?dimension=prop:plan&type=custom&since=1h")
echo "$PROPS" | grep -q '"pro"' || fail "prop breakdown: $PROPS"
# Product analytics: two people, one converts (pageview / -> /pricing -> signup), one drops off.
T0=$(date +%s)
send "{\"items\":[
 {\"type\":\"event\",\"name\":\"pageview\",\"url\":\"https://ex.com/\",\"anon_id\":\"p1\",\"user_id\":\"u-funnel\",\"timestamp\":$((T0-3))},
 {\"type\":\"event\",\"name\":\"pageview\",\"url\":\"https://ex.com/pricing\",\"anon_id\":\"p1\",\"user_id\":\"u-funnel\",\"timestamp\":$((T0-2))},
 {\"type\":\"event\",\"name\":\"signup\",\"url\":\"https://ex.com/pricing\",\"props\":{\"plan\":\"pro\"},\"anon_id\":\"p1\",\"user_id\":\"u-funnel\",\"timestamp\":$((T0-1))},
 {\"type\":\"event\",\"name\":\"pageview\",\"url\":\"https://ex.com/\",\"anon_id\":\"p2\",\"timestamp\":$((T0-3))},
 {\"type\":\"event\",\"name\":\"pageview\",\"url\":\"https://ex.com/about\",\"anon_id\":\"p2\",\"timestamp\":$((T0-2))},
 {\"type\":\"error\",\"release\":\"1.0.0\",\"session_id\":\"s1\",\"fatal\":false,\"handled\":false,\"tags\":{\"mechanism\":\"anr\"},\"exception\":{\"type\":\"ANR\",\"value\":\"Application not responding for 5000 ms\",\"stacktrace\":[{\"function\":\"onClick\",\"in_app\":true}]}}]}" >/dev/null || fail "funnel events"
sleep 2
FUN=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/analytics/funnel?since=1h&filter=hostname:ex.com&step=pageview%7Cpath:/&step=pageview%7Cpath:/pricing&step=signup")
[ "$(echo "$FUN" | j '[s["count"] for s in d["steps"]][1:]')" = "[1, 1]" ] || fail "funnel: $FUN"
RET=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/analytics/retention?start=signup&period=day&periods=1&identity=user")
[ "$(echo "$RET" | j 'd["cohorts"][-1]["size"]')" = "1" ] || fail "retention: $RET"
PATHS=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/analytics/paths?since=1h&from=pageview%20/pricing&depth=1")
echo "$PATHS" | grep -q 'pageview /pricing → signup' || fail "paths: $PATHS"
curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/analytics/events?since=1h" | grep -q '"signup"' || fail "event catalog"
curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/users?since=1h" | grep -q 'u-funnel' || fail "identified users"
curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/users/u-funnel/timeline?since=1h" | j 'len(d["timeline"])' | grep -q 3 || fail "user timeline"
# Cohorts, stickiness, lifecycle
send "{\"items\":[
 {\"type\":\"event\",\"name\":\"cohort_buy\",\"anon_id\":\"c1\",\"user_id\":\"c-1\",\"timestamp\":$((T0-30))},
 {\"type\":\"event\",\"name\":\"cohort_buy\",\"anon_id\":\"c1\",\"user_id\":\"c-1\",\"timestamp\":$((T0-20))},
 {\"type\":\"event\",\"name\":\"cohort_buy\",\"anon_id\":\"c1\",\"user_id\":\"c-1\",\"timestamp\":$((T0-10))},
 {\"type\":\"event\",\"name\":\"cohort_buy\",\"anon_id\":\"c2\",\"user_id\":\"c-2\",\"timestamp\":$((T0-10))},
 {\"type\":\"event\",\"name\":\"cohort_login\",\"anon_id\":\"c1\",\"user_id\":\"c-1\",\"timestamp\":$((T0-5))},
 {\"type\":\"event\",\"name\":\"cohort_login\",\"anon_id\":\"c3\",\"user_id\":\"c-3\",\"timestamp\":$((T0-10))}]}" >/dev/null || fail "cohort events"
sleep 2
CO=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$SLUG/cohorts" -d '{"name":"buyers","identity":"user","criteria":[{"event":"cohort_buy","min_count":2}]}')
[ "$(echo "$CO" | j 'd["size"]')" = "1" ] || fail "cohort size: $CO"
[ "$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$SLUG/cohorts" -d '{"name":"quiet","identity":"user","criteria":[{"event":"cohort_login"},{"step":"cohort_buy","negate":true}]}' | j 'd["size"]')" = "1" ] || fail "negated cohort"
curl -s "${A[@]}" -X POST "$VAKA/api/v1/projects/$SLUG/cohorts" -d '{"name":"empty"}' | grep -q 'at least one criterion' || fail "cohort validation"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/cohorts/buyers" | j 'd["sample_members"][0]["id"]')" = "c-1" ] || fail "cohort members"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/analytics/summary?since=1h&filter=cohort:buyers" | j 'd["totals"]["events"]')" = "4" ] || fail "cohort filter"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/analytics/summary?since=1h&filter=cohort:!buyers&filter=event:cohort_buy" | j 'd["totals"]["events"]')" = "1" ] || fail "negated cohort filter"
CF=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/analytics/funnel?since=1h&identity=user&step=cohort_buy&step=cohort_login&breakdown=cohort:buyers")
[ "$(echo "$CF" | j 'sorted((r["value"], [s["count"] for s in r["steps"]]) for r in d["breakdown"]["rows"])')" = "[('in buyers', [1, 1]), ('not in buyers', [1, 0])]" ] || fail "cohort funnel breakdown: $CF"
[ "$(echo "$CF" | j '(d["conversion_time"]["converted"], d["conversion_time"]["distribution"]["under_1m"])')" = "(1, 1)" ] || fail "conversion time: $CF"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/analytics/stickiness?since=1h&identity=user&event=cohort_buy" | j 'd["active_in_window"]')" = "2" ] || fail "stickiness"
LC=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/analytics/lifecycle?period=day&identity=user&event=cohort_buy")
[ "$(echo "$LC" | j '(d["periods"][-1]["new"], d["periods"][-1]["active"])')" = "(2, 2)" ] || fail "lifecycle: $LC"
# Feature flags and experiments (own project, so its sessions and events don't skew the other checks)
FPROJ=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects" -d "{\"name\":\"$SLUG-flags\",\"platform\":\"javascript\"}")
FKEY=$(echo "$FPROJ" | j 'd["ingest_key"]')
FSLUG=$(echo "$FPROJ" | j 'd["slug"]')
FL="$VAKA/api/v1/projects/$FSLUG/flags"
curl -sf "${A[@]}" -X POST "$FL" -d '{"key":"smoke_bool"}' >/dev/null || fail "create bool flag"
curl -sf "${A[@]}" -X POST "$FL" -d '{"key":"pricing","variants":[{"key":"a"},{"key":"b"}],"rules":[{"user_ids":["vip"],"variant":"b"}]}' >/dev/null || fail "create variant flag"
curl -s "${A[@]}" -X POST "$FL" -d '{"key":"bad","variants":[{"key":"a"}]}' | grep -q '2 to 10' || fail "flag validation"
EV=$(curl -sf -X POST "$VAKA/ingest/v1/flags" -H "x-vaka-key: $FKEY" -d '{"distinct_id":"d1","user_id":"vip"}')
[ "$(echo "$EV" | j '(d["flags"]["pricing"], d["flags"]["smoke_bool"], d["details"]["pricing"]["reason"])')" = "('b', True, 'rule')" ] || fail "flag evaluation: $EV"
curl -sf "${A[@]}" -X PATCH "$FL/smoke_bool" -d '{"enabled":false}' >/dev/null || fail "update flag"
[ "$(curl -sf -X POST "$VAKA/ingest/v1/flags" -H "x-vaka-key: $FKEY" -d '{"distinct_id":"d1"}' | j 'd["flags"]["smoke_bool"]')" = "False" ] || fail "flag kill switch"
FLAGITEMS=$(python3 - <<'PY'
import json, time
t = int(time.time())
items = []
for v in ("a", "b"):
    for i in range(10):
        items.append({"type": "session", "session_id": f"fs-{v}-{i}", "status": "crashed" if v == "b" and i < 5 else "exited", "release": "f1", "flags": {"pricing": v}, "timestamp": t - 5})
for i in range(5):
    items.append({"type": "error", "release": "f1", "session_id": f"fs-b-{i}", "flags": {"pricing": "b"}, "exception": {"type": "FlagCrash", "value": "variant b", "stacktrace": [{"function": "price", "filename": "p.ts", "lineno": 1, "in_app": True}]}})
for v, buyers in (("a", 4), ("b", 20)):
    for i in range(40):
        items.append({"type": "event", "name": "exp_view", "user_id": f"e-{v}-{i}", "flags": {"pricing": v}, "timestamp": t - 20})
        if i < buyers:
            items.append({"type": "event", "name": "exp_buy", "user_id": f"e-{v}-{i}", "flags": {"pricing": v}, "timestamp": t - 10})
print(json.dumps({"items": items}))
PY
)
curl -sf -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $FKEY" -H 'content-type: application/json' -d "$FLAGITEMS" >/dev/null || fail "flag items"
sleep 2
FH=$(curl -sf "${A[@]}" "$FL/pricing/health?since=1h")
[ "$(echo "$FH" | j '[(v["variant"], v["sessions"], v["crash_free_sessions"]) for v in d["variants"]]')" = "[('a', 10, 1.0), ('b', 10, 0.5)]" ] || fail "flag health: $FH"
[ "$(echo "$FH" | j '(d["over_represented_issues"][0]["variant"], d["over_represented_issues"][0]["title"].startswith("FlagCrash"))')" = "('b', True)" ] || fail "flag issues: $FH"
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$FSLUG/experiments" -d '{"name":"price test","flag":"pricing","goal":"exp_buy","control":"a"}' >/dev/null || fail "create experiment"
ER=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$FSLUG/experiments/price%20test/results?since=1h")
[ "$(echo "$ER" | j '(d["winner"], [(v["variant"], v["exposed"], v["converted"]) for v in d["variants"]])')" = "('b', [('a', 40, 4), ('b', 40, 20)])" ] || fail "experiment results: $ER"
# Goals, revenue, real-time, adoption
send "{\"items\":[{\"type\":\"event\",\"name\":\"purchase\",\"url\":\"https://ex.com/checkout\",\"referrer\":\"https://news.ycombinator.com/\",\"props\":{\"revenue\":\"19.5\",\"currency\":\"usd\"},\"anon_id\":\"p1\"},
 {\"type\":\"event\",\"name\":\"purchase\",\"url\":\"https://ex.com/checkout\",\"props\":{\"revenue\":10,\"currency\":\"USD\"},\"anon_id\":\"p2\"},
 {\"type\":\"event\",\"name\":\"purchase\",\"url\":\"https://ex.com/checkout\",\"props\":{\"revenue\":\"99\",\"currency\":\"SEK\"},\"anon_id\":\"p2\"}]}" >/dev/null || fail "purchase events"
sleep 2
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$SLUG/goals" -d '{"name":"Purchase","step":"purchase","value_prop":"revenue"}' | j 'd["name"]' | grep -q Purchase || fail "create goal"
curl -s "${A[@]}" -X POST "$VAKA/api/v1/projects/$SLUG/goals" -d '{"name":"Purchase","step":"purchase"}' | grep -q 'already exists' || fail "duplicate goal"
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$SLUG/goals" -d '{"name":"Pricing","step":"pageview|path:/pricing"}' >/dev/null || fail "create goal 2"
GOALS=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/goals?since=1h")
[ "$(echo "$GOALS" | j '[(g["name"], g["conversions"]) for g in d["goals"]]')" = "[('Pricing', 2), ('Purchase', 3)]" ] || fail "goals: $GOALS"
[ "$(echo "$GOALS" | j '[r["revenue"] for g in d["goals"] if g["name"] == "Purchase" for r in g["revenue"] if r["currency"] == "USD"][0]')" = "29.5" ] || fail "goal revenue: $GOALS"
REV=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/analytics/revenue?since=1h&breakdown=referrer")
[ "$(echo "$REV" | j '[(r["currency"], float(r["revenue"]), r["conversions"]) for r in d["totals"]]')" = "[('SEK', 99.0, 1), ('USD', 29.5, 2)]" ] || fail "revenue: $REV"
echo "$REV" | j '[r["value"] for r in d["breakdown"]]' | grep -q news.ycombinator.com || fail "revenue breakdown: $REV"
curl -sf "${A[@]}" -X DELETE "$VAKA/api/v1/projects/$SLUG/goals/Pricing" >/dev/null || fail "delete goal"
RT=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/analytics/realtime")
[ "$(echo "$RT" | j 'd["visitors"] >= 2 and len(d["top_pages"]) > 0 and d["errors"] >= 1')" = "True" ] || fail "realtime: $RT"
ADOPT=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/releases/adoption?since=1d")
[ "$(echo "$ADOPT" | j 'd["series"][-1]["releases"]["1.0.0"]["share_sessions"]')" = "1.0" ] || fail "adoption: $ADOPT"
HEALTH=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/releases/health")
[ "$(echo "$HEALTH" | j 'd["releases"][0]["crash_free_sessions"]')" = "0.5" ] || fail "health: $HEALTH"
[ "$(echo "$HEALTH" | j '[r["anr_rate_sessions"] for r in d["releases"] if r["release"] == "1.0.0"][0]')" = "0.5" ] || fail "anr rate: $HEALTH"
curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/explain-spike?window=1h" | j 'd["totals"]' >/dev/null || fail spike
curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/releases/compare?base=1.0.0&target=1.1.0" | j 'len(d["issues_new_in_target"])' | grep -q 1 || fail compare

# Web sessions (GA4 definitions) and channel grouping, in a project of their own.
WS=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects" -d "{\"name\":\"websess-$RANDOM\",\"platform\":\"javascript\"}")
WS_KEY=$(echo "$WS" | j 'd["ingest_key"]'); WS_SLUG=$(echo "$WS" | j 'd["slug"]')
wsend() { curl -sf -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $WS_KEY" -H 'user-agent: Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36' -H 'content-type: application/json' -d "$1" >/dev/null; }
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$WS_SLUG/goals" -d '{"name":"Signup","step":"signup"}' >/dev/null || fail "websess goal"
T=$(date +%s)
pv() { echo "{\"type\":\"event\",\"name\":\"pageview\",\"url\":\"$1\",\"referrer\":\"$2\",\"session_id\":\"$3\",\"timestamp\":$4}"; }
eng() { echo "{\"type\":\"event\",\"name\":\"\$engagement\",\"url\":\"$1\",\"props\":{\"engaged_ms\":$2},\"session_id\":\"$3\",\"timestamp\":$4}"; }
# A: Google -> / -> /pricing, 20 s engaged (engaged). B: newsletter, 1 page, 3 s (bounce).
# C: ChatGPT, 1 page, 12 s (engaged by time). D: Google Ads click, no session id (fallback key, bounce).
# E: 1 page + the Signup goal (engaged by conversion).
wsend "{\"items\":[
 $(pv https://site.example/ https://www.google.com/ sa $((T-100))), $(pv https://site.example/pricing https://site.example/ sa $((T-90))), $(eng https://site.example/pricing 20000 sa $((T-60))),
 $(pv 'https://site.example/blog/post?utm_source=newsletter&utm_medium=email' '' sb $((T-50))), $(eng https://site.example/blog/post 3000 sb $((T-47))),
 $(pv https://site.example/ https://chatgpt.com/ sc $((T-40))), $(eng https://site.example/ 12000 sc $((T-28))),
 {\"type\":\"event\",\"name\":\"pageview\",\"url\":\"https://site.example/docs?gclid=x1\",\"anon_id\":\"d1\",\"timestamp\":$((T-20))},
 $(pv https://site.example/signup '' se $((T-10))), {\"type\":\"event\",\"name\":\"signup\",\"url\":\"https://site.example/signup\",\"session_id\":\"se\",\"timestamp\":$((T-9))}
]}" || fail "websess ingest"
sleep 2.5
WSA="$VAKA/api/v1/projects/$WS_SLUG/analytics"
WSUM=$(curl -sf "${A[@]}" "$WSA/summary?since=1h")
[ "$(echo "$WSUM" | j 'tuple(d["totals"][k] for k in ("sessions", "pageviews", "events")) + tuple(float(d["totals"][k]) for k in ("engagement_rate", "bounce_rate", "pages_per_session", "avg_session_duration_s", "avg_engagement_time_s"))')" = "(5, 6, 7, 0.6, 0.4, 1.2, 11.2, 17.5)" ] || fail "session summary: $WSUM"
[ "$(echo "$WSUM" | j 'd["previous_period"]["sessions"]')" = "0" ] || fail "session summary previous: $WSUM"
WCH=$(curl -sf "${A[@]}" "$WSA/breakdown?dimension=channel&since=1h")
[ "$(echo "$WCH" | j 'sorted((r["value"], r["sessions"], float(r["bounce_rate"])) for r in d["rows"])')" = "[('AI Assistants', 1, 0.0), ('Direct', 1, 0.0), ('Email', 1, 1.0), ('Organic Search', 1, 0.0), ('Paid Search', 1, 1.0)]" ] || fail "channel breakdown: $WCH"
# Session-scoped: A's second pageview (internal referrer) still counts for Organic Search.
[ "$(echo "$WCH" | j '[(r["pageviews"], float(r["pages_per_session"]), float(r["avg_session_duration_s"])) for r in d["rows"] if r["value"] == "Organic Search"][0]')" = "(2, 2.0, 40.0)" ] || fail "channel session scope: $WCH"
WSRC=$(curl -sf "${A[@]}" "$WSA/breakdown?dimension=source&since=1h")
[ "$(echo "$WSRC" | j '[(r["value"], r["pageviews"]) for r in d["rows"] if r["value"] == "google.com"]')" = "[('google.com', 2)]" ] || fail "source session scope: $WSRC"
WEN=$(curl -sf "${A[@]}" "$WSA/breakdown?dimension=entry_page&since=1h")
[ "$(echo "$WEN" | j 'sorted((r["value"], r["sessions"]) for r in d["rows"])')" = "[('/', 2), ('/blog/post', 1), ('/docs', 1), ('/signup', 1)]" ] || fail "entry pages: $WEN"
WEX=$(curl -sf "${A[@]}" "$WSA/breakdown?dimension=exit_page&since=1h")
[ "$(echo "$WEX" | j 'sorted((r["value"], r["sessions"]) for r in d["rows"])')" = "[('/', 1), ('/blog/post', 1), ('/docs', 1), ('/pricing', 1), ('/signup', 1)]" ] || fail "exit pages: $WEX"
WP=$(curl -sf "${A[@]}" "$WSA/breakdown?dimension=path&since=1h")
[ "$(echo "$WP" | j 'sorted((r["value"], float(r["avg_time_on_page_s"])) for r in d["rows"])')" = "[('/', 6.0), ('/blog/post', 3.0), ('/docs', 0.0), ('/pricing', 20.0), ('/signup', 0.0)]" ] || fail "time on page: $WP"
# Filters on session dimensions keep whole sessions.
[ "$(curl -sf "${A[@]}" "$WSA/summary?since=1h&filter=channel:Organic%20Search" | j '(d["totals"]["sessions"], d["totals"]["pageviews"])')" = "(1, 2)" ] || fail "channel filter"
[ "$(curl -sf "${A[@]}" "$WSA/summary?since=1h&filter=entry_page:/" | j '(d["totals"]["sessions"], d["totals"]["pageviews"])')" = "(2, 3)" ] || fail "entry_page filter"
[ "$(curl -sf "${A[@]}" "$WSA/summary?since=1h&filter=channel:!Direct" | j 'd["totals"]["sessions"]')" = "4" ] || fail "negated channel filter"
[ "$(curl -sf "${A[@]}" "$WSA/summary?since=1h&filter=path:/pricing" | j '(d["totals"]["sessions"], float(d["totals"]["pages_per_session"]))')" = "(1, 2.0)" ] || fail "event filter keeps whole sessions"
WTS=$(curl -sf "${A[@]}" "$WSA/timeseries?since=1h&interval=15m&fill=true")
[ "$(echo "$WTS" | j '(sum(r["sessions"] for r in d["series"]), all("bounce_rate" in r for r in d["series"]))')" = "(5, True)" ] || fail "session timeseries: $WTS"
# Funnels and step filters can use the event-level channel.
[ "$(curl -sf "${A[@]}" "$WSA/funnel?since=1h&step=pageview%7Cchannel:Organic%20Search&step=pageview%7Cpath:/pricing" | j '[s["count"] for s in d["steps"]]')" = "[1, 1]" ] || fail "channel funnel step"
WM=(-H "authorization: Bearer $TOKEN" -H 'content-type: application/json' -H 'accept: application/json, text/event-stream')
curl -sf "${WM[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"analytics_breakdown\",\"arguments\":{\"project\":\"$WS_SLUG\",\"dimension\":\"channel\",\"filters\":{\"channel\":\"Email\"}}}}" \
  | j '[(r["value"], r["sessions"]) for r in d["result"]["structuredContent"]["rows"]]' | grep -qx "\[('Email', 1)\]" || fail mcp-channel-breakdown

# Source maps (and, with ARTIFACT_DIR set, S3: local copies are deleted so the server must fetch them)
SMAP='{"version":3,"file":"app.js","sources":["src/checkout/pay.ts"],"sourcesContent":["export function pay() {\n  throw new Error(\"declined\");\n}"],"names":["pay"],"mappings":"AAAA;AACE"}'
SMF=$(mktemp); echo "$SMAP" > "$SMF"
curl -sf -H "authorization: Bearer $TOKEN" -X POST "$VAKA/api/v1/projects/$SLUG/artifacts" -F kind=sourcemap -F release=3.0.0 -F name=/assets/app.js -F "file=@$SMF" | j 'd["artifacts"][0]["name"]' | grep -q '/assets/app.js' || fail "sourcemap upload"
if [ -n "${ARTIFACT_DIR:-}" ]; then find "$ARTIFACT_DIR" -type f -delete; fi
send '{"items":[{"type":"error","release":"3.0.0","exception":{"type":"Error","value":"declined","stacktrace":[{"function":"a","abs_path":"https://ex.com/assets/app.js","lineno":2,"colno":3,"in_app":true}]}}]}' >/dev/null
sleep 2
SMI=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/issues?since=1h&release=3.0.0" | j 'd["issues"][0]["short_id"]')
curl -sf "${A[@]}" "$VAKA/api/v1/issues/$SMI" | j 'd["latest_event"]["exceptions"][0]["stacktrace"][0]["filename"]' | grep -q 'src/checkout/pay.ts' || fail "source map symbolication: $(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$SMI" | j 'd["latest_event"]["exceptions"][0]["stacktrace"]')"

# Ownership rules + suspect commits
printf -v RULES 'src/** #web\\nsrc/checkout/** %s\\ntype:TimeoutError #ops\\n' "$EMAIL"
curl -sf "${A[@]}" -X PUT "$VAKA/api/v1/projects/$SLUG/ownership" -d "{\"rules\":\"$RULES\"}" | j 'd["rules"]' | grep -q 3 || fail "ownership put"
curl -s "${A[@]}" -X PUT "$VAKA/api/v1/projects/$SLUG/ownership" -d '{"rules":"nobody-owns-this"}' | grep -q 'no owners' || fail "ownership validation"
curl -sf "${A[@]}" -X PUT "$VAKA/api/v1/projects/$SLUG/releases/2.0.0/commits" -d '{"repository":"https://github.com/acme/shop","commits":[
 {"sha":"c0ffee1","message":"Docs","author_name":"Bo","files":["README.md"]},
 {"sha":"deadbee","message":"Refactor cart totals\n\nlonger body","author_name":"Ada","author_email":"ada@x.se","timestamp":1700000000,"files":["src/checkout/cart.ts","src/checkout/total.ts"]}]}' | j 'd["commits"]' | grep -q 2 || fail "set commits"
send '{"items":[{"type":"error","release":"2.0.0","exception":{"type":"RangeError","value":"bad total","stacktrace":[{"function":"total","abs_path":"webpack:///./src/checkout/total.ts","filename":"src/checkout/total.ts","lineno":4,"in_app":true},{"function":"render","abs_path":"webpack:///./src/ui/app.ts","filename":"src/ui/app.ts","lineno":9,"in_app":true}]}}]}' >/dev/null
sleep 2
OWNED=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/issues?since=1h&query=RangeError" | j '[i for i in d["issues"] if i["title"].startswith("RangeError")][0]["short_id"]')
OI=$(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$OWNED")
[ "$(echo "$OI" | j 'd["owners"]')" = "['$EMAIL']" ] || fail "owners: $(echo "$OI" | j 'd["owners"]')"
[ "$(echo "$OI" | j 'd["assignee"]')" = "$EMAIL" ] || fail "auto-assign"
[ "$(echo "$OI" | j 'd["suspect_commits"][0]["sha"]')" = "deadbee" ] || fail "suspect commits: $(echo "$OI" | j 'd["suspect_commits"]')"
echo "$OI" | j 'd["suspect_commits"][0]["url"]' | grep -q 'github.com/acme/shop/commit/deadbee' || fail "commit url"
[ "$(echo "$OI" | j 'len(d["suspect_commits"])')" = "1" ] || fail "unrelated commit suspected"

# Source links, fix context, issue links, fix-by-commit
curl -sf "${A[@]}" -X PUT "$VAKA/api/v1/projects/$SLUG/code-mappings" -d '{"mappings":[{"stack_root":"src/","source_root":"web/src/","repository":"https://github.com/acme/shop","default_branch":"main"}]}' | j 'len(d["mappings"])' | grep -q 1 || fail "code mappings"
OI=$(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$OWNED")
[ "$(echo "$OI" | j 'd["latest_event"]["exceptions"][0]["stacktrace"][0]["source"]["url"]')" = "https://github.com/acme/shop/blob/c0ffee1/web/src/checkout/total.ts#L4" ] || fail "source link: $(echo "$OI" | j 'd["latest_event"]["exceptions"][0]["stacktrace"][0]')"
FIX=$(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$OWNED/fix-context")
[ "$(echo "$FIX" | j 'd["suggested"]["commit_trailer"]')" = "Fixes $OWNED" ] || fail "fix context: $FIX"
[ "$(echo "$FIX" | j 'd["exceptions"][0]["in_app_frames"][0]["source"]["path"]')" = "web/src/checkout/total.ts" ] || fail "fix context frames: $FIX"
[ "$(echo "$FIX" | j 'd["suspect_commits"][0]["sha"]')" = "deadbee" ] || fail "fix context suspects"
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/issues/$OWNED/links" -d '{"url":"https://github.com/acme/shop/pull/7","title":"Fix total"}' | j 'd["links"][0]["kind"]' | grep -q pull_request || fail "issue link"
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$SLUG/ownership/apply" | j 'd["checked"]' >/dev/null || fail "ownership apply"
FBC=$(curl -sf "${A[@]}" -X PUT "$VAKA/api/v1/projects/$SLUG/releases/2.0.1/commits" -d "{\"repository\":\"https://github.com/acme/shop\",\"commits\":[{\"sha\":\"f1x0000\",\"message\":\"Guard totals\\n\\nFixes $OWNED\",\"files\":[\"src/checkout/total.ts\"]}]}")
[ "$(echo "$FBC" | j 'd["resolved_issues"]')" = "['$OWNED']" ] || fail "fix-by-commit: $FBC"
OI=$(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$OWNED")
[ "$(echo "$OI" | j '(d["status"], d["resolved_in_release"], len(d["links"]))')" = "('resolved', '2.0.1', 2)" ] || fail "fix-by-commit issue: $(echo "$OI" | j '(d["status"], d["resolved_in_release"], d["links"])')"
RANGE_ERR='{"type":"RangeError","value":"bad total","stacktrace":[{"function":"total","abs_path":"webpack:///./src/checkout/total.ts","filename":"src/checkout/total.ts","lineno":4,"in_app":true},{"function":"render","abs_path":"webpack:///./src/ui/app.ts","filename":"src/ui/app.ts","lineno":9,"in_app":true}]}'
send "{\"items\":[{\"type\":\"error\",\"release\":\"2.0.0\",\"exception\":$RANGE_ERR}]}" >/dev/null
sleep 2
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$OWNED" | j 'd["status"]')" = "resolved" ] || fail "event from an older release regressed the issue"
send "{\"items\":[{\"type\":\"error\",\"release\":\"2.0.2\",\"exception\":$RANGE_ERR}]}" >/dev/null
sleep 2
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$OWNED" | j 'd["status"]')" = "open" ] || fail "event from a newer release did not regress the issue"

# Slack alerts and digests, delivered to a local receiver
HOOKS=$(mktemp); HOOK_PORT=${HOOK_PORT:-18099}
python3 -c '
import http.server, sys
class H(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers["content-length"] or 0))
        event = (self.headers.get("x-vaka-event") or "-").encode()
        open(sys.argv[1], "ab").write(self.path.encode() + b" " + event + b" " + body + b"\n")
        if self.path.startswith("/fail"):
            self.send_response(500); self.end_headers(); self.wfile.write(b"boom"); return
        self.send_response(200); self.end_headers()
        if self.path.startswith("/gh/") and self.path.endswith("/issues"):
            self.wfile.write(b"{\"html_url\": \"https://github.com/acme/shop/issues/1\", \"number\": 1}")
        else:
            self.wfile.write(b"ok")
    def do_GET(self):
        # Targets for HTTP monitors: /up answers 200 "healthy", anything else 503.
        open(sys.argv[1], "ab").write(b"GET " + self.path.encode() + b" " + (self.headers.get("traceparent") or "-").encode() + b" " + (self.headers.get("x-token") or "-").encode() + b"\n")
        ok = self.path.startswith("/up")
        self.send_response(200 if ok else 503); self.end_headers(); self.wfile.write(b"healthy" if ok else b"down")
    def log_message(self, *a): pass
http.server.HTTPServer(("127.0.0.1", int(sys.argv[2])), H).serve_forever()
' "$HOOKS" "$HOOK_PORT" & HOOK_PID=$!
trap 'kill $HOOK_PID 2>/dev/null || true' EXIT
sleep 0.5
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/alert-rules" -d "{\"project\":\"$SLUG\",\"trigger\":\"new_issue\",\"channel\":\"slack\",\"target\":\"http://127.0.0.1:$HOOK_PORT/slack\"}" >/dev/null || fail "slack rule"
send '{"items":[{"type":"error","release":"2.0.0","exception":{"type":"SlackTestError","value":"for slack","stacktrace":[{"function":"total","filename":"src/checkout/total.ts","lineno":7,"in_app":true}]}}]}' >/dev/null
DIGEST=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/alert-rules" -d "{\"project\":\"$SLUG\",\"trigger\":\"digest\",\"channel\":\"webhook\",\"target\":\"http://127.0.0.1:$HOOK_PORT/digest\"}" | j 'd["id"]')
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/alert-rules/$DIGEST/test" >/dev/null || fail "digest test"
grep '^/digest ' "$HOOKS" | grep -q '"top_issues"' || fail "digest payload: $(cat "$HOOKS")"
grep '^/digest ' "$HOOKS" | grep -q "\"slug\":\"$SLUG\"" || fail "digest project"
for i in $(seq 1 10); do grep -q '^/slack ' "$HOOKS" && break; sleep 0.5; done
grep '^/slack ' "$HOOKS" | grep -q 'New issue' || fail "slack alert: $(cat "$HOOKS")"
grep '^/slack ' "$HOOKS" | grep -q "owners $EMAIL" || fail "slack owners: $(cat "$HOOKS")"

# SMS alerts (CI points VAKA_SMS_API_URL at the receiver and sets SMS_PATH)
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/alert-rules" -d '{"trigger":"new_issue","channel":"sms","target":"0701234567"}' >/dev/null && fail "sms accepted a non-E.164 number"
SMS=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/alert-rules" -d "{\"project\":\"$SLUG\",\"trigger\":\"new_issue\",\"channel\":\"sms\",\"target\":\"+46 70 123 45 67\"}") || fail "sms rule"
[ "$(echo "$SMS" | j 'd["max_per_hour"]')" = "10" ] || fail "sms default max_per_hour: $SMS"
if [ -n "${SMS_PATH:-}" ]; then
  curl -sf "${A[@]}" -X POST "$VAKA/api/v1/alert-rules/$(echo "$SMS" | j 'd["id"]')/test" >/dev/null || fail "sms test"
  grep "^$SMS_PATH " "$HOOKS" | grep -q 'Vaka+Test+alert' || fail "sms delivery: $(grep -v '^/digest' "$HOOKS" | tail -c 600)"
  grep "^$SMS_PATH " "$HOOKS" | grep -q '%2B46701234567' || fail "sms number"
fi

# Anomaly detection and digests (own project): three quiet weeks, then a burst today
APROJ=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects" -d "{\"name\":\"$SLUG-anomaly\",\"platform\":\"javascript\"}")
AKEY=$(echo "$APROJ" | j 'd["ingest_key"]'); ASLUG=$(echo "$APROJ" | j 'd["slug"]')
AITEMS=$(python3 - <<'PY'
import json, time
t = int(time.time())
items = []
def err(ts, kind, release):
    return {"type": "error", "release": release, "timestamp": ts, "exception": {"type": kind, "value": "boom", "stacktrace": [{"function": kind.lower(), "filename": "a.ts", "lineno": 1, "in_app": True}]}}
for k in (1, 2, 3):
    base = t - k * 7 * 86400 - 20 * 3600
    items += [err(base + i, "AnomSteady", "r1") for i in range(2)]
    items += [{"type": "event", "name": "pageview", "url": "https://anom.example.com/", "timestamp": base + i} for i in range(60)]
    items += [{"type": "session", "session_id": f"as-{k}-{i}", "status": "exited", "release": "r1", "started": base + i, "timestamp": base + i + 5} for i in range(30)]
now = t - 600
items += [err(now + i, "AnomBurst", "r2") for i in range(40)]
items += [err(now, "AnomSteady", "r2") for i in range(2)]
items += [{"type": "event", "name": "pageview", "url": "https://anom.example.com/", "timestamp": now + i} for i in range(5)]
items += [{"type": "session", "session_id": f"as-0-{i}", "status": "crashed" if i < 10 else "exited", "release": "r2", "started": now + i, "timestamp": now + i + 5} for i in range(30)]
items += [{"type": "session", "session_id": f"as-0-r1-{i}", "status": "exited", "release": "r1", "started": now + i, "timestamp": now + i + 5} for i in range(30)]
print(json.dumps({"items": items}))
PY
)
curl -sf -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $AKEY" -H 'content-type: application/json' -d "$AITEMS" >/dev/null || fail "anomaly items"
sleep 2
AN=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$ASLUG/anomalies?window=24h")
[ "$(echo "$AN" | j 'sorted({a["metric"] for a in d["anomalies"]} & {"errors", "issue_errors", "crash_free_sessions", "release_crash_free", "pageviews"})')" = "['crash_free_sessions', 'errors', 'issue_errors', 'pageviews', 'release_crash_free']" ] || fail "anomalies: $AN"
[ "$(echo "$AN" | j '[a["subject"]["title"].split(":")[0] for a in d["anomalies"] if a["metric"] == "issue_errors"]')" = "['AnomBurst']" ] || fail "issue anomaly: $AN"
echo "$AN" | j 'd["baseline"]' | grep -q '3 weeks' || fail "anomaly baseline: $AN"
echo "$AN" | j '[a["next_tool"]["tool"] for a in d["anomalies"] if a["metric"] == "errors"][0]' | grep -q explain_spike || fail "anomaly next tool"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/anomalies?window=9d" -o /dev/null -w '%{http_code}' || true)" != "200" ] || fail "anomaly window validation"
PV=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$ASLUG/digest/preview")
[ "$(echo "$PV" | j '(d["narrative_source"], d["title"], "Unusual:" in d["text"])')" = "('template', 'Vaka daily digest', True)" ] || fail "digest preview: $PV"
curl -s "${A[@]}" -X POST "$VAKA/api/v1/alert-rules" -d "{\"project\":\"$ASLUG\",\"trigger\":\"digest\",\"channel\":\"webhook\",\"target\":\"http://127.0.0.1:1/x\",\"schedule\":{\"timezone\":\"Mars/Base\"}}" | grep -q 'unknown time zone' || fail "schedule validation"
ADIG=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/alert-rules" -d "{\"project\":\"$ASLUG\",\"trigger\":\"digest\",\"channel\":\"webhook\",\"target\":\"http://127.0.0.1:$HOOK_PORT/anomaly-digest\",\"schedule\":{\"frequency\":\"weekly\",\"weekday\":\"monday\",\"hour\":9,\"timezone\":\"Europe/Stockholm\"}}")
[ "$(echo "$ADIG" | j 'd["schedule"]["timezone"]')" = "Europe/Stockholm" ] || fail "digest schedule: $ADIG"
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/alert-rules/$(echo "$ADIG" | j 'd["id"]')/test" >/dev/null || fail "anomaly digest test"
grep '^/anomaly-digest ' "$HOOKS" | grep -q '"issue_errors"' || fail "anomaly digest payload: $(grep '^/anomaly-digest ' "$HOOKS")"
grep '^/anomaly-digest ' "$HOOKS" | grep -q '"title":"Vaka weekly digest"' || fail "weekly digest title"
grep '^/anomaly-digest ' "$HOOKS" | grep -q '"narrative":"' || fail "digest narrative"

# Session timelines and crash precursors
T1=$(date +%s)
send "{\"items\":[
 {\"type\":\"session\",\"session_id\":\"tl-1\",\"status\":\"crashed\",\"release\":\"5.0.0\",\"started\":$((T1-5)),\"timestamp\":$((T1-1))},
 {\"type\":\"event\",\"name\":\"pageview\",\"url\":\"https://ex.com/cart\",\"session_id\":\"tl-1\",\"timestamp\":$((T1-4))},
 {\"type\":\"event\",\"name\":\"add_to_cart\",\"props\":{\"sku\":\"a1\"},\"session_id\":\"tl-1\",\"timestamp\":$((T1-3))},
 {\"type\":\"error\",\"release\":\"5.0.0\",\"session_id\":\"tl-1\",\"fatal\":true,\"timestamp\":$((T1-1)),\"breadcrumbs\":[{\"category\":\"fetch\",\"message\":\"POST /api/pay 502\",\"level\":\"warn\",\"timestamp\":$((T1-2))}],
  \"exception\":{\"type\":\"PayError\",\"value\":\"gateway\",\"stacktrace\":[{\"function\":\"pay\",\"filename\":\"src/pay.ts\",\"lineno\":3,\"in_app\":true}]}}]}" >/dev/null
sleep 2
TL=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/sessions/tl-1/timeline")
[ "$(echo "$TL" | j '[e["kind"] for e in d["timeline"]]')" = "['session_start', 'pageview', 'event', 'breadcrumb', 'crash', 'session_end']" ] || fail "session timeline: $TL"
echo "$TL" | j '[e["title"] for e in d["timeline"] if e["kind"] == "breadcrumb"][0]' | grep -q '^http: POST /api/pay 502' || fail "breadcrumb normalization: $TL"
PAYI=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/issues?since=1h&query=PayError" | j 'd["issues"][0]["short_id"]')
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$PAYI" | j '[e["kind"] for e in d["timeline_before_crash"]][-2:]')" = "['breadcrumb', 'crash']" ] || fail "timeline before crash"
PRE=$(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$PAYI/precursors?minutes=5")
[ "$(echo "$PRE" | j 'sorted(s["step"] for s in d["steps"])')" = "['add_to_cart', 'pageview /cart']" ] || fail "precursors: $PRE"
echo "$PRE" | j 'd["breadcrumbs"][0]["breadcrumb"]' | grep -q 'http: POST /api/pay 502' || fail "precursor breadcrumbs: $PRE"

# Performance tracing
SPANS=$(python3 - <<'PY'
import json, time
now = int(time.time() * 1000)
items = []
for rel, base, dur in (("p1", now - 600_000, 100), ("p2", now - 300_000, 300)):
    for n in range(25):
        tid = f"{rel}{n:030d}"
        st = base + n * 1000
        items.append({"type": "span", "trace_id": tid, "span_id": f"{n:016d}", "name": f"GET /api/carts/{1000 + n}", "op": "http.server", "release": rel,
                      "start_timestamp": st, "duration_ms": dur + n, "http": {"method": "GET", "status_code": 500 if n == 0 else 200}})
        items.append({"type": "span", "trace_id": tid, "span_id": f"{n:015d}d", "parent_span_id": f"{n:016d}", "name": "SELECT carts", "op": "db", "release": rel,
                      "start_timestamp": st + 5, "duration_ms": dur * 0.8})
        items.append({"type": "span", "trace_id": f"w{rel}{n:029d}", "name": "/checkout/42", "op": "web.vitals", "transaction": "/checkout/42", "release": rel,
                      "start_timestamp": st, "duration_ms": 0, "measurements": {"lcp": 2000 if rel == "p1" else 4500, "cls": 0.05, "inp": 120}})
    items.append({"type": "span", "trace_id": f"s{rel}" + "0" * 29, "name": "app start", "op": "app.start.cold", "release": rel, "start_timestamp": base, "duration_ms": 800})
items.append({"type": "error", "release": "p2", "trace_id": "p2" + "0" * 30, "exception": {"type": "CartError", "value": "slow cart", "stacktrace": [{"function": "cart", "filename": "cart.rs", "lineno": 1, "in_app": True}]}})
print(json.dumps({"items": items}))
PY
)
[ "$(send "$SPANS" | j 'd["accepted"]')" = "153" ] || fail "span ingest"
curl -s -X POST "$VAKA/ingest/v1/spans" -H "x-vaka-key: $KEY" -H 'content-type: application/json' -d '[{"trace_id":"","name":"x"}]' | grep -q 'trace_id' || fail "span validation"
sleep 2
PERF="$VAKA/api/v1/projects/$SLUG/performance"
SUM=$(curl -sf "${A[@]}" "$PERF/summary?since=1h")
[ "$(echo "$SUM" | j '[(t["transaction"], t["count"]) for t in d["transactions"] if t["op"] == "http.server"]')" = "[('GET /api/carts/:id', 50)]" ] || fail "perf summary: $SUM"
EP=$(curl -sf "${A[@]}" "$PERF/endpoints?since=1h")
[ "$(echo "$EP" | j '(d["endpoints"][0]["endpoint"], d["endpoints"][0]["server_errors"])')" = "('GET /api/carts/:id', 2)" ] || fail "slow endpoints: $EP"
curl -sf "${A[@]}" "$PERF/app-start?since=1h" | j 'sorted((a["release"], a["start_type"], a["count"]) for a in d["app_starts"])' | grep -q "('p1', 'cold', 1)" || fail "app start"
WV=$(curl -sf "${A[@]}" "$PERF/web-vitals?since=1h&release=p2")
[ "$(echo "$WV" | j '[(m["metric"], m["rating"]) for m in d["overall"]]')" = "[('cls', 'good'), ('inp', 'good'), ('lcp', 'poor')]" ] || fail "web vitals: $WV"
[ "$(echo "$WV" | j 'd["pages"][0]["page"]')" = "/checkout/:id" ] || fail "web vitals pages: $WV"
TID=$(curl -sf "${A[@]}" "$PERF/traces?since=1h&op=http.server&limit=1" | j 'd["traces"][0]["trace_id"]')
[ "$TID" = "p2000000000000000000000000000024" ] || fail "slow traces: $TID"
TR=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/traces/$TID")
[ "$(echo "$TR" | j '[(s["op"], s["depth"]) for s in d["spans"]]')" = "[('http.server', 0), ('db', 1)]" ] || fail "trace tree: $TR"
curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/traces/p2000000000000000000000000000000" | j 'd["errors"][0]["title"]' | grep -q CartError || fail "trace errors"
BD=$(curl -sf "${A[@]}" "$PERF/breakdown?since=1h&transaction=GET%20/api/carts/:id")
[ "$(echo "$BD" | j '(d["spans"][0]["op"], d["spans"][0]["per_transaction"])')" = "('db', 1.0)" ] || fail "span breakdown: $BD"
CMP=$(curl -sf "${A[@]}" "$PERF/compare?base=p1&target=p2")
[ "$(echo "$CMP" | j '(d["regressed"], [r["transaction"] for r in d["regressions"]], [v["metric"] for v in d["web_vitals"] if v["regressed"]])')" = "(True, ['GET /api/carts/:id'], ['lcp'])" ] || fail "compare performance: $CMP"
# Span insights (own project): N+1 and slow queries, a flaky payments API, a cache, a queue
XPROJ=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects" -d "{\"name\":\"$SLUG-perf\",\"platform\":\"node\"}")
XKEY=$(echo "$XPROJ" | j 'd["ingest_key"]'); XSLUG=$(echo "$XPROJ" | j 'd["slug"]')
XSPANS=$(python3 - <<'PY'
import json, time
now = int(time.time() * 1000)
items = []
def span(**kw):
    kw.setdefault("type", "span"); kw.setdefault("release", "x1"); items.append(kw)
for i in range(10):
    tid, root, st = f"{i:032x}", f"{i:015x}r", now - 1_200_000 + i * 30_000
    span(trace_id=tid, span_id=root, name=f"GET /orders/{i}", op="http.server", start_timestamp=st, duration_ms=2500, http={"method": "GET", "status_code": 200})
    kid = lambda n, **kw: span(trace_id=tid, span_id=f"{i:08x}{n:08x}", parent_span_id=root, **kw)
    kid(1, name="SELECT orders", op="db", start_timestamp=st + 5, duration_ms=20, attributes={"db.system": "postgresql", "db.statement": f"SELECT * FROM orders WHERE id = {i}"})
    for k in range(6):
        kid(10 + k, name="SELECT items", op="db", start_timestamp=st + 30 + k * 13, duration_ms=12, attributes={"db.system": "postgresql", "db.statement": f"SELECT * FROM items WHERE order_id = {i} AND sku = 'sku-{k}'"})
    if i < 3:
        kid(20, name="SELECT invoices", op="db", start_timestamp=st + 120, duration_ms=1500, attributes={"db.system": "postgresql", "db.statement": f"SELECT sum(total) FROM invoices WHERE customer = 'c{i}'"})
    for k in range(3):
        kid(30 + k, name=f"POST https://api.payments.example/v1/charges/{1000 + k}", op="http.client", start_timestamp=st + 1700 + k * 210, duration_ms=200,
            status="error" if (i, k) == (0, 2) else "ok", http={"method": "POST", "status_code": 503 if (i, k) == (0, 2) else 200})
    kid(40, name="cache.get", op="cache.get", start_timestamp=st + 2400, duration_ms=1, attributes={"cache.key": f"user:{i}:profile", "cache.hit": i % 2 == 0, "cache.item_size": 512})
    if i % 2:
        kid(41, name="cache.put", op="cache.put", start_timestamp=st + 2402, duration_ms=2, attributes={"cache.key": f"user:{i}:profile"})
    kid(50, name="emails publish", op="queue.publish", start_timestamp=st + 2410, duration_ms=2, attributes={"messaging.system": "rabbitmq", "messaging.destination.name": "emails"})
    span(trace_id=tid, span_id=f"{i:08x}{51:08x}", parent_span_id=f"{i:08x}{50:08x}", name="emails process", op="queue.process", start_timestamp=st + 2710, duration_ms=50,
         status="error" if i == 9 else "ok", attributes={"messaging.system": "rabbitmq", "messaging.destination.name": "emails"})
print(json.dumps({"items": items}))
PY
)
XN=$(echo "$XSPANS" | j 'len(d["items"])')
[ "$(curl -sf -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $XKEY" -H 'content-type: application/json' -d "$XSPANS" | j 'd["accepted"]')" = "$XN" ] || fail "insight span ingest"
sleep 2
XP="$VAKA/api/v1/projects/$XSLUG/performance"
DBQ=$(curl -sf "${A[@]}" "$XP/db-queries?since=1h")
[ "$(echo "$DBQ" | j '(d["queries"][0]["query"], d["queries"][0]["count"], d["total"]["count"])')" = "('SELECT sum(total) FROM invoices WHERE customer = ?', 3, 73)" ] || fail "db queries: $DBQ"
[ "$(echo "$DBQ" | j '[(q["count"], q["calls_per_trace"], q["db_system"]) for q in d["queries"] if "items" in q["query"]]')" = "[(60, 6.0, 'postgresql')]" ] || fail "db queries n+1: $DBQ"
[ "$(curl -sf "${A[@]}" "$XP/db-queries?since=1h&transaction=GET%20/orders/:id&query=ITEMS" | j 'len(d["queries"])')" = "1" ] || fail "db queries filters"
HD=$(curl -sf "${A[@]}" "$XP/http-dependencies?since=1h")
[ "$(echo "$HD" | j '[(x["host"], x["count"], x["server_errors"], x["calls_per_trace"]) for x in d["dependencies"]]')" = "[('api.payments.example', 30, 1, 3.0)]" ] || fail "http dependencies: $HD"
curl -sf "${A[@]}" "$XP/http-dependencies?since=1h&group_by=route" | j 'd["dependencies"][0]["route"]' | grep -qx 'POST /v1/charges/:id' || fail "http dependencies by route"
CS=$(curl -sf "${A[@]}" "$XP/caches?since=1h")
[ "$(echo "$CS" | j '(d["overall"]["hits"], d["overall"]["misses"], d["overall"]["hit_rate"], d["overall"]["writes"], d["keys"][0]["key_pattern"], d["keys"][0]["avg_item_size_bytes"])')" = "(5, 5, 0.5, 5, 'user:*:profile', 512.0)" ] || fail "cache stats: $CS"
QS=$(curl -sf "${A[@]}" "$XP/queues?since=1h")
[ "$(echo "$QS" | j '[(q["destination"], q["system"], q["published"], q["processed"], q["failed"], q["wait_avg_ms"]) for q in d["queues"]]')" = "[('emails', 'rabbitmq', 10, 10, 1, 300.0)]" ] || fail "queue stats: $QS"
curl -sf "${A[@]}" -H 'accept: application/json, text/event-stream' -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"db_queries\",\"arguments\":{\"project\":\"$XSLUG\",\"since\":\"1h\",\"sort\":\"per_trace\",\"limit\":1}}}" | j 'd["result"]["structuredContent"]["queries"][0]["calls_per_trace"]' | grep -qx 6.0 || fail mcp-db-queries

# Automatic performance issues: the spans above plus N+1 API calls, a render-blocking script and main-thread I/O
XMORE=$(python3 - <<'PY'
import json, time
now = int(time.time() * 1000) - 600_000
items = [
  {"type": "span", "trace_id": "f" * 32, "span_id": "p0", "name": "/shop", "op": "pageload", "transaction": "/shop", "start_timestamp": now, "duration_ms": 4000, "measurements": {"fcp": 3000}},
  {"type": "span", "trace_id": "f" * 32, "span_id": "p1", "parent_span_id": "p0", "name": "https://cdn.example.com/app.3f9a1c2b.js", "op": "resource.script", "start_timestamp": now + 100,
   "duration_ms": 1500, "attributes": {"resource.render_blocking_status": "blocking"}},
  {"type": "span", "trace_id": "e" * 32, "span_id": "h0", "name": "GET /catalog", "op": "http.server", "start_timestamp": now, "duration_ms": 400},
  {"type": "span", "trace_id": "d" * 32, "span_id": "m0", "name": "MainActivity", "op": "ui.load", "start_timestamp": now, "duration_ms": 300},
  {"type": "span", "trace_id": "d" * 32, "span_id": "m1", "parent_span_id": "m0", "name": "read config.json", "op": "file.read", "start_timestamp": now + 10, "duration_ms": 40,
   "attributes": {"thread.name": "main"}},
]
for n in range(6):
    items.append({"type": "span", "trace_id": "e" * 32, "span_id": f"h{n + 1}", "parent_span_id": "h0", "name": f"GET https://api.products.example/v1/products/{n + 1}",
                  "op": "http.client", "start_timestamp": now + 5 + n, "duration_ms": 50, "http": {"method": "GET", "status_code": 200}})
print(json.dumps({"items": items}))
PY
)
curl -sf -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $XKEY" -H 'content-type: application/json' -d "$XMORE" >/dev/null || fail "perf issue spans"
sleep 2
DET=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$XSLUG/performance/issues/detect" -d '{"since":"1h"}')
[ "$(echo "$DET" | j '(d["dry_run"], sorted(set(f["detector"] for f in d["findings"])), d["findings_total"])')" = "(True, ['consecutive_http', 'main_thread_io', 'n_plus_one_db', 'n_plus_one_http', 'render_blocking_asset', 'slow_db_query'], 26)" ] || fail "perf detect dry run: $DET"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$XSLUG/issues?since=1h&kind=performance" | j 'len(d["issues"])')" = "0" ] || fail "dry run created issues"
DET=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$XSLUG/performance/issues/detect" -d '{"since":"1h","dry_run":false}')
[ "$(echo "$DET" | j 'sorted((i["detector"], i["occurrences"], i["change"]) for i in d["issues"])')" = "[('consecutive_http', 10, 'new'), ('main_thread_io', 1, 'new'), ('n_plus_one_db', 10, 'new'), ('n_plus_one_http', 1, 'new'), ('render_blocking_asset', 1, 'new'), ('slow_db_query', 3, 'new')]" ] || fail "perf detect: $DET"
# Scanning the same window again finds nothing new (each trace counts once per detector).
[ "$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$XSLUG/performance/issues/detect" -d '{"since":"1h","dry_run":false}' | j 'd["findings_total"]')" = "0" ] || fail "perf detect dedup"
PIS=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$XSLUG/issues?since=1h&kind=performance&sort=events")
[ "$(echo "$PIS" | j '[(i["kind"], i["events_in_window"], i["culprit"]) for i in d["issues"]][:2]')" = "[('performance', 10, 'GET /orders/:id'), ('performance', 10, 'GET /orders/:id')]" ] || fail "perf issue list: $PIS"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$XSLUG/issues?since=1h&kind=error" | j 'len(d["issues"])')" = "0" ] || fail "issue kind filter"
N1=$(echo "$PIS" | j '[i["short_id"] for i in d["issues"] if i["title"].startswith("N+1 query")][0]')
N1I=$(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$N1")
[ "$(echo "$N1I" | j '(d["detector"], d["times_seen"], d["level"], d["offender"], len(d["latest_occurrence"]["spans"]), d["stats"]["occurrences"])')" = "('n_plus_one_db', 10, 'warning', 'SELECT * FROM items WHERE order_id = ? AND sku = ?', 6, 10)" ] || fail "perf issue: $N1I"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$N1/events?limit=3" | j 'len(d["occurrences"])')" = "3" ] || fail "perf issue occurrences"
curl -sf "${A[@]}" "$VAKA/api/v1/issues/$N1/fix-context" | j '(d["detector"], d["suggested"]["commit_trailer"])' | grep -q "('n_plus_one_db', 'Fixes $N1')" || fail "perf fix context"
curl -sf "${A[@]}" "$VAKA/api/v1/projects/$XSLUG/issues?since=1h&kind=performance" | grep -q 'Render-blocking asset: https://cdn.example.com/app.\*.js' || fail "render-blocking asset title"
curl -sf "${A[@]}" -H 'accept: application/json, text/event-stream' -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"detect_performance_issues\",\"arguments\":{\"project\":\"$XSLUG\"}}}" | j 'd["result"]["structuredContent"]["dry_run"]' | grep -qx True || fail mcp-detect-perf
[ "$(curl -s -o /dev/null -w '%{http_code}' "${A[@]}" "$VAKA/api/v1/projects/$XSLUG/issues?kind=bogus")" = 400 ] || fail "issue kind validation"

# Time series (Grafana): minute buckets, zero fill, group_by
TS="$VAKA/api/v1/projects/$SLUG"
curl -sf "${A[@]}" "$VAKA/api/v1/me" | j '"errors_timeseries" in d["capabilities"]' | grep -q True || fail "me capabilities"
NERR=$(curl -sf "${A[@]}" "$TS/events?since=1h&limit=500" | j 'len(d["events"])')
ET=$(curl -sf "${A[@]}" "$TS/errors/timeseries?since=1h&interval=1m&fill=true")
[ "$(echo "$ET" | j '(d["interval"], len(d["series"]) in (60, 61), sum(r["errors"] for r in d["series"]))')" = "('minute', True, $NERR)" ] || fail "errors timeseries ($NERR errors): $ET"
EG=$(curl -sf "${A[@]}" "$TS/errors/timeseries?since=1h&interval=5m&group_by=issue&limit=3")
[ "$(echo "$EG" | j '(len(d["groups"]) <= 3, d["groups"][0]["key"].startswith(d["project"].upper()), d["groups"][0]["total"] >= d["groups"][-1]["total"], "title" in d["groups"][0])')" = "(True, True, True, True)" ] || fail "errors timeseries by issue: $EG"
[ "$(curl -s -o /dev/null -w '%{http_code}' "${A[@]}" "$TS/errors/timeseries?since=30d&interval=minute")" = "400" ] || fail "too many buckets accepted"
PT=$(curl -sf "${A[@]}" "$TS/performance/timeseries?since=1h&interval=5m&op=http.server&group_by=release&fill=true")
[ "$(echo "$PT" | j '(sum(r["count"] for r in d["series"]), sorted(g["key"] for g in d["groups"]), max(r["p95_ms"] or 0 for r in d["groups"][0]["series"]) > 0)')" = "(50, ['p1', 'p2'], True)" ] || fail "performance timeseries: $PT"
ST=$(curl -sf "${A[@]}" "$TS/sessions/timeseries?since=1h&interval=hour&group_by=release")
[ "$(echo "$ST" | j '(sum(r["sessions"] for r in d["series"]) >= 2, "1.0.0" in [g["key"] for g in d["groups"]], all(0 <= r["crash_free_sessions"] <= 1 for r in d["series"]))')" = "(True, True, True)" ] || fail "sessions timeseries: $ST"
AT=$(curl -sf "${A[@]}" "$TS/analytics/timeseries?since=1h&interval=15m&fill=true&group_by=path&type=pageview")
[ "$(echo "$AT" | j '(d["interval"], len(d["series"]) in (4, 5), sum(r["pageviews"] for r in d["series"]) == sum(r["pageviews"] for g in d["groups"] for r in g["series"]))')" = "('15m', True, True)" ] || fail "analytics timeseries: $AT"
PR=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/alert-rules" -d "{\"project\":\"$SLUG\",\"trigger\":\"perf_regression\",\"channel\":\"webhook\",\"target\":\"http://127.0.0.1:$HOOK_PORT/perf\"}" | j 'd["id"]') || fail "perf rule"
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/alert-rules/$PR/test" >/dev/null || fail "perf rule test"
for i in $(seq 1 10); do grep -q '^/perf ' "$HOOKS" && break; sleep 0.5; done
grep '^/perf perf_regression ' "$HOOKS" | grep -q '"target":"p2"' || fail "perf_regression webhook: $(grep '^/perf' "$HOOKS")"

# Webhooks and agent triggers
rule() { curl -sf "${A[@]}" -X POST "$VAKA/api/v1/alert-rules" -d "$1" | j 'd["id"]'; }
rule "{\"project\":\"$SLUG\",\"trigger\":\"new_issue\",\"channel\":\"webhook\",\"target\":\"http://127.0.0.1:$HOOK_PORT/hook\",\"secret\":\"s3cret\",\"filters\":{\"min_level\":\"error\",\"environment\":\"production\"}}" >/dev/null || fail "webhook rule"
rule "{\"project\":\"$SLUG\",\"trigger\":\"new_issue\",\"channel\":\"webhook\",\"target\":\"http://127.0.0.1:$HOOK_PORT/filtered\",\"filters\":{\"environment\":\"staging\"}}" >/dev/null || fail "filtered rule"
rule "{\"project\":\"$SLUG\",\"trigger\":\"new_issue\",\"channel\":\"github_dispatch\",\"target\":\"acme/shop\",\"secret\":\"ghp_test\"}" >/dev/null || fail "dispatch rule"
rule "{\"project\":\"$SLUG\",\"trigger\":\"new_issue\",\"channel\":\"github_issue\",\"target\":\"https://github.com/acme/shop\",\"secret\":\"ghp_test\",\"filters\":{\"mention\":\"@agent please fix\"}}" >/dev/null || fail "github issue rule"
FAILRULE=$(rule "{\"project\":\"$SLUG\",\"trigger\":\"issue_commented\",\"channel\":\"webhook\",\"target\":\"http://127.0.0.1:$HOOK_PORT/fail\"}") || fail "failing rule"
rule "{\"project\":\"$SLUG\",\"trigger\":\"release_created\",\"channel\":\"webhook\",\"target\":\"http://127.0.0.1:$HOOK_PORT/release\"}" >/dev/null || fail "release rule"
curl -s "${A[@]}" -X POST "$VAKA/api/v1/alert-rules" -d '{"trigger":"new_issue","channel":"webhook","target":"http://x","filters":{"bogus":1}}' | grep -q 'unknown filter' || fail "filter validation"
send '{"items":[{"type":"error","release":"2.0.0","environment":"production","exception":{"type":"HookError","value":"for hooks","stacktrace":[{"function":"total","abs_path":"webpack:///./src/checkout/total.ts","filename":"src/checkout/total.ts","lineno":9,"in_app":true}]}}]}' >/dev/null
for i in $(seq 1 20); do grep -q '^/gh/repos/acme/shop/issues ' "$HOOKS" && grep -q '^/hook ' "$HOOKS" && break; sleep 0.5; done
grep '^/hook new_issue ' "$HOOKS" | grep 'HookError' | grep -q '"commit_trailer":"Fixes ' || fail "webhook fix context: $(grep '^/hook' "$HOOKS" | head -c 600)"
grep -q '^/filtered ' "$HOOKS" && fail "environment filter ignored"
grep '^/gh/repos/acme/shop/dispatches ' "$HOOKS" | grep -q '"event_type":"vaka.new_issue"' || fail "repository_dispatch: $(grep '^/gh' "$HOOKS" | head -c 600)"
grep '^/gh/repos/acme/shop/issues ' "$HOOKS" | grep 'HookError' | grep -q '@agent please fix' || fail "github issue body"
HOOKI=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/issues?since=1h&query=HookError" | j 'd["issues"][0]["short_id"]')
for i in $(seq 1 10); do curl -sf "${A[@]}" "$VAKA/api/v1/issues/$HOOKI/links" | grep -q 'issues/1' && break; sleep 0.5; done
curl -sf "${A[@]}" "$VAKA/api/v1/issues/$HOOKI/links" | grep -q 'https://github.com/acme/shop/issues/1' || fail "github issue link"
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/issues/$HOOKI/comments" -d '{"body":"looking"}' >/dev/null || fail comment
for i in $(seq 1 10); do curl -sf "${A[@]}" "$VAKA/api/v1/alert-rules/$FAILRULE/deliveries" | grep -q retrying && break; sleep 0.5; done
DEL=$(curl -sf "${A[@]}" "$VAKA/api/v1/alert-rules/$FAILRULE/deliveries?payload=true")
[ "$(echo "$DEL" | j '(d["deliveries"][0]["status"], d["deliveries"][0]["attempts"], d["deliveries"][0]["payload"]["event"]["comment"])')" = "('retrying', 1, 'looking')" ] || fail "retrying delivery: $DEL"
DID=$(echo "$DEL" | j 'd["deliveries"][0]["id"]')
curl -sf "${A[@]}" -X PATCH "$VAKA/api/v1/alert-rules/$FAILRULE" -d "{\"target\":\"http://127.0.0.1:$HOOK_PORT/fixed\"}" >/dev/null || fail "update rule"
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/alert-rules/$FAILRULE/deliveries/$DID/redeliver" | j 'd["ok"]' | grep -q True || fail "redeliver"
grep '^/fixed issue_commented ' "$HOOKS" | grep -q looking || fail "redelivered payload"
curl -sf "${A[@]}" -X PUT "$VAKA/api/v1/projects/$SLUG/releases/9.9.9/commits" -d '{"commits":[{"sha":"aaa1111","message":"x"}]}' >/dev/null
for i in $(seq 1 10); do grep -q '^/release ' "$HOOKS" && break; sleep 0.5; done
grep '^/release release_created ' "$HOOKS" | grep -q '"version":"9.9.9"' || fail "release_created: $(grep '^/release' "$HOOKS")"

# OpenTelemetry (OTLP/HTTP JSON) in its own project
OPROJ=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects" -d "{\"name\":\"$SLUG-otel\",\"platform\":\"jvm\"}")
OKEY=$(echo "$OPROJ" | j 'd["ingest_key"]'); OSLUG=$(echo "$OPROJ" | j 'd["slug"]')
OTID=4bf92f3577b34da6a3ce929d0e0e4736
NS=$(python3 -c 'import time; print(time.time_ns())')
OTRACES=$(python3 - "$NS" "$OTID" <<'PY'
import json, sys
ns, tid = int(sys.argv[1]), sys.argv[2]
kv = lambda k, v: {"key": k, "value": {"intValue": str(v)} if isinstance(v, int) else {"stringValue": v}}
res = {"attributes": [kv("service.name", "cart-svc"), kv("service.version", "o1"), kv("deployment.environment.name", "production"), kv("telemetry.sdk.language", "java")]}
spans = [
  {"traceId": tid, "spanId": "00f067aa0ba902b7", "name": "GET", "kind": 2, "startTimeUnixNano": str(ns - 300_000_000), "endTimeUnixNano": str(ns),
   "status": {"code": 2}, "attributes": [kv("http.request.method", "GET"), kv("http.route", "/carts/{id}"), kv("http.response.status_code", 500)],
   "events": [{"name": "exception", "timeUnixNano": str(ns - 1000), "attributes": [kv("exception.type", "com.shop.OtelCartError"), kv("exception.message", "cart vanished"),
     kv("exception.stacktrace", "com.shop.OtelCartError: cart vanished\n\tat com.shop.Carts.load(Carts.java:31)\n\tat com.shop.Api.get(Api.java:12)")]}]},
  {"traceId": tid, "spanId": "00f067aa0ba902b8", "parentSpanId": "00f067aa0ba902b7", "name": "SELECT carts", "kind": 3,
   "startTimeUnixNano": str(ns - 250_000_000), "endTimeUnixNano": str(ns - 50_000_000), "attributes": [kv("db.system", "postgresql")]},
]
print(json.dumps({"resourceSpans": [{"resource": res, "scopeSpans": [{"scope": {"name": "smoke"}, "spans": spans}]}]}))
PY
)
OLOGS=$(python3 - "$NS" "$OTID" <<'PY'
import json, sys
ns, tid = int(sys.argv[1]), sys.argv[2]
res = {"attributes": [{"key": "service.name", "value": {"stringValue": "cart-svc"}}]}
logs = [
  {"timeUnixNano": str(ns - 200_000_000), "severityNumber": 9, "severityText": "INFO", "body": {"stringValue": "loading cart 42"}, "traceId": tid, "spanId": "00f067aa0ba902b7"},
  {"timeUnixNano": str(ns - 100_000_000), "severityNumber": 17, "severityText": "ERROR", "body": {"stringValue": "otel smoke payment declined"}, "traceId": tid, "spanId": "00f067aa0ba902b7"},
]
print(json.dumps({"resourceLogs": [{"resource": res, "scopeLogs": [{"scope": {"name": "com.shop.Payments"}, "logRecords": logs}]}]}))
PY
)
[ "$(curl -sf -X POST "$VAKA/ingest/otlp/v1/traces" -H "x-vaka-key: $OKEY" -H 'content-type: application/json' -d "$OTRACES")" = "{}" ] || fail "otlp traces"
[ "$(curl -sf -X POST "$VAKA/ingest/otlp/v1/logs" -H "authorization: Bearer $OKEY" -H 'content-type: application/json' -d "$OLOGS")" = "{}" ] || fail "otlp logs (bearer)"
[ "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$VAKA/ingest/otlp/v1/traces" -H "x-vaka-key: $OKEY" -H 'content-type: text/plain' -d 'x')" = "415" ] || fail "otlp content type"
[ "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$VAKA/ingest/otlp/v1/traces" -H 'content-type: application/json' -d "$OTRACES")" = "401" ] || fail "otlp auth"
curl -sf -X POST "$VAKA/ingest/otlp/v1/metrics" -H "x-vaka-key: $OKEY" -H 'content-type: application/json' -d '{}' >/dev/null || fail "otlp metrics"
sleep 2
OTR=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$OSLUG/traces/$OTID")
[ "$(echo "$OTR" | j '[(s["op"], s["name"], s["depth"]) for s in d["spans"]]')" = "[('http.server', 'GET /carts/{id}', 0), ('db', 'SELECT carts', 1)]" ] || fail "otlp trace: $OTR"
[ "$(echo "$OTR" | j '[l["body"] for l in d["logs"]]')" = "['loading cart 42', 'otel smoke payment declined']" ] || fail "trace logs: $OTR"
echo "$OTR" | j '[e["title"] for e in d["errors"]]' | grep -q OtelCartError || fail "otlp exception: $OTR"
OIS=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$OSLUG/issues?since=1h")
echo "$OIS" | j '[i["title"] for i in d["issues"]]' | grep -q 'otel smoke payment declined' || fail "error log issue: $OIS"
echo "$OIS" | j '[i["culprit"] for i in d["issues"] if "OtelCartError" in i["title"]]' | grep -q 'Carts' || fail "otlp culprit: $OIS"
OL=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$OSLUG/logs?since=1h&severity=error")
[ "$(echo "$OL" | j '([l["body"] for l in d["logs"]], d["counts"].get("error"), d["logs"][0]["service"])')" = "(['otel smoke payment declined'], 1, 'cart-svc')" ] || fail "log search: $OL"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$OSLUG/logs?since=1h&q=CART%2042" | j 'len(d["logs"])')" = "1" ] || fail "log text search"
curl -sf "${A[@]}" "$VAKA/api/v1/projects/$OSLUG/performance/summary?since=1h" | grep -q 'GET /carts/{id}' || fail "otlp perf summary"

# MCP
M=(-H "authorization: Bearer $TOKEN" -H 'content-type: application/json' -H 'accept: application/json, text/event-stream')
source "$(dirname "$0")/smoke-agents.sh"
curl -sf "${M[@]}" -X POST "$VAKA/mcp" -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"smoke","version":"1"}}}' | grep -q '"vaka"' || fail mcp-init
TOOLS=$(curl -sf "${M[@]}" -X POST "$VAKA/mcp" -d '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' | j 'len(d["result"]["tools"])')
echo "mcp tools: $TOOLS"
curl -sf "${M[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"tools/call\",\"params\":{\"name\":\"compare_release_performance\",\"arguments\":{\"project\":\"$SLUG\",\"base\":\"p1\",\"target\":\"p2\"}}}" | j 'd["result"]["structuredContent"]["regressed"]' | grep -q True || fail mcp-perf-compare
curl -sf "${M[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/call\",\"params\":{\"name\":\"list_cohorts\",\"arguments\":{\"project\":\"$SLUG\"}}}" | j '[c["name"] for c in d["result"]["structuredContent"]["cohorts"]]' | grep -q buyers || fail mcp-cohorts
curl -sf "${M[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"tools/call\",\"params\":{\"name\":\"experiment_results\",\"arguments\":{\"project\":\"$FSLUG\",\"flag\":\"pricing\",\"goal\":\"exp_buy\",\"control\":\"a\",\"since\":\"1h\"}}}" | j 'd["result"]["structuredContent"]["winner"]' | grep -q b || fail mcp-experiment
curl -sf "${M[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"tools/call\",\"params\":{\"name\":\"detect_anomalies\",\"arguments\":{\"project\":\"$ASLUG\"}}}" | j '[a["metric"] for a in d["result"]["structuredContent"]["anomalies"]]' | grep -q issue_errors || fail mcp-anomalies
curl -sf "${M[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"tools/call\",\"params\":{\"name\":\"search_logs\",\"arguments\":{\"project\":\"$OSLUG\",\"trace_id\":\"$OTID\",\"since\":\"1h\"}}}" | j 'len(d["result"]["structuredContent"]["logs"])' | grep -qx 2 || fail mcp-search-logs
curl -sf "${M[@]}" -X POST "$VAKA/mcp" -d '{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"list_alert_rules","arguments":{}}}' | j 'd["result"]["structuredContent"]["channels"]' | grep -q github_dispatch || fail mcp-alert-rules
curl -sf "${M[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":\"get_fix_context\",\"arguments\":{\"issue\":\"$OWNED\"}}}" | j 'd["result"]["structuredContent"]["suggested"]["branch"]' | grep -q "^vaka/" || fail mcp-fix-context
curl -sf "${M[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"resolve_issue\",\"arguments\":{\"issue\":\"$SHORT\",\"resolved_in_release\":\"1.0.1\"}}}" | j 'd["result"]["structuredContent"]["status"]' | grep -q resolved || fail mcp-resolve
# Regression
send '{"items":[{"type":"error","release":"1.0.2","exception":{"type":"TypeError","value":"x is undefined","stacktrace":[{"function":"render","filename":"app.js","lineno":12,"in_app":true},{"function":"main","filename":"app.js","lineno":2}]}}]}'
sleep 2
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$SHORT" | j 'd["status"]')" = "open" ] || fail regression
# Grouping rules, merge and unmerge (own project)
GPROJ=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects" -d "{\"name\":\"$SLUG-grouping\",\"platform\":\"javascript\"}")
GSLUG=$(echo "$GPROJ" | j 'd["slug"]'); GKEY=$(echo "$GPROJ" | j 'd["ingest_key"]')
gsend() { curl -sf -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $GKEY" -H 'content-type: application/json' -d "$1" >/dev/null || fail "grouping send"; }
[ "$(curl -s -o /dev/null -w '%{http_code}' "${A[@]}" -X PUT "$VAKA/api/v1/projects/$GSLUG/grouping" -d '{"rules":"nonsense here"}')" = 400 ] || fail grouping-invalid
curl -sf "${A[@]}" -X PUT "$VAKA/api/v1/projects/$GSLUG/grouping" -d '{"rules":"error.type:DbError error.value:\"*refused*\" -> db-down title=\"Database down\"\nstack.path:**/vendor/** -app\n"}' >/dev/null || fail grouping-set
curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GSLUG/grouping" | j 'len(d["parsed"]["fingerprint_rules"]) + len(d["parsed"]["stack_rules"])' | grep -qx 2 || fail grouping-get
gsend '{"items":[
 {"type":"error","exception":{"type":"DbError","value":"connection refused 10.0.0.1","stacktrace":[{"function":"query","filename":"db.js","in_app":true}]}},
 {"type":"error","exception":{"type":"DbError","value":"Connection refused by pool","stacktrace":[{"function":"other","filename":"x.js","in_app":true}]}},
 {"type":"error","exception":{"type":"VendorError","value":"v","stacktrace":[{"function":"vend","abs_path":"https://ex.com/vendor/lib.js"},{"function":"handler","filename":"app.js","lineno":3}]}},
 {"type":"error","exception":{"type":"AlphaError","value":"a","stacktrace":[{"function":"alpha","filename":"a.js","in_app":true}]}},
 {"type":"error","exception":{"type":"BetaError","value":"b","stacktrace":[{"function":"beta","filename":"b.js","in_app":true}]}}]}'
sleep 2.5
GI=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GSLUG/issues?since=1h")
gid() { echo "$GI" | j "[i['short_id'] for i in d['issues'] if i['title'].startswith('$1')][0]"; }
DB=$(gid "Database down")
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$DB" | j 'd["times_seen"]')" = 2 ] || fail "fingerprint rule: $GI"
echo "$GI" | j "[i['culprit'] for i in d['issues'] if i['title'].startswith('VendorError')][0]" | grep -q '^handler' || fail "stack rule: $GI"
ALPHA=$(gid AlphaError); BETA=$(gid BetaError)
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/issues/$ALPHA/merge" -d "{\"issues\":[\"$BETA\"]}" | j 'd["times_seen"]' | grep -qx 2 || fail merge
curl -sf "${A[@]}" "$VAKA/api/v1/issues/$BETA" | j 'd["status"] + " " + d["merged_into"]' | grep -qx "merged $ALPHA" || fail merged-into
curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GSLUG/issues?since=1h&status=all" | grep -q "\"$BETA\"" && fail "merged issue listed"
[ "$(curl -s -o /dev/null -w '%{http_code}' "${A[@]}" -X PATCH "$VAKA/api/v1/issues/$BETA" -d '{"status":"resolved"}')" = 400 ] || fail merged-status-change
gsend '{"items":[{"type":"error","exception":{"type":"BetaError","value":"b again","stacktrace":[{"function":"beta","filename":"b.js","in_app":true}]}}]}'
sleep 2.5
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$ALPHA" | j 'd["times_seen"]')" = 3 ] || fail merge-redirect
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$ALPHA" | j 'd["title"]')" = "AlphaError: a" ] || fail merge-keeps-title
GFP=$(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$ALPHA/fingerprints" | j '[f["fingerprint"] for f in d["fingerprints"] if f["can_unmerge"]][0]')
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/issues/$ALPHA/unmerge" -d "{\"fingerprint\":\"$GFP\"}" | j 'd["events_moved"]' | grep -qx 2 || fail unmerge
curl -sf "${A[@]}" "$VAKA/api/v1/issues/$BETA" | j 'd["status"] + " " + str(d["times_seen"])' | grep -qx "open 2" || fail unmerge-restored
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$ALPHA" | j 'd["times_seen"]')" = 1 ] || fail unmerge-count
GEV=$(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$ALPHA/events" | j 'd["events"][0]["event_id"]')
curl -sf "${A[@]}" -H 'accept: application/json, text/event-stream' -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"preview_grouping\",\"arguments\":{\"project\":\"$GSLUG\",\"event_id\":\"$GEV\",\"rules\":\"error.type:Alpha* -> {{ type }}\"}}}" | j 'd["result"]["structuredContent"]["source"] + " " + str(d["result"]["structuredContent"]["changes_issue"])' | grep -qx "rule True" || fail mcp-preview-grouping
# Ingest controls: inbound filters, sampling, spike protection, outcome stats (own project)
IPROJ=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects" -d "{\"name\":\"$SLUG-ingest\",\"platform\":\"javascript\"}")
ISLUG=$(echo "$IPROJ" | j 'd["slug"]'); IKEY=$(echo "$IPROJ" | j 'd["ingest_key"]')
isend() { curl -sf -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $IKEY" -H 'content-type: application/json' -d "$1" >/dev/null || fail "ingest-controls send"; }
[ "$(curl -s -o /dev/null -w '%{http_code}' "${A[@]}" -X PATCH "$VAKA/api/v1/projects/$ISLUG/ingest/settings" -d '{"sample_rates":{"session":0.5}}')" = 400 ] || fail ingest-settings-invalid
curl -sf "${A[@]}" -X PATCH "$VAKA/api/v1/projects/$ISLUG/ingest/settings" -d '{"filters":{"releases":["0.9.*"],"error_messages":["*ResizeObserver*"],"browser_extensions":true},"sample_rates":{"span":0},"spike_protection":{"enabled":true,"multiplier":1.5,"min_per_minute":10}}' | j 'd["settings"]["filters"]["browser_extensions"]' | grep -qx True || fail ingest-settings-set
isend '{"items":[
 {"type":"error","release":"0.9.1","message":"old release"},
 {"type":"error","release":"1.0.0","exception":{"type":"Error","value":"ResizeObserver loop limit exceeded"}},
 {"type":"error","release":"1.0.0","exception":{"type":"TypeError","value":"x","stacktrace":[{"function":"f","abs_path":"chrome-extension://abc/content.js"}]}},
 {"type":"error","release":"1.0.0","exception":{"type":"KeptError","value":"kept","stacktrace":[{"function":"g","filename":"app.js","in_app":true}]}},
 {"type":"span","trace_id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","span_id":"bbbbbbbbbbbbbbbb","name":"GET /x","op":"http.server","start_timestamp":1700000000,"timestamp":1700000001},
 {"type":"span","trace_id":"cccccccccccccccccccccccccccccccc","span_id":"dddddddddddddddd","name":"GET /y","op":"http.server","start_timestamp":1700000000,"timestamp":1700000001}]}'
EV='{"type":"event","name":"spike","url":"https://shop.example.com/"}'
isend "{\"items\":[$EV,$EV,$EV,$EV,$EV,$EV,$EV,$EV,$EV,$EV,$EV,$EV,$EV,$EV,$EV,$EV,$EV,$EV,$EV,$EV]}"
sleep 12
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$ISLUG/issues?since=1h" | j 'len(d["issues"])')" = 1 ] || fail "ingest filters: issues"
IST=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$ISLUG/ingest/stats?since=1h")
[ "$(echo "$IST" | j 'd["by_type"]["error"]["filtered"]')" = 3 ] || fail "ingest stats filtered: $IST"
[ "$(echo "$IST" | j 'd["by_type"]["span"]["sampled"]')" = 2 ] || fail "ingest stats sampled: $IST"
[ "$(echo "$IST" | j 'd["by_type"]["event"]["spike"] >= 5')" = True ] || fail "ingest stats spike: $IST"
echo "$IST" | j '[r["reason"] for r in d["dropped_by_reason"]]' | grep -q browser_extension || fail "ingest stats reasons: $IST"
curl -sf "${A[@]}" -H 'accept: application/json, text/event-stream' -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"ingest_stats\",\"arguments\":{\"project\":\"$ISLUG\",\"since\":\"1h\",\"interval\":\"minute\"}}}" | j 'len(d["result"]["structuredContent"]["series"]) > 0' | grep -qx True || fail mcp-ingest-stats
# User feedback
FHOOK=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/alert-rules" -d "{\"project\":\"$SLUG\",\"trigger\":\"new_feedback\",\"channel\":\"webhook\",\"target\":\"http://127.0.0.1:$HOOK_PORT/feedback\",\"filters\":{\"linked_to_issue\":true}}" | j 'd["id"]') || fail "feedback rule"
curl -s "${A[@]}" -X POST "$VAKA/api/v1/alert-rules" -d "{\"project\":\"$SLUG\",\"trigger\":\"new_feedback\",\"channel\":\"webhook\",\"target\":\"http://127.0.0.1:1/x\",\"filters\":{\"sentiment\":\"angry\"}}" | grep -q 'sentiment must be' || fail "feedback filter validation"
EID=$(python3 -c 'import uuid; print(uuid.uuid4())')
send "{\"items\":[{\"type\":\"error\",\"event_id\":\"$EID\",\"release\":\"1.0.2\",\"session_id\":\"fs1\",\"user\":{\"id\":\"u9\"},\"exception\":{\"type\":\"FeedbackSmokeError\",\"value\":\"boom\",\"stacktrace\":[{\"function\":\"pay\",\"filename\":\"app.js\",\"lineno\":7,\"in_app\":true}]}}]}"
sleep 2
FB1="{\"items\":[{\"type\":\"feedback\",\"id\":\"fb-smoke-1\",\"message\":\"It crashed when I paid. token=abc123secret\",\"email\":\"Bob@Example.com\",\"event_id\":\"$EID\",\"source\":\"crash_prompt\",\"release\":\"1.0.2\",\"session_id\":\"fs1\",\"user_id\":\"u1\",\"flags\":{\"new_checkout\":\"b\"}}]}"
send "$FB1" | grep -q '"accepted":1' || fail "feedback batch"
send "$FB1" | grep -q '"accepted":1' || fail "feedback retry"
PNG=$(mktemp --suffix=.png)
python3 -c '
import struct, sys, zlib
w, h = 64, 40
raw = b"".join(b"\x00" + b"\x20\x60\xc0\xff" * w for _ in range(h))
def chunk(t, d): return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xffffffff)
open(sys.argv[1], "wb").write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))
' "$PNG"
FB2=$(curl -sf -X POST "$VAKA/ingest/v1/feedback" -H "x-vaka-key: $KEY" -H 'x-vaka-sdk: smoke/1' -F 'feedback={"message":"Love the new dark mode!","session_id":"fs2","release":"1.0.2","flags":{"new_checkout":"a"},"url":"https://shop.example.com/settings?ref=x"};type=application/json' -F "screenshot=@$PNG;type=image/png") || fail "feedback multipart"
FB2ID=$(echo "$FB2" | j 'd["id"]')
[ "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$VAKA/ingest/v1/feedback" -H "x-vaka-key: $KEY" -F 'feedback={"message":"x"};type=application/json' -F "screenshot=@$0;type=image/png")" = "400" ] || fail "feedback non-image accepted"
[ "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$VAKA/ingest/v1/feedback" -H "x-vaka-key: $KEY" -H 'content-type: application/json' -d '{"message":"  "}')" = "400" ] || fail "empty feedback accepted"
[ "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$VAKA/ingest/v1/feedback" -H 'content-type: application/json' -d '{"message":"hi"}')" = "401" ] || fail "feedback without key"
for i in 1 2 3 4 5; do curl -sf -o /dev/null -X POST "$VAKA/ingest/v1/feedback" -H "x-vaka-key: $KEY" -H 'content-type: application/json' -d "{\"message\":\"spam $i\",\"session_id\":\"fs3\"}" || fail "feedback $i"; done
[ "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$VAKA/ingest/v1/feedback" -H "x-vaka-key: $KEY" -H 'content-type: application/json' -d '{"message":"spam 6","session_id":"fs3"}')" = "429" ] || fail "feedback session rate limit"
FL=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/feedback?session=fs1")
[ "$(echo "$FL" | j 'len(d["feedback"])')" = "1" ] || fail "feedback dedupe: $FL"
[ "$(echo "$FL" | j 'd["feedback"][0]["contact_email"]')" = "bob@example.com" ] || fail "feedback email: $FL"
echo "$FL" | j 'd["feedback"][0]["message"]' | grep -q 'token=\[Filtered\]' || fail "feedback scrub: $FL"
FISSUE=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/issues?since=1h&query=FeedbackSmokeError" | j 'd["issues"][0]["short_id"]')
[ "$(echo "$FL" | j 'd["feedback"][0]["issue_short_id"]')" = "$FISSUE" ] || fail "feedback crash link ($FISSUE): $FL"
FSHORT=$(echo "$FL" | j 'd["feedback"][0]["short_id"]')
echo "feedback $FSHORT about $FISSUE"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/feedback?has_screenshot=true" | j '[f["message"] for f in d["feedback"]]')" = "['Love the new dark mode!']" ] || fail "feedback screenshot filter"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/feedback?flag=new_checkout=b" | j 'len(d["feedback"])')" = "1" ] || fail "feedback flag filter"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/feedback/$FB2ID/attachments/0" | wc -c)" = "$(wc -c < "$PNG")" ] || fail "feedback attachment bytes"
curl -sfI "${A[@]}" "$VAKA/api/v1/feedback/$FB2ID/attachments/0" | grep -qi 'content-type: image/png' || fail "feedback attachment type"
[ "$(curl -s -o /dev/null -w '%{http_code}' "$VAKA/api/v1/feedback/$FB2ID/attachments/0")" = "401" ] || fail "attachment without auth"
[ "$(curl -sf "${A[@]}" -X PATCH "$VAKA/api/v1/feedback/$FSHORT" -d '{"status":"triaged","topics":["Checkout","payments"]}' | j '(d["status"], d["topics"])')" = "('triaged', ['checkout', 'payments'])" ] || fail "feedback update"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/feedback/summary?by=flag&flag=new_checkout" | j 'sorted(b["key"] for b in d["buckets"])')" = "['(not set)', 'a', 'b']" ] || fail "feedback summary"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/feedback/summary?by=topic" | j '[b["key"] for b in d["buckets"]][:2]')" = "['(none)', 'checkout']" ] || fail "feedback topic summary"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$FISSUE" | j 'd["feedback"]["count"]')" = "1" ] || fail "issue feedback"
curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/sessions/fs1/timeline" | j '[e["kind"] for e in d["timeline"]]' | grep -q feedback || fail "timeline feedback"
curl -sf -b "$JAR" "$VAKA/ui/projects/$SLUG/feedback" | grep -q 'Love the new dark mode' || fail "feedback admin page"
MF=$(curl -sf -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":11,\"method\":\"tools/call\",\"params\":{\"name\":\"get_feedback\",\"arguments\":{\"feedback\":\"$FB2ID\"}}}")
[ "$(echo "$MF" | j '[(c["type"], c.get("mimeType")) for c in d["result"]["content"]]')" = "[('text', None), ('image', 'image/png')]" ] || fail "mcp get_feedback image"
for i in $(seq 1 30); do grep -q '^/feedback ' "$HOOKS" && break; sleep 1; done
grep '^/feedback ' "$HOOKS" | grep -q "\"short_id\":\"$FSHORT\"" || fail "feedback alert: $(grep '^/feedback ' "$HOOKS")"
grep '^/feedback ' "$HOOKS" | grep -q 'bob@example.com' && fail "feedback alert leaked the email"
[ "$(grep -c '^/feedback ' "$HOOKS")" = "1" ] || fail "feedback alert filter: $(grep '^/feedback ' "$HOOKS")"
# Backend SDKs: link by issue short id, end user's address in X-Forwarded-For
FB3=$(curl -sf -X POST "$VAKA/ingest/v1/feedback" -H "x-vaka-key: $KEY" -H 'x-forwarded-for: 198.51.100.7' -H 'content-type: application/json' -d "{\"message\":\"Support form: export is broken\",\"issue\":\"$FISSUE\",\"user_id\":\"u5\"}") || fail "feedback with issue"
[ "$(echo "$FB3" | j 'd["issue_id"] is not None')" = "True" ] || fail "feedback issue link: $FB3"
FB4=$(curl -sf -X POST "$VAKA/ingest/v1/feedback" -H "x-vaka-key: $KEY" -H 'x-forwarded-for: 198.51.100.7' -H 'content-type: application/json' -d '{"message":"Unknown issue","issue":"NOPE-999"}') || fail "feedback with unknown issue"
[ "$(echo "$FB4" | j 'd["issue_id"]')" = "None" ] || fail "feedback unknown issue linked: $FB4"
# Heartbeat monitors: check-ins, run timeout -> down alert, recovery -> up alert
MON=$(curl -s "${A[@]}" -X POST "$VAKA/api/v1/projects/$SLUG/monitors" -d '{"slug":"bad","config":{"schedule":{"cron":"0 3 * *"}}}')
echo "$MON" | grep -q '5 fields' || fail "monitor cron validation: $MON"
rule "{\"project\":\"$SLUG\",\"trigger\":\"monitor_down\",\"channel\":\"webhook\",\"target\":\"http://127.0.0.1:$HOOK_PORT/mon\",\"filters\":{\"monitors\":[\"backup\"]}}" >/dev/null || fail "monitor_down rule"
rule "{\"project\":\"$SLUG\",\"trigger\":\"monitor_up\",\"channel\":\"webhook\",\"target\":\"http://127.0.0.1:$HOOK_PORT/mon\"}" >/dev/null || fail "monitor_up rule"
rule "{\"project\":\"$SLUG\",\"trigger\":\"monitor_down\",\"channel\":\"webhook\",\"target\":\"http://127.0.0.1:$HOOK_PORT/monother\",\"filters\":{\"monitors\":\"other\"}}" >/dev/null || fail "filtered monitor rule"
curl -s "${A[@]}" -X POST "$VAKA/api/v1/alert-rules" -d "{\"project\":\"$SLUG\",\"trigger\":\"monitor_down\",\"channel\":\"github_issue\",\"target\":\"acme/shop\",\"secret\":\"x\"}" | grep -q 'monitor alerts' || fail "github_issue monitor rule rejected"
MON=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$SLUG/monitors" -d '{"name":"Backup","slug":"backup","environment":"production","config":{"schedule":{"cron":"0 3 * * *","timezone":"Europe/Stockholm"},"grace_s":300,"max_runtime_s":1}}') || fail "create monitor"
[ "$(echo "$MON" | j 'd["monitor"]["state"]')" = "unknown" ] || fail "new monitor state: $MON"
echo "$MON" | j 'd["monitor"]["check_in_url"]' | grep -q '/ingest/v1/monitors/backup/check-ins' || fail "check-in url"
[ "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$VAKA/ingest/v1/monitors/nope/check-ins" -H "x-vaka-key: $KEY" -d '{"status":"ok"}')" = "404" ] || fail "unknown monitor check-in"
CI=$(curl -sf -X POST "$VAKA/ingest/v1/monitors/backup/check-ins" -H "x-vaka-key: $KEY" -H 'content-type: application/json' -d '{"status":"ok","duration_ms":1234,"release":"1.0.0"}') || fail "ok check-in"
[ "$(echo "$CI" | j 'd["state"]')" = "up" ] || fail "monitor up after ok: $CI"
[ "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$VAKA/ingest/v1/monitors/backup/check-ins" -H "x-vaka-key: $KEY" -d '{"status":"ok"}')" = "429" ] || fail "check-in rate limit"
# A run that starts and never finishes times out after max_runtime_s (1 s) and takes the monitor down.
curl -sf -X POST "$VAKA/ingest/v1/monitors/backup/check-ins" -H "x-vaka-key: $KEY" -H 'content-type: application/json' -d '{"status":"in_progress","check_in_id":"run-1"}' >/dev/null || fail "in_progress check-in"
for i in $(seq 1 20); do grep -q '^/mon monitor_down ' "$HOOKS" && break; sleep 1; done
grep '^/mon monitor_down ' "$HOOKS" | grep -q '"slug":"backup"' || fail "monitor_down alert: $(grep '^/mon' "$HOOKS")"
grep '^/mon monitor_down ' "$HOOKS" | grep -q 'did not finish within 1s' || fail "monitor_down error text"
grep -q '^/monother ' "$HOOKS" && fail "monitor filter ignored"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/monitors/backup" | j 'd["monitor"]["state"]')" = "down" ] || fail "monitor down state"
# Short GET form for crontab lines recovers it.
curl -sf "$VAKA/ingest/v1/monitors/backup/ok?key=$KEY&duration_ms=900" >/dev/null || fail "short check-in"
for i in $(seq 1 10); do grep -q '^/mon monitor_up ' "$HOOKS" && break; sleep 0.5; done
grep '^/mon monitor_up ' "$HOOKS" | grep -q '"downtime_ms"' || fail "monitor_up alert: $(grep '^/mon' "$HOOKS")"
INC=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/incidents")
[ "$(echo "$INC" | j '[(i["monitor"]["slug"], i["open"]) for i in d["incidents"]]')" = "[('backup', False)]" ] || fail "incidents: $INC"
INCID=$(echo "$INC" | j 'd["incidents"][0]["id"]')
grep '^/mon monitor_down ' "$HOOKS" | grep -q '"recent_releases":\[{' || fail "monitor_down context: $(grep '^/mon monitor_down' "$HOOKS" | head -c 800)"
MI=$(curl -sf -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":21,\"method\":\"tools/call\",\"params\":{\"name\":\"get_incident\",\"arguments\":{\"incident\":\"$INCID\"}}}")
echo "$MI" | j 'd["result"]["content"][0]["text"]' | python3 -c 'import sys,json; c=json.load(sys.stdin)["incident"]["context"]; assert c["issues"] and c["recent_releases"] and c["hints"], c' || fail "mcp get_incident context: $MI"
ML2=$(curl -sf -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":22,\"method\":\"tools/call\",\"params\":{\"name\":\"list_monitors\",\"arguments\":{\"project\":\"$SLUG\"}}}")
echo "$ML2" | grep -q 'backup' || fail "mcp list_monitors: $ML2"
curl -sf -b "$JAR" "$VAKA/ui/projects/$SLUG/monitors" | grep -q 'Backup' || fail "monitors admin page"
curl -sf -b "$JAR" "$VAKA/ui/projects/$SLUG/monitors/backup" | grep -q 'Incidents' || fail "monitor admin page"
[ "$(curl -sf "${A[@]}" -X PATCH "$VAKA/api/v1/incidents/$INCID" -d '{"acknowledged":true}' | j 'd["incident"]["acknowledged_by"] is not None')" = "True" ] || fail "ack incident"
sleep 1.5
CHECKS=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/monitors/backup/checks?since=1h")
[ "$(echo "$CHECKS" | j 'sorted(c["result"] for c in d["checks"])')" = "['in_progress', 'ok', 'ok', 'timeout']" ] || fail "monitor checks: $CHECKS"
ML=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/monitors")
[ "$(echo "$ML" | j 'd["monitors"][0]["stats"]["uptime_24h"]')" = "66.67" ] || fail "uptime: $ML"
# Check-ins can create a monitor (SDK helpers define schedules in code); pausing silences it.
CI=$(curl -sf -X POST "$VAKA/ingest/v1/monitors/sync-job/check-ins" -H "x-vaka-key: $KEY" -H 'content-type: application/json' -d '{"status":"ok","monitor":{"schedule":{"every":"10m"},"grace_s":60}}') || fail "upsert check-in"
[ "$(echo "$CI" | j 'd["state"]')" = "up" ] || fail "upserted monitor: $CI"
[ "$(curl -sf "${A[@]}" -X PATCH "$VAKA/api/v1/projects/$SLUG/monitors/sync-job" -d '{"paused_until":"2h"}' | j 'd["monitor"]["state"]')" = "paused" ] || fail "pause monitor"
sleep 1.1
[ "$(curl -sf "$VAKA/ingest/v1/monitors/sync-job/ok?key=$KEY" | j 'd["state"]')" = "paused" ] || fail "paused check-in"
[ "$(curl -sf "${A[@]}" -X PATCH "$VAKA/api/v1/projects/$SLUG/monitors/sync-job" -d '{"paused_until":null}' | j 'd["monitor"]["state"]')" = "unknown" ] || fail "resume monitor"
curl -sf "${A[@]}" -X DELETE "$VAKA/api/v1/projects/$SLUG/monitors/sync-job" >/dev/null || fail "delete monitor"
echo "monitors ok"
# HTTP and TLS monitors: SSRF guard with the operator allowlist, thresholds, run now, secrets
curl -s "${A[@]}" -X POST "$VAKA/api/v1/projects/$SLUG/monitors" -d '{"slug":"intranet","kind":"http","config":{"url":"http://10.255.0.1/health"}}' | grep -q 'VAKA_MONITOR_ALLOW_CIDRS' || fail "private monitor target allowed"
curl -s "${A[@]}" -X POST "$VAKA/api/v1/projects/$SLUG/monitors" -d '{"slug":"meta","kind":"http","config":{"url":"http://169.254.169.254/"}}' | grep -q 'not a public address' || fail "metadata monitor target allowed"
rule "{\"project\":\"$SLUG\",\"trigger\":\"monitor_down\",\"channel\":\"webhook\",\"target\":\"http://127.0.0.1:$HOOK_PORT/http\",\"filters\":{\"monitor_kind\":\"http\"}}" >/dev/null || fail "http monitor rule"
rule "{\"project\":\"$SLUG\",\"trigger\":\"tls_expiring\",\"channel\":\"webhook\",\"target\":\"http://127.0.0.1:$HOOK_PORT/tls\"}" >/dev/null || fail "tls_expiring rule"
HM=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$SLUG/monitors" -d "{\"name\":\"Shop API\",\"kind\":\"http\",\"config\":{\"url\":\"http://127.0.0.1:$HOOK_PORT/up\",\"every\":\"1h\",\"body_contains\":\"healthy\"},\"secret_headers\":{\"X-Token\":\"s3cret\"}}") || fail "create http monitor"
[ "$(echo "$HM" | j '(d["monitor"]["slug"], d["monitor"]["fail_threshold"], d["monitor"]["secret_headers"])')" = "('shop-api', 2, ['X-Token'])" ] || fail "http monitor: $HM"
echo "$HM" | grep -q 's3cret' && fail "secret header value returned"
RUN=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$SLUG/monitors/shop-api/run") || fail "run http check"
[ "$(echo "$RUN" | j '(d["check"]["result"], d["check"]["http_status"], len(d["check"]["trace_id"]), d["monitor"]["state"])')" = "('ok', 200, 32, 'up')" ] || fail "http check: $RUN"
TRACE=$(echo "$RUN" | j 'd["check"]["trace_id"]')
grep "^GET /up 00-$TRACE-" "$HOOKS" | grep -q ' s3cret$' || fail "traceparent or secret header not sent: $(grep '^GET' "$HOOKS")"
# A failing endpoint goes down on the second failed check (threshold 2) and alerts once.
curl -sf "${A[@]}" -X PATCH "$VAKA/api/v1/projects/$SLUG/monitors/shop-api" -d "{\"config\":{\"url\":\"http://127.0.0.1:$HOOK_PORT/down\",\"every\":\"1h\"}}" >/dev/null || fail "update http monitor"
R1=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$SLUG/monitors/shop-api/run" | j '(d["check"]["result"], d["check"]["error"])')
[ "$R1" = "('fail', 'HTTP 503 Service Unavailable')" ] || fail "first failed check: $R1"
R2=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$SLUG/monitors/shop-api/run" | j 'd["monitor"]["state"]')
[ "$R2" = "down" ] || fail "http monitor not down after 2 failures: $R2"
for i in $(seq 1 10); do grep -q '^/http monitor_down ' "$HOOKS" && break; sleep 0.5; done
[ "$(grep -c '^/http monitor_down .*"slug":"shop-api"' "$HOOKS")" = "1" ] || fail "http monitor_down alert: $(grep '^/http' "$HOOKS")"
grep '^/http monitor_down ' "$HOOKS" | grep -q '"check_trace_id"' || fail "http monitor_down trace: $(grep '^/http' "$HOOKS" | tail -c 600)"
MR=$(curl -sf -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":23,\"method\":\"tools/call\",\"params\":{\"name\":\"run_monitor_check\",\"arguments\":{\"project\":\"$SLUG\",\"monitor\":\"shop-api\"}}}")
echo "$MR" | j 'd["result"]["content"][0]["text"]' | grep -q '503' || fail "mcp run_monitor_check: $MR"
# Connection refused and a non-TLS port fail too; heartbeats can't be run.
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$SLUG/monitors" -d '{"slug":"closed","kind":"http","config":{"url":"http://127.0.0.1:9/"}}' >/dev/null || fail "create closed-port monitor"
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$SLUG/monitors/closed/run" | j 'd["check"]["result"]' | grep -qx 'fail' || fail "closed port check"
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$SLUG/monitors" -d "{\"slug\":\"cert\",\"kind\":\"tls\",\"config\":{\"host\":\"127.0.0.1\",\"port\":$HOOK_PORT}}" >/dev/null || fail "create tls monitor"
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$SLUG/monitors/cert/run" | j 'd["check"]["result"]' | grep -qx 'fail' || fail "tls check of a plain http port"
curl -s "${A[@]}" -X POST "$VAKA/api/v1/projects/$SLUG/monitors/backup/run" | grep -q 'check-ins' || fail "run heartbeat"
curl -sf -b "$JAR" "$VAKA/ui/projects/$SLUG/monitors/shop-api" | grep -q 'Check now' || fail "http monitor admin page"
for m in shop-api closed cert; do curl -sf "${A[@]}" -X DELETE "$VAKA/api/v1/projects/$SLUG/monitors/$m" >/dev/null || fail "delete $m"; done

# Live stream (SSE): new errors and events arrive after they are stored; bad types are refused.
STREAM_OUT=$(mktemp)
curl -sN --max-time 8 "${A[@]}" "$VAKA/api/v1/projects/$SLUG/stream?types=error,event&event_types=custom" > "$STREAM_OUT" &
STREAM_PID=$!
sleep 1
send '{"items":[{"type":"error","message":"streamed boom"},{"type":"event","name":"stream_signup","props":{"plan":"pro"}},{"type":"event","name":"pageview","url":"https://ex.com/streamed"}]}' >/dev/null || fail "stream ingest"
for _ in $(seq 1 30); do grep -q 'stream_signup' "$STREAM_OUT" && grep -q 'streamed boom' "$STREAM_OUT" && break; sleep 0.2; done
kill "$STREAM_PID" 2>/dev/null || true
grep -q '^event: ready' "$STREAM_OUT" || fail "stream ready: $(cat "$STREAM_OUT")"
grep -q 'streamed boom' "$STREAM_OUT" || fail "stream error: $(cat "$STREAM_OUT")"
grep -q '"plan":"pro"' "$STREAM_OUT" || fail "stream event: $(cat "$STREAM_OUT")"
! grep -q '/streamed' "$STREAM_OUT" || fail "stream event_types filter: $(cat "$STREAM_OUT")"
[ "$(curl -s -o /dev/null -w '%{http_code}' "${A[@]}" "$VAKA/api/v1/projects/$SLUG/stream?types=logs")" = 400 ] || fail "stream bad type"
[ "$(curl -s -o /dev/null -w '%{http_code}' "$VAKA/api/v1/projects/$SLUG/stream")" = 401 ] || fail "stream needs auth"

# Country from the client IP: the bundled DB-IP database, via X-Forwarded-For from a trusted
# proxy (the smoke test connects from 127.0.0.1). CF-IPCountry wins when a CDN sets it.
GEO=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects" -d '{"name":"smoke-geo","platform":"javascript"}')
GEO_KEY=$(echo "$GEO" | j 'd["ingest_key"]'); GEO_SLUG=$(echo "$GEO" | j 'd["slug"]')
geo() { curl -sf -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $GEO_KEY" -H 'content-type: application/json' "$@" -d '{"items":[{"type":"event","name":"pageview","url":"https://geo.example.com/"}]}' >/dev/null; }
geo -H 'x-forwarded-for: 8.8.8.8' || fail "geo ingest"
geo -H 'x-forwarded-for: 8.8.8.8' -H 'cf-ipcountry: SE' || fail "geo ingest (cf)"
sleep 2
CTRY=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GEO_SLUG/analytics/breakdown?dimension=country&since=1h")
[ "$(echo "$CTRY" | j 'sorted(r["value"] for r in d["rows"])')" = "['SE', 'US']" ] || fail "country lookup: $CTRY"

# User profiles, identity merge and groups (own project; android, so install ids are stable)
PPROJ=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects" -d "{\"name\":\"$SLUG-profiles\",\"platform\":\"android\"}")
PKEY=$(echo "$PPROJ" | j 'd["ingest_key"]'); PSLUG=$(echo "$PPROJ" | j 'd["slug"]')
psend() { curl -sf -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $PKEY" -H 'content-type: application/json' -d "$1" >/dev/null; }
T1=$(date +%s)
# d1 opens the app anonymously, then identifies as alice and buys; bob and carol are identified throughout.
psend "{\"items\":[
 {\"type\":\"event\",\"name\":\"app_open\",\"anon_id\":\"d1\",\"timestamp\":$((T1-50))},
 {\"type\":\"identify\",\"anon_id\":\"d1\",\"user_id\":\"alice\"},
 {\"type\":\"event\",\"name\":\"purchase\",\"anon_id\":\"d1\",\"user_id\":\"alice\",\"groups\":{\"company\":\"acme\"},\"timestamp\":$((T1-10))},
 {\"type\":\"event\",\"name\":\"app_open\",\"anon_id\":\"d2\",\"user_id\":\"bob\",\"groups\":{\"company\":\"globex\"},\"timestamp\":$((T1-40))},
 {\"type\":\"event\",\"name\":\"app_open\",\"anon_id\":\"d3\",\"user_id\":\"carol\",\"groups\":{\"company\":\"acme\"},\"timestamp\":$((T1-30))},
 {\"type\":\"event\",\"name\":\"purchase\",\"anon_id\":\"d3\",\"user_id\":\"carol\",\"groups\":{\"company\":\"acme\"},\"timestamp\":$((T1-20))},
 {\"type\":\"user\",\"user_id\":\"alice\",\"set\":{\"plan\":\"pro\"},\"set_once\":{\"first_plan\":\"free\"},\"increment\":{\"logins\":2}},
 {\"type\":\"user\",\"user_id\":\"bob\",\"properties\":{\"plan\":\"free\"}},
 {\"type\":\"group\",\"group_type\":\"company\",\"group_id\":\"acme\",\"set\":{\"tier\":\"gold\",\"seats\":12}},
 {\"type\":\"group\",\"group_type\":\"company\",\"group_id\":\"globex\",\"set\":{\"tier\":\"silver\"}}]}" || fail "profile items"
curl -sf -X POST "$VAKA/ingest/v1/users" -H "x-vaka-key: $PKEY" -H 'content-type: application/json' \
  -d '{"user_id":"alice","set_once":{"first_plan":"pro"},"increment":{"logins":3}}' | j 'd["accepted"]' | grep -qx 1 || fail "users endpoint"
curl -s -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $PKEY" -H 'content-type: application/json' -d '{"items":[{"type":"group","group_type":"bad type","group_id":"x","set":{"a":1}}]}' | grep -q 'group_type must be' || fail "group validation"
sleep 2.5
PU=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$PSLUG/users/alice?since=1h")
[ "$(echo "$PU" | j '(d["properties"], d["activity"]["anonymous_events_merged"], [g["group_id"] for g in d["groups"]])')" = "({'first_plan': 'free', 'logins': 5, 'plan': 'pro'}, 1, ['acme'])" ] || fail "get user: $PU"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$PSLUG/users?since=1h&property=plan:pro" | j '[u["user_id"] for u in d["users"]]')" = "['alice']" ] || fail "users by property"
PF="$VAKA/api/v1/projects/$PSLUG/analytics/funnel?since=1h&step=app_open&step=purchase"
[ "$(curl -sf "${A[@]}" "$PF&identity=auto" | j '[s["count"] for s in d["steps"]]')" = "[3, 2]" ] || fail "merged funnel"
[ "$(curl -sf "${A[@]}" "$PF&identity=user" | j '[s["count"] for s in d["steps"]]')" = "[2, 1]" ] || fail "user funnel"
[ "$(curl -sf "${A[@]}" "$PF&identity=group:company" | j '[s["count"] for s in d["steps"]]')" = "[2, 1]" ] || fail "group funnel"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$PSLUG/analytics/summary?since=1h&filter=user_prop:plan:pro" | j 'd["totals"]["events"]')" = "1" ] || fail "user_prop filter"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$PSLUG/analytics/summary?since=1h&filter=group_prop:company:tier:gold" | j 'd["totals"]["events"]')" = "3" ] || fail "group_prop filter"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$PSLUG/analytics/summary?since=1h&filter=group:company:globex" | j 'd["totals"]["events"]')" = "1" ] || fail "group filter"
BD=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$PSLUG/analytics/breakdown?since=1h&dimension=group_prop:company:tier")
[ "$(echo "$BD" | j 'sorted((r["value"], r["events"]) for r in d["rows"])')" = "[('', 1), ('gold', 3), ('silver', 1)]" ] || fail "group_prop breakdown: $BD"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$PSLUG/analytics/stickiness?since=1h&identity=group:company" | j 'd["active_in_window"]')" = "2" ] || fail "group stickiness"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$PSLUG/groups?since=1h" | j '[(t["group_type"], t["active_groups"], t["with_properties"]) for t in d["group_types"]]')" = "[('company', 2, 2)]" ] || fail "group types"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$PSLUG/groups?since=1h&group_type=company&property=tier:gold" | j '[(g["group_id"], g["users"], g["properties"]["seats"]) for g in d["groups"]]')" = "[('acme', 2, 12)]" ] || fail "list groups"
PG=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$PSLUG/groups/company/acme?since=1h")
[ "$(echo "$PG" | j '(d["properties"]["tier"], d["activity"]["events"], sorted(u["user_id"] for u in d["top_users"]))')" = "('gold', 3, ['alice', 'carol'])" ] || fail "get group: $PG"
[ "$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$PSLUG/cohorts" -d '{"name":"pro","identity":"user","properties":{"user_prop:plan":"pro"}}' | j 'd["size"]')" = "1" ] || fail "profile cohort"
PM=(-H "authorization: Bearer $TOKEN" -H 'content-type: application/json' -H 'accept: application/json, text/event-stream')
curl -sf "${PM[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"get_group\",\"arguments\":{\"project\":\"$PSLUG\",\"group_type\":\"company\",\"group_id\":\"globex\",\"since\":\"1h\"}}}" | j 'd["result"]["structuredContent"]["properties"]["tier"]' | grep -qx silver || fail mcp-get-group
curl -sf "${PM[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"analytics_retention\",\"arguments\":{\"project\":\"$PSLUG\",\"count_by\":\"group:company\",\"period\":\"day\",\"periods\":1}}}" | j 'd["result"]["structuredContent"]["cohorts"][-1]["size"]' | grep -qx 2 || fail mcp-group-retention
# Deleting a user removes the profile, the identity link and the anonymous events merged into them.
PD=$(curl -sf "${A[@]}" -X DELETE "$VAKA/api/v1/projects/$PSLUG/users/alice")
[ "$(echo "$PD" | j 'd["events"]')" = "2" ] || fail "erase merged user: $PD"
[ "$(curl -s -o /dev/null -w '%{http_code}' "${A[@]}" "$VAKA/api/v1/projects/$PSLUG/users/alice?since=1h")" = 404 ] || fail "erased user still has a profile"

# Data governance: tracking plan (violations, hidden events) and annotations (manual + release).
GOV=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects" -d '{"name":"smoke-governance","platform":"javascript"}')
GOV_KEY=$(echo "$GOV" | j 'd["ingest_key"]'); GOV_SLUG=$(echo "$GOV" | j 'd["slug"]')
curl -sf -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $GOV_KEY" -H 'content-type: application/json' -d '{"items":[
 {"type":"event","name":"signup","props":{"plan":"pro","trial_days":"14"}},
 {"type":"event","name":"signup","props":{"plan":"free","trial_days":"soon","ref":"x"}},
 {"type":"event","name":"signup","props":{"trial_days":7}},
 {"type":"event","name":"legacy_click"},
 {"type":"event","name":"debug_ping"},
 {"type":"event","name":"surprise"},
 {"type":"event","name":"pageview","url":"https://gov.example.com/"},
 {"type":"error","release":"9.0.0","message":"gov boom"}]}' >/dev/null || fail "governance ingest"
sleep 2
curl -sf "${A[@]}" -X PUT "$VAKA/api/v1/projects/$GOV_SLUG/tracking-plan" -d '{"events":[
 {"event":"signup","owner":"growth","description":"Account created","properties":{"plan":{"type":"string","required":true},"trial_days":{"type":"number"}}},
 {"event":"legacy_click","status":"deprecated"},{"event":"debug_ping","status":"hidden"},{"event":"checkout"},{"event":"gone"}]}' | j 'd["events_in_plan"]' | grep -qx 5 || fail "set tracking plan"
curl -sf "${A[@]}" -X PUT "$VAKA/api/v1/projects/$GOV_SLUG/tracking-plan" -d '{"remove":["gone"]}' | j 'd["removed"]' | grep -qx 1 || fail "tracking plan remove"
curl -s "${A[@]}" -X PUT "$VAKA/api/v1/projects/$GOV_SLUG/tracking-plan" -d '{"events":[{"event":"x","status":"maybe"}]}' | grep -q 'status of' || fail "tracking plan validation"
TP=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GOV_SLUG/tracking-plan")
[ "$(echo "$TP" | j '{e["event"]: e["events_7d"] for e in d["events"]}')" = "{'checkout': 0, 'debug_ping': 1, 'legacy_click': 1, 'signup': 3}" ] || fail "tracking plan volume: $TP"
V=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GOV_SLUG/tracking-plan/violations?since=1h")
[ "$(echo "$V" | j '[e["event"] for e in d["unexpected_events"]]')" = "['surprise']" ] || fail "unexpected events: $V"
[ "$(echo "$V" | j '[e["event"] for e in d["missing_expected_events"]]')" = "['checkout']" ] || fail "missing events: $V"
[ "$(echo "$V" | j '[e["event"] for e in d["deprecated_events_still_sent"]]')" = "['legacy_click']" ] || fail "deprecated events: $V"
[ "$(echo "$V" | j 'sorted((i["kind"], i["property"], i["events"]) for i in d["property_issues"][0]["issues"])')" = "[('missing_required_property', 'plan', 1), ('type_mismatch', 'trial_days', 1), ('unexpected_property', 'ref', 1)]" ] || fail "property issues: $V"
EN=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GOV_SLUG/analytics/events?since=1h")
[ "$(echo "$EN" | j 'sorted(e["name"] for e in d["events"])')" = "['legacy_click', 'pageview', 'signup', 'surprise']" ] || fail "hidden event listed: $EN"
[ "$(echo "$EN" | j '[e["plan"]["owner"] for e in d["events"] if e["name"] == "signup"][0]')" = "growth" ] || fail "event catalog plan: $EN"
AN=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$GOV_SLUG/annotations" -d '{"text":"Pricing page redesign","time":"30m","tags":["Deploy","web"]}') || fail "create annotation"
AN_ID=$(echo "$AN" | j 'd["id"]')
curl -s "${A[@]}" -X POST "$VAKA/api/v1/projects/$GOV_SLUG/annotations" -d '{"text":"x","time":"1h","end":"2h"}' | grep -q 'end must not' || fail "annotation validation"
AL=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GOV_SLUG/annotations?since=2h")
[ "$(echo "$AL" | j 'sorted((a["source"], a["text"]) for a in d["annotations"])')" = "[('manual', 'Pricing page redesign'), ('release', 'Release 9.0.0 first seen')]" ] || fail "list annotations: $AL"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GOV_SLUG/annotations?since=2h&tag=deploy" | j 'len(d["annotations"])')" = "1" ] || fail "annotation tag filter"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GOV_SLUG/analytics/timeseries?since=2h" | j 'len(d["annotations"])')" = "2" ] || fail "timeseries annotations"
curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GOV_SLUG/anomalies?window=1h" | j 'd["annotations"][0]["text"]' | grep -q 'Pricing' || fail "anomaly annotations"
MV=$(curl -sf "${A[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":31,\"method\":\"tools/call\",\"params\":{\"name\":\"tracking_plan_violations\",\"arguments\":{\"project\":\"$GOV_SLUG\",\"since\":\"1h\"}}}")
[ "$(echo "$MV" | j 'd["result"]["structuredContent"]["missing_expected_events"][0]["event"]')" = "checkout" ] || fail "mcp tracking_plan_violations: $MV"
MA=$(curl -sf "${A[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":32,\"method\":\"tools/call\",\"params\":{\"name\":\"create_annotation\",\"arguments\":{\"project\":\"$GOV_SLUG\",\"text\":\"Campaign\",\"tags\":[\"marketing\"]}}}")
[ "$(echo "$MA" | j 'd["result"]["structuredContent"]["tags"]')" = "['marketing']" ] || fail "mcp create_annotation: $MA"
curl -sf "${A[@]}" -X DELETE "$VAKA/api/v1/projects/$GOV_SLUG/annotations/$AN_ID" >/dev/null || fail "delete annotation"
[ "$(curl -s -o /dev/null -w '%{http_code}' "${A[@]}" -X DELETE "$VAKA/api/v1/projects/$GOV_SLUG/annotations/$AN_ID")" = 404 ] || fail "delete annotation twice"

# Lookup tables: CSV keyed by a property, used as a breakdown, group_by, filter and funnel breakdown.
curl -sf -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $GOV_KEY" -H 'content-type: application/json' -d '{"items":[
 {"type":"event","name":"lk_buy","anon_id":"l1","user_id":"l-1","props":{"plan_id":"p1"}},
 {"type":"event","name":"lk_buy","anon_id":"l2","user_id":"l-2","props":{"plan_id":"p2"}},
 {"type":"event","name":"lk_buy","anon_id":"l3","user_id":"l-3","props":{"plan_id":"p3"}},
 {"type":"event","name":"lk_buy","anon_id":"l4","user_id":"l-4","props":{"plan_id":"p9"}},
 {"type":"event","name":"lk_done","anon_id":"l1","user_id":"l-1"}]}' >/dev/null || fail "lookup ingest"
sleep 2
LT=$(curl -sf -H "authorization: Bearer $TOKEN" -H 'content-type: text/csv' -X PUT "$VAKA/api/v1/projects/$GOV_SLUG/lookup-tables/plans?key=prop:plan_id" --data-binary $'plan_id,tier,price\np1,pro,10\np2,"pro",12\np3,free,0\n') || fail "upload lookup table"
[ "$(echo "$LT" | j '(d["rows"], d["columns"])')" = "(3, ['tier', 'price'])" ] || fail "lookup table: $LT"
curl -s -H "authorization: Bearer $TOKEN" -H 'content-type: text/csv' -X PUT "$VAKA/api/v1/projects/$GOV_SLUG/lookup-tables/bad?key=prop:x" --data-binary $'id,a\n1\n' | grep -q 'fields' || fail "lookup csv validation"
LB=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GOV_SLUG/analytics/breakdown?dimension=lookup:plans.tier&since=1h&filter=event:lk_buy")
[ "$(echo "$LB" | j 'sorted((r["value"], r["events"]) for r in d["rows"])')" = "[('', 1), ('free', 1), ('pro', 2)]" ] || fail "lookup breakdown: $LB"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GOV_SLUG/analytics/summary?since=1h&filter=lookup:plans.tier:pro" | j 'd["totals"]["events"]')" = "2" ] || fail "lookup filter"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GOV_SLUG/analytics/timeseries?since=1h&group_by=lookup:plans.price&filter=event:lk_buy" | j 'sorted(g["key"] for g in d["groups"])')" = "['', '0', '10', '12']" ] || fail "lookup group_by"
LF=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GOV_SLUG/analytics/funnel?since=1h&identity=user&step=lk_buy&step=lk_done&breakdown=lookup:plans.tier")
[ "$(echo "$LF" | j 'sorted((r["value"], [s["count"] for s in r["steps"]]) for r in d["breakdown"]["rows"])')" = "[('(none)', [1, 0]), ('free', [1, 0]), ('pro', [2, 1])]" ] || fail "lookup funnel breakdown: $LF"
curl -s "${A[@]}" "$VAKA/api/v1/projects/$GOV_SLUG/analytics/breakdown?dimension=lookup:plans.nope&since=1h" | grep -q 'has no column' || fail "lookup unknown column"
ML=$(curl -sf "${A[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":33,\"method\":\"tools/call\",\"params\":{\"name\":\"set_lookup_table\",\"arguments\":{\"project\":\"$GOV_SLUG\",\"name\":\"users\",\"key\":\"user_id\",\"csv\":\"user,segment\\nl-1,vip\\n\"}}}")
[ "$(echo "$ML" | j 'd["result"]["structuredContent"]["rows"]')" = "1" ] || fail "mcp set_lookup_table: $ML"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GOV_SLUG/lookup-tables" | j '[t["name"] for t in d["lookup_tables"]]')" = "['plans', 'users']" ] || fail "list lookup tables"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GOV_SLUG/lookup-tables/plans" | j 'd["sample"][0] == {"key": "p1", "tier": "pro", "price": "10"}')" = "True" ] || fail "get lookup table"
curl -sf "${A[@]}" -X DELETE "$VAKA/api/v1/projects/$GOV_SLUG/lookup-tables/users" >/dev/null || fail "delete lookup table"

# Data export: on-demand NDJSON and Parquet with download; export schedules when the server has S3.
TS2H=$(( $(date +%s) - 7200 ))
curl -sf -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $GOV_KEY" -H 'content-type: application/json' -d "{\"items\":[
 {\"type\":\"event\",\"name\":\"exp_old\",\"timestamp\":$TS2H},{\"type\":\"event\",\"name\":\"exp_old\",\"timestamp\":$((TS2H+1))}]}" >/dev/null || fail "export ingest"
sleep 2
EX=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$GOV_SLUG/exports?wait=30" -d '{"dataset":"events","since":"3h"}') || fail "export_data"
[ "$(echo "$EX" | j 'd["status"]')" = "done" ] || fail "export not done: $EX"
EX_ROWS=$(echo "$EX" | j 'd["rows"]')
EX_FILE=$(mktemp)
# download_url is built from VAKA_PUBLIC_URL; keep its path and use this instance's address.
dl() { echo "$VAKA$(echo "$1" | j 'd["download_url"].split("/api/v1/", 1)[0] and "/api/v1/" + d["download_url"].split("/api/v1/", 1)[1]')"; }
curl -sf -H "authorization: Bearer $TOKEN" -o "$EX_FILE" "$(dl "$EX")" || fail "export download"
[ "$(wc -l < "$EX_FILE" | tr -d ' ')" = "$EX_ROWS" ] || fail "export rows: $EX_ROWS vs $(wc -l < "$EX_FILE")"
[ "$EX_ROWS" -ge 10 ] || fail "export too few rows: $EX"
head -1 "$EX_FILE" | j 'd["project_id"] != "" and "retention_days" not in d' | grep -qx True || fail "export row shape: $(head -c 300 "$EX_FILE")"
PQ=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$GOV_SLUG/exports?wait=30" -d '{"dataset":"errors","format":"parquet","since":"3h"}') || fail "parquet export"
curl -sf -H "authorization: Bearer $TOKEN" "$(dl "$PQ")" | head -c 4 | grep -q PAR1 || fail "parquet magic: $PQ"
curl -s "${A[@]}" -X POST "$VAKA/api/v1/projects/$GOV_SLUG/exports" -d '{"dataset":"logs"}' | grep -q 'dataset must be' || fail "export dataset validation"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$GOV_SLUG/exports" | j 'len(d["exports"])')" = "2" ] || fail "list exports"
ME=$(curl -sf "${A[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":34,\"method\":\"tools/call\",\"params\":{\"name\":\"export_data\",\"arguments\":{\"project\":\"$GOV_SLUG\",\"dataset\":\"sessions\",\"since\":\"3h\"}}}")
[ "$(echo "$ME" | j 'd["result"]["structuredContent"]["status"]')" = "done" ] || fail "mcp export_data: $ME"
ES=$(curl -s "${A[@]}" -X POST "$VAKA/api/v1/projects/$GOV_SLUG/export-schedules" -d '{"name":"lake","datasets":["events","errors"],"frequency":"hourly","start":"3h","destination":{"kind":"server"}}')
if echo "$ES" | grep -q 'no S3 bucket'; then
  echo "export schedules: no server S3 bucket, skipped"
else
  [ "$(echo "$ES" | j 'd["name"]')" = "lake" ] || fail "create export schedule: $ES"
  ER=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$GOV_SLUG/export-schedules/lake/run") || fail "run export schedule"
  [ "$(echo "$ER" | j '(d["files_written_now"] >= 4, d["last_error"])')" = "(True, '')" ] || fail "export schedule run: $ER"
  [ "$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$GOV_SLUG/export-schedules/lake/run" | j 'd["files_written_now"]')" = "0" ] || fail "export schedule not idempotent"
  curl -sf "${A[@]}" -X DELETE "$VAKA/api/v1/projects/$GOV_SLUG/export-schedules/lake" >/dev/null || fail "delete export schedule"
fi
curl -s "${A[@]}" -X POST "$VAKA/api/v1/projects/$GOV_SLUG/export-schedules" -d '{"name":"x","destination":{"kind":"s3","bucket":"exports-b","endpoint":"http://169.254.169.254","access_key_id":"a","secret_access_key":"s"}}' | grep -q "can't write\|not a public" || fail "export destination validation"
curl -s "${A[@]}" -X POST "$VAKA/api/v1/projects/$GOV_SLUG/export-schedules" -d '{"name":"x","destination":{"kind":"s3","bucket":"127.0.0.1:8123/x#","access_key_id":"a","secret_access_key":"s"}}' | grep -q "S3 bucket name" || fail "export bucket name validation"

# Cohort sync: membership changes go to a webhook, signed; only changes after the first run.
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$GOV_SLUG/cohorts" -d '{"name":"lk-buyers","identity":"user","criteria":[{"event":"lk_buy"}]}' >/dev/null || fail "sync cohort"
CS=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$GOV_SLUG/cohort-syncs" -d "{\"cohort\":\"lk-buyers\",\"url\":\"http://127.0.0.1:$HOOK_PORT/cohort\"}") || fail "create cohort sync"
CS_ID=$(echo "$CS" | j 'd["id"]'); [ "$(echo "$CS" | j 'len(d["secret"])')" -ge 20 ] || fail "cohort sync secret: $CS"
[ "$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$GOV_SLUG/cohort-syncs/$CS_ID/run" | j '(d["added"], d["removed"], d["last_status"])')" = "(4, 0, 'ok')" ] || fail "first cohort sync"
grep '^/cohort cohort_sync ' "$HOOKS" | tail -1 | cut -d' ' -f3- | j 'sorted(d["added"])' | grep -qx "\['l-1', 'l-2', 'l-3', 'l-4'\]" || fail "cohort sync payload: $(grep '^/cohort' "$HOOKS")"
curl -sf -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $GOV_KEY" -H 'content-type: application/json' -d '{"items":[{"type":"event","name":"lk_buy","anon_id":"l5","user_id":"l-5"}]}' >/dev/null || fail "sync ingest"
sleep 2
[ "$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$GOV_SLUG/cohort-syncs/$CS_ID/run" | j '(d["added"], d["removed"], d["members_delivered"])')" = "(1, 0, 5)" ] || fail "second cohort sync"
grep '^/cohort cohort_sync ' "$HOOKS" | tail -1 | cut -d' ' -f3- | j 'd["added"]' | grep -qx "\['l-5'\]" || fail "cohort sync delta"
curl -s "${A[@]}" -X POST "$VAKA/api/v1/projects/$GOV_SLUG/cohort-syncs" -d '{"cohort":"nope","url":"https://example.com/x"}' | grep -q 'unknown cohort' || fail "cohort sync validation"
CF2=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$GOV_SLUG/cohort-syncs" -d "{\"cohort\":\"lk-buyers\",\"url\":\"http://127.0.0.1:$HOOK_PORT/fail\",\"frequency\":\"daily\"}" | j 'd["id"]')
[ "$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$GOV_SLUG/cohort-syncs/$CF2/run" | j '(d["last_status"], d["members_delivered"])')" = "('failed', 0)" ] || fail "failing cohort sync"
MS=$(curl -sf "${A[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":35,\"method\":\"tools/call\",\"params\":{\"name\":\"list_cohort_syncs\",\"arguments\":{\"project\":\"$GOV_SLUG\"}}}")
[ "$(echo "$MS" | j 'len(d["result"]["structuredContent"]["syncs"])')" = "2" ] || fail "mcp list_cohort_syncs: $MS"
curl -sf "${A[@]}" -X DELETE "$VAKA/api/v1/projects/$GOV_SLUG/cohort-syncs/$CF2" >/dev/null || fail "delete cohort sync"
curl -sf "${A[@]}" -X DELETE "$VAKA/api/v1/projects/$GOV_SLUG/users/l-5" >/dev/null || fail "gdpr cohort sync"
[ "$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$GOV_SLUG/cohort-syncs/$CS_ID/run" | j '(d["added"], d["removed"])')" = "(0, 0)" ] || fail "cohort sync after erasure"


# Profiling (own project): JSON profiles in two releases, a span + error in the same trace, pprof upload
PRO=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects" -d "{\"name\":\"$SLUG-profiles\",\"platform\":\"node\"}")
PRO_KEY=$(echo "$PRO" | j 'd["ingest_key"]'); PRO_SLUG=$(echo "$PRO" | j 'd["slug"]')
PTRACE=$(python3 -c 'import uuid; print(uuid.uuid4().hex)')
prof() { curl -s -o /dev/null -w '%{http_code}' -X POST "$VAKA/ingest/v1/profiles" -H "x-vaka-key: $PRO_KEY" -H 'content-type: application/json' -d "$1"; }
PFRAMES='[{"function":"JSON.parse","filename":"node:internal/json"},{"function":"loadOrders","filename":"/srv/app/orders.js","lineno":42},{"function":"handler","filename":"/srv/app/routes.js","lineno":7},{"function":"slowFormat","filename":"/srv/app/format.js","lineno":3}]'
[ "$(prof "{\"release\":\"1.0\",\"transaction\":\"GET /api/orders\",\"trace_id\":\"$PTRACE\",\"interval_ms\":10,\"frames\":$PFRAMES,\"stacks\":[[0,1,2],[2]],\"samples\":[{\"stack_id\":0,\"count\":8},{\"stack_id\":1,\"count\":2,\"thread_id\":1}],\"threads\":{\"1\":{\"name\":\"main\"}}}")" = 202 ] || fail "profile ingest"
[ "$(prof "{\"release\":\"1.1\",\"transaction\":\"GET /api/orders\",\"interval_ms\":10,\"frames\":$PFRAMES,\"stacks\":[[0,1,2],[3,2]],\"samples\":[{\"stack_id\":0,\"count\":5},{\"stack_id\":1,\"count\":5}]}")" = 202 ] || fail "profile ingest 1.1"
[ "$(prof '{"frames":[],"stacks":[[0]],"samples":[{"stack_id":0}]}')" = 400 ] || fail "bad profile accepted"
curl -sf -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $PRO_KEY" -H 'content-type: application/json' -d "{\"items\":[
 {\"type\":\"span\",\"trace_id\":\"$PTRACE\",\"span_id\":\"a1\",\"name\":\"GET /api/orders\",\"op\":\"http.server\",\"duration_ms\":120,\"release\":\"1.0\"},
 {\"type\":\"span\",\"trace_id\":\"$PTRACE\",\"span_id\":\"a2\",\"parent_span_id\":\"a1\",\"name\":\"SELECT orders\",\"op\":\"db\",\"duration_ms\":20,\"release\":\"1.0\"},
 {\"type\":\"error\",\"release\":\"1.0\",\"trace_id\":\"$PTRACE\",\"exception\":{\"type\":\"TimeoutError\",\"value\":\"orders took too long\"}}]}" >/dev/null || fail "profile spans"
curl -sf -X POST "$VAKA/ingest/v1/profiles/pprof?transaction=batch&release=1.0&timestamp=$(date +%s)" -H "x-vaka-key: $PRO_KEY" --data-binary @"$(dirname "$0")/fixtures/cpu.pprof" >/dev/null || fail "pprof upload"
[ "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$VAKA/ingest/v1/profiles/pprof" -H "x-vaka-key: $PRO_KEY" --data-binary 'nope')" = 400 ] || fail "bad pprof accepted"
sleep 3
PP="$VAKA/api/v1/projects/$PRO_SLUG/profiles"
[ "$(curl -sf "${A[@]}" "$PP?since=1h" | j 'len(d["profiles"])')" = 3 ] || fail "list profiles: $(curl -sf "${A[@]}" "$PP?since=1h")"
HOT=$(curl -sf "${A[@]}" "$PP/hotspots?since=1h&release=1.0&transaction=GET%20/api/orders")
[ "$(echo "$HOT" | j '(d["functions"][0]["function"], d["functions"][0]["in_app"], d["functions"][0]["self_share"], d["in_app"][0]["function"], d["in_app"][0]["line"], d["in_app"][0]["spends_time_in"])')" = "('JSON.parse', False, 0.8, 'loadOrders', 42, 'JSON.parse')" ] || fail "profile hotspots: $HOT"
CMP=$(curl -sf "${A[@]}" "$PP/compare?base=1.0&target=1.1&transaction=GET%20/api/orders")
[ "$(echo "$CMP" | j '(d["regressions"][0]["function"], d["regressions"][0]["new_in_target"], "loadOrders" in [i["function"] for i in d["improvements"]])')" = "('slowFormat', True, True)" ] || fail "compare profiles: $CMP"
# Samples that only carry a trace id get the transaction of the trace's root span.
[ "$(prof "{\"release\":\"1.2\",\"frames\":[{\"function\":\"auditTrail\",\"filename\":\"/srv/app/audit.js\"}],\"stacks\":[[0]],\"samples\":[{\"stack_id\":0,\"trace_id\":\"$PTRACE\"}]}")" = 202 ] || fail "trace-only profile"
sleep 3
curl -sf "${A[@]}" "$PP/hotspots?since=1h&release=1.2&transaction=GET%20/api/orders" | j 'd["functions"][0]["function"]' | grep -qx auditTrail || fail "profile transaction from trace"
curl -sf "${A[@]}" "$PP/hotspots?since=1h&transaction=nightly-report" | j 'd["in_app"][0]["function"]' | grep -qx main.burn || fail "pprof hotspots: $(curl -sf "${A[@]}" "$PP/hotspots?since=1h&transaction=nightly-report")"
curl -sf "${A[@]}" "$VAKA/api/v1/projects/$PRO_SLUG/performance/breakdown?since=1h&transaction=GET%20/api/orders" | j 'd["hot_functions"]["functions"][0]["function"]' | grep -qx loadOrders || fail "span breakdown hot functions"
PISSUE=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$PRO_SLUG/issues?since=1h" | j 'd["issues"][0]["short_id"]')
curl -sf "${A[@]}" "$VAKA/api/v1/issues/$PISSUE/fix-context" | j 'd["profile_hotspots"]["transaction"]' | grep -qx 'GET /api/orders' || fail "fix context hot functions"
curl -sf "${A[@]}" -H 'accept: application/json, text/event-stream' -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"profile_hotspots\",\"arguments\":{\"project\":\"$PRO_SLUG\",\"transaction\":\"GET /api/orders\",\"release\":\"1.1\"}}}" | grep -q slowFormat || fail "mcp profile_hotspots"

# Custom metrics (own project): counters, gauges, distributions and sets, aggregated per minute
MPROJ=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects" -d "{\"name\":\"$SLUG-metrics\",\"platform\":\"node\"}")
MKEY=$(echo "$MPROJ" | j 'd["ingest_key"]'); MSLUG=$(echo "$MPROJ" | j 'd["slug"]')
MTID=5bf92f3577b34da6a3ce929d0e0e4737
MR=$(curl -sf -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $MKEY" -H 'content-type: application/json' -d "{\"items\":[
 {\"type\":\"metric\",\"name\":\"checkout.completed\",\"kind\":\"counter\",\"value\":2,\"tags\":{\"region\":\"eu\"}},
 {\"type\":\"metric\",\"name\":\"checkout.completed\",\"kind\":\"counter\",\"tags\":{\"region\":\"us\"}},
 {\"type\":\"metric\",\"name\":\"checkout.completed\",\"kind\":\"counter\",\"value\":3,\"tags\":{\"region\":\"eu\"},\"trace_id\":\"$MTID\"},
 {\"type\":\"metric\",\"name\":\"db.query.duration\",\"kind\":\"distribution\",\"values\":[10,20,30,40,100],\"unit\":\"ms\"},
 {\"type\":\"metric\",\"name\":\"active.users\",\"kind\":\"set\",\"values\":[\"a\",\"b\",\"a\"]},
 {\"type\":\"metric\",\"name\":\"bad name!\",\"kind\":\"counter\"},
 {\"type\":\"span\",\"trace_id\":\"$MTID\",\"span_id\":\"a1b2c3d4e5f60718\",\"name\":\"POST /checkout\",\"op\":\"http.server\",\"kind\":\"server\",\"duration_ms\":120},
 {\"type\":\"error\",\"trace_id\":\"$MTID\",\"exception\":{\"type\":\"MetricLinkedError\",\"value\":\"checkout blew up\"}}]}")
[ "$(echo "$MR" | j '(d["accepted"], len(d["rejected"]))')" = "(7, 1)" ] || fail "metric ingest: $MR"
curl -sf -X POST "$VAKA/ingest/v1/metrics" -H "x-vaka-key: $MKEY" -H 'content-type: application/json' -d '{"name":"queue.depth","kind":"gauge","value":7}' >/dev/null || fail "metrics endpoint"
for i in $(seq 1 30); do [ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$MSLUG/metrics?since=1h" | j 'len(d["metrics"])')" = "4" ] && break; sleep 1; done
ML=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$MSLUG/metrics?since=1h")
[ "$(echo "$ML" | j 'sorted((m["name"], m["kind"], m["unit"]) for m in d["metrics"])')" = "[('active.users', 'set', 'none'), ('checkout.completed', 'counter', 'none'), ('db.query.duration', 'distribution', 'millisecond'), ('queue.depth', 'gauge', 'none')]" ] || fail "list metrics: $ML"
[ "$(echo "$ML" | j '[m["tag_keys"] for m in d["metrics"] if m["name"] == "checkout.completed"][0]')" = "['region']" ] || fail "metric tag keys: $ML"
MQ=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$MSLUG/metrics/query?name=checkout.completed&since=1h&interval=minute&group_by=region&include_traces=true")
[ "$(echo "$MQ" | j '(d["aggregate"], d["total"]["value"], [(g["key"], g["total"]["value"]) for g in d["groups"]])')" = "('sum', 6, [('eu', 5), ('us', 1)])" ] || fail "query metric: $MQ"
[ "$(echo "$MQ" | j '(d["linked"]["traces"][0]["transaction"], d["linked"]["issues"][0]["title"])')" = "('POST /checkout', 'MetricLinkedError: checkout blew up')" ] || fail "metric linked traces: $MQ"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$MSLUG/metrics/query?name=db.query.duration&since=1h" | j '(d["aggregate"], d["total"]["value"] > 40, d["total"]["count"])')" = "('p95', True, 5)" ] || fail "distribution p95"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$MSLUG/metrics/query?name=active.users&since=1h" | j 'd["total"]["value"]')" = "2" ] || fail "set uniq"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$MSLUG/metrics/query?name=queue.depth&aggregate=last&since=1h&interval=5m&fill=true" | j '(d["total"]["value"], len(d["series"]) >= 12)')" = "(7, True)" ] || fail "gauge last + fill"
[ "$(curl -s -o /dev/null -w '%{http_code}' "${A[@]}" "$VAKA/api/v1/projects/$MSLUG/metrics/query?name=queue.depth&aggregate=p95")" = 400 ] || fail "aggregate validation"
[ "$(curl -s -o /dev/null -w '%{http_code}' "${A[@]}" "$VAKA/api/v1/projects/$MSLUG/metrics/query?name=nope")" = 400 ] || fail "unknown metric"
MM=(-H "authorization: Bearer $TOKEN" -H 'content-type: application/json' -H 'accept: application/json, text/event-stream')
curl -sf "${MM[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"list_metrics\",\"arguments\":{\"project\":\"$MSLUG\",\"name\":\"checkout.completed\",\"since\":\"1h\"}}}" | j 'sorted(v["value"] for v in d["result"]["structuredContent"]["metrics"][0]["tag_values"]["region"])' | grep -qx "\['eu', 'us'\]" || fail "mcp list_metrics"
curl -sf "${MM[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"query_metric\",\"arguments\":{\"project\":\"$MSLUG\",\"name\":\"checkout.completed\",\"tags\":{\"region\":\"eu\"},\"since\":\"1h\"}}}" | j 'd["result"]["structuredContent"]["total"]["value"]' | grep -qx 5 || fail "mcp query_metric"
# OTLP metrics: a delta counter and a delta histogram become custom metrics; summaries are rejected.
NS=$(python3 -c 'import time; print(time.time_ns())')
OM=$(curl -sf -X POST "$VAKA/ingest/otlp/v1/metrics" -H "x-vaka-key: $MKEY" -H 'content-type: application/json' -d "{\"resourceMetrics\":[{\"resource\":{\"attributes\":[{\"key\":\"service.name\",\"value\":{\"stringValue\":\"worker\"}}]},\"scopeMetrics\":[{\"metrics\":[
 {\"name\":\"otel.jobs\",\"unit\":\"{job}\",\"sum\":{\"aggregationTemporality\":1,\"isMonotonic\":true,\"dataPoints\":[{\"asInt\":\"4\",\"timeUnixNano\":\"$NS\",\"attributes\":[{\"key\":\"queue\",\"value\":{\"stringValue\":\"mail\"}}]}]}},
 {\"name\":\"otel.duration\",\"unit\":\"s\",\"histogram\":{\"aggregationTemporality\":1,\"dataPoints\":[{\"count\":\"10\",\"sum\":3.0,\"min\":0.01,\"max\":2.0,\"bucketCounts\":[\"5\",\"4\",\"1\"],\"explicitBounds\":[0.1,1.0],\"timeUnixNano\":\"$NS\"}]}},
 {\"name\":\"otel.legacy\",\"summary\":{\"dataPoints\":[{\"count\":\"1\",\"sum\":1.0}]}}]}]}]}")
[ "$(echo "$OM" | j 'd["partialSuccess"]["rejectedDataPoints"]')" = "1" ] || fail "otlp metrics: $OM"
for i in $(seq 1 30); do curl -sf "${A[@]}" "$VAKA/api/v1/projects/$MSLUG/metrics?since=1h&query=otel." | j 'len(d["metrics"])' | grep -qx 2 && break; sleep 1; done
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$MSLUG/metrics/query?name=otel.jobs&since=1h&group_by=service" | j '(d["total"]["value"], d["groups"][0]["key"], d["metric"]["unit"])')" = "(4, 'worker', 'none')" ] || fail "otlp counter"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$MSLUG/metrics/query?name=otel.duration&since=1h&aggregate=p50" | j '(d["metric"]["unit"], d["total"]["count"], 0 < d["total"]["value"] < 1)')" = "('second', 10, True)" ] || fail "otlp histogram"
# metric_threshold alerts: the test endpoint sends the current reading
[ "$(curl -s -o /dev/null -w '%{http_code}' "${A[@]}" -X POST "$VAKA/api/v1/alert-rules" -d "{\"project\":\"$MSLUG\",\"trigger\":\"metric_threshold\",\"channel\":\"webhook\",\"target\":\"http://127.0.0.1:$HOOK_PORT/metric\",\"filters\":{\"value\":3}}")" = 400 ] || fail "metric rule validation"
MRULE=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/alert-rules" -d "{\"project\":\"$MSLUG\",\"trigger\":\"metric_threshold\",\"channel\":\"webhook\",\"target\":\"http://127.0.0.1:$HOOK_PORT/metric\",\"filters\":{\"metric\":\"checkout.completed\",\"value\":3,\"window\":\"1h\",\"tags\":{\"region\":\"eu\"}}}" | j 'd["id"]')
curl -sf "${A[@]}" -X POST "$VAKA/api/v1/alert-rules/$MRULE/test" >/dev/null || fail "metric rule test"
for i in $(seq 1 10); do grep -q '^/metric metric_threshold ' "$HOOKS" && break; sleep 0.5; done
grep '^/metric metric_threshold ' "$HOOKS" | grep '"status":"firing"' | grep -q '"value":5' || fail "metric alert: $(grep '^/metric' "$HOOKS")"
echo "metrics ok"
# Web autocapture: rage and dead clicks are stored as type autocapture and grouped by page and
# selector; an error in the same session right after the clicks is linked.
AC=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects" -d "{\"name\":\"$SLUG-autocapture\",\"platform\":\"javascript\"}")
AC_KEY=$(echo "$AC" | j 'd["ingest_key"]'); AC_SLUG=$(echo "$AC" | j 'd["slug"]')
curl -sf -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $AC_KEY" -H 'content-type: application/json' -d '{"items":[
 {"type":"event","name":"$rage_click","url":"https://shop.example.com/cart","session_id":"ac1","props":{"selector":"button.apply","tag":"button","text":"Apply coupon","clicks":4}},
 {"type":"event","name":"$dead_click","url":"https://shop.example.com/cart","session_id":"ac1","props":{"selector":"button.apply","tag":"button","text":"Apply coupon","timeout_ms":2500}},
 {"type":"event","name":"$dead_click","url":"https://shop.example.com/","session_id":"ac2","props":{"selector":"div.hero > a.cta","tag":"a"}},
 {"type":"event","name":"$outbound","url":"https://shop.example.com/","session_id":"ac2","props":{"selector":"a","href":"https://docs.other.org/guide","host":"docs.other.org"}},
 {"type":"error","session_id":"ac1","exception":{"type":"TypeError","value":"coupon is null","stacktrace":[{"function":"applyCoupon","filename":"cart.js","lineno":7,"in_app":true}]}}
]}' >/dev/null || fail "autocapture ingest"
sleep 2
FR=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$AC_SLUG/analytics/frustration?since=1h")
[ "$(echo "$FR" | j '(d["totals"]["rage_clicks"], d["totals"]["dead_clicks"])')" = "(1, 2)" ] || fail "frustration totals: $FR"
[ "$(echo "$FR" | j '[(r["path"], r["selector"], r["rage_clicks"], r["dead_clicks"]) for r in d["rows"]][0]')" = "('/cart', 'button.apply', 1, 1)" ] || fail "frustration rows: $FR"
echo "$FR" | j 'd["rows"][0]["linked_issues"][0]["title"]' | grep -q 'coupon is null' || fail "frustration linked issue: $FR"
[ "$(echo "$FR" | j 'd["rows"][1]["linked_issues"]')" = "[]" ] || fail "frustration unlinked row: $FR"
AC_SUM=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$AC_SLUG/analytics/summary?since=1h")
[ "$(echo "$AC_SUM" | j 'd["totals"]["custom_events"]')" = "0" ] || fail "autocapture counted as custom: $AC_SUM"
curl -sf "${A[@]}" "$VAKA/api/v1/projects/$AC_SLUG/analytics/breakdown?dimension=prop:host&filter=event:%24outbound&since=1h" | grep -q docs.other.org || fail "outbound breakdown"
curl -sf "${A[@]}" -H 'accept: application/json, text/event-stream' -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"frustration_signals\",\"arguments\":{\"project\":\"$AC_SLUG\",\"since\":\"1h\",\"signal\":\"rage\"}}}" | j 'd["result"]["structuredContent"]["totals"]["dead_clicks"]' | grep -qx 0 || fail "mcp frustration_signals"
[ "$(curl -s -o /dev/null -w '%{http_code}' "${A[@]}" "$VAKA/api/v1/projects/$AC_SLUG/analytics/frustration?signal=bogus")" = 400 ] || fail "frustration bad signal"


# Session replay: refused until enabled; a gzipped segment (as sendBeacon sends it) and a plain
# one; summary, action log, DOM snapshot, issue filter, raw events (write access) and erasure.
RID="smoke-replay-$RANDOM$RANDOM"
REID=$(python3 -c 'import uuid; print(uuid.uuid4())')
RT=$(($(date +%s) * 1000 - 5000))
RDIR=$(mktemp -d)
python3 - "$RID" "$REID" "$RT" "$RDIR" <<'PY'
import gzip, json, sys
rid, eid, t, d = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4]
el = lambda i, tag, attrs, kids: {"type": 2, "id": i, "tagName": tag, "attributes": attrs, "childNodes": kids}
doc = {"type": 0, "id": 1, "childNodes": [el(2, "html", {}, [el(3, "body", {}, [
    el(4, "button", {"id": "pay"}, [{"type": 3, "id": 5, "textContent": "Pay now"}]),
    el(6, "input", {"type": "email", "name": "email"}, []),
    el(7, "p", {}, [{"type": 3, "id": 8, "textContent": "mail bob@example.com"}])])])]}
seg0 = {"replay_id": rid, "session_id": rid, "segment": 0, "trigger": "error", "release": "1.0.0", "user_id": "u1", "events": [
    {"type": 4, "timestamp": t, "data": {"href": "https://shop.example.com/checkout", "width": 1280, "height": 800}},
    {"type": 2, "timestamp": t + 1, "data": {"node": doc, "initialOffset": {"top": 0, "left": 0}}},
    {"type": 3, "timestamp": t + 500, "data": {"source": 5, "id": 6, "text": "*****"}},
    {"type": 3, "timestamp": t + 1000, "data": {"source": 2, "type": 2, "id": 5, "x": 1, "y": 1}}]}
seg1 = {"replay_id": rid, "session_id": rid, "segment": 1, "trigger": "error", "user_id": "u1", "events": [
    {"type": 5, "timestamp": t + 1100, "data": {"tag": "vaka.breadcrumb", "payload": {"category": "http", "data": {"method": "POST", "url": "/api/orders", "status_code": 500}}}},
    {"type": 5, "timestamp": t + 1200, "data": {"tag": "vaka.error", "payload": {"event_id": eid, "type": "ReplayError", "value": "card declined"}}},
    {"type": 5, "timestamp": t + 1300, "data": {"tag": "vaka.rage_click", "payload": {"node_id": 5, "count": 4}}}]}
open(f"{d}/seg0.json.gz", "wb").write(gzip.compress(json.dumps(seg0).encode()))
open(f"{d}/seg1.json", "w").write(json.dumps(seg1))
PY
rsend() { curl -s -o /dev/null -w '%{http_code}' -X POST "$VAKA/ingest/v1/replay?key=$KEY" -H 'content-type: text/plain' --data-binary "@$1"; }
[ "$(rsend "$RDIR/seg0.json.gz")" = 403 ] || fail "replay accepted while disabled"
curl -sf "${A[@]}" -X PATCH "$VAKA/api/v1/projects/$SLUG" -d '{"replay_enabled":true}' -o /dev/null && fail "replay_enabled needs an admin" || true
curl -sf -b "$JAR" -H 'content-type: application/json' -X PATCH "$VAKA/api/v1/projects/$SLUG" -d '{"replay_enabled":true,"replay_retention_days":14}' | j 'd["replay_enabled"]' | grep -qx True || fail "enable replay"
sleep 1.1 # ingest key cache
for _ in $(seq 1 70); do c=$(rsend "$RDIR/seg0.json.gz"); [ "$c" = 202 ] && break; sleep 1; done
[ "$c" = 202 ] || fail "replay segment 0: $c"
[ "$(rsend "$RDIR/seg1.json")" = 202 ] || fail "replay segment 1"
[ "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$VAKA/ingest/v1/replay?key=$KEY" -d '{"replay_id":"../../x","segment":0,"events":[{"type":4,"timestamp":1}]}')" = 400 ] || fail "replay bad id"
send "{\"items\":[{\"type\":\"error\",\"event_id\":\"$REID\",\"session_id\":\"$RID\",\"exception\":{\"type\":\"ReplayError\",\"value\":\"card declined\"}}]}" >/dev/null || fail "replay error"
sleep 2.5
RL=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/replays?has_errors=true")
[ "$(echo "$RL" | j '[(r["replay_id"], r["segments"], r["clicks"], r["rage_clicks"], r["playable"]) for r in d["replays"]]')" = "[('$RID', 2, 1, 1, True)]" ] || fail "replay list: $RL"
RISSUE=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/issues?since=1h" | j '[i["short_id"] for i in d["issues"] if i["title"].startswith("ReplayError")][0]')
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/replays?issue=$RISSUE" | j 'len(d["replays"])')" = 1 ] || fail "replay issue filter"
RG=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/replays/$RID")
echo "$RG" | j '"\n".join(e["text"] for e in d["action_log"])' > "$RDIR/log.txt"
grep -q 'click button "Pay now" (button#pay)' "$RDIR/log.txt" || fail "replay log click: $(cat "$RDIR/log.txt")"
grep -q 'POST /api/orders → 500' "$RDIR/log.txt" || fail "replay log http"
grep -q "error ReplayError: card declined ($RISSUE)" "$RDIR/log.txt" || fail "replay log error: $(cat "$RDIR/log.txt")"
RS=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG/replays/$RID/snapshot?at=error")
echo "$RS" | j 'd["html"]' | grep -q '\[email\]' || fail "replay scrub: $RS"
curl -sf --compressed "${A[@]}" "$VAKA/api/v1/projects/$SLUG/replays/$RID/events" | j 'len(d)' | grep -qx 7 || fail "replay events"
curl -sf "${A[@]}" -H 'accept: application/json, text/event-stream' -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"get_fix_context\",\"arguments\":{\"issue\":\"$RISSUE\"}}}" | j 'd["result"]["structuredContent"]["replay"]["replay_id"]' | grep -qx "$RID" || fail "fix context replay"
RO=$(curl -sf -b "$JAR" -X POST "$VAKA/api/v1/tokens" -H 'content-type: application/json' -d "{\"name\":\"smoke-ro\",\"scope\":\"read\",\"project\":\"$SLUG\"}" | j 'd["token"]')
[ "$(curl -s -o /dev/null -w '%{http_code}' -H "authorization: Bearer $RO" "$VAKA/api/v1/projects/$SLUG/replays/$RID/events")" = 403 ] || fail "replay events need write access"
[ "$(curl -s -o /dev/null -w '%{http_code}' -H "authorization: Bearer $RO" "$VAKA/api/v1/projects/$SLUG/replays/$RID")" = 200 ] || fail "replay log readable with read token"
if [ -n "${ARTIFACT_DIR:-}" ]; then ls "$ARTIFACT_DIR"/replays/*/"$RID"/00001.json.gz >/dev/null || fail "replay file"; fi
# Event attachments: files uploaded next to an error event, text read inline (scrubbed).
ATT=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects" -d "{\"name\":\"$SLUG-attachments\",\"platform\":\"node\"}")
ATT_KEY=$(echo "$ATT" | j 'd["ingest_key"]'); ATT_SLUG=$(echo "$ATT" | j 'd["slug"]')
AEID=$(python3 -c 'import uuid; print(uuid.uuid4())')
curl -sf -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $ATT_KEY" -H 'content-type: application/json' \
  -d "{\"items\":[{\"type\":\"error\",\"event_id\":\"$AEID\",\"user_id\":\"u-att\",\"exception\":{\"type\":\"IOError\",\"value\":\"disk full\"}}]}" >/dev/null || fail "attachment error ingest"
sleep 2
ALOG=$(mktemp); ABIN=$(mktemp)
{ for i in $(seq 1 200); do echo "line $i ok"; done; echo "connecting with password=hunter2"; echo "FATAL disk full"; } > "$ALOG"
printf 'BIN\000\001\002' > "$ABIN"
AUP=$(curl -sf -X POST "$VAKA/ingest/v1/attachments" -H "x-vaka-key: $ATT_KEY" -F "event_id=$AEID" -F "file=@$ALOG;filename=app.log;type=text/plain" -F "file=@$ABIN;filename=../core.bin") || fail "attachment upload"
AID=$(echo "$AUP" | j '[a for a in d["attachments"] if a["name"]=="app.log"][0]["id"]')
echo "$AUP" | j '[a["name"] for a in d["attachments"]]' | grep -q "'core.bin'" || fail "attachment name cleaning: $AUP"
[ "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$VAKA/ingest/v1/attachments" -H "x-vaka-key: $ATT_KEY" -F "file=@$ALOG")" = 400 ] || fail "attachment without event_id"
[ "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$VAKA/ingest/v1/attachments" -F "event_id=$AEID" -F "file=@$ALOG")" = 401 ] || fail "attachment without key"
curl -sf -X POST "$VAKA/ingest/v1/attachments" -H "x-vaka-key: $ATT_KEY" -F "event_id=$(python3 -c 'import uuid; print(uuid.uuid4())')" -F "file=@$ALOG;filename=early.log" >/dev/null || fail "attachment before event"
AEV=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$ATT_SLUG/events/$AEID")
[ "$(echo "$AEV" | j 'len(d["attachments"])')" = "2" ] || fail "event attachments: $AEV"
AGET=$(curl -sf "${A[@]}" "$VAKA/api/v1/attachments/$AID?max_bytes=200")
echo "$AGET" | j 'd["content"]' | grep -q 'FATAL disk full' || fail "attachment tail: $AGET"
echo "$AGET" | grep -q hunter2 && fail "attachment not scrubbed: $AGET"
[ "$(echo "$AGET" | j 'd["truncated"]')" = "True" ] || fail "attachment truncation: $AGET"
curl -sf -D - -o /dev/null "${A[@]}" "$VAKA/api/v1/attachments/$AID/download" | grep -qi 'content-disposition: attachment' || fail "attachment download"
AMCP=$(curl -sf "${M[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":30,\"method\":\"tools/call\",\"params\":{\"name\":\"get_attachment\",\"arguments\":{\"attachment_id\":\"$AID\",\"part\":\"head\",\"max_bytes\":100}}}")
echo "$AMCP" | j 'd["result"]["structuredContent"]["content"]' | grep -q 'line 1 ok' || fail "mcp get_attachment: $AMCP"
AISSUE=$(echo "$AEV" | j 'd["issue_id"]')
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/issues/$AISSUE" | j 'd["attachments"]["count"]')" = "2" ] || fail "issue attachments"
curl -sf "${M[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":31,\"method\":\"tools/call\",\"params\":{\"name\":\"list_attachments\",\"arguments\":{\"project\":\"$ATT_SLUG\",\"issue\":\"$AISSUE\"}}}" | j 'len(d["result"]["structuredContent"]["attachments"])' | grep -qx 2 || fail "mcp list_attachments"
AGD=$(curl -sf "${A[@]}" -X DELETE "$VAKA/api/v1/projects/$ATT_SLUG/users/u-att")
[ "$(echo "$AGD" | j 'd["attachments"]')" = "2" ] || fail "gdpr attachments: $AGD"
[ "$(curl -s -o /dev/null -w '%{http_code}' "${A[@]}" "$VAKA/api/v1/attachments/$AID")" = 404 ] || fail "attachment survived erasure"

# Minidumps: a synthetic Windows x86-64 crash (scripts/fixtures/crashy.dmp) walked with its Breakpad .sym.
FIX="$(cd "$(dirname "$0")" && pwd)/fixtures"
curl -sf -H "authorization: Bearer $TOKEN" -X POST "$VAKA/api/v1/projects/$ATT_SLUG/artifacts" -F kind=native -F "file=@$FIX/crashy.sym" >/dev/null || fail "breakpad sym upload"
MDID=$(curl -sf -X POST "$VAKA/ingest/v1/minidump?key=$ATT_KEY" -F prod=Crashy -F ver=2.0.0 -F channel=beta -F "upload_file_minidump=@$FIX/crashy.dmp" -F "log=@$ALOG;filename=crash.log") || fail "minidump upload"
python3 -c "import uuid,sys; uuid.UUID(sys.argv[1])" "$MDID" || fail "minidump response: $MDID"
[ "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$VAKA/ingest/v1/minidump?key=$ATT_KEY" -F "upload_file_minidump=@$ALOG")" = 400 ] || fail "non-minidump accepted"
MEV=""
for _ in $(seq 1 30); do MEV=$(curl -s "${A[@]}" "$VAKA/api/v1/projects/$ATT_SLUG/events/$MDID"); echo "$MEV" | grep -q '"exceptions"' && break; sleep 1; done
echo "$MEV" | j 'd["exceptions"][0]["type"]' | grep -q EXCEPTION_ACCESS_VIOLATION || fail "minidump event: $MEV"
[ "$(echo "$MEV" | j 'd["exceptions"][0]["stacktrace"][0]["function"]')" = "write_config" ] || fail "minidump symbols: $MEV"
[ "$(echo "$MEV" | j 'd["exceptions"][0]["stacktrace"][1]["function"]')" = "main" ] || fail "minidump cfi walk: $MEV"
[ "$(echo "$MEV" | j 'd["release"]')" = "Crashy@2.0.0" ] || fail "minidump release: $MEV"
[ "$(echo "$MEV" | j 'sorted(a["kind"] for a in d["attachments"])')" = "['attachment', 'minidump']" ] || fail "minidump attachments: $MEV"

# File retention: identical debug files are stored once, old releases' files go on cleanup.
FR=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects" -d "{\"name\":\"$SLUG-files\",\"platform\":\"javascript\"}")
FR_SLUG=$(echo "$FR" | j 'd["slug"]'); FR_ID=$(echo "$FR" | j 'd["id"]')
[ "$(echo "$FR" | j 'd["file_retention"]["debug_keep_releases"]')" = 10 ] || fail "file_retention default: $FR"
curl -sf "${A[@]}" -X PATCH "$VAKA/api/v1/projects/$FR_SLUG" -d '{"file_retention":{"debug_keep_releases":2}}' | j 'd["file_retention"]["debug_keep_releases"]' | grep -qx 2 || fail "file_retention patch"
[ "$(curl -s -o /dev/null -w '%{http_code}' "${A[@]}" -X PATCH "$VAKA/api/v1/projects/$FR_SLUG" -d '{"file_retention":{"debug_keep_releases":-1}}')" = 400 ] || fail "file_retention range"
[ "$(curl -s -o /dev/null -w '%{http_code}' "${A[@]}" -X PATCH "$VAKA/api/v1/projects/$FR_SLUG" -d '{"file_retention":{"keep":1}}')" = 422 ] || fail "file_retention unknown field"
fr_up() { curl -sf -H "authorization: Bearer $TOKEN" -X POST "$VAKA/api/v1/projects/$FR_SLUG/artifacts" -F kind=sourcemap -F "release=$1" -F name=/assets/app.js -F "file=@$SMF"; }
[ "$(fr_up 1.0.0 | j 'd["deduplicated"]')" = False ] || fail "first upload deduplicated"
[ "$(fr_up 1.0.0 | j '(d["duplicate"], d["deduplicated"])')" = "(True, True)" ] || fail "duplicate upload"
[ "$(fr_up 1.1.0 | j '(d["duplicate"], d["deduplicated"])')" = "(False, True)" ] || fail "same file, new release"
fr_up 1.2.0 >/dev/null || fail "upload 1.2.0"
FRU=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$FR_SLUG/storage")
[ "$(echo "$FRU" | j '(d["debug_files"]["files"], d["debug_files"]["uploads"], d["debug_files"]["releases"])')" = "(1, 3, 3)" ] || fail "storage usage: $FRU"
[ "$(echo "$FRU" | j 'd["pending_cleanup"]["debug_files"]["releases_deleted"]')" = "['1.0.0']" ] || fail "pending cleanup: $FRU"
if [ -n "${ARTIFACT_DIR:-}" ]; then
  echo orphan > "$ARTIFACT_DIR/$FR_ID/orphan-upload"; touch -d '2 days ago' "$ARTIFACT_DIR/$FR_ID/orphan-upload"
fi
FRC=$(curl -sf "${A[@]}" -X POST "$VAKA/api/v1/projects/$FR_SLUG/storage/cleanup" -d '{"dry_run":false}')
[ "$(echo "$FRC" | j '(d["debug_files"]["uploads_deleted"], d["debug_files"]["files_deleted"])')" = "(1, 0)" ] || fail "cleanup: $FRC"
[ "$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$FR_SLUG/artifacts" | j 'sorted(a["release"] for a in d["artifacts"])')" = "['1.1.0', '1.2.0']" ] || fail "artifacts after cleanup"
if [ -n "${ARTIFACT_DIR:-}" ]; then
  [ "$(echo "$FRC" | j 'd["orphaned_files"]["files_deleted"]')" = 1 ] || fail "orphan sweep: $FRC"
  [ ! -e "$ARTIFACT_DIR/$FR_ID/orphan-upload" ] || fail "orphan file left"
  [ "$(find "$ARTIFACT_DIR/$FR_ID" -type f | wc -l)" = 1 ] || fail "shared debug file removed"
fi
FRM=$(curl -sf "${M[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":40,\"method\":\"tools/call\",\"params\":{\"name\":\"update_project\",\"arguments\":{\"project\":\"$FR_SLUG\",\"file_retention\":{\"debug_keep_releases\":1,\"debug_max_storage_mb\":500}}}}")
[ "$(echo "$FRM" | j '(d["result"]["structuredContent"]["file_retention"]["debug_keep_releases"], d["result"]["structuredContent"]["file_retention"]["debug_max_storage_mb"])')" = "(1, 500)" ] || fail "mcp file_retention: $FRM"
FRM=$(curl -sf "${M[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":41,\"method\":\"tools/call\",\"params\":{\"name\":\"cleanup_storage\",\"arguments\":{\"project\":\"$FR_SLUG\"}}}")
[ "$(echo "$FRM" | j '(d["result"]["structuredContent"]["dry_run"], d["result"]["structuredContent"]["debug_files"]["releases_deleted"])')" = "(True, ['1.1.0'])" ] || fail "mcp cleanup_storage dry run: $FRM"
curl -sf "${M[@]}" -X POST "$VAKA/mcp" -d "{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"tools/call\",\"params\":{\"name\":\"storage_usage\",\"arguments\":{\"project\":\"$FR_SLUG\"}}}" | j 'd["result"]["structuredContent"]["debug_files"]["uploads"]' | grep -qx 2 || fail "mcp storage_usage"

# GDPR
GD=$(curl -sf "${A[@]}" -X DELETE "$VAKA/api/v1/projects/$SLUG/users/u1")
echo "$GD" | j 'd["errors"]' | grep -q 1 || fail "gdpr: $GD"
[ "$(echo "$GD" | j 'd["feedback"]')" = "1" ] || fail "gdpr feedback: $GD"
[ "$(echo "$GD" | j 'd["replays"]')" = "1" ] || fail "gdpr replays: $GD"
if [ -n "${ARTIFACT_DIR:-}" ]; then ! ls "$ARTIFACT_DIR"/replays/*/"$RID" >/dev/null 2>&1 || fail "replay files left after erasure"; fi

# Project deletion: the admin UI asks twice (impact summary, then type the slug); the API needs
# an admin user (tokens never) and ?confirm=<slug>. Deletes rows everywhere and the files.
PID=$(curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG" | j 'd["id"]')
ch_rows() { # total rows for the project across ClickHouse tables (needs CH_URL, CH_DB)
  local n=0 t
  for t in errors sessions events spans logs replay_segments identities profile_ops ingest_outcomes; do
    n=$((n + $(curl -sf "$CH_URL/?database=$CH_DB" -H "X-ClickHouse-User: ${CH_USER:-vaka}" -H "X-ClickHouse-Key: ${CH_PASSWORD:-vaka}" \
      --data-binary "SELECT count() FROM $t WHERE project_id = '$1'")))
  done
  echo $n
}
if [ -n "${CH_URL:-}" ]; then [ "$(ch_rows "$PID")" -gt 0 ] || fail "no ClickHouse rows before delete"; fi
DEL1=$(curl -sf -b "$JAR" "$VAKA/ui/projects/$SLUG/delete") || fail "delete step 1"
echo "$DEL1" | grep -q "Step 1 of 2" || fail "delete step 1 page"
echo "$DEL1" | grep -q "error events" || fail "delete impact summary"
curl -sf -b "$JAR" "$VAKA/ui/projects/$SLUG/delete?step=confirm" | grep -q "Step 2 of 2" || fail "delete step 2 page"
curl -sf -b "$JAR" "$VAKA/ui/projects/$SLUG" | grep -q "Danger zone" || fail "danger zone"
LOC=$(curl -s -o /dev/null -w '%{redirect_url}' -b "$JAR" -X POST "$VAKA/ui/projects/$SLUG/delete" -d "confirm=not-$SLUG")
echo "$LOC" | grep -q "step=confirm&flash=error" || fail "wrong confirmation accepted: $LOC"
[ "$(curl -s -o /dev/null -w '%{http_code}' -b "$JAR" -H "Origin: https://evil.example" -X POST "$VAKA/ui/projects/$SLUG/delete" -d "confirm=$SLUG")" = 403 ] || fail "cross-site delete"
[ "$(curl -s -o /dev/null -w '%{http_code}' "${A[@]}" -X DELETE "$VAKA/api/v1/projects/$SLUG?confirm=$SLUG")" = 403 ] || fail "token deleted a project"
[ "$(curl -s -o /dev/null -w '%{http_code}' -b "$JAR" -X DELETE "$VAKA/api/v1/projects/$SLUG")" = 400 ] || fail "delete without confirm"
curl -sf "${A[@]}" "$VAKA/api/v1/projects/$SLUG" >/dev/null || fail "project gone before confirmation"
LOC=$(curl -s -o /dev/null -w '%{redirect_url}' -b "$JAR" -X POST "$VAKA/ui/projects/$SLUG/delete" -d "confirm=$SLUG")
echo "$LOC" | grep -q "/ui?flash=Deleted" || fail "delete: $LOC"
[ "$(curl -s -o /dev/null -w '%{http_code}' "${A[@]}" "$VAKA/api/v1/projects/$SLUG")" = 404 ] || fail "project still there"
[ "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$VAKA/ingest/v1/batch" -H "x-vaka-key: $KEY" -H 'content-type: application/json' -d '{"items":[{"type":"event","name":"x"}]}')" = 401 ] || fail "ingest key still works"
if [ -n "${CH_URL:-}" ]; then [ "$(ch_rows "$PID")" = 0 ] || fail "ClickHouse rows left after delete"; fi
if [ -n "${ARTIFACT_DIR:-}" ]; then
  for d in "$ARTIFACT_DIR/$PID" "$ARTIFACT_DIR/attachments/$PID" "$ARTIFACT_DIR/feedback/$PID" "$ARTIFACT_DIR/replays/$PID"; do [ ! -e "$d" ] || fail "$d left after delete"; done
fi
FRD=$(curl -sf -b "$JAR" -X DELETE "$VAKA/api/v1/projects/$FR_SLUG?confirm=$FR_SLUG") || fail "api delete"
[ "$(echo "$FRD" | j 'd["deleted"]["debug_files"]')" = 2 ] || fail "api delete report: $FRD"
if [ -n "${ARTIFACT_DIR:-}" ]; then [ ! -e "$ARTIFACT_DIR/$FR_ID" ] || fail "debug files left after delete"; fi
echo "SMOKE OK"
