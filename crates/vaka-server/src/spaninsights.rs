//! Span insights: database queries, outbound HTTP dependencies, caches and queues, read from
//! stored spans. Spans follow OpenTelemetry semantic conventions (`db.query.text`,
//! `server.address`, `messaging.destination.name`, ...) or Vaka's own op names (`db`,
//! `http.client`, `cache.get`, `queue.publish`, `queue.process`). Shared by REST and MCP.

use crate::auth::{ApiError, Principal};
use crate::perf::{where_for, PerfParams};
use crate::query::{project_for, QResult};
use crate::state::AppState;
use crate::util::{iso_time, now_ms};
use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// Database spans: Vaka's `db` op and Sentry-style `db.*` ops (OTLP spans with `db.system` map to `db`).
pub const DB_OPS: &str = "(op = 'db' OR startsWith(op, 'db.'))";
/// The statement text: OTel `db.query.text` (stable), the older `db.statement`, else the span name.
pub const DB_TEXT: &str = "if(attributes['db.query.text'] != '', attributes['db.query.text'], if(attributes['db.statement'] != '', attributes['db.statement'], name))";
pub const DB_SYSTEM: &str = "if(attributes['db.system.name'] != '', attributes['db.system.name'], attributes['db.system'])";
/// Outbound HTTP spans.
pub const HTTP_OPS: &str = "startsWith(op, 'http.client')";
/// The host an outbound call went to (`server.address`, else the host of the full URL).
pub const HTTP_HOST: &str = "if(attributes['server.address'] != '', attributes['server.address'], \
    if(attributes['url.full'] != '', domain(attributes['url.full']), if(attributes['http.url'] != '', domain(attributes['http.url']), attributes['net.peer.name'])))";

/// A statement with literals replaced by `?` and long `IN (...)` lists collapsed, so the same
/// query with different parameters groups together.
pub fn db_query_expr() -> String {
    format!("left(normalizeQuery({DB_TEXT}), 500)")
}

fn num(v: &Value) -> f64 {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0.0)
}

fn round(v: f64, digits: i32) -> Value {
    if !v.is_finite() {
        return Value::Null;
    }
    let m = 10f64.powi(digits);
    json!((v * m).round() / m)
}

fn ratio(n: f64, d: f64) -> Value {
    if d > 0.0 {
        round(n / d, 4)
    } else {
        Value::Null
    }
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct InsightParams {
    #[serde(default)]
    pub project: String,
    pub since: Option<String>,
    pub until: Option<String>,
    pub environment: Option<String>,
    pub release: Option<String>,
    /// Only spans in traces of this transaction (root span name).
    pub transaction: Option<String>,
    pub limit: Option<i64>,
    pub sort: Option<String>,
    /// db_queries: text contained in the normalized query (case-insensitive).
    pub query: Option<String>,
    /// db_queries: database system (postgresql, mysql, redis, ...).
    pub system: Option<String>,
    /// http_dependencies: host, route (host + method + path) or transaction.
    pub group_by: Option<String>,
    /// http_dependencies: one host.
    pub host: Option<String>,
    /// queue_stats: one destination (queue or topic).
    pub destination: Option<String>,
}

/// Conditions for child spans in the window, optionally limited to one transaction's traces.
struct Scope {
    sql: String,
    params: Vec<(&'static str, String)>,
    since: i64,
    until: i64,
    minutes: f64,
}

fn scope(project_id: &str, a: &InsightParams) -> Scope {
    let base = PerfParams {
        project: a.project.clone(),
        since: a.since.clone(),
        until: a.until.clone(),
        environment: a.environment.clone(),
        release: a.release.clone(),
        ..Default::default()
    };
    let w = where_for(project_id, &base, false);
    let mut sql = w.sql;
    let mut params = w.params;
    if let Some(tx) = a.transaction.as_deref().filter(|t| !t.is_empty()) {
        // Child spans usually carry no transaction name: find them through their trace's root.
        sql.push_str(
            " AND (transaction = {tx:String} OR trace_id IN (SELECT trace_id FROM spans WHERE project_id = {p:String} AND is_root = 1 AND transaction = {tx:String} \
             AND start >= fromUnixTimestamp64Milli({since:Int64}) - INTERVAL 1 HOUR AND start < fromUnixTimestamp64Milli({until:Int64})))",
        );
        params.push(("tx", tx.to_string()));
    }
    let minutes = (((w.until.min(now_ms())) - w.since) as f64 / 60_000.0).max(1.0);
    Scope { sql, params, since: w.since, until: w.until, minutes }
}

fn limit(a: &InsightParams, default: i64, max: i64) -> String {
    a.limit.unwrap_or(default).clamp(1, max).to_string()
}

/// Database queries grouped by normalized statement: count, latency, total time, share of all
/// database time and calls per trace (a high number hints at N+1 queries).
pub async fn db_queries(state: &AppState, p: &Principal, a: InsightParams) -> QResult<Value> {
    let proj = project_for(state, p, &a.project).await?;
    let sc = scope(&proj.id, &a);
    let mut cond = format!("{} AND {DB_OPS}", sc.sql);
    let mut params = sc.params.clone();
    if let Some(sys) = a.system.as_deref().filter(|s| !s.is_empty()) {
        cond.push_str(&format!(" AND lower({DB_SYSTEM}) = lower({{sys:String}})"));
        params.push(("sys", sys.to_string()));
    }
    let q = db_query_expr();
    if let Some(text) = a.query.as_deref().filter(|s| !s.is_empty()) {
        cond.push_str(&format!(" AND positionCaseInsensitive({q}, {{qtext:String}}) > 0"));
        params.push(("qtext", text.to_string()));
    }
    let order = match a.sort.as_deref().unwrap_or("total") {
        "count" => "n_calls",
        "p95" => "q95",
        "avg" => "avg_ms",
        "per_trace" => "n_calls / greatest(n_traces, 1)",
        "errors" => "n_errors",
        _ => "total_ms",
    };
    params.push(("lim", limit(&a, 20, 200)));
    let rows = state
        .ch
        .query(
            &format!(
                "SELECT {q} AS query_text, any({DB_SYSTEM}) AS db_system, count() AS n_calls, uniq(trace_id) AS n_traces, sum(duration_ms) AS total_ms, \
                 avg(duration_ms) AS avg_ms, quantile(0.5)(duration_ms) AS q50, quantile(0.95)(duration_ms) AS q95, max(duration_ms) AS max_ms, \
                 countIf(status = 'error') AS n_errors, argMax(trace_id, duration_ms) AS slowest_trace \
                 FROM spans WHERE {cond} GROUP BY query_text ORDER BY {order} DESC LIMIT {{lim:UInt32}}"
            ),
            &params,
        )
        .await?;
    let total = state
        .ch
        .query(&format!("SELECT count() AS n_calls, sum(duration_ms) AS total_ms FROM spans WHERE {cond}"), &params)
        .await?;
    let all_ms = total.first().map(|r| num(&r["total_ms"])).unwrap_or(0.0);
    let queries: Vec<Value> = rows
        .iter()
        .map(|r| {
            let n = num(&r["n_calls"]);
            json!({
                "query": r["query_text"], "db_system": r["db_system"], "count": r["n_calls"], "per_minute": round(n / sc.minutes, 3),
                "traces": r["n_traces"], "calls_per_trace": round(n / num(&r["n_traces"]).max(1.0), 2),
                "avg_ms": round(num(&r["avg_ms"]), 1), "p50_ms": round(num(&r["q50"]), 1), "p95_ms": round(num(&r["q95"]), 1), "max_ms": round(num(&r["max_ms"]), 1),
                "total_ms": round(num(&r["total_ms"]), 0), "share_of_db_time": ratio(num(&r["total_ms"]), all_ms),
                "errors": r["n_errors"], "slowest_trace": r["slowest_trace"],
            })
        })
        .collect();
    Ok(json!({
        "project": proj.slug, "since": iso_time(sc.since), "until": iso_time(sc.until.min(now_ms())),
        "total": {"count": total.first().map(|r| r["n_calls"].clone()).unwrap_or(json!(0)), "total_ms": round(all_ms, 0)},
        "queries": queries,
        "hint": "Literals are replaced by ? so one statement with different parameters groups together. calls_per_trace well above 1 hints at an N+1 pattern; \
                 open slowest_trace with get_trace. Statements come from db.query.text / db.statement or the span name.",
    }))
}

/// Outbound HTTP calls grouped by host (or route, or calling transaction): volume, latency,
/// failures and total time spent waiting.
pub async fn http_dependencies(state: &AppState, p: &Principal, a: InsightParams) -> QResult<Value> {
    let proj = project_for(state, p, &a.project).await?;
    let sc = scope(&proj.id, &a);
    let mut cond = format!("{} AND {HTTP_OPS}", sc.sql);
    let mut params = sc.params.clone();
    if let Some(h) = a.host.as_deref().filter(|s| !s.is_empty()) {
        cond.push_str(&format!(" AND {HTTP_HOST} = {{host:String}}"));
        params.push(("host", h.to_lowercase()));
    }
    let group_by = a.group_by.clone().unwrap_or_else(|| "host".into());
    let key = match group_by.as_str() {
        "host" => HTTP_HOST.to_string(),
        "route" => format!("concat({HTTP_HOST}, ' ', name)"),
        _ => return Err(ApiError::bad("group_by must be host or route")),
    };
    let order = match a.sort.as_deref().unwrap_or("total") {
        "count" => "n_calls",
        "p95" => "q95",
        "errors" | "error_rate" => "n_failed / n_calls",
        _ => "total_ms",
    };
    params.push(("lim", limit(&a, 20, 200)));
    let rows = state
        .ch
        .query(
            &format!(
                "SELECT {key} AS dep, count() AS n_calls, uniq(trace_id) AS n_traces, sum(duration_ms) AS total_ms, avg(duration_ms) AS avg_ms, \
                 quantile(0.5)(duration_ms) AS q50, quantile(0.95)(duration_ms) AS q95, max(duration_ms) AS max_ms, \
                 countIf(status = 'error' OR http_status >= 500) AS n_failed, countIf(http_status >= 400 AND http_status < 500) AS n_4xx, \
                 countIf(http_status >= 500) AS n_5xx, argMax(trace_id, duration_ms) AS slowest_trace, groupUniqArray(5)(http_method) AS methods \
                 FROM spans WHERE {cond} GROUP BY dep ORDER BY {order} DESC LIMIT {{lim:UInt32}}"
            ),
            &params,
        )
        .await?;
    let deps: Vec<Value> = rows
        .iter()
        .map(|r| {
            let n = num(&r["n_calls"]);
            let mut v = json!({
                "count": r["n_calls"], "per_minute": round(n / sc.minutes, 3), "traces": r["n_traces"], "calls_per_trace": round(n / num(&r["n_traces"]).max(1.0), 2),
                "avg_ms": round(num(&r["avg_ms"]), 1), "p50_ms": round(num(&r["q50"]), 1), "p95_ms": round(num(&r["q95"]), 1), "max_ms": round(num(&r["max_ms"]), 1),
                "total_ms": round(num(&r["total_ms"]), 0), "failure_rate": ratio(num(&r["n_failed"]), n), "client_errors": r["n_4xx"], "server_errors": r["n_5xx"],
                "slowest_trace": r["slowest_trace"],
            });
            let dep = r["dep"].as_str().unwrap_or("");
            match group_by.as_str() {
                "route" => {
                    let (host, route) = dep.split_once(' ').unwrap_or(("", dep));
                    v["host"] = json!(if host.is_empty() { "(same origin)" } else { host });
                    v["route"] = json!(route);
                }
                _ => {
                    v["host"] = json!(if dep.is_empty() { "(same origin)" } else { dep });
                    v["methods"] = r["methods"].clone();
                }
            }
            v
        })
        .collect();
    Ok(json!({
        "project": proj.slug, "since": iso_time(sc.since), "until": iso_time(sc.until.min(now_ms())), "group_by": group_by, "dependencies": deps,
        "hint": "Failures are status error or HTTP 5xx; 4xx counts separately. The host comes from server.address or the URL; calls with a relative URL \
                 (a browser calling its own origin) show as (same origin). Use group_by=route for paths, then get_trace on slowest_trace.",
    }))
}

/// Cache reads and writes from `cache.*` spans, grouped by key pattern: hit rate, latency, item size.
pub async fn cache_stats(state: &AppState, p: &Principal, a: InsightParams) -> QResult<Value> {
    let proj = project_for(state, p, &a.project).await?;
    let sc = scope(&proj.id, &a);
    let cond = format!("{} AND startsWith(op, 'cache.')", sc.sql);
    let mut params = sc.params.clone();
    params.push(("lim", limit(&a, 20, 200)));
    // Keys like user:123:profile or session:9f86d081884c7d65 group as user:*:profile, session:*.
    let key = "replaceRegexpAll(if(attributes['cache.key'] != '', attributes['cache.key'], name), '[0-9a-fA-F-]{16,}|[0-9]+', '*')";
    let hit = "lower(attributes['cache.hit']) IN ('true', '1')";
    let miss = "lower(attributes['cache.hit']) IN ('false', '0')";
    let read = "(startsWith(op, 'cache.get') OR op IN ('cache.read', 'cache.fetch') OR attributes['cache.hit'] != '')";
    let write = "(startsWith(op, 'cache.put') OR startsWith(op, 'cache.set') OR op = 'cache.write')";
    let order = match a.sort.as_deref().unwrap_or("count") {
        "hit_rate" => "n_hits / greatest(n_hits + n_misses, 1)",
        "misses" => "n_misses",
        "p95" => "q95",
        _ => "n_ops",
    };
    let cols = format!(
        "count() AS n_ops, countIf({read}) AS n_reads, countIf({write}) AS n_writes, countIf({hit}) AS n_hits, countIf({miss}) AS n_misses, \
         quantileIf(0.95)(duration_ms, {read}) AS q95, avgIf(duration_ms, {read}) AS avg_read_ms, \
         avgIf(toFloat64OrZero(attributes['cache.item_size']), attributes['cache.item_size'] != '') AS avg_size, sum(duration_ms) AS total_ms"
    );
    let rows = state
        .ch
        .query(
            &format!("SELECT {key} AS key_pattern, any(if(attributes['cache.system'] != '', attributes['cache.system'], {DB_SYSTEM})) AS cache_system, {cols}, \
                 argMax(trace_id, duration_ms) AS slowest_trace FROM spans WHERE {cond} GROUP BY key_pattern ORDER BY {order} DESC LIMIT {{lim:UInt32}}"),
            &params,
        )
        .await?;
    let overall = state.ch.query(&format!("SELECT {cols} FROM spans WHERE {cond}"), &params).await?;
    let fmt = |r: &Value| {
        let (h, m) = (num(&r["n_hits"]), num(&r["n_misses"]));
        json!({
            "operations": r["n_ops"], "reads": r["n_reads"], "writes": r["n_writes"], "hits": r["n_hits"], "misses": r["n_misses"],
            "hit_rate": ratio(h, h + m), "read_p95_ms": round(num(&r["q95"]), 2), "read_avg_ms": round(num(&r["avg_read_ms"]), 2),
            "avg_item_size_bytes": if num(&r["avg_size"]) > 0.0 { round(num(&r["avg_size"]), 0) } else { Value::Null },
            "total_ms": round(num(&r["total_ms"]), 0),
        })
    };
    let keys: Vec<Value> = rows
        .iter()
        .map(|r| {
            let mut v = fmt(r);
            v["key_pattern"] = r["key_pattern"].clone();
            if r["cache_system"].as_str().map(|s| !s.is_empty()).unwrap_or(false) {
                v["system"] = r["cache_system"].clone();
            }
            v["slowest_trace"] = r["slowest_trace"].clone();
            v
        })
        .collect();
    Ok(json!({
        "project": proj.slug, "since": iso_time(sc.since), "until": iso_time(sc.until.min(now_ms())),
        "overall": overall.first().map(fmt).unwrap_or(Value::Null), "keys": keys,
        "hint": "Send cache spans with op cache.get / cache.put and attributes cache.key, cache.hit (true/false) and cache.item_size (bytes). \
                 Numbers and long hex ids in keys are replaced by * so keys of one kind group together.",
    }))
}

/// Message queues from `queue.publish` / `queue.process` spans (OTel messaging spans map to these):
/// throughput, processing time and failures, and how long messages waited before processing.
pub async fn queue_stats(state: &AppState, p: &Principal, a: InsightParams) -> QResult<Value> {
    let proj = project_for(state, p, &a.project).await?;
    let sc = scope(&proj.id, &a);
    let dest = "if(attributes['messaging.destination.name'] != '', attributes['messaging.destination.name'], \
        if(attributes['messaging.destination'] != '', attributes['messaging.destination'], name))";
    let system = "attributes['messaging.system']";
    let mut cond = sc.sql.clone();
    let mut params = sc.params.clone();
    if let Some(d) = a.destination.as_deref().filter(|s| !s.is_empty()) {
        cond.push_str(&format!(" AND {dest} = {{dest:String}}"));
        params.push(("dest", d.to_string()));
    }
    let publish = "(startsWith(op, 'queue.publish') OR startsWith(op, 'queue.submit') OR op = 'queue.send')";
    let process = "(startsWith(op, 'queue.process') OR startsWith(op, 'queue.task') OR op = 'queue.receive')";
    params.push(("lim", limit(&a, 20, 200)));
    let published = state
        .ch
        .query(
            &format!(
                "SELECT {dest} AS dest_name, any({system}) AS msg_system, count() AS n_published, countIf(status = 'error') AS n_publish_errors, \
                 avg(duration_ms) AS avg_publish_ms FROM spans WHERE {cond} AND {publish} GROUP BY dest_name ORDER BY n_published DESC LIMIT 500"
            ),
            &params,
        )
        .await?;
    // Wait time: the receive latency attribute when the SDK sets it, else the gap between the
    // publish span and the process span that is its child (same trace).
    let processed = state
        .ch
        .query(
            &format!(
                "SELECT dest_name, any(msg_system) AS msg_system, count() AS n_processed, countIf(st = 'error') AS n_failed, \
                 avg(dur) AS avg_ms, quantile(0.95)(dur) AS q95, avgIf(wait_ms, wait_ms >= 0) AS avg_wait, quantileIf(0.95)(wait_ms, wait_ms >= 0) AS q95_wait, \
                 countIf(wait_ms >= 0) AS n_wait, avgIf(retries, retries >= 0) AS avg_retries, argMax(tid, dur) AS slowest_trace \
                 FROM ( \
                   SELECT c.dest_name AS dest_name, c.msg_system AS msg_system, c.status AS st, c.duration_ms AS dur, c.trace_id AS tid, \
                     if(c.lat != '', toFloat64OrZero(c.lat), if(pb.span_id != '', toFloat64(toUnixTimestamp64Milli(c.start) - toUnixTimestamp64Milli(pb.start)), -1)) AS wait_ms, \
                     if(c.retry != '', toFloat64OrZero(c.retry), -1) AS retries \
                   FROM (SELECT {dest} AS dest_name, {system} AS msg_system, status, duration_ms, trace_id, parent_span_id, start, \
                           attributes['messaging.message.receive.latency'] AS lat, attributes['messaging.message.retry.count'] AS retry \
                         FROM spans WHERE {cond} AND {process}) AS c \
                   LEFT JOIN (SELECT trace_id, span_id, start FROM spans WHERE project_id = {{p:String}} AND {publish} \
                           AND start >= fromUnixTimestamp64Milli({{since:Int64}}) - INTERVAL 1 DAY AND start < fromUnixTimestamp64Milli({{until:Int64}})) AS pb \
                   ON c.trace_id = pb.trace_id AND c.parent_span_id = pb.span_id \
                 ) GROUP BY dest_name ORDER BY n_processed DESC LIMIT 500"
            ),
            &params,
        )
        .await?;
    let mut by: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for r in &published {
        let e = by.entry(r["dest_name"].as_str().unwrap_or("").to_string()).or_default();
        e.insert("system".into(), r["msg_system"].clone());
        e.insert("published".into(), r["n_published"].clone());
        e.insert("publish_errors".into(), r["n_publish_errors"].clone());
        e.insert("publish_avg_ms".into(), round(num(&r["avg_publish_ms"]), 2));
    }
    for r in &processed {
        let e = by.entry(r["dest_name"].as_str().unwrap_or("").to_string()).or_default();
        if e.get("system").and_then(|s| s.as_str()).map(|s| s.is_empty()).unwrap_or(true) {
            e.insert("system".into(), r["msg_system"].clone());
        }
        let n = num(&r["n_processed"]);
        e.insert("processed".into(), r["n_processed"].clone());
        e.insert("failed".into(), r["n_failed"].clone());
        e.insert("failure_rate".into(), ratio(num(&r["n_failed"]), n));
        e.insert("processing_avg_ms".into(), round(num(&r["avg_ms"]), 1));
        e.insert("processing_p95_ms".into(), round(num(&r["q95"]), 1));
        if num(&r["n_wait"]) > 0.0 {
            e.insert("wait_avg_ms".into(), round(num(&r["avg_wait"]), 1));
            e.insert("wait_p95_ms".into(), round(num(&r["q95_wait"]), 1));
        }
        if num(&r["avg_retries"]) > 0.0 {
            e.insert("avg_retries".into(), round(num(&r["avg_retries"]), 2));
        }
        e.insert("slowest_trace".into(), r["slowest_trace"].clone());
    }
    let mut queues: Vec<Value> = by
        .into_iter()
        .map(|(d, mut m)| {
            for k in ["published", "processed", "failed", "publish_errors"] {
                m.entry(k.to_string()).or_insert(json!(0));
            }
            let mut v = Value::Object(m);
            v["destination"] = json!(d);
            v["per_minute"] = round((num(&v["published"]).max(num(&v["processed"]))) / sc.minutes, 3);
            v["backlog_growth"] = json!(num(&v["published"]) as i64 - num(&v["processed"]) as i64);
            v
        })
        .collect();
    let key = |v: &Value| match a.sort.as_deref().unwrap_or("count") {
        "failures" | "errors" => num(&v["failed"]),
        "wait" => num(&v["wait_p95_ms"]),
        "p95" => num(&v["processing_p95_ms"]),
        _ => num(&v["published"]).max(num(&v["processed"])),
    };
    queues.sort_by(|x, y| key(y).partial_cmp(&key(x)).unwrap_or(std::cmp::Ordering::Equal));
    queues.truncate(a.limit.unwrap_or(20).clamp(1, 200) as usize);
    Ok(json!({
        "project": proj.slug, "since": iso_time(sc.since), "until": iso_time(sc.until.min(now_ms())), "queues": queues,
        "hint": "Producers send spans with op queue.publish, consumers queue.process (OTLP spans with messaging.system map to these by span kind), \
                 with messaging.destination.name. wait_* is how long messages waited before processing: messaging.message.receive.latency (ms) when set, \
                 else the gap from the publish span to its child process span. backlog_growth is published minus processed in the window.",
    }))
}

// ---------------------------------------------------------------------------
// REST + MCP registration (kept here so shared files only gain one line each)
// ---------------------------------------------------------------------------

pub fn router() -> Router<AppState> {
    async fn handler(name: &'static str, s: AppState, p: Principal, project: String, mut q: InsightParams) -> QResult<Json<Value>> {
        q.project = project;
        Ok(Json(call(&s, &p, name, q).await?))
    }
    Router::new()
        .route(
            "/api/v1/projects/{p}/performance/db-queries",
            get(|State(s): State<AppState>, p: Principal, Path(project): Path<String>, Query(q): Query<InsightParams>| handler("db_queries", s, p, project, q)),
        )
        .route(
            "/api/v1/projects/{p}/performance/http-dependencies",
            get(|State(s): State<AppState>, p: Principal, Path(project): Path<String>, Query(q): Query<InsightParams>| handler("http_dependencies", s, p, project, q)),
        )
        .route(
            "/api/v1/projects/{p}/performance/caches",
            get(|State(s): State<AppState>, p: Principal, Path(project): Path<String>, Query(q): Query<InsightParams>| handler("cache_stats", s, p, project, q)),
        )
        .route(
            "/api/v1/projects/{p}/performance/queues",
            get(|State(s): State<AppState>, p: Principal, Path(project): Path<String>, Query(q): Query<InsightParams>| handler("queue_stats", s, p, project, q)),
        )
}

pub const TOOLS: &[&str] = &["db_queries", "http_dependencies", "cache_stats", "queue_stats"];

pub async fn call(state: &AppState, p: &Principal, name: &str, a: InsightParams) -> QResult<Value> {
    if a.project.is_empty() {
        return Err(ApiError::bad("missing required argument `project`"));
    }
    match name {
        "db_queries" => db_queries(state, p, a).await,
        "http_dependencies" => http_dependencies(state, p, a).await,
        "cache_stats" => cache_stats(state, p, a).await,
        "queue_stats" => queue_stats(state, p, a).await,
        _ => Err(ApiError::not_found("tool")),
    }
}

/// MCP arguments: like the REST query string, but numbers may arrive as JSON numbers.
pub fn args(a: &Value) -> Result<InsightParams, String> {
    let mut m = a.as_object().cloned().unwrap_or_default();
    for v in m.values_mut() {
        if let Value::Number(n) = v {
            if !matches!(n.as_i64(), Some(_)) {
                *v = json!(n.to_string());
            }
        }
    }
    serde_json::from_value(Value::Object(m)).map_err(|e| format!("invalid arguments: {e}"))
}

fn prop(ty: &str, desc: &str) -> Value {
    json!({"type": ty, "description": desc})
}

fn tool(name: &str, title: &str, desc: &str, extra: &[(&str, Value)]) -> Value {
    let mut props = Map::new();
    for (k, v) in [
        ("project", prop("string", "Project slug or id (see list_projects)")),
        ("since", prop("string", "Start: ISO time or relative like 24h, 7d (default 24h)")),
        ("until", prop("string", "End (default now)")),
        ("environment", prop("string", "Environment")),
        ("release", prop("string", "Release")),
        ("transaction", prop("string", "Only spans in traces of this transaction (e.g. `GET /api/orders/:id`)")),
        ("limit", prop("integer", "Max rows (default 20)")),
    ] {
        props.insert(k.into(), v);
    }
    for (k, v) in extra {
        props.insert((*k).into(), v.clone());
    }
    json!({
        "name": name, "title": title, "description": desc,
        "inputSchema": {"type": "object", "properties": props, "required": ["project"]},
        "annotations": {"title": title, "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
    })
}

pub fn mcp_tools() -> Vec<Value> {
    vec![
        tool(
            "db_queries",
            "Database queries",
            "Database queries from spans, grouped by normalized statement (literals become ?): count, calls per trace (N+1 hint), avg/p50/p95, total time, \
             share of all database time, errors and the slowest trace. Use to find what to index, batch or cache.",
            &[
                ("sort", prop("string", "total (default), count, p95, avg, per_trace or errors")),
                ("query", prop("string", "Only statements containing this text")),
                ("system", prop("string", "Database system, e.g. postgresql, mysql, redis")),
            ],
        ),
        tool(
            "http_dependencies",
            "HTTP dependencies",
            "Outbound HTTP calls (http.client spans) by host or route: volume, p50/p95, total time waiting, failure rate (5xx or error), 4xx count, \
             calls per trace and the slowest trace. Use to find slow or failing third-party APIs and internal services.",
            &[
                ("group_by", prop("string", "host (default) or route (host + method + path)")),
                ("host", prop("string", "Only this host")),
                ("sort", prop("string", "total (default), count, p95 or errors")),
            ],
        ),
        tool(
            "cache_stats",
            "Cache stats",
            "Cache performance from cache.* spans by key pattern: reads, writes, hits, misses, hit rate, read latency and item size, plus overall totals.",
            &[("sort", prop("string", "count (default), hit_rate, misses or p95"))],
        ),
        tool(
            "queue_stats",
            "Queue stats",
            "Message queues from queue.publish / queue.process spans (OTel messaging spans) by destination: published, processed, failures, \
             processing p95, how long messages waited before processing (avg/p95), retries and backlog growth.",
            &[
                ("destination", prop("string", "Only this queue or topic")),
                ("sort", prop("string", "count (default), failures, wait or p95")),
            ],
        ),
    ]
}

pub fn openapi_paths() -> Vec<(String, Value)> {
    let op = |summary: &str, extra: &[&str]| {
        let mut params = vec![json!({"name": "p", "in": "path", "required": true, "schema": {"type": "string"}})];
        for n in ["since", "until", "environment", "release", "transaction", "limit", "sort"].iter().chain(extra.iter()) {
            params.push(json!({"name": n, "in": "query", "required": false, "schema": {"type": "string"}}));
        }
        json!({"get": {"summary": summary, "parameters": params, "responses": {"200": {"description": "JSON response"}, "4XX": {"description": "{\"error\": \"...\"}"}}}})
    };
    vec![
        ("/api/v1/projects/{p}/performance/db-queries".into(), op("Database queries by normalized statement: count, calls per trace, latency, total time", &["query", "system"])),
        ("/api/v1/projects/{p}/performance/http-dependencies".into(), op("Outbound HTTP calls by host or route: volume, latency, failures", &["group_by", "host"])),
        ("/api/v1/projects/{p}/performance/caches".into(), op("Cache hit rate, latency and item size by key pattern", &[])),
        ("/api/v1/projects/{p}/performance/queues".into(), op("Queue throughput, processing time, failures and wait time by destination", &["destination"])),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_args_accept_numbers() {
        let a = args(&json!({"project": "web", "limit": 5, "since": "1h"})).unwrap();
        assert_eq!((a.project.as_str(), a.limit, a.since.as_deref()), ("web", Some(5), Some("1h")));
        assert!(args(&json!({"project": "web", "limit": "x"})).is_err());
    }

    #[test]
    fn tools_and_paths_line_up() {
        let names: Vec<String> = mcp_tools().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
        assert_eq!(names, TOOLS);
        assert_eq!(openapi_paths().len(), TOOLS.len());
    }
}
