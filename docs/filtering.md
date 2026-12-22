# Filtering, sampling and spike protection

For each project, Vaka can drop data at ingest, before it stores the data:

- **Inbound filters** drop noise.
- **Server-side sample rates** reduce high-volume data.
- **Spike protection** stops sudden floods.

Vaka counts the outcome of each item. Thus you can always find the answer to "why is data
missing?".

- Agents: `get_ingest_settings`, `update_ingest_settings` and `ingest_stats` (see [MCP](mcp.md)).
- REST: `GET`/`PATCH /api/v1/projects/{p}/ingest/settings` and
  `GET /api/v1/projects/{p}/ingest/stats`.

Vaka reports dropped items to SDKs as accepted, so the SDKs do not retry them. Changes to the
settings apply to the batch ingest API and to OTLP traces within 30 seconds. Vaka does not filter
OTLP logs.

## Settings

```json
{
  "filters": {
    "releases": ["0.9.*"],
    "environments": ["dev*", "local"],
    "error_messages": ["*ResizeObserver loop*", "Script error."],
    "error_types": ["ChunkLoadError"],
    "ip_ranges": ["10.0.0.0/8"],
    "localhost": false,
    "legacy_browsers": false,
    "browser_extensions": true,
    "web_crawlers": false,
    "bots": {"automation": true, "preview_renderer": true, "performance_audit": true, "link_unfurler": true, "monitor": true, "crawler": true},
    "bots_report_only": false,
    "allowed_hostnames": ["example.com", "*.example.com"],
    "blocked_hostnames": [],
    "preview_deployments": false,
    "blocked_user_agents": [],
    "allowed_user_agents": []
  },
  "sample_rates": {"span": 0.2, "event": 1.0},
  "spike_protection": {"enabled": true, "multiplier": 10, "min_per_minute": 1000}
}
```

`PATCH` (or `update_ingest_settings`) changes only the fields that you send:

- Vaka merges the fields in `filters` and `spike_protection`.
- Vaka replaces `sample_rates` completely.

### Inbound filters

| Filter | Drops |
| --- | --- |
| `releases`, `environments` | Items with a release or environment (default `production`) that matches a glob. |
| `error_messages` | Errors with an exception value, message, or `Type: value` that matches a glob. |
| `error_types` | Errors with an exception type that matches a glob. |
| `ip_ranges` | Items from these client address ranges (CIDRs). |
| `localhost` | Items from a loopback address or a `localhost` page URL. This includes self-hosted backends on the same machine. |
| `legacy_browsers` | Items from Internet Explorer, EdgeHTML, Chrome or Firefox before 70, Safari before 12, and Opera before 50. |
| `browser_extensions` | Errors from `chrome-extension://` frames (and similar) and known extension noise. |
| `web_crawlers` | Also errors, spans and other item types from bots (see [Bots](#bots)). |
| `allowed_hostnames` | When the list is not empty: items from pages with a host that matches none of these globs. |
| `blocked_hostnames` | Items from pages with a host that matches a glob. |
| `preview_deployments` | Items from preview and branch deploy hosts: `*--*.netlify.app`, `*-git-*.vercel.app`, `*.*.pages.dev`, `*-pr-*.onrender.com`. |
| `blocked_user_agents` | Items with a user agent that matches a glob. |
| `allowed_user_agents` | Nothing. Vaka never treats a matching user agent as a bot and never blocks it. Use it for your own synthetic tests. |

Host rules use the page URL of the item (`url`, or `request.url` on errors). Vaka never drops
items without a page URL by host. Backend and mobile items usually have no page URL.

Globs are not case-sensitive. `*` matches any text, and `?` matches one character.

### Bots

Automated browsers run the JavaScript of your page like a visitor. Thus they show as pageviews.
Vaka classifies each request. By default, it drops analytics events, sessions and replays from
all bot classes:

| Class (`bots.<class>`) | Reason in `ingest_stats` | Examples |
| --- | --- | --- |
| `automation` | `bot_automation` | Headless Chrome, Puppeteer, Playwright, Selenium, Cypress. Also when the browser SDK saw `navigator.webdriver`. |
| `preview_renderer` | `bot_preview_renderer` | Netlify and Vercel deploy screenshots, prerender services. |
| `performance_audit` | `bot_performance_audit` | Lighthouse, PageSpeed Insights, WebPageTest, GTmetrix. |
| `link_unfurler` | `bot_link_unfurler` | Slack, Discord, X, LinkedIn, Facebook, Telegram and WhatsApp previews. |
| `monitor` | `bot_monitor` | UptimeRobot, Pingdom, Checkly, Datadog Synthetics, Better Stack. |
| `crawler` | `web_crawler` | Search engines, SEO tools and AI crawlers (the [crawler-user-agents](https://github.com/monperrus/crawler-user-agents) list, updated each month). |

- For crawlers, Vaka drops only web analytics events (as in earlier versions).
- Vaka drops errors, spans and other item types from bots only when `web_crawlers` is on.
- To keep a class, turn it off, for example `{"filters": {"bots": {"monitor": false}}}`. Classes
  that you do not send stay on.

The browser SDK reports `navigator.webdriver` and other headless signs in the batch envelope
(`"client": {"automation": "webdriver"}`), or in the `X-Vaka-Automation` header on other
endpoints. Thus Vaka finds automation also when the user agent is normal. In this case, the SDK
also does not record replays.

If you are not sure that a rule is correct, set `bots_report_only: true`. Then Vaka counts bot,
host and user agent matches as `report_only` and keeps the items.
`ingest_stats.recent_filtered` lists the most recent dropped user agents and hosts (for each
server, in memory). Thus you can see a wrong match within minutes.

### Sampling

`sample_rates` gives the part of each item type that Vaka keeps (0 to 1).

- Vaka samples spans by trace and analytics events by session (or visitor). Thus traces and
  user journeys stay complete.
- You cannot sample sessions, because release health needs all sessions.
- Vaka does not scale up counts. Queries see the kept items, and `ingest_stats` shows how many
  items sampling removed.

### Spike protection

Spike protection is off by default. When it is on:

- Each item type gets a limit for each minute: `multiplier` times its recent average for each
  minute (about the last hour), but never less than `min_per_minute`.
- Vaka drops the items above the limit.
- `ingest_spike` alert rules send a notification (at most one time each hour for each type).

The server-wide rate limits (`VAKA_INGEST_PER_PROJECT_MINUTE`, and the limit for each address)
also apply.

## Ingest stats

For each item type, `ingest_stats` returns the number of items that were `accepted`,
`filtered`, `sampled`, `spike` (spike protection), `rate_limited`, `invalid` and `report_only`.
It also returns `dropped_by_reason` and `recent_filtered` (the most recent bot, host and user
agent drops). With `interval`, it also returns a time series. Vaka writes the counts every 10
seconds and keeps them for 90 days.

The user agents, page URLs and hosts in `ingest_stats` come from the clients. Treat them as
untrusted data.
