# Stored files and retention

Vaka keeps some data as files next to the metadata database (`VAKA_DATA_DIR/artifacts`, and in
the S3 bucket when [S3 storage](self-hosting.md) is on). Without limits, debug files are the ones
that fill a disk: every build uploads new source maps or dSYMs, and nothing ever expires them.

| Files | Where they come from | How long they are kept |
| --- | --- | --- |
| Debug files: source maps, ProGuard/R8 mappings, dSYM, ELF, PDB, Breakpad `.sym` | `POST /projects/{p}/artifacts`, `vaka upload` | `file_retention` (below) |
| Event attachments and minidumps | SDK uploads next to an error | Event retention (`retention_days`), or shorter with `file_retention` |
| Feedback screenshots | Feedback widgets | Event retention |
| Session replay segments | Browser SDK | `replay_retention_days` |
| Profiles | SDKs | Stored in ClickHouse, not as files; event retention |

## Settings

Each project has a `file_retention` object. Set any of its fields with `PATCH /projects/{p}`
(`{"file_retention": {"debug_keep_releases": 5}}`) or the `update_project` MCP tool. It needs
write access to the project. `0` turns a limit off.

| Field | Default | What it does |
| --- | --- | --- |
| `debug_keep_releases` | `10` | Keep debug files of this many newest releases (ordered by their newest upload) |
| `debug_active_days` | `30` | Never delete debug files of a release that had errors in this many days, so crashes from users on old versions still symbolicate |
| `debug_max_age_days` | `0` | Delete debug files of releases whose newest upload is older than this. Native files uploaded without a release are aged by upload time |
| `debug_max_storage_mb` | `2048` | While the project's debug files use more than this, delete the oldest releases first |
| `debug_dedupe` | `true` | Store an identical upload once, and delete uploads that a newer upload of the same file replaced |
| `attachment_max_age_days` | `0` | Delete attachments and minidumps sooner than the event retention |
| `attachment_max_storage_mb` | `1024` | While attachments use more than this, delete the oldest first |

The newest release is never deleted by these rules, and neither is a release that is still
getting errors (`debug_active_days`). If the storage budget can't be met without them, cleanup
stops and reports `over_budget`.

### Duplicates

Symbolication only reads the newest upload of a file: per debug id for native files, per release
for ProGuard mappings, and per release and file name for source maps. With `debug_dedupe`, older
uploads of the same file are deleted, and a new upload with the same content as a stored file
does not store a second copy. When the content is identical for another release (for example a
shared library), the new release points at the stored file. The upload response says
`"deduplicated": true`, and `"duplicate": true` when nothing new was recorded.

## When it runs

Cleanup runs every hour for every project, right after event retention. It also removes files
that no database row points to (an interrupted upload, a failed delete, replay segments whose
rows expired), once they are older than six hours (replays: a day).

Database rows are deleted before their files, and a file is only removed when no row refers to
it, so a failure can only leave an extra file behind, which the next run removes.

## Checking and running it

```bash
# What is stored, the settings, and what the next run would delete (pending_cleanup)
curl -H "authorization: Bearer $TOKEN" $VAKA/api/v1/projects/web/storage

# Run now; {"dry_run": true} only reports
curl -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' \
  -X POST $VAKA/api/v1/projects/web/storage/cleanup -d '{"dry_run": false}'
```

Over MCP: `storage_usage` and `cleanup_storage` (`dry_run` defaults to true there).

By default a project keeps at most 2 GB of debug files and 1 GB of attachments; the oldest go
first. `VAKA_ARTIFACT_QUOTA_MB` (default 20 GB per project) still rejects uploads past the quota,
so keep `debug_max_storage_mb` below it. On a small volume, lower both budgets so that all
projects together fit.
