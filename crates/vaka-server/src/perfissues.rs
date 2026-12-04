//! Automatic performance issues: detectors that scan stored spans for known anti-patterns
//! (N+1 queries and API calls, slow database queries, consecutive HTTP calls that could run in
//! parallel, render-blocking assets, I/O on a mobile main thread) and turn them into issues of
//! kind `performance` in the regular issue model (short ids, status, alerts, fix context).
//!
//! A background job scans each finished time window once (a cursor in the metadata database,
//! claimed with a compare-and-set so one instance runs a window). Each offending trace becomes
//! an occurrence in ClickHouse `perf_issue_occurrences`; issues are grouped by detector,
//! transaction and the normalized offender (query, route, asset).

use crate::auth::{ApiError, Principal};
use crate::db::RowExt;
use crate::processor::IssueChange;
use crate::query::{project_for, QResult};
use crate::spaninsights::{db_query_expr, DB_OPS, HTTP_HOST, HTTP_OPS};
use crate::state::{AppState, ProjectInfo};
use crate::util::{ch_time, iso_time, now_ms, parse_time_expr, truncate};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

/// Detector names, with what they look for and how to fix it.
pub const DETECTORS: &[(&str, &str, &str)] = &[
    (
        "n_plus_one_db",
        "The same database query (with different parameters) runs 5 or more times under one parent span.",
        "Load the rows in one query (a JOIN, WHERE id IN (...), or your ORM's eager loading such as select_related/prefetch_related, include, \
         joinedload or JOIN FETCH) instead of one query per item.",
    ),
    (
        "n_plus_one_http",
        "The same HTTP endpoint is called 5 or more times under one parent span.",
        "Use a batch endpoint (or add one) that takes many ids, or cache the responses, instead of one request per item.",
    ),
    (
        "slow_db_query",
        "A SELECT query took 1 second or more.",
        "Run EXPLAIN on the query: add an index for its WHERE/JOIN/ORDER BY columns, select fewer columns or rows, or cache the result.",
    ),
    (
        "consecutive_http",
        "3 or more HTTP calls ran one after another under one parent span when running them in parallel would save 300 ms or more.",
        "If the calls don't depend on each other's results, start them together (Promise.all, asyncio.gather, goroutines, async let, coroutines) \
         or replace them with one call.",
    ),
    (
        "render_blocking_asset",
        "A render-blocking script or stylesheet took a third or more of the page's First Contentful Paint.",
        "Load the script with defer or async, inline the critical CSS and load the rest later, split or shrink the file, or serve it from a closer CDN.",
    ),
    (
        "main_thread_io",
        "File, database, network or decoding work ran on the app's main (UI) thread for 16 ms or more (one frame).",
        "Move the work to a background thread (Dispatchers.IO, a Task/DispatchQueue, an executor) and post the result back to the main thread.",
    ),
];

const MIN_REPEATS: u64 = 5;
const N1_DB_MIN_TOTAL_MS: f64 = 50.0;
const N1_HTTP_MIN_TOTAL_MS: f64 = 100.0;
const SLOW_DB_MS: f64 = 1000.0;
const CONSECUTIVE_MIN_SPANS: usize = 3;
const CONSECUTIVE_MIN_SPAN_MS: f64 = 100.0;
const CONSECUTIVE_MIN_SAVING_MS: f64 = 300.0;
const RENDER_BLOCKING_MIN_MS: f64 = 100.0;
const MAIN_THREAD_MIN_MS: f64 = 16.0;
/// Example occurrences stored per issue and scan; the rest are counted in the last row's weight.
const MAX_OCCURRENCES_PER_SCAN: usize = 200;
/// Spans can arrive a little after they end (batched SDKs, OTLP exporters).
const SETTLE_MS: i64 = 90_000;
const MAX_WINDOW_MS: i64 = 3_600_000;

pub fn enabled() -> bool {
    !matches!(std::env::var("VAKA_PERF_ISSUES").unwrap_or_default().trim().to_ascii_lowercase().as_str(), "off" | "false" | "0" | "no")
}

fn detector_info(d: &str) -> (&'static str, &'static str) {
    DETECTORS.iter().find(|x| x.0 == d).map(|x| (x.1, x.2)).unwrap_or(("", ""))
}

fn num(v: &Value) -> f64 {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0.0)
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn round(v: f64, digits: i32) -> f64 {
    let m = 10f64.powi(digits);
    (v * m).round() / m
}

/// A ClickHouse `Array(String)` query parameter value.
pub fn ch_array(items: &[String]) -> String {
    let parts: Vec<String> = items.iter().map(|i| format!("'{}'", i.replace('\\', "\\\\").replace('\'', "\\'"))).collect();
    format!("[{}]", parts.join(","))
}

/// `https://cdn.example.com/assets/app.3f9a1c2b.js?v=2` -> `https://cdn.example.com/assets/app.*.js`.
pub fn normalize_asset(url: &str) -> String {
    let base = url.split(['?', '#']).next().unwrap_or("");
    let (dir, file) = base.rsplit_once('/').unwrap_or(("", base));
    let mut out = String::new();
    for (i, part) in file.split('.').enumerate() {
        if i > 0 {
            out.push('.');
        }
        // Content hashes: app.3f9a1c2b.js, chunk-5d41402a.css, main-BxY7k2Qz.js (Vite).
        let (stem, tail) = match part.rsplit_once('-') {
            Some((a, b)) if is_hashlike(b) => (Some(a), b),
            _ => (None, part),
        };
        match stem {
            Some(a) => {
                out.push_str(a);
                out.push_str("-*");
            }
            None if is_hashlike(tail) => out.push('*'),
            None => out.push_str(part),
        }
    }
    let joined = if dir.is_empty() && !base.contains('/') { out } else { format!("{dir}/{out}") };
    truncate(&joined, 500)
}

fn is_hashlike(s: &str) -> bool {
    let hex = s.len() >= 6 && s.chars().all(|c| c.is_ascii_hexdigit()) && s.chars().any(|c| c.is_ascii_digit());
    let mixed = s.len() >= 8 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && s.chars().any(|c| c.is_ascii_digit()) && s.chars().any(|c| c.is_ascii_uppercase());
    hex || mixed
}

fn fingerprint(detector: &str, transaction: &str, offender: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(detector.as_bytes());
    h.update([0]);
    h.update(transaction.as_bytes());
    h.update([0]);
    h.update(offender.as_bytes());
    format!("perf:{detector}:{}", &hex::encode(h.finalize())[..24])
}

fn title(detector: &str, offender: &str) -> String {
    let what = truncate(offender, 160);
    match detector {
        "n_plus_one_db" => format!("N+1 query: {what}"),
        "n_plus_one_http" => format!("N+1 API calls: {what}"),
        "slow_db_query" => format!("Slow DB query: {what}"),
        "consecutive_http" => format!("Consecutive HTTP calls: {what}"),
        "render_blocking_asset" => format!("Render-blocking asset: {what}"),
        "main_thread_io" => format!("Main-thread I/O: {what}"),
        _ => what,
    }
}

/// One offending trace found by a detector.
#[derive(Debug, Clone)]
pub struct Finding {
    pub project_id: String,
    pub detector: &'static str,
    pub trace_id: String,
    pub parent_span_id: String,
    pub service: String,
    pub transaction: String,
    pub release: String,
    pub environment: String,
    pub ts: i64,
    pub offender: String,
    pub span_ids: Vec<String>,
    pub span_count: u64,
    pub total_ms: f64,
    pub max_ms: f64,
    pub savings_ms: f64,
    pub evidence: Value,
}

struct Window {
    since: i64,
    until: i64,
    project_id: Option<String>,
}

impl Window {
    fn cond(&self, detector: &str) -> (String, Vec<(&'static str, String)>) {
        let mut sql = "start >= fromUnixTimestamp64Milli({since:Int64}) AND start < fromUnixTimestamp64Milli({until:Int64}) AND is_root = 0".to_string();
        let mut params = vec![("since", self.since.to_string()), ("until", self.until.to_string()), ("det", detector.to_string())];
        if let Some(p) = &self.project_id {
            sql.push_str(" AND project_id = {p:String}");
            params.push(("p", p.clone()));
        }
        // A trace already reported by this detector (an overlapping or repeated scan) is skipped.
        sql.push_str(
            " AND (project_id, trace_id) NOT IN (SELECT project_id, trace_id FROM perf_issue_occurrences WHERE detector = {det:String} \
             AND timestamp >= fromUnixTimestamp64Milli({since:Int64}) - INTERVAL 1 HOUR)",
        );
        (sql, params)
    }
}

const GROUP_COLS: &str = "project_id, trace_id, parent_span_id, any(service) AS svc, any(transaction) AS own_tx, any(release) AS rel, any(environment) AS env, \
    count() AS n_spans, sum(duration_ms) AS total, max(duration_ms) AS mx, min(toUnixTimestamp64Milli(start)) AS first_ms";

fn finding(detector: &'static str, r: &Value, offender: String, ids: Vec<String>) -> Finding {
    Finding {
        project_id: s(&r["project_id"]),
        detector,
        trace_id: s(&r["trace_id"]),
        parent_span_id: s(&r["parent_span_id"]),
        service: s(&r["svc"]),
        transaction: s(&r["own_tx"]),
        release: s(&r["rel"]),
        environment: s(&r["env"]),
        ts: num(&r["first_ms"]) as i64,
        offender,
        span_ids: ids,
        span_count: num(&r["n_spans"]) as u64,
        total_ms: num(&r["total"]),
        max_ms: num(&r["mx"]),
        savings_ms: 0.0,
        evidence: json!({}),
    }
}

fn ids_of(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect()
}

async fn repeated(state: &AppState, w: &Window, detector: &'static str) -> anyhow::Result<Vec<Finding>> {
    let (ops, key, min_total) = match detector {
        "n_plus_one_db" => (DB_OPS.to_string(), db_query_expr(), N1_DB_MIN_TOTAL_MS),
        _ => (HTTP_OPS.to_string(), format!("concat({HTTP_HOST}, ' ', name)"), N1_HTTP_MIN_TOTAL_MS),
    };
    let (cond, mut params) = w.cond(detector);
    params.push(("minn", MIN_REPEATS.to_string()));
    params.push(("mint", min_total.to_string()));
    let rows = state
        .ch
        .query(
            &format!(
                "SELECT {GROUP_COLS}, {key} AS offender, groupArray(50)(span_id) AS ids, uniqExact(name) AS n_names \
                 FROM spans WHERE {cond} AND {ops} GROUP BY project_id, trace_id, parent_span_id, offender \
                 HAVING n_spans >= {{minn:UInt32}} AND total >= {{mint:Float64}} AND offender != '' LIMIT 5000"
            ),
            &params,
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| {
            let mut f = finding(detector, r, truncate(&s(&r["offender"]), 500), ids_of(&r["ids"]));
            f.evidence = json!({"repeats": f.span_count, "avg_ms": round(f.total_ms / f.span_count.max(1) as f64, 2)});
            f
        })
        .collect())
}

async fn slow_queries(state: &AppState, w: &Window) -> anyhow::Result<Vec<Finding>> {
    let (cond, mut params) = w.cond("slow_db_query");
    params.push(("slow", SLOW_DB_MS.to_string()));
    let q = db_query_expr();
    let rows = state
        .ch
        .query(
            &format!(
                "SELECT {GROUP_COLS}, {q} AS offender, groupArray(20)(span_id) AS ids FROM spans WHERE {cond} AND {DB_OPS} AND duration_ms >= {{slow:Float64}} \
                 GROUP BY project_id, trace_id, parent_span_id, offender HAVING match(lower(offender), '^\\\\s*(\\\\(\\\\s*)?(select|with)\\\\b') LIMIT 5000"
            ),
            &params,
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| {
            let mut f = finding("slow_db_query", r, truncate(&s(&r["offender"]), 500), ids_of(&r["ids"]));
            f.evidence = json!({"duration_ms": round(f.max_ms, 1), "threshold_ms": SLOW_DB_MS});
            f
        })
        .collect())
}

/// The longest run of HTTP calls where each starts after the previous one ended.
/// Input: (start_ms, duration_ms, span_id, name) sorted by start.
pub fn longest_sequential(calls: &[(f64, f64, String, String)]) -> Vec<usize> {
    let mut best: Vec<usize> = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    for (i, c) in calls.iter().enumerate() {
        if c.1 < CONSECUTIVE_MIN_SPAN_MS {
            if cur.len() > best.len() {
                best = std::mem::take(&mut cur);
            }
            cur.clear();
            continue;
        }
        match cur.last() {
            // 1 ms tolerance for clock rounding between spans.
            Some(&j) if c.0 + 1.0 >= calls[j].0 + calls[j].1 => cur.push(i),
            Some(_) => {
                if cur.len() > best.len() {
                    best = cur.clone();
                }
                cur = vec![i];
            }
            None => cur.push(i),
        }
    }
    if cur.len() > best.len() {
        best = cur;
    }
    best
}

async fn consecutive_http(state: &AppState, w: &Window) -> anyhow::Result<Vec<Finding>> {
    let (cond, mut params) = w.cond("consecutive_http");
    params.push(("minn", CONSECUTIVE_MIN_SPANS.to_string()));
    let rows = state
        .ch
        .query(
            &format!(
                "SELECT {GROUP_COLS}, arraySort(x -> x.1, groupArray(200)((toFloat64(toUnixTimestamp64Milli(start)), duration_ms, span_id, concat({HTTP_HOST}, ' ', name)))) AS calls \
                 FROM spans WHERE {cond} AND {HTTP_OPS} GROUP BY project_id, trace_id, parent_span_id HAVING n_spans >= {{minn:UInt32}} LIMIT 5000"
            ),
            &params,
        )
        .await?;
    let mut out = Vec::new();
    for r in &rows {
        let calls: Vec<(f64, f64, String, String)> = r["calls"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| (num(&c[0]), num(&c[1]), s(&c[2]), s(&c[3])))
            .collect();
        let run = longest_sequential(&calls);
        if run.len() < CONSECUTIVE_MIN_SPANS {
            continue;
        }
        let durs: Vec<f64> = run.iter().map(|&i| calls[i].1).collect();
        let total: f64 = durs.iter().sum();
        let max = durs.iter().cloned().fold(0.0, f64::max);
        if total - max < CONSECUTIVE_MIN_SAVING_MS {
            continue;
        }
        let mut names: Vec<String> = run.iter().map(|&i| calls[i].3.trim().to_string()).collect();
        let sequence = names.clone();
        names.dedup();
        let mut f = finding("consecutive_http", r, truncate(&names.join(", "), 500), run.iter().map(|&i| calls[i].2.clone()).collect());
        f.span_count = run.len() as u64;
        f.total_ms = total;
        f.max_ms = max;
        f.savings_ms = total - max;
        f.ts = calls[run[0]].0 as i64;
        f.evidence = json!({"calls": sequence, "sequential_ms": round(total, 1), "parallel_ms": round(max, 1), "could_save_ms": round(total - max, 1)});
        out.push(f);
    }
    Ok(out)
}

async fn render_blocking(state: &AppState, w: &Window) -> anyhow::Result<Vec<Finding>> {
    let (cond, mut params) = w.cond("render_blocking_asset");
    params.push(("minms", RENDER_BLOCKING_MIN_MS.to_string()));
    let rows = state
        .ch
        .query(
            &format!(
                "SELECT project_id, trace_id, parent_span_id, service AS svc, transaction AS own_tx, release AS rel, environment AS env, 1 AS n_spans, \
                 duration_ms AS total, duration_ms AS mx, toUnixTimestamp64Milli(start) AS first_ms, span_id AS sid, name AS asset \
                 FROM spans WHERE {cond} AND startsWith(op, 'resource.') AND duration_ms >= {{minms:Float64}} \
                 AND (attributes['resource.render_blocking_status'] = 'blocking' OR attributes['render_blocking_status'] = 'blocking') LIMIT 5000"
            ),
            &params,
        )
        .await?;
    if rows.is_empty() {
        return Ok(vec![]);
    }
    // First Contentful Paint of each page load: on the pageload span or the web.vitals span.
    let traces: Vec<String> = rows.iter().map(|r| s(&r["trace_id"])).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    let mut fcp: HashMap<(String, String), f64> = HashMap::new();
    for chunk in traces.chunks(500) {
        let fr = state
            .ch
            .query(
                "SELECT project_id, trace_id, max(measurements['fcp']) AS fcp_ms FROM spans WHERE trace_id IN {ids:Array(String)} AND op IN ('pageload', 'web.vitals') \
                 AND start >= fromUnixTimestamp64Milli({since:Int64}) - INTERVAL 1 HOUR AND start < fromUnixTimestamp64Milli({until:Int64}) + INTERVAL 1 HOUR \
                 GROUP BY project_id, trace_id",
                &[("ids", ch_array(chunk)), ("since", w.since.to_string()), ("until", w.until.to_string())],
            )
            .await?;
        for r in fr {
            fcp.insert((s(&r["project_id"]), s(&r["trace_id"])), num(&r["fcp_ms"]));
        }
    }
    let mut out = Vec::new();
    for r in &rows {
        let Some(&page_fcp) = fcp.get(&(s(&r["project_id"]), s(&r["trace_id"]))).filter(|v| **v > 0.0) else { continue };
        let dur = num(&r["total"]);
        if dur < page_fcp / 3.0 {
            continue;
        }
        let mut f = finding("render_blocking_asset", r, normalize_asset(&s(&r["asset"])), vec![s(&r["sid"])]);
        f.evidence = json!({"asset": s(&r["asset"]), "duration_ms": round(dur, 1), "fcp_ms": round(page_fcp, 1), "share_of_fcp": round(dur / page_fcp, 3)});
        out.push(f);
    }
    Ok(out)
}

async fn main_thread_io(state: &AppState, w: &Window) -> anyhow::Result<Vec<Finding>> {
    let (cond, mut params) = w.cond("main_thread_io");
    params.push(("minms", MAIN_THREAD_MIN_MS.to_string()));
    let q = db_query_expr();
    let rows = state
        .ch
        .query(
            &format!(
                "SELECT {GROUP_COLS}, concat(op, ' ', if({DB_OPS}, {q}, replaceRegexpAll(name, '[0-9]+', '*'))) AS offender, groupArray(20)(span_id) AS ids \
                 FROM spans WHERE {cond} AND duration_ms >= {{minms:Float64}} \
                 AND (lower(attributes['thread.name']) IN ('main', 'ui', 'main thread', 'mainthread') OR attributes['thread.main'] IN ('true', '1') \
                      OR attributes['blocked_main_thread'] IN ('true', '1')) \
                 AND (startsWith(op, 'file.') OR {DB_OPS} OR {HTTP_OPS} OR startsWith(op, 'serialize') OR startsWith(op, 'json.') \
                      OR startsWith(op, 'image.decode') OR startsWith(op, 'xml.') OR startsWith(op, 'io.')) \
                 GROUP BY project_id, trace_id, parent_span_id, offender LIMIT 5000"
            ),
            &params,
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| {
            let mut f = finding("main_thread_io", r, truncate(&s(&r["offender"]), 500), ids_of(&r["ids"]));
            f.evidence = json!({"blocked_ms": round(f.total_ms, 1), "frames_dropped_estimate": (f.total_ms / 16.7).floor()});
            f
        })
        .collect())
}

/// Fill in each finding's transaction from its trace's root span (same service first).
async fn resolve_transactions(state: &AppState, w: &Window, findings: &mut [Finding]) -> anyhow::Result<()> {
    let traces: Vec<String> = findings
        .iter()
        .filter(|f| f.transaction.is_empty())
        .map(|f| f.trace_id.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut by_service: HashMap<(String, String, String), (String, String)> = HashMap::new();
    let mut by_trace: HashMap<(String, String), (i64, String, String)> = HashMap::new();
    for chunk in traces.chunks(500) {
        let rows = state
            .ch
            .query(
                "SELECT project_id, trace_id, service AS svc, argMin(transaction, start) AS root_tx, argMin(release, start) AS root_rel, \
                 min(toUnixTimestamp64Milli(start)) AS first_ms FROM spans WHERE is_root = 1 AND trace_id IN {ids:Array(String)} \
                 AND start >= fromUnixTimestamp64Milli({since:Int64}) - INTERVAL 1 HOUR AND start < fromUnixTimestamp64Milli({until:Int64}) + INTERVAL 1 HOUR \
                 GROUP BY project_id, trace_id, svc",
                &[("ids", ch_array(chunk)), ("since", w.since.to_string()), ("until", w.until.to_string())],
            )
            .await?;
        for r in rows {
            let (p, t, sv) = (s(&r["project_id"]), s(&r["trace_id"]), s(&r["svc"]));
            let val = (s(&r["root_tx"]), s(&r["root_rel"]));
            let first = num(&r["first_ms"]) as i64;
            let e = by_trace.entry((p.clone(), t.clone())).or_insert((i64::MAX, String::new(), String::new()));
            if first < e.0 {
                *e = (first, val.0.clone(), val.1.clone());
            }
            by_service.insert((p, t, sv), val);
        }
    }
    for f in findings.iter_mut().filter(|f| f.transaction.is_empty()) {
        let hit = by_service
            .get(&(f.project_id.clone(), f.trace_id.clone(), f.service.clone()))
            .cloned()
            .or_else(|| by_trace.get(&(f.project_id.clone(), f.trace_id.clone())).map(|v| (v.1.clone(), v.2.clone())));
        if let Some((tx, rel)) = hit {
            f.transaction = tx;
            if f.release.is_empty() {
                f.release = rel;
            }
        }
    }
    Ok(())
}

/// Run every detector over a window. `project_id` limits the scan to one project.
pub async fn detect(state: &AppState, since: i64, until: i64, project_id: Option<&str>) -> anyhow::Result<Vec<Finding>> {
    let w = Window { since, until, project_id: project_id.map(String::from) };
    let mut all = Vec::new();
    all.extend(repeated(state, &w, "n_plus_one_db").await?);
    all.extend(repeated(state, &w, "n_plus_one_http").await?);
    all.extend(slow_queries(state, &w).await?);
    all.extend(consecutive_http(state, &w).await?);
    all.extend(render_blocking(state, &w).await?);
    all.extend(main_thread_io(state, &w).await?);
    resolve_transactions(state, &w, &mut all).await?;
    Ok(all)
}

#[derive(Serialize)]
struct OccurrenceRow {
    project_id: String,
    issue_id: String,
    fingerprint: String,
    detector: String,
    timestamp: String,
    trace_id: String,
    transaction: String,
    release: String,
    environment: String,
    parent_span_id: String,
    span_ids: Vec<String>,
    offender: String,
    span_count: u64,
    total_ms: f64,
    max_ms: f64,
    savings_ms: f64,
    weight: u64,
    evidence: String,
    retention_days: u16,
}

/// Findings grouped into issues: (project, fingerprint) -> findings.
fn group(findings: Vec<Finding>) -> BTreeMap<(String, String), Vec<Finding>> {
    let mut out: BTreeMap<(String, String), Vec<Finding>> = BTreeMap::new();
    for f in findings {
        let fp = fingerprint(f.detector, &f.transaction, &f.offender);
        out.entry((f.project_id.clone(), fp)).or_default().push(f);
    }
    out
}

/// Create or update issues for findings and store their occurrences. Returns a summary per issue.
pub async fn record(state: &AppState, findings: Vec<Finding>) -> anyhow::Result<Vec<Value>> {
    let mut summary = Vec::new();
    let mut projects: HashMap<String, Option<ProjectInfo>> = HashMap::new();
    for ((project_id, fp), mut list) in group(findings) {
        if !projects.contains_key(&project_id) {
            projects.insert(project_id.clone(), crate::projects::find(state, &project_id).await?);
        }
        let Some(project) = projects.get(&project_id).cloned().flatten() else { continue };
        list.sort_by_key(|f| f.ts);
        let latest = list.last().cloned().expect("non-empty group");
        let detector = latest.detector;
        let tx = if latest.transaction.is_empty() { "(unknown transaction)".to_string() } else { latest.transaction.clone() };
        let title = title(detector, &latest.offender);
        let (issue_id, change) = crate::processor::upsert_issue(state, &project, &fp, &title, &tx, "warning", &project.platform, &latest.release, latest.ts).await?;
        // The hourly new-issue cap can route this into the shared overflow issue: skip it then.
        // (A fingerprint merged into another issue lands on that issue, which is fine.)
        let row = sqlx::query("SELECT fingerprint, short_id FROM issues WHERE id = $1").bind(&issue_id).fetch_one(&state.db).await?;
        if row.s("fingerprint") == "vaka:new-issue-overflow" {
            continue;
        }
        if change == IssueChange::New {
            sqlx::query("UPDATE issues SET kind = 'performance' WHERE id = $1").bind(&issue_id).execute(&state.db).await?;
            let tags = json!({"transaction": tx, "perf.detector": detector});
            if let Err(e) = crate::ownership::assign_new_issue(state, &project.id, &issue_id, &json!([]), &tags).await {
                tracing::warn!("ownership rules failed: {e:#}");
            }
        }
        if list.len() > 1 {
            sqlx::query("UPDATE issues SET times_seen = times_seen + $1 WHERE id = $2").bind(list.len() as i64 - 1).bind(&issue_id).execute(&state.db).await?;
        }
        if change != IssueChange::Seen {
            let ctx = json!({"environment": if latest.environment.is_empty() { "production".to_string() } else { latest.environment.clone() }, "level": "warning",
                "release": latest.release, "handled": true, "kind": "performance", "detector": detector, "tags": {"transaction": tx, "perf.detector": detector}});
            crate::alerts::notify_issue(state, &project, &issue_id, if change == IssueChange::New { "new_issue" } else { "regression" }, Some(ctx));
        }
        let n = list.len();
        let keep = n.min(MAX_OCCURRENCES_PER_SCAN);
        let rows: Vec<OccurrenceRow> = list
            .iter()
            .skip(n - keep)
            .enumerate()
            .map(|(i, f)| OccurrenceRow {
                project_id: project.id.clone(),
                issue_id: issue_id.clone(),
                fingerprint: fp.clone(),
                detector: f.detector.to_string(),
                timestamp: ch_time(f.ts),
                trace_id: f.trace_id.clone(),
                transaction: f.transaction.clone(),
                release: f.release.clone(),
                environment: if f.environment.is_empty() { "production".into() } else { f.environment.clone() },
                parent_span_id: f.parent_span_id.clone(),
                span_ids: f.span_ids.clone(),
                offender: f.offender.clone(),
                span_count: f.span_count,
                total_ms: f.total_ms,
                max_ms: f.max_ms,
                savings_ms: f.savings_ms,
                weight: if i + 1 == keep { (n - keep + 1) as u64 } else { 1 },
                evidence: f.evidence.to_string(),
                retention_days: project.retention_days as u16,
            })
            .collect();
        state.ch.insert("perf_issue_occurrences", &rows).await?;
        summary.push(json!({
            "issue": crate::query::short_id(&project.slug, row.i("short_id")), "issue_id": issue_id, "project": project.slug, "detector": detector,
            "title": title, "transaction": tx, "occurrences": n,
            "change": match change { IssueChange::New => "new", IssueChange::Regressed => "regressed", IssueChange::Seen => "seen" },
        }));
    }
    Ok(summary)
}

fn finding_json(f: &Finding) -> Value {
    json!({
        "detector": f.detector, "transaction": f.transaction, "offender": f.offender, "trace_id": f.trace_id, "timestamp": iso_time(f.ts),
        "release": f.release, "environment": f.environment, "span_count": f.span_count, "total_ms": round(f.total_ms, 1), "evidence": f.evidence,
    })
}

// ---------------------------------------------------------------------------
// Background job
// ---------------------------------------------------------------------------

/// Scan each finished window once a minute.
pub fn spawn(state: AppState) {
    if !enabled() {
        tracing::info!("automatic performance issues are off (VAKA_PERF_ISSUES)");
        return;
    }
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            if crate::readonly::requested() {
                continue; // metadata database migration in progress
            }
            if let Err(e) = scan_due(&state).await {
                tracing::warn!("performance issue detection failed: {e:#}");
            }
        }
    });
}

async fn scan_due(state: &AppState) -> anyhow::Result<()> {
    let now = now_ms();
    let until = now - SETTLE_MS;
    sqlx::query("INSERT INTO perf_detector_state (id, until_ms, updated_at) VALUES ('spans', $1, $2) ON CONFLICT (id) DO NOTHING")
        .bind(until - 600_000)
        .bind(now)
        .execute(&state.db)
        .await?;
    let prev = sqlx::query("SELECT until_ms FROM perf_detector_state WHERE id = 'spans'").fetch_one(&state.db).await?.i("until_ms");
    if until - prev < 30_000 {
        return Ok(());
    }
    // Claim the window: only the instance whose update wins scans it.
    let claimed = sqlx::query("UPDATE perf_detector_state SET until_ms = $1, updated_at = $2 WHERE id = 'spans' AND until_ms = $3")
        .bind(until)
        .bind(now)
        .bind(prev)
        .execute(&state.db)
        .await?
        .rows_affected()
        == 1;
    if !claimed {
        return Ok(());
    }
    let since = prev.max(until - MAX_WINDOW_MS);
    let findings = detect(state, since, until, None).await?;
    if !findings.is_empty() {
        let s = record(state, findings).await?;
        tracing::info!(issues = s.len(), "performance issues detected");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// On demand (REST + MCP)
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
pub struct DetectIn {
    #[serde(default)]
    pub since: Option<String>,
    #[serde(default)]
    pub until: Option<String>,
    /// Default true: report what the detectors find without creating issues.
    #[serde(default)]
    pub dry_run: Option<bool>,
}

pub async fn detect_now(state: &AppState, p: &Principal, project: &str, a: DetectIn) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    let dry_run = a.dry_run.unwrap_or(true);
    if !dry_run && !p.can_write(&proj.id) {
        return Err(ApiError(axum::http::StatusCode::FORBIDDEN, "creating issues needs a write token; use dry_run".into()));
    }
    let now = now_ms();
    let since = a.since.as_deref().and_then(|s| parse_time_expr(s, now)).unwrap_or(now - 3_600_000);
    let until = a.until.as_deref().and_then(|s| parse_time_expr(s, now)).unwrap_or(now);
    if until <= since || until - since > 7 * 86_400_000 {
        return Err(ApiError::bad("the window must be positive and at most 7 days"));
    }
    let findings = detect(state, since, until, Some(&proj.id)).await?;
    let found: Vec<Value> = findings.iter().take(200).map(finding_json).collect();
    let n = findings.len();
    let mut out = json!({"project": proj.slug, "since": iso_time(since), "until": iso_time(until), "dry_run": dry_run, "findings_total": n, "findings": found,
        "hint": "Traces that already produced an occurrence for a detector are skipped, so repeated scans don't double count. \
                 With dry_run false the findings become performance issues (list_issues kind=performance)."});
    if !dry_run {
        out["issues"] = json!(record(state, findings).await?);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Issue views
// ---------------------------------------------------------------------------

/// Occurrence counts per issue in a window, for list_issues.
pub async fn counts(state: &AppState, project_id: &str, since: i64, release: Option<&str>, environment: Option<&str>) -> anyhow::Result<Vec<(String, i64)>> {
    let mut cond = "project_id = {p:String} AND timestamp >= fromUnixTimestamp64Milli({since:Int64})".to_string();
    let mut params = vec![("p", project_id.to_string()), ("since", since.to_string())];
    if let Some(r) = release.filter(|r| !r.is_empty()) {
        cond.push_str(" AND release = {release:String}");
        params.push(("release", r.to_string()));
    }
    if let Some(e) = environment.filter(|e| !e.is_empty()) {
        cond.push_str(" AND environment = {env:String}");
        params.push(("env", e.to_string()));
    }
    let rows = state.ch.query(&format!("SELECT issue_id, sum(weight) AS n_occ FROM perf_issue_occurrences WHERE {cond} GROUP BY issue_id"), &params).await?;
    Ok(rows.iter().map(|r| (s(&r["issue_id"]), num(&r["n_occ"]) as i64)).collect())
}

const OCC_COLS: &str = "detector, toUnixTimestamp64Milli(timestamp) AS ts, trace_id, transaction AS tx, release, environment, parent_span_id, span_ids, \
    offender, span_count, total_ms, max_ms, savings_ms, weight, evidence";

fn occurrence_json(r: &Value) -> Value {
    let mut v = json!({
        "timestamp": iso_time(num(&r["ts"]) as i64), "trace_id": r["trace_id"], "transaction": r["tx"], "release": r["release"], "environment": r["environment"],
        "span_count": r["span_count"], "total_ms": round(num(&r["total_ms"]), 1), "max_ms": round(num(&r["max_ms"]), 1),
        "evidence": r["evidence"].as_str().and_then(|e| serde_json::from_str::<Value>(e).ok()).unwrap_or(Value::Null),
    });
    if num(&r["savings_ms"]) > 0.0 {
        v["could_save_ms"] = json!(round(num(&r["savings_ms"]), 1));
    }
    if num(&r["weight"]) > 1.0 {
        v["also_counts_for"] = json!(num(&r["weight"]) as i64 - 1);
    }
    v
}

/// The offending spans of one occurrence, with offsets from the first one.
async fn offending_spans(state: &AppState, project_id: &str, occ: &Value) -> anyhow::Result<Vec<Value>> {
    let ids = ids_of(&occ["span_ids"]);
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let rows = state
        .ch
        .query(
            "SELECT span_id, parent_span_id, name, op, status, toUnixTimestamp64Milli(start) AS start_ms, duration_ms, attributes FROM spans \
             WHERE project_id = {p:String} AND trace_id = {t:String} AND has({ids:Array(String)}, span_id) ORDER BY start LIMIT 50",
            &[("p", project_id.to_string()), ("t", s(&occ["trace_id"])), ("ids", ch_array(&ids))],
        )
        .await?;
    let t0 = rows.first().map(|r| num(&r["start_ms"])).unwrap_or(0.0);
    Ok(rows
        .iter()
        .map(|r| {
            let mut v = json!({"span_id": r["span_id"], "op": r["op"], "name": r["name"], "status": r["status"],
                "offset_ms": round(num(&r["start_ms"]) - t0, 1), "duration_ms": round(num(&r["duration_ms"]), 2)});
            let a = &r["attributes"];
            for k in ["db.query.text", "db.statement", "url.full", "http.url", "server.address", "thread.name", "code.function", "code.filepath", "code.lineno"] {
                if let Some(x) = a[k].as_str().filter(|x| !x.is_empty()) {
                    v["attributes"][k] = json!(truncate(x, 1000));
                }
            }
            v
        })
        .collect())
}

/// get_issue for a performance issue: occurrences instead of error events.
pub async fn issue_details(state: &AppState, mut issue: Value) -> QResult<Value> {
    let issue_id = s(&issue["id"]);
    let project_id = s(&issue["project_id"]);
    let params = [("p", project_id.clone()), ("i", issue_id.clone())];
    let latest = state
        .ch
        .query(&format!("SELECT {OCC_COLS} FROM perf_issue_occurrences WHERE project_id = {{p:String}} AND issue_id = {{i:String}} ORDER BY timestamp DESC LIMIT 1"), &params)
        .await?;
    let stats = state
        .ch
        .query(
            "SELECT sum(weight) AS occurrences, sumIf(weight, timestamp > now64(3) - INTERVAL 24 HOUR) AS occurrences_24h, uniq(trace_id) AS sampled_traces, \
             round(avg(total_ms), 1) AS avg_total_ms, round(quantile(0.95)(total_ms), 1) AS p95_total_ms \
             FROM perf_issue_occurrences WHERE project_id = {p:String} AND issue_id = {i:String}",
            &params,
        )
        .await?;
    let by = |col: &str| {
        format!("SELECT {col} AS value, sum(weight) AS occurrences FROM perf_issue_occurrences WHERE project_id = {{p:String}} AND issue_id = {{i:String}} GROUP BY value ORDER BY occurrences DESC LIMIT 10")
    };
    let releases = state.ch.query(&by("release"), &params).await?;
    let environments = state.ch.query(&by("environment"), &params).await?;
    let daily = state
        .ch
        .query(
            "SELECT toString(toDate(timestamp)) AS day, sum(weight) AS occurrences FROM perf_issue_occurrences WHERE project_id = {p:String} AND issue_id = {i:String} \
             AND timestamp > now64(3) - INTERVAL 14 DAY GROUP BY day ORDER BY day",
            &params,
        )
        .await?;
    let comments = sqlx::query("SELECT author, body, created_at FROM issue_comments WHERE issue_id = $1 ORDER BY created_at")
        .bind(&issue_id)
        .fetch_all(&state.db)
        .await?
        .iter()
        .map(|r| json!({"author": r.s("author"), "body": r.s("body"), "created_at": iso_time(r.i("created_at"))}))
        .collect::<Vec<_>>();
    let (detector, transaction, offender) = latest.first().map(|r| (s(&r["detector"]), s(&r["tx"]), s(&r["offender"]))).unwrap_or_default();
    let (what, fix) = detector_info(&detector);
    issue["detector"] = json!(detector);
    issue["detector_description"] = json!(what);
    issue["transaction"] = json!(transaction);
    issue["offender"] = json!(offender);
    issue["suggestion"] = json!(fix);
    issue["stats"] = stats.first().cloned().unwrap_or(json!({}));
    issue["by_release"] = json!(releases);
    issue["by_environment"] = json!(environments);
    issue["daily_last_14d"] = json!(daily);
    issue["comments"] = json!(comments);
    issue["links"] = json!(crate::fixctx::links_for(state, &issue_id).await?);
    issue["latest_occurrence"] = match latest.first() {
        Some(r) => {
            let mut v = occurrence_json(r);
            v["spans"] = json!(offending_spans(state, &project_id, r).await.unwrap_or_default());
            v
        }
        None => Value::Null,
    };
    issue["hint"] = json!("A performance issue: each occurrence is one trace where the detector matched. Open latest_occurrence.trace_id with get_trace, \
        and use db_queries / http_dependencies for the wider picture.");
    Ok(issue)
}

pub async fn list_occurrences(state: &AppState, issue: &Value, limit: Option<i64>) -> QResult<Value> {
    let rows = state
        .ch
        .query(
            &format!("SELECT {OCC_COLS} FROM perf_issue_occurrences WHERE project_id = {{p:String}} AND issue_id = {{i:String}} ORDER BY timestamp DESC LIMIT {{l:UInt32}}"),
            &[("p", s(&issue["project_id"])), ("i", s(&issue["id"])), ("l", limit.unwrap_or(20).clamp(1, 100).to_string())],
        )
        .await?;
    Ok(json!({"issue": issue["short_id"], "kind": "performance", "occurrences": rows.iter().map(occurrence_json).collect::<Vec<_>>()}))
}

/// get_fix_context for a performance issue (the issue as returned by issue_details).
pub fn fix_context(issue: &Value) -> Value {
    let short = s(&issue["short_id"]);
    let title = s(&issue["title"]);
    let occ = &issue["latest_occurrence"];
    let mut next = vec![
        format!("Open the trace with get_trace (trace_id {}) and find the code that issues the offending spans in transaction `{}`.", s(&occ["trace_id"]), s(&issue["transaction"])),
        s(&issue["suggestion"]),
        format!("Put `Fixes {short}` in the commit message; after the fix ships, the detector stops matching and the issue stays resolved."),
        format!("After opening a PR, record it with link_issue (issue {short}, url) so other agents don't duplicate the work."),
    ];
    let open_prs: Vec<&Value> = issue["links"].as_array().into_iter().flatten().filter(|l| l["kind"] == "pull_request").collect();
    if let Some(pr) = open_prs.first() {
        next.insert(0, format!("A pull request is already linked ({}); check it before starting new work.", s(&pr["url"])));
    }
    json!({
        "issue": {
            "id": issue["id"], "short_id": short, "kind": "performance", "title": title, "culprit": issue["culprit"], "level": issue["level"], "status": issue["status"],
            "platform": issue["platform"], "first_seen": issue["first_seen"], "last_seen": issue["last_seen"], "times_seen": issue["times_seen"],
            "first_release": issue["first_release"], "last_release": issue["last_release"], "assignee": issue["assignee"], "owners": issue["owners"],
            "url": issue["url"], "stats": issue["stats"],
        },
        "detector": issue["detector"], "problem": issue["detector_description"], "transaction": issue["transaction"], "offender": issue["offender"],
        "suggestion": issue["suggestion"], "occurrence": occ, "by_release": issue["by_release"], "links": issue["links"],
        "comments": issue["comments"].as_array().map(|c| c.iter().rev().take(5).rev().cloned().collect::<Vec<_>>()).unwrap_or_default(),
        "suggested": {
            "branch": format!("vaka/{}-{}", short.to_lowercase(), crate::fixctx::slugify(&title, 40)),
            "commit_trailer": format!("Fixes {short}"),
            "pr_title": format!("Fix {short}: {}", truncate(&title, 80)),
        },
        "next_steps": next,
    })
}

// ---------------------------------------------------------------------------
// REST + MCP registration
// ---------------------------------------------------------------------------

pub fn router() -> axum::Router<AppState> {
    use axum::extract::{Path, State};
    use axum::routing::post;
    use axum::Json;
    axum::Router::new().route(
        "/api/v1/projects/{p}/performance/issues/detect",
        post(|State(s): State<AppState>, p: Principal, Path(project): Path<String>, body: Option<Json<DetectIn>>| async move {
            detect_now(&s, &p, &project, body.map(|b| b.0).unwrap_or_default()).await.map(Json)
        }),
    )
}

pub fn mcp_tool() -> Value {
    json!({
        "name": "detect_performance_issues",
        "title": "Detect performance issues",
        "description": "Run the performance issue detectors (N+1 queries, N+1 API calls, slow DB queries, consecutive HTTP calls, render-blocking assets, \
            main-thread I/O) over a project's spans now. dry_run (default true) only reports findings; dry_run false creates or updates issues of kind \
            performance (needs a write token). Detection also runs automatically every minute; list them with list_issues kind=performance.",
        "inputSchema": {"type": "object", "properties": {
            "project": {"type": "string", "description": "Project slug or id (see list_projects)"},
            "since": {"type": "string", "description": "Start of the window (default 1h, at most 7 days)"},
            "until": {"type": "string", "description": "End of the window (default now)"},
            "dry_run": {"type": "boolean", "description": "Only report findings (default true)"},
        }, "required": ["project"]},
        "annotations": {"title": "Detect performance issues", "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
    })
}

pub async fn mcp_call(state: &AppState, p: &Principal, a: &Value) -> QResult<Value> {
    let project = a["project"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| ApiError::bad("missing required argument `project`"))?;
    let input = DetectIn { since: a["since"].as_str().map(String::from), until: a["until"].as_str().map(String::from), dry_run: a["dry_run"].as_bool() };
    detect_now(state, p, project, input).await
}

pub fn openapi_path() -> (String, Value) {
    (
        "/api/v1/projects/{p}/performance/issues/detect".into(),
        json!({"post": {"summary": "Run the performance issue detectors now (dry_run default true; false creates issues and needs a write token)",
            "parameters": [{"name": "p", "in": "path", "required": true, "schema": {"type": "string"}}],
            "requestBody": {"content": {"application/json": {"schema": {"type": "object", "description": "{since?: 1h, until?, dry_run?: bool}"}}}},
            "responses": {"200": {"description": "{findings, issues?}"}, "4XX": {"description": "{\"error\": \"...\"}"}}}}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(start: f64, dur: f64, id: &str) -> (f64, f64, String, String) {
        (start, dur, id.into(), "GET /x".into())
    }

    #[test]
    fn sequential_runs() {
        // a, b, c back to back; d overlaps c; e after d.
        let calls = vec![call(0.0, 200.0, "a"), call(200.0, 200.0, "b"), call(401.0, 200.0, "c"), call(500.0, 200.0, "d"), call(700.0, 200.0, "e")];
        assert_eq!(longest_sequential(&calls), vec![0, 1, 2]);
        // Short calls break a run.
        let calls = vec![call(0.0, 200.0, "a"), call(200.0, 10.0, "b"), call(210.0, 200.0, "c")];
        assert_eq!(longest_sequential(&calls).len(), 1);
        // All parallel.
        let calls = vec![call(0.0, 200.0, "a"), call(1.0, 200.0, "b"), call(2.0, 200.0, "c")];
        assert_eq!(longest_sequential(&calls).len(), 1);
    }

    #[test]
    fn assets_and_fingerprints() {
        assert_eq!(normalize_asset("https://cdn.example.com/assets/app.3f9a1c2b.js?v=2"), "https://cdn.example.com/assets/app.*.js");
        assert_eq!(normalize_asset("https://shop.example/static/main-BxY7k2Qz.css"), "https://shop.example/static/main-*.css");
        assert_eq!(normalize_asset("https://shop.example/fonts.css"), "https://shop.example/fonts.css");
        assert_eq!(normalize_asset("/js/vendor.min.js"), "/js/vendor.min.js");
        let a = fingerprint("n_plus_one_db", "GET /orders/:id", "SELECT * FROM items WHERE id = ?");
        assert!(a.starts_with("perf:n_plus_one_db:"));
        assert_ne!(a, fingerprint("n_plus_one_db", "GET /carts/:id", "SELECT * FROM items WHERE id = ?"));
        assert_eq!(ch_array(&["ab".into(), "c'd".into()]), "['ab','c\\'d']");
        assert_eq!(title("slow_db_query", "SELECT 1"), "Slow DB query: SELECT 1");
        assert!(DETECTORS.iter().all(|d| !d.1.is_empty() && !d.2.is_empty()));
    }
}
