# Ingest protocol (v1)

SDKs send data to `POST {{ENDPOINT}}/ingest/v1/batch`. This page is the contract that all SDKs
implement. You can use it directly from any language.

## Authentication

Send the ingest key of the project (it starts with `vk_`) in the `X-Vaka-Key` header. Ingest
keys are write-only, so you can put them in apps safely. `navigator.sendBeacon` cannot set
headers. For it, put `?key=vk_...` in the URL.

Optional: `X-Vaka-Sdk: name/version` on the single-kind endpoints below.

Optional: `X-Vaka-Automation: webdriver | headless` when the SDK runs in an automated browser.
The `client.automation` field of the batch envelope has the same meaning. Vaka drops these items
as bots. See [Filtering](filtering.md#bots).

## Request

```http
POST /ingest/v1/batch
X-Vaka-Key: vk_...
Content-Type: application/json
Content-Encoding: gzip          (optional)

{
  "sdk": {"name": "vaka-android", "version": "0.1.0"},
  "items": [ {"type": "error", ...}, {"type": "session", ...}, {"type": "event", ...}, {"type": "span", ...} ]
}
```

- `client` is optional: `{"automation": "webdriver"}` (or `"headless"`) from browser SDKs that detect
  an automated browser.
- At most 1000 items and 20 MB (after decompression) per request.
- Vaka parses the body as JSON for all values of `Content-Type`. Thus `text/plain` beacons work.
- Single-kind shortcuts accept one item or an array, without `type`:
  `POST /ingest/v1/errors`, `/ingest/v1/sessions`, `/ingest/v1/events`, `/ingest/v1/spans`,
  `/ingest/v1/metrics`.
- Custom metrics: `{"type": "metric", ...}` items in a batch, or `POST /ingest/v1/metrics`; see
  [metrics.md](metrics.md).
- Batches may also carry `{"type": "feedback", ...}` items (without screenshots); see
  [Feedback item](#feedback-item).

## Response

`202 Accepted` with `{"accepted": 3, "rejected": [{"index": 1, "error": "..."}]}`. Vaka reports
each invalid item separately. An invalid item never causes the full batch to fail. Other
statuses:

| Status | Meaning | SDK behaviour |
| --- | --- | --- |
| 400 | The body is not JSON, or no item was valid. | Drop the batch and log the `error` message. |
| 401 | The key is missing, unknown or revoked. | Stop sending until the app restarts. |
| 413 | Too many items. | Split the batch. |
| 429 / 503 | The queue is full, or the server is temporarily unavailable. | Retry with exponential backoff (maximum approximately 5 min). |

Errors always have the format `{"error": "explanation for people"}`.

## Common fields

Timestamps (`timestamp`, `started`) accept RFC 3339 strings (`"2026-11-10T08:00:00.123Z"`),
unix seconds (float) or unix milliseconds. When a timestamp is missing, Vaka uses the time of
receipt.

`release` is the app version that users see (`"2.3.1"` or `"2.3.1+45"`). It must be the same as
the `release` of the uploaded debug files. The default `environment` is `production`.

## Error item

```json
{
  "type": "error",
  "event_id": "1f0c7c4e-0b1a-4b7e-9e7a-0d7b5d3f1a2b",
  "timestamp": "2026-11-10T08:00:00.123Z",
  "platform": "android",
  "level": "error",
  "fatal": false,
  "handled": true,
  "release": "2.3.1",
  "environment": "production",
  "message": "optional free-text message (used when there is no exception)",
  "exceptions": [
    {
      "type": "java.lang.IllegalStateException",
      "value": "Cart is empty",
      "module": "com.example.cart",
      "stacktrace": [
        {"function": "checkout", "module": "com.example.cart.CartViewModel", "filename": "CartViewModel.kt", "lineno": 42, "in_app": true},
        {"function": "onClick", "module": "com.example.ui.CartFragment", "filename": "CartFragment.kt", "lineno": 88, "in_app": true}
      ]
    }
  ],
  "breadcrumbs": [
    {"timestamp": "2026-11-10T07:59:58Z", "category": "navigation", "message": "Cart", "level": "info", "data": {}}
  ],
  "tags": {"flavor": "free"},
  "contexts": {"app": {"build": "45"}, "runtime": {"name": "Android", "version": "15"}},
  "user": {"id": "user-123"},
  "anon_id": "random-install-id",
  "session_id": "uuid of the current session",
  "device": {"model": "Pixel 9", "os_name": "Android", "os_version": "15", "app_version": "2.3.1"},
  "url": "https://example.com/cart",
  "debug_images": [],
  "fingerprint": ["optional", "custom", "grouping", "key"]
}
```

Rules:

- **The crash location is the first frame**: `stacktrace[0]` is where the error occurred.
- `exceptions` is the cause chain, outermost first. Vaka also accepts one `exception` object.
- Mark library and framework frames `in_app: false`. Grouping uses the top in-app frames.
- Breadcrumbs: send at most the last 100, each `{timestamp, category, type?, level, message, data?}`.
  Use the categories `navigation` (`data: {from, to}`), `http` (`data: {method, url, status_code,
  duration_ms}`), `ui.click`, `console` and `lifecycle` (app foreground/background, low memory).
  Vaka normalizes frequent aliases (`fetch`, `xhr`, `tap`, `log`). Send the same `session_id` on
  errors, events and session items. Then Vaka can make the session timeline before a crash.
- Frame fields: `function`, `module` (JVM class / package), `filename`, `abs_path` (full URL or path;
  Vaka uses it to find JS source maps), `lineno`, `colno`, `in_app`, `instruction_addr` (native, hex string),
  `package` (native image path), `context_line`, `pre_context`, `post_context`.
- `level`: `fatal`, `error`, `warning` or `info`.

### Native crashes (iOS, Rust, C/C++)

Send raw addresses and the loaded images. The server symbolicates them with uploaded debug files.

```json
"exceptions": [{"type": "EXC_BAD_ACCESS", "value": "SIGSEGV at 0x0", "stacktrace": [
  {"instruction_addr": "0x0000000104a3c1f4", "in_app": true},
  {"instruction_addr": "0x0000000104a3b0e8"}
]}],
"debug_images": [
  {"type": "macho", "debug_id": "6a8e2b3c-1f0d-3e4a-9b8c-7d6e5f4a3b2c", "code_file": "/private/var/containers/.../MyApp",
   "image_addr": "0x0000000104a20000", "image_size": 1048576}
]
```

- `debug_id`: the Mach-O `LC_UUID`. For ELF, send the GNU build id as `code_id` (hex), and the
  server calculates the debug id. PE/PDB: GUID + age.
- If the SDK can find function names in the process, also send them in `function`. Server
  symbolication adds the file and line when debug files exist.

### ANRs and app hangs

Report a blocked main thread as a usual error item:

- `tags.mechanism`: `"anr"` (Android, main thread blocked; default threshold 5 s) or `"hang"` (iOS, default 2 s).
- `exceptions[0].type`: `"ANR"` or `"AppHang"`; `value` like `"Application not responding for 5000 ms"`.
- `stacktrace`: the stack of the main thread at detection, crash location first.
- `contexts.hang` (optional): what the SDK knows about the hang, such as `duration_ms`, `recovered` and `app_active`.
  See [the Apple SDK](sdk-ios.md#behaviour).
- `fatal: false`, `handled: false`. If the system stops the app while it is blocked, end that session with the status `abnormal`.

Release health reports ANR and hang rates for each release from these events.
`anr_rate_sessions` is the share of sessions with at least one ANR. It needs `session_id` on the
event.

### JVM / Android with R8

Send obfuscated class and method names as they are (`module` = class, `function` = method,
`lineno`). The server deobfuscates them with the mapping for the same `release`.

### JavaScript

Send `abs_path` (the script URL), `lineno` and `colno` from the minified stack. The server
applies the source map for that file and `release`.

## Session item (release health)

```json
{"type": "session", "session_id": "uuid", "status": "ok", "started": "...", "timestamp": "...",
 "duration_ms": 5400, "errors": 0, "release": "2.3.1", "environment": "production",
 "user_id": "optional", "anon_id": "random-install-id"}
```

- Send an update when a session starts (`status: "ok"`), and when it ends: `exited` (normal),
  `crashed` (the app crashed), `errored` (handled errors occurred), or `abnormal` (stopped by the
  system, ANR).
- An update for a `session_id` replaces the earlier updates. The SDK reports a crash of the
  previous run on the next launch, as a `crashed` update for that previous session.
- Mobile: a session starts when the app comes to the foreground. It ends after 30 seconds in the
  background.

## Event item (analytics)

```json
{"type": "event", "name": "pageview", "url": "https://example.com/pricing?utm_source=hn",
 "referrer": "https://news.ycombinator.com/", "props": {"plan": "pro"}}
```

- `name`: `pageview` (web), `screen_view` (mobile, with `screen`), or any custom event name.
- Web: `url` and `referrer`. The server gets the path, host name, UTM tags, browser, OS and
  device from the URL and the `User-Agent`, and the country from the IP address. Vaka never stores
  the IP address.
- Mobile: `screen`, `device`, `release`, and `anon_id`. `anon_id` is a random id that the SDK
  makes at installation and keeps in app storage. The server hashes it before storage.
- `props`: flat string, number or boolean values, at most 64 keys.
- `user_id`: only after the app calls `identify()` (opt-in).
- `groups`: the accounts of the event, `{"company": "acme"}`. [People](people.md) describes user
  and group profiles (`user`, `group` and `identify` items).

## Feature flags

Error, session and event items accept `flags`: the flag values that the app used, for example
`{"new_checkout": "one_page", "beta": "false"}` (at most 32). To evaluate flags, use
`POST /ingest/v1/flags` `{"distinct_id", "user_id"?, "environment"?, "properties"?}`. See
[flags.md](flags.md).

## Span item (performance)

```json
{"type": "span", "trace_id": "4bf92f3577b34da6a3ce929d0e0e4736", "name": "GET /api/carts/123",
 "op": "http.server", "start_timestamp": 1794564000.0, "duration_ms": 250, "http": {"status_code": 200}}
```

For all fields, see [performance.md](performance.md). Error items can have `trace_id`.

## Profile item (profiling)

Sampled call stacks. Send them to `POST /ingest/v1/profiles` (20 MB for each request) or in a
batch. Send pprof files to `POST /ingest/v1/profiles/pprof`. Each frame is listed one time. Stacks
are frame indices, leaf first:

```json
{"type": "profile", "timestamp": "2026-12-04T10:00:00Z", "interval_ms": 10, "transaction": "GET /api/orders",
 "frames": [{"function": "JSON.parse"}, {"function": "loadOrders", "filename": "orders.js", "lineno": 42}],
 "stacks": [[0, 1]], "samples": [{"stack_id": 0, "count": 8}]}
```

For all fields, see [profiling.md](profiling.md).

## Feedback item

User feedback ([feedback.md](feedback.md)). Send it to `POST /ingest/v1/feedback` as JSON, or as
`multipart/form-data` with a `feedback` field that holds the JSON, and up to 3 image files after
it (PNG, JPEG or WebP, 5 MB each, 16 MB for each request). You can also send feedback without
screenshots in a batch.

```json
{"id": "6b0a7c1e-…", "message": "The export button does nothing", "email": "ann@example.com",
 "event_id": "1f0c7c4e-…", "source": "crash_prompt", "url": "https://app.example.com/reports",
 "release": "2.4.0", "session_id": "…", "user_id": "u-42", "tags": {"plan": "pro"}, "flags": {"new_export": "on"}}
```

- `message` is required, at most 5000 characters. `email` and `name` are optional contact details.
- `id`: made by the client (UUID). Vaka stores a retry with the same id only one time.
- `event_id`: the error event that the feedback is about. Vaka links the feedback to the issue of
  that event.
- `issue`: an issue id or short id (`API-12`) to link to, for feedback that a backend sends. Vaka
  ignores unknown issues and issues of other projects. When both are valid, `event_id` has
  priority.
- Rate limits count for each client address. A backend that sends the feedback of its users must
  send the address of the end user in `X-Forwarded-For`. Vaka trusts this header only when the
  address of the backend is in `VAKA_TRUSTED_PROXIES` (private ranges by default).
- `source`: `widget`, `crash_prompt` or `api` (default). Mobile apps send `screen` instead of `url`.
- Vaka also accepts the common fields: `timestamp`, `release`, `environment`, `platform`,
  `anon_id`, `device`.
- `202` returns `{"id", "short_id"}`. `429` means that the hourly limit for the IP address or the
  session was reached. Do not retry it automatically.

## Attachments

Send files for an error event (logs, configuration) to `POST /ingest/v1/attachments` as
`multipart/form-data`, with an `event_id` field and file parts. See [attachments](attachments.md).

## Minidumps

Send native crash dumps from Crashpad, Breakpad or the Electron `crashReporter` to
`POST /ingest/v1/minidump?key=...` in the Breakpad upload form (an `upload_file_minidump` part and
annotation fields). Vaka makes them into fatal error events. See
[attachments](attachments.md#native-crash-minidumps).

## Privacy guarantees

- Vaka counts web visitors with a salted hash of IP + User-Agent + project. The salt changes each
  day, and Vaka deletes it after one day. Thus Vaka cannot follow visitors across days.
- Vaka removes passwords, tokens, emails and card numbers from error payloads (configurable).
- See [privacy.md](privacy.md).

## OpenTelemetry

Backend services can also send OTLP/HTTP traces, logs and metrics. See [opentelemetry.md](opentelemetry.md).

## Replay segment

Send session replay recordings ([replay.md](replay.md)) to `POST /ingest/v1/replay`, with the key
in the `X-Vaka-Key` header or in `?key=`. Send JSON or gzipped JSON. Vaka finds gzip from its magic
bytes, so `Content-Encoding` is not necessary. Replay must be on for the project. If it is not,
the response is `403`. A request can have at most 4 MB compressed.

```json
{"replay_id": "<session id>", "session_id": "<session id>", "segment": 0, "trigger": "error",
 "release": "2.4.0", "environment": "production", "user_id": "u-42",
 "events": [{"type": 4, "timestamp": 1794564000000, "data": {"href": "https://app.example.com/", "width": 1280, "height": 800}}]}
```

`events` are rrweb events. Custom events with the tags `vaka.breadcrumb`, `vaka.error`
(`{event_id, type, value}`), `vaka.rage_click` and `vaka.dead_click` go into the action log.
