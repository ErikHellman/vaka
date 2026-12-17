# Filtering, sampling and spike protection

Per project, Vaka can drop data at ingest before it is stored: inbound filters for noise, server-side
sample rates for high-volume data, and spike protection against sudden floods. Every item's outcome
is counted, so "why is data missing?" has an answer.

Agents: `get_ingest_settings`, `update_ingest_settings` and `ingest_stats` (see [MCP](mcp.md)).
REST: `GET`/`PATCH /api/v1/projects/{p}/ingest/settings` and `GET /api/v1/projects/{p}/ingest/stats`.

Dropped items are reported to SDKs as accepted, so they are not retried. Settings apply to the
batch ingest API and OTLP traces within 30 seconds; OTLP logs are not filtered.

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

`PATCH` (or `update_ingest_settings`) changes only what you send: fields inside `filters` and
`spike_protection` are merged, `sample_rates` is replaced whole.

### Inbound filters

| Filter | Drops |
| --- | --- |
| `releases`, `environments` | Items whose release or environment (default `production`) matches a glob |
| `error_messages` | Errors whose exception value, message, or `Type: value` matches a glob |
| `error_types` | Errors whose exception type matches a glob |
| `ip_ranges` | Items from these client address ranges (CIDRs) |
| `localhost` | Items from a loopback address or a `localhost` page URL (also self-hosted backends on the same machine) |
| `legacy_browsers` | Items from Internet Explorer, EdgeHTML, Chrome/Firefox before 70, Safari before 12, Opera before 50 |
| `browser_extensions` | Errors from `chrome-extension://`-style frames and well-known extension noise |
| `web_crawlers` | Errors, spans and other item types from bots too (see [Bots](#bots)) |
| `allowed_hostnames` | When not empty, items from pages whose host matches none of these globs |
| `blocked_hostnames` | Items from pages whose host matches a glob |
| `preview_deployments` | Items from preview and branch deploy hosts: `*--*.netlify.app`, `*-git-*.vercel.app`, `*.*.pages.dev`, `*-pr-*.onrender.com` |
| `blocked_user_agents` | Items whose user agent matches a glob |
| `allowed_user_agents` | Nothing: a matching user agent is never treated as a bot or blocked (for your own synthetic tests) |

Host rules use the page URL an item carries (`url`, or `request.url` on errors). Items without one,
such as backend and mobile items, are never dropped by host.

Globs are case-insensitive: `*` matches any text, `?` one character.

### Bots

Automated browsers run your page's JavaScript like a visitor, so they would show up as pageviews.
Vaka classifies each request and, by default, drops analytics events, sessions and replays from
every bot class:

| Class (`bots.<class>`) | Reason in `ingest_stats` | Examples |
| --- | --- | --- |
| `automation` | `bot_automation` | Headless Chrome, Puppeteer, Playwright, Selenium, Cypress; or the browser SDK saw `navigator.webdriver` |
| `preview_renderer` | `bot_preview_renderer` | Netlify and Vercel deploy screenshots, prerender services |
| `performance_audit` | `bot_performance_audit` | Lighthouse, PageSpeed Insights, WebPageTest, GTmetrix |
| `link_unfurler` | `bot_link_unfurler` | Slack, Discord, X, LinkedIn, Facebook, Telegram, WhatsApp previews |
| `monitor` | `bot_monitor` | UptimeRobot, Pingdom, Checkly, Datadog Synthetics, Better Stack |
| `crawler` | `web_crawler` | Search engines, SEO tools, AI crawlers ([crawler-user-agents](https://github.com/monperrus/crawler-user-agents) list, refreshed monthly) |

Crawlers are dropped from web analytics events only (as before). Errors, spans and the other item
types from bots are dropped only when `web_crawlers` is on. Turn a class off to keep it, e.g.
`{"filters": {"bots": {"monitor": false}}}` (classes you don't send stay on).

The browser SDK reports `navigator.webdriver` and other headless signs in the batch envelope
(`"client": {"automation": "webdriver"}`, or the `X-Vaka-Automation` header on other endpoints), so
automation is caught even with a normal user agent. The SDK also doesn't record replays then.

Not sure a rule is right? Set `bots_report_only: true`: bot, host and user agent matches are then
counted as `report_only` and kept. `ingest_stats.recent_filtered` lists the latest dropped user
agents and hosts (per server, in memory), so a wrong match shows within minutes.

### Sampling

`sample_rates` maps an item type to the share kept (0 to 1). Spans are sampled per trace and
analytics events per session (or visitor), so traces and journeys stay whole. Sessions can't be
sampled, since release health needs every session. Counts are not scaled up: queries see what was
kept, and `ingest_stats` shows how much was sampled out.

### Spike protection

Off by default. When on, each item type gets a per-minute cap of `multiplier` times its recent
per-minute average (about the last hour), but never below `min_per_minute`. Items over the cap are
dropped, and `ingest_spike` alert rules fire (at most once an hour per type). The
operator-wide rate limits (`VAKA_INGEST_PER_PROJECT_MINUTE`, per address) still apply on top.

## Ingest stats

`ingest_stats` returns per item type the number of items `accepted`, `filtered`, `sampled`,
`spike` (spike protection), `rate_limited`, `invalid` and `report_only`, plus `dropped_by_reason`
and `recent_filtered` (latest bot, host and user agent drops); with `interval` it also returns a
time series. Counts are written every 10 seconds and kept 90 days.
