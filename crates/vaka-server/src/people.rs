//! People and accounts: user profiles, group (account) profiles, identity merge and group
//! analytics.
//!
//! Profiles are stored as an append-only log of property operations (`profile_ops`: set,
//! set_once, unset, add) and folded into current values at query time, so `set_once` and
//! `increment` stay correct without read-modify-write at ingest. Identity merge keeps a
//! `identities` table that maps an anonymous visitor id to the user id it later identified as;
//! `identity=auto` resolves through it, so a person counts once in funnels, retention,
//! stickiness, lifecycle and cohorts. Groups are a `groups` map on events (`{"company": "acme"}`)
//! and `identity=group:<type>` counts groups instead of people.

use crate::auth::{ApiError, Principal};
use crate::ingest::RequestCtx;
use crate::models::value_to_string;
use crate::query::{project_for, QResult};
use crate::state::{AppState, ProjectInfo};
use crate::util::{ch_time, iso_time, now_ms, parse_time_expr, parse_timestamp, truncate};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub const MAX_PROPS: usize = 64;
pub const MAX_GROUPS: usize = 8;

/// Property operations shared by `user` and `group` ingest items.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ProfileOps {
    /// Set (overwrite) these properties. `properties` is accepted too.
    #[serde(default, alias = "properties")]
    pub set: BTreeMap<String, Value>,
    /// Set only if the property has no value yet (e.g. `first_seen_plan`).
    #[serde(default)]
    pub set_once: BTreeMap<String, Value>,
    /// Remove these properties.
    #[serde(default)]
    pub unset: Vec<String>,
    /// Add to numeric properties (negative to subtract). `add` is accepted too.
    #[serde(default, alias = "add")]
    pub increment: BTreeMap<String, f64>,
    #[serde(default)]
    pub timestamp: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UserItem {
    pub user_id: String,
    #[serde(flatten)]
    pub ops: ProfileOps,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GroupItem {
    #[serde(alias = "group")]
    pub group_type: String,
    pub group_id: String,
    #[serde(flatten)]
    pub ops: ProfileOps,
}

/// Links the device's anonymous id (or, on the web, today's cookieless visitor) to a user id.
#[derive(Debug, Clone, Deserialize)]
pub struct IdentifyItem {
    pub user_id: String,
    #[serde(default)]
    pub anon_id: Option<String>,
    #[serde(default)]
    pub timestamp: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProfileOpRow {
    pub project_id: String,
    /// `user` or `group:<type>`.
    pub kind: String,
    pub entity_id: String,
    pub key: String,
    pub op: &'static str,
    pub value: String,
    pub num: f64,
    pub timestamp: String,
    pub retention_days: u16,
}

#[derive(Debug, Clone, Serialize)]
pub struct IdentityRow {
    pub project_id: String,
    pub visitor_id: String,
    pub user_id: String,
    pub timestamp: String,
    pub retention_days: u16,
}

/// Group types name a map key and appear in SQL, so they are restricted to a safe charset.
pub fn valid_name(t: &str) -> bool {
    !t.is_empty() && t.len() <= 64 && t.chars().all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
}

fn valid_key(k: &str) -> bool {
    !k.is_empty() && k.len() <= 128 && k.chars().all(|c| c.is_ascii_alphanumeric() || "_-.$".contains(c))
}

/// Groups as stored on an event: at most 8, types validated, ids truncated.
pub fn group_map(groups: &BTreeMap<String, Value>) -> BTreeMap<String, String> {
    groups
        .iter()
        .filter(|(k, _)| valid_name(k))
        .map(|(k, v)| (k.clone(), truncate(&value_to_string(v), 200)))
        .filter(|(_, v)| !v.is_empty())
        .take(MAX_GROUPS)
        .collect()
}

fn op_rows(project: &ProjectInfo, kind: String, entity_id: &str, ops: &ProfileOps) -> Result<Vec<ProfileOpRow>, String> {
    let entity_id = entity_id.trim();
    if entity_id.is_empty() {
        return Err("needs a non-empty id".into());
    }
    let n = ops.set.len() + ops.set_once.len() + ops.unset.len() + ops.increment.len();
    if n == 0 {
        return Err("needs at least one of `set`, `set_once`, `unset` or `increment`".into());
    }
    if n > MAX_PROPS {
        return Err(format!("at most {MAX_PROPS} property operations per item"));
    }
    let ts = ch_time(ops.timestamp.as_ref().and_then(parse_timestamp).unwrap_or_else(now_ms));
    let row = |key: &str, op: &'static str, value: String, num: f64| ProfileOpRow {
        project_id: project.id.clone(),
        kind: kind.clone(),
        entity_id: truncate(entity_id, 200),
        key: truncate(key, 128),
        op,
        value: truncate(&value, 1024),
        num,
        timestamp: ts.clone(),
        retention_days: project.retention_days as u16,
    };
    let mut rows = Vec::with_capacity(n);
    for (k, v) in &ops.set {
        rows.push(if v.is_null() { row(k, "unset", String::new(), 0.0) } else { row(k, "set", value_to_string(v), 0.0) });
    }
    for (k, v) in ops.set_once.iter().filter(|(_, v)| !v.is_null()) {
        rows.push(row(k, "set_once", value_to_string(v), 0.0));
    }
    for k in &ops.unset {
        rows.push(row(k, "unset", String::new(), 0.0));
    }
    for (k, v) in ops.increment.iter().filter(|(_, v)| v.is_finite()) {
        rows.push(row(k, "add", String::new(), *v));
    }
    Ok(rows.into_iter().filter(|r| !r.key.is_empty()).collect())
}

/// What one people item (`user`, `group`, `identify`/`alias`) turns into.
pub enum Parsed {
    Ops(Vec<ProfileOpRow>),
    Identity(IdentityRow),
}

pub fn is_people_type(t: &str) -> bool {
    matches!(t, "user" | "group" | "identify" | "alias")
}

pub fn parse_item(project: &ProjectInfo, ctx: &RequestCtx, salt: &str, raw: Value) -> Result<Parsed, String> {
    let ty = raw.get("type").and_then(|t| t.as_str()).unwrap_or("").to_string();
    match ty.as_str() {
        "user" => {
            let u: UserItem = serde_json::from_value(raw).map_err(|e| format!("invalid user item: {e} (needs `user_id` and `set`, `set_once`, `unset` or `increment`)"))?;
            op_rows(project, "user".into(), &u.user_id, &u.ops).map(Parsed::Ops).map_err(|e| format!("user item {e}"))
        }
        "group" => {
            let g: GroupItem = serde_json::from_value(raw).map_err(|e| format!("invalid group item: {e} (needs `group_type`, `group_id` and `set` or `properties`)"))?;
            if !valid_name(&g.group_type) {
                return Err("group_type must be 1 to 64 characters of letters, digits, `_`, `-` or `.`".into());
            }
            op_rows(project, format!("group:{}", g.group_type), &g.group_id, &g.ops).map(Parsed::Ops).map_err(|e| format!("group item {e}"))
        }
        _ => {
            let i: IdentifyItem = serde_json::from_value(raw).map_err(|e| format!("invalid identify item: {e} (needs `user_id`, plus `anon_id` on mobile)"))?;
            let user_id = i.user_id.trim();
            if user_id.is_empty() {
                return Err("identify items need a non-empty `user_id`".into());
            }
            let ts = i.timestamp.as_ref().and_then(parse_timestamp).unwrap_or_else(now_ms);
            Ok(Parsed::Identity(IdentityRow {
                project_id: project.id.clone(),
                visitor_id: crate::ingest::visitor_id(salt, &project.id, ctx, i.anon_id.as_deref()),
                user_id: truncate(user_id, 200),
                timestamp: ch_time(ts),
                retention_days: project.retention_days as u16,
            }))
        }
    }
}

/// Identified events link their visitor id to the user implicitly. Remember recent links so each
/// is written once per process (ClickHouse collapses repeats anyway).
pub fn implicit_identity(project: &ProjectInfo, visitor_id: &str, user_id: &str, timestamp: &str) -> Option<IdentityRow> {
    use std::sync::Mutex;
    static SEEN: once_cell::sync::Lazy<Mutex<std::collections::HashSet<String>>> = once_cell::sync::Lazy::new(|| Mutex::new(Default::default()));
    if visitor_id.is_empty() || user_id.is_empty() {
        return None;
    }
    let key = format!("{}|{visitor_id}|{user_id}", project.id);
    let mut seen = SEEN.lock().ok()?;
    if seen.len() > 200_000 {
        seen.clear();
    }
    if !seen.insert(key) {
        return None;
    }
    Some(IdentityRow {
        project_id: project.id.clone(),
        visitor_id: visitor_id.to_string(),
        user_id: user_id.to_string(),
        timestamp: timestamp.to_string(),
        retention_days: project.retention_days as u16,
    })
}

/// Profile and identity rows waiting to be written (buffered by the processor).
#[derive(Default)]
pub struct Pending {
    pub ops: Vec<ProfileOpRow>,
    pub identities: Vec<IdentityRow>,
}

impl Pending {
    pub fn len(&self) -> usize {
        self.ops.len() + self.identities.len()
    }

    pub fn spawn_flush(&mut self, state: &AppState) {
        if self.len() == 0 {
            return;
        }
        let batch = std::mem::take(self);
        let state = state.clone();
        tokio::spawn(async move { batch.flush(&state).await });
    }

    pub async fn flush(mut self, state: &AppState) {
        for attempt in 0..3u64 {
            if !self.ops.is_empty() {
                match state.ch.insert("profile_ops", &self.ops).await {
                    Ok(()) => self.ops.clear(),
                    Err(e) => tracing::warn!(attempt, "insert profile_ops: {e:#}"),
                }
            }
            if !self.identities.is_empty() {
                match state.ch.insert("identities", &self.identities).await {
                    Ok(()) => self.identities.clear(),
                    Err(e) => tracing::warn!(attempt, "insert identities: {e:#}"),
                }
            }
            if self.len() == 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500 * (attempt + 1))).await;
        }
        tracing::error!("dropping {} profile/identity rows: ClickHouse unavailable", self.len());
    }
}

// ---------------------------------------------------------------------------
// SQL building blocks
// ---------------------------------------------------------------------------

/// Current property values, one row per (project, kind, entity, key), folded from the op log:
/// the last `set`/`unset` wins; otherwise the first `set_once`; `add`s after the last set/unset
/// are summed on top (a missing or non-numeric base counts as 0).
pub fn values_sql(cond: &str) -> String {
    format!(
        "SELECT project_id, kind, entity_id, key, max(timestamp) AS updated, \
         countIf(op IN ('set', 'unset')) AS n_last, maxIf(timestamp, op IN ('set', 'unset')) AS t_last, \
         argMaxIf(op, timestamp, op IN ('set', 'unset')) AS last_op, argMaxIf(value, timestamp, op IN ('set', 'unset')) AS last_val, \
         countIf(op = 'set_once') AS n_once, argMinIf(value, timestamp, op = 'set_once') AS once_val, \
         groupArrayIf(num, op = 'add') AS add_nums, groupArrayIf(timestamp, op = 'add') AS add_ts, \
         arraySum(arrayFilter((x, t) -> t > t_last, add_nums, add_ts)) AS add_sum, arrayCount(t -> t > t_last, add_ts) AS n_add, \
         if(n_last > 0, if(last_op = 'set', CAST(last_val AS Nullable(String)), NULL), if(n_once > 0, CAST(once_val AS Nullable(String)), NULL)) AS base, \
         if(n_add > 0, toString(toFloat64OrZero(ifNull(base, '0')) + add_sum), base) AS val \
         FROM profile_ops WHERE {cond} GROUP BY project_id, kind, entity_id, key HAVING val IS NOT NULL"
    )
}

/// Scalar `(visitor ids, user ids)` for identity merge in project `{pparam}`.
fn identity_map(pparam: &str) -> String {
    format!(
        "(SELECT tuple(groupArray(visitor_id), groupArray(u)) FROM (SELECT visitor_id, argMax(user_id, timestamp) AS u FROM identities \
         WHERE project_id = {{{pparam}:String}} GROUP BY visitor_id LIMIT 1000000))"
    )
}

/// Who counts as "one" in people analytics, as an expression on `events` plus a row condition.
/// `visitor`: cookieless visitor id. `user`: identified events only. `auto`: the user id, with
/// anonymous visitors that later identified merged into their user. `group:<type>`: the group.
/// `pparam` names the query parameter holding the project id.
pub fn actor(identity: Option<&str>, default: &str, pparam: &str) -> QResult<(String, String)> {
    let id = identity.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(default);
    Ok(match id {
        "visitor" => ("visitor_id".into(), "1".into()),
        "user" => ("user_id".into(), "user_id != ''".into()),
        "auto" | "person" => {
            let m = identity_map(pparam);
            (format!("if(user_id != '', user_id, transform(visitor_id, tupleElement({m}, 1), tupleElement({m}, 2), visitor_id))"), "1".into())
        }
        other => match other.strip_prefix("group:") {
            Some(t) if valid_name(t) => (format!("groups['{t}']"), format!("groups['{t}'] != ''")),
            _ => return Err(ApiError::bad(format!("identity must be auto, user, visitor or group:<type>, not `{other}`"))),
        },
    })
}

pub fn valid_identity(identity: Option<&str>) -> QResult<()> {
    actor(identity, "auto", "p").map(|_| ())
}

/// Parse `user_prop:<key>` or `group_prop:<type>:<key>` into (kind, entity expression, key).
fn prop_dim(dim: &str) -> Option<QResult<(String, String, String)>> {
    let bad = |m: String| Some(Err(ApiError::bad(m)));
    if let Some(k) = dim.strip_prefix("user_prop:") {
        if !valid_key(k) {
            return bad(format!("user_prop key `{k}` must be 1 to 128 characters of letters, digits, `_`, `-`, `.` or `$`"));
        }
        return Some(Ok(("user".into(), "user_id".into(), k.into())));
    }
    let rest = dim.strip_prefix("group_prop:")?;
    let Some((t, k)) = rest.split_once(':') else { return bad("use group_prop:<group type>:<property>, e.g. group_prop:company:plan".into()) };
    if !valid_name(t) || !valid_key(k) {
        return bad(format!("bad group property `{dim}`: use group_prop:<group type>:<property> with letters, digits, `_`, `-`, `.`"));
    }
    Some(Ok((format!("group:{t}"), format!("groups['{t}']"), k.into())))
}

/// Filter events by a profile property (`user_prop:plan=pro`, `group_prop:company:tier=~gold`).
/// `~` means contains, `!` means not equal (including people without the property).
pub fn profile_filter(dim: &str, val: &str, name: &str) -> Option<QResult<(String, String)>> {
    let (kind, entity, key) = match prop_dim(dim)? {
        Ok(x) => x,
        Err(e) => return Some(Err(e)),
    };
    let values = values_sql(&format!("kind = '{kind}' AND key = '{key}'"));
    let (neg, cmp, v) = if let Some(v) = val.strip_prefix('~') {
        ("", format!("positionCaseInsensitive(val, {{{name}:String}}) > 0"), v)
    } else if let Some(v) = val.strip_prefix('!') {
        ("NOT ", format!("val = {{{name}:String}}"), v)
    } else {
        ("", format!("val = {{{name}:String}}"), val)
    };
    Some(Ok((format!("(project_id, {entity}) {neg}IN (SELECT project_id, entity_id FROM ({values}) WHERE {cmp})"), v.to_string())))
}

/// Breakdown expression for a profile property (needs `{p:String}` in the query).
pub fn profile_dimension(dim: &str) -> Option<String> {
    let (kind, entity, key) = prop_dim(dim)?.ok()?;
    let values = values_sql(&format!("project_id = {{p:String}} AND kind = '{kind}' AND key = '{key}'"));
    let s = format!("(SELECT tuple(groupArray(entity_id), groupArray(assumeNotNull(val))) FROM ({values}))");
    Some(format!("transform({entity}, tupleElement({s}, 1), tupleElement({s}, 2), '')"))
}

/// Values are stored as text; give numbers and booleans back their JSON type.
fn typed(v: Value) -> Value {
    let Some(s) = v.as_str() else { return v };
    match s {
        "true" => return json!(true),
        "false" => return json!(false),
        _ => {}
    }
    if !s.is_empty() && s.len() < 32 && !s.starts_with('+') && !(s.starts_with('0') && s.len() > 1 && !s.starts_with("0.")) {
        if let Ok(n) = s.parse::<i64>() {
            return json!(n);
        }
        if let Ok(f) = s.parse::<f64>() {
            if f.is_finite() && s.contains('.') {
                return json!(f);
            }
        }
    }
    if (s.starts_with('[') && s.ends_with(']')) || (s.starts_with('{') && s.ends_with('}')) {
        if let Ok(j) = serde_json::from_str::<Value>(s) {
            return j;
        }
    }
    Value::String(s.to_string())
}

fn since_ms(since: Option<&str>, default_days: i64) -> i64 {
    let now = now_ms();
    since.and_then(|s| parse_time_expr(s, now)).unwrap_or(now - default_days * 86_400_000)
}

fn ids_param(ids: &[String]) -> String {
    // ClickHouse array literal for a query parameter; values are escaped for single quotes.
    let parts: Vec<String> = ids.iter().map(|i| format!("'{}'", i.replace('\\', "\\\\").replace('\'', "\\'"))).collect();
    format!("[{}]", parts.join(","))
}

/// Profile property filters (`{"plan": "pro", "seats": "!0"}`) for a kind, as SQL on an entity
/// expression, with parameters named `pf0..pf7`.
/// SQL conditions and their parameters.
pub type Conds = (Vec<String>, Vec<(&'static str, String)>);

fn property_conds(kind_dim: &dyn Fn(&str) -> String, props: &BTreeMap<String, String>, project_expr: &str) -> QResult<Conds> {
    const NAMES: [&str; 8] = ["pf0", "pf1", "pf2", "pf3", "pf4", "pf5", "pf6", "pf7"];
    let mut conds = Vec::new();
    let mut params = Vec::new();
    for (i, (k, v)) in props.iter().enumerate() {
        let name = *NAMES.get(i).ok_or_else(|| ApiError::bad("at most 8 property filters"))?;
        let (c, val) = profile_filter(&kind_dim(k), v, name).ok_or_else(|| ApiError::bad("bad property filter"))??;
        conds.push(c.replacen("(project_id, ", &format!("({project_expr}, "), 1));
        params.push((name, val));
    }
    Ok((conds, params))
}

// ---------------------------------------------------------------------------
// Users
// ---------------------------------------------------------------------------

/// Properties of listed users (for `list_identified_users`).
pub async fn attach_user_properties(state: &AppState, project_id: &str, users: &mut [Value]) -> QResult<()> {
    let ids: Vec<String> = users.iter().filter_map(|u| u["user_id"].as_str().map(String::from)).collect();
    let profiles = load_profiles_by_ids(state, project_id, "user", &ids).await?;
    for u in users.iter_mut() {
        let id = u["user_id"].as_str().unwrap_or("").to_string();
        u["properties"] = profiles.get(&id).map(|p| p.0.clone()).unwrap_or_else(|| json!({}));
    }
    Ok(())
}

/// Current properties for some entities of one kind: entity id -> (properties, last update).
async fn load_profiles_by_ids(state: &AppState, project_id: &str, kind: &str, ids: &[String]) -> QResult<BTreeMap<String, (Value, i64)>> {
    let ids: Vec<String> = ids.iter().take(1000).cloned().collect();
    let mut out = BTreeMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let values = values_sql("project_id = {p:String} AND kind = {k:String} AND has({ids:Array(String)}, entity_id)");
    let rows = state
        .ch
        .query(
            &format!("SELECT entity_id, groupArray(key) AS keys, groupArray(val) AS vals, toUnixTimestamp64Milli(max(updated)) AS updated FROM ({values}) GROUP BY entity_id"),
            &[("p", project_id.to_string()), ("k", kind.to_string()), ("ids", ids_param(&ids))],
        )
        .await?;
    for r in rows {
        let keys = r["keys"].as_array().cloned().unwrap_or_default();
        let vals = r["vals"].as_array().cloned().unwrap_or_default();
        let props: serde_json::Map<String, Value> = keys.iter().zip(vals).filter_map(|(k, v)| Some((k.as_str()?.to_string(), typed(v)))).collect();
        out.insert(r["entity_id"].as_str().unwrap_or("").to_string(), (Value::Object(props), r["updated"].as_i64().unwrap_or(0)));
    }
    Ok(out)
}

/// SQL condition (on the outer `user_id`) for user property filters, plus its parameters.
pub fn user_property_conds(props: &BTreeMap<String, String>) -> QResult<Conds> {
    property_conds(&|k| format!("user_prop:{k}"), props, "{p:String}")
}

/// One user's profile and activity summary.
pub async fn get_user(state: &AppState, p: &Principal, project: &str, user_id: &str, since: Option<&str>) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    let user_id = user_id.trim();
    if user_id.is_empty() {
        return Err(ApiError::bad("user_id is required"));
    }
    let since = since_ms(since, 90);
    let params = vec![("p", proj.id.clone()), ("u", user_id.to_string()), ("since", since.to_string())];
    let linked = "visitor_id IN (SELECT visitor_id FROM identities WHERE project_id = {p:String} AND user_id = {u:String})";
    let who = format!("(user_id = {{u:String}} OR (user_id = '' AND {linked}))");
    let base = format!("FROM events WHERE project_id = {{p:String}} AND timestamp >= fromUnixTimestamp64Milli({{since:Int64}}) AND {who}");
    let summary = state
        .ch
        .query(
            &format!(
                "SELECT count() AS events, countIf(user_id = '') AS anonymous_events_merged, uniqExact(session_id) AS sessions, \
                 toUnixTimestamp64Milli(min(timestamp)) AS first_ms, toUnixTimestamp64Milli(max(timestamp)) AS last_ms, \
                 argMax(country, timestamp) AS country, argMax(platform, timestamp) AS platform, argMax(release, timestamp) AS release, \
                 argMax(os_name, timestamp) AS os, argMax(browser, timestamp) AS browser, argMax(device_model, timestamp) AS device_model {base}"
            ),
            &params,
        )
        .await?;
    let top_events = state.ch.query(&format!("SELECT name, count() AS count {base} GROUP BY name ORDER BY count DESC LIMIT 10"), &params).await?;
    let groups = state
        .ch
        .query(
            &format!("SELECT g.1 AS group_type, g.2 AS group_id, count() AS events, toUnixTimestamp64Milli(max(timestamp)) AS last_ms FROM (SELECT groups, timestamp {base}) ARRAY JOIN arrayZip(mapKeys(groups), mapValues(groups)) AS g GROUP BY group_type, group_id ORDER BY last_ms DESC LIMIT 50"),
            &params,
        )
        .await?;
    let errors = state
        .ch
        .query(
            "SELECT count() AS errors, uniqExact(issue_id) AS issues, countIf(fatal = 1) AS crashes FROM errors \
             WHERE project_id = {p:String} AND user_id = {u:String} AND timestamp >= fromUnixTimestamp64Milli({since:Int64})",
            &params,
        )
        .await?;
    let links = state
        .ch
        .query("SELECT uniqExact(visitor_id) AS n FROM identities WHERE project_id = {p:String} AND user_id = {u:String}", &params)
        .await?;
    let profile = load_profiles_by_ids(state, &proj.id, "user", &[user_id.to_string()]).await?;
    let (props, updated) = profile.get(user_id).cloned().unwrap_or((json!({}), 0));
    let s = summary.first().cloned().unwrap_or_default();
    let e = errors.first().cloned().unwrap_or_default();
    let events = s["events"].as_i64().unwrap_or(0);
    if events == 0 && e["errors"].as_i64().unwrap_or(0) == 0 && updated == 0 {
        return Err(ApiError::not_found("user (no profile and no activity in the window; try a longer `since`)"));
    }
    let ms = |v: &Value| v.as_i64().filter(|m| *m > 0).map(iso_time);
    Ok(json!({
        "project": proj.slug,
        "user_id": user_id,
        "properties": props,
        "properties_updated_at": if updated > 0 { json!(iso_time(updated)) } else { Value::Null },
        "window": {"since": iso_time(since)},
        "activity": {
            "events": events,
            "anonymous_events_merged": s["anonymous_events_merged"],
            "sessions": s["sessions"],
            "first_seen": if events > 0 { json!(ms(&s["first_ms"])) } else { Value::Null },
            "last_seen": if events > 0 { json!(ms(&s["last_ms"])) } else { Value::Null },
            "last_country": s["country"], "last_platform": s["platform"], "last_release": s["release"],
            "last_os": s["os"], "last_browser": s["browser"], "last_device_model": s["device_model"],
            "top_events": top_events,
        },
        "errors": e,
        "groups": groups.iter().map(|g| json!({"group_type": g["group_type"], "group_id": g["group_id"], "events": g["events"], "last_seen": ms(&g["last_ms"])})).collect::<Vec<_>>(),
        "linked_anonymous_ids": links.first().map(|r| r["n"].clone()).unwrap_or(json!(0)),
        "next": "get_user_timeline for the full event, error and session history; get_group for an account in `groups`.",
    }))
}

// ---------------------------------------------------------------------------
// Groups
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Deserialize)]
pub struct GroupListParams {
    pub project: String,
    /// Group type, e.g. `company`. Omit to list the group types in use.
    #[serde(default, alias = "type")]
    pub group_type: Option<String>,
    pub since: Option<String>,
    /// Substring of the group id.
    pub query: Option<String>,
    /// Group property filters, e.g. {"plan": "pro"} (`~` contains, `!` not equal).
    #[serde(default)]
    pub properties: BTreeMap<String, String>,
    pub limit: Option<i64>,
}

pub async fn list_groups(state: &AppState, p: &Principal, g: GroupListParams) -> QResult<Value> {
    let proj = project_for(state, p, &g.project).await?;
    let since = since_ms(g.since.as_deref(), 30);
    let mut params = vec![("p", proj.id.clone()), ("since", since.to_string()), ("lim", g.limit.unwrap_or(50).clamp(1, 500).to_string())];
    let Some(t) = g.group_type.as_deref().map(str::trim).filter(|t| !t.is_empty()) else {
        let rows = state
            .ch
            .query(
                "SELECT k AS group_type, uniqExact(v) AS n_groups, count() AS events FROM events ARRAY JOIN mapKeys(groups) AS k, mapValues(groups) AS v \
                 WHERE project_id = {p:String} AND timestamp >= fromUnixTimestamp64Milli({since:Int64}) GROUP BY k ORDER BY events DESC LIMIT {lim:UInt32}",
                &params,
            )
            .await?;
        let profiled = state
            .ch
            .query(
                "SELECT substring(kind, 7) AS group_type, uniqExact(entity_id) AS with_properties FROM profile_ops WHERE project_id = {p:String} AND startsWith(kind, 'group:') GROUP BY kind",
                &params,
            )
            .await?;
        let mut types: BTreeMap<String, Value> = BTreeMap::new();
        for r in rows {
            types.insert(r["group_type"].as_str().unwrap_or("").to_string(), json!({"group_type": r["group_type"], "active_groups": r["n_groups"], "events": r["events"], "with_properties": 0}));
        }
        for r in profiled {
            let k = r["group_type"].as_str().unwrap_or("").to_string();
            let e = types.entry(k.clone()).or_insert_with(|| json!({"group_type": k, "active_groups": 0, "events": 0}));
            e["with_properties"] = r["with_properties"].clone();
        }
        return Ok(json!({"project": proj.slug, "since": iso_time(since), "group_types": types.into_values().collect::<Vec<_>>(),
            "next": "Pass group_type to list groups of that type; use identity=group:<type> in funnels, retention, stickiness and lifecycle to count accounts."}));
    };
    if !valid_name(t) {
        return Err(ApiError::bad("group_type must be letters, digits, `_`, `-` or `.`"));
    }
    let gexpr = format!("groups['{t}']");
    let mut conds = vec![
        "project_id = {p:String}".to_string(),
        "timestamp >= fromUnixTimestamp64Milli({since:Int64})".to_string(),
        format!("{gexpr} != ''"),
    ];
    if let Some(q) = g.query.as_deref().filter(|q| !q.is_empty()) {
        conds.push(format!("positionCaseInsensitive({gexpr}, {{q:String}}) > 0"));
        params.push(("q", q.to_string()));
    }
    let (pc, pp) = property_conds(&|k| format!("group_prop:{t}:{k}"), &g.properties, "project_id")?;
    conds.extend(pc);
    params.extend(pp);
    let mut rows = state
        .ch
        .query(
            &format!(
                "SELECT {gexpr} AS group_id, count() AS events, uniqExactIf(user_id, user_id != '') AS users, \
                 toUnixTimestamp64Milli(min(timestamp)) AS first_ms, toUnixTimestamp64Milli(max(timestamp)) AS last_ms \
                 FROM events WHERE {} GROUP BY group_id ORDER BY last_ms DESC LIMIT {{lim:UInt32}}",
                conds.join(" AND ")
            ),
            &params,
        )
        .await?;
    let ids: Vec<String> = rows.iter().filter_map(|r| r["group_id"].as_str().map(String::from)).collect();
    let profiles = load_profiles_by_ids(state, &proj.id, &format!("group:{t}"), &ids).await?;
    for r in rows.iter_mut() {
        let id = r["group_id"].as_str().unwrap_or("").to_string();
        r["first_seen"] = json!(iso_time(r["first_ms"].as_i64().unwrap_or(0)));
        r["last_seen"] = json!(iso_time(r["last_ms"].as_i64().unwrap_or(0)));
        if let Some(o) = r.as_object_mut() {
            o.remove("first_ms");
            o.remove("last_ms");
        }
        r["properties"] = profiles.get(&id).map(|p| p.0.clone()).unwrap_or_else(|| json!({}));
    }
    Ok(json!({"project": proj.slug, "group_type": t, "since": iso_time(since), "groups": rows,
        "note": "Groups with events in the window, most recently active first. Groups that only have properties are found with get_group."}))
}

pub async fn get_group(state: &AppState, p: &Principal, project: &str, group_type: &str, group_id: &str, since: Option<&str>) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    let t = group_type.trim();
    if !valid_name(t) {
        return Err(ApiError::bad("group_type must be letters, digits, `_`, `-` or `.`"));
    }
    let since = since_ms(since, 30);
    let params = vec![("p", proj.id.clone()), ("g", group_id.to_string()), ("since", since.to_string())];
    let base = format!("FROM events WHERE project_id = {{p:String}} AND timestamp >= fromUnixTimestamp64Milli({{since:Int64}}) AND groups['{t}'] = {{g:String}}");
    let summary = state
        .ch
        .query(
            &format!(
                "SELECT count() AS events, uniqExactIf(user_id, user_id != '') AS users, uniqExact(visitor_id) AS visitors, \
                 toUnixTimestamp64Milli(min(timestamp)) AS first_ms, toUnixTimestamp64Milli(max(timestamp)) AS last_ms {base}"
            ),
            &params,
        )
        .await?;
    let users = state
        .ch
        .query(&format!("SELECT user_id, count() AS events, toUnixTimestamp64Milli(max(timestamp)) AS last_ms {base} AND user_id != '' GROUP BY user_id ORDER BY events DESC LIMIT 20"), &params)
        .await?;
    let top_events = state.ch.query(&format!("SELECT name, count() AS count {base} GROUP BY name ORDER BY count DESC LIMIT 10"), &params).await?;
    let daily = state
        .ch
        .query(&format!("SELECT toString(toDate(timestamp)) AS day, count() AS events, uniqExactIf(user_id, user_id != '') AS users {base} GROUP BY day ORDER BY day"), &params)
        .await?;
    let profile = load_profiles_by_ids(state, &proj.id, &format!("group:{t}"), &[group_id.to_string()]).await?;
    let (props, updated) = profile.get(group_id).cloned().unwrap_or((json!({}), 0));
    let s = summary.first().cloned().unwrap_or_default();
    let events = s["events"].as_i64().unwrap_or(0);
    if events == 0 && updated == 0 {
        return Err(ApiError::not_found("group (no properties and no events in the window)"));
    }
    let ms = |v: &Value| v.as_i64().filter(|m| *m > 0).map(iso_time);
    Ok(json!({
        "project": proj.slug,
        "group_type": t,
        "group_id": group_id,
        "properties": props,
        "properties_updated_at": if updated > 0 { json!(iso_time(updated)) } else { Value::Null },
        "window": {"since": iso_time(since)},
        "activity": {
            "events": events, "users": s["users"], "visitors": s["visitors"],
            "first_seen": if events > 0 { json!(ms(&s["first_ms"])) } else { Value::Null },
            "last_seen": if events > 0 { json!(ms(&s["last_ms"])) } else { Value::Null },
            "top_events": top_events,
            "daily": daily,
        },
        "top_users": users.iter().map(|u| json!({"user_id": u["user_id"], "events": u["events"], "last_seen": ms(&u["last_ms"])})).collect::<Vec<_>>(),
        "next": format!("Use filters {{\"group:{t}\": \"{group_id}\"}} in any analytics tool to scope it to this group, or get_user on a top user."),
    }))
}

// ---------------------------------------------------------------------------
// Deletion
// ---------------------------------------------------------------------------

/// Erase a user's profile, identity links and the anonymous events merged into them.
pub async fn erase_user(state: &AppState, project_id: &str, user_id: &str) -> anyhow::Result<u64> {
    let params = [("p", project_id.to_string()), ("u", user_id.to_string())];
    let linked = "user_id = '' AND visitor_id IN (SELECT visitor_id FROM identities WHERE project_id = {p:String} AND user_id = {u:String})";
    let n = state
        .ch
        .query(&format!("SELECT count() AS n FROM events WHERE project_id = {{p:String}} AND {linked}"), &params)
        .await?
        .first()
        .and_then(|r| r["n"].as_u64())
        .unwrap_or(0);
    if n > 0 {
        state.ch.execute_with(&format!("DELETE FROM events WHERE project_id = {{p:String}} AND {linked}"), &params).await?;
    }
    state.ch.execute_with("DELETE FROM identities WHERE project_id = {p:String} AND user_id = {u:String}", &params).await?;
    state.ch.execute_with("DELETE FROM profile_ops WHERE project_id = {p:String} AND kind = 'user' AND entity_id = {u:String}", &params).await?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> ProjectInfo {
        ProjectInfo { id: "p1".into(), slug: "web".into(), name: "Web".into(), platform: "javascript".into(), retention_days: 90, scrub_enabled: false, scrub_fields: String::new(), replay_enabled: false, replay_retention_days: 30 }
    }

    #[test]
    fn op_rows_cover_every_operation() {
        let ops: ProfileOps = serde_json::from_value(json!({
            "properties": {"plan": "pro", "seats": 3, "gone": null},
            "set_once": {"first_plan": "free"},
            "unset": ["old"],
            "increment": {"logins": 1}
        }))
        .unwrap();
        let rows = op_rows(&project(), "user".into(), "u1", &ops).unwrap();
        let got: Vec<(&str, &str, &str)> = rows.iter().map(|r| (r.key.as_str(), r.op, r.value.as_str())).collect();
        assert_eq!(got, vec![("gone", "unset", ""), ("plan", "set", "pro"), ("seats", "set", "3"), ("first_plan", "set_once", "free"), ("old", "unset", ""), ("logins", "add", "")]);
        assert_eq!(rows[5].num, 1.0);
        assert!(op_rows(&project(), "user".into(), " ", &ops).is_err());
        assert!(op_rows(&project(), "user".into(), "u1", &ProfileOps::default()).is_err());
    }

    #[test]
    fn actors_and_filters() {
        assert_eq!(actor(Some("user"), "auto", "p").unwrap().0, "user_id");
        assert!(actor(None, "auto", "ck3").unwrap().0.contains("{ck3:String}"));
        assert_eq!(actor(Some("group:company"), "auto", "p").unwrap(), ("groups['company']".to_string(), "groups['company'] != ''".to_string()));
        assert!(actor(Some("group:x'y"), "auto", "p").is_err());
        assert!(actor(Some("bogus"), "auto", "p").is_err());
        let (c, v) = profile_filter("user_prop:plan", "!pro", "f0").unwrap().unwrap();
        assert!(c.starts_with("(project_id, user_id) NOT IN (SELECT"), "{c}");
        assert!(c.contains("val = {f0:String}"));
        assert_eq!(v, "pro");
        let (c, _) = profile_filter("group_prop:company:tier", "~gold", "f1").unwrap().unwrap();
        assert!(c.starts_with("(project_id, groups['company']) IN"), "{c}");
        assert!(c.contains("kind = 'group:company' AND key = 'tier'"));
        assert!(profile_filter("group_prop:company", "x", "f1").unwrap().is_err());
        assert!(profile_filter("user_prop:a'b", "x", "f1").unwrap().is_err());
        assert!(profile_filter("path", "x", "f1").is_none());
        assert!(profile_dimension("user_prop:plan").unwrap().contains("{p:String}"));
    }

    #[test]
    fn groups_and_typed_values() {
        let g = group_map(&serde_json::from_value(json!({"company": "acme", "bad key": "x", "team": 42, "empty": ""})).unwrap());
        assert_eq!(g.len(), 2);
        assert_eq!(g["team"], "42");
        assert_eq!(typed(json!("3")), json!(3));
        assert_eq!(typed(json!("2.5")), json!(2.5));
        assert_eq!(typed(json!("007")), json!("007"));
        assert_eq!(typed(json!("true")), json!(true));
        assert_eq!(typed(json!("[1,2]")), json!([1, 2]));
        assert_eq!(typed(json!("pro")), json!("pro"));
    }
}
