# Custom metrics

Apps can send their own numbers as metrics: orders placed, queue depth, cache hit time, active
accounts. Agents query them with `list_metrics` and `query_metric`, together with errors and
traces.

There are four kinds:

| Kind | Meaning of one data point | Default aggregate | Other aggregates |
| --- | --- | --- | --- |
| `counter` | Add `value` (default 1). | `sum` | `count` (increments), `rate` (per second), `avg`, `min`, `max` |
| `gauge` | The current reading. | `avg` | `last`, `min`, `max`, `sum`, `count` |
| `distribution` | One sample (a latency, a size). | `p95` | `p50`, `p75`, `p90`, `p99`, `avg`, `min`, `max`, `sum`, `count`, `rate` |
| `set` | A member. Vaka counts unique members. | `uniq` | `count` |

A series is one combination of name, kind, unit, tags, release and environment. Vaka adds the
points of each series and minute in memory. It writes one row for each series and minute, every
`VAKA_METRICS_FLUSH_SECS` (default 10 seconds). Thus a counter that the app increments very
frequently costs one row each minute, not one row for each call. The smallest query interval is
one minute.

## Send metrics

Send `metric` items in a batch (`POST /ingest/v1/batch`), or send one item or an array to
`POST /ingest/v1/metrics` (with the same `X-Vaka-Key` header):

```json
{"type": "metric", "name": "checkout.completed", "kind": "counter", "value": 1,
 "tags": {"region": "eu", "plan": "pro"}, "release": "2.4.0", "environment": "production"}
{"type": "metric", "name": "db.query.duration", "kind": "distribution", "unit": "millisecond",
 "values": [12.5, 8.1, 40.2], "trace_id": "4bf92f3577b34da6a3ce929d0e0e4736"}
{"type": "metric", "name": "queue.depth", "kind": "gauge", "value": 42}
{"type": "metric", "name": "active.accounts", "kind": "set", "value": "acct_123"}
```

| Field | Rules |
| --- | --- |
| `name` | 1 to 200 characters: letters, digits and `_ . - / :`. Use dots for namespaces. |
| `kind` | `counter`, `gauge`, `distribution` or `set`. Vaka also accepts `c`, `g`, `d`, `s`, `histogram` and `timing`. |
| `value`, `values` | One value, or up to 1000 values. Numbers or numeric strings. For sets, strings or numbers. |
| `unit` | Free text. Vaka normalizes frequent spellings (`ms` → `millisecond`, `By` → `byte`, `%` → `percent`, `1` → `none`). |
| `tags` | Up to 20. Keys have 1 to 64 characters (`letters digits _ . - / :`). Values have up to 200 characters. The scrubbing rules of the project apply to tag values. |
| `timestamp` | Optional, as for other items. Vaka uses the time of receipt for points that are older than one day or more than one hour in the future. |
| `trace_id` | Optional. Vaka keeps up to 5 trace ids for each series and minute. Thus `query_metric` with `include_traces` can link a bad minute to traces and issues. |

SDKs that aggregate before they send can send a summary of a gauge or distribution:
`{"kind": "gauge", "count": 12, "sum": 480, "min": 30, "max": 52, "value": 41}` (`value` is the
last reading). A distribution summary can also contain `values` as percentile samples.

Vaka rejects invalid items one by one in the response (`rejected[]`), as for other items.

## Limits

- **Series for each metric**: at most `VAKA_METRICS_MAX_SERIES` (default 1000) tag combinations
  each hour. Vaka keeps points for more combinations, but replaces their tags with
  `_overflow: "true"`. Thus the totals stay correct, and one bad tag (a user id, a raw URL) cannot
  make storage grow without limit.
- **Names for each project**: at most `VAKA_METRICS_MAX_NAMES` (default 1000) metric names each
  hour. Vaka rejects items with more new names.
- **Distributions**: Vaka keeps up to 1000 samples for each series and minute for percentiles
  (reservoir sampling). `count`, `sum`, `min`, `max` and `avg` stay exact.
- **Rate limits**: ingest rate limits count each metric item like other items.

## Query

`list_metrics` (`GET /api/v1/projects/{p}/metrics`) returns the catalog: name, kind, unit,
`tag_keys`, `series`, `points`, `environments`, `last_seen`, whether the app sent trace ids, and
the allowed aggregates.

- `query` filters by a substring.
- `name` adds the top 20 values of each tag.
- The default window is 7 days.

`query_metric` (`GET /api/v1/projects/{p}/metrics/query`) returns one metric over time:

| Parameter | Meaning |
| --- | --- |
| `name` | The metric name (required). |
| `aggregate` | See the table above. The default depends on the kind. |
| `since`, `until` | The window (default 24 hours). |
| `interval`, `fill` | As for all [time series](api.md#time-series). |
| `group_by`, `limit` | A tag key, `release` or `environment`. Vaka returns the top `limit` (default 10) groups by total. |
| `tags` | Only these tag values: REST `tags=region:eu,plan:pro`, MCP `{"region": "eu"}`. |
| `environment`, `release` | Filters. |
| `kind` | Only necessary when the app sent one name with more than one kind. |
| `include_traces` | Add `linked`: up to 20 trace ids that the app sent with the metric in the window, their root transaction and duration, and the issues with errors in those traces. |

```json
{"project": "shop", "metric": {"name": "checkout.completed", "kind": "counter", "unit": "none"},
 "aggregate": "sum", "interval": "hour", "bucket_seconds": 3600,
 "total": {"value": 1840, "count": 1650},
 "series": [{"bucket": "2026-12-04T09:00:00Z", "value": 92, "count": 80}, ...],
 "group_by": "region", "groups": [{"key": "eu", "total": {"value": 1200, "count": 1100}, "series": [...]}]}
```

- `value` is the aggregate.
- `count` is the number of points (increments, readings, samples or set members).
- `rate` is for each second.
- Percentiles are `null` in buckets without samples.

```sh
curl -H "Authorization: Bearer $VAKA_TOKEN" \
  "{{ENDPOINT}}/api/v1/projects/shop/metrics/query?name=db.query.duration&aggregate=p95&since=6h&interval=5m&group_by=table"
```

## OpenTelemetry

Vaka stores OTLP metrics sent to `{{ENDPOINT}}/ingest/otlp/v1/metrics` in the same way. For the
mapping, see [opentelemetry.md](opentelemetry.md#metrics).

## Alerts

A `metric_threshold` [alert rule](alerts.md) sends a notification when the aggregate of a metric
over a window crosses a value. An example is more than 10 failed checkouts in 5 minutes. It
sends a second notification when the value is normal again.

## Privacy and retention

Metrics follow the retention of the project. They have no user ids, and Vaka stores set members
only as one-way hashes. Thus `delete_user_data` has nothing to delete in metrics. Do not put user
ids or emails in tag values. Scrubbing finds the frequent patterns, and the series limit reduces
the effect of a mistake.
