//! Tracking plan: the events an app is meant to send, with descriptions, owners, expected
//! properties and their types, and a status (expected, deprecated, hidden). Vaka compares the
//! plan with what actually arrives (`violations`), and `list_event_names` shows plan metadata
//! and leaves hidden events out.

use crate::auth::{ApiError, Principal};
use crate::db::RowExt;
use crate::query::{project_for, QResult};
use crate::state::AppState;
use crate::util::{iso_time, now_ms, parse_time_expr};
use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

const MAX_EVENTS: usize = 500;
const MAX_PROPS: usize = 64;
const STATUSES: &[&str] = &["expected", "deprecated", "hidden"];
const TYPES: &[&str] = &["string", "number", "boolean", "any"];

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct PropSpec {
    /// string, number, boolean or any (default any).
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub ty: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct PlanEvent {
    pub event: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub owner: String,
    /// expected (default), deprecated or hidden.
    #[serde(default)]
    pub status: Option<String>,
    /// Expected properties. When given, other property keys count as unexpected.
    #[serde(default)]
    pub properties: BTreeMap<String, PropSpec>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SetPlan {
    #[serde(default)]
    pub events: Vec<PlanEvent>,
    /// Event names to remove from the plan.
    #[serde(default)]
    pub remove: Vec<String>,
    /// true: the given events become the whole plan (others are removed).
    #[serde(default)]
    pub replace: bool,
}

fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 200 && !s.chars().any(char::is_control)
}

impl PlanEvent {
    fn normalize(mut self) -> QResult<PlanEvent> {
        self.event = self.event.trim().to_string();
        if !valid_name(&self.event) {
            return Err(ApiError::bad("each plan entry needs `event`, 1 to 200 characters"));
        }
        let status = self.status.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("expected").to_lowercase();
        if !STATUSES.contains(&status.as_str()) {
            return Err(ApiError::bad(format!("status of `{}` must be one of {}", self.event, STATUSES.join(", "))));
        }
        self.status = Some(status);
        self.description = crate::util::truncate(self.description.trim(), 1000);
        self.owner = crate::util::truncate(self.owner.trim(), 200);
        if self.properties.len() > MAX_PROPS {
            return Err(ApiError::bad(format!("at most {MAX_PROPS} properties per event")));
        }
        for (k, spec) in self.properties.iter_mut() {
            if k.is_empty() || k.len() > 128 {
                return Err(ApiError::bad(format!("bad property name `{k}` in `{}`", self.event)));
            }
            let ty = spec.ty.as_deref().unwrap_or("any").to_lowercase();
            if !TYPES.contains(&ty.as_str()) {
                return Err(ApiError::bad(format!("type of `{}.{k}` must be one of {}", self.event, TYPES.join(", "))));
            }
            spec.ty = Some(ty);
            spec.description = crate::util::truncate(spec.description.trim(), 500);
        }
        Ok(self)
    }

    fn status(&self) -> &str {
        self.status.as_deref().unwrap_or("expected")
    }
}

/// The stored plan for a project, by event name.
pub async fn load(state: &AppState, project_id: &str) -> QResult<BTreeMap<String, PlanEvent>> {
    let rows = sqlx::query("SELECT event, description, owner, status, properties FROM tracking_plan WHERE project_id = $1")
        .bind(project_id)
        .fetch_all(&state.db)
        .await?;
    Ok(rows
        .iter()
        .map(|r| {
            let e = PlanEvent {
                event: r.s("event"),
                description: r.s("description"),
                owner: r.s("owner"),
                status: Some(r.s("status")),
                properties: serde_json::from_str(&r.s("properties")).unwrap_or_default(),
            };
            (e.event.clone(), e)
        })
        .collect())
}

/// Built-in events that are never "unexpected".
fn builtin(name: &str) -> bool {
    matches!(name, "pageview" | "screen_view") || name.starts_with('$')
}

pub async fn get_plan(state: &AppState, p: &Principal, project: &str, volume: bool) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    let plan = load(state, &proj.id).await?;
    let mut seen: HashMap<String, (i64, String)> = HashMap::new();
    if volume && !plan.is_empty() {
        let names: Vec<&String> = plan.keys().collect();
        let rows = state
            .ch
            .query(
                "SELECT name, count() AS n, formatDateTime(max(timestamp), '%Y-%m-%dT%H:%i:%SZ') AS last_seen FROM events \
                 WHERE project_id = {p:String} AND timestamp >= now64(3) - INTERVAL 7 DAY AND has({names:Array(String)}, name) GROUP BY name",
                &[("p", proj.id.clone()), ("names", ch_array(&names))],
            )
            .await?;
        for r in rows {
            seen.insert(r["name"].as_str().unwrap_or("").to_string(), (num(&r["n"]), r["last_seen"].as_str().unwrap_or("").to_string()));
        }
    }
    let events: Vec<Value> = plan
        .values()
        .map(|e| {
            let mut v = serde_json::to_value(e).unwrap_or_default();
            if volume {
                let (n, last) = seen.get(&e.event).cloned().unwrap_or((0, String::new()));
                v["events_7d"] = json!(n);
                v["last_seen"] = if last.is_empty() { Value::Null } else { json!(last) };
            }
            v
        })
        .collect();
    Ok(json!({
        "project": proj.slug,
        "events": events,
        "hint": if events.is_empty() { "The plan is empty. Add events with set_tracking_plan, then check tracking_plan_violations." } else { "Use tracking_plan_violations to compare the plan with what arrives." },
    }))
}

pub async fn set_plan(state: &AppState, p: &Principal, project: &str, s: SetPlan) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    if !p.can_write(&proj.id) {
        return Err(ApiError::forbidden());
    }
    if s.events.len() > MAX_EVENTS {
        return Err(ApiError::bad(format!("at most {MAX_EVENTS} events per call")));
    }
    let events = s.events.into_iter().map(PlanEvent::normalize).collect::<QResult<Vec<_>>>()?;
    let now = now_ms();
    let who = p.label();
    let mut tx = state.db.begin().await?;
    if s.replace {
        sqlx::query("DELETE FROM tracking_plan WHERE project_id = $1").bind(&proj.id).execute(&mut *tx).await?;
    }
    let mut removed = 0;
    for name in &s.remove {
        removed += sqlx::query("DELETE FROM tracking_plan WHERE project_id = $1 AND event = $2").bind(&proj.id).bind(name.trim()).execute(&mut *tx).await?.rows_affected();
    }
    for e in &events {
        sqlx::query(
            "INSERT INTO tracking_plan (project_id, event, description, owner, status, properties, updated_at, updated_by) VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
             ON CONFLICT (project_id, event) DO UPDATE SET description = excluded.description, owner = excluded.owner, status = excluded.status, \
             properties = excluded.properties, updated_at = excluded.updated_at, updated_by = excluded.updated_by",
        )
        .bind(&proj.id)
        .bind(&e.event)
        .bind(&e.description)
        .bind(&e.owner)
        .bind(e.status())
        .bind(serde_json::to_string(&e.properties).map_err(anyhow::Error::from)?)
        .bind(now)
        .bind(&who)
        .execute(&mut *tx)
        .await?;
    }
    let total = sqlx::query("SELECT COUNT(*) AS n FROM tracking_plan WHERE project_id = $1").bind(&proj.id).fetch_one(&mut *tx).await?.i("n");
    if total > MAX_EVENTS as i64 * 4 {
        return Err(ApiError::bad(format!("a tracking plan holds at most {} events", MAX_EVENTS * 4)));
    }
    tx.commit().await?;
    crate::auth::audit(state, &who, "set_tracking_plan", &proj.id, &format!("upserted={} removed={removed} replace={}", events.len(), s.replace)).await;
    Ok(json!({"project": proj.slug, "upserted": events.len(), "removed": removed, "replaced": s.replace, "events_in_plan": total}))
}

fn num(v: &Value) -> i64 {
    v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0)
}

/// A ClickHouse array literal for a `{x:Array(String)}` parameter.
pub fn ch_array<S: AsRef<str>>(items: &[S]) -> String {
    let quoted: Vec<String> = items.iter().map(|s| format!("'{}'", s.as_ref().replace('\\', "\\\\").replace('\'', "\\'"))).collect();
    format!("[{}]", quoted.join(","))
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct ViolationParams {
    pub since: Option<String>,
    pub limit: Option<i64>,
}

/// Compare the plan with the events that arrived in the window.
pub async fn violations(state: &AppState, p: &Principal, project: &str, v: ViolationParams) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    let plan = load(state, &proj.id).await?;
    let now = now_ms();
    let since = v.since.as_deref().and_then(|s| parse_time_expr(s, now)).unwrap_or(now - 7 * 86_400_000);
    let limit = v.limit.unwrap_or(50).clamp(1, 500) as usize;
    let base = [("p", proj.id.clone()), ("since", since.to_string())];
    let window = "project_id = {p:String} AND timestamp >= fromUnixTimestamp64Milli({since:Int64})";
    let names = state
        .ch
        .query(
            &format!(
                "SELECT name, count() AS n, uniq(visitor_id) AS visitors, formatDateTime(max(timestamp), '%Y-%m-%dT%H:%i:%SZ') AS last_seen, \
                 arraySlice(topK(3)(release), 1, 3) AS releases FROM events WHERE {window} GROUP BY name ORDER BY n DESC LIMIT 2000"
            ),
            &base,
        )
        .await?;
    let counts: HashMap<String, &Value> = names.iter().map(|r| (r["name"].as_str().unwrap_or("").to_string(), r)).collect();

    let mut unexpected_events = Vec::new();
    for r in &names {
        let n = r["name"].as_str().unwrap_or("");
        if !plan.contains_key(n) && !builtin(n) {
            unexpected_events.push(json!({"event": n, "events": num(&r["n"]), "visitors": r["visitors"], "last_seen": r["last_seen"], "top_releases": r["releases"]}));
        }
    }
    let mut missing_events = Vec::new();
    let mut deprecated_seen = Vec::new();
    for e in plan.values() {
        match (e.status(), counts.get(&e.event)) {
            ("expected", None) => missing_events.push(json!({"event": e.event, "owner": e.owner})),
            ("deprecated", Some(r)) => deprecated_seen.push(json!({"event": e.event, "events": num(&r["n"]), "last_seen": r["last_seen"], "top_releases": r["releases"], "owner": e.owner})),
            _ => {}
        }
    }

    // Property checks, for planned events that list properties and arrived in the window.
    let checked: Vec<&PlanEvent> = plan.values().filter(|e| !e.properties.is_empty() && counts.contains_key(&e.event)).collect();
    let mut property_issues = Vec::new();
    if !checked.is_empty() {
        let names: Vec<&str> = checked.iter().map(|e| e.event.as_str()).collect();
        let mut ps = base.to_vec();
        ps.push(("names", ch_array(&names)));
        let rows = state
            .ch
            .query(
                &format!(
                    "SELECT name, key, count() AS n, countIf(toFloat64OrNull(props[key]) IS NULL) AS not_number, \
                     countIf(lower(props[key]) NOT IN ('true', 'false', '1', '0')) AS not_boolean, any(props[key]) AS example \
                     FROM events ARRAY JOIN mapKeys(props) AS key WHERE {window} AND has({{names:Array(String)}}, name) GROUP BY name, key"
                ),
                &ps,
            )
            .await?;
        let mut by_event: HashMap<&str, Vec<&Value>> = HashMap::new();
        for r in &rows {
            by_event.entry(r["name"].as_str().unwrap_or("")).or_default().push(r);
        }
        for e in checked {
            let total = num(&counts[&e.event]["n"]);
            let keys = by_event.get(e.event.as_str()).cloned().unwrap_or_default();
            let mut issues = Vec::new();
            for k in &keys {
                let key = k["key"].as_str().unwrap_or("");
                match e.properties.get(key) {
                    None => {
                        // `screen` is added by mobile SDKs from the screen name.
                        if key != "screen" {
                            issues.push(json!({"kind": "unexpected_property", "property": key, "events": num(&k["n"]), "example": k["example"]}))
                        }
                    }
                    Some(spec) => {
                        let bad = match spec.ty.as_deref() {
                            Some("number") => num(&k["not_number"]),
                            Some("boolean") => num(&k["not_boolean"]),
                            _ => 0,
                        };
                        if bad > 0 {
                            issues.push(json!({"kind": "type_mismatch", "property": key, "expected": spec.ty, "events": bad, "example": k["example"]}));
                        }
                    }
                }
            }
            for (key, spec) in &e.properties {
                if !spec.required {
                    continue;
                }
                let present = keys.iter().find(|k| k["key"].as_str() == Some(key.as_str())).map(|k| num(&k["n"])).unwrap_or(0);
                if present < total {
                    issues.push(json!({"kind": "missing_required_property", "property": key, "events": total - present}));
                }
            }
            if !issues.is_empty() {
                property_issues.push(json!({"event": e.event, "events": total, "owner": e.owner, "issues": issues}));
            }
        }
    }
    let total_issues = unexpected_events.len() + missing_events.len() + deprecated_seen.len() + property_issues.len();
    unexpected_events.truncate(limit);
    missing_events.truncate(limit);
    property_issues.truncate(limit);
    Ok(json!({
        "project": proj.slug,
        "window": {"since": iso_time(since), "until": iso_time(now)},
        "events_in_plan": plan.len(),
        "ok": total_issues == 0,
        "unexpected_events": unexpected_events,
        "missing_expected_events": missing_events,
        "deprecated_events_still_sent": deprecated_seen,
        "property_issues": property_issues,
        "how_to_read": "unexpected_events: custom events not in the plan (pageview, screen_view and $-prefixed events are built in). missing_expected_events: planned as expected but none arrived. \
property_issues only cover planned events that list properties: keys not in the plan, required keys missing, and values that don't parse as the planned type. \
Values are stored as strings, so `string` and `any` never mismatch.",
    }))
}

// ---------------------------------------------------------------------------
// REST
// ---------------------------------------------------------------------------

type J = QResult<Json<Value>>;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/projects/{p}/tracking-plan", get(rest_get).put(rest_put))
        .route("/api/v1/projects/{p}/tracking-plan/violations", get(rest_violations))
}

#[derive(Deserialize)]
struct GetQuery {
    volume: Option<bool>,
}

async fn rest_get(State(s): State<AppState>, p: Principal, Path(project): Path<String>, Query(q): Query<GetQuery>) -> J {
    Ok(Json(get_plan(&s, &p, &project, q.volume.unwrap_or(true)).await?))
}

async fn rest_put(State(s): State<AppState>, p: Principal, Path(project): Path<String>, Json(body): Json<SetPlan>) -> J {
    Ok(Json(set_plan(&s, &p, &project, body).await?))
}

async fn rest_violations(State(s): State<AppState>, p: Principal, Path(project): Path<String>, Query(q): Query<ViolationParams>) -> J {
    Ok(Json(violations(&s, &p, &project, q).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_entries() {
        let e: PlanEvent = serde_json::from_value(json!({"event": " purchase ", "properties": {"amount": {"type": "Number", "required": true}, "plan": {}}})).unwrap();
        let e = e.normalize().unwrap();
        assert_eq!(e.event, "purchase");
        assert_eq!(e.status(), "expected");
        assert_eq!(e.properties["amount"].ty.as_deref(), Some("number"));
        assert_eq!(e.properties["plan"].ty.as_deref(), Some("any"));
        assert!(serde_json::from_value::<PlanEvent>(json!({"event": "x", "status": "gone"})).unwrap().normalize().is_err());
        assert!(serde_json::from_value::<PlanEvent>(json!({"event": "x", "properties": {"a": {"type": "date"}}})).unwrap().normalize().is_err());
        assert!(serde_json::from_value::<PlanEvent>(json!({"event": ""})).unwrap().normalize().is_err());
    }

    #[test]
    fn array_literal_escapes() {
        assert_eq!(ch_array(&["a", "it's", "b\\c"]), r"['a','it\'s','b\\c']");
        assert!(builtin("$rage_click") && builtin("pageview") && !builtin("signup"));
    }
}
