# Stored files and retention

Vaka keeps some data as files next to the metadata database (`VAKA_DATA_DIR/artifacts`), and in
the S3 bucket when [S3 storage](self-hosting.md) is on. Without limits, debug files fill a disk:
each build uploads new source maps or dSYMs, and they never expire.

| Files | Source | How long Vaka keeps them |
| --- | --- | --- |
| Debug files: source maps, ProGuard/R8 mappings, dSYM, ELF, PDB, Breakpad `.sym` | `POST /projects/{p}/artifacts`, `vaka upload` | `file_retention` (below) |
| Event attachments and minidumps | SDK uploads with an error | The event retention (`retention_days`), or shorter with `file_retention` |
| Feedback screenshots | Feedback widgets | The event retention |
| Session replay segments | Browser SDK | `replay_retention_days` |
| Profiles | SDKs | In ClickHouse, not as files. The event retention. |

## Settings

Each project has a `file_retention` object. Set its fields with `PATCH /projects/{p}`
(`{"file_retention": {"debug_keep_releases": 5}}`) or with the `update_project` MCP tool. This
needs write access to the project. `0` turns off a limit.

| Field | Default | Effect |
| --- | --- | --- |
| `debug_keep_releases` | `10` | Keep the debug files of this number of newest releases (ordered by their newest upload). |
| `debug_active_days` | `30` | Never delete the debug files of a release that had errors in this number of days. Thus crashes from users on old versions still symbolicate. |
| `debug_max_age_days` | `0` | Delete the debug files of releases with a newest upload that is older than this. For native files without a release, Vaka uses the upload time. |
| `debug_max_storage_mb` | `2048` | While the debug files of the project use more than this, delete the oldest releases first. |
| `debug_dedupe` | `true` | Store an identical upload only one time, and delete uploads that a newer upload of the same file replaced. |
| `attachment_max_age_days` | `0` | Delete attachments and minidumps before the event retention ends. |
| `attachment_max_storage_mb` | `1024` | While attachments use more than this, delete the oldest first. |

These rules never delete the newest release or a release that still gets errors
(`debug_active_days`). If Vaka cannot get below the storage limit without them, the cleanup stops
and reports `over_budget`.

### Duplicates

Symbolication reads only the newest upload of a file:

- for native files: for each debug id,
- for ProGuard mappings: for each release,
- for source maps: for each release and file name.

With `debug_dedupe`, Vaka deletes older uploads of the same file. A new upload with the same
content as a stored file does not store a second copy. When the content is identical for a
different release (for example a shared library), the new release points to the stored file. The
upload response contains `"deduplicated": true`, and `"duplicate": true` when Vaka recorded
nothing new.

## When it runs

The cleanup runs every hour for each project, immediately after the event retention. It also
removes files that no database row points to (an interrupted upload, a failed delete, replay
segments with expired rows) when they are older than six hours (one day for replays).

Vaka deletes database rows before their files, and removes a file only when no row refers to it.
Thus a failure can only leave an extra file, and the next run removes it.

## Check and run the cleanup

```bash
# What is stored, the settings, and what the next run would delete (pending_cleanup)
curl -H "authorization: Bearer $TOKEN" $VAKA/api/v1/projects/web/storage

# Run now; {"dry_run": true} only reports
curl -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' \
  -X POST $VAKA/api/v1/projects/web/storage/cleanup -d '{"dry_run": false}'
```

MCP: `storage_usage` and `cleanup_storage`. In MCP, `dry_run` is true by default.

By default, a project keeps at most 2 GB of debug files and 1 GB of attachments. Vaka deletes the
oldest first. `VAKA_ARTIFACT_QUOTA_MB` (default 20 GB for each project) still refuses uploads
above the quota. Thus keep `debug_max_storage_mb` below it. On a small volume, make both limits
smaller, so that all projects together fit on the volume.
