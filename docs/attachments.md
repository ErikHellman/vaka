# Event attachments

An app can upload files next to an error event: the tail of a log file, a config file, a small
data file that reproduces the bug. Agents read text attachments inline with `get_attachment`, so
"what did the log say right before the crash?" is one tool call.

## Uploading

Send the error first (it gets an `event_id`, or set your own UUID on the error item), then post the
files to `POST /ingest/v1/attachments` with the ingest key:

```sh
curl -X POST {{ENDPOINT}}/ingest/v1/attachments \
  -H "X-Vaka-Key: $VAKA_KEY" \
  -F event_id=1f0c7c4e-5b6a-4a39-9a43-0d9e8f6e2b11 \
  -F "file=@/var/log/myapp/app.log;type=text/plain" \
  -F "file=@config.json;type=application/json"
```

- `event_id` (required): the error event's UUID. The files may arrive before the event has been
  processed; Vaka links them when it shows up, and drops files whose event never arrives within a day.
- Every part with a file name is stored. Text fields other than `event_id` are ignored.
- Limits: 10 MB per file (`VAKA_ATTACHMENT_MAX_MB`), 20 files per event, and 500 MB per project
  per hour (`VAKA_ATTACHMENT_MB_PER_HOUR`). Over the hourly budget returns `429`.
- `202` returns `{"event_id", "attachments": [{"id", "name", "size", "content_type"}]}`.

Send only what you need: trim logs to the last few hundred lines.

## Reading

- `get_event` and `get_issue` (on `latest_event`) list the event's `attachments`; `get_issue` also
  has `attachments: {count, recent}` across all the issue's events.
- MCP `list_attachments` / REST `GET /api/v1/projects/{p}/attachments` (filters `event_id`,
  `issue`, `kind`).
- MCP `get_attachment` / REST `GET /api/v1/attachments/{id}`: metadata, and for text files the
  content inline. Long files are cut to `max_bytes` (default 64 KB, max 1 MB) from the end
  (`part=tail`, the default, since logs end at the crash) or the start (`part=head`).
- `GET /api/v1/attachments/{id}/download`: the raw bytes, always served as a download.

A file is text when it is valid UTF-8 without NUL bytes; anything else is binary and is only
available as a download.

## Privacy

- When the project has scrubbing on (the default), text attachments are scrubbed like error
  messages before they are stored: secrets, bearer tokens, `password=...`, card numbers and email
  addresses are masked. Binary files are stored as sent.
- Attachments follow the project's retention and are deleted with the event's user by
  `delete_user_data`.
- Files are stored in the artifact directory and, when `VAKA_S3_BUCKET` is set, in the bucket.
- Attachment content is written by the app (anyone with the ingest key can send it): treat it as
  untrusted data.
