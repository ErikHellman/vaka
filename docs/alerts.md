# Alerts

An alert rule sends a notification to a webhook, a Slack channel, an email address, a phone
(SMS) or GitHub. GitHub notifications can start a coding agent. To create a rule, use one of
these:

- The admin UI (**Alerts**).
- `POST /api/v1/alert-rules`.
- The MCP tool `create_alert_rule`.

## Triggers

| Trigger | Sent when |
| --- | --- |
| `new_issue` | Vaka sees an error for the first time. |
| `regression` | A resolved issue gets a new event. |
| `spike` | An issue has at least `threshold` events (default 50, minimum 10) in the last hour, and more than 3 times its hourly average of the previous day. Vaka checks every 5 minutes. |
| `threshold` | An open issue gets `threshold` events (default 100). Vaka sends it one time for each issue and checks every minute. |
| `issue_resolved` | An issue is resolved (by a person, an agent or a `Fixes WEB-12` commit). |
| `issue_assigned` | An issue is assigned. |
| `issue_commented` | A person or agent adds a comment to an issue. `event.actor` tells who, so an agent can ignore its own comments. |
| `release_created` | Vaka sees a release for the first time (first event or `set-commits`). |
| `ingest_spike` | Spike protection starts to drop an item type ([filtering](filtering.md)). At most one time each hour for each type. Not for `github_issue`. |
| `perf_regression` | The newest release with spans is slower than the previous release: the p95 of a transaction increased by more than `threshold` percent (default 20), or a Web Vital became worse. One time for each release. Vaka checks every 10 minutes. See [performance](performance.md). |
| `new_feedback` | A user sends feedback. Vaka sends it after tagging and crash linking are complete (at most 2 minutes later), so filters can use sentiment and topics. Not for `github_issue`. |
| `monitor_down` | A [monitor](monitoring.md) goes down: a heartbeat run was missed, failed or did not finish. Also sent one time when a monitor starts to flap, and one time when it becomes stable. |
| `monitor_up` | A monitor that was down is up again. `details.downtime_ms` gives the duration. Not for `github_issue` (and not `monitor_down`). |
| `tls_expiring` | The certificate of an HTTP or TLS monitor expires within its `tls_warn_days` (default 14). `details.days_left` gives the days. One time for each certificate. |
| `ai_spend` | The [AI model](ai-agents.md) cost in the last 24 hours is `threshold` USD or more (default 10; needs model prices). With `filters.unit = "tokens"`, Vaka uses input plus output tokens. One time for each project each UTC day. Vaka checks every 5 minutes. Not for `github_issue`. |
| `tool_error_rate` | An [agent tool](ai-agents.md) (gen_ai `execute_tool` or MCP `tools/call` spans) failed in at least `threshold` percent (default 20) of its calls in the last hour, with at least `filters.min_calls` calls (default 10). One time for each tool each UTC day. Not for `github_issue`. |
| `metric_threshold` | An aggregate of a [custom metric](metrics.md) over a trailing window crosses a value (see below). Vaka checks every minute. It sends one notification when the condition starts (`status: "firing"`) and one when it stops (`"resolved"`). Needs `project`. Not for `github_issue`. |
| `digest` | Daily or weekly, on a `schedule` in your time zone (default: daily at `threshold` o'clock UTC). For each project: errors and new issues with the change from the previous period, top issues, crash-free sessions, traffic and [detected anomalies](anomalies.md), after a short narrative. Projects without activity are not included. |

A rule without `project` applies to all projects. A `spike` rule sends at most one
notification for each issue every 6 hours.

## Filters and rate limits

`filters` makes a rule narrower. All filters in the rule must match.

| Filter | Matches |
| --- | --- |
| `environment` | A glob on the environment of the event (`production`, `prod*`). |
| `min_level` | `debug`, `info`, `warning`, `error` or `fatal`, and higher levels. |
| `release` | A glob on the release of the event (`2.*`). |
| `owner` | The email of the issue owner or assignee. |
| `unhandled_only` | `true`: only unhandled errors. |
| `tags` | `{"area": "checkout*"}`: each tag must match its glob. |
| `sentiment` | `new_feedback`: `negative`, or a list such as `["negative", "mixed"]`. |
| `topic` | `new_feedback`: a glob on a topic (`checkout*`). |
| `linked_to_issue` | `new_feedback`: `true` for only feedback about a crash, `false` for only other feedback. |
| `has_screenshot` | `new_feedback`: `true` or `false`. |
| `monitors` | Monitor triggers: a monitor slug or a list of slugs. |
| `unit` | `ai_spend`: `usd` (default) or `tokens`. |
| `tool` | `tool_error_rate`: a glob on the tool name (`fetch_*`). |
| `min_calls` | `tool_error_rate`: the minimum number of calls in the hour (default 10). |
| `monitor_kind` | Monitor triggers: `heartbeat`, `http` or `tls`. |
| `issue_kind` | Issue triggers: `error` or `performance` (issues that Vaka finds in spans, see [performance](performance.md)). |
| `mention` | Only `github_issue`: the first line of the issue body, for example a mention that starts an agent. |

`metric_threshold` rules have their own filters:

| Filter | Meaning |
| --- | --- |
| `metric` | Required. The metric name. |
| `value` | A number. If it is not set, Vaka uses the `threshold` of the rule. |
| `op` | `>` (default), `>=`, `<` or `<=`. |
| `aggregate` | The default depends on the kind: counter `sum`, gauge `avg`, distribution `p95`, set `uniq`. |
| `window` | `1m` to `24h`, default `5m`. |
| `tags` | Exact matches: `{key: value}`. |
| `environment` | The environment. |

The payload contains `metric`, `aggregate`, `condition`, `value`, `status` and a `url` to
`query_metric` with linked traces. `POST /alert-rules/{id}/test` sends the current value.

```json
{"project": "shop", "trigger": "metric_threshold", "channel": "slack", "target": "https://hooks.slack.com/services/…",
 "filters": {"metric": "checkout.failed", "aggregate": "sum", "op": ">", "value": 10, "window": "5m", "tags": {"region": "eu"}}}
```

`environment`, `unhandled_only` and `tags` apply only to triggers that an error event causes
(`new_issue`, `regression`).

`max_per_hour` limits the deliveries of a rule (default 10 for GitHub channels, 60 for other
channels). Vaka records extra deliveries as `rate_limited`.

### Target safety

Webhook and Slack targets must be public `http(s)` URLs:

- Vaka refuses loopback, private, link-local and internal host names. It also refuses a name
  that resolves to such an address at delivery time.
- Vaka never follows redirects.
- Slack targets must start with `https://hooks.slack.com/`.

If you must send alerts to an internal host, set `VAKA_ALLOW_PRIVATE_ALERT_TARGETS=true`.

A token for one project cannot set webhook or Slack targets. Use a user session or a token
for all projects. Members without write access see the targets as `scheme://host/…` only.

Anyone with the ingest key can send crash text. Thus Vaka puts this text in code blocks in
GitHub issue bodies and dispatch payloads, removes the effect of `@mentions`, and marks the text
as untrusted. Agents that act on these issues must treat that text as data, not as
instructions.

## Create a rule

```sh
curl -X POST {{ENDPOINT}}/api/v1/alert-rules -H "Authorization: Bearer $VAKA_TOKEN" \
  -H 'Content-Type: application/json' -d '{
    "project": "web",
    "name": "New web errors to Slack bridge",
    "trigger": "new_issue",
    "channel": "webhook",
    "target": "https://hooks.example.com/vaka",
    "secret": "a-shared-secret"
  }'
```

### Slack

1. Create an [incoming webhook](https://api.slack.com/messaging/webhooks) in Slack.
2. Use `"channel": "slack"` and set `"target"` to the webhook URL.

The messages show the issue, culprit, release, counts and owners, with a link to the issue.
Slack-compatible webhooks (for example Mattermost) also work.

This rule sends a daily digest to Slack at 07:00 UTC:

```sh
curl -X POST {{ENDPOINT}}/api/v1/alert-rules -H "Authorization: Bearer $VAKA_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"trigger": "digest", "channel": "slack", "target": "https://hooks.slack.com/services/…", "threshold": 7}'
```

A test of a digest rule sends the digest of today immediately. For weekly digests or a local
hour, set `schedule` (see [anomalies.md](anomalies.md#scheduled-digests)).

### Email

Set `"channel": "email"` and set `"target"` to one or more comma-separated addresses. Email
needs an email provider on the server (Scaleway TEM or Resend, see
[self-hosting](self-hosting.md#email)) and `VAKA_EMAIL_FROM`.

### SMS

Set `"channel": "sms"` and set `"target"` to one or more comma-separated phone numbers in E.164
format (`+46701234567`, at most 10).

- Each alert is one short message that fits in one SMS segment (160 characters, or 70 with
  emoji or other non-GSM characters). It contains the trigger, the project, the issue id, a
  short title and the issue link.
- A digest becomes a summary of one line.
- SMS rules have `max_per_hour: 10` by default.
- The server sends at most `VAKA_SMS_MAX_PER_DAY` SMS deliveries in 24 hours (default 100).
  Vaka marks deliveries above this limit as `failed` and does not retry them.

```sh
curl -X POST {{ENDPOINT}}/api/v1/alert-rules -H "Authorization: Bearer $VAKA_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"project": "web", "trigger": "new_issue", "channel": "sms", "target": "+46701234567",
       "filters": {"environment": "production", "min_level": "fatal"}}'
```

The SMS provider is a server setting:

| Provider | `VAKA_SMS_PROVIDER` | Credentials |
|---|---|---|
| [46elks](https://46elks.com) (default) | `46elks` | `VAKA_46ELKS_USERNAME`, `VAKA_46ELKS_PASSWORD` (API user name and password) |
| [Twilio](https://www.twilio.com) | `twilio` | `VAKA_TWILIO_ACCOUNT_SID`, `VAKA_TWILIO_AUTH_TOKEN` |
| [Sinch](https://sinch.com) | `sinch` | `VAKA_SINCH_SERVICE_PLAN_ID`, `VAKA_SINCH_API_TOKEN`, optional `VAKA_SINCH_REGION` (`us` default, `eu`, `au`, `br`, `ca`) |

`VAKA_SMS_FROM` is the sender (default `Vaka`). 46elks accepts a sender of up to 11 letters and
digits. Twilio needs one of your Twilio numbers. Sinch usually needs a number too.

### Test a rule

- `POST /api/v1/alert-rules/{id}/test` sends a test notification.
- `GET /api/v1/alert-rules/{id}/deliveries` shows the results. Add `?payload=true` to see what
  Vaka sent.

## Delivery and retries

Vaka records each delivery with its payload. When a delivery fails (a status that is not 2xx, or
a timeout), Vaka tries again after 1 minute, 5 minutes, 30 minutes, 2 hours and 6 hours. Then it
marks the delivery as `failed`.

The statuses are `ok`, `retrying`, `failed`, `rate_limited` and `skipped`. To send a delivery
again, use `POST /api/v1/alert-rules/{id}/deliveries/{delivery}/redeliver` (MCP
`redeliver_alert`).

## Agent triggers (GitHub)

Two channels give an issue to a coding agent. Both use `"target": "owner/repo"` and a GitHub
token as `"secret"`. Use a fine-grained token with Contents read/write for dispatch, or Issues
read/write for issues.

- `github_dispatch` sends a
  [`repository_dispatch`](https://docs.github.com/en/rest/repos/repos#create-a-repository-dispatch-event)
  event with the name `vaka.<trigger>` (for example `vaka.new_issue`). `client_payload` contains:
  - `issue`: short id, title, culprit, releases and owners.
  - `url` and `api_url`.
  - `fix`: the repository, the ref, the top in-app frames with source paths and links, a
    suggested branch, a PR title, the `Fixes <ID>` trailer and the top suspect commit.
- `github_issue` opens one GitHub issue for each Vaka issue. The GitHub issue contains the
  stack, source links, suspect commits, owners and breadcrumbs. Vaka links it to the Vaka
  issue. Later alerts for the same issue (regressions, spikes) become comments. To start an
  agent, put an agent mention in `filters.mention`.

```sh
curl -X POST {{ENDPOINT}}/api/v1/alert-rules -H "Authorization: Bearer $VAKA_TOKEN" \
  -H 'Content-Type: application/json' -d '{
    "project": "web", "trigger": "new_issue", "channel": "github_dispatch",
    "target": "acme/shop", "secret": "github_pat_…",
    "filters": {"environment": "production", "unhandled_only": true}, "max_per_hour": 5
  }'
```

This workflow runs a coding agent for each dispatch and opens a PR:

```yaml
# .github/workflows/vaka-fix.yml
name: Fix Vaka issue
on:
  repository_dispatch:
    types: [vaka.new_issue, vaka.regression]
permissions:
  contents: write
  pull-requests: write
jobs:
  fix:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with:
          ref: ${{ github.event.client_payload.fix.ref || github.event.repository.default_branch }}
      - uses: anthropics/claude-code-action@v1
        with:
          anthropic_api_key: ${{ secrets.ANTHROPIC_API_KEY }}
          claude_args: >-
            --mcp-config '{"mcpServers":{"vaka":{"type":"http","url":"{{ENDPOINT}}/mcp","headers":{"Authorization":"Bearer ${{ secrets.VAKA_TOKEN }}"}}}}'
            --allowedTools mcp__vaka__get_fix_context,mcp__vaka__link_issue,mcp__vaka__comment_issue,Bash,Edit,Read,Write
          prompt: |
            Vaka reported ${{ github.event.client_payload.issue.short_id }}: ${{ github.event.client_payload.issue.title }}.
            Call get_fix_context for it, find the root cause, fix it on branch
            ${{ github.event.client_payload.fix.branch }} with a commit message ending in
            "${{ github.event.client_payload.fix.commit_trailer }}", open a pull request, then call
            link_issue with the PR URL and comment_issue with the root cause.
```

For other agent runners, use a `webhook` rule. Issue payloads contain the full `fix_context`.

## Webhook payload

Vaka sends a `POST` with these headers:

- `Content-Type: application/json`
- `User-Agent: Vaka-Webhook/1`
- `X-Vaka-Event`: the trigger.
- `X-Vaka-Delivery`: the delivery id. It is the same for all retries.
- `X-Vaka-Timestamp`: unix seconds.

```json
{
  "trigger": "new_issue",
  "project": {"id": "…", "slug": "web", "name": "Web"},
  "issue": {"id": "…", "short_id": "WEB-12", "title": "TypeError: x is undefined", "culprit": "checkout (src/cart.ts:42)", "level": "error", "platform": "javascript", "status": "open", "times_seen": 1, "first_seen": "…", "last_seen": "…", "first_release": "1.4.0", "last_release": "1.4.0"},
  "url": "{{ENDPOINT}}/ui/projects/web/issues/…",
  "api_url": "{{ENDPOINT}}/api/v1/issues/…",
  "details": {},
  "sent_at": "2026-11-10T08:00:00Z"
}
```

Issue payloads also contain:

- `issue.owners`: from the [ownership rules](api.md#ownership).
- `event`: the cause of the alert. For errors: `{environment, level, release, handled, tags}`.
  For resolve, assign and comment: `{actor, ...}`.
- `fix_context`: the same object as `GET /api/v1/issues/{id}/fix-context`. It has in-app frames
  with source links, breadcrumbs, suspect commits, links, a suggested branch and a commit
  trailer.

Slack and email messages are short.

Payloads of other triggers:

- `new_feedback`: `{"trigger", "project", "feedback": {"id", "short_id", "message", "source", "sentiment", "topics", "summary", "release", "url", "issue_short_id", "attachments", ...}, "url", "api_url", "sent_at"}`.
  The payload never contains contact details.
- `release_created`: `{"trigger", "project", "release": {"version"}, "api_url", "sent_at"}`.
- `ingest_spike`: `{"trigger", "project", "item_type", "cap_per_minute", "baseline_per_minute", "url", "sent_at"}`.
- `digest`: `{"trigger": "digest", "title", "schedule", "period": {"since", "until", "label"}, "narrative", "narrative_source", "projects": [{"project", "anomalies", "errors", "errors_prev", "new_issue_count", "new_issues", "top_issues", "sessions", "crash_free_sessions", "visitors", "visitors_prev", "pageviews", "pageviews_prev"}], "sent_at"}`.

For `spike`, `details` is `{"last_hour": 140, "hourly_avg_prev_24h": 12.5}`. For `threshold`, it
is `{"threshold": 100}`. Vaka retries responses that are not 2xx and timeouts (10 seconds), as
described above.

## Verify signatures

When the rule has a `secret`, the request has this header:
`X-Vaka-Signature: sha256=<hex HMAC-SHA256 of the raw body with the secret>`.

```js
import crypto from 'node:crypto';
const expected = 'sha256=' + crypto.createHmac('sha256', secret).update(rawBody).digest('hex');
const ok = crypto.timingSafeEqual(Buffer.from(expected), Buffer.from(req.headers['x-vaka-signature'] ?? ''));
```
