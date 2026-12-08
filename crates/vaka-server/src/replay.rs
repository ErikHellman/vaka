//! Session replay: recordings in the rrweb event format, sent by the browser SDK in segments.
//!
//! Segments are stored as gzipped JSON files under the artifact directory (mirrored to S3 when
//! configured) and indexed one row per segment in ClickHouse (`replay_segments`). A replay's id is
//! normally the session id, so errors and timelines link to replays through `session_id`.
//!
//! Agents can't watch a video, so recordings are also turned into text: an action log (clicks,
//! typing, navigation, HTTP and console breadcrumbs, errors) and DOM snapshots at a moment.
//! Masking happens in the SDK; the server only scrubs secrets and emails from the strings.

use crate::auth::{ApiError, Principal};
use crate::db::RowExt;
use crate::query::{project_for, QResult};
use crate::state::{AppState, ProjectInfo};
use crate::util::{ch_time, iso_time, now_ms, parse_time_expr, truncate};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};

/// Largest accepted segment body (compressed).
pub const MAX_SEGMENT_BYTES: usize = 4 * 1024 * 1024;
/// Largest segment after decompression.
const MAX_DECOMPRESSED: usize = 32 * 1024 * 1024;
/// Most segments per replay (60 minutes at 10 s per segment, plus slack for page hides).
const MAX_SEGMENTS: u32 = 1000;
/// Most recording data read back for one replay.
const MAX_REPLAY_BYTES: usize = 64 * 1024 * 1024;
/// Full replays parsed at the same time (each can take several times MAX_REPLAY_BYTES in memory).
static LOADS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
/// Segments per minute from one address and project.
const IP_SEGMENTS_PER_MINUTE: u32 = 60;
/// Days rows outlive the replay retention, so the maintenance job (which also deletes the
/// files) gets to them before the ClickHouse TTL does.
const TTL_SLACK_DAYS: i64 = 7;

pub static LIMITER: once_cell::sync::Lazy<crate::ratelimit::Limiter> =
    once_cell::sync::Lazy::new(|| crate::ratelimit::Limiter::new(60_000, 200_000));

/// Stored (compressed) replay bytes per project and hour.
static BYTES: once_cell::sync::Lazy<crate::ratelimit::Limiter> = once_cell::sync::Lazy::new(|| crate::ratelimit::Limiter::new(3_600_000, 100_000));

/// Replay bytes a project may store per hour (`VAKA_REPLAY_MB_PER_HOUR`, default 1000).
fn hourly_budget() -> u32 {
    static V: once_cell::sync::Lazy<u32> = once_cell::sync::Lazy::new(|| {
        let mb = std::env::var("VAKA_REPLAY_MB_PER_HOUR").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|v| *v > 0).unwrap_or(1000);
        (mb * 1024 * 1024).min(u32::MAX as u64) as u32
    });
    *V
}

pub enum Reject {
    Bad(String),
    Disabled,
    RateLimited(String),
    Unavailable(String),
}

impl From<anyhow::Error> for Reject {
    fn from(e: anyhow::Error) -> Self {
        Reject::Unavailable(format!("{e:#}"))
    }
}

#[derive(Deserialize)]
pub struct SegmentIn {
    pub replay_id: String,
    #[serde(default)]
    pub session_id: String,
    pub segment: u32,
    /// `error` (buffered and sent because an error happened) or `session` (sampled).
    #[serde(default)]
    pub trigger: String,
    #[serde(default)]
    pub release: String,
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub user_id: String,
    pub events: Vec<Value>,
}

#[derive(Serialize)]
struct SegmentRow {
    project_id: String,
    replay_id: String,
    session_id: String,
    segment: u32,
    start_ts: String,
    end_ts: String,
    received_at: String,
    trigger: String,
    bytes: u32,
    event_count: u32,
    has_full_snapshot: u8,
    urls: Vec<String>,
    clicks: u32,
    rage_clicks: u32,
    dead_clicks: u32,
    error_event_ids: Vec<String>,
    user_id: String,
    release: String,
    environment: String,
    browser: String,
    os_name: String,
    device_type: String,
    country: String,
    viewport: String,
    retention_days: u16,
}

/// A ClickHouse `Array(String)` query parameter value.
fn ch_array<S: AsRef<str>>(items: &[S]) -> String {
    let quoted: Vec<String> = items.iter().map(|s| format!("'{}'", s.as_ref().replace('\\', "\\\\").replace('\'', "\\'"))).collect();
    format!("[{}]", quoted.join(","))
}

pub fn valid_id(s: &str) -> bool {
    (8..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn gunzip_limited(b: &[u8], max: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(b)
        .take(max as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| format!("bad gzip body: {e}"))?;
    if out.len() > max {
        return Err(format!("segment is larger than {} MB uncompressed", max / 1024 / 1024));
    }
    Ok(out)
}

pub fn gzip(b: &[u8]) -> Vec<u8> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let _ = enc.write_all(b);
    enc.finish().unwrap_or_default()
}

/// Parse a request body: gzipped (detected by its magic bytes, as `sendBeacon` can't set
/// `Content-Encoding`) or plain JSON.
pub fn parse_body(body: &[u8]) -> Result<SegmentIn, String> {
    let raw;
    let json = if body.starts_with(&[0x1f, 0x8b]) {
        raw = gunzip_limited(body, MAX_DECOMPRESSED)?;
        &raw[..]
    } else {
        body
    };
    serde_json::from_slice(json).map_err(|e| format!("invalid replay JSON: {e}"))
}

fn ev_type(e: &Value) -> i64 {
    e["type"].as_i64().unwrap_or(-1)
}

fn ev_ts(e: &Value) -> Option<i64> {
    e["timestamp"].as_f64().map(|f| f as i64)
}

fn custom_tag(e: &Value) -> Option<&str> {
    (ev_type(e) == 5).then(|| e["data"]["tag"].as_str()).flatten()
}

#[derive(Default, Debug, PartialEq)]
pub struct Stats {
    pub start_ms: i64,
    pub end_ms: i64,
    pub has_full_snapshot: bool,
    pub urls: Vec<String>,
    pub clicks: u32,
    pub rage_clicks: u32,
    pub dead_clicks: u32,
    pub error_event_ids: Vec<String>,
    pub viewport: String,
}

pub fn stats(events: &[Value]) -> Stats {
    let mut s = Stats { start_ms: i64::MAX, end_ms: i64::MIN, ..Default::default() };
    for e in events {
        if let Some(t) = ev_ts(e) {
            s.start_ms = s.start_ms.min(t);
            s.end_ms = s.end_ms.max(t);
        }
        match ev_type(e) {
            2 => s.has_full_snapshot = true,
            3 if e["data"]["source"] == 2 && matches!(e["data"]["type"].as_i64(), Some(2) | Some(4)) => s.clicks += 1,
            4 => {
                if let Some(h) = e["data"]["href"].as_str() {
                    if !s.urls.iter().any(|u| u == h) && s.urls.len() < 50 {
                        s.urls.push(truncate(h, 500));
                    }
                }
                if let (Some(w), Some(h)) = (e["data"]["width"].as_i64(), e["data"]["height"].as_i64()) {
                    s.viewport = format!("{w}x{h}");
                }
            }
            _ => {}
        }
        match custom_tag(e) {
            Some("vaka.rage_click") => s.rage_clicks += 1,
            Some("vaka.dead_click") => s.dead_clicks += 1,
            Some("vaka.error") => {
                if let Some(id) = e["data"]["payload"]["event_id"].as_str() {
                    if s.error_event_ids.len() < 100 {
                        s.error_event_ids.push(truncate(id, 64));
                    }
                }
            }
            Some("vaka.breadcrumb") if e["data"]["payload"]["category"] == "navigation" => {
                if let Some(to) = e["data"]["payload"]["data"]["to"].as_str() {
                    if !s.urls.iter().any(|u| u == to) && s.urls.len() < 50 {
                        s.urls.push(truncate(to, 500));
                    }
                }
            }
            _ => {}
        }
    }
    if s.start_ms == i64::MAX {
        s.start_ms = 0;
        s.end_ms = 0;
    }
    s
}

pub(crate) fn segment_path(state: &AppState, project_id: &str, replay_id: &str, segment: u32) -> String {
    format!("{}/replays/{project_id}/{replay_id}/{segment:05}.json.gz", state.config.artifact_dir())
}

fn replay_dir(state: &AppState, project_id: &str, replay_id: &str) -> String {
    format!("{}/replays/{project_id}/{replay_id}", state.config.artifact_dir())
}

pub fn row_retention(p: &ProjectInfo) -> i64 {
    p.replay_retention_days.min(p.retention_days).max(1)
}

/// Accept one segment.
pub async fn ingest(state: &AppState, project: &ProjectInfo, ctx: &crate::ingest::RequestCtx, mut seg: SegmentIn) -> Result<Value, Reject> {
    if !project.replay_enabled {
        return Err(Reject::Disabled);
    }
    if !valid_id(&seg.replay_id) {
        return Err(Reject::Bad("`replay_id` must be 8-64 letters, digits, `-` or `_`".into()));
    }
    if !seg.session_id.is_empty() && seg.session_id.len() > 128 {
        return Err(Reject::Bad("`session_id` is too long".into()));
    }
    if seg.segment >= MAX_SEGMENTS {
        return Err(Reject::Bad(format!("a replay has at most {MAX_SEGMENTS} segments")));
    }
    if seg.events.is_empty() {
        return Err(Reject::Bad("`events` is empty".into()));
    }
    if seg.events.iter().any(|e| !e.is_object() || ev_ts(e).is_none() || ev_type(e) < 0) {
        return Err(Reject::Bad("every event needs a numeric `type` and `timestamp` (rrweb format)".into()));
    }
    if let Some(ip) = ctx.ip {
        let key = format!("{}|{}", project.id, crate::ratelimit::ip_key(ip));
        if !LIMITER.take(&key, IP_SEGMENTS_PER_MINUTE, now_ms()) {
            return Err(Reject::RateLimited(format!("too many replay segments from this address: the limit is {IP_SEGMENTS_PER_MINUTE} per minute")));
        }
    }
    if project.scrub_enabled {
        let scrubber = crate::scrub::Scrubber::new(&project.scrub_fields);
        for e in seg.events.iter_mut() {
            scrubber.scrub_value(e);
        }
    }
    let st = stats(&seg.events);
    let blob = gzip(&serde_json::to_vec(&seg.events).map_err(|e| Reject::Bad(e.to_string()))?);
    let path = segment_path(state, &project.id, &seg.replay_id, seg.segment);
    // A segment is written once: a retry is acknowledged, and nobody can replace a stored one.
    if tokio::fs::try_exists(&path).await.unwrap_or(false) {
        return Ok(json!({"ok": true, "replay_id": seg.replay_id, "segment": seg.segment, "duplicate": true}));
    }
    if !BYTES.take_n(&project.id, blob.len().min(u32::MAX as usize) as u32, hourly_budget(), now_ms()) {
        return Err(Reject::RateLimited("this project is over its hourly session replay budget, retry later".into()));
    }
    if let Some(dir) = std::path::Path::new(&path).parent() {
        tokio::fs::create_dir_all(dir).await.map_err(|e| Reject::Unavailable(e.to_string()))?;
    }
    tokio::fs::write(&path, &blob).await.map_err(|e| Reject::Unavailable(e.to_string()))?;
    if let Err(e) = crate::s3::store_artifact(state, &path).await {
        tracing::warn!("copying replay segment to S3 failed: {e:#}");
    }
    let ua = crate::ingest::parse_ua(&ctx.user_agent);
    let trigger = match seg.trigger.as_str() {
        "error" | "session" | "manual" => seg.trigger.clone(),
        _ => "session".into(),
    };
    let row = SegmentRow {
        project_id: project.id.clone(),
        replay_id: seg.replay_id.clone(),
        session_id: truncate(&seg.session_id, 128),
        segment: seg.segment,
        start_ts: ch_time(st.start_ms),
        end_ts: ch_time(st.end_ms),
        received_at: ch_time(now_ms()),
        trigger,
        bytes: blob.len() as u32,
        event_count: seg.events.len() as u32,
        has_full_snapshot: st.has_full_snapshot as u8,
        urls: st.urls.clone(),
        clicks: st.clicks,
        rage_clicks: st.rage_clicks,
        dead_clicks: st.dead_clicks,
        error_event_ids: st.error_event_ids.clone(),
        user_id: truncate(&seg.user_id, 200),
        release: truncate(&seg.release, 200),
        environment: truncate(&seg.environment, 64),
        browser: ua.browser,
        os_name: ua.os_name,
        device_type: ua.device_type,
        country: ctx.country.clone(),
        viewport: st.viewport,
        retention_days: (row_retention(project) + TTL_SLACK_DAYS).clamp(1, u16::MAX as i64) as u16,
    };
    state.ch.insert("replay_segments", &[row]).await?;
    Ok(json!({"ok": true, "replay_id": seg.replay_id, "segment": seg.segment, "bytes": blob.len()}))
}

// ---------------------------------------------------------------------------
// Queries
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub struct ListParams {
    pub since: Option<String>,
    pub until: Option<String>,
    pub user_id: Option<String>,
    pub session_id: Option<String>,
    pub issue: Option<String>,
    pub release: Option<String>,
    pub url: Option<String>,
    pub has_errors: Option<bool>,
    pub rage_clicks: Option<bool>,
    pub min_duration_s: Option<i64>,
    pub limit: Option<i64>,
}

const SUMMARY_COLS: &str = "replay_id, any(session_id) AS sid, max(user_id) AS uid, any(release) AS rel, any(environment) AS env, \
    toUnixTimestamp64Milli(min(start_ts)) AS started_ms, toUnixTimestamp64Milli(max(end_ts)) AS ended_ms, uniqExact(segment) AS n_segments, \
    sum(bytes) AS n_bytes, groupUniqArrayArray(urls) AS url_list, sum(clicks) AS n_clicks, sum(rage_clicks) AS n_rage, sum(dead_clicks) AS n_dead, \
    groupUniqArrayArray(error_event_ids) AS err_ids, max(trigger) AS trig, any(browser) AS br, any(os_name) AS os, any(device_type) AS dev, \
    any(country) AS ctry, max(viewport) AS vp, max(has_full_snapshot) AS full_snap";

fn summary_json(r: &Value) -> Value {
    let started = r["started_ms"].as_i64().unwrap_or(0);
    let ended = r["ended_ms"].as_i64().unwrap_or(started);
    let urls: Vec<Value> = r["url_list"].as_array().cloned().unwrap_or_default().into_iter().take(20).collect();
    json!({
        "replay_id": r["replay_id"],
        "session_id": r["sid"],
        "user_id": r["uid"],
        "started_at": iso_time(started),
        "ended_at": iso_time(ended),
        "duration_s": ((ended - started).max(0) as f64 / 100.0).round() / 10.0,
        "segments": r["n_segments"],
        "bytes": r["n_bytes"],
        "urls": urls,
        "clicks": r["n_clicks"],
        "rage_clicks": r["n_rage"],
        "dead_clicks": r["n_dead"],
        "error_count": r["err_ids"].as_array().map(|a| a.len()).unwrap_or(0),
        "trigger": r["trig"],
        "release": r["rel"],
        "environment": r["env"],
        "browser": r["br"],
        "os": r["os"],
        "device_type": r["dev"],
        "country": r["ctry"],
        "viewport": r["vp"],
        "playable": r["full_snap"].as_i64().unwrap_or(0) == 1,
    })
}

pub async fn list(state: &AppState, p: &Principal, project: &str, q: ListParams) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    let now = now_ms();
    let since = parse_time_expr(q.since.as_deref().unwrap_or("7d"), now).ok_or_else(|| ApiError::bad("`since` must look like 24h, 7d or an ISO time"))?;
    let until = match q.until.as_deref() {
        Some(u) => parse_time_expr(u, now).ok_or_else(|| ApiError::bad("`until` must look like 24h, 7d or an ISO time"))?,
        None => now + 60_000,
    };
    let limit = q.limit.unwrap_or(25).clamp(1, 200);
    let mut params = vec![("p", proj.id.clone()), ("since", ch_time(since)), ("until", ch_time(until))];
    let mut wh = vec!["project_id = {p:String}".to_string(), "start_ts >= {since:DateTime64(3)}".into(), "start_ts < {until:DateTime64(3)}".into()];
    if let Some(u) = q.user_id.filter(|s| !s.is_empty()) {
        params.push(("u", u));
        wh.push("replay_id IN (SELECT replay_id FROM replay_segments WHERE project_id = {p:String} AND user_id = {u:String})".into());
    }
    if let Some(s) = q.session_id.filter(|s| !s.is_empty()) {
        params.push(("s", s));
        wh.push("session_id = {s:String}".into());
    }
    if let Some(r) = q.release.filter(|s| !s.is_empty()) {
        params.push(("rel", r));
        wh.push("release = {rel:String}".into());
    }
    if let Some(issue) = q.issue.filter(|s| !s.is_empty()) {
        let row = crate::query::get_issue_row(state, &issue).await?.ok_or_else(|| ApiError::not_found("issue"))?;
        if row["project_id"].as_str() != Some(proj.id.as_str()) {
            return Err(ApiError::not_found("issue"));
        }
        params.push(("i", row["id"].as_str().unwrap_or("").to_string()));
        wh.push(
            "(session_id IN (SELECT DISTINCT session_id FROM errors WHERE project_id = {p:String} AND issue_id = {i:String} AND session_id != '') \
             OR hasAny(error_event_ids, (SELECT groupArray(toString(event_id)) FROM errors WHERE project_id = {p:String} AND issue_id = {i:String})))"
                .into(),
        );
    }
    let mut having = vec!["1".to_string()];
    if let Some(u) = q.url.filter(|s| !s.is_empty()) {
        params.push(("url", u));
        having.push("arrayExists(x -> positionCaseInsensitive(x, {url:String}) > 0, url_list)".into());
    }
    match q.has_errors {
        Some(true) => having.push("length(err_ids) > 0".into()),
        Some(false) => having.push("length(err_ids) = 0".into()),
        None => {}
    }
    if q.rage_clicks == Some(true) {
        having.push("n_rage > 0".into());
    }
    if let Some(d) = q.min_duration_s {
        params.push(("dur", (d.max(0) * 1000).to_string()));
        having.push("ended_ms - started_ms >= {dur:Int64}".into());
    }
    let sql = format!(
        "SELECT {SUMMARY_COLS} FROM replay_segments WHERE {} GROUP BY replay_id HAVING {} ORDER BY started_ms DESC LIMIT {limit}",
        wh.join(" AND "),
        having.join(" AND ")
    );
    let pr: Vec<(&str, String)> = params.iter().map(|(k, v)| (*k, v.clone())).collect();
    let rows = state.ch.query(&sql, &pr).await?;
    Ok(json!({
        "project": proj.slug,
        "replay_enabled": proj.replay_enabled,
        "replays": rows.iter().map(summary_json).collect::<Vec<_>>(),
    }))
}

async fn summary_row(state: &AppState, project_id: &str, replay_id: &str) -> QResult<Value> {
    if !valid_id(replay_id) {
        return Err(ApiError::not_found("replay"));
    }
    let rows = state
        .ch
        .query(
            &format!("SELECT {SUMMARY_COLS} FROM replay_segments WHERE project_id = {{p:String}} AND replay_id = {{r:String}} GROUP BY replay_id"),
            &[("p", project_id.to_string()), ("r", replay_id.to_string())],
        )
        .await?;
    rows.into_iter().next().ok_or_else(|| ApiError::not_found("replay"))
}

async fn segment_numbers(state: &AppState, project_id: &str, replay_id: &str) -> anyhow::Result<Vec<u32>> {
    let rows = state
        .ch
        .query(
            "SELECT DISTINCT segment AS seg FROM replay_segments WHERE project_id = {p:String} AND replay_id = {r:String} ORDER BY seg",
            &[("p", project_id.to_string()), ("r", replay_id.to_string())],
        )
        .await?;
    Ok(rows.iter().filter_map(|r| r["seg"].as_u64().map(|n| n as u32)).collect())
}

/// All events of a replay, oldest first.
pub async fn load_events(state: &AppState, project_id: &str, replay_id: &str) -> QResult<Vec<Value>> {
    let _permit = LOADS.acquire().await.map_err(anyhow::Error::from)?;
    let mut out: Vec<Value> = Vec::new();
    let mut total = 0usize;
    for seg in segment_numbers(state, project_id, replay_id).await? {
        let path = segment_path(state, project_id, replay_id, seg);
        if !crate::s3::ensure_local(state, &path).await {
            continue;
        }
        let Ok(bytes) = tokio::fs::read(&path).await else { continue };
        let Ok(raw) = gunzip_limited(&bytes, MAX_DECOMPRESSED) else { continue };
        total += raw.len();
        if total > MAX_REPLAY_BYTES {
            break;
        }
        if let Ok(Value::Array(evs)) = serde_json::from_slice::<Value>(&raw) {
            out.extend(evs);
        }
    }
    out.sort_by_key(|e| ev_ts(e).unwrap_or(0));
    Ok(out)
}

/// Errors recorded in the replay's session, with their issues' short ids.
async fn replay_errors(state: &AppState, project_id: &str, summary: &Value) -> anyhow::Result<Vec<Value>> {
    let sid = summary["sid"].as_str().unwrap_or("").to_string();
    let ids: Vec<String> = summary["err_ids"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
    if sid.is_empty() && ids.is_empty() {
        return Ok(vec![]);
    }
    let started = summary["started_ms"].as_i64().unwrap_or(0) - 60_000;
    let ended = summary["ended_ms"].as_i64().unwrap_or(0) + 60_000;
    let rows = state
        .ch
        .query(
            "SELECT toString(event_id) AS eid, issue_id, toUnixTimestamp64Milli(timestamp) AS ts_ms, exception_type AS etype, exception_value AS evalue, message AS msg \
             FROM errors WHERE project_id = {p:String} AND ((session_id != '' AND session_id = {s:String}) OR has({ids:Array(String)}, toString(event_id))) \
             AND timestamp BETWEEN {a:DateTime64(3)} AND {b:DateTime64(3)} ORDER BY ts_ms LIMIT 100",
            &[
                ("p", project_id.to_string()),
                ("s", sid),
                ("ids", ch_array(&ids)),
                ("a", ch_time(started)),
                ("b", ch_time(ended)),
            ],
        )
        .await?;
    let mut shorts: HashMap<String, (String, String)> = HashMap::new();
    let mut out = Vec::new();
    for r in rows {
        let issue_id = r["issue_id"].as_str().unwrap_or("").to_string();
        if !shorts.contains_key(&issue_id) {
            let row = sqlx::query("SELECT i.short_id AS n, i.title, p.slug FROM issues i JOIN projects p ON p.id = i.project_id WHERE i.id = $1")
                .bind(&issue_id)
                .fetch_optional(&state.db)
                .await?;
            shorts.insert(issue_id.clone(), row.map(|r| (crate::query::short_id(&r.s("slug"), r.i("n")), r.s("title"))).unwrap_or_default());
        }
        let (short, title) = shorts.get(&issue_id).cloned().unwrap_or_default();
        out.push(json!({
            "event_id": r["eid"], "issue": short, "title": title, "ts_ms": r["ts_ms"],
            "exception_type": r["etype"], "exception_value": r["evalue"], "message": r["msg"],
        }));
    }
    Ok(out)
}

#[derive(Deserialize, Default)]
pub struct GetParams {
    /// Start the action log at this offset in seconds.
    pub from_s: Option<f64>,
    pub limit: Option<i64>,
}

pub async fn get(state: &AppState, p: &Principal, project: &str, replay_id: &str, q: GetParams) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    let row = summary_row(state, &proj.id, replay_id).await?;
    let errors = replay_errors(state, &proj.id, &row).await.unwrap_or_else(|e| {
        tracing::warn!("replay errors lookup failed: {e:#}");
        vec![]
    });
    let events = load_events(state, &proj.id, replay_id).await?;
    let start = events.first().and_then(ev_ts).unwrap_or(0);
    let mut log = action_log(&events);
    annotate_errors(&mut log, &errors, start);
    let total = log.len();
    let from = (q.from_s.unwrap_or(0.0) * 1000.0) as i64;
    let limit = q.limit.unwrap_or(300).clamp(1, 2000) as usize;
    let page: Vec<Value> = log.iter().filter(|e| e.offset_ms >= from).take(limit).map(Entry::to_json).collect();
    let truncated = log.iter().filter(|e| e.offset_ms >= from).count() > page.len();
    let issues: Vec<Value> = errors
        .iter()
        .map(|e| json!({"issue": e["issue"], "title": e["title"], "event_id": e["event_id"], "at": fmt_offset(e["ts_ms"].as_i64().unwrap_or(start) - start), "offset_ms": e["ts_ms"].as_i64().unwrap_or(start) - start}))
        .collect();
    Ok(json!({
        "project": proj.slug,
        "replay": summary_json(&row),
        "issues": issues,
        "action_log": page,
        "action_log_total": total,
        "truncated": truncated,
        "hint": "Masked text shows as ***. Use get_replay_snapshot with at=<offset seconds> to see the page at a moment.",
    }))
}

/// The page at a moment, as compact indented HTML.
pub async fn snapshot(state: &AppState, p: &Principal, project: &str, replay_id: &str, at: Option<&str>, max_chars: Option<i64>) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    let row = summary_row(state, &proj.id, replay_id).await?;
    let events = load_events(state, &proj.id, replay_id).await?;
    let start = events.first().and_then(ev_ts).unwrap_or(0);
    let end = events.last().and_then(ev_ts).unwrap_or(start);
    let at_ms = match at.map(str::trim) {
        None | Some("") | Some("end") => end,
        Some("error") => {
            let errs = replay_errors(state, &proj.id, &row).await.unwrap_or_default();
            let custom = events.iter().find(|e| custom_tag(e) == Some("vaka.error")).and_then(ev_ts);
            errs.first().and_then(|e| e["ts_ms"].as_i64()).or(custom).unwrap_or(end)
        }
        Some(s) => {
            let secs: f64 = s.trim_end_matches('s').parse().map_err(|_| ApiError::bad("`at` is seconds from the start, `error` or `end`"))?;
            start + (secs * 1000.0) as i64
        }
    };
    let mut m = Mirror::default();
    for e in events.iter().take_while(|e| ev_ts(e).unwrap_or(0) <= at_ms) {
        m.apply(e);
    }
    let max = max_chars.unwrap_or(20_000).clamp(1_000, 200_000) as usize;
    let html = m.render(max);
    Ok(json!({
        "project": proj.slug,
        "replay_id": replay_id,
        "at": fmt_offset(at_ms - start),
        "offset_ms": at_ms - start,
        "url": m.href,
        "viewport": if m.viewport.0 > 0 { json!(format!("{}x{}", m.viewport.0, m.viewport.1)) } else { Value::Null },
        "html": html,
        "note": "Indented outline of the DOM; masked text shows as ***, blocked elements as [blocked].",
    }))
}

/// All events, for players. Needs write access: unlike the action log it holds everything
/// the SDK recorded.
pub async fn events_json(state: &AppState, p: &Principal, project: &str, replay_id: &str) -> QResult<Vec<u8>> {
    let proj = project_for(state, p, project).await?;
    if !p.can_write(&proj.id) {
        return Err(ApiError::forbidden());
    }
    summary_row(state, &proj.id, replay_id).await?;
    let events = load_events(state, &proj.id, replay_id).await?;
    Ok(serde_json::to_vec(&events).unwrap_or_default())
}

/// One stored segment, gzipped JSON. Needs write access.
pub async fn segment_raw(state: &AppState, p: &Principal, project: &str, replay_id: &str, segment: u32) -> QResult<Vec<u8>> {
    let proj = project_for(state, p, project).await?;
    if !p.can_write(&proj.id) {
        return Err(ApiError::forbidden());
    }
    if !valid_id(replay_id) {
        return Err(ApiError::not_found("replay"));
    }
    let path = segment_path(state, &proj.id, replay_id, segment);
    if !crate::s3::ensure_local(state, &path).await {
        return Err(ApiError::not_found("segment"));
    }
    tokio::fs::read(&path).await.map_err(|_| ApiError::not_found("segment"))
}

/// The replay of the session an error happened in, with the steps that led to it, for
/// `get_fix_context` and issue pages.
pub async fn for_error(state: &AppState, project_id: &str, session_id: &str, event_id: &str, error_ms: i64) -> Option<Value> {
    if session_id.is_empty() && event_id.is_empty() {
        return None;
    }
    let rows = state
        .ch
        .query(
            &format!(
                "SELECT {SUMMARY_COLS} FROM replay_segments WHERE project_id = {{p:String}} AND \
                 ((session_id != '' AND session_id = {{s:String}}) OR has(error_event_ids, {{e:String}})) GROUP BY replay_id ORDER BY started_ms DESC LIMIT 1"
            ),
            &[("p", project_id.to_string()), ("s", session_id.to_string()), ("e", event_id.to_string())],
        )
        .await
        .ok()?;
    let row = rows.into_iter().next()?;
    let rid = row["replay_id"].as_str()?.to_string();
    let events = load_events(state, project_id, &rid).await.ok()?;
    let start = events.first().and_then(ev_ts).unwrap_or(0);
    // Prefer the SDK's own marker for this error; fall back to the error's timestamp.
    let marker = events
        .iter()
        .find(|e| custom_tag(e) == Some("vaka.error") && e["data"]["payload"]["event_id"].as_str() == Some(event_id))
        .and_then(ev_ts)
        .unwrap_or(error_ms);
    let log = action_log(&events);
    let before: Vec<Value> = log.iter().filter(|e| e.offset_ms <= marker - start + 500 && e.kind != "error").map(Entry::to_json).collect();
    let steps: Vec<Value> = before.iter().rev().take(15).rev().cloned().collect();
    Some(json!({
        "replay_id": rid,
        "error_at": fmt_offset(marker - start),
        "error_offset_ms": marker - start,
        "duration_s": summary_json(&row)["duration_s"],
        "repro_steps": steps,
        "hint": "get_replay for the full action log, get_replay_snapshot with at=\"error\" for the page when it failed.",
    }))
}

/// Short reference for timelines: which replay covers a session.
pub async fn for_session(state: &AppState, project_id: &str, session_id: &str) -> Option<Value> {
    let rows = state
        .ch
        .query(
            "SELECT replay_id, toUnixTimestamp64Milli(min(start_ts)) AS started_ms, toUnixTimestamp64Milli(max(end_ts)) AS ended_ms \
             FROM replay_segments WHERE project_id = {p:String} AND session_id = {s:String} GROUP BY replay_id ORDER BY started_ms LIMIT 5",
            &[("p", project_id.to_string()), ("s", session_id.to_string())],
        )
        .await
        .ok()?;
    let r = rows.first()?;
    let started = r["started_ms"].as_i64().unwrap_or(0);
    Some(json!({"replay_id": r["replay_id"], "started_at": iso_time(started), "duration_s": (r["ended_ms"].as_i64().unwrap_or(started) - started) / 1000}))
}

// ---------------------------------------------------------------------------
// Retention and erasure
// ---------------------------------------------------------------------------

async fn delete_replays(state: &AppState, project_id: &str, ids: &[(String, Vec<u32>)]) -> anyhow::Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    for (rid, segs) in ids {
        if !valid_id(rid) {
            continue;
        }
        for s in segs {
            crate::s3::delete_artifact(state, &segment_path(state, project_id, rid, *s)).await;
        }
        let _ = tokio::fs::remove_dir_all(replay_dir(state, project_id, rid)).await;
    }
    let list: Vec<&str> = ids.iter().map(|(r, _)| r.as_str()).collect();
    state
        .ch
        .execute_with(
            "DELETE FROM replay_segments WHERE project_id = {p:String} AND has({ids:Array(String)}, replay_id)",
            &[("p", project_id.to_string()), ("ids", ch_array(&list))],
        )
        .await
}

fn id_segments(rows: &[Value]) -> Vec<(String, Vec<u32>)> {
    rows.iter()
        .filter_map(|r| {
            let id = r["replay_id"].as_str()?.to_string();
            let segs = r["segs"].as_array().map(|a| a.iter().filter_map(|v| v.as_u64().map(|n| n as u32)).collect()).unwrap_or_default();
            Some((id, segs))
        })
        .collect()
}

pub async fn enforce_retention(state: &AppState, p: &ProjectInfo) -> anyhow::Result<()> {
    loop {
        let rows = state
            .ch
            .query(
                "SELECT replay_id, groupUniqArray(segment) AS segs FROM replay_segments WHERE project_id = {p:String} \
                 GROUP BY replay_id HAVING max(end_ts) < now64(3) - toIntervalDay({d:UInt16}) LIMIT 500",
                &[("p", p.id.clone()), ("d", row_retention(p).to_string())],
            )
            .await?;
        let ids = id_segments(&rows);
        delete_replays(state, &p.id, &ids).await?;
        if ids.len() < 500 {
            return Ok(());
        }
    }
}

/// Delete every replay a user appears in. Returns how many replays were deleted.
pub async fn erase_user(state: &AppState, project_id: &str, user_id: &str) -> anyhow::Result<u64> {
    let rows = state
        .ch
        .query(
            "SELECT replay_id, groupUniqArray(segment) AS segs FROM replay_segments WHERE project_id = {p:String} \
             AND replay_id IN (SELECT replay_id FROM replay_segments WHERE project_id = {p:String} AND user_id = {u:String}) GROUP BY replay_id",
            &[("p", project_id.to_string()), ("u", user_id.to_string())],
        )
        .await?;
    let ids = id_segments(&rows);
    delete_replays(state, project_id, &ids).await?;
    Ok(ids.len() as u64)
}

// ---------------------------------------------------------------------------
// Turning recordings into text
// ---------------------------------------------------------------------------

/// A DOM mirror rebuilt from rrweb full snapshots and mutations.
#[derive(Default)]
pub struct Mirror {
    nodes: HashMap<i64, Node>,
    root: Option<i64>,
    pub href: String,
    pub viewport: (i64, i64),
}

#[derive(Default, Clone)]
struct Node {
    kind: i64,
    tag: String,
    attrs: BTreeMap<String, String>,
    text: String,
    children: Vec<i64>,
    parent: i64,
}

const SKIP_TAGS: &[&str] = &["script", "style", "noscript", "meta", "link", "head", "template", "base"];
const INTERACTIVE: &[&str] = &["button", "a", "input", "select", "textarea", "summary", "label", "option"];
const INTERACTIVE_ROLES: &[&str] = &["button", "link", "menuitem", "tab", "checkbox", "radio", "switch", "option", "combobox", "textbox"];

fn masked(s: &str) -> String {
    static STARS: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| regex::Regex::new(r"\*{2,}").unwrap());
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    STARS.replace_all(&collapsed, "***").to_string()
}

impl Mirror {
    fn add_tree(&mut self, n: &Value, parent: i64) -> Option<i64> {
        let id = n["id"].as_i64()?;
        let mut node = Node { kind: n["type"].as_i64().unwrap_or(-1), parent, ..Default::default() };
        node.tag = n["tagName"].as_str().unwrap_or("").to_lowercase();
        if let Some(a) = n["attributes"].as_object() {
            for (k, v) in a {
                let v = match v {
                    Value::String(s) => s.clone(),
                    Value::Number(x) => x.to_string(),
                    Value::Bool(b) => b.to_string(),
                    _ => continue,
                };
                node.attrs.insert(k.clone(), v);
            }
        }
        node.text = n["textContent"].as_str().unwrap_or("").to_string();
        // Drop a stale subtree with the same id before re-adding.
        self.remove(id);
        self.nodes.insert(id, node);
        let mut kids = Vec::new();
        for c in n["childNodes"].as_array().into_iter().flatten() {
            if let Some(cid) = self.add_tree(c, id) {
                kids.push(cid);
            }
        }
        if let Some(node) = self.nodes.get_mut(&id) {
            node.children = kids;
        }
        Some(id)
    }

    fn remove(&mut self, id: i64) {
        let Some(node) = self.nodes.remove(&id) else { return };
        if let Some(parent) = self.nodes.get_mut(&node.parent) {
            parent.children.retain(|c| *c != id);
        }
        let mut stack = node.children;
        while let Some(c) = stack.pop() {
            if let Some(n) = self.nodes.remove(&c) {
                stack.extend(n.children);
            }
        }
    }

    pub fn apply(&mut self, e: &Value) {
        let d = &e["data"];
        match ev_type(e) {
            2 => {
                self.nodes.clear();
                self.root = self.add_tree(&d["node"], -1);
            }
            4 => {
                if let Some(h) = d["href"].as_str() {
                    self.href = h.to_string();
                }
                if let (Some(w), Some(h)) = (d["width"].as_i64(), d["height"].as_i64()) {
                    self.viewport = (w, h);
                }
            }
            3 => match d["source"].as_i64() {
                Some(0) => self.mutate(d),
                Some(4) => {
                    if let (Some(w), Some(h)) = (d["width"].as_i64(), d["height"].as_i64()) {
                        self.viewport = (w, h);
                    }
                }
                Some(5) => {
                    if let Some(n) = d["id"].as_i64().and_then(|id| self.nodes.get_mut(&id)) {
                        if let Some(t) = d["text"].as_str() {
                            n.attrs.insert("value".into(), t.to_string());
                        }
                        if let Some(c) = d["isChecked"].as_bool() {
                            if c {
                                n.attrs.insert("checked".into(), String::new());
                            } else {
                                n.attrs.remove("checked");
                            }
                        }
                    }
                }
                _ => {}
            },
            5 if d["tag"] == "vaka.breadcrumb" && d["payload"]["category"] == "navigation" => {
                if let Some(to) = d["payload"]["data"]["to"].as_str() {
                    self.href = to.to_string();
                }
            }
            _ => {}
        }
    }

    fn mutate(&mut self, d: &Value) {
        for r in d["removes"].as_array().into_iter().flatten() {
            if let Some(id) = r["id"].as_i64() {
                self.remove(id);
            }
        }
        for a in d["adds"].as_array().into_iter().flatten() {
            let Some(parent) = a["parentId"].as_i64() else { continue };
            if !self.nodes.contains_key(&parent) {
                continue;
            }
            let Some(id) = self.add_tree(&a["node"], parent) else { continue };
            let next = a["nextId"].as_i64();
            if let Some(p) = self.nodes.get_mut(&parent) {
                p.children.retain(|c| *c != id);
                match next.and_then(|n| p.children.iter().position(|c| *c == n)) {
                    Some(i) => p.children.insert(i, id),
                    None => p.children.push(id),
                }
            }
        }
        for t in d["texts"].as_array().into_iter().flatten() {
            if let Some(n) = t["id"].as_i64().and_then(|id| self.nodes.get_mut(&id)) {
                n.text = t["value"].as_str().unwrap_or("").to_string();
            }
        }
        for a in d["attributes"].as_array().into_iter().flatten() {
            let Some(n) = a["id"].as_i64().and_then(|id| self.nodes.get_mut(&id)) else { continue };
            for (k, v) in a["attributes"].as_object().into_iter().flatten() {
                match v {
                    Value::Null => {
                        n.attrs.remove(k);
                    }
                    Value::String(s) => {
                        n.attrs.insert(k.clone(), s.clone());
                    }
                    Value::Number(x) => {
                        n.attrs.insert(k.clone(), x.to_string());
                    }
                    _ => {}
                }
            }
        }
    }

    fn text_of(&self, id: i64, out: &mut String, budget: usize) {
        if out.len() >= budget {
            return;
        }
        let Some(n) = self.nodes.get(&id) else { return };
        if n.kind == 3 {
            out.push_str(&n.text);
            out.push(' ');
            return;
        }
        if SKIP_TAGS.contains(&n.tag.as_str()) {
            return;
        }
        for c in &n.children {
            self.text_of(*c, out, budget);
        }
    }

    fn is_interactive(n: &Node) -> bool {
        INTERACTIVE.contains(&n.tag.as_str()) || n.attrs.get("role").is_some_and(|r| INTERACTIVE_ROLES.contains(&r.as_str()))
    }

    fn selector(n: &Node) -> String {
        let mut s = n.tag.clone();
        if let Some(id) = n.attrs.get("id").filter(|v| !v.is_empty()) {
            s.push('#');
            s.push_str(&truncate(id, 40));
        }
        for c in n.attrs.get("class").map(|c| c.split_whitespace().take(2).collect::<Vec<_>>()).unwrap_or_default() {
            s.push('.');
            s.push_str(&truncate(c, 30));
        }
        if matches!(n.tag.as_str(), "input" | "select" | "textarea") {
            for k in ["name", "type"] {
                if let Some(v) = n.attrs.get(k).filter(|v| !v.is_empty()) {
                    s.push_str(&format!("[{k}={}]", truncate(v, 30)));
                }
            }
        }
        s
    }

    /// "button "Checkout" (button#pay.primary)" for the element at `id` or its nearest
    /// interactive ancestor.
    pub fn describe(&self, id: i64) -> String {
        let mut cur = id;
        if self.nodes.get(&cur).is_some_and(|n| n.kind == 3) {
            cur = self.nodes[&cur].parent;
        }
        let Some(start) = self.nodes.get(&cur) else { return format!("node {id} (not in snapshot)") };
        let mut target = (cur, start);
        let mut walk = cur;
        for _ in 0..6 {
            let Some(n) = self.nodes.get(&walk) else { break };
            if Self::is_interactive(n) {
                target = (walk, n);
                break;
            }
            walk = n.parent;
        }
        let (tid, n) = target;
        let label = n
            .attrs
            .get("aria-label")
            .filter(|v| !v.trim().is_empty())
            .cloned()
            .or_else(|| {
                let mut t = String::new();
                self.text_of(tid, &mut t, 200);
                let t = masked(&t);
                (!t.is_empty()).then_some(t)
            })
            .or_else(|| ["placeholder", "title", "alt", "name"].iter().find_map(|k| n.attrs.get(*k).filter(|v| !v.trim().is_empty()).cloned()));
        let sel = Self::selector(n);
        match label {
            Some(l) => format!("{} \"{}\" ({sel})", n.tag, truncate(&masked(&l), 60)),
            None => sel,
        }
    }

    fn is_checkbox(&self, id: i64) -> bool {
        self.nodes.get(&id).is_some_and(|n| matches!(n.attrs.get("type").map(String::as_str), Some("checkbox") | Some("radio")))
    }

    /// Indented outline of the DOM, at most `max` characters.
    pub fn render(&self, max: usize) -> String {
        let mut out = String::new();
        if let Some(r) = self.root {
            self.render_node(r, 0, &mut out, max);
        }
        if out.len() > max {
            let mut end = max;
            while !out.is_char_boundary(end) {
                end -= 1;
            }
            out.truncate(end);
            out.push_str("\n… (truncated)");
        }
        out
    }

    fn render_node(&self, id: i64, depth: usize, out: &mut String, max: usize) {
        if out.len() > max {
            return;
        }
        let Some(n) = self.nodes.get(&id) else { return };
        let indent = "  ".repeat(depth.min(40));
        match n.kind {
            0 => {
                for c in &n.children {
                    self.render_node(*c, depth, out, max);
                }
            }
            3 => {
                let t = masked(&n.text);
                if !t.is_empty() {
                    out.push_str(&format!("{indent}{}\n", truncate(&t, 300)));
                }
            }
            2 => {
                if SKIP_TAGS.contains(&n.tag.as_str()) {
                    return;
                }
                if n.attrs.contains_key("rr_width") || n.attrs.contains_key("rr_height") {
                    out.push_str(&format!("{indent}<{}> [blocked]\n", n.tag));
                    return;
                }
                let mut attrs = String::new();
                for k in ["id", "class", "role", "aria-label", "href", "name", "type", "placeholder", "alt", "title", "value", "disabled", "checked", "selected", "aria-expanded", "aria-invalid"] {
                    if let Some(v) = n.attrs.get(k) {
                        let v = if k == "class" { v.split_whitespace().take(3).collect::<Vec<_>>().join(" ") } else { masked(v) };
                        if v.is_empty() && !matches!(k, "disabled" | "checked" | "selected") {
                            continue;
                        }
                        if v.is_empty() {
                            attrs.push_str(&format!(" {k}"));
                        } else {
                            attrs.push_str(&format!(" {k}=\"{}\"", truncate(&v, 80)));
                        }
                    }
                }
                if n.tag == "svg" {
                    out.push_str(&format!("{indent}<svg{attrs}/>\n"));
                    return;
                }
                // Inline a lone short text child: <button>Pay</button>
                let texts: Vec<&Node> = n.children.iter().filter_map(|c| self.nodes.get(c)).collect();
                if texts.len() == 1 && texts[0].kind == 3 {
                    let t = masked(&texts[0].text);
                    out.push_str(&format!("{indent}<{}{attrs}>{}\n", n.tag, truncate(&t, 200)));
                    return;
                }
                out.push_str(&format!("{indent}<{}{attrs}>\n", n.tag));
                for c in &n.children {
                    self.render_node(*c, depth + 1, out, max);
                }
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub offset_ms: i64,
    pub kind: &'static str,
    pub text: String,
    node: Option<i64>,
    pub event_id: Option<String>,
}

impl Entry {
    fn to_json(&self) -> Value {
        let mut v = json!({"at": fmt_offset(self.offset_ms), "offset_ms": self.offset_ms, "kind": self.kind, "text": self.text});
        if let Some(e) = &self.event_id {
            v["event_id"] = json!(e);
        }
        v
    }
}

pub fn fmt_offset(ms: i64) -> String {
    let ms = ms.max(0);
    format!("{:02}:{:02}.{}", ms / 60_000, (ms / 1000) % 60, (ms % 1000) / 100)
}

fn breadcrumb_text(p: &Value) -> Option<(&'static str, String)> {
    let cat = p["category"].as_str().unwrap_or("");
    let msg = p["message"].as_str().unwrap_or("");
    let d = &p["data"];
    match cat {
        "navigation" => {
            let to = d["to"].as_str().unwrap_or(msg);
            Some(("navigation", format!("navigate to {}", truncate(to, 200))))
        }
        "http" | "fetch" | "xhr" => {
            let method = d["method"].as_str().unwrap_or("GET");
            let url = d["url"].as_str().unwrap_or(msg);
            let status = match &d["status_code"] {
                Value::Null => match &d["status"] {
                    Value::Null => String::new(),
                    s => format!(" → {}", s.as_i64().map(|n| n.to_string()).unwrap_or_else(|| s.as_str().unwrap_or("").to_string())),
                },
                s => format!(" → {}", s.as_i64().map(|n| n.to_string()).unwrap_or_default()),
            };
            Some(("http", format!("{method} {}{status}", truncate(url, 200))))
        }
        "console" => {
            let level = p["level"].as_str().unwrap_or("log");
            Some(("console", format!("console.{level}: {}", truncate(msg, 300))))
        }
        // Clicks come from the recording itself.
        "ui.click" | "click" => None,
        _ if !msg.is_empty() => Some(("breadcrumb", format!("{cat}: {}", truncate(msg, 300)).trim_start_matches(": ").to_string())),
        _ => None,
    }
}

/// What happened in a recording, as readable steps.
pub fn action_log(events: &[Value]) -> Vec<Entry> {
    let start = events.first().and_then(ev_ts).unwrap_or(0);
    let mut m = Mirror::default();
    let mut out: Vec<Entry> = Vec::new();
    let mut last_href = String::new();
    let mut last_viewport = (0, 0);
    for e in events {
        let t = ev_ts(e).unwrap_or(start) - start;
        let d = &e["data"];
        // Describe clicks before applying, so a click that removes its own button still names it.
        match ev_type(e) {
            3 if d["source"] == 2 => {
                let kind = match d["type"].as_i64() {
                    Some(2) => Some("click"),
                    Some(4) => Some("dblclick"),
                    _ => None,
                };
                if let (Some(kind), Some(id)) = (kind, d["id"].as_i64()) {
                    out.push(Entry { offset_ms: t, kind, text: format!("{kind} {}", m.describe(id)), node: Some(id), event_id: None });
                }
            }
            3 if d["source"] == 5 => {
                if let Some(id) = d["id"].as_i64() {
                    let text = if m.is_checkbox(id) {
                        format!("{} {}", if d["isChecked"].as_bool() == Some(true) { "check" } else { "uncheck" }, m.describe(id))
                    } else {
                        let n = d["text"].as_str().map(|s| s.chars().count()).unwrap_or(0);
                        format!("type into {} ({n} chars)", m.describe(id))
                    };
                    // Keystrokes in one field collapse into one step.
                    if let Some(prev) = out.last_mut().filter(|p| p.kind == "input" && p.node == Some(id) && t - p.offset_ms < 10_000) {
                        prev.text = text;
                    } else {
                        out.push(Entry { offset_ms: t, kind: "input", text, node: Some(id), event_id: None });
                    }
                }
            }
            _ => {}
        }
        m.apply(e);
        match ev_type(e) {
            4 if m.href != last_href => {
                last_href = m.href.clone();
                out.push(Entry { offset_ms: t, kind: "page", text: format!("page {}", truncate(&m.href, 200)), node: None, event_id: None });
            }
            3 if d["source"] == 4 && m.viewport != last_viewport && last_viewport != (0, 0) => {
                last_viewport = m.viewport;
                if let Some(prev) = out.last_mut().filter(|p| p.kind == "resize" && t - p.offset_ms < 2_000) {
                    prev.text = format!("resize to {}x{}", m.viewport.0, m.viewport.1);
                } else {
                    out.push(Entry { offset_ms: t, kind: "resize", text: format!("resize to {}x{}", m.viewport.0, m.viewport.1), node: None, event_id: None });
                }
            }
            5 => {
                let p = &d["payload"];
                match d["tag"].as_str() {
                    Some("vaka.breadcrumb") => {
                        if let Some((kind, text)) = breadcrumb_text(p) {
                            if kind == "navigation" {
                                last_href = m.href.clone();
                            }
                            out.push(Entry { offset_ms: t, kind, text, node: None, event_id: None });
                        }
                    }
                    Some("vaka.error") => {
                        let ty = p["type"].as_str().unwrap_or("Error");
                        let val = p["value"].as_str().unwrap_or("");
                        out.push(Entry {
                            offset_ms: t,
                            kind: "error",
                            text: format!("error {ty}: {}", truncate(val, 300)),
                            node: None,
                            event_id: p["event_id"].as_str().map(String::from),
                        });
                    }
                    Some("vaka.rage_click") => {
                        let n = p["count"].as_i64().unwrap_or(3);
                        let target = p["node_id"].as_i64().map(|id| m.describe(id)).unwrap_or_default();
                        out.push(Entry { offset_ms: t, kind: "rage_click", text: format!("rage click ({n}x) {target}").trim().to_string(), node: p["node_id"].as_i64(), event_id: None });
                    }
                    Some("vaka.dead_click") => {
                        let target = p["node_id"].as_i64().map(|id| m.describe(id)).unwrap_or_default();
                        out.push(Entry { offset_ms: t, kind: "dead_click", text: format!("dead click (nothing happened) {target}").trim().to_string(), node: p["node_id"].as_i64(), event_id: None });
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        if ev_type(e) == 4 {
            last_viewport = m.viewport;
        }
    }
    out
}

/// Add issue short ids to error steps and add errors the SDK did not mark.
fn annotate_errors(log: &mut Vec<Entry>, errors: &[Value], start: i64) {
    let mut seen: HashSet<String> = HashSet::new();
    for e in log.iter_mut().filter(|e| e.kind == "error") {
        if let Some(err) = errors.iter().find(|x| x["event_id"].as_str() == e.event_id.as_deref()) {
            if let Some(short) = err["issue"].as_str().filter(|s| !s.is_empty()) {
                e.text = format!("{} ({short})", e.text);
            }
            seen.insert(err["event_id"].as_str().unwrap_or("").to_string());
        }
    }
    for err in errors {
        let id = err["event_id"].as_str().unwrap_or("");
        if seen.contains(id) {
            continue;
        }
        let t = err["ts_ms"].as_i64().unwrap_or(start) - start;
        let ty = err["exception_type"].as_str().filter(|s| !s.is_empty()).unwrap_or("Error");
        let val = err["exception_value"].as_str().filter(|s| !s.is_empty()).or(err["message"].as_str()).unwrap_or("");
        let short = err["issue"].as_str().filter(|s| !s.is_empty()).map(|s| format!(" ({s})")).unwrap_or_default();
        log.push(Entry { offset_ms: t.max(0), kind: "error", text: format!("error {ty}: {}{short}", truncate(val, 300)), node: None, event_id: Some(id.to_string()) });
    }
    log.sort_by_key(|e| e.offset_ms);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(id: i64, tag: &str, attrs: Value, children: Vec<Value>) -> Value {
        json!({"type": 2, "id": id, "tagName": tag, "attributes": attrs, "childNodes": children})
    }
    fn txt(id: i64, t: &str) -> Value {
        json!({"type": 3, "id": id, "textContent": t})
    }

    fn sample() -> Vec<Value> {
        let doc = json!({"type": 0, "id": 1, "childNodes": [
            el(2, "html", json!({}), vec![
                el(3, "head", json!({}), vec![el(4, "script", json!({}), vec![txt(5, "secret()")])]),
                el(6, "body", json!({}), vec![
                    el(7, "button", json!({"id": "pay", "class": "btn primary big"}), vec![el(8, "span", json!({}), vec![txt(9, "Pay now")])]),
                    el(10, "input", json!({"type": "email", "name": "email"}), vec![]),
                    el(11, "img", json!({"rr_width": "10px", "rr_height": "10px"}), vec![]),
                    el(12, "p", json!({}), vec![txt(13, "Hello *****")]),
                ]),
            ]),
        ]});
        vec![
            json!({"type": 4, "timestamp": 1000, "data": {"href": "https://shop.test/cart", "width": 1280, "height": 800}}),
            json!({"type": 2, "timestamp": 1001, "data": {"node": doc, "initialOffset": {"top": 0, "left": 0}}}),
            json!({"type": 3, "timestamp": 2000, "data": {"source": 5, "id": 10, "text": "*****"}}),
            json!({"type": 3, "timestamp": 2500, "data": {"source": 5, "id": 10, "text": "**********"}}),
            json!({"type": 3, "timestamp": 3000, "data": {"source": 2, "type": 2, "id": 9, "x": 1, "y": 2}}),
            json!({"type": 5, "timestamp": 3100, "data": {"tag": "vaka.breadcrumb", "payload": {"category": "http", "message": "", "data": {"method": "POST", "url": "/api/orders", "status_code": 500}}}}),
            json!({"type": 3, "timestamp": 3150, "data": {"source": 0, "removes": [{"parentId": 6, "id": 7}], "adds": [{"parentId": 6, "nextId": null, "node": el(20, "div", json!({"role": "alert"}), vec![txt(21, "Payment failed")])}], "texts": [], "attributes": []}}),
            json!({"type": 5, "timestamp": 3200, "data": {"tag": "vaka.error", "payload": {"event_id": "e1", "type": "TypeError", "value": "x is undefined"}}}),
            json!({"type": 5, "timestamp": 3300, "data": {"tag": "vaka.rage_click", "payload": {"node_id": 20, "count": 4}}}),
            json!({"type": 5, "timestamp": 3400, "data": {"tag": "vaka.breadcrumb", "payload": {"category": "navigation", "data": {"from": "/cart", "to": "/help"}}}}),
        ]
    }

    #[test]
    fn computes_stats() {
        let s = stats(&sample());
        assert_eq!((s.start_ms, s.end_ms), (1000, 3400));
        assert!(s.has_full_snapshot);
        assert_eq!(s.clicks, 1);
        assert_eq!(s.rage_clicks, 1);
        assert_eq!(s.error_event_ids, vec!["e1".to_string()]);
        assert_eq!(s.urls, vec!["https://shop.test/cart".to_string(), "/help".to_string()]);
        assert_eq!(s.viewport, "1280x800");
    }

    #[test]
    fn builds_action_log() {
        let log = action_log(&sample());
        let texts: Vec<String> = log.iter().map(|e| format!("{} {}", fmt_offset(e.offset_ms), e.text)).collect();
        assert_eq!(
            texts,
            vec![
                "00:00.0 page https://shop.test/cart",
                "00:01.0 type into input \"email\" (input[name=email][type=email]) (10 chars)",
                "00:02.0 click button \"Pay now\" (button#pay.btn.primary)",
                "00:02.1 POST /api/orders → 500",
                "00:02.2 error TypeError: x is undefined",
                "00:02.3 rage click (4x) div \"Payment failed\" (div)",
                "00:02.4 navigate to /help",
            ]
        );
        assert_eq!(log[4].event_id.as_deref(), Some("e1"));
    }

    #[test]
    fn renders_snapshot_with_mutations() {
        let mut m = Mirror::default();
        for e in sample() {
            m.apply(&e);
        }
        let html = m.render(10_000);
        assert!(!html.contains("secret"), "{html}");
        assert!(!html.contains("Pay now"), "removed button still rendered: {html}");
        assert!(html.contains("<div role=\"alert\">Payment failed"), "{html}");
        assert!(html.contains("<img> [blocked]"), "{html}");
        assert!(html.contains("<p>Hello ***"), "{html}");
        assert!(html.contains("value=\"***\""), "{html}");
        assert_eq!(m.href, "/help");
    }

    #[test]
    fn annotates_errors_with_issues() {
        let mut log = action_log(&sample());
        let errors = vec![
            json!({"event_id": "e1", "issue": "WEB-4", "ts_ms": 3200, "exception_type": "TypeError", "exception_value": "x"}),
            json!({"event_id": "e2", "issue": "WEB-5", "ts_ms": 1500, "exception_type": "RangeError", "exception_value": "bad"}),
        ];
        annotate_errors(&mut log, &errors, 1000);
        assert!(log.iter().any(|e| e.text == "error TypeError: x is undefined (WEB-4)"));
        let i = log.iter().position(|e| e.text.starts_with("error RangeError")).unwrap();
        assert_eq!(log[i].offset_ms, 500);
        assert!(log.windows(2).all(|w| w[0].offset_ms <= w[1].offset_ms));
    }

    #[test]
    fn parses_gzip_and_plain_bodies() {
        let body = json!({"replay_id": "abcdefgh-1234", "segment": 0, "events": [{"type": 4, "timestamp": 1, "data": {}}]}).to_string();
        assert_eq!(parse_body(body.as_bytes()).unwrap().replay_id, "abcdefgh-1234");
        assert_eq!(parse_body(&gzip(body.as_bytes())).unwrap().segment, 0);
        assert!(parse_body(b"{").is_err());
        assert!(valid_id("0f9c2a1e-4b3d-4c55-9e7a-1234567890ab"));
        assert!(!valid_id("../../etc"));
        assert!(!valid_id("short"));
    }

    #[test]
    fn array_params_are_escaped() {
        assert_eq!(ch_array(&["a", "b'c", "d\\e"]), r"['a','b\'c','d\\e']");
    }

    #[test]
    fn offsets() {
        assert_eq!(fmt_offset(0), "00:00.0");
        assert_eq!(fmt_offset(75_450), "01:15.4");
        assert_eq!(fmt_offset(-5), "00:00.0");
    }
}
