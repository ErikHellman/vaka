# Vaka

Vaka is a self-hosted crash reporting and analytics service built for coding agents.

- **Crash reporting**: errors and crashes grouped into issues, symbolicated (JS source maps,
  Android R8, iOS dSYM, native/Rust debug info), with breadcrumbs, regressions and
  crash-free users/sessions per release. Android ANRs and native (NDK) crashes, iOS app hangs.
  Native minidumps (Crashpad, Breakpad, Electron) and file attachments such as log tails
  ([attachments](attachments.md)).
- **Fix context**: stack frames linked to repository source at the release's commit, suspect
  commits, owners from ownership rules, and `Fixes WEB-12` trailers that resolve issues in the
  release that ships the fix ([CLI](cli.md#record-release-commits)).
- **Grouping you control**: fingerprint and stack trace rules with a preview, merge and unmerge
  ([grouping](grouping.md)).
- **Noise and volume control**: inbound filters, sample rates and spike protection, with ingest
  stats that say what was dropped and why ([filtering](filtering.md)).
- **Performance**: traces and spans, latency percentiles, slow endpoints, app start times,
  Web Vitals and release regressions, database, HTTP, cache and queue insights, and performance
  issues (N+1 queries, slow queries, main-thread I/O) opened from spans automatically
  ([performance](performance.md)), plus OTLP traces, logs and metrics from any backend
  ([OpenTelemetry](opentelemetry.md)).
- **Profiling**: CPU profiles from the Go, Node.js and Python SDKs or any pprof file, with the
  hot functions per endpoint and what got slower between releases ([profiling](profiling.md)).
- **Custom metrics**: counters, gauges, distributions, sets and timings from the SDKs or OTLP,
  tied to traces and issues, with `metric_threshold` alerts ([metrics](metrics.md)).
- **AI agents and MCP servers**: runs with transcripts, tool failures, token usage and cost per
  model or agent, and MCP server health, from OpenTelemetry GenAI spans ([AI agents](ai-agents.md)).
- **Web and mobile analytics**: cookieless, no-PII visitor counts, pageviews, screen views,
  sessions, bounce rate, time on page, entry and exit pages, traffic channels, referrers, UTM
  tags, devices and countries ([web analytics](web-analytics.md)). Web autocapture finds rage clicks and dead clicks
  and links them to errors (`frustration_signals`), and records outbound links, downloads and
  form submits ([JavaScript SDK](sdk-javascript.md#autocapture)).
- **Product analytics**: custom events with properties, funnels, retention, paths, cohorts,
  stickiness, lifecycle, goals and revenue, session timelines with crash precursors, and
  per-user timelines for users the app chooses to identify.
- **User profiles and groups**: user and account properties, identity merge from anonymous to
  identified, and funnels, retention and filters per company or workspace ([people](people.md)).
- **Data tools**: a tracking plan with violation checks, annotations, lookup tables
  ([governance](governance.md)), NDJSON or Parquet exports, scheduled exports to S3 and cohort
  sync to webhooks ([export](export.md)).
- **Feature flags and experiments**: rollouts, targeting, flag health and experiment results
  ([flags](flags.md)).
- **User feedback**: a feedback widget and crash prompt for web apps, screenshots, sentiment and
  topics, linked to the crash it is about ([feedback](feedback.md)).
- **Session replay**: masked DOM recordings of browser sessions with an error, step-by-step
  action logs and repro steps for agents, and a player in the Vaka dashboard ([replay](replay.md)).
- **Alerts and agent triggers**: webhooks, Slack, email, SMS, GitHub `repository_dispatch` or GitHub
  issues ([alerts](alerts.md)); anomaly detection and scheduled digests ([anomalies](anomalies.md)).
- **Monitoring**: heartbeat monitors for cron jobs, HTTP uptime checks and TLS certificate
  expiry, with incidents, correlated "why is it down?" context and alerts ([monitoring](monitoring.md)).
- **Storage that cleans up after itself**: per-project retention for debug files, attachments
  and minidumps, deduplicated uploads and a dry-run cleanup ([storage](storage.md)).

Vaka is built for agents first. The server has no dashboard of its own: a small admin UI (`/ui`)
handles setup (users, projects, keys and tokens), and everything else goes through the
[REST API](api.md) or the [MCP server](mcp.md), so you can ask an agent "what broke in
yesterday's release and why?" and let it fix the bug. Every feature above has MCP tools. For
people who want charts, the optional [Vaka dashboard](https://github.com/ErikHellman/vaka-dashboard)
is a separate, small app on top of the same API, with a session replay player.

## Start here

- [Quickstart](quickstart.md): run Vaka and send a first event in five minutes.
- [Self-hosting](self-hosting.md): Docker Compose, configuration, storage, backups and upgrades.
  [Deploy on Fly.io](deploy-fly.md) with one command.
- Install an SDK: [JavaScript](sdk-javascript.md), [Android](sdk-android.md), [iOS](sdk-ios.md),
  [Rust](sdk-rust.md), [Go](sdk-go.md), [JVM](sdk-jvm.md), [Node.js](sdk-node.md), [Python](sdk-python.md), [.NET](sdk-dotnet.md), [OpenTelemetry](opentelemetry.md) for any backend, or [any language over HTTP](sdk-http.md).
- Connect an agent: [MCP](mcp.md). Machine-readable index: [/llms.txt]({{ENDPOINT}}/llms.txt).

## Reference

- [REST API](api.md) · [MCP tools](mcp.md) · [Ingest protocol](ingest.md)
- [CLI](cli.md) · [Alerts](alerts.md) · [Privacy and data retention](privacy.md)
- [Performance](performance.md) · [Profiling](profiling.md) · [Feature flags](flags.md) · [Anomalies and digests](anomalies.md) · [User feedback](feedback.md) · [Session replay](replay.md) · [Custom metrics](metrics.md) · [Data governance](governance.md) · [Data export](export.md) · [Attachments and minidumps](attachments.md) · [Stored files and retention](storage.md) · [User profiles and groups](people.md) · [Web analytics](web-analytics.md) · [Monitoring](monitoring.md) · [Issue grouping](grouping.md) · [Filtering and sampling](filtering.md) · [OpenTelemetry](opentelemetry.md) · [AI agents and MCP](ai-agents.md)

Vaka is open source under MIT or Apache-2.0: https://github.com/ErikHellman/vaka
