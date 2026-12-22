# Session replay

Session replay records what happened on a web page. You can watch a crash after it occurred, and
agents can read the steps that caused it. The browser SDK records the page with
[rrweb](https://github.com/rrweb-io/rrweb): a snapshot of the DOM and each change, click, scroll
and input. It is not a video. Thus recordings are small (usually 20-100 KB for each minute,
compressed).

Replay is off until you turn it on in two places: the project (a privacy switch) and the SDK.

## 1. Turn it on for the project

1. In the admin UI, open the project.
2. Select **Accept session replays**.
3. Select a replay retention (default 30 days). It cannot be longer than the retention of the
   project.

Or, as an admin:

```sh
curl -X PATCH -H "Authorization: Bearer $VAKA_TOKEN" -H 'content-type: application/json' \
  {{ENDPOINT}}/api/v1/projects/web -d '{"replay_enabled": true, "replay_retention_days": 30}'
```

`update_project` (MCP) accepts the same fields with an admin token. While replay is off, the
server answers uploads with `403`, and the SDK stops the recording for that session.

## 2. Start recording in the app

The recorder is a separate module (approximately 26 KB gzipped). Thus pages without replay do
not load it.

```ts
import * as Vaka from '@hellsoft/vaka-browser';
import { startReplay } from '@hellsoft/vaka-browser/replay';

Vaka.init({ key: '{{KEY}}', endpoint: '{{ENDPOINT}}', release: '1.4.0' });
startReplay(); // defaults: only sessions with an error are uploaded
```

With a script tag, load it after `vaka.js`:

```html
<script defer src="{{ENDPOINT}}/sdk/vaka-replay.js"></script>
```

Optional attributes: `data-session-sample-rate`, `data-error-sample-rate`,
`data-mask-all-text="false"`, `data-block-media="false"` and `data-auto="false"` (then call
`VakaReplay.startReplay()`).

| Option | Default | Meaning |
| --- | --- | --- |
| `errorSampleRate` | `1` | The share of sessions that keep the last 60 s in memory. When the SDK captures an error, it uploads them and records the rest of the session. |
| `sessionSampleRate` | `0` | The share of sessions that the SDK records and uploads completely from the start (for UX research). |
| `maskAllText` | `true` | Replace all text with `*`. Show parts with `data-vaka-unmask`. |
| `blockMedia` | `true` | Do not record images, video, audio, canvas and iframes. They show as empty boxes. |
| `maxMinutes` | `60` | The longest recording for each session. |

- `stopReplay()` stops the recording.
- `flushReplay()` uploads the buffer now (as if an error occurred).
- `replayId()` returns the id. It is the session id.

A replay follows the session across page loads in the same tab, and ends with the session (30
minutes without activity). The SDK sends segments every 10 seconds, gzipped, to
`POST /ingest/v1/replay`.

### What is masked

- **Inputs**: always masked, also hidden inputs (CSRF tokens). `data-vaka-unmask` on a field (or a
  parent) shows its value. This does not work for passwords, email and phone fields, and for
  fields with a name or autocomplete value that looks like a password, card, CVC, token or
  one-time code.
- **Text**: masked unless `maskAllText: false`. With masking on, `data-vaka-unmask` shows an
  element and its children. With masking off, `data-vaka-mask` hides an element.
- **Media**: blocked by default. `data-vaka-block` removes any element from the recording.
- **Server side**: when the project scrubs data (the default), Vaka filters emails, card numbers
  and secrets in the recorded text, URLs and attributes before it stores them.
- **Not masked**: other attribute values (`title`, `alt`, `placeholder`, `aria-label`, link
  `href` values). Do not put personal data in them, or put `data-vaka-block` on the element.

Tip: unmask navigation, buttons and headings (`<nav data-vaka-unmask>`). Then the action log
shows `click button "Checkout"`, not `click button "***"`.

## Watch a replay

The [Vaka dashboard](https://github.com/ErikHellman/vaka-dashboard) has a **Replays** page and a
*Watch replay* button on issues. The button starts a few seconds before the error.

Players can also get the raw rrweb events with a write token:

- `GET /api/v1/projects/{p}/replays/{id}/events`: one JSON array (gzip if the client accepts it).
- `GET .../segments/{n}`: one segment as a gzipped JSON array.

Any rrweb-compatible player (`@rrweb/replay`, `rrweb-player`) can play them.

## For agents

Agents read replays as text, not as video:

| MCP tool | REST | What |
| --- | --- | --- |
| `list_replays` | `GET /projects/{p}/replays` | Replays with duration, pages, clicks, rage and dead clicks, and errors. Filters: `issue`, `user_id`, `session_id`, `release`, `url`, `has_errors`, `rage_clicks`, `min_duration_s`, `since`, `until`, `limit`. |
| `get_replay` | `GET /projects/{p}/replays/{id}` | A summary, the issues, and the action log (`from_s`, `limit`). |
| `get_replay_snapshot` | `GET /projects/{p}/replays/{id}/snapshot?at=` | The page at a moment as an indented DOM outline. `at` = seconds, `error` or `end`. |

This is an example of an action log:

```
00:00.0 page https://shop.example.com/checkout
00:01.5 type into input "email" (input#email[name=email][type=email]) (15 chars)
00:01.6 click button "Pay now" (button#pay.btn.primary)
00:01.6 POST /api/orders → 500
00:01.6 error TypeError: order is undefined (WEB-12)
00:02.2 rage click (3x) div "Payment failed" (div)
```

- Vaka never shows typed values, only their length.
- `get_fix_context` includes `replay.repro_steps` (the last steps before the error) when a replay
  covers the latest event of the issue.
- Session timelines include the `replay` of the session.

## Retention and deletion

Vaka deletes replays after the replay retention (default 30 days).
`DELETE /api/v1/projects/{p}/users/{user_id}` and `delete_user_data` delete all replays that
contain the user. The files are in the artifact directory (`replays/`) and, when configured, in
S3.

## Limits

- 4 MB compressed and 32 MB uncompressed for each segment.
- 1000 segments for each replay.
- 60 segments each minute for each address and project.
- Only browsers are supported. Android and iOS support is planned.
