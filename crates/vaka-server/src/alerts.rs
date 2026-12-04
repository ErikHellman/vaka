//! Alerts: webhooks, Slack, email (Resend) and SMS (46elks, Twilio, Sinch) on new issues, regressions and spikes, plus
//! daily digests.

use crate::db::RowExt;
use crate::state::{AppState, ProjectInfo};
use crate::util::{new_id, now_ms};
use serde_json::{json, Value};
use sha2::Sha256;
use std::time::Duration;

pub const TRIGGERS: &[&str] = &[
    "new_issue",
    "regression",
    "spike",
    "threshold",
    "issue_resolved",
    "issue_assigned",
    "issue_commented",
    "release_created",
    "perf_regression",
    "digest",
    "new_feedback",
    "monitor_down",
    "monitor_up",
    "tls_expiring",
    "ingest_spike",
    "ai_spend",
    "tool_error_rate",
    "metric_threshold",
];
pub const CHANNELS: &[&str] = &["webhook", "slack", "email", "sms", "github_dispatch", "github_issue"];
const SPIKE_COOLDOWN_MS: i64 = 6 * 3_600_000;
/// Retry schedule after a failed delivery (attempt 1 is the first try).
const BACKOFF_MS: &[i64] = &[60_000, 5 * 60_000, 30 * 60_000, 2 * 3_600_000, 6 * 3_600_000];

#[derive(Clone, Debug, serde::Serialize)]
pub struct Rule {
    pub id: String,
    pub project_id: Option<String>,
    pub name: String,
    pub trigger: String,
    pub channel: String,
    pub target: String,
    pub threshold: i64,
    pub enabled: bool,
    /// {environment, min_level, release, owner, unhandled_only, tags: {k: v}, mention}
    pub filters: Value,
    /// 0 = unlimited.
    pub max_per_hour: i64,
    /// Digests only: {frequency, hour, weekday, timezone}; null = daily at `threshold` (UTC).
    pub schedule: Value,
    #[serde(skip)]
    pub created_at: i64,
}

/// What a reader (who can't edit the rule) sees of its target. Webhook and Slack URLs often
/// carry secrets in their path or query (a Slack incoming-webhook URL is a bearer credential).
pub fn redact_target(channel: &str, target: &str) -> String {
    match channel {
        "webhook" | "slack" => match url::Url::parse(target) {
            Ok(u) => format!("{}://{}/…", u.scheme(), u.host_str().unwrap_or("")),
            Err(_) => "(hidden)".into(),
        },
        _ => target.to_string(),
    }
}

pub fn rule_from_row(r: &sqlx::any::AnyRow) -> Rule {
    Rule {
        id: r.s("id"),
        project_id: r.os("project_id").filter(|p| !p.is_empty()),
        name: r.s("name"),
        trigger: r.s("trigger"),
        channel: r.s("channel"),
        target: r.s("target"),
        threshold: r.i("threshold"),
        enabled: r.i("enabled") != 0,
        filters: serde_json::from_str(&r.s("filters")).unwrap_or_else(|_| json!({})),
        max_per_hour: r.i("max_per_hour"),
        schedule: serde_json::from_str(&r.s("schedule")).unwrap_or(Value::Null),
        created_at: r.i("created_at"),
    }
}

pub const RULE_COLS: &str = "id, project_id, name, trigger, channel, target, secret, threshold, enabled, filters, max_per_hour, schedule, created_at";

pub const FILTER_KEYS: &[&str] = &["environment", "min_level", "release", "owner", "unhandled_only", "tags", "mention", "sentiment", "topic", "linked_to_issue", "has_screenshot", "monitors", "monitor_kind", "unit", "tool", "min_calls", "metric", "aggregate", "op", "value", "window", "kind", "issue_kind"];

/// Check rule filters; returns a description of the problem for invalid filters.
pub fn validate_filters(f: &Value) -> Result<(), String> {
    let Some(o) = f.as_object() else { return Err("filters must be an object".into()) };
    for (k, v) in o {
        if !FILTER_KEYS.contains(&k.as_str()) {
            return Err(format!("unknown filter `{k}`; use {}", FILTER_KEYS.join(", ")));
        }
        match k.as_str() {
            "unhandled_only" if !v.is_boolean() => return Err("unhandled_only must be true or false".into()),
            "tags" if !v.as_object().map(|t| t.values().all(|x| x.is_string())).unwrap_or(false) => return Err("tags must be an object of strings".into()),
            "min_level" if !matches!(v.as_str(), Some("debug" | "info" | "warning" | "error" | "fatal")) => return Err("min_level must be debug, info, warning, error or fatal".into()),
            "linked_to_issue" | "has_screenshot" if !v.is_boolean() => return Err(format!("{k} must be true or false")),
            "issue_kind" if !matches!(v.as_str(), Some("error" | "performance")) => return Err("issue_kind must be error or performance".into()),
            "sentiment" => {
                let list: Vec<&Value> = match v {
                    Value::Array(a) => a.iter().collect(),
                    other => vec![other],
                };
                for x in list {
                    match x.as_str() {
                        Some(s) if crate::feedback::SENTIMENTS.contains(&s) || s == "untagged" => {}
                        _ => return Err(format!("sentiment must be one or a list of {}, untagged", crate::feedback::SENTIMENTS.join(", "))),
                    }
                }
            }
            "monitors" => {
                let ok = match v {
                    Value::String(s) => !s.is_empty(),
                    Value::Array(a) => !a.is_empty() && a.iter().all(|x| x.as_str().map(|s| !s.is_empty()).unwrap_or(false)),
                    _ => false,
                };
                if !ok {
                    return Err("monitors must be a monitor slug or a list of slugs".into());
                }
            }
            "min_calls" if !v.as_i64().is_some_and(|n| n >= 1) => return Err("min_calls must be a positive integer".into()),
            "unit" if !matches!(v.as_str(), Some("usd" | "tokens")) => return Err("unit must be usd or tokens".into()),
            "value" if !v.is_number() => return Err("value must be a number".into()),
            "unhandled_only" | "tags" | "min_level" | "linked_to_issue" | "has_screenshot" | "min_calls" | "value" => {}
            _ if !v.is_string() => return Err(format!("{k} must be a string")),
            _ => {}
        }
    }
    Ok(())
}

fn level_rank(l: &str) -> i32 {
    match l {
        "debug" => 0,
        "info" => 1,
        "warning" | "warn" => 2,
        "error" => 3,
        "fatal" | "critical" => 4,
        _ => 3,
    }
}

/// Does an issue (and, when known, the event that triggered the alert) pass a rule's filters?
/// Event-level filters (environment, unhandled_only, tags) pass when there is no event.
pub fn filters_match(filters: &Value, issue: &Value, event: Option<&Value>) -> bool {
    let Some(f) = filters.as_object() else { return true };
    if let Some(min) = f.get("min_level").and_then(|v| v.as_str()) {
        let lvl = event.and_then(|e| e["level"].as_str()).or_else(|| issue["level"].as_str()).unwrap_or("error");
        if level_rank(lvl) < level_rank(min) {
            return false;
        }
    }
    if let Some(r) = f.get("release").and_then(|v| v.as_str()).filter(|r| !r.is_empty()) {
        let rel = event.and_then(|e| e["release"].as_str()).or_else(|| issue["last_release"].as_str()).unwrap_or("");
        if !crate::ownership::glob(r, rel) {
            return false;
        }
    }
    if let Some(k) = f.get("issue_kind").and_then(|v| v.as_str()).filter(|k| !k.is_empty()) {
        if issue["kind"].as_str().unwrap_or("error") != k {
            return false;
        }
    }
    if let Some(o) = f.get("owner").and_then(|v| v.as_str()).filter(|o| !o.is_empty()) {
        let owners: Vec<&str> = issue["owners"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
        if !owners.iter().any(|x| x.eq_ignore_ascii_case(o)) && !issue["assignee"].as_str().map(|a| a.eq_ignore_ascii_case(o)).unwrap_or(false) {
            return false;
        }
    }
    if let Some(ev) = event {
        if let Some(env) = f.get("environment").and_then(|v| v.as_str()).filter(|e| !e.is_empty()) {
            if ev["environment"].as_str().map(|e| !crate::ownership::glob(env, e)).unwrap_or(false) {
                return false;
            }
        }
        if f.get("unhandled_only").and_then(|v| v.as_bool()) == Some(true) && ev["handled"].as_bool() == Some(true) {
            return false;
        }
        if let Some(tags) = f.get("tags").and_then(|v| v.as_object()) {
            for (k, v) in tags {
                let want = v.as_str().unwrap_or("");
                if !ev["tags"][k].as_str().map(|x| crate::ownership::glob(want, x)).unwrap_or(false) {
                    return false;
                }
            }
        }
    }
    true
}

async fn rules_for(
    state: &AppState,
    project_id: &str,
    trigger: &str,
) -> anyhow::Result<Vec<(Rule, String)>> {
    let rows = sqlx::query(&format!(
        "SELECT {RULE_COLS} FROM alert_rules WHERE enabled = 1 AND trigger = $1 AND (project_id IS NULL OR project_id = '' OR project_id = $2)"
    ))
    .bind(trigger)
    .bind(project_id)
    .fetch_all(&state.db)
    .await?;
    rows.iter()
        .map(|r| Ok((rule_from_row(r), crate::secretbox::open(&r.s("secret"))?)))
        .collect()
}

/// Fire-and-forget notification for an issue event. `event` describes the error event or the
/// action that caused it ({environment, level, release, handled, tags} or {actor, ...}).
pub fn notify_issue(state: &AppState, project: &ProjectInfo, issue_id: &str, trigger: &str, event: Option<Value>) {
    let state = state.clone();
    let project = project.clone();
    let issue_id = issue_id.to_string();
    let trigger = trigger.to_string();
    tokio::spawn(async move {
        // Give the event a moment to reach ClickHouse so links and fix context show data.
        if trigger == "new_issue" || trigger == "regression" {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        if let Err(e) = dispatch(&state, &project, &issue_id, &trigger, None, event).await {
            tracing::warn!("alert dispatch failed: {e:#}");
        }
    });
}

/// Like `notify_issue` for a project id (looks the project up).
pub fn notify_issue_by_project(state: &AppState, project_id: &str, issue_id: &str, trigger: &str, event: Option<Value>) {
    let state2 = state.clone();
    let project_id = project_id.to_string();
    let issue_id = issue_id.to_string();
    let trigger = trigger.to_string();
    tokio::spawn(async move {
        if let Ok(Some(p)) = crate::projects::find(&state2, &project_id).await {
            notify_issue(&state2, &p, &issue_id, &trigger, event);
        }
    });
}

fn wants_fix_context(channel: &str) -> bool {
    matches!(channel, "webhook" | "github_dispatch" | "github_issue")
}

async fn system_fix_context(state: &AppState, issue_id: &str) -> Option<Value> {
    match crate::fixctx::fix_context(state, &crate::auth::Principal::system(), issue_id).await {
        Ok(v) => Some(v),
        Err(e) => {
            tracing::warn!("fix context for alert failed: {}", e.1);
            None
        }
    }
}

async fn dispatch(state: &AppState, project: &ProjectInfo, issue_id: &str, trigger: &str, extra: Option<Value>, event: Option<Value>) -> anyhow::Result<()> {
    let rules = rules_for(state, &project.id, trigger).await?;
    if rules.is_empty() {
        return Ok(());
    }
    let issue = crate::query::get_issue_row(state, issue_id).await?;
    let Some(issue) = issue else { return Ok(()) };
    let mut fix: Option<Option<Value>> = None;
    for (rule, secret) in rules {
        if !filters_match(&rule.filters, &issue, event.as_ref()) {
            continue;
        }
        if trigger == "spike" {
            if let Some(extra) = &extra {
                let count = extra["last_hour"].as_i64().unwrap_or(0);
                if count < rule.threshold.max(1) {
                    continue;
                }
            }
            if recently_delivered(state, &rule.id, issue_id).await? {
                continue;
            }
        }
        let mut payload = json!({
            "trigger": trigger,
            "project": {"id": project.id, "slug": project.slug, "name": project.name},
            "issue": issue,
            "url": format!("{}/ui/projects/{}/issues/{}", state.config.public_url, project.slug, issue_id),
            "api_url": format!("{}/api/v1/issues/{}", state.config.public_url, issue_id),
            "details": extra,
            "event": event,
            "sent_at": crate::util::iso_time(now_ms()),
        });
        if wants_fix_context(&rule.channel) {
            if fix.is_none() {
                fix = Some(system_fix_context(state, issue_id).await);
            }
            payload["fix_context"] = fix.clone().flatten().unwrap_or(Value::Null);
        }
        // One rule failing (a misconfigured channel) must not stop the others.
        if let Err(e) = deliver_new(state, &rule, &secret, trigger, issue_id, payload).await {
            tracing::warn!("alert dispatch failed: {e:#}");
        }
    }
    Ok(())
}

/// Does a feedback item pass a `new_feedback` rule's filters? Issue-only filters are ignored.
pub fn feedback_filters_match(filters: &Value, fb: &Value) -> bool {
    let Some(f) = filters.as_object() else { return true };
    if let Some(s) = f.get("sentiment") {
        let want: Vec<&str> = match s {
            Value::Array(a) => a.iter().filter_map(|x| x.as_str()).collect(),
            other => other.as_str().into_iter().collect(),
        };
        let have = fb["sentiment"].as_str().unwrap_or("untagged");
        if !want.is_empty() && !want.contains(&have) {
            return false;
        }
    }
    if let Some(t) = f.get("topic").and_then(|v| v.as_str()).filter(|t| !t.is_empty()) {
        if !fb["topics"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).any(|x| crate::ownership::glob(&t.to_lowercase(), x)) {
            return false;
        }
    }
    if let Some(b) = f.get("linked_to_issue").and_then(|v| v.as_bool()) {
        if b != fb["issue_id"].is_string() {
            return false;
        }
    }
    if let Some(b) = f.get("has_screenshot").and_then(|v| v.as_bool()) {
        if b != fb["attachments"].as_array().map(|a| !a.is_empty()).unwrap_or(false) {
            return false;
        }
    }
    for (key, field) in [("release", "release"), ("environment", "environment")] {
        if let Some(g) = f.get(key).and_then(|v| v.as_str()).filter(|g| !g.is_empty()) {
            if !crate::ownership::glob(g, fb[field].as_str().unwrap_or("")) {
                return false;
            }
        }
    }
    if let Some(tags) = f.get("tags").and_then(|v| v.as_object()) {
        for (k, v) in tags {
            if !fb["tags"][k].as_str().map(|x| crate::ownership::glob(v.as_str().unwrap_or(""), x)).unwrap_or(false) {
                return false;
            }
        }
    }
    true
}

/// Notify `new_feedback` rules about a feedback item (contact details are never included).
pub async fn notify_feedback(state: &AppState, project: &ProjectInfo, fb: &Value) -> anyhow::Result<()> {
    let rules = rules_for(state, &project.id, "new_feedback").await?;
    let id = fb["id"].as_str().unwrap_or("");
    for (rule, secret) in rules {
        if !feedback_filters_match(&rule.filters, fb) {
            continue;
        }
        let payload = json!({
            "trigger": "new_feedback",
            "project": {"id": project.id, "slug": project.slug, "name": project.name},
            "feedback": fb,
            "url": format!("{}/ui/projects/{}/feedback/{}", state.config.public_url, project.slug, id),
            "api_url": format!("{}/api/v1/feedback/{}", state.config.public_url, id),
            "sent_at": crate::util::iso_time(now_ms()),
        });
        deliver_new(state, &rule, &secret, "new_feedback", id, payload).await?;
    }
    Ok(())
}

fn feedback_facts(fb: &Value) -> Vec<String> {
    let mut facts = Vec::new();
    if let Some(s) = fb["sentiment"].as_str() {
        facts.push(s.to_string());
    }
    let topics: Vec<&str> = fb["topics"].as_array().into_iter().flatten().filter_map(|t| t.as_str()).collect();
    if !topics.is_empty() {
        facts.push(topics.join(", "));
    }
    if let Some(r) = fb["release"].as_str().filter(|r| !r.is_empty()) {
        facts.push(format!("release {r}"));
    }
    if let Some(i) = fb["issue_short_id"].as_str() {
        facts.push(format!("about {i}"));
    }
    let n = fb["attachments"].as_array().map(|a| a.len()).unwrap_or(0);
    if n > 0 {
        facts.push(format!("{n} screenshot{}", if n == 1 { "" } else { "s" }));
    }
    facts
}

pub fn slack_feedback_message(payload: &Value) -> Value {
    let fb = &payload["feedback"];
    let project = payload["project"]["name"].as_str().unwrap_or("");
    let url = payload["url"].as_str().unwrap_or("");
    let short = fb["short_id"].as_str().unwrap_or("");
    let msg = crate::util::truncate(fb["message"].as_str().unwrap_or(""), 600);
    let quoted: Vec<String> = msg.lines().map(|l| format!("> {}", slack_escape(l))).collect();
    let mut lines = vec![format!("*:speech_balloon: New feedback* in {} · <{url}|{}>", slack_escape(project), slack_escape(short)), quoted.join("\n")];
    let facts = feedback_facts(fb);
    if !facts.is_empty() {
        lines.push(slack_escape(&facts.join(" · ")));
    }
    json!({
        "text": format!("New feedback in {project}: {}", crate::util::truncate(&msg, 120)),
        "blocks": [{"type": "section", "text": {"type": "mrkdwn", "text": lines.join("\n")}}],
        "unfurl_links": false,
    })
}

async fn send_feedback_email(state: &AppState, to: &str, payload: &Value) -> anyhow::Result<String> {
    let Some(key) = &state.config.resend_api_key else {
        anyhow::bail!("email alerts need VAKA_RESEND_API_KEY");
    };
    let fb = &payload["feedback"];
    let project = payload["project"]["name"].as_str().unwrap_or("");
    let msg = fb["message"].as_str().unwrap_or("");
    let subject = format!("[{project}] New feedback {}: {}", fb["short_id"].as_str().unwrap_or(""), crate::util::truncate(msg.lines().next().unwrap_or(""), 80));
    let text = format!("New feedback in {project}\n\n{msg}\n\n{}\n\n{}\n", feedback_facts(fb).join(" · "), payload["url"].as_str().unwrap_or(""));
    resend(state, key, to, &subject, &text).await
}

/// Notify `release_created` rules about a release seen for the first time.
pub fn notify_release(state: &AppState, project: &ProjectInfo, release: &str) {
    let state = state.clone();
    let project = project.clone();
    let release = release.to_string();
    tokio::spawn(async move {
        let r: anyhow::Result<()> = async {
            let rules = rules_for(&state, &project.id, "release_created").await?;
            for (rule, secret) in rules {
                if let Some(g) = rule.filters["release"].as_str().filter(|g| !g.is_empty()) {
                    if !crate::ownership::glob(g, &release) {
                        continue;
                    }
                }
                let payload = json!({
                    "trigger": "release_created",
                    "project": {"id": project.id, "slug": project.slug, "name": project.name},
                    "release": {"version": release},
                    "api_url": format!("{}/api/v1/projects/{}/releases/health?release={}", state.config.public_url, project.slug, url_encode(&release)),
                    "sent_at": crate::util::iso_time(now_ms()),
                });
                deliver_new(&state, &rule, &secret, "release_created", "", payload).await?;
            }
            Ok(())
        }
        .await;
        if let Err(e) = r {
            tracing::warn!("release notification failed: {e:#}");
        }
    });
}

/// Notify `ingest_spike` rules that spike protection started dropping an item type.
pub fn notify_ingest_spike(state: &AppState, project: &ProjectInfo, item_type: &str, cap: u64, baseline: f64) {
    let state = state.clone();
    let project = project.clone();
    let item_type = item_type.to_string();
    tokio::spawn(async move {
        let r: anyhow::Result<()> = async {
            for (rule, secret) in rules_for(&state, &project.id, "ingest_spike").await? {
                let payload = json!({
                    "trigger": "ingest_spike",
                    "project": {"id": project.id, "slug": project.slug, "name": project.name},
                    "item_type": item_type,
                    "cap_per_minute": cap,
                    "baseline_per_minute": (baseline * 10.0).round() / 10.0,
                    "url": format!("{}/api/v1/projects/{}/ingest/stats?since=1h&interval=minute", state.config.public_url, project.slug),
                    "sent_at": crate::util::iso_time(now_ms()),
                });
                deliver_new(&state, &rule, &secret, "ingest_spike", &item_type, payload).await?;
            }
            Ok(())
        }
        .await;
        if let Err(e) = r {
            tracing::warn!("ingest spike notification failed: {e:#}");
        }
    });
}

/// One-line text for an `ingest_spike` alert.
pub fn ingest_spike_text(payload: &Value) -> String {
    format!(
        "Ingest spike in {}: {} items over {} per minute (usual: {} per minute) are being dropped by spike protection",
        payload["project"]["name"].as_str().unwrap_or(""),
        payload["item_type"].as_str().unwrap_or(""),
        payload["cap_per_minute"],
        payload["baseline_per_minute"],
    )
}

fn url_encode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

async fn recently_delivered(state: &AppState, rule_id: &str, issue_id: &str) -> anyhow::Result<bool> {
    let row = sqlx::query("SELECT COUNT(*) AS n FROM alert_deliveries WHERE rule_id = $1 AND issue_id = $2 AND created_at > $3 AND status = 'ok'")
        .bind(rule_id)
        .bind(issue_id)
        .bind(now_ms() - SPIKE_COOLDOWN_MS)
        .fetch_one(&state.db)
        .await?;
    Ok(row.i("n") > 0)
}

/// Record a delivery and attempt it now; failures are retried by the delivery worker.
pub async fn deliver_new(state: &AppState, rule: &Rule, secret: &str, trigger: &str, issue_id: &str, payload: Value) -> anyhow::Result<String> {
    let id = new_id();
    let now = now_ms();
    if rule.max_per_hour > 0 {
        let sent = sqlx::query("SELECT COUNT(*) AS n FROM alert_deliveries WHERE rule_id = $1 AND created_at > $2 AND status != 'rate_limited'")
            .bind(&rule.id)
            .bind(now - 3_600_000)
            .fetch_one(&state.db)
            .await?
            .i("n");
        if sent >= rule.max_per_hour {
            insert_delivery(state, &id, rule, issue_id, trigger, "rate_limited", &format!("max_per_hour {} reached", rule.max_per_hour), &payload, 0, None).await?;
            return Ok("rate limited".into());
        }
    }
    let result = send(state, rule, secret, trigger, issue_id, &payload, &id).await;
    let (status, detail, next) = match &result {
        Ok(d) => ("ok", d.clone(), None),
        Err(e) if retryable(&rule.channel, e) => ("retrying", e.to_string(), Some(now + BACKOFF_MS[0])),
        Err(e) => ("failed", e.to_string(), None),
    };
    insert_delivery(state, &id, rule, issue_id, trigger, status, &detail, &payload, 1, next).await?;
    result
}

fn retryable(channel: &str, e: &anyhow::Error) -> bool {
    let msg = e.to_string();
    !(channel == "email" && msg.contains("VAKA_RESEND_API_KEY")) && !msg.contains("needs a GitHub token") && !msg.contains(crate::sms::NO_RETRY)
}

#[allow(clippy::too_many_arguments)]
async fn insert_delivery(state: &AppState, id: &str, rule: &Rule, issue_id: &str, trigger: &str, status: &str, detail: &str, payload: &Value, attempts: i64, next: Option<i64>) -> anyhow::Result<()> {
    let mut body = serde_json::to_string(payload)?;
    if body.len() > 256 * 1024 {
        let mut slim = payload.clone();
        slim["fix_context"] = Value::Null;
        body = serde_json::to_string(&slim)?;
    }
    sqlx::query(
        "INSERT INTO alert_deliveries (id, rule_id, issue_id, trigger, status, detail, created_at, payload, attempts, next_attempt_at, subject) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(id)
    .bind(&rule.id)
    .bind(issue_id)
    .bind(trigger)
    .bind(status)
    .bind(crate::util::truncate(detail, 1000))
    .bind(now_ms())
    .bind(body)
    .bind(attempts)
    .bind(next)
    .bind(subject_of(trigger))
    .execute(&state.db)
    .await?;
    Ok(())
}

/// What a delivery's `issue_id` column refers to, by trigger.
pub fn subject_of(trigger: &str) -> &'static str {
    match trigger {
        "monitor_down" | "monitor_up" | "tls_expiring" => "incident",
        "new_feedback" => "feedback",
        "digest" => "digest",
        "release_created" => "release",
        "ingest_spike" => "ingest",
        "metric_threshold" => "metric",
        _ => "issue",
    }
}

fn is_monitor_trigger(trigger: &str) -> bool {
    subject_of(trigger) == "incident"
}

/// Does a monitor pass a monitor rule's filters?
pub fn monitor_filters_match(filters: &Value, monitor: &crate::monitors::Monitor) -> bool {
    let Some(f) = filters.as_object() else { return true };
    if let Some(m) = f.get("monitors") {
        let ok = match m {
            Value::String(s) => s == &monitor.slug,
            Value::Array(a) => a.iter().any(|x| x.as_str() == Some(monitor.slug.as_str())),
            _ => true,
        };
        if !ok {
            return false;
        }
    }
    if let Some(k) = f.get("monitor_kind").and_then(|v| v.as_str()) {
        if k != monitor.kind {
            return false;
        }
    }
    if let Some(e) = f.get("environment").and_then(|v| v.as_str()) {
        if !e.is_empty() && !crate::ownership::glob(e, &monitor.environment) {
            return false;
        }
    }
    true
}

/// Deliver a monitor event (`monitor_down`, `monitor_up`) to every matching rule. The
/// incident id goes in the delivery's `issue_id` column.
pub async fn notify_monitor(state: &AppState, project: &ProjectInfo, monitor: &crate::monitors::Monitor, trigger: &str, incident_id: &str, payload: Value) -> anyhow::Result<()> {
    for (rule, secret) in rules_for(state, &project.id, trigger).await? {
        if !monitor_filters_match(&rule.filters, monitor) {
            continue;
        }
        if let Err(e) = deliver_new(state, &rule, &secret, trigger, incident_id, payload.clone()).await {
            tracing::warn!("monitor alert via {} failed: {e:#}", rule.channel);
        }
    }
    Ok(())
}

/// One-line summary of a monitor alert, for Slack, email subjects and SMS.
pub fn monitor_text(trigger: &str, payload: &Value) -> String {
    let m = &payload["monitor"];
    let name = m["name"].as_str().unwrap_or("");
    let project = payload["project"]["name"].as_str().unwrap_or("");
    let d = &payload["details"];
    let settled = d["settled_after_flapping"].as_bool().unwrap_or(false);
    match trigger {
        "monitor_down" if d["flapping"].as_bool().unwrap_or(false) => format!("{name} is flapping (up and down repeatedly) [{project}]; alerts are paused until it settles"),
        "monitor_down" if settled => format!("{name} settled DOWN after flapping [{project}]: {}", m["last_error"].as_str().unwrap_or("")),
        "monitor_down" => format!("{name} is DOWN [{project}]: {}", m["last_error"].as_str().unwrap_or("")),
        "tls_expiring" => {
            let days = d["days_left"].as_i64().unwrap_or(0);
            let target = m["target"].as_str().unwrap_or("");
            if days < 0 {
                format!("{name}: the TLS certificate for {target} has EXPIRED [{project}]")
            } else {
                format!("{name}: the TLS certificate for {target} expires in {days} days [{project}]")
            }
        }
        "monitor_up" if settled => format!("{name} settled UP after flapping [{project}]"),
        "monitor_up" => {
            let mins = d["downtime_ms"].as_i64().map(|ms| format!(" after {}", human_duration(ms))).unwrap_or_default();
            format!("{name} is UP again{mins} [{project}]")
        }
        _ => format!("{name}: {trigger} [{project}]"),
    }
}

pub fn human_duration(ms: i64) -> String {
    let s = ms / 1000;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m", s / 60)
    } else if s < 86_400 {
        format!("{}h {}m", s / 3600, (s % 3600) / 60)
    } else {
        format!("{}d {}h", s / 86_400, (s % 86_400) / 3600)
    }
}

/// Send one payload through a rule's channel.
async fn send(state: &AppState, rule: &Rule, secret: &str, trigger: &str, issue_id: &str, payload: &Value, delivery_id: &str) -> anyhow::Result<String> {
    match (rule.channel.as_str(), trigger) {
        ("webhook", _) => send_webhook(state, &rule.target, secret, trigger, delivery_id, payload).await,
        ("slack", "digest") => send_slack(state, &rule.target, &slack_digest_message(payload, &state.config.public_url)).await,
        ("slack", "release_created") => send_slack(state, &rule.target, &slack_release_message(payload)).await,
        ("slack", "new_feedback") => send_slack(state, &rule.target, &slack_feedback_message(payload)).await,
        ("email", "new_feedback") => send_feedback_email(state, &rule.target, payload).await,
        ("github_issue", t) if is_monitor_trigger(t) => Err(anyhow::anyhow!("the github_issue channel does not support monitor alerts; use github_dispatch or a webhook")),
        ("slack", t) if is_monitor_trigger(t) => send_slack(state, &rule.target, &json!({"text": format!("{} {}", slack_escape(&monitor_text(t, payload)), payload["url"].as_str().unwrap_or("")), "unfurl_links": false})).await,
        ("email", t) if is_monitor_trigger(t) => {
            let Some(key) = &state.config.resend_api_key else { anyhow::bail!("email alerts need VAKA_RESEND_API_KEY") };
            let text = format!("{}\n\n{}\n", monitor_text(t, payload), payload["url"].as_str().unwrap_or(""));
            resend(state, key, &rule.target, &format!("[Vaka] {}", monitor_text(t, payload)), &text).await
        }
        ("github_issue", "metric_threshold") => Err(anyhow::anyhow!("the github_issue channel does not support metric alerts; use github_dispatch or a webhook")),
        ("slack", "metric_threshold") => {
            let text = format!("{} {}", slack_escape(&crate::metric_alerts::text(payload)), payload["url"].as_str().unwrap_or(""));
            send_slack(state, &rule.target, &json!({"text": text, "unfurl_links": false})).await
        }
        ("email", "metric_threshold") => {
            let Some(key) = &state.config.resend_api_key else { anyhow::bail!("email alerts need VAKA_RESEND_API_KEY") };
            let line = crate::metric_alerts::text(payload);
            let text = format!("{line}\n\n{}\n", payload["url"].as_str().unwrap_or(""));
            resend(state, key, &rule.target, &format!("[Vaka] {line}"), &text).await
        }
        ("github_issue", t) if crate::agents::is_alert_trigger(t) => Err(anyhow::anyhow!("the github_issue channel does not support {t}; use github_dispatch or a webhook")),
        ("slack", t) if crate::agents::is_alert_trigger(t) => {
            send_slack(state, &rule.target, &json!({"text": format!("{} {}", slack_escape(&crate::agents::alert_text(t, payload)), payload["api_url"].as_str().unwrap_or("")), "unfurl_links": false})).await
        }
        ("email", t) if crate::agents::is_alert_trigger(t) => {
            let Some(key) = &state.config.resend_api_key else { anyhow::bail!("email alerts need VAKA_RESEND_API_KEY") };
            let line = crate::agents::alert_text(t, payload);
            let text = format!("{line}\n\n{}\n\n{}\n", payload["api_url"].as_str().unwrap_or(""), serde_json::to_string_pretty(&payload["details"]).unwrap_or_default());
            resend(state, key, &rule.target, &format!("[Vaka] {line}"), &text).await
        }
        ("github_issue", "new_feedback") => Err(anyhow::anyhow!("the github_issue channel does not support new_feedback; use github_dispatch or a webhook")),
        ("slack", "ingest_spike") => send_slack(state, &rule.target, &json!({"text": format!("{} {}", slack_escape(&ingest_spike_text(payload)), payload["url"].as_str().unwrap_or("")), "unfurl_links": false})).await,
        ("email", "ingest_spike") => {
            let Some(key) = &state.config.resend_api_key else { anyhow::bail!("email alerts need VAKA_RESEND_API_KEY") };
            let text = format!("{}\n\n{}\n", ingest_spike_text(payload), payload["url"].as_str().unwrap_or(""));
            resend(state, key, &rule.target, &format!("[Vaka] {}", ingest_spike_text(payload)), &text).await
        }
        ("github_issue", "ingest_spike") => Err(anyhow::anyhow!("the github_issue channel does not support ingest_spike; use github_dispatch or a webhook")),
        ("slack", "perf_regression") => send_slack(state, &rule.target, &json!({"text": perf_text(payload), "unfurl_links": false})).await,
        ("email", "perf_regression") => {
            let p = json!({"project": payload["project"], "url": payload["url"], "issue": {"title": perf_text(payload), "culprit": "", "times_seen": payload["regressions"].as_array().map(|a| a.len()).unwrap_or(0), "last_release": payload["target"]}});
            send_email(state, &rule.target, trigger, &p).await
        }
        ("slack", _) => send_slack(state, &rule.target, &slack_issue_message(trigger, payload)).await,
        ("email", "digest") => send_digest_email(state, &rule.target, payload).await,
        ("email", _) => send_email(state, &rule.target, trigger, payload).await,
        ("sms", _) => crate::sms::send(state, &rule.target, trigger, payload).await,
        ("github_dispatch", _) => crate::github::dispatch(state, &rule.target, secret, trigger, payload).await,
        ("github_issue", _) => crate::github::issue(state, &rule.target, secret, trigger, issue_id, payload, &rule.filters).await,
        (other, _) => Err(anyhow::anyhow!("unknown channel {other}")),
    }
}

/// Every 30 seconds retry failed deliveries whose backoff has passed; every minute check
/// `threshold` rules.
pub fn spawn_delivery_worker(state: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(30));
        let mut n: u64 = 0;
        loop {
            tick.tick().await;
            if crate::readonly::requested() {
                continue; // metadata database migration in progress
            }
            n += 1;
            if let Err(e) = retry_due(&state).await {
                tracing::warn!("delivery retries failed: {e:#}");
            }
            if n % 2 == 0 {
                if let Err(e) = check_thresholds(&state).await {
                    tracing::warn!("threshold alerts failed: {e:#}");
                }
                if let Err(e) = crate::metric_alerts::check(&state).await {
                    tracing::warn!("metric alerts failed: {e:#}");
                }
            }
            if n % 10 == 3 {
                if let Err(e) = crate::agents::check_alerts(&state).await {
                    tracing::warn!("AI alerts failed: {e:#}");
                }
            }
            if n % 20 == 1 {
                if let Err(e) = check_perf_regressions(&state, false).await {
                    tracing::warn!("performance regression alerts failed: {e:#}");
                }
            }
        }
    });
}

async fn retry_due(state: &AppState) -> anyhow::Result<()> {
    let rows = sqlx::query("SELECT id, rule_id, issue_id, trigger, payload, attempts FROM alert_deliveries WHERE status = 'retrying' AND next_attempt_at <= $1 ORDER BY next_attempt_at LIMIT 50")
        .bind(now_ms())
        .fetch_all(&state.db)
        .await?;
    for r in rows {
        let id = r.s("id");
        let Some(rule_row) = sqlx::query(&format!(
            "SELECT {RULE_COLS} FROM alert_rules WHERE id = $1"
        ))
        .bind(r.s("rule_id"))
        .fetch_optional(&state.db)
        .await?
        else {
            sqlx::query("UPDATE alert_deliveries SET status = 'failed', detail = 'rule deleted', next_attempt_at = NULL WHERE id = $1").bind(&id).execute(&state.db).await?;
            continue;
        };
        let rule = rule_from_row(&rule_row);
        let payload: Value = serde_json::from_str(&r.s("payload")).unwrap_or(Value::Null);
        let attempts = r.i("attempts") + 1;
        let result = send(
            state,
            &rule,
            &crate::secretbox::open(&rule_row.s("secret"))?,
            &r.s("trigger"),
            &r.s("issue_id"),
            &payload,
            &id,
        )
        .await;
        let (status, detail, next) = match &result {
            Ok(d) => ("ok", d.clone(), None),
            Err(e) if (attempts as usize) <= BACKOFF_MS.len() && retryable(&rule.channel, e) => ("retrying", e.to_string(), Some(now_ms() + BACKOFF_MS[attempts as usize - 1])),
            Err(e) => ("failed", e.to_string(), None),
        };
        sqlx::query("UPDATE alert_deliveries SET status = $1, detail = $2, attempts = $3, next_attempt_at = $4 WHERE id = $5")
            .bind(status)
            .bind(crate::util::truncate(&format!("attempt {attempts}: {detail}"), 1000))
            .bind(attempts)
            .bind(next)
            .bind(&id)
            .execute(&state.db)
            .await?;
    }
    Ok(())
}

/// Send a stored delivery's payload again now (new delivery row).
pub async fn redeliver(
    state: &AppState,
    rule_id: &str,
    delivery_id: &str,
) -> anyhow::Result<Value> {
    let row = sqlx::query(
        "SELECT issue_id, trigger, payload FROM alert_deliveries WHERE id = $1 AND rule_id = $2",
    )
    .bind(delivery_id)
    .bind(rule_id)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| anyhow::anyhow!("delivery not found"))?;
    let rule_row = sqlx::query(&format!(
        "SELECT {RULE_COLS} FROM alert_rules WHERE id = $1"
    ))
    .bind(rule_id)
    .fetch_one(&state.db)
    .await?;
    let rule = rule_from_row(&rule_row);
    let payload: Value = serde_json::from_str(&row.s("payload"))
        .map_err(|_| anyhow::anyhow!("this delivery has no stored payload"))?;
    let r = deliver_new(
        state,
        &rule,
        &crate::secretbox::open(&rule_row.s("secret"))?,
        &row.s("trigger"),
        &row.s("issue_id"),
        payload,
    )
    .await;
    Ok(match r {
        Ok(d) => json!({"ok": true, "detail": d}),
        Err(e) => json!({"ok": false, "error": e.to_string()}),
    })
}

/// `threshold` rules fire once per issue when it reaches `threshold` events.
async fn check_thresholds(state: &AppState) -> anyhow::Result<()> {
    let rules = sqlx::query(&format!(
        "SELECT {RULE_COLS} FROM alert_rules WHERE enabled = 1 AND trigger = 'threshold'"
    ))
    .fetch_all(&state.db)
    .await?;
    for row in rules {
        let rule = rule_from_row(&row);
        let issues = sqlx::query(
            "SELECT i.id, i.project_id FROM issues i WHERE i.times_seen >= $1 AND i.last_seen > $2 AND i.status = 'open' \
             AND ($3 = '' OR i.project_id = $3) \
             AND NOT EXISTS (SELECT 1 FROM alert_deliveries d WHERE d.rule_id = $4 AND d.issue_id = i.id) LIMIT 20",
        )
        .bind(rule.threshold.max(1))
        .bind(now_ms() - 86_400_000)
        .bind(rule.project_id.clone().unwrap_or_default())
        .bind(&rule.id)
        .fetch_all(&state.db)
        .await?;
        for i in issues {
            let Some(project) = crate::projects::find(state, &i.s("project_id")).await? else { continue };
            let Some(issue) = crate::query::get_issue_row(state, &i.s("id")).await? else { continue };
            if !filters_match(&rule.filters, &issue, None) {
                // Record a skip so the issue is not checked again.
                insert_delivery(state, &new_id(), &rule, &i.s("id"), "threshold", "skipped", "filters did not match", &Value::Null, 0, None).await?;
                continue;
            }
            let mut payload = json!({
                "trigger": "threshold",
                "project": {"id": project.id, "slug": project.slug, "name": project.name},
                "issue": issue,
                "url": format!("{}/ui/projects/{}/issues/{}", state.config.public_url, project.slug, i.s("id")),
                "api_url": format!("{}/api/v1/issues/{}", state.config.public_url, i.s("id")),
                "details": {"threshold": rule.threshold},
                "sent_at": crate::util::iso_time(now_ms()),
            });
            if wants_fix_context(&rule.channel) {
                payload["fix_context"] = system_fix_context(state, &i.s("id")).await.unwrap_or(Value::Null);
            }
            let _ = deliver_new(
                state,
                &rule,
                &crate::secretbox::open(&row.s("secret"))?,
                "threshold",
                &i.s("id"),
                payload,
            )
            .await;
        }
    }
    Ok(())
}

/// One-line summary of a perf_regression payload for Slack and email.
pub fn perf_text(payload: &Value) -> String {
    let mut parts: Vec<String> = payload["regressions"]
        .as_array()
        .into_iter()
        .flatten()
        .take(3)
        .map(|r| format!("{} p95 {} → {} ms ({:+.0}%)", r["transaction"].as_str().unwrap_or(""), r["base"]["p95_ms"], r["target"]["p95_ms"], r["p95_change"].as_f64().unwrap_or(0.0) * 100.0))
        .collect();
    for v in payload["web_vitals"].as_array().into_iter().flatten().filter(|v| v["regressed"] == true).take(2) {
        parts.push(format!("{} p75 {} → {}", v["metric"].as_str().unwrap_or("").to_uppercase(), v["base_p75"], v["target_p75"]));
    }
    format!(
        "Performance regression in {} {} (vs {}): {}",
        payload["project"]["name"].as_str().unwrap_or(""),
        payload["target"].as_str().unwrap_or(""),
        payload["base"].as_str().unwrap_or(""),
        parts.join("; ")
    )
}

/// `perf_regression` rules: compare the newest release with spans against the previous one
/// (p95 per transaction and Web Vitals) and notify once per rule and release. `force` (rule
/// tests) sends even without a regression or when already sent.
pub async fn check_perf_regressions(state: &AppState, force: bool) -> anyhow::Result<Vec<String>> {
    let rules = sqlx::query(&format!(
        "SELECT {RULE_COLS} FROM alert_rules WHERE enabled = 1 AND trigger = 'perf_regression'"
    ))
    .fetch_all(&state.db)
    .await?;
    let mut out = Vec::new();
    for row in rules {
        let rule = rule_from_row(&row);
        out.extend(
            perf_regression_for_rule(
                state,
                &rule,
                &crate::secretbox::open(&row.s("secret"))?,
                force,
            )
            .await?,
        );
    }
    Ok(out)
}

async fn perf_regression_for_rule(state: &AppState, rule: &Rule, secret: &str, force: bool) -> anyhow::Result<Vec<String>> {
    let projects: Vec<String> = match rule.project_id.as_deref().filter(|p| !p.is_empty()) {
        Some(p) => vec![p.to_string()],
        None => sqlx::query("SELECT id FROM projects").fetch_all(&state.db).await?.iter().map(|r| r.s("id")).collect(),
    };
    let min_count = 20;
    let mut out = Vec::new();
    for pid in projects {
        let Some(project) = crate::projects::find(state, &pid).await? else { continue };
        let Some((target, base)) = crate::perf::latest_two_releases(state, &project.id, min_count).await? else { continue };
        if let Some(g) = rule.filters["release"].as_str().filter(|g| !g.is_empty()) {
            if !crate::ownership::glob(g, &target) {
                continue;
            }
        }
        let key = format!("perf:{target}");
        if !force {
            let sent = sqlx::query("SELECT COUNT(*) AS n FROM alert_deliveries WHERE rule_id = $1 AND issue_id = $2").bind(&rule.id).bind(&key).fetch_one(&state.db).await?.i("n");
            if sent > 0 {
                continue;
            }
        }
        let threshold = if rule.threshold > 0 { rule.threshold as f64 / 100.0 } else { 0.2 };
        let cmp = crate::perf::compare_inner(state, &project, &base, &target, min_count, threshold).await?;
        if cmp["regressed"] != true && !force {
            continue;
        }
        let mut payload = json!({
            "trigger": "perf_regression",
            "project": {"id": project.id, "slug": project.slug, "name": project.name},
            "release": {"version": target},
            "base": base, "target": target, "threshold": threshold,
            "regressions": cmp["regressions"], "web_vitals": cmp["web_vitals"],
            "url": format!("{}/ui/projects/{}", state.config.public_url, project.slug),
            "api_url": format!("{}/api/v1/projects/{}/performance/compare?base={}&target={}", state.config.public_url, project.slug, url_encode(&base), url_encode(&target)),
            "sent_at": crate::util::iso_time(now_ms()),
        });
        if cmp["regressed"] != true {
            payload["test"] = json!(true);
        }
        out.push(deliver_new(state, rule, secret, "perf_regression", &key, payload).await?);
    }
    Ok(out)
}

pub fn sign(secret: &str, body: &[u8]) -> String {
    use hmac_lite::hmac_sha256;
    hex::encode(hmac_sha256(secret.as_bytes(), body))
}

/// Tiny HMAC-SHA256 so we don't need another dependency.
pub(crate) mod hmac_lite {
    use sha2::{Digest, Sha256};
    pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
        let mut k = [0u8; 64];
        if key.len() > 64 {
            k[..32].copy_from_slice(&Sha256::digest(key));
        } else {
            k[..key.len()].copy_from_slice(key);
        }
        let mut ipad = [0x36u8; 64];
        let mut opad = [0x5cu8; 64];
        for i in 0..64 {
            ipad[i] ^= k[i];
            opad[i] ^= k[i];
        }
        let inner = Sha256::new().chain_update(ipad).chain_update(msg).finalize();
        Sha256::new().chain_update(opad).chain_update(inner).finalize().into()
    }
}

async fn send_webhook(state: &AppState, url: &str, secret: &str, trigger: &str, delivery_id: &str, payload: &Value) -> anyhow::Result<String> {
    let body = serde_json::to_vec(payload)?;
    let ts = (now_ms() / 1000).to_string();
    crate::netguard::check_url(url, state.config.allow_private_alert_targets)
        .map_err(|e| anyhow::anyhow!("webhook target refused: {e}"))?;
    let mut req = state
        .alert_http
        .post(url)
        .header("content-type", "application/json")
        .header("x-vaka-event", trigger)
        .header("x-vaka-delivery", delivery_id)
        .header("x-vaka-timestamp", &ts)
        .timeout(Duration::from_secs(10));
    if !secret.is_empty() {
        req = req.header("x-vaka-signature", format!("sha256={}", sign(secret, &body)));
    }
    let resp = req.body(body).send().await?;
    let status = resp.status();
    if !status.is_success() {
        anyhow::bail!("webhook returned {status}");
    }
    Ok(format!("HTTP {status}"))
}

async fn send_email(state: &AppState, to: &str, trigger: &str, payload: &serde_json::Value) -> anyhow::Result<String> {
    let Some(key) = &state.config.resend_api_key else {
        anyhow::bail!("email alerts need VAKA_RESEND_API_KEY");
    };
    let issue = &payload["issue"];
    let what = match trigger {
        "new_issue" => "New issue",
        "regression" => "Regression",
        "spike" => "Spike",
        "threshold" => "Threshold reached",
        "issue_resolved" => "Resolved",
        "issue_assigned" => "Assigned",
        "issue_commented" => "New comment",
        "perf_regression" => "Performance regression",
        _ => "Alert",
    };
    let subject = format!("[{}] {what}: {}", payload["project"]["name"].as_str().unwrap_or(""), issue["title"].as_str().unwrap_or(""));
    let url = payload["url"].as_str().unwrap_or("");
    let text = format!(
        "{what} in {}\n\n{}\n{}\n\nSeen {} times, last in release {}.\n\n{url}\n",
        payload["project"]["name"].as_str().unwrap_or(""),
        issue["title"].as_str().unwrap_or(""),
        issue["culprit"].as_str().unwrap_or(""),
        issue["times_seen"],
        issue["last_release"].as_str().unwrap_or("-"),
    );
    let text = match owners_line(issue) {
        Some(o) => format!("{text}Owners: {o}\n"),
        None => text,
    };
    resend(state, key, to, &subject, &text).await
}

/// Send a plain-text email through Resend.
async fn resend(state: &AppState, key: &str, to: &str, subject: &str, text: &str) -> anyhow::Result<String> {
    let html = format!("<pre style=\"font-family:ui-monospace,monospace;white-space:pre-wrap\">{}</pre>", html_escape(text));
    let resp = state
        .http
        .post(format!("{}/emails", state.config.resend_api_url))
        .bearer_auth(key)
        .json(&json!({
            "from": state.config.email_from,
            "to": to.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).collect::<Vec<_>>(),
            "subject": subject,
            "text": text,
            "html": html,
        }))
        .timeout(Duration::from_secs(15))
        .send()
        .await?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        anyhow::bail!("Resend returned {status}: {body}");
    }
    Ok(format!("Resend {status}"))
}

pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn owners_line(issue: &serde_json::Value) -> Option<String> {
    let owners: Vec<&str> = issue["owners"].as_array()?.iter().filter_map(|o| o.as_str()).collect();
    (!owners.is_empty()).then(|| owners.join(", "))
}

fn slack_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// A Slack incoming-webhook message for an issue alert.
pub fn slack_issue_message(trigger: &str, payload: &serde_json::Value) -> serde_json::Value {
    let issue = &payload["issue"];
    let what = match trigger {
        "new_issue" => ":new: New issue",
        "regression" => ":leftwards_arrow_with_hook: Regression",
        "spike" => ":chart_with_upwards_trend: Spike",
        "threshold" => ":rotating_light: Threshold reached",
        "issue_resolved" => ":white_check_mark: Resolved",
        "issue_assigned" => ":bust_in_silhouette: Assigned",
        "issue_commented" => ":speech_balloon: New comment",
        "test" => ":white_check_mark: Test alert",
        _ => "Alert",
    };
    let project = payload["project"]["name"].as_str().unwrap_or("");
    let title = slack_escape(issue["title"].as_str().unwrap_or(""));
    let url = payload["url"].as_str().unwrap_or("");
    let short = issue["short_id"].as_str().unwrap_or("");
    let mut lines = vec![format!("*{what}* in {}", slack_escape(project)), format!("*<{url}|{} {title}>*", slack_escape(short))];
    if let Some(c) = issue["culprit"].as_str().filter(|c| !c.is_empty()) {
        lines.push(format!("`{}`", c.replace('`', "'")));
    }
    let mut facts = vec![format!("seen {} times", issue["times_seen"]), format!("release {}", issue["last_release"].as_str().filter(|r| !r.is_empty()).unwrap_or("-"))];
    if let Some(h) = payload["details"]["last_hour"].as_i64() {
        facts.push(format!("{h} in the last hour"));
    }
    if let Some(o) = owners_line(issue) {
        facts.push(format!("owners {}", slack_escape(&o)));
    }
    lines.push(facts.join(" · "));
    json!({
        "text": format!("{what}: {title}"),
        "blocks": [{"type": "section", "text": {"type": "mrkdwn", "text": lines.join("\n")}}],
        "unfurl_links": false,
    })
}

fn slack_release_message(payload: &Value) -> Value {
    let project = slack_escape(payload["project"]["name"].as_str().unwrap_or(""));
    let release = slack_escape(payload["release"]["version"].as_str().unwrap_or(""));
    json!({"text": format!("New release {release} in {project}"), "blocks": [{"type": "section", "text": {"type": "mrkdwn", "text": format!(":rocket: *New release* `{release}` in {project}")}}], "unfurl_links": false})
}

async fn send_slack(
    state: &AppState,
    url: &str,
    message: &serde_json::Value,
) -> anyhow::Result<String> {
    crate::netguard::check_url(url, state.config.allow_private_alert_targets)
        .map_err(|e| anyhow::anyhow!("Slack target refused: {e}"))?;
    let resp = state
        .alert_http
        .post(url)
        .json(message)
        .timeout(Duration::from_secs(10))
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        // The response body is not echoed: it could carry data from whatever the URL points at.
        anyhow::bail!("Slack returned {status}");
    }
    Ok(format!("HTTP {status}"))
}

// ---------------------------------------------------------------------------
// Daily digests
// ---------------------------------------------------------------------------

/// Every 10 minutes, send digests whose daily hour (UTC, the rule's `threshold`) has passed today
/// and that have not been sent since.
pub fn spawn_digest_scheduler(state: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(600));
        loop {
            tick.tick().await;
            if crate::readonly::requested() {
                continue; // metadata database migration in progress
            }
            if let Err(e) = run_digests(&state, now_ms()).await {
                tracing::warn!("digests failed: {e:#}");
            }
        }
    });
}

/// When a digest goes out: daily or weekly, at a local hour in an IANA time zone.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Schedule {
    #[serde(default = "daily")]
    pub frequency: String,
    #[serde(default = "eight")]
    pub hour: i64,
    #[serde(default)]
    pub weekday: Option<String>,
    #[serde(default = "utc")]
    pub timezone: String,
}

fn daily() -> String {
    "daily".into()
}
fn eight() -> i64 {
    8
}
fn utc() -> String {
    "UTC".into()
}

const WEEKDAYS: &[&str] = &["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];

impl Schedule {
    pub fn parse(v: &Value) -> Result<Schedule, String> {
        let s: Schedule = serde_json::from_value(v.clone()).map_err(|e| format!("bad schedule: {e}"))?;
        if !matches!(s.frequency.as_str(), "daily" | "weekly") {
            return Err("schedule.frequency must be daily or weekly".into());
        }
        if !(0..=23).contains(&s.hour) {
            return Err("schedule.hour must be 0 to 23 (local time in schedule.timezone)".into());
        }
        if let Some(w) = &s.weekday {
            if !WEEKDAYS.contains(&w.to_lowercase().as_str()) {
                return Err("schedule.weekday must be a day name like monday".into());
            }
        }
        jiff::tz::TimeZone::get(&s.timezone).map_err(|_| format!("unknown time zone `{}`; use an IANA name like Europe/Stockholm", s.timezone))?;
        Ok(s)
    }

    /// For a rule without a schedule: daily at `threshold` UTC.
    pub fn of(rule: &Rule) -> Schedule {
        Schedule::parse(&rule.schedule).unwrap_or(Schedule { frequency: daily(), hour: rule.threshold.clamp(0, 23), weekday: None, timezone: utc() })
    }

    pub fn window_ms(&self) -> i64 {
        if self.frequency == "weekly" {
            7 * 86_400_000
        } else {
            86_400_000
        }
    }

    pub fn title(&self) -> &'static str {
        if self.frequency == "weekly" {
            "Vaka weekly digest"
        } else {
            "Vaka daily digest"
        }
    }

    /// The most recent scheduled time at or before `now` (ms since epoch).
    pub fn last_due(&self, now: i64) -> anyhow::Result<i64> {
        let tz = jiff::tz::TimeZone::get(&self.timezone)?;
        let local = jiff::Timestamp::from_millisecond(now)?.to_zoned(tz.clone());
        let wd = WEEKDAYS.iter().position(|d| Some(*d) == self.weekday.as_deref().map(str::to_lowercase).as_deref()).unwrap_or(0);
        let mut date = local.date();
        for _ in 0..9 {
            let ok_day = self.frequency != "weekly" || date.weekday().to_monday_zero_offset() as usize == wd;
            if ok_day {
                let at = date.at(self.hour as i8, 0, 0, 0).to_zoned(tz.clone())?.timestamp().as_millisecond();
                if at <= now {
                    return Ok(at);
                }
            }
            date = date.yesterday()?;
        }
        anyhow::bail!("no scheduled time found")
    }

    pub fn describe(&self) -> String {
        let when = format!("{:02}:00 {}", self.hour, self.timezone);
        if self.frequency == "weekly" {
            let d = self.weekday.clone().unwrap_or_else(|| "monday".into());
            format!("weekly on {}{} at {when}", d[..1].to_uppercase(), &d[1..].to_lowercase())
        } else {
            format!("daily at {when}")
        }
    }
}

async fn run_digests(state: &AppState, now: i64) -> anyhow::Result<()> {
    let rows = sqlx::query(&format!(
        "SELECT {RULE_COLS} FROM alert_rules WHERE enabled = 1 AND trigger = 'digest'"
    ))
    .fetch_all(&state.db)
    .await?;
    for row in rows {
        let rule = rule_from_row(&row);
        let Ok(due) = Schedule::of(&rule).last_due(now) else { continue };
        // Not before the first scheduled time after the rule was created.
        if due < rule.created_at {
            continue;
        }
        let last = sqlx::query("SELECT MAX(created_at) AS t FROM alert_deliveries WHERE rule_id = $1 AND status IN ('ok', 'retrying')")
            .bind(&rule.id)
            .fetch_one(&state.db)
            .await?
            .oi("t")
            .unwrap_or(0);
        if last >= due {
            continue;
        }
        if let Err(e) = send_digest(
            state,
            &rule,
            &crate::secretbox::open(&row.s("secret"))?,
            now,
        )
        .await
        {
            tracing::warn!("digest {} failed: {e:#}", rule.id);
        }
    }
    Ok(())
}

/// Build and send one digest now. Returns the delivery detail.
pub async fn send_digest(state: &AppState, rule: &Rule, secret: &str, now: i64) -> anyhow::Result<String> {
    let payload = build_digest(state, rule.project_id.as_deref(), &Schedule::of(rule), now, true).await?;
    deliver_new(state, rule, secret, "digest", "", payload).await
}

/// The digest payload for one project (or all), with anomalies and a narrative.
pub async fn build_digest(state: &AppState, project_id: Option<&str>, schedule: &Schedule, now: i64, with_narrative: bool) -> anyhow::Result<Value> {
    let projects = match project_id {
        Some(pid) => crate::projects::find(state, pid).await?.into_iter().collect(),
        None => crate::projects::list(state).await?,
    };
    let w = schedule.window_ms();
    let mut items = Vec::new();
    for p in &projects {
        let d = project_digest(state, p, now, w).await?;
        let quiet = d["errors"].as_i64() == Some(0) && d["visitors"].as_i64() == Some(0) && d["sessions"].as_i64() == Some(0) && d["anomalies"].as_array().map(|a| a.is_empty()).unwrap_or(true)
            && d["feedback"]["count"].as_i64().unwrap_or(0) == 0;
        if !quiet {
            items.push(d);
        }
    }
    let label = if w == 86_400_000 { "the last 24 hours" } else { "the last 7 days" };
    let mut payload = json!({
        "trigger": "digest",
        "title": schedule.title(),
        "schedule": schedule.describe(),
        "period": {"since": crate::util::iso_time(now - w), "until": crate::util::iso_time(now), "label": label},
        "projects": items,
        "sent_at": crate::util::iso_time(now),
    });
    if with_narrative {
        let (text, source) = crate::anomalies::narrative(state, &payload).await;
        payload["narrative"] = json!(text);
        payload["narrative_source"] = json!(source);
    }
    Ok(payload)
}

fn n(v: &serde_json::Value) -> i64 {
    v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0)
}

async fn project_digest(state: &AppState, p: &ProjectInfo, now: i64, w: i64) -> anyhow::Result<serde_json::Value> {
    let ps = [("p", p.id.clone()), ("d1", (now - w).to_string()), ("d2", (now - 2 * w).to_string())];
    let t1 = "fromUnixTimestamp64Milli({d1:Int64})";
    let t2 = "fromUnixTimestamp64Milli({d2:Int64})";
    let errs = state
        .ch
        .query(
            &format!("SELECT countIf(timestamp >= {t1}) AS errors, countIf(timestamp < {t1}) AS errors_prev FROM errors WHERE project_id = {{p:String}} AND timestamp >= {t2}"),
            &ps,
        )
        .await?;
    let top = state
        .ch
        .query(
            &format!("SELECT issue_id, count() AS events, uniq(if(user_id != '', user_id, anon_id)) AS users FROM errors WHERE project_id = {{p:String}} AND timestamp >= {t1} GROUP BY issue_id ORDER BY events DESC LIMIT 5"),
            &ps,
        )
        .await?;
    let traffic = state
        .ch
        .query(
            &format!(
                "SELECT uniqIf(visitor_id, timestamp >= {t1}) AS visitors, uniqIf(visitor_id, timestamp < {t1}) AS visitors_prev, \
                 countIf(type = 'pageview' AND timestamp >= {t1}) AS pageviews, countIf(type = 'pageview' AND timestamp < {t1}) AS pageviews_prev \
                 FROM events WHERE project_id = {{p:String}} AND timestamp >= {t2}"
            ),
            &ps,
        )
        .await?;
    let sessions = state
        .ch
        .query(
            &format!(
                "SELECT count() AS sessions, countIf(s_status = 'crashed') AS crashed FROM \
                 (SELECT session_id, argMax(status, timestamp) AS s_status FROM sessions WHERE project_id = {{p:String}} AND started >= {t1} GROUP BY session_id)"
            ),
            &ps,
        )
        .await?;
    let new_rows = sqlx::query("SELECT id FROM issues WHERE project_id = $1 AND first_seen >= $2 ORDER BY times_seen DESC LIMIT 5")
        .bind(&p.id)
        .bind(now - w)
        .fetch_all(&state.db)
        .await?;
    let new_count = sqlx::query("SELECT COUNT(*) AS n FROM issues WHERE project_id = $1 AND first_seen >= $2").bind(&p.id).bind(now - w).fetch_one(&state.db).await?.i("n");
    let slim = |i: &serde_json::Value| json!({"short_id": i["short_id"], "title": i["title"], "culprit": i["culprit"], "status": i["status"], "url": i["url"], "owners": i["owners"]});
    let mut new_issues = Vec::new();
    for r in &new_rows {
        if let Some(i) = crate::query::get_issue_row(state, &r.s("id")).await? {
            new_issues.push(slim(&i));
        }
    }
    let mut top_issues = Vec::new();
    for r in &top {
        if let Some(i) = crate::query::get_issue_row(state, r["issue_id"].as_str().unwrap_or("")).await? {
            let mut v = slim(&i);
            v["events"] = json!(n(&r["events"]));
            v["users"] = json!(n(&r["users"]));
            top_issues.push(v);
        }
    }
    let e = errs.first().cloned().unwrap_or(json!({}));
    let t = traffic.first().cloned().unwrap_or(json!({}));
    let s = sessions.first().cloned().unwrap_or(json!({}));
    let (sess, crashed) = (n(&s["sessions"]), n(&s["crashed"]));
    let anomalies = match crate::anomalies::detect_for(state, p, now, w).await {
        Ok(a) => a["anomalies"].as_array().map(|v| v.iter().take(8).cloned().collect::<Vec<_>>()).unwrap_or_default(),
        Err(e) => {
            tracing::warn!("anomaly detection for {} failed: {e:#}", p.slug);
            Vec::new()
        }
    };
    Ok(json!({
        "anomalies": anomalies,
        "project": {"id": p.id, "slug": p.slug, "name": p.name},
        "errors": n(&e["errors"]), "errors_prev": n(&e["errors_prev"]),
        "new_issue_count": new_count, "new_issues": new_issues, "top_issues": top_issues,
        "sessions": sess,
        "crash_free_sessions": if sess > 0 { Some(((1.0 - crashed as f64 / sess as f64) * 10_000.0).round() / 10_000.0) } else { None },
        "visitors": n(&t["visitors"]), "visitors_prev": n(&t["visitors_prev"]),
        "pageviews": n(&t["pageviews"]), "pageviews_prev": n(&t["pageviews_prev"]),
        "feedback": crate::feedback::digest_block(state, p, now - w, now).await,
    }))
}

fn delta(now: i64, prev: i64) -> String {
    if prev == 0 {
        return String::new();
    }
    let pct = ((now - prev) as f64 / prev as f64 * 100.0).round() as i64;
    format!(" ({}{pct}%)", if pct >= 0 { "+" } else { "" })
}

/// Plain-text digest, shared by email and (with mrkdwn tweaks) Slack.
pub fn digest_lines(payload: &serde_json::Value, slack: bool) -> Vec<String> {
    let mut out = Vec::new();
    let projects = payload["projects"].as_array().cloned().unwrap_or_default();
    let esc = |s: &str| if slack { slack_escape(s) } else { s.to_string() };
    if let Some(t) = payload["narrative"].as_str().filter(|t| !t.is_empty() && !projects.is_empty()) {
        out.push(esc(t));
        out.push(String::new());
    }
    if projects.is_empty() {
        out.push(format!("No activity in {}.", payload["period"]["label"].as_str().unwrap_or("the last 24 hours")));
    }
    for p in projects {
        let name = esc(p["project"]["name"].as_str().unwrap_or(""));
        out.push(if slack { format!("*{name}*") } else { format!("== {name} ==") });
        let mut facts = vec![format!("{} errors{}", n(&p["errors"]), delta(n(&p["errors"]), n(&p["errors_prev"]))), format!("{} new issues", n(&p["new_issue_count"]))];
        if let Some(cf) = p["crash_free_sessions"].as_f64() {
            facts.push(format!("{:.2}% crash-free of {} sessions", cf * 100.0, n(&p["sessions"])));
        }
        if n(&p["visitors"]) > 0 || n(&p["visitors_prev"]) > 0 {
            facts.push(format!("{} visitors{}, {} pageviews{}", n(&p["visitors"]), delta(n(&p["visitors"]), n(&p["visitors_prev"])), n(&p["pageviews"]), delta(n(&p["pageviews"]), n(&p["pageviews_prev"]))));
        }
        out.push(facts.join(" · "));
        let unusual: Vec<_> = p["anomalies"].as_array().cloned().unwrap_or_default();
        if !unusual.is_empty() {
            out.push("Unusual:".into());
            out.extend(unusual.iter().map(|a| format!("{} {}", if slack { "•" } else { " " }, esc(a["sentence"].as_str().unwrap_or("")))));
        }
        let issue_line = |i: &serde_json::Value, extra: String| {
            let short = i["short_id"].as_str().unwrap_or("");
            let title = esc(i["title"].as_str().unwrap_or(""));
            if slack {
                format!("• <{}|{short}> {title}{extra}", i["url"].as_str().unwrap_or(""))
            } else {
                format!("  {short} {title}{extra}")
            }
        };
        let new: Vec<_> = p["new_issues"].as_array().cloned().unwrap_or_default();
        if !new.is_empty() {
            out.push("New:".into());
            out.extend(new.iter().map(|i| issue_line(i, String::new())));
        }
        let top: Vec<_> = p["top_issues"].as_array().cloned().unwrap_or_default();
        if !top.is_empty() {
            out.push("Top issues:".into());
            out.extend(top.iter().map(|i| issue_line(i, format!(" ({} events, {} users)", n(&i["events"]), n(&i["users"])))));
        }
        let fb = &p["feedback"];
        if n(&fb["count"]) > 0 {
            let mut line = format!("Feedback: {}{}", n(&fb["count"]), delta(n(&fb["count"]), n(&fb["previous"])));
            let split: Vec<String> = ["negative", "mixed", "neutral", "positive"]
                .iter()
                .filter(|k| n(&fb["sentiment"][**k]) > 0)
                .map(|k| format!("{} {k}", n(&fb["sentiment"][*k])))
                .collect();
            if !split.is_empty() {
                line.push_str(&format!(" ({})", split.join(", ")));
            }
            let topics: Vec<String> = fb["top_topics"].as_array().into_iter().flatten().map(|t| format!("{} ({})", t["topic"].as_str().unwrap_or(""), n(&t["count"]))).collect();
            if !topics.is_empty() {
                line.push_str(&format!(" · top topics: {}", topics.join(", ")));
            }
            out.push(esc(&line));
            for q in fb["negative_quotes"].as_array().into_iter().flatten() {
                out.push(format!("{} {}: \"{}\"", if slack { "•" } else { " " }, q["short_id"].as_str().unwrap_or(""), esc(q["message"].as_str().unwrap_or("").replace('\n', " ").as_str())));
            }
        }
        out.push(String::new());
    }
    out
}

fn slack_digest_message(payload: &serde_json::Value, _public_url: &str) -> serde_json::Value {
    let text = digest_lines(payload, true).join("\n");
    let title = payload["title"].as_str().unwrap_or("Vaka daily digest");
    json!({
        "text": title,
        "blocks": [
            {"type": "header", "text": {"type": "plain_text", "text": title}},
            {"type": "section", "text": {"type": "mrkdwn", "text": crate::util::truncate(&text, 2900)}},
        ],
        "unfurl_links": false,
    })
}

async fn send_digest_email(state: &AppState, to: &str, payload: &serde_json::Value) -> anyhow::Result<String> {
    let Some(key) = &state.config.resend_api_key else {
        anyhow::bail!("email digests need VAKA_RESEND_API_KEY");
    };
    let title = payload["title"].as_str().unwrap_or("Vaka daily digest").to_string();
    let text = format!("{title}\n\n{}", digest_lines(payload, false).join("\n"));
    let html = format!("<pre style=\"font-family:ui-monospace,monospace\">{}</pre>", html_escape(&text));
    let resp = state
        .http
        .post(format!("{}/emails", state.config.resend_api_url))
        .bearer_auth(key)
        .json(&json!({
            "from": state.config.email_from,
            "to": to.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).collect::<Vec<_>>(),
            "subject": title,
            "text": text,
            "html": html,
        }))
        .timeout(Duration::from_secs(15))
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        anyhow::bail!("Resend returned {status}: {}", resp.text().await.unwrap_or_default());
    }
    Ok(format!("Resend {status}"))
}

/// Every 5 minutes, look for issues whose last-hour volume is a spike.
pub fn spawn_spike_detector(state: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(300));
        loop {
            tick.tick().await;
            if crate::readonly::requested() {
                continue; // metadata database migration in progress
            }
            if let Err(e) = detect_spikes(&state).await {
                tracing::warn!("spike detection failed: {e:#}");
            }
        }
    });
}

async fn detect_spikes(state: &AppState) -> anyhow::Result<()> {
    let has_rules = sqlx::query("SELECT COUNT(*) AS n FROM alert_rules WHERE enabled = 1 AND trigger = 'spike'")
        .fetch_one(&state.db)
        .await?
        .i("n");
    if has_rules == 0 {
        return Ok(());
    }
    let rows = state
        .ch
        .query(
            "SELECT project_id, issue_id, countIf(timestamp > now64(3) - INTERVAL 1 HOUR) AS last_hour, \
             countIf(timestamp <= now64(3) - INTERVAL 1 HOUR) / 24 AS hourly_avg \
             FROM errors WHERE timestamp > now64(3) - INTERVAL 25 HOUR GROUP BY project_id, issue_id \
             HAVING last_hour >= 10 AND last_hour > 3 * hourly_avg",
            &[],
        )
        .await?;
    for r in rows {
        let project_id = r["project_id"].as_str().unwrap_or("");
        let issue_id = r["issue_id"].as_str().unwrap_or("");
        if let Some(project) = crate::projects::find(state, project_id).await? {
            dispatch(state, &project, issue_id, "spike", Some(json!({"last_hour": r["last_hour"], "hourly_avg_prev_24h": r["hourly_avg"]})), None).await?;
        }
    }
    Ok(())
}

/// Send a test notification for a rule (used by the API "test" endpoint).
pub async fn test_rule(state: &AppState, rule_id: &str) -> anyhow::Result<String> {
    let row = sqlx::query(&format!(
        "SELECT {RULE_COLS} FROM alert_rules WHERE id = $1"
    ))
    .bind(rule_id)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| anyhow::anyhow!("rule not found"))?;
    let rule = rule_from_row(&row);
    if rule.trigger == "digest" {
        return send_digest(
            state,
            &rule,
            &crate::secretbox::open(&row.s("secret"))?,
            now_ms(),
        )
        .await;
    }
    if rule.trigger == "perf_regression" {
        let sent = perf_regression_for_rule(
            state,
            &rule,
            &crate::secretbox::open(&row.s("secret"))?,
            true,
        )
        .await?;
        if !sent.is_empty() {
            return Ok(sent.join("; "));
        }
    }
    if crate::agents::is_alert_trigger(&rule.trigger) {
        let sent = crate::agents::eval_rule(state, &rule, &crate::secretbox::open(&row.s("secret"))?, true).await?;
        if !sent.is_empty() {
            return Ok(sent.join("; "));
        }
    }
    if rule.trigger == crate::metric_alerts::TRIGGER {
        // The real reading when the metric exists, so a test shows what the rule would see now.
        let payload = crate::metric_alerts::current(state, &rule).await.unwrap_or_else(|| crate::metric_alerts::test_payload(state, &rule));
        return send(state, &rule, &crate::secretbox::open(&row.s("secret"))?, &rule.trigger, "", &payload, &format!("test-{}", new_id())).await;
    }
    if is_monitor_trigger(&rule.trigger) {
        let payload = json!({
            "trigger": rule.trigger,
            "project": {"id": rule.project_id, "slug": "", "name": "Vaka test"},
            "monitor": {"id": "test", "slug": "nightly-backup", "name": "Nightly backup (test)", "kind": "heartbeat", "environment": "production", "schedule": "every 1d", "target": "example.com:443", "last_error": "no check-in for the run expected at 03:00 (test alert)"},
            "incident": {"id": "test", "kind": "down", "open": rule.trigger == "monitor_down", "test": true},
            "details": {"downtime_ms": 720_000, "days_left": 9, "test": true},
            "url": state.config.public_url,
            "sent_at": crate::util::iso_time(now_ms()),
        });
        return send(state, &rule, &crate::secretbox::open(&row.s("secret"))?, &rule.trigger, "", &payload, &format!("test-{}", new_id())).await;
    }
    if rule.trigger == "new_feedback" {
        let payload = json!({
            "trigger": "new_feedback",
            "project": {"id": rule.project_id, "slug": "", "name": "Vaka test"},
            "feedback": {"id": "test", "short_id": "TEST-F1", "message": "Test feedback from Vaka: the checkout button does nothing.", "sentiment": "negative", "topics": ["checkout"], "release": "1.0.0", "attachments": [], "test": true},
            "url": state.config.public_url,
            "sent_at": crate::util::iso_time(now_ms()),
        });
        return send(
            state,
            &rule,
            &crate::secretbox::open(&row.s("secret"))?,
            "new_feedback",
            "",
            &payload,
            &format!("test-{}", new_id()),
        )
        .await;
    }
    let payload = json!({
        "trigger": "test",
        "project": {"id": rule.project_id, "slug": "", "name": "Vaka test"},
        "issue": {"title": "Test alert from Vaka", "culprit": "", "times_seen": 0, "last_release": ""},
        "url": state.config.public_url,
        "sent_at": crate::util::iso_time(now_ms()),
    });
    send(
        state,
        &rule,
        &crate::secretbox::open(&row.s("secret"))?,
        "test",
        "",
        &payload,
        &format!("test-{}", new_id()),
    )
    .await
}

#[allow(dead_code)]
fn _assert_sha(_: Sha256) {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn digest_schedule_and_text() {
        let day = 1_763_000_000_000 - 1_763_000_000_000 % 86_400_000;
        let h = 3_600_000;
        let utc8 = Schedule::parse(&json!({"hour": 8})).unwrap();
        assert_eq!(utc8.last_due(day + 5 * h).unwrap(), day - 16 * h);
        assert_eq!(utc8.last_due(day + 9 * h).unwrap(), day + 8 * h);
        // Stockholm is UTC+1 in November.
        let sthlm = Schedule::parse(&json!({"hour": 8, "timezone": "Europe/Stockholm"})).unwrap();
        assert_eq!(sthlm.last_due(day + 9 * h).unwrap(), day + 7 * h);
        // 2025-11-13 is a Thursday; the last Monday 08:00 UTC is three days earlier.
        let weekly = Schedule::parse(&json!({"frequency": "weekly", "weekday": "Monday", "hour": 8})).unwrap();
        assert_eq!(weekly.last_due(day + 9 * h).unwrap(), day - 3 * 86_400_000 + 8 * h);
        assert_eq!(weekly.window_ms(), 7 * 86_400_000);
        assert_eq!(weekly.describe(), "weekly on Monday at 08:00 UTC");
        assert!(Schedule::parse(&json!({"timezone": "Mars/Olympus"})).is_err());
        assert!(Schedule::parse(&json!({"hour": 24})).is_err());
        assert!(Schedule::parse(&json!({"frequency": "hourly"})).is_err());
        let with_anomaly = json!({"narrative": "Errors doubled.", "projects": [{"project": {"name": "Web"}, "errors": 1, "errors_prev": 0, "new_issue_count": 0,
            "anomalies": [{"sentence": "Errors are up 100%."}]}]});
        let text = digest_lines(&with_anomaly, false).join("\n");
        assert!(text.starts_with("Errors doubled."), "{text}");
        assert!(text.contains("Unusual:\n  Errors are up 100%."), "{text}");
        let payload = json!({"projects": [{"project": {"name": "Web <prod>"}, "errors": 12, "errors_prev": 10, "new_issue_count": 1,
            "new_issues": [{"short_id": "WEB-3", "title": "TypeError", "url": "https://v/x"}], "top_issues": [], "sessions": 0,
            "crash_free_sessions": null, "visitors": 5, "visitors_prev": 0, "pageviews": 9, "pageviews_prev": 0}]});
        let slack = digest_lines(&payload, true).join("\n");
        assert!(slack.contains("*Web &lt;prod&gt;*"), "{slack}");
        assert!(slack.contains("12 errors (+20%)"), "{slack}");
        assert!(slack.contains("<https://v/x|WEB-3> TypeError"), "{slack}");
        let msg = slack_issue_message("new_issue", &json!({"project": {"name": "Web"}, "url": "https://v/i", "issue": {"short_id": "WEB-3", "title": "a < b", "times_seen": 2, "owners": ["a@x.se"]}}));
        assert!(msg["blocks"][0]["text"]["text"].as_str().unwrap().contains("a &lt; b"));
        assert!(msg["blocks"][0]["text"]["text"].as_str().unwrap().contains("owners a@x.se"));
    }

    #[test]
    fn hmac_matches_known_vector() {
        // RFC 4231 test case 2
        let mac = super::sign("Jefe", b"what do ya want for nothing?");
        assert_eq!(mac, "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    }
}
