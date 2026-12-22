# Data export and cohort sync

Vaka keeps raw data in ClickHouse. You can export it to a data warehouse, a notebook or a data
lake. All export endpoints need a **write** token, because raw rows can contain user ids and
event properties.

- **Datasets**: `events` (pageviews, screen views, custom events), `errors`, `sessions` and
  `spans`. Rows contain all stored columns, except the internal `retention_days`.
- **Formats**: `ndjson` (one JSON object on each line) and `parquet`. Parquet stores UUID columns
  as strings.

## On demand

```sh
curl -X POST "{{ENDPOINT}}/api/v1/projects/web/exports?wait=30" -H "Authorization: Bearer $VAKA_TOKEN" \
  -H 'content-type: application/json' -d '{"dataset": "events", "format": "parquet", "since": "7d"}'
```

The export runs in the background.

1. `wait` (seconds, maximum 60) waits for the export. Without `wait`, poll
   `GET /projects/{p}/exports/{id}`.
2. When `status` is `done`, download `download_url` with the same bearer token.

Limits:

- Vaka keeps the files for 7 days. When the server has an S3 bucket, it also stores them there.
- One export has at most `VAKA_EXPORT_MAX_ROWS` rows (default 5,000,000). `truncated` tells when
  Vaka cut the export.
- The window is at most 400 days.
- A project can run at most 3 exports at the same time.

MCP: `export_data` (waits up to `wait_seconds`, default 20), `get_export`, `list_exports`.

## Scheduled exports to S3

An export schedule writes each completed hour (or day) of the selected datasets to
S3-compatible storage (AWS S3, Cloudflare R2, MinIO, Backblaze B2, ...). It writes one file for
each dataset and period:

```
<prefix><project>/<dataset>/<YYYY-MM-DD>/<HH>.<ndjson|parquet>   # hourly
<prefix><project>/<dataset>/<YYYY-MM-DD>.<ndjson|parquet>        # daily
```

- Times are UTC.
- Vaka writes a period 5 minutes after it ends.
- The schedule records its progress. Thus it does not skip a period or write a period two times.
- After downtime, the schedule writes the missing periods (48 periods in each pass, one pass
  each minute).
- `start` writes periods from an earlier time.

```sh
curl -X POST {{ENDPOINT}}/api/v1/projects/web/export-schedules -H "Authorization: Bearer $VAKA_TOKEN" \
  -H 'content-type: application/json' -d '{
  "name": "lake", "datasets": ["events", "errors"], "format": "parquet", "frequency": "hourly", "start": "7d",
  "destination": {"kind": "s3", "bucket": "acme-analytics", "region": "eu-north-1", "prefix": "vaka/",
                  "access_key_id": "AKIA...", "secret_access_key": "..."}}'
```

`destination.kind` is one of these:

- `s3`: your bucket. For services that are not AWS, also set `endpoint` and `path_style`.
- `server`: the bucket of the Vaka server (from `VAKA_S3_*`), under `exports/`.

Vaka stores the secret key encrypted (with `VAKA_SECRET_KEY`) and never returns it. When you
create the schedule, Vaka writes a small `.vaka-export-check` object to verify the access.
Endpoints must be public addresses, unless `VAKA_ALLOW_PRIVATE_ALERT_TARGETS=true`.

| Method and path | Description |
| --- | --- |
| `POST /projects/{p}/exports` | `{dataset?, format?, since?, until?}`, `?wait=<secs>` |
| `GET /projects/{p}/exports` | Recent exports. |
| `GET /projects/{p}/exports/{id}` | Status, rows, bytes, `download_url`. |
| `GET /projects/{p}/exports/{id}/download` | The file. |
| `GET /projects/{p}/export-schedules` | Schedules with `exported_until`, `files_written`, `last_error`. |
| `POST /projects/{p}/export-schedules` | `{name, datasets?, format?, frequency?: hourly\|daily, start?, destination}` |
| `POST /projects/{p}/export-schedules/{name}/run` | Write all due periods now. |
| `DELETE /projects/{p}/export-schedules/{name}` | Stop and delete the schedule. Files that Vaka already wrote stay. |

MCP: `create_export_schedule`, `list_export_schedules`, `run_export_schedule`,
`delete_export_schedule`.

## Cohort sync

A cohort sync sends changes in the membership of a saved [cohort](api.md#cohorts) to a webhook,
each hour or each day. Thus a CRM, an email tool or an ad audience can follow "power users" or
"churn risk" when people join and leave.

Each run evaluates the cohort and compares it with the last delivery. Then it sends `POST`
requests with batches of up to 1000 ids:

```json
{"type": "cohort_sync", "project": "web", "cohort": "power-users", "sync_id": "...", "synced_at": "2026-12-04T10:00:00.000Z",
 "batch": 1, "batches": 1, "size": 1532, "added": ["u_812", "u_907"], "removed": ["u_14"]}
```

- The first run sends all members as `added`.
- Ids are user ids for identified people, and hashed visitor ids for other people (see the
  `identity` of the cohort). `user` sends only identified people.
- Requests have `X-Vaka-Event: cohort_sync` and
  `X-Vaka-Signature: sha256=<hex hmac-sha256 of the body>`. Vaka returns the secret one time,
  when you create the sync.
- A run is complete only when each batch got a 2xx response. If not, Vaka tries again in 5
  minutes and does not mark anything as delivered. Thus receivers must handle `added` and
  `removed` as idempotent.
- Vaka does not sync cohorts with more than 100,000 members.
- Webhook URLs must be public addresses. Read-only tokens see only the host of the webhook.

| Method and path | Description |
| --- | --- |
| `GET /projects/{p}/cohort-syncs` | Syncs with `members_delivered`, `last_status`, `last_error`, `next_run_at`. |
| `POST /projects/{p}/cohort-syncs` | `{cohort, url, frequency?: hourly\|daily}`. Returns `secret` one time. |
| `POST /projects/{p}/cohort-syncs/{id}/run` | Sync now. Returns the `added` and `removed` counts. |
| `DELETE /projects/{p}/cohort-syncs/{id}` | Delete. |

MCP: `create_cohort_sync`, `list_cohort_syncs`, `run_cohort_sync`, `delete_cohort_sync`.
`delete_user_data` also removes the user id from the list of delivered members.

## Privacy

Exported files are copies. `delete_user_data` deletes the rows of a user in Vaka, but not in
files that Vaka already exported. On-demand exports expire after 7 days. You manage the data in
your own bucket (for example with a lifecycle rule).
