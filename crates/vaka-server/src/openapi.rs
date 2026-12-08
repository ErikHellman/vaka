//! OpenAPI 3.1 description of the integration API (hand-maintained, kept small).

use serde_json::{json, Value};

fn op(summary: &str, params: &[(&str, &str, bool)], body: Option<&str>) -> Value {
    let parameters: Vec<Value> = params
        .iter()
        .map(|(name, loc, required)| json!({"name": name, "in": loc, "required": required, "schema": {"type": "string"}}))
        .collect();
    let mut v = json!({"summary": summary, "parameters": parameters, "responses": {"200": {"description": "JSON response"}, "4XX": {"description": "{\"error\": \"...\"}"}}});
    if let Some(b) = body {
        v["requestBody"] = json!({"content": {"application/json": {"schema": {"type": "object", "description": b}}}});
    }
    v
}

pub fn spec() -> Value {
    let mut v = core_spec();
    for (path, item) in crate::metrics::openapi_paths() {
        v["paths"][path] = item;
    }
    v
}

fn core_spec() -> Value {
    let p = ("p", "path", true);
    let id = ("id", "path", true);
    let since = ("since", "query", false);
    let mut spec = json!({
        "openapi": "3.1.0",
        "info": {"title": "Vaka integration API", "version": env!("CARGO_PKG_VERSION"), "description": "Query crashes, release health and analytics; triage issues. Authenticate with `Authorization: Bearer <api token>`. `p` is a project slug or id; issues accept ids or short ids like WEB-12. Times accept relative values (30m, 24h, 7d) or RFC 3339."},
        "servers": [{"url": "/"}],
        "components": {"securitySchemes": {"bearer": {"type": "http", "scheme": "bearer"}}},
        "security": [{"bearer": []}],
        "paths": {
            "/api/v1/me": {"get": op("Who am I (token or user)", &[], None)},
            "/api/v1/projects": {"get": op("List projects", &[], None), "post": op("Create project", &[], Some("{name, platform, slug?}"))},
            "/api/v1/projects/{p}": {"get": op("Get project", &[p], None), "patch": op("Update project settings (admin)", &[p], Some("{name?, retention_days?, scrub_enabled?, scrub_fields?, replay_enabled?, replay_retention_days?, file_retention?}")), "delete": op("Delete project and all its data permanently (admin user; ?confirm=<slug> required)", &[p], None)},
            "/api/v1/projects/{p}/keys": {"post": op("Create ingest key (admin)", &[p], None)},
            "/api/v1/projects/{p}/issues": {"get": op("List issues", &[p, ("status", "query", false), ("query", "query", false), ("release", "query", false), ("environment", "query", false), since, ("sort", "query", false), ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/events": {"get": op("Search error events", &[p, ("query", "query", false), ("level", "query", false), ("release", "query", false), ("environment", "query", false), ("user_id", "query", false), ("exception_type", "query", false), since, ("until", "query", false), ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/events/{event_id}": {"get": op("Get one error event", &[p, ("event_id", "path", true)], None)},
            "/api/v1/projects/{p}/releases": {"get": op("List releases", &[p], None)},
            "/api/v1/projects/{p}/releases/health": {"get": op("Release health (crash-free sessions/users)", &[p, ("release", "query", false), since], None)},
            "/api/v1/projects/{p}/releases/compare": {"get": op("Compare two releases", &[p, ("base", "query", true), ("target", "query", true)], None)},
            "/api/v1/projects/{p}/releases/{version}/commits": {"get": op("Commits recorded for a release", &[p, ("version", "path", true)], None), "put": op("Replace a release's commits (for suspect commits)", &[p, ("version", "path", true)], Some("{repository?: url, commits: [{sha, message?, author_name?, author_email?, timestamp?, files?: [path]}]}"))},
            "/api/v1/projects/{p}/ownership": {"get": op("Code ownership rules", &[p], None), "put": op("Replace code ownership rules", &[p], Some("{rules: string}"))},
            "/api/v1/projects/{p}/ingest/settings": {"get": op("Inbound filters, sample rates and spike protection", &[p], None), "patch": op("Change ingest settings (each part given replaces only its fields)", &[p], Some("{filters?: object, sample_rates?: object, spike_protection?: object}"))},
            "/api/v1/projects/{p}/ingest/stats": {"get": op("Accepted and dropped items per type and outcome", &[p, ("since", "query", false), ("until", "query", false), ("interval", "query", false)], None)},
            "/api/v1/projects/{p}/grouping": {"get": op("Grouping rules (fingerprint and stack trace rules)", &[p], None), "put": op("Replace grouping rules", &[p], Some("{rules: string}"))},
            "/api/v1/projects/{p}/grouping/preview": {"post": op("Which issue a stored event would group into under the saved or proposed rules", &[p], Some("{event_id: string, rules?: string}"))},
            "/api/v1/issues/{id}/merge": {"post": op("Merge other issues into this one", &[id], Some("{issues: string[]}"))},
            "/api/v1/issues/{id}/fingerprints": {"get": op("Fingerprints that make up an issue and which can be unmerged", &[id], None)},
            "/api/v1/issues/{id}/unmerge": {"post": op("Split a merged-in fingerprint back into its original issue", &[id], Some("{fingerprint: string}"))},
            "/api/v1/projects/{p}/ownership/apply": {"post": op("Re-apply ownership rules to open issues (all=true: also issues that already have owners)", &[p, ("all", "query", false)], None)},
            "/api/v1/projects/{p}/code-mappings": {"get": op("Code mappings (stack path prefix -> repository path)", &[p], None), "put": op("Replace code mappings", &[p], Some("{mappings: [{stack_root, source_root, repository?, default_branch?}]}"))},
            "/api/v1/issues/{id}/fix-context": {"get": op("Everything needed to fix an issue: in-app frames with source links, breadcrumbs, suspect commits, owners, links, suggested branch and commit trailer", &[id], None)},
            "/api/v1/issues/{id}/precursors": {"get": op("What users most often did in the minutes before this issue, with lift over all sessions, plus common breadcrumbs", &[id, ("minutes", "query", false), ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/sessions/{session_id}/timeline": {"get": op("A session's pageviews, screen views, events, breadcrumbs and errors in order", &[p, ("session_id", "path", true), ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/performance/timeseries": {"get": op("Latency per bucket: count, per_minute, p50..p99, avg, error rate; group_by transaction|op|release|environment|service|http_status", &[p, ("since", "query", false), ("until", "query", false), ("interval", "query", false), ("fill", "query", false), ("group_by", "query", false), ("limit", "query", false), ("environment", "query", false), ("release", "query", false), ("op", "query", false), ("transaction", "query", false)], None)},
            "/api/v1/projects/{p}/performance/summary": {"get": op("Per-transaction p50/p75/p95/p99, throughput and error rate", &[p, ("since", "query", false), ("until", "query", false), ("environment", "query", false), ("release", "query", false), ("op", "query", false), ("sort", "query", false), ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/performance/endpoints": {"get": op("Slowest HTTP server endpoints by p95", &[p, ("since", "query", false), ("until", "query", false), ("environment", "query", false), ("release", "query", false), ("min_count", "query", false), ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/performance/app-start": {"get": op("Cold and warm app start durations by release", &[p, ("since", "query", false), ("until", "query", false), ("environment", "query", false), ("release", "query", false)], None)},
            "/api/v1/projects/{p}/performance/web-vitals": {"get": op("Web Vitals (LCP, INP, CLS, FCP, TTFB) p75 with good/poor shares, overall and by page", &[p, ("since", "query", false), ("until", "query", false), ("environment", "query", false), ("release", "query", false), ("transaction", "query", false), ("by_page", "query", false)], None)},
            "/api/v1/projects/{p}/performance/traces": {"get": op("Slowest traces (root spans)", &[p, ("since", "query", false), ("until", "query", false), ("environment", "query", false), ("release", "query", false), ("op", "query", false), ("transaction", "query", false), ("min_ms", "query", false), ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/performance/breakdown": {"get": op("Where a transaction's time goes, by child span op and name", &[p, ("since", "query", false), ("until", "query", false), ("environment", "query", false), ("release", "query", false), ("transaction", "query", true), ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/performance/compare": {"get": op("p95 and Web Vitals regressions between two releases", &[p, ("base", "query", true), ("target", "query", true), ("min_count", "query", false), ("threshold", "query", false)], None)},
            "/api/v1/projects/{p}/profiles": {"get": op("Recent profiles and profiled time per transaction", &[p, since, ("until", "query", false), ("transaction", "query", false), ("release", "query", false), ("environment", "query", false), ("service", "query", false), ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/profiles/hotspots": {"get": op("Hot functions by CPU time (self, in-app self, total) for a transaction, release or the whole project", &[p, since, ("until", "query", false), ("transaction", "query", false), ("release", "query", false), ("environment", "query", false), ("service", "query", false), ("thread", "query", false), ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/profiles/compare": {"get": op("Functions whose share of CPU time grew or shrank between two releases", &[p, ("base", "query", true), ("target", "query", true), ("threshold", "query", false), since, ("transaction", "query", false), ("environment", "query", false), ("service", "query", false), ("limit", "query", false)], None)},
            "/ingest/v1/profiles": {"post": op("Profiles (ingest key): one profile item or an array", &[], Some("{profile_id?, timestamp, interval_ms?, transaction?, trace_id?, span_id?, release?, environment?, platform?, service?, frames: [{function, module?, filename?, lineno?, in_app?, instruction_addr?}], stacks: [[frame index, leaf first]], samples: [{stack_id, elapsed_ms?, thread_id?, weight_ms?, count?, transaction?, trace_id?, span_id?}], threads?: {id: {name}}, debug_images?}"))},
            "/ingest/v1/profiles/pprof": {"post": op("A pprof CPU profile (protobuf, optionally gzipped; ingest key)", &[("transaction", "query", false), ("release", "query", false), ("environment", "query", false), ("platform", "query", false), ("service", "query", false), ("trace_id", "query", false), ("profile_id", "query", false)], None)},
            "/api/v1/projects/{p}/traces/{trace_id}": {"get": op("One trace as a span tree, with errors and logs that carry its trace id", &[p, ("trace_id", "path", true)], None)},
            "/api/v1/projects/{p}/flags": {"get": op("Feature flags", &[p], None), "post": op("Create a feature flag", &[p], Some("{key, description?, enabled?, rollout?: 0-100, variants?: [{key, weight}], rules?: [{user_ids?, properties?, variant?, rollout?}], environments?: {env: bool}}"))},
            "/api/v1/projects/{p}/flags/{key}": {"get": op("One flag with exposure in the last 7 days", &[p, ("key", "path", true)], None), "patch": op("Update a flag (only given fields)", &[p, ("key", "path", true)], Some("{description?, enabled?, rollout?, variants?, rules?, environments?}")), "delete": op("Delete a flag", &[p, ("key", "path", true)], None)},
            "/api/v1/projects/{p}/flags/{key}/health": {"get": op("Crash-free sessions, errors and over-represented issues per variant", &[p, ("key", "path", true), ("since", "query", false), ("release", "query", false)], None)},
            "/api/v1/projects/{p}/flags/{key}/results": {"get": op("Conversion per variant for a goal, with uplift and significance", &[p, ("key", "path", true), ("goal", "query", true), ("control", "query", false), ("since", "query", false), ("identity", "query", false)], None)},
            "/api/v1/projects/{p}/experiments": {"get": op("Saved experiments", &[p], None), "post": op("Create an experiment", &[p], Some("{name, flag, goal, control?, description?}"))},
            "/api/v1/projects/{p}/experiments/{name}/results": {"get": op("Experiment results per variant", &[p, ("name", "path", true), ("control", "query", false), ("since", "query", false), ("identity", "query", false)], None)},
            "/api/v1/projects/{p}/logs": {"get": op("Search OTLP logs, newest first, with counts per severity", &[p, ("q", "query", false), ("severity", "query", false), ("trace_id", "query", false), ("service", "query", false), ("release", "query", false), ("environment", "query", false), ("since", "query", false), ("until", "query", false), ("limit", "query", false)], None)},
            "/ingest/otlp/v1/traces": {"post": op("OTLP/HTTP traces (protobuf or JSON; ingest key in X-Vaka-Key or Authorization: Bearer)", &[], None)},
            "/ingest/otlp/v1/logs": {"post": op("OTLP/HTTP logs (protobuf or JSON)", &[], None)},
            "/api/v1/projects/{p}/anomalies": {"get": op("Anomalies in the last window vs the same window 1 to 4 weeks earlier, with sentences and next steps", &[p, ("window", "query", false)], None)},
            "/api/v1/projects/{p}/digest/preview": {"get": op("The digest a digest rule would send now (anomalies, narrative, text), without sending", &[p, ("frequency", "query", false), ("narrative", "query", false)], None)},
            "/ingest/v1/flags": {"post": op("Evaluate all flags for an identity (ingest key)", &[], Some("{distinct_id, user_id?, properties?, environment?}"))},
            "/api/v1/projects/{p}/annotations": {"get": op("Annotations (manual and release first-seen) in a window", &[p, since, ("until", "query", false), ("tag", "query", false), ("releases", "query", false), ("limit", "query", false)], None), "post": op("Create an annotation", &[p], Some("{text, time?, end?, tags?: [string]}"))},
            "/api/v1/projects/{p}/annotations/{id}": {"delete": op("Delete an annotation", &[p, id], None)},
            "/api/v1/projects/{p}/tracking-plan": {"get": op("Tracking plan with 7-day volume", &[p, ("volume", "query", false)], None), "put": op("Upsert, remove or replace planned events", &[p], Some("{events: [{event, description?, owner?, status?: expected|deprecated|hidden, properties?: {name: {type?, required?, description?}}}], remove?: [event], replace?: bool}"))},
            "/api/v1/projects/{p}/tracking-plan/violations": {"get": op("Tracking plan vs. events that arrived", &[p, since, ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/lookup-tables": {"get": op("Lookup tables with key, columns and row counts", &[p], None)},
            "/api/v1/projects/{p}/lookup-tables/{name}": {"get": op("One lookup table with sample rows", &[p, ("name", "path", true), ("limit", "query", false)], None), "put": op("Upload or replace a lookup table: raw CSV body with ?key=<dimension>, or JSON", &[p, ("name", "path", true), ("key", "query", false)], Some("{key: dimension such as prop:plan_id or user_id, csv: text with a header row, first column = key}")), "delete": op("Delete a lookup table", &[p, ("name", "path", true)], None)},
            "/api/v1/projects/{p}/exports": {"get": op("Recent on-demand exports (write scope)", &[p], None), "post": op("Start a raw data export; ?wait=<secs> waits for it", &[p, ("wait", "query", false)], Some("{dataset?: events|errors|sessions|spans, format?: ndjson|parquet, since?, until?}"))},
            "/api/v1/projects/{p}/exports/{id}": {"get": op("Export status with download_url", &[p, id], None)},
            "/api/v1/projects/{p}/exports/{id}/download": {"get": op("Download an export file", &[p, id], None)},
            "/api/v1/projects/{p}/export-schedules": {"get": op("Scheduled exports to S3", &[p], None), "post": op("Create an export schedule", &[p], Some("{name, datasets?: [..], format?, frequency?: hourly|daily, start?, destination: {kind: server} | {kind: s3, bucket, region?, endpoint?, prefix?, path_style?, access_key_id, secret_access_key}}"))},
            "/api/v1/projects/{p}/export-schedules/{name}": {"delete": op("Delete an export schedule", &[p, ("name", "path", true)], None)},
            "/api/v1/projects/{p}/export-schedules/{name}/run": {"post": op("Write every due period now", &[p, ("name", "path", true)], None)},
            "/api/v1/projects/{p}/cohort-syncs": {"get": op("Cohort syncs to webhooks", &[p], None), "post": op("Create a cohort sync (returns its signing secret once)", &[p], Some("{cohort, url, frequency?: hourly|daily}"))},
            "/api/v1/projects/{p}/cohort-syncs/{id}": {"delete": op("Delete a cohort sync", &[p, id], None)},
            "/api/v1/projects/{p}/cohort-syncs/{id}/run": {"post": op("Run a cohort sync now", &[p, id], None)},
            "/api/v1/projects/{p}/cohorts": {"get": op("Saved cohorts with definitions and sizes", &[p, ("sizes", "query", false)], None), "post": op("Create a cohort", &[p], Some("{name, description?, identity?: auto|user|visitor, within?: 30d, criteria?: [{event|step, filters?, min_count?, within?, negate?}], properties?: {dimension: value}}"))},
            "/api/v1/projects/{p}/cohorts/{cohort}": {"get": op("Cohort definition, size and sample members", &[p, ("cohort", "path", true), ("limit", "query", false)], None), "delete": op("Delete a cohort", &[p, ("cohort", "path", true)], None)},
            "/api/v1/projects/{p}/analytics/stickiness": {"get": op("DAU/WAU/MAU, DAU/MAU and days active per week", &[p, ("since", "query", false), ("until", "query", false), ("event", "query", false), ("identity", "query", false)], None)},
            "/api/v1/projects/{p}/analytics/lifecycle": {"get": op("New, returning, resurrecting and dormant people per period", &[p, ("since", "query", false), ("until", "query", false), ("period", "query", false), ("event", "query", false), ("identity", "query", false)], None)},
            "/api/v1/issues/{id}/links": {"get": op("Links (pull requests, tickets, commits) on an issue", &[id], None), "post": op("Link a pull request, ticket or commit to an issue", &[id], Some("{url, kind?: pull_request|issue|commit|other, title?}"))},
            "/api/v1/issues/{id}/links/{link}": {"delete": op("Remove a link", &[id, ("link", "path", true)], None)},
            "/api/v1/projects/{p}/analytics/summary": {"get": op("Analytics totals with previous period. Repeat `filter=dimension:value`.", &[p, since, ("until", "query", false), ("type", "query", false), ("filter", "query", false)], None)},
            "/api/v1/projects/{p}/analytics/timeseries": {"get": op("Analytics time series (interval: minute|hour|day|week|month or a duration like 5m; fill; group_by a dimension)", &[p, since, ("until", "query", false), ("interval", "query", false), ("fill", "query", false), ("group_by", "query", false), ("limit", "query", false), ("type", "query", false), ("filter", "query", false)], None)},
            "/api/v1/projects/{p}/errors/timeseries": {"get": op("Errors per bucket: errors, unhandled, fatal, users, issues; group_by issue|release|level|environment|exception_type|platform|os|browser|country", &[p, since, ("until", "query", false), ("interval", "query", false), ("fill", "query", false), ("group_by", "query", false), ("limit", "query", false), ("issue", "query", false), ("level", "query", false), ("release", "query", false), ("environment", "query", false), ("exception_type", "query", false), ("handled", "query", false)], None)},
            "/api/v1/projects/{p}/sessions/timeseries": {"get": op("Sessions, users and crash-free rates per bucket; group_by release|environment|platform", &[p, since, ("until", "query", false), ("interval", "query", false), ("fill", "query", false), ("group_by", "query", false), ("limit", "query", false), ("release", "query", false), ("environment", "query", false)], None)},
            "/api/v1/projects/{p}/analytics/breakdown": {"get": op("Top values of a dimension", &[p, ("dimension", "query", true), since, ("until", "query", false), ("limit", "query", false), ("type", "query", false), ("filter", "query", false)], None)},
            "/api/v1/projects/{p}/analytics/frustration": {"get": op("Rage and dead clicks by page and element selector, with linked issues (browser SDK autocapture)", &[p, since, ("until", "query", false), ("signal", "query", false), ("filter", "query", false), ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/analytics/funnel": {"get": op("Funnel conversion through ordered steps (repeat `step=event|dimension:value`)", &[p, ("step", "query", true), ("window", "query", false), ("breakdown", "query", false), ("identity", "query", false), since, ("until", "query", false), ("filter", "query", false), ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/analytics/retention": {"get": op("Cohort retention by day or week", &[p, ("start", "query", false), ("return", "query", false), ("period", "query", false), ("periods", "query", false), ("identity", "query", false), since, ("until", "query", false), ("filter", "query", false)], None)},
            "/api/v1/projects/{p}/analytics/paths": {"get": op("Common paths after or before a page, screen or event", &[p, ("from", "query", false), ("direction", "query", false), ("depth", "query", false), ("identity", "query", false), since, ("until", "query", false), ("filter", "query", false), ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/analytics/events": {"get": op("Event catalog: names, counts and property keys", &[p, since, ("until", "query", false), ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/analytics/revenue": {"get": op("Revenue per currency from a numeric event property", &[p, ("event", "query", false), ("value_prop", "query", false), ("currency_prop", "query", false), ("breakdown", "query", false), since, ("until", "query", false), ("filter", "query", false), ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/analytics/realtime": {"get": op("Traffic in the last few minutes", &[p, ("minutes", "query", false)], None)},
            "/api/v1/projects/{p}/stream": {"get": op("Live stream (text/event-stream) of new errors, events and spans", &[p, ("types", "query", false), ("event_types", "query", false), ("environment", "query", false), ("root_spans_only", "query", false)], None)},
            "/api/v1/projects/{p}/goals": {"get": op("Goals with conversions and revenue", &[p, since, ("until", "query", false), ("filter", "query", false)], None), "post": op("Create a goal", &[p], Some("{name, step: 'event|dimension:value', value_prop?}"))},
            "/api/v1/projects/{p}/goals/{goal}": {"delete": op("Delete a goal (id or name)", &[p, ("goal", "path", true)], None)},
            "/api/v1/projects/{p}/releases/adoption": {"get": op("Share of sessions and users per release over time", &[p, since, ("interval", "query", false), ("environment", "query", false), ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/users": {"get": op("Identified users with activity, error counts and profile properties; filter with property=key:value (repeatable)", &[p, since, ("query", "query", false), ("property", "query", false), ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/groups": {"get": op("Group types in use, or (with group_type) groups with activity and properties; filter with property=key:value", &[p, ("group_type", "query", false), since, ("query", "query", false), ("property", "query", false), ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/groups/{group_type}/{group_id}": {"get": op("One group (account): properties, activity, top users", &[p, ("group_type", "path", true), ("group_id", "path", true), since], None)},
            "/api/v1/projects/{p}/users/{user_id}/timeline": {"get": op("Everything one identified user did: events, errors, sessions", &[p, ("user_id", "path", true), since, ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/explain-spike": {"get": op("Explain an error spike", &[p, ("window", "query", false), ("baseline", "query", false)], None)},
            "/api/v1/projects/{p}/artifacts": {"get": op("List debug files", &[p, ("release", "query", false)], None), "post": {"summary": "Upload a debug file (multipart: kind, release, name, file)", "requestBody": {"content": {"multipart/form-data": {"schema": {"type": "object", "properties": {"kind": {"type": "string", "enum": ["sourcemap", "proguard", "native"]}, "release": {"type": "string"}, "name": {"type": "string"}, "file": {"type": "string", "format": "binary"}}}}}}, "responses": {"201": {"description": "Uploaded"}}}},
            "/api/v1/projects/{p}/artifacts/{id}": {"delete": op("Delete a debug file", &[p, id], None)},
            "/api/v1/projects/{p}/storage": {"get": op("Stored files, file retention settings and pending cleanup", &[p], None)},
            "/api/v1/projects/{p}/storage/cleanup": {"post": op("Apply file retention now", &[p], Some("{dry_run?}"))},
            "/api/v1/projects/{p}/users/{user_id}": {"get": op("One user's profile properties, activity summary, errors and groups", &[p, ("user_id", "path", true), since], None), "delete": op("GDPR: delete all data for a user id (events, errors, sessions, feedback, profile, identity links and merged anonymous events)", &[p, ("user_id", "path", true)], None)},
            "/api/v1/projects/{p}/install/{platform}": {"get": op("SDK install instructions (Markdown) with key filled in", &[p, ("platform", "path", true)], None)},
            "/api/v1/issues/{id}": {"get": op("Get issue with latest event and stats", &[id], None), "patch": op("Update issue", &[id], Some("{status?: open|resolved|ignored, resolved_in_release?, ignore_for?, assignee?}"))},
            "/api/v1/issues/{id}/events": {"get": op("List events of an issue", &[id, ("limit", "query", false)], None)},
            "/api/v1/issues/{id}/comments": {"post": op("Comment on an issue", &[id], Some("{body}"))},
            "/api/v1/projects/{p}/monitors": {"get": op("List monitors with state and uptime (24 h, 7 d, 30 d)", &[p], None), "post": op("Create a monitor", &[p], Some("{slug?, name?, kind: heartbeat|http|tls, environment?, config: heartbeat {schedule: {every: \"1h\"} | {cron: \"0 3 * * *\", timezone?}, grace_s?, max_runtime_s?} | http {url, every?, method?, timeout_s?, expect_status?, body_contains?, headers?, follow_redirects?, tls_warn_days?} | tls {host, port?, every?, tls_warn_days?}, secret_headers?, fail_threshold?, recover_threshold?, enabled?, paused_until?}"))},
            "/api/v1/projects/{p}/monitors/{slug}": {"get": op("Monitor with recent checks and incidents", &[p, ("slug", "path", true)], None), "patch": op("Update a monitor; paused_until: time, duration (2h) or forever pauses, null resumes", &[p, ("slug", "path", true)], Some("{name?, environment?, config?, secret_headers?, fail_threshold?, recover_threshold?, enabled?, paused_until?}")), "delete": op("Delete a monitor", &[p, ("slug", "path", true)], None)},
            "/api/v1/projects/{p}/monitors/{slug}/run": {"post": op("Run an http or tls monitor's check now and apply the result", &[p, ("slug", "path", true)], None)},
            "/api/v1/projects/{p}/monitors/{slug}/checks": {"get": op("Check results, newest first", &[p, ("slug", "path", true), since, ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/incidents": {"get": op("Monitor incidents (downtime periods)", &[p, ("monitor", "query", false), ("status", "query", false), since, ("limit", "query", false)], None)},
            "/api/v1/incidents/{id}": {"get": op("Get an incident", &[id], None), "patch": op("Acknowledge an incident", &[id], Some("{acknowledged: bool}"))},
            "/api/v1/alert-rules": {"get": op("List alert rules", &[], None), "post": op("Create alert rule", &[], Some("{project?, trigger: new_issue|regression|spike|threshold|issue_resolved|issue_assigned|issue_commented|release_created|perf_regression|digest|new_feedback|monitor_down|monitor_up|ai_spend|tool_error_rate|metric_threshold, channel: webhook|slack|email|sms|github_dispatch|github_issue, target, secret?, threshold?, filters?, max_per_hour?, schedule?: {frequency: daily|weekly, hour, weekday?, timezone?}, name?}"))},
            "/api/v1/alert-rules/{id}": {"patch": op("Update alert rule", &[id], Some("{name?, target?, secret?, threshold?, enabled?, filters?, max_per_hour?, schedule?}")), "delete": op("Delete alert rule", &[id], None)},
            "/api/v1/alert-rules/{id}/test": {"post": op("Send a test notification", &[id], None)},
            "/api/v1/alert-rules/{id}/deliveries": {"get": op("Recent deliveries (status, attempts, next retry)", &[id, ("payload", "query", false), ("limit", "query", false)], None)},
            "/api/v1/alert-rules/{id}/deliveries/{delivery}/redeliver": {"post": op("Send a stored delivery again", &[id, ("delivery", "path", true)], None)},
            "/api/v1/tokens": {"get": op("List API tokens (admin)", &[], None), "post": op("Create API token (admin)", &[], Some("{name, project?, scope: read|write, expires_in_days?}"))},
            "/api/v1/tokens/{id}": {"delete": op("Revoke API token (admin)", &[id], None)},
            "/api/v1/admin/read-only": {"get": op("Read-only maintenance mode status (admin)", &[], None), "put": op("Turn read-only maintenance mode on or off (admin)", &[], Some("{enabled: bool, drain_seconds?}"))},
            "/api/v1/users": {"get": op("List users (admin)", &[], None)},
            "/api/v1/users/invite": {"post": op("Invite a user (admin)", &[], Some("{email, role: viewer|member|admin|owner}"))},
            "/api/v1/users/{id}": {"patch": op("Update user role or disable (admin)", &[id], Some("{role?, disabled?}")), "delete": op("Delete user (admin)", &[id], None)},
            "/ingest/v1/batch": {"post": {"summary": "Ingest a batch of errors, sessions, events, spans, metrics and feedback (ingest key in X-Vaka-Key)", "security": [], "responses": {"202": {"description": "{accepted, rejected[]}"}}}},
            "/ingest/v1/monitors/{slug}/check-ins": {"post": {"summary": "Heartbeat check-in (ingest key): {status: in_progress|ok|error, check_in_id?, duration_ms?, release?, environment?, message?, monitor?: {schedule, grace_s?, max_runtime_s?, name?} to create the monitor on first use}. GET or POST /ingest/v1/monitors/{slug}/ok|error|start?key=... is the short form.", "security": [], "responses": {"202": {"description": "{ok, monitor, state, next_expected_at}"}, "404": {"description": "unknown monitor"}, "429": {"description": "rate limited"}}}},
            "/ingest/v1/feedback": {"post": {"summary": "Send user feedback: a JSON object {message, email?, name?, event_id?, issue?, source?, user_id?, session_id?, release?, url?, device?, flags?, tags?}, or multipart/form-data with a `feedback` JSON part and up to 3 PNG/JPEG/WebP images (5 MB each). Rate-limited per IP and session.", "security": [], "responses": {"202": {"description": "{id, short_id, issue_id?, duplicate?}"}, "429": {"description": "rate limited"}}}},
            "/api/v1/projects/{p}/feedback": {"get": op("List user feedback (newest first)", &[p, ("status", "query", false), ("sentiment", "query", false), ("topic", "query", false), ("release", "query", false), ("environment", "query", false), ("platform", "query", false), ("source", "query", false), ("flag", "query", false), ("issue", "query", false), ("user", "query", false), ("session", "query", false), ("has_screenshot", "query", false), ("query", "query", false), since, ("limit", "query", false), ("offset", "query", false)], None)},
            "/api/v1/projects/{p}/feedback/summary": {"get": op("Feedback counts by sentiment, topic, release, flag, day, status, platform or source with sample quotes", &[p, ("by", "query", false), ("flag", "query", false), since, ("include_closed", "query", false), ("limit", "query", false)], None)},
            "/api/v1/feedback/{id}": {"get": op("One feedback item (id or short id like WEB-F3) with context", &[id], None), "patch": op("Triage feedback", &[id], Some("{status?, assignee?, sentiment?, topics?, issue?}"))},
            "/api/v1/feedback/{id}/attachments/{n}": {"get": op("Screenshot bytes", &[id, ("n", "path", true)], None)},
            "/ingest/v1/replay": {"post": {"summary": "Send a session replay segment: JSON or gzipped JSON {replay_id, session_id?, segment, trigger?, release?, environment?, user_id?, events: [rrweb events]}. 403 when replay is off for the project.", "security": [], "responses": {"202": {"description": "{ok, replay_id, segment, bytes}"}, "403": {"description": "replay disabled"}, "429": {"description": "rate limited"}}}},
            "/api/v1/projects/{p}/replays": {"get": op("List session replays (newest first)", &[p, ("issue", "query", false), ("user_id", "query", false), ("session_id", "query", false), ("release", "query", false), ("url", "query", false), ("has_errors", "query", false), ("rage_clicks", "query", false), ("min_duration_s", "query", false), since, ("until", "query", false), ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/replays/{id}": {"get": op("Replay summary, issues and action log", &[p, id, ("from_s", "query", false), ("limit", "query", false)], None)},
            "/api/v1/projects/{p}/replays/{id}/snapshot": {"get": op("DOM outline of the page at a moment (at = seconds, error or end)", &[p, id, ("at", "query", false), ("max_chars", "query", false)], None)},
            "/api/v1/projects/{p}/replays/{id}/events": {"get": op("All rrweb events of a replay as a JSON array (write scope)", &[p, id], None)},
            "/api/v1/projects/{p}/replays/{id}/segments/{n}": {"get": op("One stored segment, gzipped JSON (write scope)", &[p, id, ("n", "path", true)], None)},
            "/ingest/v1/attachments": {"post": {"summary": "Upload files for an error event (ingest key): multipart/form-data with an `event_id` field (the error's UUID) and file parts (logs, config, small files; 10 MB each, 20 per event).", "security": [], "responses": {"202": {"description": "{event_id, attachments: [{id, name, size, content_type}]}"}, "413": {"description": "file too large"}, "429": {"description": "over the hourly attachment budget"}}}},
            "/ingest/v1/minidump": {"post": {"summary": "Native crash minidump (ingest key in X-Vaka-Key or ?key=): Breakpad/Crashpad upload form with the dump in `upload_file_minidump`, annotation text fields (release or prod+ver, environment, user_id, ...) and optional extra files. Stack-walked into a fatal error event.", "security": [], "responses": {"200": {"description": "the event id, as text/plain"}, "413": {"description": "dump too large"}}}},
            "/api/v1/projects/{p}/attachments": {"get": op("List event attachments and minidumps (newest first)", &[p, ("event_id", "query", false), ("issue", "query", false), ("kind", "query", false), ("limit", "query", false)], None)},
            "/api/v1/attachments/{id}": {"get": op("Attachment metadata, with text content inline (head or tail)", &[id, ("max_bytes", "query", false), ("part", "query", false)], None)},
            "/api/v1/attachments/{id}/download": {"get": op("Attachment bytes (as a download)", &[id], None)},
        }
    });
    for (path, v) in crate::agents::openapi_paths(p, op) {
        spec["paths"][path] = v;
    }
    if let Some(paths) = spec["paths"].as_object_mut() {
        paths.extend(crate::spaninsights::openapi_paths());
        paths.extend([crate::perfissues::openapi_path()]);
    }
    spec
}
