# Grafana

You can show Vaka data in Grafana in three ways:

| | Vaka plugin (recommended) | Infinity datasource | ClickHouse datasource |
| --- | --- | --- | --- |
| Connects to | Vaka's REST API | Vaka's REST API | The ClickHouse of Vaka directly |
| Auth and project scoping | Vaka API token, kept on the Grafana server | Vaka API token | A ClickHouse user that sees every project |
| Queries | Select a query type and project from lists | URLs and JSON columns that you write | Any SQL |
| Alerting, live streams, logs and traces | Yes | Alerting only | Alerting only |
| Stability | Versioned API | Versioned API | Internal tables that can change between releases |

## Vaka plugin

The `hellsoft-vaka-datasource` plugin is in
[`integrations/grafana`](https://github.com/ErikHellman/vaka/tree/main/integrations/grafana). It needs
Grafana 12 or later and Vaka 0.5 or later. Older servers work, but without the time series for
errors, performance and sessions, and without live streams.

### Install

The plugin is not in the Grafana catalog yet. Install a release zip from
[GitHub releases](https://github.com/ErikHellman/vaka/releases) (tags `grafana/v*`):

```sh
grafana cli --pluginUrl https://github.com/ErikHellman/vaka/releases/download/grafana/v0.1.0/hellsoft-vaka-datasource-0.1.0.zip plugins install hellsoft-vaka-datasource
```

If the zip is not signed for your Grafana, allow it in `grafana.ini`
(`[plugins] allow_loading_unsigned_plugins = hellsoft-vaka-datasource`) or with
`GF_PLUGINS_ALLOW_LOADING_UNSIGNED_PLUGINS=hellsoft-vaka-datasource`. To build from source, see the
[README](https://github.com/ErikHellman/vaka/blob/main/integrations/grafana/README.md) of the plugin.

### Configure

1. Create a read token in Vaka: admin UI → Tokens, or `POST /api/v1/tokens` with `{"name": "grafana", "scope": "read"}`.
   If Grafana must see only one project, scope the token to that project.
2. In Grafana, open Connections → Data sources → Add → Vaka.
3. Enter the Vaka URL (without `/api/v1`), the token and, optionally, a default project.
4. Select **Save & test**. The test shows the server version, the token and the number of
   projects that the token can read.

You can also provision the data source:

```yaml
apiVersion: 1
datasources:
  - name: Vaka
    type: hellsoft-vaka-datasource
    access: proxy
    jsonData:
      url: https://vaka.example.com
      defaultProject: web
    secureJsonData:
      token: $VAKA_GRAFANA_TOKEN
```

### Query types

Each query has a **query type** and a **project**. The time range of the dashboard applies.

| Query type | What you get | Good for |
| --- | --- | --- |
| Errors over time | `errors`, `unhandled`, `fatal`, `users`, `issues` per bucket; group by issue, release, level, environment, exception type, platform, OS, browser or country | Graphs and alerts on error rates |
| Issues | Table of issues with events and users in the time range, linked to Vaka | "Top issues" tables |
| Sessions and crash-free rate | `crash_free_sessions`, `crash_free_users`, `sessions`, ... per bucket; group by release | Crash-free rate per release, alerts |
| Release health | Crash-free sessions and users, errors, ANRs per release | Release tables |
| Release adoption | Share of sessions per release over time | Rollout graphs |
| Analytics over time | Visitors, pageviews, screen views, custom events per bucket; group by any dimension; filters | Traffic graphs |
| Analytics breakdown | Top values of a dimension (pages, referrers, countries, `prop:<key>`) | Bar charts, tables |
| Analytics summary | Totals with the previous period | Stat panels |
| Realtime visitors | The last 1 to 60 minutes, plus visitors per minute | Wallboards |
| Funnel | Conversion through steps such as `pageview\|path:/pricing, signup` | Bar charts |
| Performance over time | `p50_ms`..`p99_ms`, `count`, `per_minute`, `error_rate` per bucket; group by transaction, op, release, ... | Latency graphs and alerts |
| Performance summary | Latency per transaction | Tables |
| Web Vitals | p75 and rating for LCP, INP, CLS, FCP, TTFB, overall or per page | Stat panels |
| Logs | OpenTelemetry logs as a logs frame | Logs panel, Explore |
| Trace | One trace as a span tree | Trace view, Explore |
| Monitors | Monitor state, `up` (1/0) and uptime | Status panels, alerts |
| Incidents | Monitor incidents | Tables |
| Live stream | New errors, analytics events or transactions as they arrive | Live tables and logs |

Time series use the interval of the panel, rounded to 1m, 2m, 5m, 10m, 15m, 30m, 1h, ... The
plugin returns all buckets, with zeros where nothing happened. Thus alerts do not see gaps as
missing data. Set **Bucket** to use a fixed size. With **Group by**, the plugin shows the first
metric one time for each group (by default the top 10; **Top** changes this).

### Alerting

All time series query types work in Grafana alert rules. Examples:

- **Error spike:** Errors over time, metric `errors`, then a Reduce (last) and Threshold above 50.
- **Crash-free rate:** Sessions and crash-free rate, group by release, metric
  `crash_free_sessions`, Threshold below 0.99 (one alert instance per release).
- **Slow endpoint:** Performance over time, transaction `GET /api/orders`, metric `p95_ms`,
  Threshold above 800.
- **Monitor down:** Monitors, Reduce `up` (min), Threshold below 1.

The [alert rules](alerts.md) of Vaka are still useful: they know about new issues and regressions,
and they can start a coding agent. Grafana alerting is good for teams that send all alerts through
Grafana.

### Variables and annotations

Variables (dashboard settings → Variables → Query, data source Vaka) list projects, releases,
event names or the top values of a dimension. You can use them in all fields: `$project` as the
project, `$release` in a filter.

Annotations (dashboard settings → Annotations, data source Vaka) mark the first time Vaka saw each
release, new issues and regressions, or monitor incidents (as regions).

### Live streams

The **Live stream** query type subscribes to the [live stream](realtime.md) of Vaka through
Grafana Live. The Grafana server keeps one connection for each channel, and all viewers share it.

- Select errors, analytics events or transactions and, optionally, an environment.
- Use it with a table or logs panel. The panel keeps the last 500 rows (**Keep**).
- Live streams do not run in alert rules.

## Infinity datasource (REST API)

1. Install the [Infinity plugin](https://grafana.com/grafana/plugins/yesoreyeram-infinity-datasource/)
   (`grafana cli plugins install yesoreyeram-infinity-datasource`, or
   `GF_INSTALL_PLUGINS=yesoreyeram-infinity-datasource` in Docker).
2. Create a read-only API token in Vaka, scoped to the project if you only chart one.
3. Add the data source. In the UI, select Authentication → Bearer token, paste the token, and add
   your Vaka URL under Allowed hosts. Or provision it with
   [`deploy/grafana/datasource.yaml`](https://github.com/ErikHellman/vaka/blob/main/deploy/grafana/datasource.yaml).
4. Import [`deploy/grafana/vaka-overview.json`](https://github.com/ErikHellman/vaka/blob/main/deploy/grafana/vaka-overview.json)
   (Dashboards → New → Import). Set the `Vaka URL` and `Project slug` variables at the top.

The example dashboard refreshes every 10 seconds. It shows live visitors, pageviews, active
sessions and errors, visitors for each minute, traffic in the selected time range, top pages and
the top issues.

### Write your own panels

Each panel is an Infinity query of type JSON, source URL, parser Backend:

| Panel | URL | Rows / root | Columns |
| --- | --- | --- | --- |
| Traffic over time | `${vaka_url}/api/v1/projects/${project}/analytics/timeseries?since=${__from}&until=${__to}` | `series` | `bucket` (timestamp), `visitors`, `pageviews`, `events` |
| Breakdown | `…/analytics/breakdown?dimension=country&since=${__from}&until=${__to}` | `rows` | `value`, `visitors`, `pageviews` |
| Right now | `…/analytics/realtime?minutes=5` | (none) | `visitors`, `pageviews`, `active_sessions`, `errors` |
| Issues | `…/issues?sort=events&since=${__from}` | `issues` | `short_id`, `title`, `events_in_window`, `users_in_window` |
| Endpoint latency | `…/performance/endpoints?since=${__from}` | see [performance.md](performance.md) | |

`since` and `until` accept epoch milliseconds. Thus the Grafana values `${__from}` and `${__to}`
work as they are. Analytics endpoints accept the same `filter=dimension:value` parameters as in
[api.md](api.md). For a live view, set the dashboard refresh to 5 to 10 seconds. Vaka stores new
data approximately one time each second.

## ClickHouse datasource (SQL)

For ad-hoc SQL, you can connect the Grafana
[ClickHouse plugin](https://grafana.com/grafana/plugins/grafana-clickhouse-datasource/) to the
ClickHouse of Vaka. This has disadvantages:

- The ClickHouse user sees all projects. There is no token or project scope.
- The tables (`events`, `errors`, `sessions`, `spans`, `logs`) are internal. They can change in
  any release. Pin dashboards to a Vaka version and check them again after upgrades.
- Heavy queries use the same server resources as ingest.

Create a read-only user. Do not use the user of Vaka
(`docker compose exec clickhouse clickhouse-client --user vaka --password …`):

```sql
CREATE USER grafana IDENTIFIED WITH sha256_password BY 'a-long-random-password'
  SETTINGS readonly = 1, max_execution_time = 30, max_memory_usage = 2000000000;
GRANT SELECT ON vaka.* TO grafana;
```

The compose file does not publish the ClickHouse port. Run Grafana on the same Docker network
(`vaka`) and use `clickhouse:8123`, or publish the port only on a private interface.

Example: pageviews per minute for one project.

```sql
SELECT toStartOfMinute(timestamp) AS time, count() AS pageviews
FROM vaka.events
WHERE project_id = '<project id>'
  AND type = 'pageview' AND $__timeFilter(timestamp)
GROUP BY time ORDER BY time
```

Get the project ids from `GET /api/v1/projects` (`id`). ClickHouse stores ids, not slugs.
