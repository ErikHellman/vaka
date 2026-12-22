# OpenTelemetry

Vaka accepts OTLP/HTTP traces, logs and metrics from all OpenTelemetry SDKs and from the
OpenTelemetry Collector. Thus backend services in Java, Go, Python, .NET, Node, Ruby or Rust do
not need a Vaka SDK.

| What you send | Where it goes |
| --- | --- |
| Spans | Performance: transactions, slow endpoints, traces and release comparisons ([performance.md](performance.md)). |
| `gen_ai.*` and `mcp.*` spans | AI agent runs, tool failures, token use and cost, and MCP server traffic ([ai-agents.md](ai-agents.md)). |
| Span `exception` events | Errors, grouped into issues, with the trace id and a parsed stack trace. |
| Log records | The log store. Search it with REST or the `search_logs` MCP tool. Traces show their logs. |
| ERROR and FATAL log records | Also errors. The log body is the message, or Vaka uses the `exception.*` attributes when they are present. |
| Metrics | [Custom metrics](metrics.md): sums, gauges, histograms and exponential histograms (see [Metrics](#metrics)). |

## Endpoint and key

Send the ingest key of the project in a header: `X-Vaka-Key: vk_…` or
`Authorization: Bearer vk_…`.

```sh
export OTEL_EXPORTER_OTLP_ENDPOINT={{ENDPOINT}}/ingest/otlp
export OTEL_EXPORTER_OTLP_HEADERS="x-vaka-key=$VAKA_INGEST_KEY"
export OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf   # or http/json
export OTEL_SERVICE_NAME=checkout
export OTEL_RESOURCE_ATTRIBUTES="service.version=2.4.0,deployment.environment.name=production"
export OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE=delta
```

The SDKs add `/v1/traces`, `/v1/logs` and `/v1/metrics`. The full URLs are:

- `{{ENDPOINT}}/ingest/otlp/v1/traces`
- `{{ENDPOINT}}/ingest/otlp/v1/logs`
- `{{ENDPOINT}}/ingest/otlp/v1/metrics`

Vaka accepts protobuf (`application/x-protobuf`) and JSON (`application/json`), also with gzip.
Vaka does not support gRPC. Use the HTTP exporter.

## OpenTelemetry Collector

```yaml
exporters:
  otlphttp/vaka:
    endpoint: {{ENDPOINT}}/ingest/otlp
    headers:
      x-vaka-key: ${env:VAKA_INGEST_KEY}

service:
  pipelines:
    traces:
      receivers: [otlp]
      processors: [batch]
      exporters: [otlphttp/vaka]
    logs:
      receivers: [otlp]
      processors: [batch]
      exporters: [otlphttp/vaka]
```

## Mapping

| OpenTelemetry | Vaka |
| --- | --- |
| `service.version` | release. Thus release health, comparisons and regressions work for each version. |
| `deployment.environment.name` (or `deployment.environment`) | environment |
| `service.name` | service (a span and log field, and the `service` tag on errors) |
| `telemetry.sdk.language` | platform |
| SERVER and CONSUMER spans | transactions, also with a remote parent |
| `http.request.method` + `http.route` | the transaction name, such as `GET /carts/{id}` |
| `http.response.status_code` | the HTTP status (5xx counts as an error) |
| `db.system`, `messaging.system`, `rpc.system` | the span op `db`, `queue.publish` / `queue.process`, `rpc.client` / `rpc.server` |
| status `ERROR` | the span status `error` |
| `enduser.id`, `session.id` | the user id and the session id |
| `exception.type`, `.message`, `.stacktrace` | the exception type, value and frames. Vaka parses Java/Kotlin, JavaScript, Python, .NET, Go and Ruby stack formats, and marks vendor frames as not in-app. |
| `exception.escaped: true` | unhandled |

Use the same trace context in the browser or app. The Vaka JavaScript SDK sends a W3C
`traceparent` header, so backend spans join the frontend trace.

## Logs

```sh
curl "{{ENDPOINT}}/api/v1/projects/checkout/logs?since=1h&severity=warn&q=timeout" \
  -H "Authorization: Bearer $VAKA_TOKEN"
```

| Filter | Meaning |
| --- | --- |
| `q` | Text in the body. Not case-sensitive. |
| `severity` | The minimum: trace, debug, info, warn, error, fatal. |
| `trace_id`, `service`, `release`, `environment` | Exact matches. |
| `since`, `until` | The window. |
| `limit` | Default 100. |

The response has `logs` (newest first) and `counts` for each severity.
`GET /projects/{p}/traces/{trace_id}` includes the logs of the trace. MCP: `search_logs`.

Logs follow the retention of the project. When they have `enduser.id`, Vaka deletes them with
the other data of the user.

## Metrics

OTLP metrics become [custom metrics](metrics.md). Query them with `list_metrics` and
`query_metric`.

| OTLP | Vaka |
| --- | --- |
| Monotonic sum (Counter) | `counter` |
| Non-monotonic cumulative sum (UpDownCounter), gauge | `gauge` |
| Histogram, exponential histogram | `distribution`: the exact count and sum (and min and max with delta temporality). Vaka calculates approximate percentiles from the buckets. |
| Summary | Rejected (reported in `partialSuccess`). |

- Data point attributes become tags (at most 20). Vaka also adds `service` from `service.name`.
- `service.version` and `deployment.environment.name` become the release and the environment.
- The trace id of the first exemplar links the point to its trace.

Use delta temporality (`OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE=delta`). Vaka changes
cumulative points into deltas: it subtracts the previous point of the same series, which it keeps
in memory. Thus:

- After a restart of Vaka, the first point is only a baseline, unless the series started in the
  last 10 minutes.
- After a counter reset (a new start time), the count starts from zero.
