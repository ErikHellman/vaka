# Session replay

Session replay records what happened on a web page so you can watch a crash afterwards, and so
agents can read the steps that led to it. The browser SDK records the page with
[rrweb](https://github.com/rrweb-io/rrweb): a snapshot of the DOM plus every change, click,
scroll and input. It is not a video, so recordings are small (typically 20-100 KB per minute
compressed).

Replay is off until you turn it on in two places: the project (privacy switch) and the SDK.

## 1. Turn it on for the project

In the admin UI open the project, tick **Accept session replays** and pick a replay retention
(default 30 days, never longer than the project's retention). Or, as an admin:

```sh
curl -X PATCH -H "Authorization: Bearer $VAKA_TOKEN" -H 'content-type: application/json' \
  {{ENDPOINT}}/api/v1/projects/web -d '{"replay_enabled": true, "replay_retention_days": 30}'
```

(`update_project` over MCP takes the same fields with an admin token.) Until it is on, the server
answers uploads with 403 and the SDK stops recording for that session.

## 2. Start recording in the app

The recorder is a separate module (about 26 KB gzipped) so pages without replay don't load it:

```ts
import * as Vaka from '@hellsoft/vaka-browser';
import { startReplay } from '@hellsoft/vaka-browser/replay';

Vaka.init({ key: '{{KEY}}', endpoint: '{{ENDPOINT}}', release: '1.4.0' });
startReplay(); // defaults: only sessions with an error are uploaded
```

Script tag, after `vaka.js`:

```html
<script defer src="{{ENDPOINT}}/sdk/vaka-replay.js"></script>
```

with optional `data-session-sample-rate`, `data-error-sample-rate`, `data-mask-all-text="false"`,
`data-block-media="false"` and `data-auto="false"` (then call `VakaReplay.startReplay()`).

| Option | Default | Meaning |
| --- | --- | --- |
| `errorSampleRate` | `1` | Share of sessions that keep the last 60 s in memory and upload it when an error is captured, then record the rest of the session |
| `sessionSampleRate` | `0` | Share of sessions recorded and uploaded in full from the start (for UX research) |
| `maskAllText` | `true` | Replace all text with `*`; reveal parts with `data-vaka-unmask` |
| `blockMedia` | `true` | Don't record images, video, audio, canvas and iframes (shown as empty boxes) |
| `maxMinutes` | `60` | Longest recording per session |

`stopReplay()` stops, `flushReplay()` uploads the buffer now (as if an error happened) and
`replayId()` returns the id, which is the session id.

A replay follows the session across page loads of the same tab and ends with it (30 minutes
without activity). Segments are sent every 10 seconds, gzipped, to `POST /ingest/v1/replay`.

### What is masked

- **Inputs:** always masked, hidden inputs (CSRF tokens) included. `data-vaka-unmask` on a field (or a parent) shows its value, except
  for passwords, email and phone fields, and fields whose name or autocomplete looks like a
  password, card, CVC, token or one-time code.
- **Text:** masked unless `maskAllText: false`. With masking on, `data-vaka-unmask` reveals an
  element and its children; with it off, `data-vaka-mask` hides an element.
- **Media:** blocked by default. `data-vaka-block` removes any element from the recording.
- **Server side:** when the project scrubs data (the default), emails, card numbers and secrets
  in the recorded text, URLs and attributes are filtered before storage.
- **Not masked:** other attribute values (`title`, `alt`, `placeholder`, `aria-label`, link
  `href`s). Keep personal data out of them, or put `data-vaka-block` on the element.

Tip: unmask navigation, buttons and headings (`<nav data-vaka-unmask>`), so the action log reads
`click button "Checkout"` instead of `click button "***"`.

## Watching a replay

The [Vaka dashboard](https://github.com/ErikHellman/vaka-dashboard) has a **Replays** page and a
*Watch replay* button on issues, which starts a few seconds before the error.

Players can also fetch the raw rrweb events with a read-write token:
`GET /api/v1/projects/{p}/replays/{id}/events` (one JSON array, gzip if accepted) or per segment
`GET .../segments/{n}` (gzipped JSON array). Any rrweb-compatible player (`@rrweb/replay`,
`rrweb-player`) can play them.

## For agents

Agents read replays as text instead of video:

| MCP tool | REST | What |
| --- | --- | --- |
| `list_replays` | `GET /projects/{p}/replays` | Replays with duration, pages, clicks, rage/dead clicks and errors. Filters: `issue`, `user_id`, `session_id`, `release`, `url`, `has_errors`, `rage_clicks`, `min_duration_s`, `since`, `until`, `limit` |
| `get_replay` | `GET /projects/{p}/replays/{id}` | Summary, issues hit, and the action log (`from_s`, `limit`) |
| `get_replay_snapshot` | `GET /projects/{p}/replays/{id}/snapshot?at=` | The page at a moment as an indented DOM outline; `at` = seconds, `error` or `end` |

An action log looks like this:

```
00:00.0 page https://shop.example.com/checkout
00:01.5 type into input "email" (input#email[name=email][type=email]) (15 chars)
00:01.6 click button "Pay now" (button#pay.btn.primary)
00:01.6 POST /api/orders → 500
00:01.6 error TypeError: order is undefined (WEB-12)
00:02.2 rage click (3x) div "Payment failed" (div)
```

Typed values are never shown, only their length. `get_fix_context` includes `replay.repro_steps`
(the last steps before the error) when a replay covers the issue's latest event, and session
timelines include the session's `replay`.

## Retention and deletion

Replays are deleted after the replay retention (default 30 days). `DELETE
/api/v1/projects/{p}/users/{user_id}` and `delete_user_data` delete every replay the user appears
in. Files live in the artifact directory (`replays/`) and in S3 when configured.

## Limits

4 MB compressed and 32 MB uncompressed per segment, 1000 segments per replay, 60 segments per
minute per address and project. Only browsers are supported today; Android and iOS are planned.
