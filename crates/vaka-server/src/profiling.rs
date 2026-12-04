//! Profiling: sampled stacks from SDK profilers (or any pprof producer), symbolicated and
//! stored per distinct stack in ClickHouse `profile_samples`, then queried as hot functions.
//!
//! Wire format (`type: "profile"` item, `POST /ingest/v1/profiles`), a compact pprof-like form:
//! frames are listed once, stacks are lists of frame indices (leaf first), and samples point at
//! a stack. `POST /ingest/v1/profiles/pprof` takes a pprof protobuf (gzipped or not) as written
//! by Go's `runtime/pprof`, `pprof-rs` and others, with metadata in query parameters.

use crate::auth::{ApiError, Principal};
use crate::models::{DebugImage, ExceptionData, Frame};
use crate::query::{project_for, QResult};
use crate::state::{AppState, ProjectInfo};
use crate::util::{ch_time, iso_time, now_ms, parse_time_expr, parse_timestamp, sha256_hex, truncate};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;
use tokio::sync::mpsc;

pub const MAX_FRAMES: usize = 50_000;
pub const MAX_STACKS: usize = 50_000;
pub const MAX_SAMPLES: usize = 200_000;
pub const MAX_DEPTH: usize = 128;
/// Largest pprof profile after gunzip (a gzip bomb must not decode into gigabytes).
pub const MAX_PPROF_BYTES: usize = 64 * 1024 * 1024;
/// Distinct (stack, thread, transaction) rows kept per profile; the lightest are dropped.
const MAX_ROWS_PER_PROFILE: usize = 5_000;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ProfileItem {
    #[serde(default)]
    pub profile_id: Option<String>,
    /// When sampling started (`elapsed_ms` of samples counts from here).
    #[serde(default, alias = "start_timestamp")]
    pub timestamp: Option<Value>,
    #[serde(default)]
    #[allow(dead_code)]
    pub duration_ms: Option<f64>,
    /// Sampling interval: the weight of a sample without `weight_ms` (default 10 ms).
    #[serde(default)]
    pub interval_ms: Option<f64>,
    #[serde(default)]
    pub trace_id: Option<String>,
    #[serde(default)]
    pub span_id: Option<String>,
    /// Transaction the whole profile belongs to (samples can override it).
    #[serde(default)]
    pub transaction: Option<String>,
    #[serde(default)]
    pub release: Option<String>,
    #[serde(default)]
    pub environment: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub service: Option<String>,
    #[serde(default)]
    pub frames: Vec<Frame>,
    /// Frame indices, leaf (innermost, where the CPU was) first.
    #[serde(default)]
    pub stacks: Vec<Vec<usize>>,
    #[serde(default)]
    pub samples: Vec<Sample>,
    /// Thread names by thread id.
    #[serde(default)]
    pub threads: BTreeMap<String, ThreadMeta>,
    #[serde(default)]
    pub debug_images: Vec<DebugImage>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ThreadMeta {
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Sample {
    pub stack_id: usize,
    #[serde(default)]
    pub elapsed_ms: Option<f64>,
    #[serde(default)]
    pub thread_id: Option<Value>,
    /// Time this sample stands for; defaults to the profile's `interval_ms`.
    #[serde(default)]
    pub weight_ms: Option<f64>,
    /// Number of identical samples folded into this one (default 1).
    #[serde(default)]
    pub count: Option<u32>,
    #[serde(default)]
    pub transaction: Option<String>,
    #[serde(default)]
    pub trace_id: Option<String>,
    #[serde(default)]
    pub span_id: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
pub struct ProfileRow {
    pub project_id: String,
    pub profile_id: String,
    pub timestamp: String,
    pub transaction: String,
    pub trace_id: String,
    pub span_id: String,
    pub release: String,
    pub environment: String,
    pub platform: String,
    pub service: String,
    pub thread: String,
    pub stack_hash: String,
    pub functions: Vec<String>,
    pub modules: Vec<String>,
    pub files: Vec<String>,
    pub lines: Vec<u32>,
    pub in_app: Vec<u8>,
    pub samples: u32,
    pub weight_ms: f64,
    pub retention_days: u16,
}

pub struct Job {
    project: ProjectInfo,
    item: Box<ProfileItem>,
    received_at: i64,
}

static QUEUE: OnceLock<mpsc::Sender<Job>> = OnceLock::new();

/// Start the profile worker: symbolicates queued profiles and writes their rows in batches.
pub fn spawn(state: AppState) {
    let (tx, mut rx) = mpsc::channel::<Job>(512);
    let _ = QUEUE.set(tx);
    tokio::spawn(async move {
        let mut buf: Vec<ProfileRow> = Vec::new();
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
        loop {
            tokio::select! {
                job = rx.recv() => {
                    let Some(job) = job else { break };
                    buf.extend(process(&state, &job.project, *job.item, job.received_at).await);
                    if buf.len() >= 20_000 {
                        flush(&state, &mut buf).await;
                    }
                }
                _ = tick.tick() => flush(&state, &mut buf).await,
            }
        }
        flush(&state, &mut buf).await;
    });
}

async fn flush(state: &AppState, buf: &mut Vec<ProfileRow>) {
    if buf.is_empty() {
        return;
    }
    for attempt in 0..3u64 {
        match state.ch.insert("profile_samples", buf).await {
            Ok(()) => {
                buf.clear();
                return;
            }
            Err(e) => tracing::warn!(attempt, "insert profile_samples: {e:#}"),
        }
        tokio::time::sleep(std::time::Duration::from_millis(500 * (attempt + 1))).await;
    }
    if buf.len() > 200_000 {
        tracing::error!("dropping {} buffered profile rows: ClickHouse unavailable", buf.len());
        buf.clear();
    }
}

/// Validate a profile item and queue it. Errors are messages for the SDK.
pub fn accept(project: &ProjectInfo, raw: Value) -> Result<(), String> {
    let item: ProfileItem = serde_json::from_value(raw).map_err(|e| format!("invalid profile item: {e}"))?;
    enqueue(project, item)
}

pub fn enqueue(project: &ProjectInfo, item: ProfileItem) -> Result<(), String> {
    validate(&item)?;
    let tx = QUEUE.get().ok_or("profiling is not running")?;
    tx.try_send(Job { project: project.clone(), item: Box::new(item), received_at: now_ms() })
        .map_err(|_| "profile queue is full, retry with backoff".to_string())
}

fn validate(item: &ProfileItem) -> Result<(), String> {
    if item.samples.is_empty() {
        return Err("profile items need `samples`".into());
    }
    if item.frames.len() > MAX_FRAMES || item.stacks.len() > MAX_STACKS || item.samples.len() > MAX_SAMPLES {
        return Err(format!("profile too large: at most {MAX_FRAMES} frames, {MAX_STACKS} stacks and {MAX_SAMPLES} samples; send shorter chunks"));
    }
    if let Some(s) = item.samples.iter().find(|s| s.stack_id >= item.stacks.len()) {
        return Err(format!("sample refers to stack {} but there are {} stacks", s.stack_id, item.stacks.len()));
    }
    if item.stacks.iter().flatten().any(|f| *f >= item.frames.len()) {
        return Err(format!("a stack refers to a frame index outside `frames` ({} frames)", item.frames.len()));
    }
    Ok(())
}

/// Library and runtime code, for profiles whose frames don't say `in_app`.
pub fn guess_in_app(f: &Frame) -> bool {
    let path = f.abs_path.as_deref().or(f.filename.as_deref()).unwrap_or("");
    let func = f.function.as_deref().unwrap_or("");
    let module = f.module.as_deref().unwrap_or("");
    const LIB_PATHS: &[&str] = &[
        "node_modules/", "site-packages/", "dist-packages/", "/pkg/mod/", "/go/src/", "/usr/lib/", "/usr/local/lib/", "/lib/python",
        "/rustc/", "/.cargo/registry/", "<frozen ", "internal/", "/libexec/",
    ];
    if path.is_empty() && func.is_empty() {
        return false;
    }
    if path.starts_with("node:") || LIB_PATHS.iter().any(|p| path.contains(p)) {
        return false;
    }
    const RUNTIME_FUNCS: &[&str] = &["runtime.", "syscall.", "internal/", "net/http.", "net.", "sync.", "reflect.", "std::", "core::", "alloc::", "tokio::", "java.", "javax.", "kotlin.", "sun.", "jdk."];
    if RUNTIME_FUNCS.iter().any(|p| func.starts_with(p) || module.starts_with(p)) {
        return false;
    }
    // Native frames without symbols, and V8's synthetic nodes.
    !matches!(func, "(program)" | "(idle)" | "(garbage collector)" | "(root)") && !(path.is_empty() && f.instruction_addr.is_some())
}

fn thread_name(item: &ProfileItem, id: &Option<Value>) -> String {
    let id = match id {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(v) => v.to_string(),
    };
    let name = item.threads.get(&id).and_then(|t| t.name.clone()).filter(|n| !n.is_empty());
    truncate(&name.unwrap_or(id), 128)
}

async fn process(state: &AppState, project: &ProjectInfo, item: ProfileItem, received_at: i64) -> Vec<ProfileRow> {
    let platform = item.platform.clone().filter(|p| !p.is_empty()).unwrap_or_else(|| project.platform.clone());
    let release = item.release.clone().unwrap_or_default();
    // Symbolicate each distinct frame on its own, so inlined frames can expand in place.
    let mut exceptions: Vec<ExceptionData> = item.frames.iter().map(|f| ExceptionData { stacktrace: vec![f.clone()], ..Default::default() }).collect();
    let images = crate::symbolicate::normalize_images(&item.debug_images);
    crate::symbolicate::symbolicate(state, &project.id, &release, &platform, &mut exceptions, &images).await;
    let frames: Vec<Vec<Frame>> = exceptions.into_iter().map(|e| e.stacktrace).collect();

    let start = item.timestamp.as_ref().and_then(parse_timestamp).unwrap_or(received_at);
    let interval = item.interval_ms.filter(|i| i.is_finite() && *i > 0.0).unwrap_or(10.0);
    let profile_id = item
        .profile_id
        .clone()
        .filter(|i| !i.is_empty())
        .map(|i| truncate(&i, 64))
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let norm = |s: &Option<String>, max: usize| s.as_deref().map(|v| truncate(v.trim(), max)).unwrap_or_default();
    let default_tx = norm(&item.transaction, 500);
    let default_trace = norm(&item.trace_id, 64).to_lowercase();
    let default_span = norm(&item.span_id, 64);

    // Fold samples into one row per (stack, thread, transaction, trace, span).
    struct Agg {
        first_ms: f64,
        samples: u32,
        weight: f64,
    }
    let mut groups: HashMap<(usize, String, String, String, String), Agg> = HashMap::new();
    for s in &item.samples {
        let n = s.count.unwrap_or(1).max(1);
        let w = s.weight_ms.filter(|w| w.is_finite() && *w >= 0.0).unwrap_or(interval * n as f64);
        let tx = s.transaction.as_deref().map(|t| truncate(t.trim(), 500)).filter(|t| !t.is_empty()).unwrap_or_else(|| default_tx.clone());
        let trace = s.trace_id.as_deref().map(|t| truncate(&t.trim().to_lowercase(), 64)).filter(|t| !t.is_empty()).unwrap_or_else(|| default_trace.clone());
        let span = s.span_id.as_deref().map(|t| truncate(t.trim(), 64)).filter(|t| !t.is_empty()).unwrap_or_else(|| default_span.clone());
        let key = (s.stack_id, thread_name(&item, &s.thread_id), tx, trace, span);
        let at = s.elapsed_ms.filter(|e| e.is_finite() && *e >= 0.0).unwrap_or(0.0);
        let g = groups.entry(key).or_insert(Agg { first_ms: at, samples: 0, weight: 0.0 });
        g.first_ms = g.first_ms.min(at);
        g.samples = g.samples.saturating_add(n);
        g.weight += w;
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    if groups.len() > MAX_ROWS_PER_PROFILE {
        groups.sort_by(|a, b| b.1.weight.total_cmp(&a.1.weight));
        groups.truncate(MAX_ROWS_PER_PROFILE);
    }
    // Samples that only know their trace (Go labels, SDKs with concurrent requests) get the
    // transaction of the trace's root span.
    let traces: Vec<String> = groups
        .iter()
        .filter(|g| g.0 .2.is_empty() && !g.0 .3.is_empty())
        .map(|g| g.0 .3.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .take(2000)
        .collect();
    if !traces.is_empty() {
        let tx_by_trace = transactions_for_traces(state, &project.id, &traces, start).await;
        for g in groups.iter_mut() {
            if g.0 .2.is_empty() {
                if let Some(tx) = tx_by_trace.get(&g.0 .3) {
                    g.0 .2 = tx.clone();
                }
            }
        }
    }
    // hash, functions, modules, files, lines, in_app
    type Stack = (String, Vec<String>, Vec<String>, Vec<String>, Vec<u32>, Vec<u8>);
    let mut stack_cache: HashMap<usize, Stack> = HashMap::new();
    let mut rows = Vec::with_capacity(groups.len());
    for ((stack_id, thread, tx, trace, span), agg) in groups {
        let st = stack_cache.entry(stack_id).or_insert_with(|| {
            let (mut fns, mut mods, mut files, mut lines, mut in_app) = (vec![], vec![], vec![], vec![], vec![]);
            for f in item.stacks[stack_id].iter().flat_map(|i| frames[*i].iter()).take(MAX_DEPTH) {
                fns.push(truncate(f.function.as_deref().filter(|s| !s.is_empty()).or(f.instruction_addr.as_deref()).unwrap_or("<unknown>"), 256));
                mods.push(truncate(f.module.as_deref().or(f.package.as_deref()).unwrap_or(""), 256));
                files.push(truncate(f.filename.as_deref().or(f.abs_path.as_deref()).unwrap_or(""), 512));
                lines.push(f.lineno.unwrap_or(0));
                in_app.push(f.in_app.unwrap_or_else(|| guess_in_app(f)) as u8);
            }
            let hash = sha256_hex(&format!("{fns:?}{mods:?}{files:?}{lines:?}"))[..16].to_string();
            (hash, fns, mods, files, lines, in_app)
        });
        rows.push(ProfileRow {
            project_id: project.id.clone(),
            profile_id: profile_id.clone(),
            timestamp: ch_time(start + agg.first_ms as i64),
            transaction: tx,
            trace_id: trace,
            span_id: span,
            release: release.clone(),
            environment: item.environment.clone().filter(|e| !e.is_empty()).unwrap_or_else(|| "production".into()),
            platform: platform.clone(),
            service: norm(&item.service, 128),
            thread,
            stack_hash: st.0.clone(),
            functions: st.1.clone(),
            modules: st.2.clone(),
            files: st.3.clone(),
            lines: st.4.clone(),
            in_app: st.5.clone(),
            samples: agg.samples,
            weight_ms: agg.weight,
            retention_days: project.retention_days as u16,
        });
    }
    rows
}

/// Root span transaction per trace id, looked up around the profile's start time.
async fn transactions_for_traces(state: &AppState, project_id: &str, traces: &[String], around_ms: i64) -> HashMap<String, String> {
    let list = serde_json::to_string(traces).unwrap_or_default();
    let rows = state
        .ch
        .query(
            "SELECT trace_id, argMin(transaction, start) AS tx FROM spans WHERE project_id = {p:String} AND is_root = 1 \
             AND start >= fromUnixTimestamp64Milli({from:Int64}) AND start < fromUnixTimestamp64Milli({to:Int64}) \
             AND has(JSONExtract({traces:String}, 'Array(String)'), trace_id) AND transaction != '' GROUP BY trace_id",
            &[("p", project_id.to_string()), ("from", (around_ms - 3_600_000).to_string()), ("to", (around_ms + 3_600_000).to_string()), ("traces", list)],
        )
        .await;
    match rows {
        Ok(rows) => rows.iter().map(|r| (s(&r["trace_id"]), s(&r["tx"]))).collect(),
        Err(e) => {
            tracing::warn!("trace transactions for profile: {e:#}");
            HashMap::new()
        }
    }
}

// ---------------------------------------------------------------------------
// pprof
// ---------------------------------------------------------------------------

/// The subset of pprof's `profile.proto` that Vaka reads.
mod pb {
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Profile {
        #[prost(message, repeated, tag = "1")]
        pub sample_type: Vec<ValueType>,
        #[prost(message, repeated, tag = "2")]
        pub sample: Vec<Sample>,
        #[prost(message, repeated, tag = "3")]
        pub mapping: Vec<Mapping>,
        #[prost(message, repeated, tag = "4")]
        pub location: Vec<Location>,
        #[prost(message, repeated, tag = "5")]
        pub function: Vec<Function>,
        #[prost(string, repeated, tag = "6")]
        pub string_table: Vec<String>,
        #[prost(int64, tag = "9")]
        pub time_nanos: i64,
        #[prost(int64, tag = "10")]
        pub duration_nanos: i64,
        #[prost(message, optional, tag = "11")]
        pub period_type: Option<ValueType>,
        #[prost(int64, tag = "12")]
        pub period: i64,
        #[prost(int64, tag = "14")]
        pub default_sample_type: i64,
    }
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct ValueType {
        #[prost(int64, tag = "1")]
        pub r#type: i64,
        #[prost(int64, tag = "2")]
        pub unit: i64,
    }
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Sample {
        #[prost(uint64, repeated, tag = "1")]
        pub location_id: Vec<u64>,
        #[prost(int64, repeated, tag = "2")]
        pub value: Vec<i64>,
        #[prost(message, repeated, tag = "3")]
        pub label: Vec<Label>,
    }
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Label {
        #[prost(int64, tag = "1")]
        pub key: i64,
        #[prost(int64, tag = "2")]
        pub str: i64,
        #[prost(int64, tag = "3")]
        pub num: i64,
    }
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Mapping {
        #[prost(uint64, tag = "1")]
        pub id: u64,
        #[prost(uint64, tag = "2")]
        pub memory_start: u64,
        #[prost(uint64, tag = "3")]
        pub memory_limit: u64,
        #[prost(int64, tag = "5")]
        pub filename: i64,
        #[prost(int64, tag = "6")]
        pub build_id: i64,
    }
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Location {
        #[prost(uint64, tag = "1")]
        pub id: u64,
        #[prost(uint64, tag = "2")]
        pub mapping_id: u64,
        #[prost(uint64, tag = "3")]
        pub address: u64,
        #[prost(message, repeated, tag = "4")]
        pub line: Vec<Line>,
    }
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Line {
        #[prost(uint64, tag = "1")]
        pub function_id: u64,
        #[prost(int64, tag = "2")]
        pub line: i64,
    }
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Function {
        #[prost(uint64, tag = "1")]
        pub id: u64,
        #[prost(int64, tag = "2")]
        pub name: i64,
        #[prost(int64, tag = "3")]
        pub system_name: i64,
        #[prost(int64, tag = "4")]
        pub filename: i64,
    }
}

/// Metadata for a pprof upload (query parameters of `/ingest/v1/profiles/pprof`).
#[derive(Debug, Default, Clone, Deserialize)]
pub struct PprofMeta {
    pub profile_id: Option<String>,
    /// Start time (ISO or unix seconds/ms); defaults to the profile's own `time_nanos`.
    pub timestamp: Option<String>,
    pub transaction: Option<String>,
    pub trace_id: Option<String>,
    pub span_id: Option<String>,
    pub release: Option<String>,
    pub environment: Option<String>,
    pub platform: Option<String>,
    pub service: Option<String>,
}

/// Convert a pprof profile (gzipped or raw protobuf) into a profile item. String labels
/// `transaction`, `trace_id`, `span_id` and `thread` on samples become per-sample values.
pub fn from_pprof(body: &[u8], meta: PprofMeta) -> Result<ProfileItem, String> {
    use prost::Message;
    let raw;
    let bytes = if body.starts_with(&[0x1f, 0x8b]) {
        use std::io::Read;
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(body)
            .take(MAX_PPROF_BYTES as u64 + 1)
            .read_to_end(&mut out)
            .map_err(|e| format!("pprof body is not valid gzip: {e}"))?;
        if out.len() > MAX_PPROF_BYTES {
            return Err(format!("pprof profile is larger than {} MB uncompressed; send shorter profiles", MAX_PPROF_BYTES / 1024 / 1024));
        }
        raw = out;
        &raw[..]
    } else {
        body
    };
    let p = pb::Profile::decode(bytes).map_err(|e| format!("body is not a pprof profile: {e}"))?;
    let st = |i: i64| p.string_table.get(i.max(0) as usize).cloned().unwrap_or_default();
    // Pick the value to weigh samples by: a time in nanoseconds (cpu, wall), else counts x period.
    let time_idx = p.sample_type.iter().position(|t| {
        let (ty, unit) = (st(t.r#type), st(t.unit));
        unit == "nanoseconds" && (ty == "cpu" || ty == "wall" || ty == "cpu-time")
    });
    let count_idx = p.sample_type.iter().position(|t| matches!(st(t.r#type).as_str(), "samples" | "count"));
    let period_ms = match p.period_type.as_ref().map(|t| st(t.unit)) {
        Some(u) if u == "nanoseconds" => p.period as f64 / 1e6,
        Some(u) if u == "microseconds" => p.period as f64 / 1e3,
        Some(u) if u == "milliseconds" => p.period as f64,
        _ => 10.0,
    };
    if time_idx.is_none() && count_idx.is_none() {
        let types: Vec<String> = p.sample_type.iter().map(|t| format!("{}/{}", st(t.r#type), st(t.unit))).collect();
        return Err(format!("pprof profile has no cpu/wall time or sample count values (found: {}); send a CPU profile", types.join(", ")));
    }
    if p.sample.len() > MAX_SAMPLES || p.location.len() > MAX_FRAMES {
        return Err(format!("profile too large: at most {MAX_SAMPLES} samples and {MAX_FRAMES} locations"));
    }
    let functions: HashMap<u64, &pb::Function> = p.function.iter().map(|f| (f.id, f)).collect();
    let mappings: HashMap<u64, &pb::Mapping> = p.mapping.iter().map(|m| (m.id, m)).collect();
    let mut item = ProfileItem {
        profile_id: meta.profile_id,
        timestamp: meta.timestamp.map(|t| t.trim().parse::<f64>().map(|n| json!(n)).unwrap_or(Value::String(t))).or_else(|| (p.time_nanos > 0).then(|| json!(p.time_nanos / 1_000_000))),
        duration_ms: (p.duration_nanos > 0).then_some(p.duration_nanos as f64 / 1e6),
        interval_ms: Some(period_ms),
        trace_id: meta.trace_id,
        span_id: meta.span_id,
        transaction: meta.transaction,
        release: meta.release,
        environment: meta.environment,
        platform: meta.platform,
        service: meta.service,
        ..Default::default()
    };
    // Locations become frame-index runs (a location expands to its inlined lines, innermost first).
    let mut loc_frames: HashMap<u64, Vec<usize>> = HashMap::new();
    let mut images: BTreeMap<u64, DebugImage> = BTreeMap::new();
    for loc in &p.location {
        let mut idx = Vec::new();
        if loc.line.is_empty() {
            let m = mappings.get(&loc.mapping_id);
            if let Some(m) = m.filter(|m| m.build_id != 0) {
                images.entry(m.id).or_insert_with(|| DebugImage {
                    ty: "elf".into(),
                    code_id: Some(st(m.build_id)),
                    code_file: Some(st(m.filename)),
                    image_addr: Some(format!("{:#x}", m.memory_start)),
                    image_size: Some(m.memory_limit.saturating_sub(m.memory_start)),
                    ..Default::default()
                });
            }
            idx.push(item.frames.len());
            item.frames.push(Frame {
                instruction_addr: Some(format!("{:#x}", loc.address)),
                package: m.map(|m| st(m.filename)).filter(|s| !s.is_empty()),
                ..Default::default()
            });
        } else {
            for line in &loc.line {
                let f = functions.get(&line.function_id);
                let name = f.map(|f| st(f.name)).filter(|s| !s.is_empty()).or_else(|| f.map(|f| st(f.system_name)));
                idx.push(item.frames.len());
                item.frames.push(Frame {
                    function: name,
                    filename: f.map(|f| st(f.filename)).filter(|s| !s.is_empty()),
                    lineno: (line.line > 0).then_some(line.line as u32),
                    ..Default::default()
                });
            }
        }
        loc_frames.insert(loc.id, idx);
    }
    item.debug_images = images.into_values().collect();
    let mut stack_ids: HashMap<Vec<u64>, usize> = HashMap::new();
    for s in &p.sample {
        let weight = match (time_idx, count_idx) {
            (Some(i), _) => s.value.get(i).copied().unwrap_or(0) as f64 / 1e6,
            (None, Some(i)) => s.value.get(i).copied().unwrap_or(0) as f64 * period_ms,
            _ => 0.0,
        };
        let count = count_idx.and_then(|i| s.value.get(i)).map(|c| (*c).clamp(0, u32::MAX as i64) as u32);
        if weight <= 0.0 && count.unwrap_or(0) == 0 {
            continue;
        }
        let next = stack_ids.len();
        let stack_id = *stack_ids.entry(s.location_id.clone()).or_insert_with(|| {
            item.stacks.push(s.location_id.iter().flat_map(|l| loc_frames.get(l).cloned().unwrap_or_default()).collect());
            next
        });
        let mut sample = Sample { stack_id, weight_ms: Some(weight), count, ..Default::default() };
        for l in &s.label {
            let v = st(l.str);
            match st(l.key).as_str() {
                "transaction" | "span_name" => sample.transaction = Some(v),
                "trace_id" => sample.trace_id = Some(v),
                "span_id" => sample.span_id = Some(v),
                "thread" | "thread_name" | "goroutine" => sample.thread_id = Some(Value::String(v)),
                _ => {}
            }
        }
        item.samples.push(sample);
    }
    if item.samples.is_empty() {
        return Err("pprof profile has no samples".into());
    }
    Ok(item)
}

// ---------------------------------------------------------------------------
// Queries
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Deserialize)]
pub struct HotspotParams {
    #[serde(default)]
    pub project: String,
    pub since: Option<String>,
    pub until: Option<String>,
    pub transaction: Option<String>,
    pub release: Option<String>,
    pub environment: Option<String>,
    pub service: Option<String>,
    pub thread: Option<String>,
    pub limit: Option<i64>,
}

struct Where {
    sql: String,
    params: Vec<(&'static str, String)>,
    since: i64,
    until: i64,
}

fn where_for(project_id: &str, a: &HotspotParams, skip_release: bool) -> Where {
    let now = now_ms();
    let since = a.since.as_deref().and_then(|s| parse_time_expr(s, now)).unwrap_or(now - 86_400_000);
    let until = a.until.as_deref().and_then(|s| parse_time_expr(s, now)).unwrap_or(now + 60_000);
    let mut conds = vec![
        "project_id = {p:String}".to_string(),
        "timestamp >= fromUnixTimestamp64Milli({since:Int64})".to_string(),
        "timestamp < fromUnixTimestamp64Milli({until:Int64})".to_string(),
    ];
    let mut params: Vec<(&'static str, String)> = vec![("p", project_id.to_string()), ("since", since.to_string()), ("until", until.to_string())];
    let mut add = |v: &Option<String>, col: &str, name: &'static str| {
        if let Some(v) = v.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            conds.push(format!("{col} = {{{name}:String}}"));
            params.push((name, v.to_string()));
        }
    };
    add(&a.transaction, "transaction", "tx");
    add(&a.environment, "environment", "env");
    add(&a.service, "service", "svc");
    add(&a.thread, "thread", "th");
    if !skip_release {
        add(&a.release, "release", "rel");
    }
    Where { sql: conds.join(" AND "), params, since, until }
}

fn num(v: &Value) -> f64 {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0.0)
}

fn r(v: f64, digits: i32) -> Value {
    if !v.is_finite() {
        return Value::Null;
    }
    let m = 10f64.powi(digits);
    json!((v * m).round() / m)
}

/// Index (1-based, ClickHouse) of the frame time is charged to in "in-app" mode: the innermost
/// in-app frame, so time spent in libraries counts against the app code that called them.
const APP_IDX: &str = "arrayFirstIndex(x -> x = 1, in_app)";

/// Hot functions for a filter: self time (leaf), in-app self time and total (inclusive) time.
async fn hotspots_inner(state: &AppState, project_id: &str, a: &HotspotParams, w: &Where, limit: i64) -> anyhow::Result<Value> {
    let mut params = w.params.clone();
    params.push(("lim", limit.to_string()));
    let totals = state
        .ch
        .query(
            &format!(
                "SELECT sum(weight_ms) AS total, sum(samples) AS samples, uniqExact(profile_id) AS profiles, uniqExact(transaction) AS transactions, \
                 sumIf(weight_ms, {APP_IDX} > 0) AS app_total FROM profile_samples WHERE {}",
                w.sql
            ),
            &params,
        )
        .await?;
    let t = totals.first().cloned().unwrap_or(Value::Null);
    let total = num(&t["total"]);
    if total <= 0.0 {
        return Ok(json!({"profiled_ms": 0, "samples": 0, "profiles": 0, "functions": [], "in_app": []}));
    }
    let self_rows = state
        .ch
        .query(
            &format!(
                "SELECT functions[1] AS function, modules[1] AS module, files[1] AS file, in_app[1] AS app, sum(weight_ms) AS self_ms, sum(samples) AS samples, \
                 topKWeighted(1)(lines[1], toUInt64(weight_ms * 1000))[1] AS line \
                 FROM profile_samples WHERE {} AND length(functions) > 0 GROUP BY function, module, file, app ORDER BY self_ms DESC LIMIT {{lim:UInt32}}",
                w.sql
            ),
            &params,
        )
        .await?;
    let total_rows = state
        .ch
        .query(
            &format!(
                "SELECT f.1 AS function, f.2 AS module, f.3 AS file, sum(weight_ms) AS total_ms FROM profile_samples \
                 ARRAY JOIN arrayDistinct(arrayZip(functions, modules, files)) AS f WHERE {} GROUP BY function, module, file ORDER BY total_ms DESC LIMIT {{lim:UInt32}}",
                w.sql
            ),
            &params,
        )
        .await?;
    // In-app self time, with the heaviest call path into libraries as an example.
    let app_rows = state
        .ch
        .query(
            &format!(
                "SELECT functions[i] AS function, modules[i] AS module, files[i] AS file, sum(weight_ms) AS self_ms, \
                 topKWeighted(1)(lines[i], toUInt64(weight_ms * 1000))[1] AS line, \
                 topKWeighted(1)(arrayStringConcat(arraySlice(functions, 1, least(i - 1, 5)), ' <- '), toUInt64(weight_ms * 1000))[1] AS via \
                 FROM (SELECT *, {APP_IDX} AS i FROM profile_samples WHERE {} ) WHERE i > 0 \
                 GROUP BY function, module, file ORDER BY self_ms DESC LIMIT {{lim:UInt32}}",
                w.sql
            ),
            &params,
        )
        .await?;
    let total_by: HashMap<(String, String, String), f64> = total_rows
        .iter()
        .map(|r| ((s(&r["function"]), s(&r["module"]), s(&r["file"])), num(&r["total_ms"])))
        .collect();
    let functions: Vec<Value> = self_rows
        .iter()
        .map(|row| {
            let key = (s(&row["function"]), s(&row["module"]), s(&row["file"]));
            let self_ms = num(&row["self_ms"]);
            let mut v = frame_json(row);
            v["self_ms"] = r(self_ms, 1);
            v["self_share"] = r(self_ms / total, 4);
            if let Some(t) = total_by.get(&key) {
                v["total_ms"] = r(*t, 1);
                v["total_share"] = r(t / total, 4);
            }
            v["in_app"] = json!(num(&row["app"]) > 0.0);
            v["samples"] = row["samples"].clone();
            v
        })
        .collect();
    let in_app: Vec<Value> = app_rows
        .iter()
        .map(|row| {
            let key = (s(&row["function"]), s(&row["module"]), s(&row["file"]));
            let self_ms = num(&row["self_ms"]);
            let mut v = frame_json(row);
            v["self_ms"] = r(self_ms, 1);
            v["self_share"] = r(self_ms / total, 4);
            if let Some(t) = total_by.get(&key) {
                v["total_ms"] = r(*t, 1);
                v["total_share"] = r(t / total, 4);
            }
            if !s(&row["via"]).is_empty() {
                v["spends_time_in"] = row["via"].clone();
            }
            v
        })
        .collect();
    let _ = (project_id, a);
    Ok(json!({
        "profiled_ms": r(total, 1), "samples": t["samples"], "profiles": t["profiles"], "transactions": t["transactions"],
        "in_app_share": r(num(&t["app_total"]) / total, 3),
        "functions": functions, "in_app": in_app,
    }))
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn frame_json(row: &Value) -> Value {
    let mut v = json!({"function": row["function"]});
    for k in ["module", "file"] {
        if !s(&row[k]).is_empty() {
            v[k] = row[k].clone();
        }
    }
    if num(&row["line"]) > 0.0 {
        v["line"] = row["line"].clone();
    }
    v
}

/// Top functions by CPU time for a transaction, release or the whole project.
pub async fn hotspots(state: &AppState, p: &Principal, a: HotspotParams) -> QResult<Value> {
    let proj = project_for(state, p, &a.project).await?;
    let w = where_for(&proj.id, &a, false);
    let limit = a.limit.unwrap_or(15).clamp(1, 100);
    let mut out = hotspots_inner(state, &proj.id, &a, &w, limit).await?;
    out["project"] = json!(proj.slug);
    out["since"] = json!(iso_time(w.since));
    out["until"] = json!(iso_time(w.until.min(now_ms())));
    for k in ["transaction", "release", "environment", "service", "thread"] {
        let v = match k {
            "transaction" => &a.transaction,
            "release" => &a.release,
            "environment" => &a.environment,
            "service" => &a.service,
            _ => &a.thread,
        };
        if let Some(v) = v.as_deref().filter(|v| !v.is_empty()) {
            out[k] = json!(v);
        }
    }
    if num(&out["profiled_ms"]) <= 0.0 {
        out["hint"] = json!("No profile samples match. Enable profiling in the SDK (profiles_sample_rate / profilesSampleRate / vaka.StartProfiler) or upload pprof to /ingest/v1/profiles/pprof, then check list_profiles.");
    } else {
        out["hint"] = json!("`functions` charges time to the innermost frame (often library or runtime code). `in_app` charges it to the innermost frame of the app's own code, with `spends_time_in` showing the heaviest callees; fix those first. Shares are of all profiled time matching the filter.");
    }
    Ok(out)
}

/// Hot in-app functions for one transaction, for get_fix_context and span_breakdown.
/// Returns None when the transaction has no profiles in the window.
pub async fn hot_functions_for(state: &AppState, project_id: &str, transaction: &str, since_ms: i64, limit: i64) -> Option<Value> {
    let a = HotspotParams { transaction: Some(transaction.to_string()), since: Some(since_ms.to_string()), ..Default::default() };
    let mut w = where_for(project_id, &a, true);
    w.since = since_ms;
    if let Some(p) = w.params.iter_mut().find(|p| p.0 == "since") {
        p.1 = since_ms.to_string();
    }
    match hotspots_inner(state, project_id, &a, &w, limit).await {
        Ok(v) if num(&v["profiled_ms"]) > 0.0 => {
            let pick = if v["in_app"].as_array().map(|a| a.is_empty()).unwrap_or(true) { "functions" } else { "in_app" };
            Some(json!({"profiled_ms": v["profiled_ms"], "profiles": v["profiles"], "functions": v[pick], "source": pick}))
        }
        Ok(_) => None,
        Err(e) => {
            tracing::warn!("profile hotspots for {transaction}: {e:#}");
            None
        }
    }
}

/// Hot functions for the transaction an issue happens in: its events' `transaction` tag, or
/// the root span of the traces its events carry. For get_fix_context.
pub async fn hot_functions_for_issue(state: &AppState, project_id: &str, issue_id: &str, event: &Value) -> Option<Value> {
    let mut tx = event["tags"]["transaction"].as_str().unwrap_or("").to_string();
    if tx.is_empty() {
        let rows = state
            .ch
            .query(
                "SELECT transaction FROM spans WHERE project_id = {p:String} AND is_root = 1 AND trace_id IN \
                 (SELECT trace_id FROM errors WHERE project_id = {p:String} AND issue_id = {i:String} AND trace_id != '' ORDER BY timestamp DESC LIMIT 20) \
                 GROUP BY transaction ORDER BY count() DESC LIMIT 1",
                &[("p", project_id.to_string()), ("i", issue_id.to_string())],
            )
            .await
            .ok()?;
        tx = rows.first().map(|r| s(&r["transaction"])).unwrap_or_default();
    }
    if tx.is_empty() {
        return None;
    }
    let mut v = hot_functions_for(state, project_id, &tx, now_ms() - 7 * 86_400_000, 5).await?;
    v["transaction"] = json!(tx);
    Some(v)
}

/// Which functions take a larger share of CPU time in `target` than in `base`.
pub async fn compare(state: &AppState, p: &Principal, a: HotspotParams, base: &str, target: &str, threshold: Option<f64>) -> QResult<Value> {
    let proj = project_for(state, p, &a.project).await?;
    if base.trim().is_empty() || target.trim().is_empty() {
        return Err(ApiError::bad("`base` and `target` releases are required"));
    }
    let mut a = a;
    if a.since.is_none() {
        a.since = Some("30d".into());
    }
    let w = where_for(&proj.id, &a, true);
    let mut params = w.params.clone();
    params.push(("b", base.to_string()));
    params.push(("t", target.to_string()));
    let limit = a.limit.unwrap_or(15).clamp(1, 100);
    let totals = state
        .ch
        .query(
            &format!("SELECT release, sum(weight_ms) AS total, uniqExact(profile_id) AS profiles FROM profile_samples WHERE {} AND release IN ({{b:String}}, {{t:String}}) GROUP BY release", w.sql),
            &params,
        )
        .await?;
    let tot = |rel: &str| totals.iter().find(|r| r["release"].as_str() == Some(rel)).map(|r| (num(&r["total"]), r["profiles"].clone())).unwrap_or((0.0, json!(0)));
    let (bt, bp) = tot(base);
    let (tt, tp) = tot(target);
    let mut out = json!({"project": proj.slug, "base": {"release": base, "profiled_ms": r(bt, 1), "profiles": bp}, "target": {"release": target, "profiled_ms": r(tt, 1), "profiles": tp}});
    if let Some(tx) = a.transaction.as_deref().filter(|t| !t.is_empty()) {
        out["transaction"] = json!(tx);
    }
    if bt <= 0.0 || tt <= 0.0 {
        out["hint"] = json!("One of the releases has no profile samples in the window (default 30d). Check list_profiles with `release`.");
        out["regressions"] = json!([]);
        out["improvements"] = json!([]);
        return Ok(out);
    }
    // Compare inclusive (total) shares per function, and in-app self shares, between releases.
    let rows = state
        .ch
        .query(
            &format!(
                "SELECT f.1 AS function, f.2 AS module, f.3 AS file, sumIf(weight_ms, release = {{b:String}}) AS base_ms, sumIf(weight_ms, release = {{t:String}}) AS target_ms \
                 FROM profile_samples ARRAY JOIN arrayDistinct(arrayZip(functions, modules, files)) AS f WHERE {} AND release IN ({{b:String}}, {{t:String}}) \
                 GROUP BY function, module, file HAVING base_ms + target_ms > 0 ORDER BY target_ms + base_ms DESC LIMIT 2000",
                w.sql
            ),
            &params,
        )
        .await?;
    let app = state
        .ch
        .query(
            &format!(
                "SELECT functions[i] AS function, modules[i] AS module, files[i] AS file, sumIf(weight_ms, release = {{b:String}}) AS base_ms, sumIf(weight_ms, release = {{t:String}}) AS target_ms \
                 FROM (SELECT *, {APP_IDX} AS i FROM profile_samples WHERE {} AND release IN ({{b:String}}, {{t:String}})) WHERE i > 0 GROUP BY function, module, file",
                w.sql
            ),
            &params,
        )
        .await?;
    let app_by: HashMap<(String, String, String), (f64, f64)> =
        app.iter().map(|r| ((s(&r["function"]), s(&r["module"]), s(&r["file"])), (num(&r["base_ms"]), num(&r["target_ms"])))).collect();
    let threshold = threshold.unwrap_or(0.02).max(0.0);
    let mut changes: Vec<(f64, Value)> = rows
        .iter()
        .filter_map(|row| {
            let key = (s(&row["function"]), s(&row["module"]), s(&row["file"]));
            let (bs, ts) = (num(&row["base_ms"]) / bt, num(&row["target_ms"]) / tt);
            let delta = ts - bs;
            if delta.abs() < threshold {
                return None;
            }
            let mut v = frame_json(row);
            v["base_share"] = r(bs, 4);
            v["target_share"] = r(ts, 4);
            v["delta_share"] = r(delta, 4);
            if bs == 0.0 {
                v["new_in_target"] = json!(true);
            }
            if let Some((ab, at)) = app_by.get(&key) {
                v["in_app_self_share"] = json!({"base": r(ab / bt, 4), "target": r(at / tt, 4)});
            }
            Some((delta, v))
        })
        .collect();
    changes.sort_by(|a, b| b.0.total_cmp(&a.0));
    let regressions: Vec<Value> = changes.iter().filter(|c| c.0 > 0.0).take(limit as usize).map(|c| c.1.clone()).collect();
    let improvements: Vec<Value> = changes.iter().rev().filter(|c| c.0 < 0.0).take(limit as usize).map(|c| c.1.clone()).collect();
    out["regressions"] = json!(regressions);
    out["improvements"] = json!(improvements);
    out["threshold"] = json!(threshold);
    out["hint"] = json!("Shares are of each release's own profiled time (inclusive: the function or anything it calls), so different traffic volumes compare fairly. A regression that is `new_in_target` is code that only runs in the newer release. Open profile_hotspots with `release` and `transaction` for detail.");
    Ok(out)
}

/// Query string of `GET .../profiles/compare`.
#[derive(Debug, Default, Clone, Deserialize)]
pub struct CompareQuery {
    pub base: Option<String>,
    pub target: Option<String>,
    pub threshold: Option<f64>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub transaction: Option<String>,
    pub environment: Option<String>,
    pub service: Option<String>,
    pub limit: Option<i64>,
}

pub async fn compare_query(state: &AppState, p: &Principal, project: String, q: CompareQuery) -> QResult<Value> {
    let a = HotspotParams { project, since: q.since, until: q.until, transaction: q.transaction, environment: q.environment, service: q.service, limit: q.limit, ..Default::default() };
    compare(state, p, a, q.base.as_deref().unwrap_or(""), q.target.as_deref().unwrap_or(""), q.threshold).await
}

/// Recent profiles: when, which transactions, how much time they cover.
pub async fn list_profiles(state: &AppState, p: &Principal, a: HotspotParams) -> QResult<Value> {
    let proj = project_for(state, p, &a.project).await?;
    let w = where_for(&proj.id, &a, false);
    let mut params = w.params.clone();
    params.push(("lim", a.limit.unwrap_or(20).clamp(1, 200).to_string()));
    let rows = state
        .ch
        .query(
            &format!(
                "SELECT profile_id, toUnixTimestamp64Milli(min(timestamp)) AS start_ms, sum(weight_ms) AS profiled_ms, sum(samples) AS samples, \
                 any(release) AS release, any(environment) AS environment, any(platform) AS platform, any(service) AS service, \
                 groupUniqArray(10)(transaction) AS transactions, groupUniqArray(5)(trace_id) AS trace_ids, uniqExact(thread) AS threads \
                 FROM profile_samples WHERE {} GROUP BY profile_id ORDER BY start_ms DESC LIMIT {{lim:UInt32}}",
                w.sql
            ),
            &params,
        )
        .await?;
    let tx = state
        .ch
        .query(
            &format!("SELECT transaction, sum(weight_ms) AS profiled_ms, uniqExact(profile_id) AS profiles FROM profile_samples WHERE {} GROUP BY transaction ORDER BY profiled_ms DESC LIMIT 20", w.sql),
            &w.params,
        )
        .await?;
    let profiles: Vec<Value> = rows
        .iter()
        .map(|row| {
            let clean = |v: &Value| json!(v.as_array().map(|a| a.iter().filter(|x| x.as_str().map(|s| !s.is_empty()).unwrap_or(false)).cloned().collect::<Vec<_>>()).unwrap_or_default());
            json!({"profile_id": row["profile_id"], "start": iso_time(num(&row["start_ms"]) as i64), "profiled_ms": r(num(&row["profiled_ms"]), 1), "samples": row["samples"],
                "release": row["release"], "environment": row["environment"], "platform": row["platform"], "service": row["service"],
                "transactions": clean(&row["transactions"]), "trace_ids": clean(&row["trace_ids"]), "threads": row["threads"]})
        })
        .collect();
    let by_tx: Vec<Value> = tx
        .iter()
        .map(|row| json!({"transaction": if s(&row["transaction"]).is_empty() { json!("(unattributed)") } else { row["transaction"].clone() }, "profiled_ms": r(num(&row["profiled_ms"]), 1), "profiles": row["profiles"]}))
        .collect();
    Ok(json!({"project": proj.slug, "since": iso_time(w.since), "profiles": profiles, "transactions": by_tx,
        "hint": "Open profile_hotspots with `transaction` (or `release`) to see where CPU time goes. Samples the SDK could not tie to one transaction are `(unattributed)`."}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(f: &str, file: &str) -> Frame {
        Frame { function: Some(f.into()), filename: Some(file.into()), ..Default::default() }
    }

    #[test]
    fn in_app_heuristics() {
        assert!(guess_in_app(&frame("handler", "/srv/app/routes.js")));
        assert!(!guess_in_app(&frame("parse", "/srv/app/node_modules/qs/lib/parse.js")));
        assert!(!guess_in_app(&frame("readFile", "node:fs")));
        assert!(!guess_in_app(&frame("loads", "/usr/lib/python3.12/json/__init__.py")));
        assert!(!guess_in_app(&frame("runtime.mallocgc", "/usr/local/go/src/runtime/malloc.go")));
        assert!(!guess_in_app(&frame("(garbage collector)", "")));
        assert!(guess_in_app(&frame("main.handler", "/home/me/app/main.go")));
    }

    #[test]
    fn validation() {
        let mut item = ProfileItem { frames: vec![frame("a", "a.js")], stacks: vec![vec![0]], samples: vec![Sample { stack_id: 0, ..Default::default() }], ..Default::default() };
        assert!(validate(&item).is_ok());
        item.samples.push(Sample { stack_id: 3, ..Default::default() });
        assert!(validate(&item).unwrap_err().contains("stack 3"));
        item.samples.pop();
        item.stacks.push(vec![7]);
        assert!(validate(&item).is_err());
    }

    #[test]
    fn pprof_round_trip() {
        use prost::Message;
        let strings = ["", "samples", "count", "cpu", "nanoseconds", "main.work", "/app/main.go", "main.main", "transaction", "GET /users"];
        let p = pb::Profile {
            sample_type: vec![pb::ValueType { r#type: 1, unit: 2 }, pb::ValueType { r#type: 3, unit: 4 }],
            sample: vec![
                pb::Sample { location_id: vec![1, 2], value: vec![3, 30_000_000], label: vec![pb::Label { key: 8, str: 9, num: 0 }] },
                pb::Sample { location_id: vec![2], value: vec![1, 10_000_000], label: vec![] },
            ],
            location: vec![
                pb::Location { id: 1, mapping_id: 0, address: 0x10, line: vec![pb::Line { function_id: 1, line: 12 }] },
                pb::Location { id: 2, mapping_id: 0, address: 0x20, line: vec![pb::Line { function_id: 2, line: 40 }] },
            ],
            function: vec![pb::Function { id: 1, name: 5, system_name: 5, filename: 6 }, pb::Function { id: 2, name: 7, system_name: 7, filename: 6 }],
            string_table: strings.iter().map(|s| s.to_string()).collect(),
            time_nanos: 1_700_000_000_000_000_000,
            duration_nanos: 10_000_000_000,
            period_type: Some(pb::ValueType { r#type: 3, unit: 4 }),
            period: 10_000_000,
            ..Default::default()
        };
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, &p.encode_to_vec()).unwrap();
        let item = from_pprof(&gz.finish().unwrap(), PprofMeta { release: Some("1.0".into()), ..Default::default() }).unwrap();
        assert_eq!(item.stacks, vec![vec![0, 1], vec![1]]);
        assert_eq!(item.frames[0].function.as_deref(), Some("main.work"));
        assert_eq!(item.frames[0].lineno, Some(12));
        assert_eq!(item.samples[0].weight_ms, Some(30.0));
        assert_eq!(item.samples[0].count, Some(3));
        assert_eq!(item.samples[0].transaction.as_deref(), Some("GET /users"));
        assert_eq!(item.samples[1].transaction, None);
        assert_eq!(item.interval_ms, Some(10.0));
        assert!(validate(&item).is_ok());
        assert!(from_pprof(b"not a profile", PprofMeta::default()).is_err());
    }
}
