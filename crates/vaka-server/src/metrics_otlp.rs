//! OTLP metrics (`/ingest/otlp/v1/metrics`) to Vaka metric items.
//!
//! - Monotonic sums become counters; non-monotonic cumulative sums (UpDownCounters) and gauges
//!   become gauges.
//! - Histograms and exponential histograms become distributions: an exact count and sum (and
//!   min/max when sent) plus up to [`MAX_SYNTH_SAMPLES`] representative samples from the bucket
//!   counts, so percentiles are approximate (to bucket resolution).
//! - Cumulative temporality is turned into deltas with the previous point of the same series held
//!   in memory. The first point of a series counts in full only if its start time is recent (the
//!   process just started); otherwise it is the baseline. Prefer delta temporality
//!   (`OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE=delta`), which needs no state.
//! - Summaries are skipped (no way to merge their quantiles).
//! - Attributes become tags (with `service` from `service.name`); the first exemplar's trace id
//!   links the point to a trace.

use crate::otel::{arr, attrs, field, id, int, resource, text};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

const MAX_SYNTH_SAMPLES: u64 = 100;
/// A first cumulative point whose series started within this long counts in full.
const FRESH_START_MS: i64 = 10 * 60_000;
const STATE_TTL_MS: i64 = 2 * 3_600_000;
const MAX_STATE: usize = 200_000;

#[derive(Clone, Debug, Default)]
struct Prev {
    start: i128,
    sum: f64,
    count: u64,
    buckets: Vec<u64>,
    seen: i64,
}

static STATE: once_cell::sync::Lazy<Mutex<HashMap<u64, Prev>>> = once_cell::sync::Lazy::new(Default::default);

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|f: &f64| f.is_finite())
}

fn u64s(v: &Value) -> Vec<u64> {
    v.as_array().map(|a| a.iter().map(|x| int(x).unwrap_or(0).max(0) as u64).collect()).unwrap_or_default()
}

fn clean(s: &str, max: usize) -> String {
    let out: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '/' | ':') { c } else { '_' })
        .take(max)
        .collect();
    out
}

fn series_key(project_id: &str, name: &str, tags: &BTreeMap<String, String>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    project_id.hash(&mut h);
    name.hash(&mut h);
    tags.hash(&mut h);
    h.finish()
}

/// Cumulative to delta. Returns None when the point is only a baseline.
fn delta(key: u64, start: i128, now: i64, at_ms: i64, cur: Prev) -> Option<Prev> {
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if st.len() > MAX_STATE {
        st.retain(|_, p| p.seen > now - STATE_TTL_MS);
    }
    let prev = st.insert(key, Prev { start, seen: now, ..cur.clone() });
    let fresh = || start > 0 && (at_ms - (start / 1_000_000) as i64) < FRESH_START_MS;
    match prev {
        Some(p) if p.start == start && cur.count >= p.count && cur.sum >= p.sum - 1e-9 => Some(Prev {
            sum: cur.sum - p.sum,
            count: cur.count - p.count,
            buckets: cur.buckets.iter().enumerate().map(|(i, c)| c.saturating_sub(p.buckets.get(i).copied().unwrap_or(0))).collect(),
            ..cur
        }),
        // Restarted (new start time or the total went down): everything since the restart is new.
        Some(_) => Some(cur),
        None if fresh() => Some(cur),
        None => None,
    }
}

/// Spread `n` samples over buckets in proportion to their counts.
fn synth(buckets: &[(f64, u64)]) -> Vec<f64> {
    let total: u64 = buckets.iter().map(|b| b.1).sum();
    if total == 0 {
        return vec![];
    }
    let n = total.min(MAX_SYNTH_SAMPLES);
    let mut out = Vec::new();
    let mut acc = 0u64;
    let mut emitted = 0u64;
    for (v, c) in buckets {
        acc += c;
        let target = acc * n / total;
        while emitted < target {
            out.push(*v);
            emitted += 1;
        }
    }
    out
}

struct Ctx<'a> {
    project_id: &'a str,
    now: i64,
}

fn base_item(name: &str, kind: &str, unit: &str, tags: &BTreeMap<String, String>, res: &crate::otel::Resource, p: &Value) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("type".into(), json!("metric"));
    m.insert("name".into(), json!(name));
    m.insert("kind".into(), json!(kind));
    m.insert("unit".into(), json!(unit));
    m.insert("tags".into(), json!(tags));
    if let Some(r) = &res.release {
        m.insert("release".into(), json!(r));
    }
    if let Some(e) = &res.environment {
        m.insert("environment".into(), json!(e));
    }
    if let Some(ms) = crate::otel::nanos_ms(field(p, &["timeUnixNano", "time_unix_nano"])) {
        m.insert("timestamp".into(), json!(ms));
    }
    if let Some(t) = arr(p, &["exemplars"]).map(|e| id(field(e, &["traceId", "trace_id"]))).find(|t| !t.is_empty()) {
        m.insert("trace_id".into(), json!(t));
    }
    m
}

fn tags_of(p: &Value, res: &crate::otel::Resource) -> BTreeMap<String, String> {
    let mut tags: BTreeMap<String, String> = attrs(field(p, &["attributes"]))
        .into_iter()
        .filter_map(|(k, v)| Some((clean(&k, 64), text(Some(&v))?)))
        .filter(|(k, _)| !k.is_empty())
        .take(crate::metrics::MAX_TAGS - 1)
        .collect();
    if !res.service.is_empty() {
        tags.entry("service".into()).or_insert_with(|| res.service.clone());
    }
    tags
}

/// Convert an OTLP metrics request into metric items. Also returns the number of data points
/// skipped (summaries, unsupported shapes).
pub fn metric_items(project_id: &str, req: &Value, now: i64) -> (Vec<Value>, usize) {
    let ctx = Ctx { project_id, now };
    let mut items = Vec::new();
    let mut skipped = 0;
    for rm in arr(req, &["resourceMetrics", "resource_metrics"]) {
        let res = resource(rm);
        for sm in arr(rm, &["scopeMetrics", "scope_metrics"]) {
            for m in arr(sm, &["metrics"]) {
                let name = clean(m["name"].as_str().unwrap_or(""), 200);
                if name.is_empty() {
                    continue;
                }
                let unit = m["unit"].as_str().unwrap_or("");
                // `{request}`-style annotations are dimensionless.
                let unit = if unit.starts_with('{') { "none" } else { unit };
                if let Some(sum) = m.get("sum").filter(|v| !v.is_null()) {
                    let cumulative = int(field(sum, &["aggregationTemporality", "aggregation_temporality"])).unwrap_or(0) == 2
                        || field(sum, &["aggregationTemporality"]).as_str().is_some_and(|s| s.ends_with("CUMULATIVE"));
                    let monotonic = field(sum, &["isMonotonic", "is_monotonic"]).as_bool().unwrap_or(false);
                    for p in arr(sum, &["dataPoints", "data_points"]) {
                        let Some(v) = num(field(p, &["asDouble", "as_double"])).or_else(|| int(field(p, &["asInt", "as_int"])).map(|i| i as f64)) else { continue };
                        let tags = tags_of(p, &res);
                        if monotonic {
                            let v = if cumulative {
                                let key = series_key(ctx.project_id, &name, &tags);
                                let start = int(field(p, &["startTimeUnixNano", "start_time_unix_nano"])).unwrap_or(0);
                                let at = crate::otel::nanos_ms(field(p, &["timeUnixNano"])).unwrap_or(ctx.now);
                                match delta(key, start, ctx.now, at, Prev { sum: v, ..Default::default() }) {
                                    Some(d) => d.sum,
                                    None => continue,
                                }
                            } else {
                                v
                            };
                            if v <= 0.0 {
                                continue;
                            }
                            let mut it = base_item(&name, "counter", unit, &tags, &res, p);
                            it.insert("value".into(), json!(v));
                            items.push(Value::Object(it));
                        } else {
                            let mut it = base_item(&name, if cumulative { "gauge" } else { "counter" }, unit, &tags, &res, p);
                            it.insert("value".into(), json!(v));
                            items.push(Value::Object(it));
                        }
                    }
                } else if let Some(g) = m.get("gauge").filter(|v| !v.is_null()) {
                    for p in arr(g, &["dataPoints", "data_points"]) {
                        let Some(v) = num(field(p, &["asDouble", "as_double"])).or_else(|| int(field(p, &["asInt", "as_int"])).map(|i| i as f64)) else { continue };
                        let mut it = base_item(&name, "gauge", unit, &tags_of(p, &res), &res, p);
                        it.insert("value".into(), json!(v));
                        items.push(Value::Object(it));
                    }
                } else if let Some(h) = m.get("histogram").filter(|v| !v.is_null()) {
                    let cumulative = int(field(h, &["aggregationTemporality", "aggregation_temporality"])).unwrap_or(0) == 2;
                    for p in arr(h, &["dataPoints", "data_points"]) {
                        let bounds: Vec<f64> = field(p, &["explicitBounds", "explicit_bounds"]).as_array().map(|a| a.iter().filter_map(num).collect()).unwrap_or_default();
                        let counts = u64s(field(p, &["bucketCounts", "bucket_counts"]));
                        let cur = Prev { count: int(field(p, &["count"])).unwrap_or(0).max(0) as u64, sum: num(field(p, &["sum"])).unwrap_or(0.0), buckets: counts, ..Default::default() };
                        let (min, max) = if cumulative { (None, None) } else { (num(field(p, &["min"])), num(field(p, &["max"]))) };
                        let tags = tags_of(p, &res);
                        let d = if cumulative {
                            let start = int(field(p, &["startTimeUnixNano", "start_time_unix_nano"])).unwrap_or(0);
                            let at = crate::otel::nanos_ms(field(p, &["timeUnixNano"])).unwrap_or(ctx.now);
                            match delta(series_key(ctx.project_id, &name, &tags), start, ctx.now, at, cur) {
                                Some(d) => d,
                                None => continue,
                            }
                        } else {
                            cur
                        };
                        if d.count == 0 {
                            continue;
                        }
                        // Representative value per bucket: the midpoint, or the known edge (or min/max) for the open ends.
                        let reps: Vec<(f64, u64)> = d
                            .buckets
                            .iter()
                            .enumerate()
                            .map(|(i, c)| {
                                let lo = if i == 0 { None } else { bounds.get(i - 1).copied() };
                                let hi = bounds.get(i).copied();
                                let v = match (lo, hi) {
                                    (Some(l), Some(h)) => (l + h) / 2.0,
                                    (None, Some(h)) => min.unwrap_or(h).min(h),
                                    (Some(l), None) => max.unwrap_or(l).max(l),
                                    (None, None) => d.sum / d.count as f64,
                                };
                                (v, *c)
                            })
                            .collect();
                        items.push(distribution(&name, unit, &tags, &res, p, &d, min, max, synth(&reps)));
                    }
                } else if let Some(h) = m.get("exponentialHistogram").or_else(|| m.get("exponential_histogram")).filter(|v| !v.is_null()) {
                    let cumulative = int(field(h, &["aggregationTemporality", "aggregation_temporality"])).unwrap_or(0) == 2;
                    for p in arr(h, &["dataPoints", "data_points"]) {
                        let scale = int(field(p, &["scale"])).unwrap_or(0) as i32;
                        let base = 2f64.powf(2f64.powi(-scale));
                        let pos = field(p, &["positive"]);
                        let neg = field(p, &["negative"]);
                        let (po, pc) = (int(field(pos, &["offset"])).unwrap_or(0) as i32, u64s(field(pos, &["bucketCounts", "bucket_counts"])));
                        let (no, nc) = (int(field(neg, &["offset"])).unwrap_or(0) as i32, u64s(field(neg, &["bucketCounts", "bucket_counts"])));
                        let zero = int(field(p, &["zeroCount", "zero_count"])).unwrap_or(0).max(0) as u64;
                        // Flatten to one bucket list (negative, zero, positive) so deltas line up.
                        let mut reps: Vec<f64> = nc.iter().enumerate().map(|(i, _)| -base.powf(no as f64 + i as f64 + 0.5)).collect();
                        reps.push(0.0);
                        reps.extend(pc.iter().enumerate().map(|(i, _)| base.powf(po as f64 + i as f64 + 0.5)));
                        let mut counts = nc.clone();
                        counts.push(zero);
                        counts.extend(pc.iter());
                        let cur = Prev { count: int(field(p, &["count"])).unwrap_or(0).max(0) as u64, sum: num(field(p, &["sum"])).unwrap_or(0.0), buckets: counts, ..Default::default() };
                        let (min, max) = if cumulative { (None, None) } else { (num(field(p, &["min"])), num(field(p, &["max"]))) };
                        let tags = tags_of(p, &res);
                        let d = if cumulative {
                            let start = int(field(p, &["startTimeUnixNano", "start_time_unix_nano"])).unwrap_or(0);
                            let at = crate::otel::nanos_ms(field(p, &["timeUnixNano"])).unwrap_or(ctx.now);
                            // Bucket layout depends on offset and scale; include them in the series key.
                            let mut kt = tags.clone();
                            kt.insert("\u{0}layout".into(), format!("{scale}/{po}/{no}"));
                            match delta(series_key(ctx.project_id, &name, &kt), start, ctx.now, at, cur) {
                                Some(d) => d,
                                None => continue,
                            }
                        } else {
                            cur
                        };
                        if d.count == 0 {
                            continue;
                        }
                        let pairs: Vec<(f64, u64)> = reps.into_iter().zip(d.buckets.iter().copied()).collect();
                        items.push(distribution(&name, unit, &tags, &res, p, &d, min, max, synth(&pairs)));
                    }
                } else {
                    skipped += m.get("summary").map(|s| arr(s, &["dataPoints", "data_points"]).count()).unwrap_or(1);
                }
            }
        }
    }
    (items, skipped)
}

#[allow(clippy::too_many_arguments)]
fn distribution(name: &str, unit: &str, tags: &BTreeMap<String, String>, res: &crate::otel::Resource, p: &Value, d: &Prev, min: Option<f64>, max: Option<f64>, samples: Vec<f64>) -> Value {
    let mut it = base_item(name, "distribution", unit, tags, res, p);
    let lo = min.or_else(|| samples.iter().copied().reduce(f64::min));
    let hi = max.or_else(|| samples.iter().copied().reduce(f64::max));
    it.insert("count".into(), json!(d.count));
    it.insert("sum".into(), json!(d.sum));
    if let Some(v) = lo {
        it.insert("min".into(), json!(v));
    }
    if let Some(v) = hi {
        it.insert("max".into(), json!(v));
    }
    it.insert("values".into(), json!(samples));
    Value::Object(it)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(metrics: Value) -> Value {
        json!({"resourceMetrics": [{"resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "api"}}, {"key": "service.version", "value": {"stringValue": "1.2"}}]},
            "scopeMetrics": [{"metrics": metrics}]}]})
    }

    #[test]
    fn converts_sums_gauges_and_histograms() {
        let now = 1_800_000_000_000i64;
        let ns = |ms: i64| (ms as i128 * 1_000_000).to_string();
        let r = req(json!([
            {"name": "jobs.done", "unit": "{job}", "sum": {"aggregationTemporality": 1, "isMonotonic": true, "dataPoints": [{"asInt": "4", "timeUnixNano": ns(now), "attributes": [{"key": "queue", "value": {"stringValue": "mail"}}]}]}},
            {"name": "mem.used", "unit": "By", "gauge": {"dataPoints": [{"asDouble": 512.0, "timeUnixNano": ns(now)}]}},
            {"name": "http.server.request.duration", "unit": "s", "histogram": {"aggregationTemporality": 1, "dataPoints": [
                {"count": "10", "sum": 3.0, "min": 0.01, "max": 2.0, "bucketCounts": ["5", "4", "1"], "explicitBounds": [0.1, 1.0], "timeUnixNano": ns(now),
                 "exemplars": [{"traceId": "4bf92f3577b34da6a3ce929d0e0e4736", "asDouble": 2.0}]}]}},
            {"name": "legacy", "summary": {"dataPoints": [{"count": 1}]}}
        ]));
        let (items, skipped) = metric_items("p1", &r, now);
        assert_eq!(skipped, 1);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0]["kind"], "counter");
        assert_eq!(items[0]["value"], 4.0);
        assert_eq!(items[0]["unit"], "none");
        assert_eq!(items[0]["tags"]["queue"], "mail");
        assert_eq!(items[0]["tags"]["service"], "api");
        assert_eq!(items[0]["release"], "1.2");
        assert_eq!(items[1]["kind"], "gauge");
        let h = &items[2];
        assert_eq!((h["kind"].as_str(), h["count"].as_u64(), h["min"].as_f64()), (Some("distribution"), Some(10), Some(0.01)));
        assert_eq!(h["values"].as_array().unwrap().len(), 10);
        assert_eq!(h["trace_id"], "4bf92f3577b34da6a3ce929d0e0e4736");
        // Every converted item passes ingest validation.
        for it in &items {
            let m: crate::metrics::MetricItem = serde_json::from_value(it.clone()).unwrap();
            crate::metrics::point(&m, now).unwrap();
        }
    }

    #[test]
    fn cumulative_sums_become_deltas() {
        let now = 1_800_000_000_000i64;
        let ns = |ms: i64| (ms as i128 * 1_000_000).to_string();
        let point = |v: i64, start_ms: i64| {
            req(json!([{"name": "cum.requests", "sum": {"aggregationTemporality": 2, "isMonotonic": true, "dataPoints": [{"asInt": v.to_string(), "startTimeUnixNano": ns(start_ms), "timeUnixNano": ns(now)}]}}]))
        };
        // Old process: first point is only a baseline.
        assert!(metric_items("p-cum", &point(100, now - 86_400_000), now).0.is_empty());
        assert_eq!(metric_items("p-cum", &point(130, now - 86_400_000), now).0[0]["value"], 30.0);
        // Unchanged: nothing to record.
        assert!(metric_items("p-cum", &point(130, now - 86_400_000), now).0.is_empty());
        // Restart: new start time, counts in full.
        assert_eq!(metric_items("p-cum", &point(7, now - 1000), now).0[0]["value"], 7.0);
        // Fresh series in another project counts in full.
        assert_eq!(metric_items("p-new", &point(5, now - 1000), now).0[0]["value"], 5.0);
    }

    #[test]
    fn exponential_histogram_samples() {
        let now = 1_800_000_000_000i64;
        let r = req(json!([{"name": "lat", "exponentialHistogram": {"aggregationTemporality": 1, "dataPoints": [
            {"count": 4, "sum": 10.0, "scale": 0, "zeroCount": 0, "positive": {"offset": 1, "bucketCounts": [2, 2]}, "min": 2.1, "max": 7.5}]}}]));
        let (items, _) = metric_items("p-exp", &r, now);
        let v: Vec<f64> = items[0]["values"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
        // Buckets (2,4] and (4,8] at scale 0: representatives 2^1.5 and 2^2.5.
        assert_eq!(v.len(), 4);
        assert!((v[0] - 2f64.powf(1.5)).abs() < 1e-9 && (v[3] - 2f64.powf(2.5)).abs() < 1e-9);
    }
}
