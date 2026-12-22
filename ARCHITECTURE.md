# Vaka architecture

This document describes the architecture and the design of Vaka. It is for people and for
coding agents. Read it before you change the structure of the system.

> **Keep this file current.** When a change adds, removes or moves a component, a data store, a
> background worker, an endpoint family, an SDK or a deploy target, update this file in the same
> pull request. See [AGENTS.md](AGENTS.md).

## 1. What Vaka is

Vaka is a self-hosted service for crash reporting, performance tracing and product analytics.
Apps send data with an SDK or over OpenTelemetry. Agents and people read the data through a
REST API and an MCP server.

Vaka is *agent-first*:

- The server has no dashboard. The admin UI (`/ui`) only does setup: users, projects, keys,
  tokens and alert rules.
- All other functions are in the REST API (`/api/v1`) and the MCP server (`/mcp`). Both use
  one shared query layer, so they always give the same data.
- The documentation is written for coding agents too. Each instance serves it at `/docs/` and
  `/llms.txt`.

The optional [Vaka dashboard](https://github.com/ErikHellman/vaka-dashboard) is a separate
repository and a separate app. It is a client of the REST API, like any other client. It is not
part of this architecture.

## 2. System context

```mermaid
flowchart LR
    subgraph Apps["Instrumented apps"]
        web["Web app<br/>(browser SDK)"]
        mobile["Android / iOS app"]
        backend["Backend service<br/>(Node, Python, Go, JVM, .NET, Rust)"]
        otel["Any OpenTelemetry SDK"]
    end

    subgraph Vaka["Vaka instance"]
        server["vaka-server<br/>(one Rust binary)"]
        ch[("ClickHouse<br/>events, errors, spans, ...")]
        meta[("SQLite or Postgres<br/>metadata")]
        files[("Artifact directory<br/>+ optional S3 bucket")]
    end

    subgraph Clients["Readers"]
        agent["Coding agent<br/>(MCP client)"]
        tools["Scripts, Grafana,<br/>Vaka dashboard"]
        admin["Operator<br/>(admin UI)"]
        cli["vaka CLI in CI"]
    end

    subgraph Out["Outbound"]
        notify["Webhooks, Slack, email,<br/>SMS, GitHub"]
        llm["OpenAI-compatible LLM<br/>(optional)"]
        targets["Monitored URLs<br/>(HTTP / TLS checks)"]
    end

    web & mobile & backend -->|"/ingest/v1/* (ingest key)"| server
    otel -->|"/ingest/otlp/v1/* (ingest key)"| server
    agent -->|"/mcp (API token)"| server
    tools -->|"/api/v1 (API token)"| server
    admin -->|"/ui (session cookie)"| server
    cli -->|"/api/v1 (API token)<br/>debug files, commits"| server
    server --- ch
    server --- meta
    server --- files
    server --> notify
    server --> llm
    server --> targets
```

## 3. Repository map

| Path | Contents |
| --- | --- |
| `crates/vaka-server` | The server: ingest, processing, storage, REST API, MCP server, admin UI, docs, background workers. |
| `crates/vaka-server/migrations` | SQL migrations for the metadata database. They run on SQLite and on Postgres. |
| `crates/vaka-server/data` | Data files that are compiled into the binary (crawler user-agent patterns). |
| `crates/vaka-server/assets` | Static files for the admin UI (font, icons). |
| `crates/vaka-cli` | The `vaka` CLI: debug file upload, release commits, ownership rules, queries. |
| `crates/vaka-sdk-rust` | The Rust SDK (`vaka-sdk` on crates.io). |
| `sdks/js` | Browser SDK (`@hellsoft/vaka-browser`): errors, analytics, autocapture, replay, feedback. |
| `sdks/js-bundler` | Source map upload plugin for Vite, Rollup and webpack. |
| `sdks/node`, `sdks/python`, `sdks/go`, `sdks/jvm`, `sdks/dotnet` | Backend SDKs. |
| `sdks/android`, `sdks/ios` | Mobile and Apple-platform SDKs. `Package.swift` at the root exposes the iOS SDK to SwiftPM. |
| `integrations/grafana` | Native Grafana data source plugin. It has its own build and release. |
| `docs/` | Product documentation. The server binary embeds it; `site/` publishes it. |
| `docs/releases/` | Release notes, one file per version. |
| `docs/releasing/` | How to release each package. |
| `docs/plans/` | Historical design plans. They are not kept current. |
| `site/` | Static site generator for https://vaka.hellsoft.se (GitHub Pages). |
| `deploy/` | Deploy assets: Docker Compose extras, Caddy, ClickHouse config, single-VM setup, backups, Fly.io, Grafana. |
| `geoip/` | Bundled DB-IP country database. A monthly CI job refreshes it. |
| `scripts/` | End-to-end smoke tests and a load test. |
| `brand/` | Logo and icons. |
| `.github/workflows` | CI, releases, Pages, and the monthly GeoIP and crawler-pattern refreshes. |

## 4. The server (`crates/vaka-server`)

### 4.1 Runtime model

`vaka-server` is one Tokio process with one Axum router. At startup it:

1. Reads the configuration from `VAKA_*` environment variables (`config.rs`).
2. Opens the metadata database and runs the pending migrations (`db.rs`).
3. Creates the ClickHouse database and tables if they do not exist (`ch.rs`). It retries for
   about one minute while ClickHouse starts.
4. Creates the first owner from `VAKA_ADMIN_EMAIL` and `VAKA_ADMIN_PASSWORD` when no user exists.
5. Encrypts stored alert secrets when `VAKA_SECRET_KEY` is set (`secretbox.rs`).
6. Starts the processor and the background workers (section 4.6).
7. Serves HTTP on `VAKA_LISTEN` (default `0.0.0.0:8080`).

`vaka-server migrate-db` is a second mode. It copies the metadata database from one backend to
another, for example from SQLite to Postgres (`migrate_db.rs`).

The server keeps little state in memory: a cache of ingest keys, the daily visitor salt, the
symbol cache, metric aggregates for the current minute, rate limiter windows and the live
stream channel. All other state is in the data stores. The monitor scheduler claims due monitors
with a short lease, so two instances that share the data stores do not run the same check two
times. The other workers do not coordinate with other instances. The usual deploy has one server
instance.

### 4.2 HTTP surface

| Route family | Module | Authentication | Purpose |
| --- | --- | --- | --- |
| `/ingest/v1/*` | `ingest.rs` | Ingest key (`vk_...`) | SDK data: batches, flags, replay, feedback, profiles, attachments, minidumps, monitor check-ins. |
| `/ingest/otlp/v1/{traces,logs,metrics}` | `otel.rs`, `metrics_otlp.rs` | Ingest key | OTLP/HTTP, protobuf or JSON. |
| `/api/v1/*` | `api.rs` | API token (`vt_...`) or web session | REST integration API. OpenAPI at `/api/v1/openapi.json` (`openapi.rs`). |
| `/api/v1/projects/{p}/stream` | `live.rs` | API token | Server-Sent Events with new errors, events and spans. |
| `/mcp` | `mcp.rs` | API token | MCP server (Streamable HTTP, stateless JSON responses). |
| `/ui/*` | `admin.rs` | Session cookie | Server-rendered admin UI (maud). It uses no JavaScript. |
| `/docs/*`, `/llms.txt` | `docs.rs` | None | Embedded documentation with `{{ENDPOINT}}` and key placeholders filled in. |
| `/health` | `main.rs` | None | Database, ClickHouse and read-only status, and the server version. |

The ingest routes allow CORS from any origin, accept gzip bodies and limit bodies to 20 MB
(larger for attachments and minidumps). The REST API allows CORS only from the origins in
`VAKA_API_CORS_ORIGINS`. All responses get security headers; the content security policy
blocks all scripts.

### 4.3 Module layers

```mermaid
flowchart TB
    subgraph Edge["Edge: HTTP handlers"]
        ingest["ingest.rs, otel.rs,<br/>metrics_otlp.rs"]
        api["api.rs"]
        mcp["mcp.rs"]
        admin["admin.rs"]
        docs["docs.rs"]
    end
    subgraph Cross["Cross-cutting"]
        auth["auth.rs, otp.rs"]
        guard["ratelimit.rs, ingest_controls.rs,<br/>bots.rs, scrub.rs, readonly.rs"]
    end
    subgraph Pipeline["Write path"]
        proc["processor.rs"]
        sym["symbolicate.rs"]
        grp["grouping.rs, grouping_rules.rs"]
    end
    subgraph Query["Shared query layer"]
        q["query.rs"]
        feat["Feature modules:<br/>product, people, cohorts, perf, spaninsights,<br/>profiling, metrics, agents, flags, feedback,<br/>replay, timeline, timeseries, websessions,<br/>anomalies, fixctx, ownership, monitors, ..."]
    end
    subgraph Store["Storage clients"]
        chc["ch.rs (ClickHouse over HTTP)"]
        dbc["db.rs (sqlx Any: SQLite or Postgres)"]
        s3c["s3.rs, storage.rs (files)"]
    end

    ingest --> guard --> proc
    proc --> sym & grp
    api & mcp --> auth
    api & mcp --> q --> feat
    admin --> auth
    feat --> chc & dbc & s3c
    proc --> chc & dbc
```

Rules for the layers:

- **Handlers are thin.** `api.rs` and `mcp.rs` parse input, check permissions and call one
  function in the query layer or a feature module. They do not contain SQL for features.
- **One implementation per operation.** Each read or write that REST and MCP expose is
  implemented once and returns `serde_json::Value`. This keeps the two interfaces identical.
- **Feature modules own their data.** For example, `flags.rs` owns the flag tables, the flag
  evaluation for SDKs and the experiment statistics. A feature module can have its own REST
  routes, MCP tools and background worker.

### 4.4 Write path: from SDK to storage

```mermaid
sequenceDiagram
    autonumber
    participant SDK
    participant I as ingest.rs
    participant C as ingest_controls / bots / ratelimit
    participant Q as mpsc queue (100 000)
    participant P as processor.rs
    participant M as Metadata DB
    participant CH as ClickHouse
    participant L as live.rs
    participant A as alerts.rs

    SDK->>I: POST /ingest/v1/batch (X-Vaka-Key)
    I->>I: Find project by key (cached), parse items leniently
    I->>C: Rate limits, inbound filters, sampling, spike protection, bot check
    C-->>I: Keep or drop (outcome counted per minute)
    I->>I: Enrich: GeoIP country, user agent, anonymous visitor hash
    I->>Q: Queue work items
    I-->>SDK: 202 {"accepted": n, "rejected": [...]}
    Q->>P: Work item
    P->>P: Errors: scrub, symbolicate, fingerprint
    P->>M: Upsert issue (new, regressed or seen)
    P-->>A: New issue or regression: notify
    P->>CH: Batch insert (every second, at most 2 inserts in flight)
    P->>L: Publish the stored rows to /stream subscribers
```

Important properties of the write path:

- **Ingest is fast and lenient.** The handler validates, enriches and queues. It does not wait
  for ClickHouse. Unknown fields are ignored and almost all fields are optional (`models.rs`).
  An invalid item is rejected alone; it does not fail the batch.
- **Back-pressure.** When the queue is full, ingest returns `503` with `Retry-After`. SDKs retry
  with exponential backoff.
- **Errors are the expensive items.** The processor symbolicates them (source maps, R8/ProGuard,
  dSYM, DWARF, PDB, Breakpad `.sym`), applies the grouping rules, and upserts the issue in the
  metadata database. Sessions, events and spans go to ClickHouse with little work.
- **Not all data goes through the queue.** Metrics are aggregated in memory per series and
  minute (`metrics.rs`). Profiles, replay segments, attachments, minidumps and feedback have
  their own handlers and workers.
- **Privacy at ingest.** Analytics are cookieless by default. A visitor id is a hash of the IP
  address, the user agent and a salt that changes every day. The raw IP address is not stored.
  `scrub.rs` removes secrets and common PII patterns from error payloads.

### 4.5 Data stores

Vaka uses three stores. Each store has one job.

```mermaid
flowchart LR
    subgraph CH["ClickHouse: high-volume, append-only, time-based"]
        errors & events & sessions & spans & logs & metrics
        profile_samples & replay_segments & monitor_checks
        ingest_outcomes & profile_ops & identities & perf_issue_occurrences
    end
    subgraph DB["SQLite or Postgres: low-volume, mutable metadata"]
        users & projects & ingest_keys & api_tokens
        issues & releases & alert_rules & alert_deliveries
        flags & cohorts & monitors & feedback & artifacts
        more["... (see migrations/)"]
    end
    subgraph Files["Artifact directory (+ S3 mirror)"]
        debug["Debug files: source maps,<br/>mappings, dSYM, PDB, .sym"]
        blobs["Attachments, minidumps,<br/>replay segments, screenshots,<br/>exports"]
    end
```

**ClickHouse** (`ch.rs`). Vaka talks to ClickHouse over its HTTP interface with `reqwest`.
Inserts use `JSONEachRow`. Queries use server-side parameters (`{name:Type}`), so user input is
never put into SQL text. The schema is in the `SCHEMA` constant in `ch.rs`; startup applies it
with `CREATE TABLE IF NOT EXISTS` and `ALTER TABLE ... ADD COLUMN IF NOT EXISTS`. Each row has a
`retention_days` column from its project, and each table has a TTL on it, so ClickHouse deletes
expired rows. There are no materialized views: all aggregates are computed at query time.

**Metadata database** (`db.rs`). sqlx with the `Any` driver. All SQL must run unchanged on SQLite
and on Postgres: use `$N` placeholders, `BIGINT` for integers and booleans, `TEXT` for ids and
unix milliseconds for times. Migrations are numbered files in `migrations/`, listed in
`db.rs`. Numbers can have gaps. Never change a migration that is released; add a new one.

**Files** (`config.rs` → `$VAKA_DATA_DIR/artifacts`, `s3.rs`, `storage.rs`). The local directory
is the working copy. When `VAKA_S3_*` is set, the server also writes each file to the bucket and
downloads missing files on demand. Per-project file retention (`storage.rs`) removes old debug
files, duplicates and expired attachments.

### 4.6 Background workers

`main.rs` starts these workers. Each worker skips its work while read-only mode is on.

| Worker | Module | What it does |
| --- | --- | --- |
| Processor | `processor.rs` | Processes queued items and writes batches to ClickHouse. |
| Profile, metric, attachment, feedback workers | `profiling.rs`, `metrics.rs`, `attachments.rs`, `feedback.rs` | Symbolicate profiles, flush metric aggregates, link attachments and minidumps to events, tag feedback. |
| Maintenance | `maintenance.rs` | Rotates the daily salt, applies retention, removes old sessions, runs user data erasure. |
| Spike detector | `alerts.rs` | Finds error spikes and sends `spike` alerts. |
| Ingest controls flusher | `ingest_controls.rs` | Writes the per-minute ingest outcome counters. |
| Digest scheduler | `alerts.rs`, `anomalies.rs` | Sends daily or weekly digests, optionally with an LLM narrative. |
| Alert delivery worker | `alerts.rs`, `metric_alerts.rs` | Retries failed deliveries and checks threshold and metric rules. |
| Monitor scheduler | `monitors.rs`, `probes.rs` | Runs HTTP and TLS checks, finds missed heartbeats, opens and closes incidents. |
| Performance issue scanner | `perfissues.rs` | Scans finished time windows of spans for N+1 queries and other patterns. |
| S3 startup sync, GeoIP updater | `s3.rs`, `geoip.rs` | Uploads local files that are not in the bucket; downloads a newer country database each week. |
| Export and cohort sync workers | `exports.rs`, `cohort_sync.rs` | Write data exports; send cohort membership changes to webhooks. |
| AI settings loader | `agents.rs` | Loads the AI settings (content capture, model prices) every minute. |

### 4.7 Authentication and authorization

`auth.rs` has two kinds of principals:

- **Users** sign in to the admin UI with a password or a one-time email code (`otp.rs`). They
  have an instance role: `viewer`, `member`, `admin` or `owner`. The session is a cookie.
- **API tokens** (`vt_...`) are for the REST API and MCP. A token is scoped to one project or
  to all projects, and to `read` or `write`. MCP does not list write tools for a read token,
  and refuses calls to them.

**Ingest keys** (`vk_...`) are separate. They are write-only and safe to put in apps. They only
give access to `/ingest/*`.

Passwords use Argon2. Tokens, keys and login codes are stored as hashes. Alert secrets are
encrypted when `VAKA_SECRET_KEY` is set.

### 4.8 Outbound traffic

The server makes outbound requests for alerts, monitors, GitHub, LLM digests, S3 and GeoIP
updates. Targets that users choose (webhooks, Slack, monitored URLs, cohort sync) go through
`netguard.rs`: the target must resolve to public addresses, and redirects are not followed
(alerts) or are checked again (monitors). Operators can allow private targets with
`VAKA_ALLOW_PRIVATE_ALERT_TARGETS` and `VAKA_MONITOR_ALLOW_CIDRS`.

Alert channels (`alerts.rs`, `github.rs`, `email.rs`, `sms.rs`):

- Webhook (signed with HMAC-SHA256), Slack, email (Scaleway Transactional Email or Resend),
  SMS (46elks, Twilio or Sinch), GitHub `repository_dispatch` and GitHub issues.
- Each delivery is logged in `alert_deliveries`. Failed deliveries are retried with backoff.

### 4.9 Read-only mode

`readonly.rs` turns on a maintenance mode for the metadata database. It is used during a move
from SQLite to Postgres. While it is on, metadata writes return `503`, background workers pause,
and analytics ingest continues to ClickHouse. Set `VAKA_READ_ONLY=true` or use the
`migrate-db` command.

## 5. Interfaces for agents

- **MCP** (`mcp.rs`): about 140 tools. Each tool is a JSON schema plus a call into the query
  layer. Tool definitions mark `readOnlyHint` and `destructiveHint`. Feature modules can add
  tools (for example `metrics::mcp_tools()`).
- **Fix context** (`fixctx.rs`): `get_fix_context` returns in-app frames with links to the source
  at the release's commit, breadcrumbs, suspect commits (`ownership.rs`), owners, linked PRs,
  related feedback and replay repro steps in one response.
- **Docs for agents** (`docs.rs`, `docs/llms.txt`): `/llms.txt` is the index for agents. Install
  guides are served with the instance URL and, for a project, the ingest key filled in.

## 6. SDKs

All SDKs implement the same wire protocol, described in [docs/ingest.md](docs/ingest.md):

- An SDK collects items (`error`, `session`, `event`, `span`, `metric`, `feedback`, `user`,
  `group`, ...), puts them in batches and sends them to `POST /ingest/v1/batch` with the
  `X-Vaka-Key` header.
- On `429` or `503` the SDK retries with exponential backoff. On `401` it stops sending.
- Special data has special endpoints: replay segments, screenshots, profiles, attachments and
  minidumps.
- Backend SDKs for the JVM and .NET build on OpenTelemetry. Other backend SDKs can also export
  OpenTelemetry spans. Any OpenTelemetry SDK can send OTLP/HTTP directly.

Symbolication is on the server. Build tools upload debug files with the `vaka` CLI, the bundler
plugin or the Android Gradle plugin to `POST /api/v1/projects/{p}/artifacts`.

## 7. Deployment

```mermaid
flowchart LR
    internet((Internet)) --> caddy["Caddy<br/>(HTTPS, optional profile)"]
    caddy --> vaka["vaka<br/>ghcr.io/erikhellman/vaka"]
    vaka --> clickhouse["clickhouse<br/>(password required)"]
    vaka --> pg["postgres<br/>(optional profile)"]
    vaka --> vol[("/data volume:<br/>SQLite, artifacts, GeoIP")]
    vaka -.-> s3[("S3-compatible bucket<br/>(optional)")]
```

- **Docker Compose** (`docker-compose.yml`, `.env.example`) is the main deploy method. The
  profiles `caddy` and `postgres` add HTTPS and Postgres. The `.env` file holds all settings.
- **Single VM** (`deploy/hetzner/`): a setup script for a small Ubuntu host, a compose file with
  ClickHouse memory limits, and a tool to copy ClickHouse data from another host.
- **Backups** (`deploy/backup/`): a nightly restic job with systemd units. It backs up ClickHouse
  (native `BACKUP`), the SQLite file, the artifact files and `.env`.
- **Fly.io** (`deploy/fly/`): templates and the `fly.sh` script. `deploy/fly/forward/` is a Caddy
  forwarder that sends traffic from an old host name to a new instance.
- **Container image** (`Dockerfile`): a multi-stage build. The final image contains
  `vaka-server`, the `vaka` CLI and the GeoIP database, and runs as a non-root user.

## 8. Build, test and release

- **CI** (`.github/workflows/ci.yml`): Rust build, tests and smoke tests against SQLite
  and Postgres (with an S3 stand-in), `cargo audit`, and one job for each SDK. The `main` branch
  is protected: changes need a pull request and green CI.
- **Smoke tests** (`scripts/smoke.sh`, `scripts/smoke-agents.sh`): end-to-end tests against a
  running server. They print `SMOKE OK` on success.
- **Releases**: one shared version for the server, CLI and most SDKs. `release.yml` builds the
  container image and CLI binaries for a `vX.Y.Z` tag. Other workflows publish npm, Go, PyPI,
  Maven, NuGet and the Grafana plugin. See [docs/releasing/README.md](docs/releasing/README.md).
- **Docs site**: `pages.yml` builds `site/` from `docs/` and deploys it to GitHub Pages.

## 9. Design decisions

| Decision | Reason |
| --- | --- |
| No product dashboard in the server; REST and MCP first. | Agents are the main users. Other UIs can use the API. |
| One shared query layer for REST and MCP. | The two interfaces cannot drift. |
| ClickHouse for events, a SQL database for metadata. | Append-only, high-volume data and mutable, low-volume data need different stores. |
| SQLite or Postgres through one SQL dialect. | Small installs need no extra service; larger installs can use Postgres. `migrate-db` moves between them. |
| ClickHouse over HTTP, no ORM, no materialized views. | Fewer dependencies. Query-time aggregation lets settings (lookup tables, channel rules, cohorts) apply to old data too. |
| In-memory queue, no external queue. | One binary is simple to run. SDKs retry when the queue is full. |
| Hand-written MCP server. | Full control of the transport and the tool list. |
| Lenient ingest format. | SDKs written by agents degrade gracefully instead of failing. |
| Server-side symbolication. | Debug files stay on the server; SDKs stay small. |
| Cookieless analytics by default. | Privacy; no consent banner for basic analytics. Identification is opt-in. |
| Admin UI without JavaScript. | Small attack surface; strict content security policy. |

## 10. How to add a feature

1. Put the logic in a feature module in `crates/vaka-server/src/`. Add a `//!` module comment
   that says what the module does.
2. Add the metadata tables in a new migration, or ClickHouse columns and tables in `ch.rs`.
3. Expose the feature through the query layer, then through REST (`api.rs`, `openapi.rs`) and MCP
   (`mcp.rs`). Mark write tools as not read-only.
4. Add SDK support where it is necessary, and keep the SDKs consistent with
   [docs/ingest.md](docs/ingest.md).
5. Document it. A new docs page needs entries in `crates/vaka-server/src/docs.rs`,
   `site/build.mjs`, `docs/llms.txt` and `docs/index.md`.
6. Update this file and `README.md` when the change affects the architecture or the feature list.
