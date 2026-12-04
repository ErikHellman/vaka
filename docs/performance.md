# Performance tracing

Vaka stores spans: timed operations grouped into traces. A span without a parent is a
transaction (a page load, a screen, an HTTP request handled by your server, a background job).
Agents use the REST API or MCP tools to find slow endpoints, slow app starts, poor Web Vitals and
releases that made things slower.

## Sending spans

Send `span` items in `/ingest/v1/batch` (or an array to `POST /ingest/v1/spans`):

```json
{"type": "span", "trace_id": "4bf92f3577b34da6a3ce929d0e0e4736", "span_id": "00f067aa0ba902b7",
 "name": "GET /api/carts/123", "op": "http.server", "start_timestamp": "2026-11-13T10:00:00.000Z",
 "timestamp": "2026-11-13T10:00:00.250Z", "status": "ok", "release": "1.4.0",
 "http": {"method": "GET", "status_code": 200}}
```

| Field | Meaning |
| --- | --- |
| `trace_id` | Required, up to 64 characters (W3C: 32 hex) |
| `span_id`, `parent_span_id` | Spans without `parent_span_id` are transactions |
| `is_transaction` | `true` for a span whose parent is in another service (default: true for `kind: "server"`) |
| `name` | What ran. HTTP and page names are grouped: `/users/123` becomes `/users/:id` |
| `op` | `http.server`, `http.client`, `db`, `pageload`, `navigation`, `app.start.cold`, `app.start.warm`, `web.vitals`, `function`, ... |
| `start_timestamp`, `timestamp` | RFC 3339, unix seconds or unix millis. Or give `duration_ms` |
| `status` | `ok`, `error` or `cancelled` (an HTTP status of 500 or more also counts as an error) |
| `transaction` | The transaction a child span belongs to (optional; defaults to the root's name for roots) |
| `release`, `environment`, `platform`, `service`, `session_id`, `user_id` | As for other items |
| `http` | `{method, status_code}` |
| `attributes` | Flat key/values, at most 64 |
| `measurements` | Numbers, at most 32. Web Vitals use `lcp`, `inp`, `cls`, `fcp`, `ttfb` (ms, CLS unitless) |

Errors can carry `trace_id` (or `contexts.trace.trace_id`); `get_trace` lists them. OpenTelemetry
traces are accepted too (see the OpenTelemetry section once enabled).

App starts: send a root span with op `app.start.cold` (process start to first frame) or
`app.start.warm`. Web Vitals: one span per page view with op `web.vitals`, the page path as
`transaction` and the vitals as `measurements`. The JavaScript SDK does this with
`tracesSampleRate`.

## Queries

| REST (`/api/v1/projects/{p}/...`) | MCP | What it answers |
| --- | --- | --- |
| `performance/summary` | `performance_summary` | p50/p75/p95/p99, throughput and error rate per transaction (`op`, `sort`) |
| `performance/endpoints` | `slow_endpoints` | Slowest `http.server*` endpoints by p95, with total time and 5xx counts (`min_count`) |
| `performance/app-start` | `app_startup` | Cold and warm start p50/p95 by release |
| `performance/web-vitals` | `web_vitals` | p75 per vital with rating (good / needs-improvement / poor) and shares, overall and by page |
| `performance/traces` | `list_slow_traces` | Slowest individual traces (`min_ms`) |
| `traces/{trace_id}` | `get_trace` | The span tree with offsets and self time, plus errors in the trace |
| `performance/breakdown` | `span_breakdown` | Where a transaction's time goes (child spans by op and name); needs `transaction`. With CPU profiles, also `hot_functions` |
| `profiles/hotspots` | `profile_hotspots` | Hot functions and lines from CPU profiles ([profiling.md](profiling.md)) |
| `profiles/compare` | `compare_profile_hotspots` | Functions whose share of CPU time changed between releases |
| `performance/compare` | `compare_release_performance` | p95 and Web Vitals regressions from `base` to `target` (`min_count`, default 20; `threshold`, default 0.2) |

Common filters: `since` (default 24h), `until`, `environment`, `release`, `transaction`, `limit`.
`op` filters accept a trailing `*` for a prefix (`http.*`).

## Database, HTTP, cache and queue insights

These read child spans and follow OpenTelemetry semantic conventions, so OTLP traces work without
extra setup. `transaction` limits them to the traces of one transaction.

| REST (`/api/v1/projects/{p}/...`) | MCP | What it answers |
| --- | --- | --- |
| `performance/db-queries` | `db_queries` | Queries by normalized statement (literals become `?`): count, calls per trace, avg/p50/p95, total time, share of database time, errors, slowest trace (`query`, `system`, `sort`: total, count, p95, avg, per_trace, errors) |
| `performance/http-dependencies` | `http_dependencies` | Outbound calls by host or route: count, p50/p95, total time, failure rate (5xx or error), 4xx count, calls per trace (`group_by`: host or route, `host`) |
| `performance/caches` | `cache_stats` | Reads, writes, hits, misses, hit rate, read latency and item size per key pattern (`user:42:profile` groups as `user:*:profile`) |
| `performance/queues` | `queue_stats` | Per destination: published, processed, failures, processing p95, wait before processing (avg/p95), retries, backlog growth |

What the spans need:

| Insight | op | Attributes |
| --- | --- | --- |
| Database | `db` or `db.*` (OTLP spans with `db.system` map to `db`) | `db.query.text` or `db.statement` (else the span name), `db.system.name` or `db.system` |
| HTTP | `http.client` | Host from `server.address`, `url.full` or `http.url`; a name like `GET https://api.example.com/x` works too |
| Cache | `cache.get`, `cache.put` (any `cache.*`) | `cache.key`, `cache.hit` (true/false), `cache.item_size` (bytes), `cache.system` |
| Queue | `queue.publish`, `queue.process` (OTLP producer/consumer spans with `messaging.system` map to these) | `messaging.destination.name`, `messaging.system`, optional `messaging.message.receive.latency` (ms) and `messaging.message.retry.count` |

Wait time is `messaging.message.receive.latency` when set, else the time from the publish span to a
process span that is its child in the same trace.

Web Vitals ratings follow web.dev: LCP good up to 2500 ms and poor above 4000; INP 200/500 ms;
CLS 0.1/0.25; FCP 1800/3000 ms; TTFB 800/1800 ms.

## Performance issues

Vaka scans new spans every minute (about 90 seconds after they end) and turns known anti-patterns
into issues of kind `performance`. They live with error issues: short ids, status, assignment,
`Fixes <ID>` in commits, alerts (`new_issue` and `regression` rules fire for them; filter with
`"issue_kind": "performance"` or `"error"`). Their level is `warning`.

| Detector | Matches | Grouped by |
| --- | --- | --- |
| `n_plus_one_db` | The same normalized query 5+ times under one parent span, 50 ms or more in total | Transaction + query |
| `n_plus_one_http` | The same host and route 5+ times under one parent span, 100 ms or more in total | Transaction + host and route |
| `slow_db_query` | A SELECT (or WITH) query of 1 s or more | Transaction + query |
| `consecutive_http` | 3+ HTTP calls (100 ms+ each) one after another under one parent, where running them in parallel would save 300 ms or more | Transaction + routes |
| `render_blocking_asset` | A `resource.*` span with `resource.render_blocking_status: blocking` that took a third or more of the page's FCP (`fcp` measurement on the `pageload` or `web.vitals` span) | Page + asset URL (content hashes become `*`) |
| `main_thread_io` | `file.*`, `db`, `http.client`, `serialize*`, `json.*`, `xml.*`, `io.*` or `image.decode*` spans of 16 ms or more on the main thread (`thread.name: main`, or `thread.main` / `blocked_main_thread: true`) | Transaction + op and name |

Each trace that matches is one occurrence: `list_issue_events` lists occurrences (trace id,
span count, total time, evidence such as `could_save_ms`), `get_issue` adds the detector, the
offending query or URL, a fix suggestion and the latest occurrence's spans, and `get_fix_context`
returns the same with a suggested branch and commit trailer. A trace counts once per detector,
so scans never double count.

Run the detectors on demand with `detect_performance_issues` (MCP) or
`POST /api/v1/projects/{p}/performance/issues/detect` with `{since?, until?, dry_run?}`. A dry run
(the default) only reports findings; `dry_run: false` creates issues and needs a write token. Set
`VAKA_PERF_ISSUES=off` to turn off the background scan.

The JavaScript SDK sends the spans the browser detectors need (render-blocking resources and FCP on
the page load). Mobile and backend SDKs can set `thread.name` on spans for main-thread detection.

## Regression alerts

An alert rule with `"trigger": "perf_regression"` compares the newest release with spans against
the previous one every 10 minutes and notifies once per release when a transaction's p95 grew by
more than `threshold` percent (default 20, with at least 20 samples in both releases and more than
10 ms) or a Web Vital got worse and is no longer rated good. Testing the rule sends the current
comparison right away. See [alerts](alerts.md).
