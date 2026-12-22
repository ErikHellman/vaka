# Anomalies and digests

Vaka finds unusual changes, so you do not have to examine dashboards. You can get them in three
ways:

- Ask an agent "is anything wrong?" (MCP `detect_anomalies`).
- Call the REST endpoint.
- Get a scheduled digest in Slack, email or a webhook. The digest starts with a short written
  summary.

## How detection works

Vaka compares the last window (default 24 hours) with the same window one, two, three and four
weeks earlier. Thus it compares equivalent times (a Tuesday morning with earlier Tuesday
mornings), and weekly patterns have no effect. Vaka uses only the weeks in which the project
already sent data. With less than one week of history, Vaka uses the window immediately before.

For each metric, Vaka calculates the median of the baseline windows and a robust z-score:

```
z = (current - median) / max(1.4826 × MAD, noise floor)
```

The noise floor prevents large z-scores for very small numbers:

- Counts: the square root of the count (Poisson noise) or 10% of the baseline.
- Rates: the binomial standard error.
- Latency: 10% (at least 5 ms).

Vaka reports an anomaly when |z| ≥ 3 and the change is large enough: at least 25% for counts and
latency, and a minimum absolute change for each metric.

| Metric | Reported when | Next tool |
| --- | --- | --- |
| `errors` | All errors increase (by at least 10). | `explain_spike` |
| `issue_errors` | One issue increases quickly or is new (at least 5 events). At most 10 issues. | `get_issue` |
| `crash_free_sessions` | Crash-free sessions decrease (by at least 0.5 points, with 20 or more sessions). | `release_health` |
| `release_crash_free` | A release is clearly worse than the usual rate. Not for a release that has almost all traffic. | `release_health` |
| `pageviews` / `visitors` | Traffic increases or decreases (by at least 20). | `analytics_breakdown` by referrer |
| `event_count` | One of the 30 most frequent custom events increases or decreases. At most 5 events. | `analytics_timeseries` |
| `transaction_p95` | The p95 of one of the 20 busiest transactions increases (by at least 50 ms, with 10 or more spans). | `list_slow_traces` |
| `web_vital_p75` | The p75 of LCP, INP or CLS becomes worse. | `web_vitals` |

Each anomaly has a sentence, numbers and evidence:

```json
{
  "metric": "issue_errors",
  "subject": {"issue": "WEB-41", "title": "TypeError: cart is undefined", "url": "…"},
  "direction": "up", "severity": "high", "z": 27.3,
  "current": 40, "baseline": 0, "change_pct": null,
  "sentence": "WEB-41 `TypeError: cart is undefined` is new: 40 events in the last 24 hours.",
  "evidence": {"current": 40, "baseline": [{"bucket": "1w ago", "since": "…", "value": 0}, …]},
  "next_tool": {"tool": "get_issue", "args": {"issue": "WEB-41"}}
}
```

When a release shipped during the window, the error and crash sentences tell it ("…, since
release 2.4.0 shipped 5h ago"), and the response includes `recent_release`.

## REST

```sh
curl {{ENDPOINT}}/api/v1/projects/web/anomalies?window=24h -H "Authorization: Bearer $VAKA_TOKEN"
```

`window` is 1h to 7d.

`GET /api/v1/projects/{p}/digest/preview?frequency=daily|weekly&narrative=true` returns the
digest that a digest rule sends now, with `text`. It does not send the digest.

## MCP

- `detect_anomalies` `{project, window?}`
- `preview_digest` `{project, frequency?, narrative?}`
- `create_alert_rule` and `update_alert_rule` accept `schedule` for digests.

## Scheduled digests

A digest rule (`"trigger": "digest"`) sends these items for each project:

- errors and new issues, with the change from the previous period,
- top issues,
- crash-free sessions,
- traffic,
- the detected anomalies.

A short narrative comes first. Projects without activity are not included.

Set `schedule` to select the time, in your own time zone:

```sh
curl -X POST {{ENDPOINT}}/api/v1/alert-rules -H "Authorization: Bearer $VAKA_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"project": "web", "trigger": "digest", "channel": "slack",
       "target": "https://hooks.slack.com/services/…",
       "schedule": {"frequency": "weekly", "weekday": "monday", "hour": 9, "timezone": "Europe/Stockholm"}}'
```

| Field | Default | Meaning |
| --- | --- | --- |
| `frequency` | `daily` | `daily` covers the last 24 hours. `weekly` covers the last 7 days. |
| `hour` | `8` | The local hour, 0 to 23. |
| `weekday` | `monday` | Only for `weekly`. |
| `timezone` | `UTC` | An IANA name, such as `America/New_York`. Vaka applies daylight saving time. |

Without `schedule`, Vaka sends a digest each day at `threshold` o'clock UTC (the old behavior).
A new rule waits for its first scheduled time. `POST /alert-rules/{id}/test` sends a digest
immediately.

### The narrative

You can connect Vaka to an OpenAI-compatible chat completions API (OpenAI, OpenRouter, Azure
OpenAI, a LiteLLM proxy, Ollama, vLLM, ...). Then an LLM writes the first paragraph from the
digest data. The LLM starts with the most severe change, connects related findings (for
example a new release and a lower crash-free rate) and uses only the numbers in the digest.

| Variable | Example | Meaning |
| --- | --- | --- |
| `VAKA_LLM_BASE_URL` | `https://api.openai.com/v1` | Vaka calls `POST {base}/chat/completions`. |
| `VAKA_LLM_MODEL` | `gpt-4.1-mini` | The model name that the API expects. |
| `VAKA_LLM_API_KEY` | `sk-…` | Sent as `Authorization: Bearer`. Do not set it for local servers without authentication. |

Vaka sends only the digest summary: totals, issue titles and anomaly sentences. It does not
send stack traces or user data. Without a base URL and a model, or if the call fails, Vaka makes
the narrative from the anomaly sentences. `narrative_source` in the payload tells which method
Vaka used (`llm` or `template`).
