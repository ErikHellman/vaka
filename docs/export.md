# Data export and cohort sync

Vaka keeps raw data in ClickHouse; export it when you want it in a warehouse, a notebook or a
data lake. All export endpoints need a **write** token, because raw rows can contain user ids and
event properties.

Datasets: `events` (pageviews, screen views, custom events), `errors`, `sessions` and `spans`.
Rows carry every stored column (except the internal `retention_days`). Formats: `ndjson` (one JSON
object per line) and `parquet` (UUID columns are written as strings).

## On demand

```sh
curl -X POST "{{ENDPOINT}}/api/v1/projects/web/exports?wait=30" -H "Authorization: Bearer $VAKA_TOKEN" \
  -H 'content-type: application/json' -d '{"dataset": "events", "format": "parquet", "since": "7d"}'
```

The export runs in the background. `wait` (seconds, max 60) waits for it; otherwise poll
`GET /projects/{p}/exports/{id}`. When `status` is `done`, download `download_url` with the same
bearer token. Files are kept for 7 days (in the server's S3 bucket too when one is configured).
One export holds at most `VAKA_EXPORT_MAX_ROWS` rows (default 5,000,000; `truncated` says when it
was cut), the window is at most 400 days, and a project runs at most 3 exports at a time.

MCP: `export_data` (waits up to `wait_seconds`, default 20), `get_export`, `list_exports`.

## Scheduled exports to S3

An export schedule writes each completed hour (or day) of the chosen datasets to S3-compatible
storage (AWS S3, Cloudflare R2, MinIO, Backblaze B2, ...), one file per dataset and period:

```
<prefix><project>/<dataset>/<YYYY-MM-DD>/<HH>.<ndjson|parquet>   # hourly
<prefix><project>/<dataset>/<YYYY-MM-DD>.<ndjson|parquet>        # daily
```

Times are UTC. A period is written 5 minutes after it ends; the schedule remembers how far it got,
so no period is skipped or written twice, and after downtime it catches up (48 periods per pass,
passes every minute). `start` backfills from an earlier time.

```sh
curl -X POST {{ENDPOINT}}/api/v1/projects/web/export-schedules -H "Authorization: Bearer $VAKA_TOKEN" \
  -H 'content-type: application/json' -d '{
  "name": "lake", "datasets": ["events", "errors"], "format": "parquet", "frequency": "hourly", "start": "7d",
  "destination": {"kind": "s3", "bucket": "acme-analytics", "region": "eu-north-1", "prefix": "vaka/",
                  "access_key_id": "AKIA...", "secret_access_key": "..."}}'
```

`destination.kind` is `s3` (your bucket; `endpoint` and `path_style` for non-AWS services) or
`server` (the Vaka server's own bucket from `VAKA_S3_*`, under `exports/`). The secret key is
stored encrypted (with `VAKA_SECRET_KEY`) and never returned. Vaka writes a small
`.vaka-export-check` object when the schedule is created to verify access. Endpoints must be public
addresses unless `VAKA_ALLOW_PRIVATE_ALERT_TARGETS=true`.

| Method & path | Description |
| --- | --- |
| `POST /projects/{p}/exports` | `{dataset?, format?, since?, until?}`, `?wait=<secs>` |
| `GET /projects/{p}/exports` | Recent exports |
| `GET /projects/{p}/exports/{id}` | Status, rows, bytes, `download_url` |
| `GET /projects/{p}/exports/{id}/download` | The file |
| `GET /projects/{p}/export-schedules` | Schedules with `exported_until`, `files_written`, `last_error` |
| `POST /projects/{p}/export-schedules` | `{name, datasets?, format?, frequency?: hourly\|daily, start?, destination}` |
| `POST /projects/{p}/export-schedules/{name}/run` | Write every due period now |
| `DELETE /projects/{p}/export-schedules/{name}` | Stop and delete (files already written stay) |

MCP: `create_export_schedule`, `list_export_schedules`, `run_export_schedule`, `delete_export_schedule`.

## Cohort sync

A cohort sync sends changes in a saved [cohort](api.md#cohorts)'s membership to a webhook, hourly or
daily, so a CRM, email tool or ad audience can follow "power users" or "churn risk" as people
join and leave. Each run evaluates the cohort, compares it with what was delivered last time, and
POSTs batches of up to 1000:

```json
{"type": "cohort_sync", "project": "web", "cohort": "power-users", "sync_id": "...", "synced_at": "2026-12-04T10:00:00.000Z",
 "batch": 1, "batches": 1, "size": 1532, "added": ["u_812", "u_907"], "removed": ["u_14"]}
```

The first run sends every member as `added`. Ids are user ids for identified people and hashed
visitor ids otherwise (see the cohort's `identity`; `user` sends identified people only). Requests
carry `X-Vaka-Event: cohort_sync` and `X-Vaka-Signature: sha256=<hex hmac-sha256 of the body>`
with the secret returned once at creation. A run counts only when every batch got a 2xx answer;
otherwise it is retried in 5 minutes and nothing is marked delivered, so receivers should treat
`added` and `removed` as idempotent. Cohorts above 100,000 members are not synced.

| Method & path | Description |
| --- | --- |
| `GET /projects/{p}/cohort-syncs` | Syncs with `members_delivered`, `last_status`, `last_error`, `next_run_at` |
| `POST /projects/{p}/cohort-syncs` | `{cohort, url, frequency?: hourly\|daily}`; returns `secret` once |
| `POST /projects/{p}/cohort-syncs/{id}/run` | Sync now; returns `added` and `removed` counts |
| `DELETE /projects/{p}/cohort-syncs/{id}` | Delete |

MCP: `create_cohort_sync`, `list_cohort_syncs`, `run_cohort_sync`, `delete_cohort_sync`.
`delete_user_data` also removes the user id from what syncs remember as delivered.

## Privacy

Exported files are copies. `delete_user_data` deletes a user's rows in Vaka, not in files that were
already exported; on-demand exports expire after 7 days, and data in your own bucket is yours to
manage (for example with a lifecycle rule).
