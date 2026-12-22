# Vaka

Vaka is a self-hosted service for crash reporting and analytics. It is made for coding agents.

- **Crash reporting**: Vaka groups errors and crashes into issues and symbolicates them
  (JavaScript source maps, Android R8, iOS dSYM, native and Rust debug info). Issues have
  breadcrumbs, regression detection, and crash-free users and sessions for each release. Vaka
  also records Android ANRs, native (NDK) crashes, iOS app hangs, native minidumps (Crashpad,
  Breakpad, Electron) and file attachments such as log tails ([attachments](attachments.md)).
- **Fix context**: stack frames link to the repository source at the release's commit. Vaka
  gives suspect commits and owners from ownership rules. A `Fixes WEB-12` trailer resolves the
  issue in the release that contains the fix ([CLI](cli.md#record-release-commits)).
- **Grouping that you control**: fingerprint and stack trace rules with a preview, and merge and
  unmerge ([grouping](grouping.md)).
- **Noise and volume control**: inbound filters, bot filters, sample rates and spike
  protection. Ingest statistics show what Vaka dropped and why ([filtering](filtering.md)).
- **Performance**: traces and spans, latency percentiles, slow endpoints, app start times, Web
  Vitals and release regressions. Database, HTTP, cache and queue insights. Vaka finds
  performance issues (N+1 queries, slow queries, main-thread I/O) in spans automatically
  ([performance](performance.md)). Vaka also accepts OTLP traces, logs and metrics from any
  backend ([OpenTelemetry](opentelemetry.md)).
- **Profiling**: CPU profiles from the Go, Node.js and Python SDKs or from any pprof file. Vaka
  shows the hot functions for each endpoint and the code that became slower between releases
  ([profiling](profiling.md)).
- **Custom metrics**: counters, gauges, distributions, sets and timings from the SDKs or OTLP.
  Metrics link to traces and issues, and `metric_threshold` alerts watch them
  ([metrics](metrics.md)).
- **AI agents and MCP servers**: agent runs with transcripts, tool failures, token use and cost
  for each model or agent, and MCP server health, from OpenTelemetry GenAI spans
  ([AI agents](ai-agents.md)).
- **Web and mobile analytics**: cookieless visitor counts without personal data. Pageviews,
  screen views, sessions, bounce rate, time on page, entry and exit pages, traffic channels,
  referrers, UTM tags, devices and countries ([web analytics](web-analytics.md)). Web
  autocapture finds rage clicks and dead clicks and links them to errors
  (`frustration_signals`). It also records outbound links, downloads and form submits
  ([JavaScript SDK](sdk-javascript.md#autocapture)).
- **Product analytics**: custom events with properties, funnels, retention, paths, cohorts,
  stickiness, lifecycle, goals and revenue. Session timelines with crash precursors. Timelines
  for each user that the app identifies.
- **User profiles and groups**: user and account properties, identity merge from anonymous to
  identified users, and funnels, retention and filters for each company or workspace
  ([people](people.md)).
- **Data tools**: a tracking plan with violation checks, annotations and lookup tables
  ([governance](governance.md)). NDJSON or Parquet exports, scheduled exports to S3 and cohort
  sync to webhooks ([export](export.md)).
- **Feature flags and experiments**: rollouts, targeting, flag health and experiment results
  ([flags](flags.md)).
- **User feedback**: a feedback widget and a crash prompt for web apps, with screenshots,
  sentiment and topics. Feedback links to the crash that it is about ([feedback](feedback.md)).
- **Session replay**: masked DOM recordings of browser sessions that have an error, an action
  log and repro steps for agents, and a player in the Vaka dashboard ([replay](replay.md)).
- **Alerts and agent triggers**: webhooks, Slack, email, SMS, GitHub `repository_dispatch` or
  GitHub issues ([alerts](alerts.md)). Anomaly detection and scheduled digests
  ([anomalies](anomalies.md)).
- **Monitoring**: heartbeat monitors for cron jobs, HTTP uptime checks and TLS certificate
  expiry. Monitors open incidents, give "why is it down?" context and send alerts
  ([monitoring](monitoring.md)).
- **Real-time data**: a live stream of new errors, events and spans over Server-Sent Events, and
  Grafana support ([real-time](realtime.md), [Grafana](grafana.md)).
- **Storage that cleans itself**: per-project retention for debug files, attachments and
  minidumps, deduplicated uploads, and a cleanup with a dry run ([storage](storage.md)).

Vaka is made for agents first. The server has no dashboard. A small admin UI (`/ui`) does the
setup: users, projects, keys and tokens. All other functions are in the [REST API](api.md) and
the [MCP server](mcp.md). You can ask an agent "what broke in yesterday's release and why?" and
let it fix the bug. Each feature above has MCP tools. If you want charts, use the optional
[Vaka dashboard](https://github.com/ErikHellman/vaka-dashboard). It is a separate, small app
that uses the same API and has a session replay player.

## Start here

- [Quickstart](quickstart.md): run Vaka and send a first event in five minutes.
- [Self-hosting](self-hosting.md): Docker Compose, configuration, storage, backups and upgrades.
  [Deploy on Fly.io](deploy-fly.md) with one command.
- Install an SDK: [JavaScript](sdk-javascript.md), [Android](sdk-android.md), [iOS](sdk-ios.md),
  [Rust](sdk-rust.md), [Go](sdk-go.md), [JVM](sdk-jvm.md), [Node.js](sdk-node.md),
  [Python](sdk-python.md), [.NET](sdk-dotnet.md), [OpenTelemetry](opentelemetry.md) for any
  backend, or [any language over HTTP](sdk-http.md).
- Connect an agent: [MCP](mcp.md). The index for machines is [/llms.txt]({{ENDPOINT}}/llms.txt).
- Understand the design: [ARCHITECTURE.md](https://github.com/ErikHellman/vaka/blob/main/ARCHITECTURE.md).

## Reference

- [REST API](api.md) · [MCP tools](mcp.md) · [Ingest protocol](ingest.md)
- [CLI](cli.md) · [Alerts](alerts.md) · [Privacy and data retention](privacy.md)
- [Performance](performance.md) · [Profiling](profiling.md) · [Feature flags](flags.md) · [Anomalies and digests](anomalies.md) · [User feedback](feedback.md) · [Session replay](replay.md) · [Custom metrics](metrics.md) · [Data governance](governance.md) · [Data export](export.md) · [Attachments and minidumps](attachments.md) · [Stored files and retention](storage.md) · [User profiles and groups](people.md) · [Web analytics](web-analytics.md) · [Monitoring](monitoring.md) · [Real-time](realtime.md) · [Grafana](grafana.md) · [Issue grouping](grouping.md) · [Filtering and sampling](filtering.md) · [OpenTelemetry](opentelemetry.md) · [AI agents and MCP](ai-agents.md)

Vaka is open source under MIT or Apache-2.0: https://github.com/ErikHellman/vaka
