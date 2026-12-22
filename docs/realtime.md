# Real-time data

There are four ways to get new data out of Vaka. The table starts with the most simple way.

| Need | Use |
| --- | --- |
| A dashboard that refreshes every few seconds | Poll the REST API, for example `GET /api/v1/projects/{p}/analytics/realtime`. |
| A reaction to an important event (new issue, spike, monitor down) | [Alerts](alerts.md): webhooks, Slack, email, SMS, GitHub. |
| Each new error, event or span, when Vaka stores it | The live stream: `GET /api/v1/projects/{p}/stream` (Server-Sent Events). |
| Charts in Grafana | [Grafana](grafana.md). |

Vaka writes new data to ClickHouse approximately one time each second. Thus a poll every 5 to 10
seconds is almost live.

## Polling

`GET /api/v1/projects/{p}/analytics/realtime?minutes=5` returns these values for the last
`minutes` (1 to 60): visitors, pageviews, active sessions, errors, top pages, referrers, countries
and custom events. It also returns `per_minute_last_30`.

All other endpoints in [api.md](api.md) accept `since` as `15m`, `24h`, an ISO time or epoch
milliseconds. Thus you can use any of them for a dashboard panel.

## Live stream (SSE)

```
GET /api/v1/projects/{p}/stream?types=error,event
Authorization: Bearer <token>
Accept: text/event-stream
```

| Parameter | Default | Meaning |
| --- | --- | --- |
| `types` | `error,event` | A comma-separated list: `error`, `event`, `span`. |
| `event_types` | all | The analytics event types to include: `pageview`, `screen_view`, `custom`, ... |
| `environment` | all | Only this environment. |
| `root_spans_only` | `true` | With `span`, send only the root span of each trace. |

The response is a standard `text/event-stream`. Each message is JSON:

```
event: ready
data: {"project":"web","types":["error","event"],"event_types":[],"environment":null}

event: error
data: {"event_id":"19cf…","issue_id":"7df0…","timestamp":"2026-11-16T14:03:15.695Z","level":"error","exception_type":"TypeError","exception_value":"x is undefined","release":"web@1.4.0","environment":"production",…}

event: event
data: {"event_id":"339b…","timestamp":"2026-11-16T14:03:15.694Z","type":"pageview","name":"pageview","path":"/pricing","country":"SE","browser":"Chrome",…}

event: span
data: {"trace_id":"…","name":"GET /api/cart","duration_ms":182.4,"status":"ok","http_status":200,…}

event: lagged
data: {"dropped":120}
```

- Vaka sends a message after it stores the rows. Thus, for an error,
  `GET /api/v1/projects/{p}/events/{event_id}` and `GET /api/v1/issues/{issue_id}` work
  immediately and give the full details. The stream does not contain stack frames, breadcrumbs
  or contexts.
- Vaka sends a comment line (`: ping`) every 15 seconds. This prevents proxies from closing the
  connection.
- `lagged` means that the client read too slowly and missed `dropped` messages. If you need each
  row, get the missing data with the REST API.
- There is no replay of old messages. A client that connects again gets only new data. Use REST
  with `since` to get the missing data.
- Each server accepts 200 open streams. Above that, it answers `503`.
- Read access is sufficient. Use a read-only token for the project.
- Behind nginx, turn off buffering for this path (`proxy_buffering off;`). If you do not, the
  messages arrive in groups.

### From a script

```sh
curl -N -H "Authorization: Bearer $VAKA_TOKEN" "$VAKA/api/v1/projects/web/stream?types=error"
```

### From a backend (recommended for web dashboards)

Keep the token on your server and send the stream (or numbers calculated from it) to the
browser:

```js
// Node 18+
const res = await fetch(`${VAKA}/api/v1/projects/web/stream?types=error,event`, {
  headers: { authorization: `Bearer ${process.env.VAKA_TOKEN}` },
});
const decoder = new TextDecoderStream();
let buf = "";
for await (const chunk of res.body.pipeThrough(decoder)) {
  buf += chunk;
  let i;
  while ((i = buf.indexOf("\n\n")) >= 0) {
    const block = buf.slice(0, i); buf = buf.slice(i + 2);
    const type = /^event: (.*)$/m.exec(block)?.[1];
    const data = /^data: (.*)$/m.exec(block)?.[1];
    if (type && data) handle(type, JSON.parse(data));
  }
}
```

### Directly from the browser

The browser `EventSource` cannot send an `Authorization` header. Thus read the stream with
`fetch` as above, or with a library such as `@microsoft/fetch-event-source`.

- For a page on a different origin, allow its origin with `VAKA_API_CORS_ORIGINS` (see
  [self-hosting.md](self-hosting.md)).
- All people who open the page can read the token. Do this only with a read-only token for one
  project, on an internal dashboard.

## Webhooks

Alert rules send a signed JSON payload when something happens: `new_issue`, `regression`,
`spike`, `threshold`, `issue_resolved`, `release_created`, `perf_regression`, `new_feedback`,
`monitor_down`, `monitor_up` and more. Use them for important events, not for each row. See
[alerts.md](alerts.md).
