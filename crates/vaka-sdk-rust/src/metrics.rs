//! Custom metrics: counters, gauges, distributions and sets.
//!
//! Values are aggregated in memory, one series per (kind, name, unit, tags), and sent as
//! `metric` items every [`Config::metrics_flush_interval`](crate::Config) (default 10 s), on
//! [`flush`](crate::flush) and when the [`Guard`](crate::Guard) is dropped. Counters add up, gauges
//! keep count/sum/min/max/last, distributions keep count/sum/min/max plus up to 1000 samples
//! (reservoir sampling beyond that) for percentiles, and sets keep up to 1000 unique members.
//! See `docs/metrics.md` for the wire format.
//!
//! ```no_run
//! use vaka_sdk::metrics;
//!
//! metrics::count("checkout.completed", 1.0, &[("region", "eu")]);
//! metrics::gauge("queue.depth", 42.0, None, &[]);
//! metrics::distribution("db.query", 12.5, Some("millisecond"), &[("table", "orders")]);
//! metrics::set("active.accounts", "acct-42", &[]);
//! let rows = metrics::timing("report.build", &[], || 7);
//! ```
//!
//! Keep tag values low-cardinality: no user ids or raw URLs. Before [`init`](crate::init) (or with
//! the SDK disabled) every call is a no-op.

use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Instant;

pub(crate) const MAX_SAMPLES: usize = 1000;
pub(crate) const MAX_KEYS: usize = 2000;
const MAX_TAGS: usize = 20;
const MAX_TAG_VALUE: usize = 200;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Kind {
    Counter,
    Gauge,
    Distribution,
    Set,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Counter => "counter",
            Kind::Gauge => "gauge",
            Kind::Distribution => "distribution",
            Kind::Set => "set",
        }
    }
}

type Key = (Kind, String, Option<String>, BTreeMap<String, String>);

struct Entry {
    count: u64,
    sum: f64,
    min: f64,
    max: f64,
    last: f64,
    values: Vec<f64>,
    offered: u64,
    members: BTreeSet<String>,
}

/// In-memory buffer of metric series between sends.
#[derive(Default)]
pub(crate) struct Aggregator {
    entries: HashMap<Key, Entry>,
    order: Vec<Key>,
    warned: bool,
}

pub(crate) enum Sample<'a> {
    Num(f64),
    Member(&'a str),
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 200 && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'/' | b':'))
}

fn norm_tags(tags: &[(&str, &str)]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (k, v) in tags {
        out.insert(k.to_string(), v.chars().take(MAX_TAG_VALUE).collect::<String>());
    }
    // Keep the first 20 keys in sorted order.
    while out.len() > MAX_TAGS {
        out.pop_last();
    }
    out
}

fn random_below(n: u64) -> u64 {
    (uuid::Uuid::new_v4().as_u128() % n as u128) as u64
}

impl Aggregator {
    /// Add one sample. Returns a message to log the first time something is dropped.
    pub(crate) fn add(&mut self, kind: Kind, name: &str, value: Sample<'_>, unit: Option<&str>, tags: &[(&str, &str)]) -> Option<String> {
        if !valid_name(name) {
            return self.warn(format!("metric name {name:?} is invalid (1-200 of letters, digits, _ . - / :); dropped"));
        }
        let n = match value {
            Sample::Num(n) => {
                if !n.is_finite() {
                    return None;
                }
                n
            }
            Sample::Member(_) => 0.0,
        };
        let key: Key = (kind, name.to_string(), unit.filter(|u| !u.is_empty()).map(str::to_string), norm_tags(tags));
        if !self.entries.contains_key(&key) {
            if self.entries.len() >= MAX_KEYS {
                return self.warn(format!("more than {MAX_KEYS} metric series buffered; dropping new ones until the next flush"));
            }
            self.order.push(key.clone());
            self.entries.insert(
                key.clone(),
                Entry { count: 0, sum: 0.0, min: f64::INFINITY, max: f64::NEG_INFINITY, last: 0.0, values: Vec::new(), offered: 0, members: BTreeSet::new() },
            );
        }
        let e = self.entries.get_mut(&key).expect("inserted above");
        e.count += 1;
        if let Sample::Member(m) = value {
            if e.members.len() < MAX_SAMPLES {
                e.members.insert(m.to_string());
            }
            return None;
        }
        e.sum += n;
        e.min = e.min.min(n);
        e.max = e.max.max(n);
        e.last = n;
        if kind == Kind::Distribution {
            e.offered += 1;
            if e.values.len() < MAX_SAMPLES {
                e.values.push(n);
            } else {
                let j = random_below(e.offered) as usize;
                if j < MAX_SAMPLES {
                    e.values[j] = n;
                }
            }
        }
        None
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Take everything buffered as ingest items, each with `common` (release, environment) merged in.
    pub(crate) fn drain(&mut self, common: &Map<String, Value>, timestamp: i64) -> Vec<Value> {
        let mut out = Vec::with_capacity(self.order.len());
        for key in self.order.drain(..) {
            let Some(e) = self.entries.remove(&key) else { continue };
            let (kind, name, unit, tags) = key;
            let mut m = common.clone();
            m.insert("type".into(), json!("metric"));
            m.insert("name".into(), json!(name));
            m.insert("kind".into(), json!(kind.as_str()));
            m.insert("timestamp".into(), json!(timestamp));
            if let Some(u) = unit {
                m.insert("unit".into(), json!(u));
            }
            if !tags.is_empty() {
                m.insert("tags".into(), json!(tags));
            }
            match kind {
                Kind::Counter => {
                    m.insert("value".into(), json!(e.sum));
                }
                Kind::Gauge => {
                    m.insert("value".into(), json!(e.last));
                    m.insert("count".into(), json!(e.count));
                    m.insert("sum".into(), json!(e.sum));
                    m.insert("min".into(), json!(e.min));
                    m.insert("max".into(), json!(e.max));
                }
                Kind::Distribution => {
                    m.insert("values".into(), json!(e.values));
                    m.insert("count".into(), json!(e.count));
                    m.insert("sum".into(), json!(e.sum));
                    m.insert("min".into(), json!(e.min));
                    m.insert("max".into(), json!(e.max));
                }
                Kind::Set => {
                    m.insert("values".into(), json!(e.members.into_iter().collect::<Vec<_>>()));
                }
            }
            out.push(Value::Object(m));
        }
        self.entries.clear();
        out
    }

    fn warn(&mut self, msg: String) -> Option<String> {
        if self.warned {
            return None;
        }
        self.warned = true;
        Some(msg)
    }
}

/// Add `value` to a counter, e.g. `count("checkout.completed", 1.0, &[("region", "eu")])`.
pub fn count(name: &str, value: f64, tags: &[(&str, &str)]) {
    crate::record_metric(Kind::Counter, name, Sample::Num(value), None, tags);
}

/// Record the current value of something (queue depth, memory, open connections). `unit` is e.g.
/// `Some("byte")`.
pub fn gauge(name: &str, value: f64, unit: Option<&str>, tags: &[(&str, &str)]) {
    crate::record_metric(Kind::Gauge, name, Sample::Num(value), unit, tags);
}

/// Record one sample of a distribution (latency, size); percentiles are computed server-side.
/// `unit` is e.g. `Some("millisecond")`.
pub fn distribution(name: &str, value: f64, unit: Option<&str>, tags: &[(&str, &str)]) {
    crate::record_metric(Kind::Distribution, name, Sample::Num(value), unit, tags);
}

/// Count unique members (account ids, tenants). Members are hashed by Vaka, never stored.
pub fn set(name: &str, member: impl ToString, tags: &[(&str, &str)]) {
    let member = member.to_string();
    crate::record_metric(Kind::Set, name, Sample::Member(&member), None, tags);
}

/// Run `f` and record how long it took, in milliseconds, as a distribution with unit
/// `millisecond`. Returns what `f` returns. The duration is also recorded if `f` panics.
pub fn timing<T>(name: &str, tags: &[(&str, &str)], f: impl FnOnce() -> T) -> T {
    struct Timer<'a> {
        name: &'a str,
        tags: &'a [(&'a str, &'a str)],
        start: Instant,
    }
    impl Drop for Timer<'_> {
        fn drop(&mut self) {
            distribution(self.name, self.start.elapsed().as_secs_f64() * 1000.0, Some("millisecond"), self.tags);
        }
    }
    let _t = Timer { name, tags, start: Instant::now() };
    f()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregates_per_series() {
        let mut a = Aggregator::default();
        a.add(Kind::Counter, "c", Sample::Num(1.0), None, &[("r", "eu")]);
        a.add(Kind::Counter, "c", Sample::Num(2.0), None, &[("r", "eu")]);
        a.add(Kind::Counter, "c", Sample::Num(1.0), None, &[("r", "us")]);
        assert!(a.add(Kind::Counter, "bad name!", Sample::Num(1.0), None, &[]).is_some());
        assert!(a.add(Kind::Counter, "bad name!", Sample::Num(1.0), None, &[]).is_none(), "warns once");
        a.add(Kind::Gauge, "g", Sample::Num(f64::NAN), None, &[]);
        let items = a.drain(&Map::new(), 1);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["value"], 3.0);
        assert_eq!(items[0]["tags"]["r"], "eu");
        assert_eq!(items[1]["value"], 1.0);
        assert!(a.is_empty());
    }

    #[test]
    fn caps_series_and_samples() {
        let mut a = Aggregator::default();
        for i in 0..MAX_KEYS + 5 {
            a.add(Kind::Counter, &format!("c{i}"), Sample::Num(1.0), None, &[]);
        }
        for i in 0..MAX_SAMPLES + 500 {
            a.add(Kind::Counter, "c0", Sample::Num(i as f64), None, &[]);
        }
        assert_eq!(a.entries.len(), MAX_KEYS);
        let mut b = Aggregator::default();
        for i in 0..MAX_SAMPLES + 500 {
            b.add(Kind::Distribution, "d", Sample::Num(i as f64), None, &[]);
            b.add(Kind::Set, "s", Sample::Member(&i.to_string()), None, &[]);
        }
        let items = b.drain(&Map::new(), 1);
        assert_eq!(items[0]["values"].as_array().unwrap().len(), MAX_SAMPLES);
        assert_eq!(items[0]["count"], (MAX_SAMPLES + 500) as u64);
        assert_eq!(items[1]["values"].as_array().unwrap().len(), MAX_SAMPLES);
    }

    #[test]
    fn tags_are_capped() {
        let many: Vec<(String, String)> = (0..25).map(|i| (format!("k{i:02}"), "x".repeat(300))).collect();
        let refs: Vec<(&str, &str)> = many.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let t = norm_tags(&refs);
        assert_eq!(t.len(), MAX_TAGS);
        assert_eq!(t["k00"].len(), MAX_TAG_VALUE);
        assert!(!t.contains_key("k24"));
    }
}
