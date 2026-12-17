# Ingest protocol (v1)

SDKs send data to `POST {{ENDPOINT}}/ingest/v1/batch`. This page is the contract every SDK
implements; any language can use it directly.

## Authentication

Send the project's ingest key (starts with `vk_`) in the `X-Vaka-Key` header. Ingest keys
are write-only and safe to embed in apps. For `navigator.sendBeacon`, which cannot set
headers, use `?key=vk_...` in the URL instead.

Optional: `X-Vaka-Sdk: name/version` on the single-kind endpoints below.

Optional: `X-Vaka-Automation: webdriver | headless` when the SDK runs in an automated browser
(the batch envelope's `client.automation` field says the same). Such items are dropped as bots;
see [Filtering](filtering.md#bots).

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
- The body is parsed as JSON regardless of `Content-Type` (so `text/plain` beacons work).
- Single-kind shortcuts accept one item or an array, without `type`:
  `POST /ingest/v1/errors`, `/ingest/v1/sessions`, `/ingest/v1/events`, `/ingest/v1/spans`,
  `/ingest/v1/metrics`.
- Custom metrics: `{"type": "metric", ...}` items in a batch, or `POST /ingest/v1/metrics`; see
  [metrics.md](metrics.md).
- Batches may also carry `{"type": "feedback", ...}` items (without screenshots); see
  [Feedback item](#feedback-item).

## Response

`202 Accepted` with `{"accepted": 3, "rejected": [{"index": 1, "error": "..."}]}`. Invalid items
are reported individually and never fail the whole batch. Other statuses:

| Status | Meaning | SDK behaviour |
| --- | --- | --- |
| 400 | Body is not JSON, or no item was valid | Drop the batch, log the `error` message |
| 401 | Missing, unknown or revoked key | Stop sending until the app restarts |
| 413 | Too many items | Split the batch |
| 429 / 503 | Queue full or temporarily unavailable | Retry with exponential backoff (max ~5 min) |

Errors always come back as `{"error": "human-readable explanation"}`.

## Common fields

Timestamps (`timestamp`, `started`) accept RFC 3339 strings (`"2026-11-10T08:00:00.123Z"`),
unix seconds (float) or unix milliseconds. Missing timestamps default to the time of receipt.

`release` should be the app version as users see it (`"2.3.1"` or `"2.3.1+45"`), and it must
match the `release` used when uploading debug files. `environment` defaults to `production`.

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

- **Frames are ordered crash site first**: `stacktrace[0]` is where the error was raised.
- `exceptions` is the cause chain, outermost first. A single `exception` object is also accepted.
- Mark library/framework frames `in_app: false`. Grouping uses the top in-app frames.
- Breadcrumbs: send at most the last 100, each `{timestamp, category, type?, level, message, data?}`.
  Use the categories `navigation` (`data: {from, to}`), `http` (`data: {method, url, status_code,
  duration_ms}`), `ui.click`, `console` and `lifecycle` (app foreground/background, low memory);
  common aliases (`fetch`, `xhr`, `tap`, `log`) are normalized. Send the same `session_id` on errors,
  events and session items so Vaka can rebuild the session timeline before a crash.
- Frame fields: `function`, `module` (JVM class / package), `filename`, `abs_path` (full URL or path;
  used to match JS source maps), `lineno`, `colno`, `in_app`, `instruction_addr` (native, hex string),
  `package` (native image path), `context_line`, `pre_context`, `post_context`.
- `level`: `fatal`, `error`, `warning` or `info`.

### Native crashes (iOS, Rust, C/C++)

Send raw addresses plus the loaded images; the server symbolicates with uploaded debug files.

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

- `debug_id`: Mach-O `LC_UUID`; for ELF send the GNU build id as `code_id` (hex) and the server
  derives the debug id. PE/PDB: GUID + age.
- If the SDK can already resolve function names in-process, send them in `function` as well;
  server symbolication adds file and line when debug files exist.

### ANRs and app hangs

Report a hung main thread as an ordinary error item:

- `tags.mechanism`: `"anr"` (Android, main thread blocked; default threshold 5 s) or `"hang"` (iOS, default 2 s).
- `exceptions[0].type`: `"ANR"` or `"AppHang"`; `value` like `"Application not responding for 5000 ms"`.
- `stacktrace`: the main thread's stack at detection, crash site first.
- `fatal: false`, `handled: false`. If the app is killed while hung, end that session with status `abnormal`.

Release health reports ANR/hang rates per release from these events (`anr_rate_sessions` is the
share of sessions with at least one; it needs `session_id` on the event).

### JVM / Android with R8

Send obfuscated class and method names as they appear (`module` = class, `function` = method,
`lineno`). The server deobfuscates them with the mapping uploaded for the same `release`.

### JavaScript

Send `abs_path` (the script URL), `lineno` and `colno` from the minified stack. The server
applies the source map uploaded for that file and `release`.

## Session item (release health)

```json
{"type": "session", "session_id": "uuid", "status": "ok", "started": "...", "timestamp": "...",
 "duration_ms": 5400, "errors": 0, "release": "2.3.1", "environment": "production",
 "user_id": "optional", "anon_id": "random-install-id"}
```

- Send an update when a session starts (`status: "ok"`), and when it ends: `exited` (normal),
  `crashed` (the app crashed), `errored` (handled errors happened), or `abnormal` (killed, ANR).
- Updates for the same `session_id` replace earlier ones. A crash on the previous run is reported
  on the next launch as a `crashed` update for that previous session.
- Mobile: a session starts when the app comes to the foreground and ends after 30 seconds in the
  background.

## Event item (analytics)

```json
{"type": "event", "name": "pageview", "url": "https://example.com/pricing?utm_source=hn",
 "referrer": "https://news.ycombinator.com/", "props": {"plan": "pro"}}
```

- `name`: `pageview` (web), `screen_view` (mobile, with `screen`), or any custom event name.
- Web: `url` and `referrer`; the server derives path, hostname, UTM tags, browser, OS and device
  from the URL and `User-Agent`, and country from the IP (the IP itself is never stored).
- Mobile: `screen`, `device`, `release`, and `anon_id` (a random id generated on install and kept
  in app storage; it is hashed server-side before storage).
- `props`: flat string/number/bool values, at most 64 keys.
- `user_id` only after the app calls `identify()` (opt-in).
- `groups`: accounts the event belongs to, `{"company": "acme"}`. User and group profiles
  (`user`, `group` and `identify` items) are described in [people](people.md).

## Feature flags

Error, session and event items accept `flags`: the flag values the app used, e.g.
`{"new_checkout": "one_page", "beta": "false"}` (at most 32). Evaluate them with
`POST /ingest/v1/flags` `{"distinct_id", "user_id"?, "environment"?, "properties"?}`; see
[flags.md](flags.md).

## Span item (performance)

```json
{"type": "span", "trace_id": "4bf92f3577b34da6a3ce929d0e0e4736", "name": "GET /api/carts/123",
 "op": "http.server", "start_timestamp": 1794564000.0, "duration_ms": 250, "http": {"status_code": 200}}
```

See [performance.md](performance.md) for all fields. Error items may carry `trace_id`.

## Profile item (profiling)

Sampled call stacks, in `POST /ingest/v1/profiles` (20 MB per request) or a batch; pprof files go
to `POST /ingest/v1/profiles/pprof`. Frames are listed once, stacks are frame indices leaf first:

```json
{"type": "profile", "timestamp": "2026-12-04T10:00:00Z", "interval_ms": 10, "transaction": "GET /api/orders",
 "frames": [{"function": "JSON.parse"}, {"function": "loadOrders", "filename": "orders.js", "lineno": 42}],
 "stacks": [[0, 1]], "samples": [{"stack_id": 0, "count": 8}]}
```

See [profiling.md](profiling.md) for all fields.

## Feedback item

User feedback ([feedback.md](feedback.md)), sent to `POST /ingest/v1/feedback` as JSON, or as
`multipart/form-data` with a `feedback` field holding the JSON followed by up to 3 image files
(PNG, JPEG or WebP, 5 MB each, 16 MB per request). Feedback without screenshots can also go in a
batch.

```json
{"id": "6b0a7c1e-…", "message": "The export button does nothing", "email": "ann@example.com",
 "event_id": "1f0c7c4e-…", "source": "crash_prompt", "url": "https://app.example.com/reports",
 "release": "2.4.0", "session_id": "…", "user_id": "u-42", "tags": {"plan": "pro"}, "flags": {"new_export": "on"}}
```

- `message` is required, at most 5000 characters. `email` and `name` are optional contact details.
- `id`: client-generated (UUID); a retry with the same id is stored once.
- `event_id`: the error event the feedback is about; Vaka links it to that event's issue.
- `issue`: an issue id or short id (`API-12`) to link instead, for feedback forwarded by a
  backend. Unknown issues and issues of other projects are ignored. `event_id` wins when both
  resolve.
- Rate limits count per client address. A backend forwarding its users' feedback should send the
  end user's address in `X-Forwarded-For`; Vaka believes it only when the backend's own address
  is in `VAKA_TRUSTED_PROXIES` (private ranges by default).
- `source`: `widget`, `crash_prompt` or `api` (default). Mobile apps send `screen` instead of `url`.
- Also accepts the common fields: `timestamp`, `release`, `environment`, `platform`, `anon_id`,
  `device`.
- `202` returns `{"id", "short_id"}`. `429` means the per-IP or per-session hourly limit was hit;
  don't retry it automatically.

## Attachments

Files for an error event (logs, config) go to `POST /ingest/v1/attachments` as
`multipart/form-data` with an `event_id` field and file parts: see [attachments](attachments.md).

## Minidumps

Native crash dumps from Crashpad, Breakpad or Electron's `crashReporter` go to
`POST /ingest/v1/minidump?key=...` in the Breakpad upload form (`upload_file_minidump` part plus
annotation fields). Vaka stack-walks them into fatal error events: see
[attachments](attachments.md#native-crash-minidumps).

## Privacy guarantees

- Web visitors are counted with a daily rotating salted hash of IP + User-Agent + project; the salt
  is deleted after a day, so visitors cannot be tracked across days.
- Error payloads are scrubbed of passwords, tokens, emails and card numbers (configurable).
- See [privacy.md](privacy.md).

## OpenTelemetry

Backend services can send OTLP/HTTP traces and logs instead: see [opentelemetry.md](opentelemetry.md).

## Replay segment

Session replay recordings ([replay.md](replay.md)) go to `POST /ingest/v1/replay` (key in the
`X-Vaka-Key` header or `?key=`), as JSON or gzipped JSON (detected by its magic bytes, so
`Content-Encoding` is not needed). The project must have replay enabled, otherwise the answer is
403. At most 4 MB compressed per request.

```json
{"replay_id": "<session id>", "session_id": "<session id>", "segment": 0, "trigger": "error",
 "release": "2.4.0", "environment": "production", "user_id": "u-42",
 "events": [{"type": 4, "timestamp": 1794564000000, "data": {"href": "https://app.example.com/", "width": 1280, "height": 800}}]}
```

`events` are rrweb events. Custom events with the tags `vaka.breadcrumb`, `vaka.error`
(`{event_id, type, value}`), `vaka.rage_click` and `vaka.dead_click` feed the action log.
