# Performance tracing

Vaka stores spans. A span is a timed operation, and spans make traces. A span without a parent is
a transaction: a page load, a screen, an HTTP request that your server handles, or a background
job. Agents use the REST API or MCP tools to find slow endpoints, slow app starts, poor Web
Vitals and releases that made the app slower.

## Send spans

Send `span` items in `/ingest/v1/batch`, or send an array to `POST /ingest/v1/spans`:

```json
{"type": "span", "trace_id": "4bf92f3577b34da6a3ce929d0e0e4736", "span_id": "00f067aa0ba902b7",
 "name": "GET /api/carts/123", "op": "http.server", "start_timestamp": "2026-11-13T10:00:00.000Z",
 "timestamp": "2026-11-13T10:00:00.250Z", "status": "ok", "release": "1.4.0",
 "http": {"method": "GET", "status_code": 200}}
```

| Field | Meaning |
| --- | --- |
| `trace_id` | Required. Up to 64 characters (W3C: 32 hex). |
| `span_id`, `parent_span_id` | Spans without `parent_span_id` are transactions. |
| `is_transaction` | `true` for a span with a parent in a different service (default: true for `kind: "server"`). |
| `name` | What ran. Vaka groups HTTP and page names: `/users/123` becomes `/users/:id`. |
| `op` | `http.server`, `http.client`, `db`, `pageload`, `navigation`, `app.start.cold`, `app.start.warm`, `web.vitals`, `function`, ... |
| `start_timestamp`, `timestamp` | RFC 3339, unix seconds or unix milliseconds. Or give `duration_ms`. |
| `status` | `ok`, `error` or `cancelled`. An HTTP status of 500 or more also counts as an error. |
| `transaction` | The transaction of a child span. Optional. For root spans, the default is the name of the root. |
| `release`, `environment`, `platform`, `service`, `session_id`, `user_id` | As for other items. |
| `http` | `{method, status_code}` |
| `attributes` | Flat keys and values, at most 64. |
| `measurements` | Numbers, at most 32. Web Vitals use `lcp`, `inp`, `cls`, `fcp`, `ttfb` (ms; CLS has no unit). |

Errors can have `trace_id` (or `contexts.trace.trace_id`). `get_trace` lists them. Vaka also
accepts OpenTelemetry traces (see [OpenTelemetry](opentelemetry.md)).

- **App starts**: send a root span with op `app.start.cold` (from process start to the first
  frame) or `app.start.warm`.
- **Web Vitals**: send one span for each page view with op `web.vitals`, the page path as
  `transaction` and the vitals as `measurements`. The JavaScript SDK does this when you set
  `tracesSampleRate`.

## Queries

| REST (`/api/v1/projects/{p}/...`) | MCP | What it answers |
| --- | --- | --- |
| `performance/summary` | `performance_summary` | p50/p75/p95/p99, throughput and error rate for each transaction (`op`, `sort`). |
| `performance/endpoints` | `slow_endpoints` | The slowest `http.server*` endpoints by p95, with total time and 5xx counts (`min_count`). |
| `performance/app-start` | `app_startup` | Cold and warm start p50/p95 for each release. |
| `performance/web-vitals` | `web_vitals` | The p75 of each vital with its rating (good / needs-improvement / poor) and shares, for all pages and for each page. |
| `performance/traces` | `list_slow_traces` | The slowest single traces (`min_ms`). |
| `traces/{trace_id}` | `get_trace` | The span tree with offsets and self time, and the errors in the trace. |
| `performance/breakdown` | `span_breakdown` | Where the time of a transaction goes (child spans by op and name). Needs `transaction`. With CPU profiles, also `hot_functions`. |
| `profiles/hotspots` | `profile_hotspots` | Hot functions and lines from CPU profiles ([profiling.md](profiling.md)). |
| `profiles/compare` | `compare_profile_hotspots` | Functions with a different share of CPU time between releases. |
| `performance/compare` | `compare_release_performance` | p95 and Web Vitals regressions from `base` to `target` (`min_count`, default 20; `threshold`, default 0.2). |

Common filters: `since` (default 24h), `until`, `environment`, `release`, `transaction`, `limit`.
`op` filters accept `*` at the end for a prefix (`http.*`).

## Database, HTTP, cache and queue insights

These queries read child spans. They follow the OpenTelemetry semantic conventions, so OTLP traces
work without more setup. `transaction` limits them to the traces of one transaction.

| REST (`/api/v1/projects/{p}/...`) | MCP | What it answers |
| --- | --- | --- |
| `performance/db-queries` | `db_queries` | Queries by normalized statement (literals become `?`): count, calls for each trace, avg/p50/p95, total time, share of database time, errors and the slowest trace. Parameters: `query`, `system`, `sort` (total, count, p95, avg, per_trace, errors). |
| `performance/http-dependencies` | `http_dependencies` | Outbound calls by host or route: count, p50/p95, total time, failure rate (5xx or error), 4xx count and calls for each trace. Parameters: `group_by` (host or route), `host`. |
| `performance/caches` | `cache_stats` | Reads, writes, hits, misses, hit rate, read latency and item size for each key pattern. `user:42:profile` groups as `user:*:profile`. |
| `performance/queues` | `queue_stats` | For each destination: published, processed, failures, processing p95, wait before processing (avg/p95), retries and backlog growth. |

The spans need these values:

| Insight | op | Attributes |
| --- | --- | --- |
| Database | `db` or `db.*`. OTLP spans with `db.system` map to `db`. | `db.query.text` or `db.statement` (else the span name), `db.system.name` or `db.system`. |
| HTTP | `http.client` | The host from `server.address`, `url.full` or `http.url`. A name such as `GET https://api.example.com/x` also works. |
| Cache | `cache.get`, `cache.put` (any `cache.*`) | `cache.key`, `cache.hit` (true/false), `cache.item_size` (bytes), `cache.system`. |
| Queue | `queue.publish`, `queue.process`. OTLP producer and consumer spans with `messaging.system` map to these. | `messaging.destination.name`, `messaging.system`, and optional `messaging.message.receive.latency` (ms) and `messaging.message.retry.count`. |

The wait time is `messaging.message.receive.latency` when it is set. If not, it is the time from
the publish span to a process span that is its child in the same trace.

The Web Vitals ratings follow web.dev:

| Vital | Good up to | Poor above |
| --- | --- | --- |
| LCP | 2500 ms | 4000 ms |
| INP | 200 ms | 500 ms |
| CLS | 0.1 | 0.25 |
| FCP | 1800 ms | 3000 ms |
| TTFB | 800 ms | 1800 ms |

## Performance issues

Vaka scans new spans every minute (approximately 90 seconds after they end). It makes known bad
patterns into issues of kind `performance`. These issues are like error issues: they have short
ids, status, assignment, `Fixes <ID>` in commits and alerts. `new_issue` and `regression` rules
send notifications for them. Filter with `"issue_kind": "performance"` or `"error"`. Their level
is `warning`.

| Detector | Matches | Grouped by |
| --- | --- | --- |
| `n_plus_one_db` | The same normalized query 5 or more times under one parent span, 50 ms or more in total. | Transaction + query |
| `n_plus_one_http` | The same host and route 5 or more times under one parent span, 100 ms or more in total. | Transaction + host and route |
| `slow_db_query` | A SELECT (or WITH) query of 1 s or more. | Transaction + query |
| `consecutive_http` | 3 or more HTTP calls (100 ms or more each) in sequence under one parent, when parallel calls would save 300 ms or more. | Transaction + routes |
| `render_blocking_asset` | A `resource.*` span with `resource.render_blocking_status: blocking` that used a third or more of the FCP of the page (`fcp` measurement on the `pageload` or `web.vitals` span). | Page + asset URL (content hashes become `*`) |
| `main_thread_io` | `file.*`, `db`, `http.client`, `serialize*`, `json.*`, `xml.*`, `io.*` or `image.decode*` spans of 16 ms or more on the main thread (`thread.name: main`, or `thread.main` / `blocked_main_thread: true`). | Transaction + op and name |

Each trace that matches is one occurrence:

- `list_issue_events` lists occurrences (trace id, span count, total time, and evidence such as
  `could_save_ms`).
- `get_issue` adds the detector, the query or URL, a fix suggestion and the spans of the latest
  occurrence.
- `get_fix_context` returns the same data with a suggested branch and commit trailer.

A trace counts only one time for each detector. Thus scans never count two times.

To run the detectors on demand, use `detect_performance_issues` (MCP) or
`POST /api/v1/projects/{p}/performance/issues/detect` with `{since?, until?, dry_run?}`.

- A dry run (the default) only reports findings.
- `dry_run: false` creates issues and needs a write token.

Set `VAKA_PERF_ISSUES=off` to stop the background scan.

The JavaScript SDK sends the spans that the browser detectors need (render-blocking resources and
FCP on the page load). Mobile and backend SDKs can set `thread.name` on spans for the main-thread
detection.

## Regression alerts

An alert rule with `"trigger": "perf_regression"` compares the newest release with spans and the
previous release every 10 minutes. It sends one notification for each release when:

- the p95 of a transaction increased by more than `threshold` percent (default 20, with at least
  20 samples in both releases and more than 10 ms), or
- a Web Vital became worse and its rating is no longer good.

A test of the rule sends the current comparison immediately. See [alerts](alerts.md).
