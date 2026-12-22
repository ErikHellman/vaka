# Vaka

[![CI](https://github.com/ErikHellman/vaka/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/ErikHellman/vaka/actions/workflows/ci.yml?query=branch%3Amain)
[![Release](https://img.shields.io/github/v/release/ErikHellman/vaka?filter=v*&label=release)](https://github.com/ErikHellman/vaka/releases/latest)
[![Docs](https://img.shields.io/badge/docs-vaka.hellsoft.se-2f6f4f)](https://vaka.hellsoft.se)

Vaka is a self-hosted service for crash reporting, performance tracing and product analytics.
It is made for coding agents. Vaka collects crashes, errors, traces, release health, and web and
mobile analytics. It gives all of this data through a REST API and an MCP server. An agent can
query the data, triage issues and open pull requests that fix bugs.

The server has no dashboard. Its web UI only does setup and administration. If you want charts
and a session replay player, use the optional
[Vaka dashboard](https://github.com/ErikHellman/vaka-dashboard). It is a separate app.

## Features

- **Crash and error reporting**: errors are grouped into issues, with breadcrumbs and
  regression detection. The server symbolicates stack traces (JavaScript source maps, Android
  R8/ProGuard, iOS dSYM, Rust/ELF debug info). Android ANRs and native (NDK) crashes, iOS app
  hangs, native minidumps (Crashpad, Breakpad, Electron) and event attachments such as log tails.
- **Grouping and noise control**: fingerprint and stack trace rules, merge and unmerge, inbound
  filters, bot filters, sample rates and spike protection. Ingest statistics show what Vaka
  dropped and why.
- **Fix context for agents**: stack frames link to the repository source at the release's
  commit. Vaka also gives suspect commits and owners (CODEOWNERS-like rules). A `Fixes WEB-12`
  trailer in a commit resolves the issue in the release that contains the fix.
  `get_fix_context` gives all of this in one call.
- **Release health**: crash-free users and sessions, ANR and hang rates, and adoption for each
  release.
- **Performance tracing**: spans and traces, latency percentiles, slow endpoints, app start
  times, Web Vitals (LCP, INP, CLS, FCP, TTFB) and p95 regressions between releases. Database,
  HTTP, cache and queue insights. Vaka finds performance issues (N+1 queries, slow queries,
  main-thread I/O) in spans automatically.
- **Profiling**: CPU profiles from the Go, Node.js and Python SDKs or from any pprof file. Vaka
  shows the hot functions for each endpoint and each release.
- **Custom metrics**: counters, gauges, distributions, sets and timings from all SDKs or OTLP,
  with `metric_threshold` alerts.
- **AI agent and MCP server monitoring**: agent runs with transcripts, tool failures, token use
  and cost for each model, and MCP server health, from OpenTelemetry GenAI spans.
- **OpenTelemetry ingest**: OTLP/HTTP traces, logs and metrics (protobuf or JSON) from any
  backend.
- **Web and mobile analytics**: cookieless and without personal data by default (like
  Plausible). Country lookup uses a bundled GeoIP database that updates itself. Session metrics
  and channel grouping follow the GA4 definitions. Web autocapture records rage clicks, dead
  clicks, outbound links, downloads and form submits.
- **Product analytics**: funnels, retention, paths, cohorts, stickiness, lifecycle, goals,
  revenue, session timelines and crash precursors. Timelines for users that the app identifies.
  User and group profiles with identity merge and analytics for each account.
- **Data tools**: tracking plan, annotations, lookup tables, NDJSON and Parquet export,
  scheduled exports to S3, and cohort sync to webhooks.
- **Feature flags and experiments**: rollouts and targeting, flag health for each variant, and
  experiment results with uplift, confidence interval and p-value.
- **User feedback**: a web feedback widget and a crash prompt with screenshots. Vaka tags
  sentiment and topics, and links feedback to crashes. Agents can read it.
- **Session replay for the web**: masked rrweb recordings around errors. Agents read an action
  log and repro steps instead of a video.
- **Alerts, webhooks and agent triggers**: webhook, Slack, email (Scaleway Transactional Email or
  Resend), SMS (46elks, Twilio, Sinch), GitHub `repository_dispatch` or a GitHub issue. Triggers
  include new issues, regressions, spikes and thresholds. A delivery log records each delivery.
- **Monitoring**: heartbeat monitors for cron jobs, HTTP uptime checks and TLS certificate
  expiry, with incidents and alerts.
- **Anomaly detection and digests**: daily or weekly digests in any time zone. An
  OpenAI-compatible LLM can write the summary (optional).
- **Agent-first**: an MCP server at `/mcp` (more than 130 tools), a REST API at `/api/v1`, and
  `llms.txt` and install guides written for coding agents. API tokens can be read-only.
- **Self-hosted**: one Rust binary and ClickHouse. Metadata is in SQLite or Postgres. Debug
  files are on disk or in S3-compatible storage, with per-project file retention. Docker Compose
  (with optional Caddy HTTPS and Postgres), a single-VM setup script with backups, and a Fly.io
  deploy script. Env files control all settings.

## Quick start

1. Copy the example settings and set `VAKA_ADMIN_EMAIL`, `VAKA_ADMIN_PASSWORD`,
   `CLICKHOUSE_PASSWORD` and `VAKA_PUBLIC_URL`:

   ```sh
   cp .env.example .env
   ```

2. Start Vaka and ClickHouse:

   ```sh
   docker compose up -d
   ```

3. Open http://localhost:8080/ui and sign in.
4. Create a project and an API token. A `read` token gives an agent only the read-only MCP
   tools. A `write` token also lets the agent triage and change settings.
5. Connect your agent to the MCP server:

   ```sh
   claude mcp add --transport http vaka http://localhost:8080/mcp --header "Authorization: Bearer vt_..."
   ```

   A client that uses a JSON configuration needs this:

   ```json
   { "mcpServers": { "vaka": { "type": "http", "url": "http://localhost:8080/mcp",
     "headers": { "Authorization": "Bearer vt_..." } } } }
   ```

For a production deploy (HTTPS, Postgres, S3, email sign-in, backups), read
[self-hosting](docs/self-hosting.md). To deploy on Fly.io, read [deploy on Fly.io](docs/deploy-fly.md).

## Documentation

- The documentation is in [`docs/`](docs/index.md). It is published at https://vaka.hellsoft.se.
  Each instance also serves it at `/docs/` and `/llms.txt`.
- [ARCHITECTURE.md](ARCHITECTURE.md) describes the system design, the data stores and the
  source code layout.
- [AGENTS.md](AGENTS.md) has the rules for contributors and coding agents.

## SDKs

| Platform | Location | Docs |
| --- | --- | --- |
| JavaScript (browser) | [`sdks/js`](sdks/js) | [SDK](docs/sdk-javascript.md) · [install](docs/install/javascript.md) |
| Source map upload (Vite, Rollup, webpack) | [`sdks/js-bundler`](sdks/js-bundler) | [README](sdks/js-bundler/README.md) |
| Android (Kotlin) | [`sdks/android`](sdks/android) | [SDK](docs/sdk-android.md) · [install](docs/install/android.md) |
| iOS, macOS, tvOS (Swift) | [`sdks/ios`](sdks/ios) | [SDK](docs/sdk-ios.md) · [install](docs/install/ios.md) |
| Node.js | [`sdks/node`](sdks/node) | [SDK](docs/sdk-node.md) · [install](docs/install/node.md) · [release](docs/releasing/npm.md) |
| Rust | [`crates/vaka-sdk-rust`](crates/vaka-sdk-rust) | [SDK](docs/sdk-rust.md) · [install](docs/install/rust.md) |
| Go | [`sdks/go`](sdks/go) | [SDK](docs/sdk-go.md) · [install](docs/install/go.md) · [release](docs/releasing/go.md) |
| JVM: Java, Kotlin, Scala (OpenTelemetry-based) | [`sdks/jvm`](sdks/jvm) | [SDK](docs/sdk-jvm.md) · [install](docs/install/jvm.md) · [release](docs/releasing/jvm.md) |
| Python (Django, Flask, FastAPI) | [`sdks/python`](sdks/python) | [SDK](docs/sdk-python.md) · [install](docs/install/python.md) · [release](docs/releasing/python.md) |
| .NET (ASP.NET Core, workers, console) | [`sdks/dotnet`](sdks/dotnet) | [SDK](docs/sdk-dotnet.md) · [install](docs/install/dotnet.md) · [release](docs/releasing/dotnet.md) |
| Any OpenTelemetry backend | OTLP/HTTP | [OpenTelemetry](docs/opentelemetry.md) |
| All other languages | [HTTP ingest API](docs/ingest.md) | [guide](docs/sdk-http.md) |

Desktop apps on macOS, Linux and Windows (native, Electron, Tauri, .NET, JVM, ...) use the SDK
for their language. Create the project with the platform `macos`, `linux` or `windows`. The
[macOS](docs/install/macos.md), [Linux](docs/install/linux.md) and [Windows](docs/install/windows.md)
install guides select the correct SDK and explain the desktop details.

The [`vaka` CLI](docs/cli.md) uploads debug files, records release commits, manages code
mappings and ownership rules, and queries issues and release health.

The [Grafana data source plugin](integrations/grafana) shows Vaka data in Grafana
([docs](docs/grafana.md)).

## Development

```sh
docker run -d -p 8123:8123 clickhouse/clickhouse-server:24.8
VAKA_ADMIN_EMAIL=me@example.com VAKA_ADMIN_PASSWORD=dev-Passw0rd-local cargo run -p vaka-server
PASSWORD=dev-Passw0rd-local scripts/smoke.sh   # end-to-end test against the running server
```

Read [AGENTS.md](AGENTS.md) before you open a pull request. Changes to `main` need a pull
request and a green CI.

## License

Vaka has two licenses: [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE). You can select
either one.

The bundled country database in `geoip/` is [IP Geolocation by DB-IP](https://db-ip.com), under
[CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).
