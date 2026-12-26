# Self-hosting

Vaka is one Rust binary (`vaka-server`) and ClickHouse. Vaka keeps its metadata (users,
projects, issues, tokens, alert rules) in SQLite or Postgres. One instance on a machine with
2 vCPU and 4 GB RAM can serve 20 to 30 apps and websites.

For the internal design, see
[ARCHITECTURE.md](https://github.com/ErikHellman/vaka/blob/main/ARCHITECTURE.md).

## Docker Compose

The `docker-compose.yml` file in the repository runs the server (`ghcr.io/erikhellman/vaka`) and
ClickHouse (`clickhouse/clickhouse-server:24.8` with a low-memory profile). All settings are in
`.env`. You do not have to edit the compose file.

```sh
git clone https://github.com/ErikHellman/vaka && cd vaka
cp .env.example .env    # set VAKA_PUBLIC_URL, VAKA_ADMIN_EMAIL, VAKA_ADMIN_PASSWORD, CLICKHOUSE_PASSWORD
docker compose up -d
```

`CLICKHOUSE_PASSWORD` is necessary. Docker Compose does not start without it.

Use `COMPOSE_PROFILES` in `.env` to add optional services:

| Setting in `.env` | Effect |
| --- | --- |
| `COMPOSE_PROFILES=caddy` | Adds [Caddy](https://caddyserver.com) on ports 80 and 443. Caddy gets a Let's Encrypt certificate for `VAKA_DOMAIN` automatically and writes an access log. |
| `COMPOSE_PROFILES=postgres` | Adds Postgres for the metadata. Also set `POSTGRES_PASSWORD` and `VAKA_DB_URL=postgres://vaka:<POSTGRES_PASSWORD>@postgres:5432/vaka`. There is no default password. |
| `VAKA_VERSION=0.9.3` | Pins the server image (default `latest`). `VAKA_IMAGE` changes the image. |
| `VAKA_PORT=127.0.0.1:8080` | The host port for plain HTTP. Bind it to localhost when a proxy is in front of Vaka. |
| `CLICKHOUSE_VERSION` | The ClickHouse image tag. |

All services run with `no-new-privileges`. The Vaka container has no Linux capabilities.

This example is a production server on one VM, with HTTPS, Postgres and a pinned version:

```sh
# .env
VAKA_PUBLIC_URL=https://vaka.example.com
VAKA_ADMIN_EMAIL=you@example.com
VAKA_ADMIN_PASSWORD=...
CLICKHOUSE_PASSWORD=...            # openssl rand -hex 24
COMPOSE_PROFILES=caddy,postgres
VAKA_DOMAIN=vaka.example.com
VAKA_PORT=127.0.0.1:8080
VAKA_VERSION=0.9.3
POSTGRES_PASSWORD=...
VAKA_DB_URL=postgres://vaka:...@postgres:5432/vaka
VAKA_SECRET_KEY=...                # openssl rand -hex 32
```

1. Point the DNS of the domain to the host.
2. Open ports 80 and 443.
3. Run `docker compose up -d`.

The data is in the volumes `vaka-data`, `clickhouse-data`, `clickhouse-backups`,
`postgres-data` and `caddy-data`.

To use a different reverse proxy (nginx, Traefik, Cloudflare Tunnel), do not use the `caddy`
profile. Send the traffic to port 8080. `deploy/docker/Caddyfile` shows the minimum
configuration.

### One small VM

`deploy/hetzner/` contains a setup for one VM with 2 vCPU and 4 GB RAM and Ubuntu 24.04 (Hetzner
CX23 or a similar VM from any provider):

- `setup.sh` prepares the host: an admin user, SSH with keys only, a firewall, swap, automatic
  security updates and reboots, fail2ban, restic and Docker. It also writes a `.env` with
  memory limits for small hosts.
- `compose.yml` limits the memory of ClickHouse and Vaka.
- `README.md` also tells how to move an existing Fly.io instance to the VM.

### ClickHouse without configuration files

Some platforms cannot mount configuration files (Render, Railway, Kubernetes). On these
platforms, build `deploy/clickhouse/Dockerfile`. It puts the low-memory profile into the image.

## Fly.io

`deploy/fly/fly.sh` uses templates to create and deploy a public server app and a private
ClickHouse app. The only necessary setting is your app name:

```sh
cp deploy/fly/fly.env.example deploy/fly/fly.env   # set VAKA_FLY_APP and VAKA_ADMIN_EMAIL
deploy/fly/fly.sh launch
```

For all settings, custom domains and upgrades, see [Deploy on Fly.io](deploy-fly.md).

## Configuration

All settings are environment variables.

| Variable | Default | Meaning |
| --- | --- | --- |
| `VAKA_PUBLIC_URL` | `http://localhost:8080` | The public URL. Vaka uses it in links, alerts and install guides. |
| `VAKA_LISTEN` | `0.0.0.0:8080` | The listen address. |
| `VAKA_ADMIN_EMAIL`, `VAKA_ADMIN_PASSWORD` | | The first owner account. Vaka creates it at startup when no users exist. When email is configured, the password is optional. A password must have at least 12 characters and must not be a known example value such as `change-me…`. |
| `VAKA_DB_URL` | `sqlite://$VAKA_DATA_DIR/vaka.db?mode=rwc` | The metadata database: `sqlite://...` or `postgres://user:pass@host/db`. |
| `VAKA_READ_ONLY` | `false` | Start in read-only maintenance mode (see [Move from SQLite to Postgres](#move-from-sqlite-to-postgres)). |
| `VAKA_DATA_DIR` | `./data` (`/data` in Docker) | The directory for the SQLite database, uploaded files and the GeoIP updates. |
| `VAKA_CLICKHOUSE_URL` | `http://localhost:8123` | The ClickHouse HTTP interface. |
| `VAKA_CLICKHOUSE_USER` / `_PASSWORD` / `_DATABASE` | `default` / empty / `vaka` | The ClickHouse credentials and database name. Docker Compose sets the password from `CLICKHOUSE_PASSWORD`. |
| `VAKA_DEFAULT_RETENTION_DAYS` | `90` | The data retention for new projects. |
| `VAKA_TEM_SECRET_KEY` / `VAKA_TEM_PROJECT_ID` | | Turns on email alerts, invite emails and sign-in codes through [Scaleway Transactional Email](#email). |
| `VAKA_TEM_REGION` | `fr-par` | The TEM region. |
| `VAKA_RESEND_API_KEY` | | Turns on email through Resend. |
| `VAKA_EMAIL_PROVIDER` | TEM if its key is set, else Resend | `tem` or `resend`. Use it when both providers are configured. |
| `VAKA_LLM_BASE_URL` | | Optional. An OpenAI-compatible API (for example `https://api.openai.com/v1`). It writes the first paragraph of digests ([anomalies.md](anomalies.md#the-narrative)) and tags feedback with sentiment and topics ([feedback.md](feedback.md)). |
| `VAKA_LLM_MODEL` | | The model for digest narratives and feedback tags. It is necessary with `VAKA_LLM_BASE_URL`. |
| `VAKA_LLM_API_KEY` | | The bearer key for that API. It is optional for local servers. |
| `VAKA_FEEDBACK_PER_IP_HOUR` / `VAKA_FEEDBACK_PER_SESSION_HOUR` | `10` / `5` | Feedback rate limits for each project. |
| `VAKA_TRUSTED_PROXIES` | loopback and RFC 1918 / unique-local ranges (not CGNAT or link-local) | A comma-separated list of addresses or CIDRs. Vaka trusts the `X-Forwarded-For` and `X-Real-IP` headers only from these addresses (`none`: from no address). For other requests, Vaka uses the address of the connection. Add the range of your proxy when it connects from a public address (for example Cloudflare in front of a public server). Also add backends that send the feedback of their users. |
| `VAKA_INGEST_PER_PROJECT_MINUTE` / `VAKA_INGEST_PER_IP_MINUTE` | `120000` / `60000` | The number of ingest items that Vaka accepts each minute for each project, and for each project and client address (`0`: no limit). Above the limit, the batch gets `429`. |
| `VAKA_NEW_ISSUES_PER_HOUR` | `500` | New issues for each project each hour. Above the limit, Vaka puts new fingerprints into one "new issue overflow" issue (`0`: no limit). |
| `VAKA_ARTIFACT_QUOTA_MB` | `20480` | The debug file storage for each project (source maps, ProGuard mappings, native symbols). Vaka refuses uploads above it. [File retention](storage.md) deletes old files. |
| `VAKA_SYMBOL_CACHE_MB` | `256` | The memory for parsed symbol files during symbolication. |
| `VAKA_CH_MAX_EXECUTION_SECS` / `VAKA_CH_MAX_MEMORY_MB` | `60` / `4096` | The limits for each ClickHouse read (dashboards, API, MCP). Reads also run with `readonly=2`. |
| `VAKA_ALLOW_PRIVATE_ALERT_TARGETS` | `false` | Allow webhook and Slack alert targets on private, loopback or internal addresses. When it is off, Vaka refuses these targets. Vaka never follows redirects for alerts. |
| `VAKA_API_CORS_ORIGINS` | | The browser origins that can call `/api/v1` (and the live stream) with a bearer token. A comma-separated list, or `*`. When it is empty, there is no CORS: only same-origin pages and servers can call the API ([realtime.md](realtime.md)). |
| `VAKA_MONITOR_ALLOW_CIDRS` | | The private ranges that HTTP and TLS monitors can connect to, for example `10.0.0.0/8,fd00::/8`. Without it, monitors connect only to public addresses. |
| `VAKA_MONITOR_CANARY_URLS` | Google and Cloudflare | URLs that Vaka requests to know if its own network or the target has failed. `off` stops this check. |
| `VAKA_SECRET_KEY` | | Encrypts stored alert secrets (webhook signing secrets, GitHub tokens). At startup, Vaka encrypts the existing plain-text secrets. Do not change the key: if you change it, those rules fail until you set their secrets again. |
| `VAKA_SMS_PROVIDER` | `46elks` | The SMS alert provider: `46elks`, `twilio` or `sinch` ([alerts.md](alerts.md#sms)). |
| `VAKA_46ELKS_USERNAME`, `VAKA_46ELKS_PASSWORD` | | The 46elks API credentials. |
| `VAKA_TWILIO_ACCOUNT_SID`, `VAKA_TWILIO_AUTH_TOKEN` | | The Twilio credentials. |
| `VAKA_SINCH_SERVICE_PLAN_ID`, `VAKA_SINCH_API_TOKEN`, `VAKA_SINCH_REGION` | `us` | The Sinch credentials and region. |
| `VAKA_SMS_FROM` | `Vaka` | The SMS sender: a number, or up to 11 letters if the provider allows it. |
| `VAKA_SMS_MAX_PER_DAY` | `100` | The maximum number of SMS deliveries in 24 hours for the server (`0`: no limit). |
| `VAKA_EMAIL_FROM` | `Vaka <vaka@localhost>` | The sender of emails. |
| `VAKA_PASSWORD_LOGIN` | `true` | Set to `false` to allow only sign-in codes. This needs an email provider. |
| `VAKA_GEOIP` | `true` | Find the country of each event from the client IP address. `false` stops the lookup. Vaka still uses CDN country headers. |
| `VAKA_GEOIP_DB` | bundled DB-IP database | Your own MaxMind or DB-IP country `.mmdb` file. The update check never replaces it. |
| `VAKA_GEOIP_UPDATE` | `true` | Check each week for a newer DB-IP country database and keep it in `$VAKA_DATA_DIR/geoip/`. `false`: use only the bundled file. |
| `VAKA_GEOIP_UPDATE_URL` | `https://download.db-ip.com/free/dbip-country-lite-{month}.mmdb.gz` | The download URL for the update check. `{month}` becomes `YYYY-MM`. Use a mirror if the server cannot connect to db-ip.com. |
| `VAKA_ATTACHMENT_MAX_MB` | `10` | The maximum size of an event attachment ([attachments](attachments.md)). |
| `VAKA_ATTACHMENT_MB_PER_HOUR` | `500` | The attachment bytes (minidumps included) that one project can upload each hour. |
| `VAKA_REPLAY_MB_PER_HOUR` | `1000` | The compressed session replay bytes that one project can store each hour. Above it, the SDK gets `429`. |
| `VAKA_MINIDUMP_MAX_MB` | `50` | The maximum size of a native crash minidump. |
| `VAKA_S3_BUCKET` | | Store debug files, screenshots and attachments in an S3-compatible bucket (see below). |
| `VAKA_S3_ENDPOINT` | `https://s3.$REGION.amazonaws.com` | The endpoint for R2, MinIO, Garage, ... |
| `VAKA_S3_REGION` | `us-east-1` | The signing region (`auto` for Cloudflare R2). |
| `VAKA_S3_ACCESS_KEY_ID` / `VAKA_S3_SECRET_ACCESS_KEY` | `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY` | The credentials. |
| `VAKA_S3_PREFIX` | `vaka/` | The key prefix in the bucket. |
| `VAKA_S3_PATH_STYLE` | `true` with a custom endpoint, else `false` | Use path-style URLs (`endpoint/bucket/key`) or virtual-hosted URLs. |
| `VAKA_LOG` | `info,tower_http=warn,sqlx=warn` | The log filter (tracing filter syntax). |
| `VAKA_AI_PRICES` | | Default model prices for AI cost calculation, as JSON ([AI agents](ai-agents.md)). |
| `VAKA_PERF_ISSUES` | `on` | `off` stops the background scan for [performance issues](performance.md). |
| `VAKA_METRICS_FLUSH_SECS` / `VAKA_METRICS_MAX_SERIES` / `VAKA_METRICS_MAX_NAMES` | `10` / `1000` / `1000` | Custom metric flush interval and limits ([metrics](metrics.md)). |
| `VAKA_MONITOR_MAX_PER_PROJECT` | `50` | The maximum number of monitors for each project ([monitoring](monitoring.md)). |
| `VAKA_EXPORT_MAX_ROWS` | `5000000` | The maximum number of rows in one export ([export](export.md)). |
| `VAKA_GITHUB_API_URL` | `https://api.github.com` | The GitHub API for GitHub alert channels. Change it for GitHub Enterprise Server. |
| `VAKA_TEM_API_URL`, `VAKA_RESEND_API_URL`, `VAKA_SMS_API_URL` | provider default | Override the API URL of the email or SMS provider, for example for tests. |

### Email

Vaka sends alert emails, digest emails, invites and sign-in codes. It uses one of two HTTP APIs.
Outbound SMTP is not necessary.

**Scaleway Transactional Email (TEM):**

1. Add the sender domain in TEM and verify it (SPF, DKIM, MX and DMARC records).
2. Create an IAM application with the `TransactionalEmailEmailApiCreate` permission set on that
   Scaleway project.
3. Create an API key for the application.
4. Set `VAKA_TEM_SECRET_KEY` to the secret of the key and `VAKA_TEM_PROJECT_ID` to the project.
5. Set `VAKA_EMAIL_FROM` to an address on the verified domain, for example
   `Vaka <noreply@vaka.example.com>`.

**Resend:** set `VAKA_RESEND_API_KEY`, and set `VAKA_EMAIL_FROM` to an address on a domain that
Resend has verified.

When both providers are configured, Vaka uses TEM. To use Resend, set
`VAKA_EMAIL_PROVIDER=resend`. The alert rules page shows the provider in use.

### Admin sign-in

The admin UI always supports email and password. When an email provider is configured, the UI
also shows **Email me a sign-in code**:

- The code has 6 digits and is valid for 10 minutes.
- A user has 5 tries.
- A user can request at most one new code each minute.

Set `VAKA_PASSWORD_LOGIN=false` to allow only codes. Without an email provider, Vaka ignores
this setting. This prevents a lockout.

### Country lookup

Vaka gets a country code for each event from the IP address of the client. Vaka does not store
the IP address.

1. A country header from a CDN has priority: `CF-IPCountry` (Cloudflare),
   `X-Vercel-IP-Country` or `X-Country-Code`.
2. If there is no header, Vaka finds the address in a country database. The image contains the
   free [IP to Country Lite](https://db-ip.com/db/download/ip-to-country-lite) database from DB-IP
   (`/usr/share/vaka/dbip-country-lite.mmdb`,
   [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/),
   [IP Geolocation by DB-IP](https://db-ip.com)). A scheduled CI job updates the copy in the
   repository each month, so each release has a recent database.
3. A running server checks each week for a newer monthly database and keeps it in
   `$VAKA_DATA_DIR/geoip/`. At startup, Vaka uses the newest copy. To stop the check, set
   `VAKA_GEOIP_UPDATE=false`, for example when the server has no outbound internet access.

Set `VAKA_GEOIP_DB` to use your own database, such as MaxMind GeoLite2 Country. Set
`VAKA_GEOIP=false` to stop the lookup. At startup, the server logs the database that it loaded.

The lookup needs the real address of the client. Behind a load balancer or reverse proxy
(Fly.io, Caddy, nginx, Kubernetes ingress), Vaka reads the address from `X-Forwarded-For`. It
does this only when the proxy connects from an address in `VAKA_TRUSTED_PROXIES`. If all events
show the same country, or the country of your proxy, add the address of the proxy to
`VAKA_TRUSTED_PROXIES`.

At startup, Vaka creates the ClickHouse database and tables and runs the metadata migrations.

### S3 storage for debug files

By default, source maps, mappings and debug symbols are in `VAKA_DATA_DIR/artifacts`. When
`VAKA_S3_BUCKET` is set, Vaka also writes each upload to the bucket. The local directory then
becomes a cache: Vaka downloads a missing file the first time it needs it. Thus the server can
run on a temporary disk (Fly.io machines, Kubernetes pods) or as more than one instance.

At startup, the server checks the bucket. It creates the bucket if it does not exist and the
credentials allow it. Then it copies the local files that are not in the bucket. Thus you can
change an existing installation to S3 without manual steps.

```sh
# Cloudflare R2
VAKA_S3_BUCKET=vaka-debug-files
VAKA_S3_ENDPOINT=https://<account-id>.r2.cloudflarestorage.com
VAKA_S3_REGION=auto
VAKA_S3_ACCESS_KEY_ID=...  VAKA_S3_SECRET_ACCESS_KEY=...
```

## Run without Docker

```sh
cargo build --release -p vaka-server -p vaka
VAKA_CLICKHOUSE_URL=http://localhost:8123 ./target/release/vaka-server
```

## Backups

For a Docker Compose host, use `deploy/backup/`. It contains `backup.sh` and systemd units that
run it each night. The script saves these items to an encrypted [restic](https://restic.net)
repository in an S3-compatible bucket:

- A consistent ClickHouse `BACKUP` of the `vaka` database.
- A consistent copy of the SQLite metadata database.
- The stored files (debug files, attachments, replays).
- The Caddy certificates and `.env`.

It keeps 7 daily, 4 weekly and 6 monthly snapshots. `deploy/backup/README.md` has the setup and
restore steps. Keep a copy of `RESTIC_PASSWORD` in a safe place: without it, you cannot read the
backups.

To make backups manually:

- **Metadata**: back up the SQLite file in `VAKA_DATA_DIR` (`sqlite3 vaka.db ".backup b.db"`),
  or use `pg_dump` for Postgres.
- **Debug files**: back up `VAKA_DATA_DIR/artifacts`. When S3 storage is on, the bucket also
  has the files.
- **Events**: use ClickHouse `BACKUP DATABASE vaka TO Disk('backups', ...)`. Raw events expire
  with the retention, so some operators do not back them up.

## Upgrades

1. If you pinned `VAKA_VERSION` in `.env`, change it to the new version.
2. Pull the new image and restart: `docker compose pull && docker compose up -d`.

On Fly.io, run `deploy/fly/fly.sh deploy server`. Migrations run automatically. Read the
release notes for manual steps.

## Move from SQLite to Postgres

You can start on SQLite and move to Postgres later, for example to run more than one instance
or to use a managed database. Only the metadata moves (users, projects, issues, tokens, alert
rules, flags, feedback). Events, crashes, sessions and traces stay in ClickHouse. The metadata
database is small, so a copy takes seconds. During the switch, the admin functions are
read-only for a few seconds. No events are lost.

`vaka-server migrate-db --to <postgres url>` copies all data from the current database
(`VAKA_DB_URL`, or the SQLite file in `VAKA_DATA_DIR`; `--from` overrides it). The command:

- creates the Postgres schema,
- copies all tables in one transaction from a consistent snapshot,
- resets the sequences,
- checks the row count of each table.

To run it again, add `--replace`. This overwrites the target with the source again.

With Docker Compose, first add the `postgres` profile: set `COMPOSE_PROFILES=postgres` and
`POSTGRES_PASSWORD` in `.env`, then run `docker compose up -d`.

1. **Copy while the server runs**, to make sure that the copy works:

   ```sh
   docker compose exec vaka vaka-server migrate-db --to postgres://vaka:$POSTGRES_PASSWORD@postgres:5432/vaka
   ```

2. **Turn on read-only mode.** Use an admin session or an API token with write access to all
   projects:

   ```sh
   curl -X PUT https://vaka.example.com/api/v1/admin/read-only \
     -H "authorization: Bearer $VAKA_TOKEN" -H 'content-type: application/json' -d '{"enabled": true}'
   ```

   In read-only mode:

   - Vaka refuses metadata writes (admin edits, issue state changes, new tokens, alert rules,
     sign-ins) with a `503` and a reason.
   - Background jobs pause.
   - Events, sessions, spans and logs continue to go into ClickHouse.
   - Error and feedback items need metadata writes (issue grouping). Ingest answers them with
     `503` and `Retry-After`, and the SDKs send them again after the switch.

   The call returns when Vaka has stored the error events that are already in the queue.

3. **Copy again and switch.** The second copy must report `ok` for each table and no changes in
   the source. Then set `VAKA_DB_URL` and restart. The new server starts in write mode:

   ```sh
   docker compose exec vaka vaka-server migrate-db --replace --to postgres://vaka:$POSTGRES_PASSWORD@postgres:5432/vaka
   # .env: VAKA_DB_URL=postgres://vaka:...@postgres:5432/vaka
   docker compose up -d
   ```

To stop the move, send `{"enabled": false}` to the same endpoint and continue on SQLite.
`GET /api/v1/admin/read-only` shows the current state, and `/health` includes `"read_only"`.
Keep the SQLite file until you are sure that Postgres works. To go back, do the same steps with
`--from` and `--to` interchanged. `VAKA_READ_ONLY=true` starts a server in read-only mode.

## Health and monitoring

`GET /health` returns `{"ok": true, "db": true, "clickhouse": true, "read_only": false, "version": "..."}`.
It returns `503` when a dependency is down. Logs go to stdout. For more logs, set
`VAKA_LOG=debug` (tracing filter syntax).
