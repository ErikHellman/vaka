# Web analytics: sessions and channels

Vaka reports sessions, engagement, bounce rate and traffic channels with the GA4 definitions.
Vaka calculates all values when you query, from the analytics events that it already stores.
Thus the values also work for historical data. Time on page needs browser SDK 0.7.0 or later,
which sends `$engagement` events.

## Sessions

A session is the `session_id` of the SDK: one browser tab, which ends after 30 minutes without
activity.

- Vaka groups events without a session id (older SDKs, plain HTTP) for each visitor and day.
- Only sessions with at least one pageview or screen view count.

| Metric | Definition |
| --- | --- |
| `sessions` | Sessions with an event in the window that matches the filters. |
| `engagement_rate` | Engaged sessions / sessions. A session is engaged with 10 s or more of engagement, 2 or more pages, or a completed [goal](api.md#product-analytics). |
| `bounce_rate` | 1 - `engagement_rate` |
| `avg_session_duration_s` | The average time from the first to the last event of a session. The last `$engagement` event closes the session. |
| `pages_per_session` | Pageviews and screen views / sessions. |
| `avg_engagement_time_s` | Engaged time / visitors. |
| `avg_time_on_page_s` | Engaged time on a page / its pageviews (on `path` breakdowns). |

- `analytics_summary` returns these metrics for the window and the previous period.
- `analytics_timeseries` returns them for each bucket (by session start).
- `analytics_breakdown` returns them for each value of a session dimension.

## Session dimensions

`channel`, `referrer` (`source`), `referrer_url`, `utm_source`, `utm_medium`, `utm_campaign`,
`utm_term`, `utm_content`, `entry_page` and `exit_page` belong to the session. Vaka gives a
session the channel, referrer and UTM tags of its first page. Thus the pages that a visitor sees
after arriving from Google count for Organic Search, not Direct.

- A breakdown by a session dimension sorts the values by visitors and adds the session metrics.
- A filter on a session dimension keeps all events of the matching sessions.
  `filter=channel:Organic Search` counts all pageviews of visits that came from search.
- A filter on a different dimension (`path:/pricing`) keeps the sessions that have a matching
  event. Vaka calculates the session metrics over the full session.
- Funnel steps and revenue breakdowns use the `channel` of each event.

```sh
curl -H "Authorization: Bearer $VAKA_TOKEN" \
  "{{ENDPOINT}}/api/v1/projects/web/analytics/breakdown?dimension=channel&since=30d"
```

## Channels

Vaka checks the rules from the top. The first rule that matches wins. A host also matches its
subdomains.

| Channel | Rule |
| --- | --- |
| Direct | No referrer, no UTM tags and no ad click id. |
| Paid Search | A search engine source with a paid medium (`cpc`, `ppc`, anything with `cp`, `paid*`, `retargeting`), or a `gclid`, `gbraid`, `wbraid`, `msclkid` or `dclid` in the URL. |
| Paid Social | A social source with a paid medium. |
| Display | `utm_medium` is `display`, `banner`, `expandable`, `interstitial` or `cpm`. |
| Paid Other | A different paid medium. |
| Affiliates | `utm_medium` is `affiliate`. |
| Email | `utm_source` or `utm_medium` contains `email`, `e-mail` or `newsletter`, or a webmail referrer (Gmail, Outlook, Yahoo Mail, Proton Mail, Fastmail, HEY...). |
| AI Assistants | ChatGPT, Perplexity, Claude, Gemini, Copilot, Mistral, DeepSeek, Grok and similar, by referrer or `utm_source` (ChatGPT adds `utm_source=chatgpt.com`). |
| Organic Search | A search engine referrer (Google, Bing, DuckDuckGo, Yahoo, Yandex, Baidu, Ecosia, Brave, Kagi, Startpage, Qwant...) or source, or `utm_medium=organic`. |
| Organic Social | A social referrer or source (Facebook, Instagram, X/t.co, LinkedIn, Reddit, YouTube, Bluesky, Mastodon, Threads, Hacker News...) or a social medium. |
| Referral | A different referrer, or `utm_medium` `referral`, `app` or `link`. |
| Unassigned | UTM tags that match no rule. |

AI Assistants is not a GA4 channel. GA4 counts that traffic as Referral. The lists are in
`crates/vaka-server/src/channels.rs`.

## Engagement events

The browser SDK measures the time that each page is visible and has focus. It sends this time as
a `$engagement` event (`props.engaged_ms`) when the page is hidden or the app navigates. One
report is at most 30 minutes. To turn it off, set `engagement: false` (script tag:
`data-engagement="false"`). Other SDKs and the HTTP API can send the same event:

```json
{"type": "event", "name": "$engagement", "url": "https://example.com/pricing", "session_id": "...", "props": {"engaged_ms": 12000}}
```

Vaka stores engagement events with the type `engagement` and does not count them as events.
