//! `metric_threshold` alert rules: a custom metric's aggregate over a trailing window compared
//! with a value, checked every minute. A rule notifies once when the condition starts to hold
//! (`status: "firing"`) and once when it stops (`status: "resolved"`).
//!
//! Filters: `metric` (required), `aggregate` (default by kind), `op` (`>` default, `>=`, `<`,
//! `<=`), `value` (number; defaults to the rule's `threshold`), `window` (default `5m`, 1m to
//! 24h), `tags` ({key: value}), `environment`, `kind`.

use crate::alerts::{deliver_new, rule_from_row, Rule, RULE_COLS};
use crate::db::RowExt;
use crate::state::AppState;
use crate::util::{iso_time, now_ms};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

pub const TRIGGER: &str = "metric_threshold";
const OPS: &[&str] = &[">", ">=", "<", "<="];

/// Last known state per rule id (true = firing). Filled from the last delivery after a restart.
static FIRING: once_cell::sync::Lazy<Mutex<HashMap<String, bool>>> = once_cell::sync::Lazy::new(Default::default);

fn window_ms(f: &Value) -> Option<i64> {
    let w = f["window"].as_str().unwrap_or("5m");
    let now = 10_000_000_000_000;
    crate::util::parse_time_expr(w, now).map(|t| now - t).filter(|ms| (60_000..=86_400_000).contains(ms))
}

/// Check a rule's filters (on create and update).
pub fn validate(project: Option<&str>, filters: &Option<Value>, threshold: Option<i64>) -> Result<(), String> {
    if project.is_none() {
        return Err("metric_threshold rules need a `project`".into());
    }
    let f = filters.clone().unwrap_or(Value::Null);
    if f["metric"].as_str().unwrap_or("").is_empty() {
        return Err("metric_threshold rules need filters.metric (a metric name, see list_metrics)".into());
    }
    if let Some(op) = f.get("op") {
        if !op.as_str().is_some_and(|o| OPS.contains(&o)) {
            return Err(format!("filters.op must be one of {}", OPS.join(" ")));
        }
    }
    if f.get("value").is_none() && threshold.is_none() {
        return Err("give filters.value (a number) or threshold to compare the metric with".into());
    }
    if f.get("window").is_some() && window_ms(&f).is_none() {
        return Err("filters.window must be a duration from 1m to 24h, like 5m or 1h".into());
    }
    if let Some(k) = f.get("kind").and_then(|k| k.as_str()) {
        if !crate::metrics::KINDS.contains(&k) {
            return Err(format!("filters.kind must be one of {}", crate::metrics::KINDS.join(", ")));
        }
    }
    Ok(())
}

fn compare(op: &str, v: f64, limit: f64) -> bool {
    match op {
        ">=" => v >= limit,
        "<" => v < limit,
        "<=" => v <= limit,
        _ => v > limit,
    }
}

/// Evaluate one rule now: the payload to send (when the state changed), plus the current reading.
async fn evaluate(state: &AppState, rule: &Rule) -> anyhow::Result<Option<(bool, Value)>> {
    let f = &rule.filters;
    let Some(project_id) = rule.project_id.clone().filter(|p| !p.is_empty()) else { return Ok(None) };
    let Some(project) = crate::projects::find(state, &project_id).await? else { return Ok(None) };
    let win = window_ms(f).unwrap_or(300_000);
    let op = f["op"].as_str().unwrap_or(">");
    let limit = f["value"].as_f64().unwrap_or(rule.threshold as f64);
    let tags: BTreeMap<String, String> = f["tags"].as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), crate::models::value_to_string(v))).collect()).unwrap_or_default();
    let now = now_ms();
    let q = crate::metrics::QueryParams {
        project: project.id.clone(),
        name: f["metric"].as_str().unwrap_or("").to_string(),
        kind: f["kind"].as_str().map(String::from),
        aggregate: f["aggregate"].as_str().map(String::from),
        since: Some(iso_time(now - win)),
        until: Some(iso_time(now)),
        environment: f["environment"].as_str().map(String::from),
        release: None,
        tags,
        include_traces: false,
    };
    let opts = crate::timeseries::SeriesOpts { interval: Some("1d".into()), ..Default::default() };
    let r = match crate::metrics::query_metric(state, &crate::auth::Principal::system(), q, opts).await {
        Ok(r) => r,
        // Unknown metric (not sent yet, or expired): nothing to compare.
        Err(e) if e.0 == axum::http::StatusCode::BAD_REQUEST => return Ok(None),
        Err(e) => anyhow::bail!("{}", e.1),
    };
    let zero = matches!(r["aggregate"].as_str(), Some("sum" | "count" | "rate" | "uniq"));
    let value = match r["total"]["value"].as_f64() {
        Some(v) => v,
        None if zero => 0.0,
        None => return Ok(None),
    };
    let firing = compare(op, value, limit);
    let payload = json!({
        "trigger": TRIGGER,
        "status": if firing { "firing" } else { "resolved" },
        "project": {"id": project.id, "slug": project.slug, "name": project.name},
        "metric": r["metric"],
        "aggregate": r["aggregate"],
        "condition": {"op": op, "value": limit, "window": f["window"].as_str().unwrap_or("5m"), "tags": f["tags"], "environment": f["environment"]},
        "value": value,
        "points": r["total"]["count"],
        "rule": {"id": rule.id, "name": rule.name},
        "url": format!(
            "{}/api/v1/projects/{}/metrics/query?name={}&since=6h&interval=5m&include_traces=true",
            state.config.public_url, project.slug, urlencode(f["metric"].as_str().unwrap_or(""))
        ),
        "next": "query_metric with include_traces=true and since around the alert time, then get_trace or get_fix_context",
        "sent_at": iso_time(now),
    });
    Ok(Some((firing, payload)))
}

fn urlencode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

async fn was_firing(state: &AppState, rule_id: &str) -> bool {
    if let Some(v) = FIRING.lock().unwrap_or_else(|e| e.into_inner()).get(rule_id) {
        return *v;
    }
    let last = sqlx::query("SELECT payload FROM alert_deliveries WHERE rule_id = $1 AND trigger = $2 AND status != 'skipped' ORDER BY created_at DESC LIMIT 1")
        .bind(rule_id)
        .bind(TRIGGER)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten()
        .and_then(|r| serde_json::from_str::<Value>(&r.s("payload")).ok());
    last.is_some_and(|p| p["status"] == "firing")
}

/// Run every enabled `metric_threshold` rule (called each minute by the alert worker).
pub async fn check(state: &AppState) -> anyhow::Result<()> {
    let rows = sqlx::query(&format!("SELECT {RULE_COLS} FROM alert_rules WHERE enabled = 1 AND trigger = '{TRIGGER}'")).fetch_all(&state.db).await?;
    for row in rows {
        let rule = rule_from_row(&row);
        let res = match evaluate(state, &rule).await {
            Ok(Some(r)) => r,
            Ok(None) => continue,
            Err(e) => {
                tracing::warn!(rule = %rule.id, "metric alert check failed: {e:#}");
                continue;
            }
        };
        let (firing, payload) = res;
        let before = was_firing(state, &rule.id).await;
        FIRING.lock().unwrap_or_else(|e| e.into_inner()).insert(rule.id.clone(), firing);
        if firing == before {
            continue;
        }
        let secret = crate::secretbox::open(&row.s("secret"))?;
        let subject = format!("metric:{}", rule.filters["metric"].as_str().unwrap_or(""));
        if let Err(e) = deliver_new(state, &rule, &secret, TRIGGER, &subject, payload).await {
            tracing::warn!("metric alert via {} failed: {e:#}", rule.channel);
        }
    }
    Ok(())
}

/// One line for Slack, email subjects and SMS.
pub fn text(payload: &Value) -> String {
    let m = &payload["metric"];
    let c = &payload["condition"];
    let unit = m["unit"].as_str().filter(|u| *u != "none").map(|u| format!(" {u}")).unwrap_or_default();
    let tags = c["tags"].as_object().filter(|t| !t.is_empty()).map(|t| {
        let parts: Vec<String> = t.iter().map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or(""))).collect();
        format!(" {{{}}}", parts.join(", "))
    });
    let what = format!(
        "{}({}){} over {}",
        payload["aggregate"].as_str().unwrap_or(""),
        m["name"].as_str().unwrap_or(""),
        tags.unwrap_or_default(),
        c["window"].as_str().unwrap_or("")
    );
    let project = payload["project"]["name"].as_str().unwrap_or("");
    let v = fmt(&payload["value"]);
    let limit = fmt(&c["value"]);
    if payload["status"] == "resolved" {
        format!("Resolved: {what} is {v}{unit}, no longer {} {limit} [{project}]", c["op"].as_str().unwrap_or(">"))
    } else {
        format!("{what} is {v}{unit} ({} {limit}) [{project}]", c["op"].as_str().unwrap_or(">"))
    }
}

fn fmt(v: &Value) -> String {
    match v.as_f64() {
        Some(f) if f.fract() == 0.0 && f.abs() < 1e15 => format!("{}", f as i64),
        Some(f) => format!("{:.3}", f).trim_end_matches('0').to_string(),
        None => "?".into(),
    }
}

/// The rule's payload for the current reading (`status` firing or resolved), if the metric exists.
pub async fn current(state: &AppState, rule: &Rule) -> Option<Value> {
    evaluate(state, rule).await.ok().flatten().map(|(_, mut p)| {
        p["test"] = json!(true);
        p
    })
}

/// Payload for the rule "test" endpoint when the metric has no data.
pub fn test_payload(state: &AppState, rule: &Rule) -> Value {
    let f = &rule.filters;
    json!({
        "trigger": TRIGGER,
        "status": "firing",
        "test": true,
        "project": {"id": rule.project_id, "slug": "", "name": "Vaka test"},
        "metric": {"name": f["metric"].as_str().unwrap_or("checkout.failed"), "kind": "counter", "unit": "none"},
        "aggregate": f["aggregate"].as_str().unwrap_or("sum"),
        "condition": {"op": f["op"].as_str().unwrap_or(">"), "value": f["value"].as_f64().unwrap_or(rule.threshold as f64), "window": f["window"].as_str().unwrap_or("5m"), "tags": f["tags"], "environment": f["environment"]},
        "value": f["value"].as_f64().unwrap_or(rule.threshold as f64) + 1.0,
        "rule": {"id": rule.id, "name": rule.name},
        "url": state.config.public_url,
        "sent_at": iso_time(now_ms()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_filters() {
        let f = |v: Value| Some(v);
        assert!(validate(None, &f(json!({"metric": "x", "value": 1})), None).is_err());
        assert!(validate(Some("p"), &f(json!({"value": 1})), None).is_err());
        assert!(validate(Some("p"), &f(json!({"metric": "x"})), None).is_err());
        assert!(validate(Some("p"), &f(json!({"metric": "x"})), Some(5)).is_ok());
        assert!(validate(Some("p"), &f(json!({"metric": "x", "value": 1, "op": "!="})), None).is_err());
        assert!(validate(Some("p"), &f(json!({"metric": "x", "value": 1, "window": "30s"})), None).is_err());
        assert!(validate(Some("p"), &f(json!({"metric": "x", "value": 1, "window": "2d"})), None).is_err());
        assert!(validate(Some("p"), &f(json!({"metric": "x", "value": 1.5, "window": "15m", "op": "<="})), None).is_ok());
    }

    #[test]
    fn text_reads_well() {
        let p = json!({"status": "firing", "project": {"name": "Shop"}, "metric": {"name": "checkout.failed", "unit": "none"}, "aggregate": "sum",
            "condition": {"op": ">", "value": 10.0, "window": "5m", "tags": {"region": "eu"}}, "value": 14.0});
        assert_eq!(text(&p), "sum(checkout.failed) {region=eu} over 5m is 14 (> 10) [Shop]");
        let mut r = p.clone();
        r["status"] = json!("resolved");
        r["value"] = json!(2.5);
        assert_eq!(text(&r), "Resolved: sum(checkout.failed) {region=eu} over 5m is 2.5, no longer > 10 [Shop]");
        assert!(compare(">=", 10.0, 10.0) && !compare(">", 10.0, 10.0) && compare("<", 1.0, 2.0));
    }
}
