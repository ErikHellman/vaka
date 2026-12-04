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
    "web_crawlers": false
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
| `web_crawlers` | Errors and spans from crawlers (analytics events from crawlers are always dropped) |

Globs are case-insensitive: `*` matches any text, `?` one character.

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
`spike` (spike protection), `rate_limited` and `invalid`, plus `dropped_by_reason`; with
`interval` it also returns a time series. Counts are written every 10 seconds and kept 90 days.
