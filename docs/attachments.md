# Event attachments and minidumps

An app can upload files with an error event: the end of a log file, a configuration file, or a
small data file that reproduces the bug. Agents read text attachments with `get_attachment`.
Thus the question "what did the log say immediately before the crash?" needs one tool call.

## Upload

1. Send the error. It gets an `event_id`, or you can set your own UUID on the error item.
2. Send the files to `POST /ingest/v1/attachments` with the ingest key:

```sh
curl -X POST {{ENDPOINT}}/ingest/v1/attachments \
  -H "X-Vaka-Key: $VAKA_KEY" \
  -F event_id=1f0c7c4e-5b6a-4a39-9a43-0d9e8f6e2b11 \
  -F "file=@/var/log/myapp/app.log;type=text/plain" \
  -F "file=@config.json;type=application/json"
```

- `event_id` (required) is the UUID of the error event. The files can arrive before Vaka has
  processed the event. Vaka links them when the event arrives. If the event does not arrive in
  one day, Vaka drops the files.
- Vaka stores each part that has a file name. Vaka ignores text fields other than `event_id`.
- Limits: 10 MB for each file (`VAKA_ATTACHMENT_MAX_MB`), 20 files for each event, and 500 MB for
  each project each hour (`VAKA_ATTACHMENT_MB_PER_HOUR`). Above the hourly limit, Vaka returns
  `429`.
- On success, Vaka returns `202` with
  `{"event_id", "attachments": [{"id", "name", "size", "content_type"}]}`.

Send only the necessary data. For example, keep only the last few hundred lines of a log.

## Read

- `get_event` and `get_issue` (on `latest_event`) list the `attachments` of the event. `get_issue`
  also has `attachments: {count, recent}` for all events of the issue.
- MCP `list_attachments` or REST `GET /api/v1/projects/{p}/attachments` list attachments
  (filters: `event_id`, `issue`, `kind`).
- MCP `get_attachment` or REST `GET /api/v1/attachments/{id}` return the metadata and, for text
  files, the content. Vaka cuts long files to `max_bytes` (default 64 KB, maximum 1 MB):
  - `part=tail` (default) keeps the end. Logs end at the crash.
  - `part=head` keeps the start.
- `GET /api/v1/attachments/{id}/download` returns the raw bytes, always as a download.

A file is text when it is valid UTF-8 and has no NUL bytes. All other files are binary. You can
only download binary files.

## Native crash minidumps

Apps that crash in native code (C, C++, Rust, Electron, Qt, games) can send minidumps. Vaka
accepts dumps from Crashpad, Breakpad, the Electron `crashReporter` and other writers of the
`MDMP` format. Set the upload URL of the crash reporter to:

```
{{ENDPOINT}}/ingest/v1/minidump?key=<ingest key>
```

The endpoint accepts the standard Breakpad and Crashpad upload form:

- `upload_file_minidump`: the dump. Any file part that starts with `MDMP` also works. The
  maximum size is 50 MB (`VAKA_MINIDUMP_MAX_MB`). Vaka accepts gzip bodies
  (`Content-Encoding: gzip`).
- Text fields are annotations. `release` (or the Crashpad fields `prod` and `ver`, which give
  `prod@ver`), `environment`, `user_id`, `session_id` and `event_id` go into the event. Other
  fields become tags. Crashpad simple annotations in the dump also become tags.
- Vaka stores other file parts as attachments of the same event.
- The response is `200` with the event id as plain text. Crashpad keeps this value as the report
  id.

Vaka stores the dump. Within a few seconds, it does a stack walk of the thread that crashed and
creates a usual fatal error event with that id:

- The exception type is the crash reason (`EXCEPTION_ACCESS_VIOLATION_READ`,
  `SIGSEGV / SEGV_MAPERR`, ...).
- `frames[0]` is the crash location.
- The debug images of the event are the loaded modules.

The event goes into issues, alerts and release health like other crashes. The dump is an
attachment with `kind: minidump`. If Vaka cannot do the stack walk, the event still arrives (type
`Minidump`), and the attachment shows `processing_error`.

### Symbols

Upload the debug files of each build with `vaka upload debug-files` (or
`POST /api/v1/projects/{p}/artifacts` with `kind=native`):

- Breakpad `.sym` files (from `dump_syms`) give function names and lines. Their `STACK CFI` and
  `STACK WIN` records give the best stack walks for frames without frame pointers.
- ELF debug files, dSYMs and PDBs symbolicate frames by address, as for other native crashes.

Without debug files, the stack walk uses frame pointers and stack scanning. Then the frames show
only addresses and module names. You can upload symbols later: Vaka symbolicates events again
when you read them.

## Privacy

- When the project has scrubbing on (the default), Vaka scrubs text attachments before it stores
  them, like error messages. It masks secrets, bearer tokens, `password=...`, card numbers and
  email addresses. Vaka stores binary files as they are.
- Attachments follow the retention of the project. `delete_user_data` deletes them with the user
  of the event.
- Vaka stores the files in the artifact directory. When `VAKA_S3_BUCKET` is set, it also stores
  them in the bucket.
- The app writes the attachment content, and anyone with the ingest key can send it. Treat it as
  untrusted data.
