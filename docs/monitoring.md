# Monitoring

Monitors tell you when something that must happen does not happen. When a monitor goes down,
Vaka sends a notification through your [alert rules](alerts.md) (webhook, Slack, email, SMS,
GitHub dispatch). It sends another notification when the monitor recovers.

There are three kinds:

- **heartbeat**: your cron jobs, queues and other scheduled work send check-ins. A missed, failed
  or stuck run takes the monitor down.
- **http**: Vaka requests a URL at an interval and checks the status code and, optionally, the
  body.
- **tls**: Vaka monitors the certificate of a host and sends a warning before it expires.

## Heartbeat monitors

A heartbeat monitor expects a check-in on a schedule. The check fails in these cases:

- The check-in does not arrive within the grace period.
- The job reports an error.
- A run that started does not finish within its maximum runtime.

Create a monitor with the API (or let the first check-in create it, see below):

```sh
curl -X POST {{ENDPOINT}}/api/v1/projects/web/monitors -H "Authorization: Bearer $VAKA_TOKEN" \
  -H 'Content-Type: application/json' -d '{
    "slug": "nightly-backup",
    "name": "Nightly backup",
    "environment": "production",
    "config": {
      "schedule": {"cron": "0 3 * * *", "timezone": "Europe/Stockholm"},
      "grace_s": 600,
      "max_runtime_s": 3600
    }
  }'
```

| Config | Meaning |
| --- | --- |
| `schedule` | `{"every": "15m"}` (at least 1 minute), or `{"cron": "0 3 * * *", "timezone": "UTC"}`. Cron has five fields, with ranges, steps, lists, names (`mon-fri`, `jan`) and `@daily`, `@hourly`, `@weekly`, `@monthly`. |
| `grace_s` | How late a check-in can be (default 120 s). Also accepts `"10m"`. |
| `max_runtime_s` | The maximum duration of a run reported with `in_progress` (default 1800 s; 0: no limit). |

`fail_threshold` and `recover_threshold` (default 1) set the number of failed or successful
checks in sequence that change the state.

### Check in

Use the ingest key of the project. It is the same key that your SDKs use.

```sh
# Crontab: report success after the job, failure if it fails.
0 3 * * * /usr/local/bin/backup.sh && curl -fsS "{{ENDPOINT}}/ingest/v1/monitors/nightly-backup/ok?key=$VAKA_KEY" \
  || curl -fsS "{{ENDPOINT}}/ingest/v1/monitors/nightly-backup/error?key=$VAKA_KEY"
```

To measure the runtime and find jobs that stop responding, also report the start:

```sh
curl -X POST {{ENDPOINT}}/ingest/v1/monitors/nightly-backup/check-ins -H "X-Vaka-Key: $VAKA_KEY" \
  -H 'Content-Type: application/json' -d '{"status": "in_progress", "check_in_id": "run-42"}'
# ... the job runs ...
curl -X POST {{ENDPOINT}}/ingest/v1/monitors/nightly-backup/check-ins -H "X-Vaka-Key: $VAKA_KEY" \
  -H 'Content-Type: application/json' -d '{"status": "ok", "check_in_id": "run-42", "release": "1.4.0"}'
```

These helpers do this for you:

- `vaka monitor run nightly-backup -- ./backup.sh` in the [CLI](cli.md#monitor-a-cron-job).
- `withMonitor` in [Node](sdk-node.md#cron-jobs-heartbeat-monitors).
- `@vaka.monitor("slug")` in [Python](sdk-python.md#cron-jobs-heartbeat-monitors).
- `vaka.WithMonitor` in [Go](sdk-go.md#cron-jobs-heartbeat-monitors).

The helpers also tag the errors of the run, so the incident lists them.

| Field | Meaning |
| --- | --- |
| `status` | `in_progress`, `ok` (default) or `error`. |
| `check_in_id` | Connects a start to its finish. |
| `duration_ms` | The runtime, if you measured it yourself. |
| `release`, `environment` | Stored with the check. |
| `message` | The error text for `error` check-ins. Alerts show it. |
| `monitor` | Create the monitor on its first check-in: `{"schedule": {...}, "grace_s": 600, "max_runtime_s": 3600, "name": "..."}`. |

The short form `GET` or `POST /ingest/v1/monitors/{slug}/ok|error|start?key=...` accepts the same
fields as query parameters. Vaka accepts at most one check-in each second for each monitor and
status.

## HTTP monitors

```sh
curl -X POST {{ENDPOINT}}/api/v1/projects/web/monitors -H "Authorization: Bearer $VAKA_TOKEN" \
  -H 'Content-Type: application/json' -d '{
    "name": "Shop API", "kind": "http",
    "config": {"url": "https://shop.example.com/health", "every": "1m", "body_contains": "ok"},
    "secret_headers": {"Authorization": "Bearer ..."}
  }'
```

| Config | Meaning |
| --- | --- |
| `url` | An http or https URL (required). |
| `every` | The check interval, `30s` to `7d` (default `1m`). |
| `method` | `GET` (default) or `HEAD`. |
| `timeout_s` | The time to wait for a response, in seconds (default 10, maximum 60). |
| `expect_status` | The accepted codes: `200`, `"2xx"` or a list (default 2xx and 3xx). |
| `body_contains` | Text that the response (first 1 MB) must contain. |
| `headers` | More request headers. Vaka stores and shows them as they are. |
| `follow_redirects` | Follow up to 5 redirects (default `true`). Vaka checks each target like `url`. |
| `tls_warn_days` | For https: send `tls_expiring` this number of days before the certificate expires (default 14; 0: off). |

`secret_headers` (next to `config`) are encrypted with `VAKA_SECRET_KEY`. Vaka shows only their
names. An update replaces all secret headers. `{}` removes them.

An HTTP monitor goes down after **2** failed checks in sequence and up after 2 good checks
(`fail_threshold`, `recover_threshold`). A check fails on a connection error, a timeout, an
unexpected status, a missing `body_contains` text or an invalid certificate.

Each check sends a W3C `traceparent` header. If the target sends traces to Vaka, the incident
context has `check_trace_id`, and `get_trace` shows where the failed request used its time.

To run a check immediately, use `POST .../monitors/{slug}/run`, the MCP tool
`run_monitor_check`, or **Check now** in the admin UI. For example, do this to confirm a fix. The
check counts like a scheduled check.

### Addresses that checks can connect to

Checks connect only to public addresses.

- Vaka refuses private, loopback, link-local and cloud metadata addresses when you save the
  monitor, and again for each connection (after DNS).
- Vaka also refuses redirects to these addresses.
- To monitor internal services, the operator adds the ranges to `VAKA_MONITOR_ALLOW_CIDRS`, for
  example `10.0.0.0/8,fd00::/8`.

When a check cannot connect, Vaka first checks its own network. It requests the canary URLs
(`VAKA_MONITOR_CANARY_URLS`, by default from Google and Cloudflare). If no canary answers, Vaka
stores the check as `inconclusive`, and the check does not count. Thus a network problem of Vaka
does not send alerts for all monitors. Set the variable to `off` to skip this check.

## TLS monitors

```sh
curl -X POST {{ENDPOINT}}/api/v1/projects/web/monitors -H "Authorization: Bearer $VAKA_TOKEN" \
  -H 'Content-Type: application/json' -d '{"name": "Shop certificate", "kind": "tls", "config": {"host": "shop.example.com"}}'
```

Config: `host` (required), `port` (443), `every` (default `6h`), `tls_warn_days` (14).

- Vaka connects, verifies the certificate and records when it expires.
- An invalid or expired certificate fails the check and takes the monitor down.
- When the certificate expires within `tls_warn_days`, Vaka sends **`tls_expiring`** one time for
  that certificate. It also opens a `tls_expiring` incident. The incident closes when a renewed
  certificate shows.

HTTP monitors on https URLs do the same. Thus you need a separate TLS monitor only for hosts that
no HTTP monitor checks.

## States, incidents and flapping

A monitor is `unknown` until its first check. Then it is `up` or `down`. When a monitor goes
down, Vaka opens an **incident**. The incident closes when the monitor recovers. `monitor_up`
alerts give the downtime.

A monitor that changes state 4 or more times within 30 minutes is **flapping**. Vaka sends one
alert about this. Then it sends no alerts until the monitor is stable for 15 minutes. Then it
sends one more alert with the stable state.

To pause a monitor during maintenance, send `PATCH .../monitors/{slug}` with
`{"paused_until": "2h"}` (a duration, an RFC 3339 time or `"forever"`). `{"paused_until": null}`
starts it again. Vaka stores check-ins during a pause, but they change nothing.

## Alerts

```sh
curl -X POST {{ENDPOINT}}/api/v1/alert-rules -H "Authorization: Bearer $VAKA_TOKEN" \
  -H 'Content-Type: application/json' -d '{
    "project": "web", "trigger": "monitor_down", "channel": "sms", "target": "+46701234567",
    "filters": {"monitors": ["nightly-backup"]}
  }'
```

- Add a second rule with `monitor_up` to get notifications about recoveries.
- Add a rule with `tls_expiring` for certificates.
- Webhook payloads contain `monitor`, `incident` and `details`.
- `monitor_kind` (`heartbeat`, `http`, `tls`) filters by kind.

## Why is it down?

When a monitor goes down, Vaka stores a **context** snapshot on the incident and adds it to the
alert payload:

- `recent_releases`: releases created in the 2 hours before the incident.
- `issues`: the issues with the most errors within 15 minutes of the start. Vaka marks them
  `new` or `regressed` when that happened in the same window.
- `error_rate`: errors in the 30 minutes before, compared with the 24-hour baseline.
- `error_logs`: the most frequent error logs in the window.
- `run_errors`: errors tagged `monitor.check_in_id` with the id of the failed run. The SDK helpers
  add this tag.
- `hints`: short leads, such as "release 2.4.0 was created 6 min before the incident".

The MCP tool `get_incident` returns the context. Vaka calculates it again while the incident is
open. Thus an agent can go from "the backup job is down" to `get_fix_context` on the issue that
caused it.

## Admin UI

**Monitors** on a project page lists the monitors with their state and uptime. The page of a
monitor shows:

- the last checks,
- incidents with their hints,
- the crontab line for check-ins (heartbeats), or the target and the certificate expiry (HTTP
  and TLS),
- **Check now**, and pause and resume.

## API

| Endpoint | Purpose |
| --- | --- |
| `GET/POST /api/v1/projects/{p}/monitors` | List (with uptime for 24 h, 7 d, 30 d) or create. |
| `GET/PATCH/DELETE /api/v1/projects/{p}/monitors/{slug}` | One monitor with recent checks and incidents. |
| `GET /api/v1/projects/{p}/monitors/{slug}/checks?since=7d` | Check results. |
| `POST /api/v1/projects/{p}/monitors/{slug}/run` | Run an HTTP or TLS check now. |
| `GET /api/v1/projects/{p}/incidents?status=open` | Incidents. |
| `GET/PATCH /api/v1/incidents/{id}` | One incident. `{"acknowledged": true}` acknowledges it. |

## Limits

- 50 monitors for each project (`VAKA_MONITOR_MAX_PER_PROJECT`).
- Check results follow the data retention of the project.
- HTTP and TLS checks run from the Vaka server, in one region. At most 16 checks run at the same
  time.
- Vaka cannot send alerts about itself. If Vaka is down, it checks nothing. Monitor the `/health`
  endpoint of Vaka from a different system.
- Monitors pause while the server is in read-only maintenance mode.
