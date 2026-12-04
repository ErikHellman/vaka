//! Custom application metrics: counters, gauges, distributions and sets.
//!
//! Apps send `metric` items (ingest batch, `/ingest/v1/metrics`, or OTLP metrics). Points are
//! aggregated in memory per series and minute and written to the ClickHouse `metrics` table every
//! few seconds, so a busy counter costs one row per minute per tag combination, not one per call.
//! A series is (name, kind, unit, tags, release, environment). Distributions keep up to
//! [`MAX_SAMPLES`] values per row (reservoir sampled beyond that) for percentiles; count, sum, min
//! and max stay exact. Set members are hashed on arrival and never stored. Tag cardinality is
//! capped per metric and per project so one bad tag (a user id, a URL) can't explode storage.

use crate::auth::{ApiError, Principal};
use crate::query::{project_for, QResult};
use crate::state::{AppState, ProjectInfo};
use crate::timeseries::{fill, parse_interval, SeriesOpts};
use crate::util::{ch_time, iso_time, now_ms, parse_time_expr, parse_timestamp, truncate};
use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

pub const KINDS: &[&str] = &["counter", "gauge", "distribution", "set"];
/// Distribution values kept per stored row (per series and minute and flush).
pub const MAX_SAMPLES: usize = 1000;
pub const MAX_TAGS: usize = 20;
const MAX_VALUES_PER_ITEM: usize = 1000;
const MAX_TRACE_IDS: usize = 5;
/// Rows held in memory before new points are refused (they are flushed every few seconds).
const MAX_BUFFERED_SERIES: usize = 200_000;
/// Tag value standing in for the tags of series over the cardinality cap.
pub const OVERFLOW_TAG: &str = "_overflow";

struct Limits {
    series_per_metric: usize,
    names_per_project: usize,
    flush_secs: u64,
}

fn limits() -> &'static Limits {
    static L: once_cell::sync::Lazy<Limits> = once_cell::sync::Lazy::new(|| {
        let n = |k: &str, d: u64| std::env::var(k).ok().and_then(|v| v.trim().parse().ok()).filter(|v| *v > 0).unwrap_or(d);
        Limits {
            series_per_metric: n("VAKA_METRICS_MAX_SERIES", 1000) as usize,
            names_per_project: n("VAKA_METRICS_MAX_NAMES", 1000) as usize,
            flush_secs: n("VAKA_METRICS_FLUSH_SECS", 10),
        }
    });
    &L
}

// ---------------------------------------------------------------------------
// Ingest
// ---------------------------------------------------------------------------

/// A `metric` ingest item.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct MetricItem {
    pub name: String,
    /// counter | gauge | distribution | set
    #[serde(default, alias = "metric_type")]
    pub kind: Option<String>,
    /// Counter increment (default 1), gauge reading, distribution sample, or set member.
    #[serde(default)]
    pub value: Option<Value>,
    /// Several distribution samples or set members at once.
    #[serde(default)]
    pub values: Vec<Value>,
    /// e.g. millisecond, second, byte, percent, none.
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default)]
    pub tags: BTreeMap<String, Value>,
    #[serde(default)]
    pub timestamp: Option<Value>,
    #[serde(default)]
    pub release: Option<String>,
    #[serde(default)]
    pub environment: Option<String>,
    /// Links the metric to a trace (its errors and spans) for `query_metric` with `include_traces`.
    #[serde(default)]
    pub trace_id: Option<String>,
    /// Pre-aggregated gauge or distribution summary (SDKs that aggregate before sending):
    /// `count`, `sum`, `min`, `max` and `value` as the last reading.
    #[serde(default)]
    pub count: Option<u64>,
    #[serde(default)]
    pub sum: Option<f64>,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SeriesKey {
    project_id: String,
    name: String,
    kind: &'static str,
    unit: String,
    minute: i64,
    tags: BTreeMap<String, String>,
    release: String,
    environment: String,
}

#[derive(Debug, Clone, Default)]
struct Bucket {
    count: u64,
    sum: f64,
    min: f64,
    max: f64,
    last: f64,
    last_at: i64,
    samples: Vec<f64>,
    /// Samples offered to the reservoir (for its replacement probability).
    offered: u64,
    set_hashes: HashSet<u64>,
    trace_ids: Vec<String>,
    retention_days: u16,
}

impl Bucket {
    fn add(&mut self, v: f64, at: i64) {
        if self.count == 0 {
            self.min = v;
            self.max = v;
        } else {
            self.min = self.min.min(v);
            self.max = self.max.max(v);
        }
        self.count += 1;
        self.sum += v;
        if at >= self.last_at {
            self.last = v;
            self.last_at = at;
        }
    }

    fn sample(&mut self, v: f64) {
        self.offered += 1;
        if self.samples.len() < MAX_SAMPLES {
            self.samples.push(v);
        } else {
            let j = rand::Rng::gen_range(&mut rand::thread_rng(), 0..self.offered);
            if (j as usize) < MAX_SAMPLES {
                self.samples[j as usize] = v;
            }
        }
    }
}

#[derive(Default)]
struct Aggregator {
    buckets: HashMap<SeriesKey, Bucket>,
    /// Cardinality windows (reset hourly): tag-set hashes per (project, metric), names per project.
    series_seen: HashMap<(String, String), HashSet<u64>>,
    names_seen: HashMap<String, HashSet<String>>,
    window: i64,
    overflowed: u64,
}

static AGG: once_cell::sync::Lazy<Mutex<Aggregator>> = once_cell::sync::Lazy::new(Default::default);

/// One validated point, ready to aggregate.
#[derive(Debug, Clone)]
pub struct Point {
    key_name: String,
    kind: &'static str,
    unit: String,
    tags: BTreeMap<String, String>,
    release: String,
    environment: String,
    at: i64,
    trace_id: Option<String>,
    data: PointData,
}

#[derive(Debug, Clone)]
enum PointData {
    Values(Vec<f64>),
    Summary { count: u64, sum: f64, min: f64, max: f64, last: f64 },
    Members(Vec<u64>),
}

fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 200 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '/' | ':'))
}

fn valid_tag_key(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '/' | ':'))
}

fn number(v: &Value) -> Option<f64> {
    let f = match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }?;
    f.is_finite().then_some(f)
}

fn member_hash(v: &Value) -> Option<u64> {
    let s = match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => return None,
    };
    let d = <sha2::Sha256 as sha2::Digest>::digest(s.as_bytes());
    Some(u64::from_le_bytes(d[..8].try_into().ok()?))
}

/// Normalize the unit spelling SDKs and OTel use (`ms`, `By`, `%`, `1`).
pub fn normalize_unit(u: &str) -> String {
    let u = u.trim();
    let n = match u {
        "" | "1" | "none" => "none",
        "ns" | "nanoseconds" => "nanosecond",
        "us" | "µs" | "microseconds" => "microsecond",
        "ms" | "milliseconds" => "millisecond",
        "s" | "sec" | "seconds" => "second",
        "min" | "minutes" => "minute",
        "h" | "hours" => "hour",
        "By" | "bytes" => "byte",
        "KiBy" | "kibibytes" => "kibibyte",
        "MiBy" | "mebibytes" => "mebibyte",
        "KB" | "kB" | "kilobytes" => "kilobyte",
        "MB" | "megabytes" => "megabyte",
        "%" | "percentage" => "percent",
        "ratio" => "ratio",
        other => return truncate(other, 32),
    };
    n.to_string()
}

/// Validate a metric item. `now` is used for missing or implausible timestamps.
pub fn point(item: &MetricItem, now: i64) -> Result<Point, String> {
    let name = item.name.trim();
    if !valid_name(name) {
        return Err("metric items need a `name` of 1 to 200 characters: letters, digits and _ . - / :".into());
    }
    let kind: &'static str = match item.kind.as_deref().unwrap_or("").trim() {
        "counter" | "c" | "count" | "sum" => "counter",
        "gauge" | "g" => "gauge",
        "distribution" | "d" | "histogram" | "timing" => "distribution",
        "set" | "s" => "set",
        "" => return Err(format!("metric `{name}` needs a `kind`: {}", KINDS.join(", "))),
        other => return Err(format!("unknown metric kind `{other}`: {}", KINDS.join(", "))),
    };
    if item.values.len() > MAX_VALUES_PER_ITEM {
        return Err(format!("at most {MAX_VALUES_PER_ITEM} `values` per metric item"));
    }
    let raw: Vec<&Value> = item.value.iter().chain(item.values.iter()).collect();
    let data = match kind {
        "set" => {
            let m: Vec<u64> = raw.iter().filter_map(|v| member_hash(v)).collect();
            if m.is_empty() {
                return Err(format!("set metric `{name}` needs a `value` (string or number) or `values`"));
            }
            PointData::Members(m)
        }
        _ => {
            let nums: Vec<f64> = raw.iter().filter_map(|v| number(v)).collect();
            if nums.len() != raw.len() {
                return Err(format!("metric `{name}`: values must be finite numbers"));
            }
            match (kind, item.count) {
                ("counter", _) => PointData::Values(if nums.is_empty() { vec![1.0] } else { nums }),
                (_, Some(c)) if c > 0 && item.sum.is_some() => {
                    let sum = item.sum.filter(|s| s.is_finite()).ok_or_else(|| format!("metric `{name}`: `sum` must be a finite number"))?;
                    let last = nums.last().copied().unwrap_or(sum / c as f64);
                    let min = item.min.filter(|v| v.is_finite()).unwrap_or(last);
                    let max = item.max.filter(|v| v.is_finite()).unwrap_or(last);
                    PointData::Summary { count: c, sum, min, max, last }
                }
                _ if nums.is_empty() => return Err(format!("{kind} metric `{name}` needs a numeric `value` or `values`")),
                _ => PointData::Values(nums),
            }
        }
    };
    Ok(Point { data, ..base(item, name, kind, now)? })
}

/// Everything but the data.
fn base(item: &MetricItem, name: &str, kind: &'static str, now: i64) -> Result<Point, String> {
    if item.tags.len() > MAX_TAGS {
        return Err(format!("metric `{name}`: at most {MAX_TAGS} tags"));
    }
    let mut tags = BTreeMap::new();
    for (k, v) in &item.tags {
        if !valid_tag_key(k) {
            return Err(format!("metric `{name}`: tag key `{}` must be 1 to 64 characters: letters, digits and _ . - / :", truncate(k, 80)));
        }
        let v = match v {
            Value::Null => continue,
            Value::String(s) => s.clone(),
            other => crate::models::value_to_string(other),
        };
        tags.insert(k.clone(), truncate(&v, 200));
    }
    let at = item
        .timestamp
        .as_ref()
        .and_then(parse_timestamp)
        // Late or clock-skewed points land in the current minute instead of being lost or
        // written far outside the project's retention.
        .filter(|t| *t > now - 86_400_000 && *t < now + 3_600_000)
        .unwrap_or(now);
    let trace_id = item
        .trace_id
        .as_deref()
        .map(|t| t.trim().to_ascii_lowercase().replace('-', ""))
        .filter(|t| !t.is_empty() && t.len() <= 64 && t.chars().all(|c| c.is_ascii_hexdigit()));
    Ok(Point {
        key_name: name.to_string(),
        kind,
        unit: normalize_unit(item.unit.as_deref().unwrap_or("")),
        tags,
        release: truncate(item.release.as_deref().unwrap_or(""), 200),
        environment: truncate(item.environment.as_deref().filter(|e| !e.is_empty()).unwrap_or("production"), 64),
        at,
        trace_id,
        data: PointData::Values(vec![]),
    })
}

fn tags_hash(tags: &BTreeMap<String, String>, release: &str, environment: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    tags.hash(&mut h);
    release.hash(&mut h);
    environment.hash(&mut h);
    h.finish()
}

/// Add a validated point to the in-memory aggregator. Scrubs tag values when the project has
/// scrubbing on. Errors when the buffer is full (ClickHouse down for a while).
pub fn record(project: &ProjectInfo, mut p: Point) -> Result<(), String> {
    if project.scrub_enabled && !p.tags.is_empty() {
        let mut v = serde_json::to_value(&p.tags).unwrap_or_default();
        crate::scrub::Scrubber::new(&project.scrub_fields).scrub_value(&mut v);
        if let Ok(t) = serde_json::from_value(v) {
            p.tags = t;
        }
    }
    let lim = limits();
    let mut agg = AGG.lock().unwrap_or_else(|e| e.into_inner());
    let hour = p.at.div_euclid(3_600_000);
    if agg.window != hour {
        agg.window = hour;
        agg.series_seen.clear();
        agg.names_seen.clear();
    }
    if agg.buckets.len() >= MAX_BUFFERED_SERIES {
        return Err("metrics buffer is full, retry later".into());
    }
    let names = agg.names_seen.entry(project.id.clone()).or_default();
    if !names.contains(&p.key_name) {
        if names.len() >= lim.names_per_project {
            return Err(format!(
                "this project already sent {} different metric names this hour (VAKA_METRICS_MAX_NAMES); metric `{}` was dropped",
                lim.names_per_project, p.key_name
            ));
        }
        names.insert(p.key_name.clone());
    }
    let h = tags_hash(&p.tags, &p.release, &p.environment);
    let seen = agg.series_seen.entry((project.id.clone(), p.key_name.clone())).or_default();
    if !seen.contains(&h) {
        if seen.len() >= lim.series_per_metric {
            // Over the cap: keep the value, drop the tags.
            p.tags = BTreeMap::from([(OVERFLOW_TAG.to_string(), "true".to_string())]);
            agg.overflowed += 1;
        } else {
            seen.insert(h);
        }
    }
    let key = SeriesKey {
        project_id: project.id.clone(),
        name: p.key_name,
        kind: p.kind,
        unit: p.unit,
        minute: p.at.div_euclid(60_000) * 60,
        tags: p.tags,
        release: p.release,
        environment: p.environment,
    };
    let b = agg.buckets.entry(key).or_default();
    b.retention_days = project.retention_days.clamp(1, u16::MAX as i64) as u16;
    match p.data {
        PointData::Values(vs) => {
            for v in vs {
                b.add(v, p.at);
                if p.kind == "distribution" {
                    b.sample(v);
                }
            }
        }
        PointData::Summary { count, sum, min, max, last } => {
            if b.count == 0 {
                b.min = min;
                b.max = max;
            } else {
                b.min = b.min.min(min);
                b.max = b.max.max(max);
            }
            b.count += count;
            b.sum += sum;
            if p.at >= b.last_at {
                b.last = last;
                b.last_at = p.at;
            }
        }
        PointData::Members(ms) => {
            for m in ms {
                b.count += 1;
                b.set_hashes.insert(m);
            }
            b.last_at = b.last_at.max(p.at);
        }
    }
    if let Some(t) = p.trace_id {
        if b.trace_ids.len() < MAX_TRACE_IDS && !b.trace_ids.contains(&t) {
            b.trace_ids.push(t);
        }
    }
    Ok(())
}

/// Validate and record a raw ingest item (`{"type": "metric", ...}`).
pub fn accept(project: &ProjectInfo, raw: Value) -> Result<(), String> {
    let item: MetricItem = serde_json::from_value(raw).map_err(|e| format!("invalid metric item: {e}"))?;
    let mut p = point(&item, now_ms())?;
    // Distribution with both samples and an exact summary: summary for count/sum/min/max,
    // samples only for percentiles.
    if p.kind == "distribution" {
        if let PointData::Summary { .. } = p.data {
            let samples: Vec<f64> = item.value.iter().chain(item.values.iter()).filter_map(number).collect();
            record(project, p.clone())?;
            if !samples.is_empty() {
                p.data = PointData::Values(vec![]);
                return record_samples(project, p, samples);
            }
            return Ok(());
        }
    }
    record(project, p)
}

/// Add percentile samples to a distribution series without touching its count and sum.
fn record_samples(project: &ProjectInfo, p: Point, samples: Vec<f64>) -> Result<(), String> {
    let mut agg = AGG.lock().unwrap_or_else(|e| e.into_inner());
    let key = SeriesKey {
        project_id: project.id.clone(),
        name: p.key_name,
        kind: p.kind,
        unit: p.unit,
        minute: p.at.div_euclid(60_000) * 60,
        tags: p.tags,
        release: p.release,
        environment: p.environment,
    };
    // record() ran first, so the series exists unless its tags overflowed; then skip samples.
    if let Some(b) = agg.buckets.get_mut(&key) {
        for v in samples {
            b.sample(v);
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
struct MetricRow {
    project_id: String,
    name: String,
    kind: &'static str,
    unit: String,
    timestamp: String,
    tags: BTreeMap<String, String>,
    release: String,
    environment: String,
    count: u64,
    sum: f64,
    min: f64,
    max: f64,
    last: f64,
    last_at: String,
    #[serde(rename = "values")]
    samples: Vec<f64>,
    set_hashes: Vec<u64>,
    trace_ids: Vec<String>,
    retention_days: u16,
}

fn drain() -> Vec<MetricRow> {
    let buckets = {
        let mut agg = AGG.lock().unwrap_or_else(|e| e.into_inner());
        if agg.overflowed > 0 {
            tracing::warn!(points = agg.overflowed, "metric tag cardinality cap reached; tags replaced with {OVERFLOW_TAG}=true");
            agg.overflowed = 0;
        }
        std::mem::take(&mut agg.buckets)
    };
    buckets
        .into_iter()
        .map(|(k, b)| MetricRow {
            project_id: k.project_id,
            name: k.name,
            kind: k.kind,
            unit: k.unit,
            timestamp: ch_time(k.minute * 1000),
            tags: k.tags,
            release: k.release,
            environment: k.environment,
            count: b.count,
            sum: b.sum,
            min: b.min,
            max: b.max,
            last: b.last,
            last_at: ch_time(b.last_at),
            samples: b.samples,
            set_hashes: b.set_hashes.into_iter().collect(),
            trace_ids: b.trace_ids,
            retention_days: b.retention_days,
        })
        .collect()
}

/// Write everything buffered to ClickHouse (retrying briefly).
pub async fn flush(state: &AppState) {
    let rows = drain();
    if rows.is_empty() {
        return;
    }
    for chunk in rows.chunks(10_000) {
        for attempt in 0..3u64 {
            match state.ch.insert("metrics", chunk).await {
                Ok(()) => break,
                Err(e) if attempt < 2 => {
                    tracing::warn!(attempt, "insert metrics: {e:#}");
                    tokio::time::sleep(Duration::from_millis(500 * (attempt + 1))).await;
                }
                Err(e) => tracing::error!("dropping {} metric rows: {e:#}", chunk.len()),
            }
        }
    }
}

/// Flush the aggregator every `VAKA_METRICS_FLUSH_SECS` (default 10).
pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(limits().flush_secs));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            flush(&state).await;
        }
    });
}

// ---------------------------------------------------------------------------
// Queries
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Deserialize)]
pub struct ListParams {
    #[serde(default)]
    pub project: String,
    pub since: Option<String>,
    pub until: Option<String>,
    /// Substring of the metric name.
    pub query: Option<String>,
    /// One metric: adds its top tag values.
    pub name: Option<String>,
    pub limit: Option<i64>,
}

fn default_aggregate(kind: &str) -> &'static str {
    match kind {
        "counter" => "sum",
        "gauge" => "avg",
        "distribution" => "p95",
        _ => "uniq",
    }
}

fn aggregates_for(kind: &str) -> &'static [&'static str] {
    match kind {
        "counter" => &["sum", "count", "rate", "avg", "min", "max"],
        "gauge" => &["avg", "last", "min", "max", "sum", "count"],
        "distribution" => &["p50", "p75", "p90", "p95", "p99", "avg", "min", "max", "sum", "count", "rate"],
        _ => &["uniq", "count"],
    }
}

fn agg_sql(a: &str) -> &'static str {
    match a {
        "sum" | "rate" => "sum(sum)",
        "count" => "sum(count)",
        "avg" => "sum(sum) / greatest(sum(count), 1)",
        "min" => "min(min)",
        "max" => "max(max)",
        "last" => "argMax(last, last_at)",
        "p50" => "quantileArray(0.5)(values)",
        "p75" => "quantileArray(0.75)(values)",
        "p90" => "quantileArray(0.9)(values)",
        "p95" => "quantileArray(0.95)(values)",
        "p99" => "quantileArray(0.99)(values)",
        _ => "uniqExactArray(set_hashes)",
    }
}

fn window(since: Option<&str>, until: Option<&str>, default_ms: i64) -> (i64, i64) {
    let now = now_ms();
    let since = since.and_then(|s| parse_time_expr(s, now)).unwrap_or(now - default_ms);
    let until = until.and_then(|s| parse_time_expr(s, now)).unwrap_or(now).min(now);
    (since, until.max(since))
}

/// Catalog of metrics with kind, unit, tag keys, series count and volume.
pub async fn list_metrics(state: &AppState, p: &Principal, a: ListParams) -> QResult<Value> {
    let project = project_for(state, p, &a.project).await?;
    let (since, until) = window(a.since.as_deref(), a.until.as_deref(), 7 * 86_400_000);
    let mut conds = vec![
        "project_id = {p:String}".to_string(),
        "timestamp >= toStartOfMinute(fromUnixTimestamp64Milli({since:Int64}))".to_string(),
        "timestamp <= fromUnixTimestamp64Milli({until:Int64})".to_string(),
    ];
    let mut ps: Vec<(&str, String)> = vec![("p", project.id.clone()), ("since", since.to_string()), ("until", until.to_string())];
    if let Some(q) = a.query.as_deref().filter(|q| !q.is_empty()) {
        conds.push("positionCaseInsensitive(name, {q:String}) > 0".into());
        ps.push(("q", q.to_string()));
    }
    if let Some(n) = a.name.as_deref().filter(|q| !q.is_empty()) {
        conds.push("name = {name:String}".into());
        ps.push(("name", n.to_string()));
    }
    ps.push(("lim", a.limit.unwrap_or(100).clamp(1, 1000).to_string()));
    let w = conds.join(" AND ");
    let rows = state
        .ch
        .query(
            &format!(
                "SELECT name, kind, argMax(unit, timestamp) AS unit, sum(count) AS points, \
                 uniqExact(mapKeys(tags), mapValues(tags), release, environment) AS series, \
                 arraySort(groupUniqArrayArray(64)(mapKeys(tags))) AS tag_keys, arraySort(groupUniqArray(20)(environment)) AS environments, \
                 formatDateTime(max(timestamp), '%Y-%m-%dT%H:%i:%SZ') AS last_seen, countIf(length(trace_ids) > 0) > 0 AS has_traces \
                 FROM metrics WHERE {w} GROUP BY name, kind ORDER BY points DESC, name LIMIT {{lim:UInt32}}"
            ),
            &ps,
        )
        .await?;
    let mut metrics: Vec<Value> = rows
        .into_iter()
        .map(|mut r| {
            let kind = r["kind"].as_str().unwrap_or("").to_string();
            r["default_aggregate"] = json!(default_aggregate(&kind));
            r["aggregates"] = json!(aggregates_for(&kind));
            r["has_traces"] = json!(r["has_traces"].as_u64().unwrap_or(0) > 0 || r["has_traces"].as_bool().unwrap_or(false));
            r
        })
        .collect();
    if a.name.as_deref().is_some_and(|n| !n.is_empty()) && !metrics.is_empty() {
        let vals = state
            .ch
            .query(
                &format!(
                    "SELECT kv.1 AS k, kv.2 AS v, sum(count) AS points FROM metrics ARRAY JOIN arrayZip(mapKeys(tags), mapValues(tags)) AS kv \
                     WHERE {w} GROUP BY k, v ORDER BY k, points DESC LIMIT 20 BY k"
                ),
                &ps,
            )
            .await?;
        let mut by: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for r in vals {
            by.entry(r["k"].as_str().unwrap_or("").to_string()).or_default().push(json!({"value": r["v"], "points": r["points"]}));
        }
        for m in metrics.iter_mut() {
            m["tag_values"] = json!(by);
        }
    }
    Ok(json!({
        "project": project.slug,
        "window": {"since": iso_time(since), "until": iso_time(until)},
        "metrics": metrics,
        "hint": "query_metric(name, aggregate, group_by=<tag key>, interval) for values over time",
    }))
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct QueryParams {
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub name: String,
    /// counter | gauge | distribution | set; only needed when one name is used with several kinds.
    pub kind: Option<String>,
    pub aggregate: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub environment: Option<String>,
    pub release: Option<String>,
    /// Exact tag matches.
    #[serde(default)]
    pub tags: BTreeMap<String, String>,
    #[serde(default)]
    pub include_traces: bool,
}

/// Parse `region:eu,plan:pro` (REST form of `tags`).
pub fn parse_tag_filter(s: &str) -> BTreeMap<String, String> {
    s.split(',')
        .filter_map(|kv| kv.split_once(':').or_else(|| kv.split_once('=')))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .filter(|(k, _)| !k.is_empty())
        .collect()
}

fn round(v: &Value) -> Value {
    match v.as_f64() {
        Some(f) if f.is_finite() => {
            if f.fract() == 0.0 && f.abs() < 9e15 {
                json!(f as i64)
            } else {
                json!((f * 1e6).round() / 1e6)
            }
        }
        _ => Value::Null,
    }
}

/// A metric's values over time, optionally split by a tag, with linked traces and issues.
pub async fn query_metric(state: &AppState, p: &Principal, a: QueryParams, opts: SeriesOpts) -> QResult<Value> {
    let project = project_for(state, p, &a.project).await?;
    let name = a.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::bad("`name` is required (see list_metrics)"));
    }
    let (since, until) = window(a.since.as_deref(), a.until.as_deref(), 86_400_000);
    // Which kind (and unit) the name refers to.
    let mut ps: Vec<(String, String)> = vec![("p".into(), project.id.clone()), ("name".into(), name.clone())];
    let kinds = state
        .ch
        .query(
            "SELECT kind, argMax(unit, timestamp) AS unit FROM metrics WHERE project_id = {p:String} AND name = {name:String} GROUP BY kind ORDER BY max(timestamp) DESC",
            &ps.iter().map(|(k, v)| (k.as_str(), v.clone())).collect::<Vec<_>>(),
        )
        .await?;
    let kind = match a.kind.as_deref().filter(|k| !k.is_empty()) {
        Some(k) => kinds
            .iter()
            .find(|r| r["kind"].as_str() == Some(k))
            .ok_or_else(|| ApiError::bad(format!("metric `{name}` has no `{k}` data in this project")))?,
        None if kinds.len() > 1 => {
            let list: Vec<&str> = kinds.iter().filter_map(|r| r["kind"].as_str()).collect();
            return Err(ApiError::bad(format!("metric `{name}` is recorded as {}; pass `kind`", list.join(" and "))));
        }
        None => kinds
            .first()
            .ok_or_else(|| ApiError::bad(format!("no metric named `{name}` in this project; list_metrics shows the names")))?,
    };
    let unit = kind["unit"].as_str().unwrap_or("none").to_string();
    let kind = kind["kind"].as_str().unwrap_or("").to_string();
    let agg = a.aggregate.as_deref().filter(|s| !s.is_empty()).unwrap_or(default_aggregate(&kind)).to_ascii_lowercase();
    if !aggregates_for(&kind).contains(&agg.as_str()) {
        return Err(ApiError::bad(format!("aggregate `{agg}` does not apply to a {kind}; use one of {}", aggregates_for(&kind).join(", "))));
    }
    let b = parse_interval(opts.interval.as_deref(), since, until)?;
    let mut conds = vec![
        "project_id = {p:String}".to_string(),
        "name = {name:String}".to_string(),
        "kind = {kind:String}".to_string(),
        "timestamp >= toStartOfMinute(fromUnixTimestamp64Milli({since:Int64}))".to_string(),
        "timestamp <= fromUnixTimestamp64Milli({until:Int64})".to_string(),
    ];
    ps.push(("kind".into(), kind.clone()));
    ps.push(("since".into(), since.to_string()));
    ps.push(("until".into(), until.to_string()));
    if let Some(e) = a.environment.as_deref().filter(|s| !s.is_empty()) {
        conds.push("environment = {env:String}".into());
        ps.push(("env".into(), e.to_string()));
    }
    if let Some(r) = a.release.as_deref().filter(|s| !s.is_empty()) {
        conds.push("release = {rel:String}".into());
        ps.push(("rel".into(), r.to_string()));
    }
    for (i, (k, v)) in a.tags.iter().enumerate().take(MAX_TAGS) {
        conds.push(format!("tags[{{tk{i}:String}}] = {{tv{i}:String}}"));
        ps.push((format!("tk{i}"), k.clone()));
        ps.push((format!("tv{i}"), v.clone()));
    }
    let group = match opts.group_by.as_deref().map(str::trim).filter(|g| !g.is_empty()) {
        None => None,
        Some("release") => Some("release".to_string()),
        Some("environment") => Some("environment".to_string()),
        Some(g) => {
            let key = g.trim_start_matches("tags.").trim_start_matches("tag:").to_string();
            if !valid_tag_key(&key) {
                return Err(ApiError::bad(format!("group_by `{g}`: use a tag key (see list_metrics tag_keys), release or environment")));
            }
            ps.push(("gk".into(), key));
            Some("tags[{gk:String}]".to_string())
        }
    };
    let w = conds.join(" AND ");
    let expr = agg_sql(&agg);
    let bucket = b.sql("timestamp");
    let params: Vec<(&str, String)> = ps.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    let secs = b.seconds() as f64;
    let window_secs = ((until - since) as f64 / 1000.0).max(1.0);
    let zero = matches!(agg.as_str(), "sum" | "count" | "rate" | "uniq");
    let point = |r: &Value, per: f64| -> Value {
        let v = if agg == "rate" { r["value"].as_f64().map(|f| json!(f / per)).unwrap_or(Value::Null) } else { r["value"].clone() };
        json!({"bucket": r["bucket"], "value": round(&v), "count": r["n"]})
    };
    let empty = json!({"value": if zero { json!(0) } else { Value::Null }, "count": 0});
    let finish = |rows: Vec<Value>| -> Vec<Value> {
        let rows: Vec<Value> = rows.iter().map(|r| point(r, secs)).collect();
        if opts.fill {
            fill(rows, &b, since, until, &empty)
        } else {
            rows
        }
    };
    let rows = state.ch.query(&format!("SELECT {bucket} AS bucket, {expr} AS value, sum(count) AS n FROM metrics WHERE {w} GROUP BY bucket ORDER BY bucket"), &params).await?;
    let total = state.ch.query(&format!("SELECT {expr} AS value, sum(count) AS n FROM metrics WHERE {w}"), &params).await?;
    let total = total.first().map(|r| point(r, window_secs)).unwrap_or(json!({"value": null, "count": 0}));
    let mut out = json!({
        "project": project.slug,
        "metric": {"name": name, "kind": kind, "unit": unit},
        "aggregate": agg,
        "interval": b.name(), "bucket_seconds": b.seconds(),
        "window": {"since": iso_time(since), "until": iso_time(until)},
        "total": {"value": total["value"], "count": total["count"]},
        "series": finish(rows),
    });
    if agg == "rate" {
        out["note"] = json!("rate is per second");
    }
    if matches!(agg.as_str(), "p50" | "p75" | "p90" | "p95" | "p99") {
        out["note"] = json!(format!("percentiles come from up to {MAX_SAMPLES} samples per series and minute"));
    }
    if let Some(g) = &group {
        let mut gp = params.clone();
        let glim = opts.limit.unwrap_or(10).clamp(1, 50).to_string();
        gp.push(("glim", glim));
        let totals = state
            .ch
            .query(&format!("SELECT {g} AS grp, {expr} AS value, sum(count) AS n FROM metrics WHERE {w} GROUP BY grp ORDER BY value DESC, n DESC LIMIT {{glim:UInt32}}"), &gp)
            .await?;
        let rows = state
            .ch
            .query(
                &format!(
                    "SELECT {g} AS grp, {bucket} AS bucket, {expr} AS value, sum(count) AS n FROM metrics WHERE {w} AND {g} IN \
                     (SELECT {g} FROM metrics WHERE {w} GROUP BY {g} ORDER BY {expr} DESC, sum(count) DESC LIMIT {{glim:UInt32}}) GROUP BY grp, bucket ORDER BY bucket"
                ),
                &gp,
            )
            .await?;
        let mut by: HashMap<String, Vec<Value>> = HashMap::new();
        for r in rows {
            by.entry(r["grp"].as_str().unwrap_or("").to_string()).or_default().push(r);
        }
        let groups: Vec<Value> = totals
            .iter()
            .map(|t| {
                let key = t["grp"].as_str().unwrap_or("").to_string();
                let tp = point(t, window_secs);
                json!({"key": key, "total": {"value": tp["value"], "count": tp["count"]}, "series": finish(by.remove(&key).unwrap_or_default())})
            })
            .collect();
        out["group_by"] = json!(opts.group_by.as_deref().unwrap_or(""));
        out["groups"] = json!(groups);
    }
    if a.include_traces {
        out["linked"] = linked(state, &project.id, &w, &params, since, until).await?;
    }
    Ok(out)
}

/// Traces sampled on the metric's rows in the window, with their root transaction and the
/// issues whose errors carry those trace ids.
async fn linked(state: &AppState, project_id: &str, w: &str, params: &[(&str, String)], since: i64, until: i64) -> QResult<Value> {
    let ids = state
        .ch
        .query(&format!("SELECT t AS trace_id, formatDateTime(max(timestamp), '%Y-%m-%dT%H:%i:%SZ') AS minute FROM metrics ARRAY JOIN trace_ids AS t WHERE {w} GROUP BY t ORDER BY max(timestamp) DESC LIMIT 20"), params)
        .await?;
    if ids.is_empty() {
        return Ok(json!({"traces": [], "issues": [], "note": "no trace ids were sent with this metric in the window"}));
    }
    // Trace ids were validated as hex at ingest, so the array literal is safe.
    let list: Vec<String> = ids.iter().filter_map(|r| r["trace_id"].as_str()).filter(|t| t.chars().all(|c| c.is_ascii_hexdigit())).map(|t| format!("'{t}'")).collect();
    let arr = format!("[{}]", list.join(","));
    let ps = vec![("p", project_id.to_string()), ("ids", arr), ("since", (since - 3_600_000).to_string()), ("until", (until + 3_600_000).to_string())];
    let roots = state
        .ch
        .query(
            "SELECT trace_id, argMin(transaction, start) AS transaction, round(max(duration_ms), 1) AS duration_ms, countIf(status = 'error') AS failed_spans \
             FROM spans WHERE project_id = {p:String} AND trace_id IN {ids:Array(String)} AND start >= fromUnixTimestamp64Milli({since:Int64}) \
             AND start <= fromUnixTimestamp64Milli({until:Int64}) AND is_root = 1 GROUP BY trace_id",
            &ps,
        )
        .await?;
    let mut by: HashMap<String, Value> = roots.into_iter().map(|r| (r["trace_id"].as_str().unwrap_or("").to_string(), r)).collect();
    let traces: Vec<Value> = ids
        .iter()
        .map(|r| {
            let id = r["trace_id"].as_str().unwrap_or("").to_string();
            let root = by.remove(&id).unwrap_or(Value::Null);
            json!({"trace_id": id, "minute": r["minute"], "transaction": root["transaction"], "duration_ms": root["duration_ms"]})
        })
        .collect();
    let errs = state
        .ch
        .query(
            "SELECT issue_id, count() AS events, groupUniqArray(5)(trace_id) AS trace_ids FROM errors WHERE project_id = {p:String} AND trace_id IN {ids:Array(String)} \
             AND timestamp >= fromUnixTimestamp64Milli({since:Int64}) AND timestamp <= fromUnixTimestamp64Milli({until:Int64}) GROUP BY issue_id ORDER BY events DESC LIMIT 10",
            &ps,
        )
        .await?;
    let mut issues = Vec::new();
    for e in errs {
        let id = e["issue_id"].as_str().unwrap_or("");
        let row = crate::query::get_issue_row(state, id).await?.unwrap_or(Value::Null);
        issues.push(json!({"issue_id": id, "short_id": row["short_id"], "title": row["title"], "status": row["status"], "events": e["events"], "trace_ids": e["trace_ids"]}));
    }
    Ok(json!({"traces": traces, "issues": issues, "next": "get_trace(trace_id) for a span tree; get_fix_context(short_id) for an issue"}))
}

// ---------------------------------------------------------------------------
// REST
// ---------------------------------------------------------------------------

pub fn api_router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/projects/{p}/metrics", get(rest_list))
        .route("/api/v1/projects/{p}/metrics/query", get(rest_query))
}

async fn rest_list(State(s): State<AppState>, p: Principal, Path(project): Path<String>, Query(mut q): Query<ListParams>) -> QResult<Json<Value>> {
    q.project = project;
    Ok(Json(list_metrics(&s, &p, q).await?))
}

async fn rest_query(State(s): State<AppState>, p: Principal, Path(project): Path<String>, Query(q): Query<BTreeMap<String, String>>) -> QResult<Json<Value>> {
    let g = |k: &str| q.get(k).cloned().filter(|v| !v.is_empty());
    let a = QueryParams {
        project,
        name: g("name").unwrap_or_default(),
        kind: g("kind"),
        aggregate: g("aggregate"),
        since: g("since"),
        until: g("until"),
        environment: g("environment"),
        release: g("release"),
        tags: g("tags").map(|t| parse_tag_filter(&t)).unwrap_or_default(),
        include_traces: crate::timeseries::truthy(q.get("include_traces").map(String::as_str)),
    };
    Ok(Json(query_metric(&s, &p, a, SeriesOpts::from_map(&q)).await?))
}

pub fn openapi_paths() -> Vec<(&'static str, Value)> {
    let q = |n: &str, req: bool| json!({"name": n, "in": "query", "required": req, "schema": {"type": "string"}});
    let p = json!({"name": "p", "in": "path", "required": true, "schema": {"type": "string"}});
    let resp = json!({"200": {"description": "JSON response"}, "4XX": {"description": "{\"error\": \"...\"}"}});
    vec![
        (
            "/api/v1/projects/{p}/metrics",
            json!({"get": {"summary": "Custom metrics catalog: name, kind, unit, tag keys, series, points (name=<metric> adds top tag values)", "parameters": [p, q("since", false), q("until", false), q("query", false), q("name", false), q("limit", false)], "responses": resp}}),
        ),
        (
            "/api/v1/projects/{p}/metrics/query",
            json!({"get": {"summary": "A metric over time: aggregate (sum|count|avg|min|max|last|rate|p50..p99|uniq), interval, fill, group_by a tag key|release|environment, tags=k:v,k2:v2, include_traces", "parameters": [p, q("name", true), q("kind", false), q("aggregate", false), q("since", false), q("until", false), q("interval", false), q("fill", false), q("group_by", false), q("limit", false), q("tags", false), q("environment", false), q("release", false), q("include_traces", false)], "responses": resp}}),
        ),
    ]
}

// ---------------------------------------------------------------------------
// MCP
// ---------------------------------------------------------------------------

pub const MCP_TOOLS: &[&str] = &["list_metrics", "query_metric"];

pub async fn call_tool(state: &AppState, p: &Principal, name: &str, a: &Value) -> QResult<Value> {
    let s = |k: &str| a.get(k).and_then(|v| v.as_str()).filter(|v| !v.is_empty()).map(str::to_string);
    let project = s("project").ok_or_else(|| ApiError::bad("missing required argument `project`"))?;
    match name {
        "list_metrics" => {
            let q = ListParams { project, since: s("since"), until: s("until"), query: s("query"), name: s("name"), limit: a.get("limit").and_then(|v| v.as_i64()) };
            list_metrics(state, p, q).await
        }
        _ => {
            let tags: BTreeMap<String, String> = match a.get("tags") {
                Some(Value::Object(o)) => o.iter().map(|(k, v)| (k.clone(), crate::models::value_to_string(v))).collect(),
                Some(Value::String(t)) => parse_tag_filter(t),
                _ => BTreeMap::new(),
            };
            let q = QueryParams {
                project,
                name: s("name").ok_or_else(|| ApiError::bad("missing required argument `name`"))?,
                kind: s("kind"),
                aggregate: s("aggregate"),
                since: s("since"),
                until: s("until"),
                environment: s("environment"),
                release: s("release"),
                tags,
                include_traces: a.get("include_traces").and_then(|v| v.as_bool()).unwrap_or(false),
            };
            query_metric(state, p, q, SeriesOpts::from_json(a)).await
        }
    }
}

pub fn mcp_tools() -> Vec<Value> {
    let prop = |ty: &str, d: &str| json!({"type": ty, "description": d});
    let tool = |name: &str, title: &str, desc: &str, props: Vec<(&str, Value)>, required: &[&str]| {
        let mut m = Map::new();
        for (k, v) in props {
            m.insert(k.to_string(), v);
        }
        json!({
            "name": name, "title": title, "description": desc,
            "inputSchema": {"type": "object", "properties": m, "required": required},
            "annotations": {"title": title, "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
        })
    };
    vec![
        tool(
            "list_metrics",
            "List custom metrics",
            "Custom application metrics the app sends (counters, gauges, distributions, sets): name, kind, unit, tag keys, number of series, \
points, environments, last seen, default and allowed aggregates. Pass `name` to also get the top values of each tag. Start here, then query_metric.",
            vec![
                ("project", prop("string", "Project slug or id (see list_projects)")),
                ("since", prop("string", "Start: relative (24h, 7d) or RFC 3339 (default 7d)")),
                ("until", prop("string", "End (default now)")),
                ("query", prop("string", "Only names containing this text")),
                ("name", prop("string", "One metric, with its top tag values")),
                ("limit", prop("integer", "Max metrics (default 100)")),
            ],
            &["project"],
        ),
        tool(
            "query_metric",
            "Query a metric",
            "One metric over time: a value per bucket plus a total for the window, optionally split by a tag (top N series). \
Aggregates: counter sum (default), count, rate (per second), avg, min, max; gauge avg (default), last, min, max; distribution p50..p99 \
(p95 default), avg, min, max, sum, count, rate; set uniq (default), count. include_traces=true lists trace ids sent with the metric in \
the window, their root transactions, and issues whose errors share those traces, so a bad minute can be tied to code.",
            vec![
                ("project", prop("string", "Project slug or id (see list_projects)")),
                ("name", prop("string", "Metric name (see list_metrics)")),
                ("aggregate", prop("string", "sum, count, avg, min, max, last, rate, p50, p75, p90, p95, p99 or uniq (default depends on kind)")),
                ("kind", prop("string", "counter, gauge, distribution or set; only when one name has several kinds")),
                ("since", prop("string", "Start: relative (1h, 24h, 7d) or RFC 3339 (default 24h)")),
                ("until", prop("string", "End (default now)")),
                ("interval", prop("string", "minute, hour, day, week, month or a duration like 5m, 15m, 6h (default: hour up to 2 days, else day)")),
                ("fill", prop("boolean", "Return every bucket in the window, with zeros (or null) where nothing was recorded")),
                ("group_by", prop("string", "A tag key, release or environment")),
                ("limit", prop("integer", "Groups to return with group_by (default 10, max 50)")),
                ("tags", json!({"type": "object", "additionalProperties": {"type": "string"}, "description": "Only points with these tag values, e.g. {\"region\": \"eu\"}"})),
                ("environment", prop("string", "Environment")),
                ("release", prop("string", "Release")),
                ("include_traces", prop("boolean", "Add linked traces and issues for the window")),
            ],
            &["project", "name"],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(v: Value) -> MetricItem {
        serde_json::from_value(v).unwrap()
    }

    fn proj(id: &str) -> ProjectInfo {
        ProjectInfo { id: id.into(), slug: id.into(), name: id.into(), platform: "node".into(), retention_days: 30, scrub_enabled: true, scrub_fields: String::new(), replay_enabled: false, replay_retention_days: 30 }
    }

    #[test]
    fn validates_items() {
        let now = 1_800_000_000_000;
        assert!(point(&item(json!({"name": "a b", "kind": "counter"})), now).is_err());
        assert!(point(&item(json!({"name": "x", "kind": "bogus"})), now).is_err());
        assert!(point(&item(json!({"name": "x"})), now).is_err());
        assert!(point(&item(json!({"name": "x", "kind": "gauge"})), now).is_err());
        assert!(point(&item(json!({"name": "x", "kind": "distribution", "value": "NaN"})), now).is_err());
        assert!(point(&item(json!({"name": "x", "kind": "counter", "tags": {"bad key": "v"}})), now).is_err());
        let c = point(&item(json!({"name": "jobs.done", "kind": "c"})), now).unwrap();
        assert!(matches!(c.data, PointData::Values(ref v) if v == &vec![1.0]));
        assert_eq!(c.environment, "production");
        let d = point(&item(json!({"name": "db.query", "kind": "distribution", "values": [1, "2.5", 3], "unit": "ms", "timestamp": 1}), ), now).unwrap();
        assert_eq!(d.unit, "millisecond");
        assert_eq!(d.at, now, "implausible timestamps fall back to now");
        let s = point(&item(json!({"name": "users", "kind": "set", "values": ["a", 1, {"no": 1}]})), now).unwrap();
        assert!(matches!(s.data, PointData::Members(ref m) if m.len() == 2));
        let t = point(&item(json!({"name": "x", "kind": "counter", "trace_id": "ABCDEF01-23"})), now).unwrap();
        assert_eq!(t.trace_id.as_deref(), Some("abcdef0123"));
        let bad = point(&item(json!({"name": "x", "kind": "counter", "trace_id": "'); DROP"})), now).unwrap();
        assert!(bad.trace_id.is_none());
    }

    #[test]
    fn aggregates_per_minute_and_caps_cardinality() {
        std::env::set_var("VAKA_METRICS_MAX_SERIES", "3");
        let p = proj("metrics-test-project");
        let now = now_ms();
        let rec = |v: Value| record(&p, point(&item(v), now).unwrap()).unwrap();
        for i in 0..5 {
            rec(json!({"name": "req", "kind": "counter", "value": 2, "tags": {"route": "/a"}}));
            rec(json!({"name": "lat", "kind": "distribution", "value": i, "tags": {"route": "/a", "email": "bob@example.com"}}));
            rec(json!({"name": "card", "kind": "counter", "tags": {"user": format!("u{i}")}}));
        }
        rec(json!({"name": "mem", "kind": "gauge", "count": 4, "sum": 40, "min": 5, "max": 20, "value": 7}));
        rec(json!({"name": "mem", "kind": "gauge", "value": 30}));
        rec(json!({"name": "uv", "kind": "set", "values": ["a", "b", "a"]}));
        let rows: Vec<MetricRow> = drain().into_iter().filter(|r| r.project_id == p.id).collect();
        let req = rows.iter().find(|r| r.name == "req").unwrap();
        assert_eq!((req.count, req.sum), (5, 10.0));
        let lat = rows.iter().find(|r| r.name == "lat").unwrap();
        assert_eq!((lat.count, lat.min, lat.max, lat.samples.len()), (5, 0.0, 4.0, 5));
        assert_ne!(lat.tags["email"], "bob@example.com", "tag values are scrubbed");
        let card: Vec<&MetricRow> = rows.iter().filter(|r| r.name == "card").collect();
        assert_eq!(card.len(), 4, "3 series under the cap plus one overflow series");
        assert_eq!(card.iter().find(|r| r.tags.contains_key(OVERFLOW_TAG)).unwrap().count, 2);
        let mem = rows.iter().find(|r| r.name == "mem").unwrap();
        assert_eq!((mem.count, mem.sum, mem.min, mem.max, mem.last), (5, 70.0, 5.0, 30.0, 30.0));
        let uv = rows.iter().find(|r| r.name == "uv").unwrap();
        assert_eq!(uv.set_hashes.len(), 2);
    }

    #[test]
    fn reservoir_keeps_exact_summary() {
        let mut b = Bucket::default();
        for i in 0..5000 {
            b.add(i as f64, i);
            b.sample(i as f64);
        }
        assert_eq!(b.samples.len(), MAX_SAMPLES);
        assert_eq!((b.count, b.min, b.max), (5000, 0.0, 4999.0));
    }

    #[test]
    fn tag_filter_parsing() {
        let t = parse_tag_filter("region:eu, plan=pro,bogus");
        assert_eq!(t.len(), 2);
        assert_eq!(t["plan"], "pro");
    }
}
