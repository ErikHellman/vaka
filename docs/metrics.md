# Custom metrics

Apps send their own numbers (orders placed, queue depth, cache hit time, active accounts) as
metrics, and agents query them with `list_metrics` and `query_metric` next to errors and traces.

There are four kinds:

| Kind | What one data point means | Default aggregate | Other aggregates |
| --- | --- | --- | --- |
| `counter` | Add `value` (default 1) | `sum` | `count` (increments), `rate` (per second), `avg`, `min`, `max` |
| `gauge` | The current reading | `avg` | `last`, `min`, `max`, `sum`, `count` |
| `distribution` | One sample (a latency, a size) | `p95` | `p50`, `p75`, `p90`, `p99`, `avg`, `min`, `max`, `sum`, `count`, `rate` |
| `set` | A member; counts unique members | `uniq` | `count` |

A series is one combination of name, kind, unit, tags, release and environment. Vaka adds points
up per series and minute in memory and writes one row per series and minute (flushed every
`VAKA_METRICS_FLUSH_SECS`, default 10 seconds), so a hot counter costs a row a minute, not a row a
call. The smallest query interval is one minute.

## Sending metrics

As items in a batch (`POST /ingest/v1/batch`), or one item or an array to
`POST /ingest/v1/metrics` (same `X-Vaka-Key` header):

```json
{"type": "metric", "name": "checkout.completed", "kind": "counter", "value": 1,
 "tags": {"region": "eu", "plan": "pro"}, "release": "2.4.0", "environment": "production"}
{"type": "metric", "name": "db.query.duration", "kind": "distribution", "unit": "millisecond",
 "values": [12.5, 8.1, 40.2], "trace_id": "4bf92f3577b34da6a3ce929d0e0e4736"}
{"type": "metric", "name": "queue.depth", "kind": "gauge", "value": 42}
{"type": "metric", "name": "active.accounts", "kind": "set", "value": "acct_123"}
```

- `name`: 1 to 200 characters, letters, digits and `_ . - / :`. Use dots for namespaces.
- `kind`: `counter`, `gauge`, `distribution` or `set` (`c`, `g`, `d`, `s`, `histogram`, `timing`
  are accepted too).
- `value` and/or `values` (up to 1000): numbers (or numeric strings); strings or numbers for sets.
- `unit`: free text, normalized for common spellings (`ms` → `millisecond`, `By` → `byte`,
  `%` → `percent`, `1` → `none`).
- `tags`: up to 20, keys 1 to 64 characters (`letters digits _ . - / :`), values up to 200
  characters. Tag values go through the project's scrubbing rules.
- `timestamp`: optional, as for other items. Points older than a day or more than an hour in the
  future are counted at the time of receipt.
- `trace_id`: optional. Up to 5 trace ids per series and minute are kept so `query_metric` with
  `include_traces` can link a bad minute to traces and issues.
- SDKs that aggregate before sending can send a gauge or distribution summary:
  `{"kind": "gauge", "count": 12, "sum": 480, "min": 30, "max": 52, "value": 41}` (`value` is the
  last reading). A distribution summary may also carry `values` as percentile samples.

Invalid items are rejected one by one in the response (`rejected[]`), like other items.

## Limits

- Per metric, at most `VAKA_METRICS_MAX_SERIES` (default 1000) tag combinations an hour. Points
  for new combinations beyond that are kept, with their tags replaced by `_overflow: "true"`, so
  totals stay right and one bad tag (a user id, a raw URL) can't explode storage.
- Per project, at most `VAKA_METRICS_MAX_NAMES` (default 1000) metric names an hour; items with
  new names beyond that are rejected.
- Distributions keep up to 1000 samples per series and minute (reservoir sampled beyond that) for
  percentiles; `count`, `sum`, `min`, `max` and `avg` stay exact.
- Ingest rate limits count each metric item like any other item.

## Querying

`list_metrics` (`GET /api/v1/projects/{p}/metrics`) returns the catalog: name, kind, unit,
`tag_keys`, `series`, `points`, `environments`, `last_seen`, whether trace ids were sent, and the
allowed aggregates. Filter with `query` (substring); pass `name` to add the top 20 values of each
tag. Default window 7 days.

`query_metric` (`GET /api/v1/projects/{p}/metrics/query`) returns one metric over time:

| Parameter | Meaning |
| --- | --- |
| `name` | Metric name (required) |
| `aggregate` | See the table above; defaults by kind |
| `since`, `until` | Window (default 24 hours) |
| `interval`, `fill` | As for every [time series](api.md#time-series) |
| `group_by`, `limit` | A tag key, `release` or `environment`; top `limit` (default 10) groups by their total |
| `tags` | Only these tag values: REST `tags=region:eu,plan:pro`, MCP `{"region": "eu"}` |
| `environment`, `release` | Filters |
| `kind` | Only when one name was sent with several kinds |
| `include_traces` | Add `linked`: up to 20 trace ids sent with the metric in the window, their root transaction and duration, and the issues whose errors carry those traces |

```json
{"project": "shop", "metric": {"name": "checkout.completed", "kind": "counter", "unit": "none"},
 "aggregate": "sum", "interval": "hour", "bucket_seconds": 3600,
 "total": {"value": 1840, "count": 1650},
 "series": [{"bucket": "2026-12-04T09:00:00Z", "value": 92, "count": 80}, ...],
 "group_by": "region", "groups": [{"key": "eu", "total": {"value": 1200, "count": 1100}, "series": [...]}]}
```

`value` is the aggregate; `count` is the number of points (increments, readings, samples or set
members). `rate` is per second. Percentiles are `null` in buckets with no samples.

```sh
curl -H "Authorization: Bearer $VAKA_TOKEN" \
  "{{ENDPOINT}}/api/v1/projects/shop/metrics/query?name=db.query.duration&aggregate=p95&since=6h&interval=5m&group_by=table"
```

## OpenTelemetry

OTLP metrics sent to `{{ENDPOINT}}/ingest/otlp/v1/metrics` are stored the same way; see
[opentelemetry.md](opentelemetry.md#metrics) for the mapping.

## Alerts

A `metric_threshold` [alert rule](alerts.md) fires when a metric's aggregate over a window crosses
a value, for example more than 10 failed checkouts in 5 minutes, and again when it recovers.

## Privacy and retention

Metrics follow the project's retention. They carry no user ids, and set members are stored only as
one-way hashes, so `delete_user_data` has nothing to delete in them. Don't put user ids or emails
in tag values; scrubbing catches the common patterns, and the cardinality cap limits the damage.
