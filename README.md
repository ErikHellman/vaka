# Vaka

[![CI](https://github.com/ErikHellman/vaka/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/ErikHellman/vaka/actions/workflows/ci.yml?query=branch%3Amain)
[![Release](https://img.shields.io/github/v/release/ErikHellman/vaka?filter=v*&label=release)](https://github.com/ErikHellman/vaka/releases/latest)
[![Docs](https://img.shields.io/badge/docs-vaka.hellsoft.se-2f6f4f)](https://vaka.hellsoft.se)

Crash reporting, performance and product analytics for the agentic era. Vaka collects crashes,
errors, traces, release health and privacy-friendly web and mobile analytics, and exposes all of
it through a REST API and an MCP server, so coding agents can query data, triage issues and open
fix PRs. The server has no dashboard of its own: its web UI only covers setup and administration,
and an optional [Vaka dashboard](https://github.com/ErikHellman/vaka-dashboard) is a separate app
for people who want charts and a session replay player.

- **Crash and error reporting**: grouping into issues, breadcrumbs, regressions and server-side
  symbolication (JS source maps, Android R8/ProGuard, iOS dSYM, Rust/ELF debug info). Android ANRs
  and native (NDK) crashes, iOS app hangs. Native minidumps (Crashpad, Breakpad, Electron) and
  event attachments such as log tails.
- **Grouping and noise control**: fingerprint and stack trace rules, merge and unmerge, inbound
  filters, sample rates and spike protection, with ingest stats that say what was dropped and why.
- **Fix context for agents**: stack frames linked to repository source at the release's commit,
  suspect commits, CODEOWNERS-like owners, and `Fixes WEB-12` trailers that resolve an issue in
  the release that ships the fix. `get_fix_context` returns all of it in one call.
- **Release health**: crash-free users and sessions, ANR and hang rates, adoption per release.
- **Performance tracing**: spans and traces, latency percentiles, slow endpoints, app start times,
  Web Vitals (LCP, INP, CLS, FCP, TTFB) and p95 regressions between releases. Database, HTTP,
  cache and queue insights, and performance issues (N+1 queries, slow queries, main-thread I/O)
  opened from spans automatically.
- **Profiling**: CPU profiles from the Go, Node.js and Python SDKs or any pprof file, with hot
  functions per endpoint and per release.
- **Custom metrics**: counters, gauges, distributions, sets and timings from every SDK or OTLP,
  with `metric_threshold` alerts.
- **AI agent and MCP server monitoring**: agent runs with transcripts, tool failures, token usage
  and cost per model, and MCP server health from OpenTelemetry GenAI spans.
- **OpenTelemetry ingestion**: OTLP/HTTP traces, logs and metrics (protobuf or JSON) from any backend.
- **Web and mobile analytics**: cookieless, no personal data by default (Plausible-style), with
  country lookup from a bundled, self-updating GeoIP database. Web autocapture of rage clicks,
  dead clicks, outbound links, downloads and form submits.
- **Product analytics**: funnels, retention, paths, cohorts, stickiness, lifecycle, goals, revenue,
  session timelines, crash precursors and per-user timelines for users the app identifies. User
  and group profiles with identity merge and per-account analytics.
- **Data tools**: tracking plan, annotations, lookup tables, NDJSON/Parquet export, scheduled S3
  exports and cohort sync to webhooks.
- **Feature flags and experiments**: rollouts and targeting, flag health per variant, experiment
  results with uplift, confidence interval and p-value.
- **User feedback**: a web feedback widget and crash prompt with screenshots, sentiment and topics
  tagging, linked to crashes and readable by agents.
- **Session replay for the web**: masked rrweb recordings around errors, with an action log and
  repro steps that agents read instead of watching video.
- **Alerts, webhooks and agent triggers**: webhook, Slack, email, SMS (46elks, Twilio, Sinch), GitHub `repository_dispatch` or a
  GitHub issue on new issues, regressions, spikes, thresholds and more, with a delivery log.
- **Anomaly detection and digests**: daily or weekly digests in any time zone, with an optional
  narrative written by any OpenAI-compatible LLM.
- **Agent-first**: MCP server at `/mcp` (about 135 tools), REST API at `/api/v1`, `llms.txt` and
  install guides written for coding agents.
- **Self-hosted**: one Rust binary plus ClickHouse; metadata in SQLite or Postgres; debug files on
  disk or in S3-compatible storage, cleaned up by per-project file retention. Docker Compose (with optional
  Caddy HTTPS and Postgres) and a Fly.io deploy script included, all driven by env files.

## Quick start

```sh
cp .env.example .env    # set VAKA_ADMIN_EMAIL, VAKA_ADMIN_PASSWORD, VAKA_PUBLIC_URL
docker compose up -d
open http://localhost:8080/ui
```

Then create a project and an API token in the UI (a `read` token gives an agent read-only MCP
tools, a `write` token also lets it triage and configure), and point your agent at the MCP server:

```sh
claude mcp add --transport http vaka http://localhost:8080/mcp --header "Authorization: Bearer vt_..."
```

Or, for any client that takes a JSON config:

```json
{ "mcpServers": { "vaka": { "type": "http", "url": "http://localhost:8080/mcp",
  "headers": { "Authorization": "Bearer vt_..." } } } }
```

Documentation lives in [`docs/`](docs/index.md), is published at https://vaka.hellsoft.se, and
is served by every instance at `/docs/` and `/llms.txt`. Deploying for real (HTTPS, Postgres, S3,
email login): see [self-hosting](docs/self-hosting.md), or [deploy on Fly.io](docs/deploy-fly.md)
with `deploy/fly/fly.sh launch`.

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
| Anything else | [HTTP ingest API](docs/ingest.md) | [guide](docs/sdk-http.md) |

Desktop apps on macOS, Linux and Windows (native, Electron, Tauri, .NET, JVM, ...) use the SDK for
their language; projects can be created with platform `macos`, `linux` or `windows`, and the
[macOS](docs/install/macos.md), [Linux](docs/install/linux.md) and [Windows](docs/install/windows.md)
install guides pick the right SDK and cover desktop specifics.

The [`vaka` CLI](docs/cli.md) uploads debug files, records release commits, manages code mappings
and ownership rules, and queries issues and release health.

## Development

```sh
docker run -d -p 8123:8123 clickhouse/clickhouse-server:24.8
VAKA_ADMIN_EMAIL=me@example.com VAKA_ADMIN_PASSWORD=dev-Passw0rd-local cargo run -p vaka-server
PASSWORD=dev-Passw0rd-local scripts/smoke.sh   # end-to-end test against the running server
```

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.

The bundled country database in `geoip/` is [IP Geolocation by DB-IP](https://db-ip.com), under
[CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).
