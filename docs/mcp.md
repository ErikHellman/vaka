# MCP server

Vaka is an MCP server. Coding agents can use it to query crashes and analytics, triage issues
and set up new projects without a dashboard.

- Endpoint: `{{ENDPOINT}}/mcp` (Streamable HTTP, stateless JSON responses)
- Auth: `Authorization: Bearer vt_...` (an [API token](api.md#authentication))
- Protocol versions: 2025-06-18, 2025-03-26, 2024-11-05

Use a **read** token for agents that only investigate. Use a **write** token for agents that
also resolve issues, write comments, create alert rules or delete user data. A write token for
all projects can also create projects.

With a read token, `tools/list` does not show the tools that change data or need write access
(the write tools below, and `list_exports`, `get_export` and `list_alert_deliveries`). If an
agent calls one of them, Vaka returns an error before the tool runs.
`detect_performance_issues` stays available for its default dry run.

## Connect

Claude Code:

```sh
claude mcp add --transport http vaka {{ENDPOINT}}/mcp --header "Authorization: Bearer vt_..."
```

Any client that takes a JSON config:

```json
{
  "mcpServers": {
    "vaka": {
      "type": "http",
      "url": "{{ENDPOINT}}/mcp",
      "headers": {"Authorization": "Bearer vt_..."}
    }
  }
}
```

## Read-only access for a team, read-write for yourself

One connector sends one credential. To give a team read access and yourself write access, use
two Vaka tokens and two connections:

1. In the Vaka admin UI, open **Tokens**. Create a token, for example `claude-team`, with the
   scope **read**, for all projects (or one project). Copy the `vt_...` value. Vaka shows it
   only one time.
   With the API: `POST /api/v1/tokens` with `{"name": "claude-team", "scope": "read"}`.
2. Create a second token for yourself, for example `my-claude-code`, with the scope **write**.
3. **Team (Claude Team or Enterprise):** an Owner opens **Organization settings > Connectors**,
   adds a custom connector with URL `{{ENDPOINT}}/mcp`, chooses **No sign-in** (or **API key**),
   and adds the request header `Authorization` with the value `Bearer vt_<read token>`
   (include `Bearer `). Then all members get Vaka with only the read tools.
4. **You:** Team plan members cannot add personal connectors in claude.ai, and all members
   share an organization connector. Thus, add your write token to Claude Code on your own
   computer (the user scope keeps it out of repositories):

   ```sh
   claude mcp add --scope user --transport http vaka-write {{ENDPOINT}}/mcp \
     --header "Authorization: Bearer vt_<write token>"
   ```

   Claude Code then shows the two servers. The organization server shows only read tools.

To stop a connector immediately, revoke its token in **Tokens**. The token list shows when each
token was last used.

## Tools

Read tools (a read token can see and call all of them):

| Tool | What it does |
| --- | --- |
| `list_projects` | Projects the token can access, with platform, retention and ingest keys |
| `get_install_instructions` | Install guide for a platform with the project's endpoint and key filled in |
| `list_issues` | Grouped errors with event and user counts in a window (`status`, `query`, `release`, `environment`, `since`, `sort`, `limit`) |
| `get_issue` | Latest event with symbolicated stack trace (`frames[0]` is the crash site), source context, breadcrumbs, tags, breakdowns, `owners` and `suspect_commits` |
| `get_fix_context` | Start here to fix a crash: in-app frames with repository source links, breadcrumbs, suspect commits, owners, linked PRs, suggested branch and `Fixes <ID>` trailer |
| `get_session_timeline` | One session in order: pageviews, screens, events, breadcrumbs, errors, crashes, feedback |
| `issue_precursors` | What users did in the minutes before an issue across sessions, with lift versus all sessions |
| `performance_summary` | Latency percentiles, throughput and error rate per transaction |
| `performance_timeseries` | Latency percentiles and throughput over time |
| `slow_endpoints` | Slowest HTTP server endpoints by p95 |
| `app_startup` | Cold and warm app start times by release |
| `web_vitals` | LCP, INP, CLS, FCP, TTFB p75 with ratings, overall and by page |
| `list_slow_traces` | Slowest individual traces |
| `get_trace` | One trace as a span tree with self time, errors and logs |
| `search_logs` | Search OpenTelemetry logs by text, severity, trace, service and release |
| `span_breakdown` | Where a transaction's time goes, by child span |
| `db_queries` | Database queries by normalized statement: count, calls per trace, p95, total time |
| `http_dependencies` | Outbound HTTP calls by host or route: volume, p95, failures |
| `cache_stats` | Cache hit rate, read latency and item size by key pattern |
| `queue_stats` | Queue throughput, processing time, failures and wait time by destination |
| `detect_performance_issues` | Run the performance issue detectors now (dry run by default) |
| `compare_release_performance` | p95 and Web Vitals regressions between two releases |
| `list_profiles` | Recent CPU profiles and profiled time per transaction ([profiling.md](profiling.md)) |
| `profile_hotspots` | Where CPU time goes: hot functions by self, in-app and total time for a transaction or release |
| `compare_profile_hotspots` | Functions whose share of CPU time grew or shrank between two releases |
| `agent_runs` | AI agent runs (one per trace with model calls): duration, agents, models, tool calls and errors, tokens, cost ([ai-agents.md](ai-agents.md)) |
| `get_agent_run` | One agent run as a readable transcript of agent, model, tool and MCP steps |
| `tool_failures` | Agent tool calls by tool: calls, errors, error rate, p50/p95, error types, example trace |
| `llm_usage` | Model tokens and cost by model, agent, provider, operation, release, service or environment, optionally over time |
| `mcp_server_summary` | MCP server traffic per method and tool / resource / prompt: calls, errors, latency, sessions |
| `get_ai_settings` | Prompt capture setting and model prices |
| `get_code_mappings` | How stack paths map to repository paths |
| `list_issue_events` | Recent individual events for an issue |
| `get_event` | One event in full |
| `search_events` | Search events by text, level, release, environment, user id or exception type |
| `release_health` | Crash-free sessions and users, sessions, errors, new issues and ANR/hang rates per release |
| `compare_releases` | Two releases side by side: new, gone and increased issues |
| `explain_spike` | Why errors went up: recent window vs baseline, ranked by issue, release, OS, device, country, exception type |
| `analytics_summary` | Visitors, pageviews, screen views, custom events and session metrics (bounce rate, session duration, pages per session), with the previous period |
| `analytics_timeseries` | Metrics per minute, hour, day, week, month or custom interval, optionally per dimension value |
| `errors_timeseries` | Errors over time, optionally per issue, release, level, ... |
| `sessions_timeseries` | Sessions and crash-free rates over time, optionally per release |
| `list_metrics` | Custom metrics the app sends: name, kind, unit, tag keys and values, series, volume |
| `query_metric` | One custom metric over time (sum, rate, avg, last, p50..p99, uniq, ...), split by a tag, with linked traces and issues |
| `analytics_breakdown` | Top values of a dimension (pages, channels, entry and exit pages, referrers, countries, browsers, events, `prop:<name>`) |
| `top_pages` | Most visited pages |
| `frustration_signals` | Rage and dead clicks by page and element selector (browser SDK autocapture), with issues whose errors followed the clicks in the same session |
| `list_event_names` | Event catalog: names, counts and property keys (use before funnels) |
| `analytics_funnel` | Conversion through 2 to 10 ordered steps within a window, with optional breakdown |
| `analytics_retention` | Day or week cohorts by first start event, and who came back |
| `analytics_paths` | Most common sequences after or before a page, screen or event |
| `analytics_revenue` | Revenue per currency from a purchase event, optionally by referrer, campaign, country... |
| `list_goals` | Saved goals with conversions, conversion rate and revenue |
| `realtime_visitors` | Traffic in the last few minutes: visitors, top pages, referrers, errors |
| `release_adoption` | Share of sessions and users per release over time |
| `list_identified_users` | Users the app identified, with activity, error counts and profile properties; filter by property ([people](people.md)) |
| `get_user` | One user's profile properties, activity (including merged anonymous events), errors and groups |
| `list_groups` | Group types in use, or groups (accounts) of a type with activity and properties |
| `get_group` | One group: properties, activity, daily trend and top users |
| `detect_anomalies` | What is unusual: errors, issues, crash rate, traffic, events, latency and Web Vitals vs the same window in earlier weeks, with a next tool for each |
| `preview_digest` | The digest a digest rule would send now, with narrative and text |
| `list_flags` / `get_flag` | Feature flags; one flag with exposure per variant |
| `flag_health` | Crash-free sessions, errors and over-represented issues per flag variant |
| `list_experiments` / `experiment_results` | Experiments; conversion per variant with uplift, CI and p-value |
| `list_cohorts` / `get_cohort` | Saved cohorts with sizes; one cohort's definition and sample members |
| `analytics_stickiness` | DAU/WAU/MAU, DAU/MAU and days active per week |
| `analytics_lifecycle` | New, returning, resurrecting and dormant people per day or week |
| `list_annotations` | Notes pinned to times (deploys, campaigns, outages) and release first-seen times; timeseries and anomaly tools include them in their window |
| `list_lookup_tables` / `get_lookup_table` | CSV lookup tables and the `lookup:<table>.<column>` dimensions they add to breakdowns, group_by, funnels and filters |
| `get_tracking_plan` | Planned events with description, owner, status, expected properties and 7-day volume |
| `tracking_plan_violations` | Unexpected events, missing expected events, deprecated events still sent, unexpected or missing properties and type mismatches ([governance](governance.md)) |
| `get_user_timeline` | One user's events, crashes and sessions, newest first |
| `get_release_commits` | Commits recorded for a release, with changed files |
| `get_ownership_rules` | The project's code ownership rules, parsed |
| `get_grouping_rules` | The project's fingerprint and stack trace rules, parsed ([grouping](grouping.md)) |
| `preview_grouping` | Which issue a stored event would join under the saved or proposed rules |
| `list_issue_fingerprints` | Fingerprints that make up an issue; which can be unmerged |
| `get_ingest_settings` | Inbound filters, sample rates and spike protection ([filtering](filtering.md)) |
| `ingest_stats` | Accepted, filtered, sampled, spike-dropped, rate-limited and invalid items per type |
| `list_feedback` | User feedback with sentiment, topics and linked issue; filters for status, sentiment, topic, release, flag, issue, user, screenshots and text ([feedback](feedback.md)) |
| `get_feedback` | One feedback item with its screenshots as images |
| `list_replays` | Session replays with duration, pages, clicks, rage/dead clicks and errors; filter by issue, user, session, release, URL ([replay](replay.md)) |
| `get_replay` | A replay as text: summary, issues hit and the action log (clicks, typing, navigation, HTTP, console, errors) |
| `get_replay_snapshot` | The page at a moment of a replay as an indented DOM outline (`at` = seconds, `error` or `end`) |
| `feedback_summary` | Feedback counts by sentiment, topic, release, flag variant, day, status, platform or source, with quotes |
| `list_attachments` | Files uploaded with error events (logs, config) and minidumps, by event or issue ([attachments](attachments.md)) |
| `get_attachment` | One attachment; text files inline (tail or head, up to 1 MB) |
| `storage_usage` | Disk space used by debug files, attachments, feedback screenshots and replays, and what the next cleanup deletes |

Write (needs a write token; read tokens don't see these):

| Tool | What it does |
| --- | --- |
| `create_project` | Create a project and its ingest key (all-project write token) |
| `update_project` | Rename a project, change its platform, or set `file_retention` for debug files and attachments (write token for the project) |
| `cleanup_storage` | Apply file retention now; `dry_run` (default true) only reports ([stored files](storage.md)) |
| `update_ai_settings` | Set model prices for cost; admins can turn prompt/completion capture on |
| `create_flag` / `update_flag` / `delete_flag` | Create, roll out, kill or retarget a feature flag |
| `create_experiment` | Save a flag + goal experiment |
| `create_cohort` / `delete_cohort` | Save or remove a behavioral cohort (usable as `{"cohort": name}` in any analytics filter) |
| `create_annotation` / `delete_annotation` | Pin a note to a time or span, with tags |
| `set_lookup_table` / `delete_lookup_table` | Upload, replace or delete a CSV lookup table keyed by a dimension ([governance](governance.md)) |
| `set_tracking_plan` | Upsert, remove or replace planned events and their properties |
| `resolve_issue` | Resolve, optionally `resolved_in_release`; a new event reopens it as a regression |
| `ignore_issue` | Ignore forever or for a duration (`ignore_for`: `24h`, `7d`) |
| `reopen_issue` | Set back to open |
| `assign_issue` | Assign to a user by email |
| `create_goal` | Save a named conversion goal (a step, optionally with a revenue property) |
| `delete_goal` | Delete a goal |
| `set_ownership_rules` | Replace the project's ownership rules (CODEOWNERS-like; see the REST docs) |
| `link_issue` | Record a PR, ticket or commit URL on an issue (do this right after opening a fix PR) |
| `set_code_mappings` | Replace the stack path → repository path mappings |
| `set_grouping_rules` | Replace the grouping rules (fingerprint rules, stack trace in-app rules) |
| `merge_issues` / `unmerge_issue` | Merge issues into one; split a merged-in fingerprint back out |
| `update_ingest_settings` | Change inbound filters, sample rates and spike protection |
| `apply_ownership_rules` | Re-apply ownership rules to open issues |
| `comment_issue` | Add a Markdown comment, e.g. root cause and a link to the fix |
| `create_monitor` / `update_monitor` / `delete_monitor` | Manage heartbeat (cron), HTTP and TLS monitors; `update_monitor` with `paused_until` pauses or resumes ([monitoring](monitoring.md)) |
| `run_monitor_check` | Run an HTTP or TLS check now, e.g. to confirm a fix |
| `create_alert_rule` | Webhook, Slack, email, SMS, GitHub repository_dispatch or GitHub issue on new issues, regressions, spikes, thresholds, resolves, assignments, comments, new releases, or a daily or weekly digest (`schedule` with a time zone); with filters and rate limits |
| `list_alert_rules` | Rules with triggers, channels and filters |
| `update_alert_rule` / `delete_alert_rule` | Change or delete a rule |
| `test_alert_rule` | Send a test notification |
| `list_alert_deliveries` | Delivery log with status, attempts and optional payloads |
| `redeliver_alert` | Send a stored delivery again |
| `update_feedback` | Set a feedback item's status, assignee, sentiment, topics or linked issue |
| `export_data` / `get_export` / `list_exports` | Export raw events, errors, sessions or spans as NDJSON or Parquet with a download link ([export](export.md)) |
| `create_export_schedule` / `list_export_schedules` / `run_export_schedule` / `delete_export_schedule` | Hourly or daily raw exports to S3-compatible storage |
| `create_cohort_sync` / `list_cohort_syncs` / `run_cohort_sync` / `delete_cohort_sync` | Send cohort joins and leaves to a webhook hourly or daily |
| `delete_user_data` | Delete all data for a user id in a project, including feedback, replays and attachments (cannot be undone) |

Read-only monitoring tools: `list_monitors` (state and uptime), `get_monitor` (recent checks and
incidents), `list_incidents`, and `get_incident`, which answers "why is it down?" with the
releases, issues, error rate and logs around the incident's start.

## Resources

- `vaka://issues/{issue}`: an issue with its latest event (id or short id like `WEB-12`)
- `vaka://projects/{project}/releases/{release}`: health for one release

## Example prompts

- "What are the top new crashes in the iOS app since yesterday's release? Fix the worst one."
- "Compare release 2.3.0 with 2.4.0 for the web project. Did crash-free sessions drop?"
- "Errors spiked in the last hour. Explain why."
- "Is anything unusual in the web app today? Dig into the worst finding."
- "Send me a weekly digest every Monday at 9 in Stockholm time."
- "Which referrers brought the most visitors to /pricing this month?"
- "Where do people drop off between the pricing page and purchase? Does it differ by country?"
- "Do users who sign up on the pro plan come back more in the following weeks?"
- "User user-123 reported a crash. What did they do just before it?"
- "How much revenue did each campaign bring in last month?"
- "How far has 2.4.0 rolled out? Is anyone still on 2.2?"
- "These five 'connection refused' issues are the same problem. Group them as one from now on and merge the existing ones."
- "Stop storing ResizeObserver errors and keep only 20% of traces." / "Why did yesterday's events drop?" (uses `ingest_stats`)
- "Who probably broke checkout in 2.4.0? Look at the suspect commits on the top new issue."
- "The nightly backup monitor is down. Why?" (uses `get_incident`).
- "Add a heartbeat monitor for our hourly sync job and text me when it misses a run."
- "Watch https://shop.example.com/health every minute and tell Slack when it's down or the certificate is about to expire."
- "Replay what the user did before WEB-42 and write repro steps." (uses `list_replays`, `get_replay`)
- "Which function got slower in the API between 2.3.0 and 2.4.0?" (uses `compare_profile_hotspots`)
- "Is checkout doing N+1 queries? Which SQL is slowest?" (uses `list_issues kind=performance`, `db_queries`)
- "Why did the support agent fail last night, and what did it cost this week?" (uses `agent_runs`, `get_agent_run`, `llm_usage`)
- "Alert me when average queue depth over 5 minutes goes above 1000." (a `metric_threshold` alert rule)
- "Which buttons do users rage-click on, and do they hit errors?" (uses `frustration_signals`)
- "Which companies on the pro plan stopped using reports this month?" (group analytics)
- "Export last week's checkout events as Parquet." (uses `export_data`)
- "How much disk do debug files use, and what would a cleanup delete?" (uses `storage_usage`, `cleanup_storage`)
- "Set up Vaka for this repository" (uses `create_project` and `get_install_instructions`).

A typical bug-fix loop: `list_issues` → `get_issue` (read the stack and breadcrumbs, open the
files at the in-app frames) → fix → `resolve_issue` with `resolved_in_release` set to the next
version → `comment_issue` with the commit or PR link.
