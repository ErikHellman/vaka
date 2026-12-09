# Web analytics: sessions and channels

Vaka reports sessions, engagement, bounce rate and traffic channels with GA4's definitions.
Everything is computed when you query, from the analytics events Vaka already stores, so it
works on historical data. Time on page needs a browser SDK newer than 0.6.1, which sends
`$engagement` events.

## Sessions

A session is the SDK's `session_id`: one browser tab, ended after 30 minutes without activity.
Events sent without a session id (older SDKs, plain HTTP) are grouped per visitor and day.
Only sessions with at least one pageview or screen view count.

| Metric | Definition |
| --- | --- |
| `sessions` | Sessions with an event in the window that matches the filters |
| `engagement_rate` | Engaged sessions / sessions. A session is engaged with 10 s or more of engagement, 2 or more pages, or a completed [goal](api.md#product-analytics) |
| `bounce_rate` | 1 - `engagement_rate` |
| `avg_session_duration_s` | Average time from a session's first to its last event (the last `$engagement` closes it) |
| `pages_per_session` | Pageviews and screen views / sessions |
| `avg_engagement_time_s` | Engaged time / visitors |
| `avg_time_on_page_s` | Engaged time on a page / its pageviews (on `path` breakdowns) |

`analytics_summary` returns these for the window and the previous period, `analytics_timeseries`
per bucket (by session start), and `analytics_breakdown` per value of a session dimension.

## Session dimensions

`channel`, `referrer` (`source`), `referrer_url`, `utm_source`, `utm_medium`, `utm_campaign`,
`utm_term`, `utm_content`, `entry_page` and `exit_page` belong to the session. A session is
attributed to the channel, referrer and UTM tags of its first page, so the pages a visitor views
after arriving from Google count for Organic Search, not Direct.

- A breakdown by a session dimension ranks values by visitors and adds the session metrics.
- A filter on a session dimension keeps every event of matching sessions:
  `filter=channel:Organic Search` counts all pageviews of visits that came from search.
- A filter on any other dimension (`path:/pricing`) keeps the sessions with a matching event, and
  session metrics are computed over the whole session.
- Funnel steps and revenue breakdowns use each event's own `channel`.

```sh
curl -H "Authorization: Bearer $VAKA_TOKEN" \
  "{{ENDPOINT}}/api/v1/projects/web/analytics/breakdown?dimension=channel&since=30d"
```

## Channels

Rules are checked from the top; the first match wins. Hosts match their subdomains too.

| Channel | Rule |
| --- | --- |
| Direct | No referrer, no UTM tags and no ad click id |
| Paid Search | A search engine source with a paid medium (`cpc`, `ppc`, anything with `cp`, `paid*`, `retargeting`), or a `gclid`, `gbraid`, `wbraid`, `msclkid` or `dclid` in the URL |
| Paid Social | A social source with a paid medium |
| Display | `utm_medium` is `display`, `banner`, `expandable`, `interstitial` or `cpm` |
| Paid Other | Any other paid medium |
| Affiliates | `utm_medium` is `affiliate` |
| Email | `utm_source` or `utm_medium` contains `email`, `e-mail` or `newsletter`, or a webmail referrer (Gmail, Outlook, Yahoo Mail, Proton Mail, Fastmail, HEY...) |
| AI Assistants | ChatGPT, Perplexity, Claude, Gemini, Copilot, Mistral, DeepSeek, Grok and similar, by referrer or `utm_source` (ChatGPT adds `utm_source=chatgpt.com`) |
| Organic Search | A search engine referrer (Google, Bing, DuckDuckGo, Yahoo, Yandex, Baidu, Ecosia, Brave, Kagi, Startpage, Qwant...) or source, or `utm_medium=organic` |
| Organic Social | A social referrer or source (Facebook, Instagram, X/t.co, LinkedIn, Reddit, YouTube, Bluesky, Mastodon, Threads, Hacker News...) or a social medium |
| Referral | Any other referrer, or `utm_medium` `referral`, `app` or `link` |
| Unassigned | UTM tags that match no rule |

AI Assistants is not a GA4 channel (GA4 counts that traffic as Referral). The lists live in
`crates/vaka-server/src/channels.rs`.

## Engagement events

The browser SDK measures the time each page is visible and focused, and sends it as a
`$engagement` event (`props.engaged_ms`) when the page is hidden or the app navigates. One report
is capped at 30 minutes. Turn it off with `engagement: false` (script tag:
`data-engagement="false"`). Other SDKs and the HTTP API can send the same event:

```json
{"type": "event", "name": "$engagement", "url": "https://example.com/pricing", "session_id": "...", "props": {"engaged_ms": 12000}}
```

Engagement events are stored with type `engagement` and are not counted as events.
