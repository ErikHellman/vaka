//! Per-project ingest controls: inbound filters, server-side sampling and spike protection,
//! plus outcome counters (accepted, filtered, sampled, spike-dropped, rate-limited, invalid)
//! stored per minute in ClickHouse `ingest_outcomes`.

use crate::auth::{ApiError, Principal};
use crate::db::RowExt;
use crate::ingest::RequestCtx;
use crate::netguard::Cidr;
use crate::query::{project_for, QResult};
use crate::state::{AppState, ProjectInfo};
use crate::util::{iso_time, now_ms};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, RwLock};

const CACHE_TTL_MS: i64 = 30_000;
/// Weight of the newest minute in the spike baseline (about a one-hour moving average).
const BASELINE_ALPHA: f64 = 1.0 / 60.0;
const SPIKE_ALERT_COOLDOWN_MS: i64 = 3_600_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Filters {
    /// Drop items whose release matches one of these globs.
    pub releases: Vec<String>,
    /// Drop items whose environment matches one of these globs.
    pub environments: Vec<String>,
    /// Drop errors whose message or exception value matches one of these globs.
    pub error_messages: Vec<String>,
    /// Drop errors whose exception type matches one of these globs.
    pub error_types: Vec<String>,
    /// Drop items from these client address ranges.
    pub ip_ranges: Vec<String>,
    /// Drop items sent from localhost (loopback address or a localhost page URL).
    pub localhost: bool,
    /// Drop items from old browsers (Internet Explorer, legacy Edge, very old Chrome/Firefox/Safari).
    pub legacy_browsers: bool,
    /// Drop errors caused by browser extensions.
    pub browser_extensions: bool,
    /// Drop errors and spans from bots too (analytics events, sessions and replays from the
    /// classes on in `bots` are always dropped).
    pub web_crawlers: bool,
    /// Which bot classes are dropped: automation, preview_renderer, performance_audit,
    /// link_unfurler, monitor, crawler. All on by default.
    pub bots: crate::bots::BotSwitches,
    /// Count would-be bot, hostname and user agent drops as `report_only` and keep the items.
    pub bots_report_only: bool,
    /// When not empty, drop items from pages whose host matches none of these globs.
    pub allowed_hostnames: Vec<String>,
    /// Drop items from pages whose host matches one of these globs.
    pub blocked_hostnames: Vec<String>,
    /// Drop items from preview and branch deploy hosts (Netlify, Vercel, Cloudflare Pages, Render).
    pub preview_deployments: bool,
    /// Drop items whose user agent matches one of these globs.
    pub blocked_user_agents: Vec<String>,
    /// Never treat a user agent matching one of these globs as a bot (your own synthetic tests).
    pub allowed_user_agents: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct SpikeProtection {
    pub enabled: bool,
    /// Drop items above this multiple of the recent per-minute average.
    pub multiplier: f64,
    /// Never drop below this many items per minute per item type.
    pub min_per_minute: u64,
}

impl Default for SpikeProtection {
    fn default() -> Self {
        SpikeProtection { enabled: false, multiplier: 10.0, min_per_minute: 1000 }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub filters: Filters,
    /// Item type -> share kept (0.0 to 1.0). Missing types keep everything.
    pub sample_rates: BTreeMap<String, f64>,
    pub spike_protection: SpikeProtection,
}

/// Settings with the address ranges parsed.
#[derive(Debug, Default)]
pub struct Compiled {
    pub settings: Settings,
    ranges: Vec<Cidr>,
}

impl Settings {
    pub fn validate(&self) -> Result<Vec<Cidr>, String> {
        for (ty, rate) in &self.sample_rates {
            if !(0.0..=1.0).contains(rate) {
                return Err(format!("sample rate for `{ty}` must be between 0 and 1"));
            }
            match ty.as_str() {
                "session" => return Err("sessions can't be sampled: release health (crash-free rates) needs every session".into()),
                "feedback" => return Err("feedback can't be sampled".into()),
                t if t.is_empty() || !t.chars().all(|c| c.is_ascii_lowercase() || c == '_') => return Err(format!("`{t}` is not an item type")),
                _ => {}
            }
        }
        let sp = &self.spike_protection;
        if !(sp.multiplier >= 1.5 && sp.multiplier <= 1000.0) {
            return Err("spike_protection.multiplier must be between 1.5 and 1000".into());
        }
        if sp.min_per_minute < 10 {
            return Err("spike_protection.min_per_minute must be at least 10".into());
        }
        let f = &self.filters;
        for list in [
            &f.releases,
            &f.environments,
            &f.error_messages,
            &f.error_types,
            &f.allowed_hostnames,
            &f.blocked_hostnames,
            &f.blocked_user_agents,
            &f.allowed_user_agents,
        ] {
            if list.len() > 100 || list.iter().any(|g| g.trim().is_empty() || g.len() > 500) {
                return Err("filter lists take at most 100 non-empty globs of up to 500 characters".into());
            }
        }
        if f.ip_ranges.len() > 100 {
            return Err("ip_ranges takes at most 100 ranges".into());
        }
        f.ip_ranges.iter().map(|r| Cidr::parse(r)).collect()
    }
}

/// What happens to one item.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Outcome {
    Keep,
    Filtered(&'static str),
    Sampled,
    Spike,
}

static CACHE: Lazy<RwLock<HashMap<String, (Arc<Compiled>, i64)>>> = Lazy::new(Default::default);

pub async fn for_project(state: &AppState, project_id: &str) -> Arc<Compiled> {
    let now = now_ms();
    if let Some((c, at)) = CACHE.read().unwrap().get(project_id) {
        if now - at < CACHE_TTL_MS {
            return c.clone();
        }
    }
    let settings: Settings = sqlx::query("SELECT settings FROM ingest_settings WHERE project_id = $1")
        .bind(project_id)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten()
        .and_then(|r| serde_json::from_str(&r.s("settings")).ok())
        .unwrap_or_default();
    let ranges = settings.validate().unwrap_or_default();
    let c = Arc::new(Compiled { settings, ranges });
    CACHE.write().unwrap().insert(project_id.to_string(), (c.clone(), now));
    c
}

fn wild_any(globs: &[String], text: &str) -> bool {
    globs.iter().any(|g| wild(g, text))
}

/// Case-insensitive wildcard match: `*` any text, `?` one character.
fn wild(pattern: &str, text: &str) -> bool {
    crate::util::wildcard(pattern, text)
}

fn str_at<'a>(v: &'a Value, path: &[&str]) -> &'a str {
    let mut cur = v;
    for k in path {
        cur = &cur[*k];
    }
    cur.as_str().unwrap_or("")
}

/// The first exception of an error item, in either the `exception` or `exceptions` form.
fn first_exception(raw: &Value) -> &Value {
    if raw["exception"].is_object() {
        &raw["exception"]
    } else {
        &raw["exceptions"][0]
    }
}

const EXTENSION_SCHEMES: &[&str] = &["chrome-extension://", "moz-extension://", "safari-extension://", "safari-web-extension://", "ms-browser-extension://"];
/// Messages that come from well-known extensions and injected scripts, not the app.
const EXTENSION_MESSAGES: &[&str] = &[
    "*top.GLOBALS*",
    "*originalCreateNotification*",
    "*canvas.contentDocument*",
    "*MyApp_RemoveAllHighlights*",
    "*http://tt.epicplay.com*",
    "*Can't find variable: ZiteReader*",
    "*jigsaw is not defined*",
    "*ComboSearch is not defined*",
    "*atomicFindClose*",
    "*fb_xd_fragment*",
    "*bmi_SafeAddOnload*",
    "*EBCallBackMessageReceived*",
    "*conduitPage*",
    "*__gCrWeb*",
];

fn from_extension(raw: &Value) -> bool {
    let exc = first_exception(raw);
    let frames = exc["stacktrace"].as_array().map(|a| a.as_slice()).unwrap_or(&[]);
    let from_frames = frames.iter().any(|f| {
        let p = f["abs_path"].as_str().or(f["filename"].as_str()).unwrap_or("");
        EXTENSION_SCHEMES.iter().any(|s| p.starts_with(s))
    });
    let msg = format!("{} {}", exc["value"].as_str().unwrap_or(""), raw["message"].as_str().unwrap_or(""));
    from_frames || EXTENSION_MESSAGES.iter().any(|m| wild(m, &msg))
}

fn is_legacy_browser(ua: &str) -> bool {
    if ua.is_empty() {
        return false;
    }
    let parsed = crate::ingest::parse_ua(ua);
    let major: u32 = parsed.browser_version.parse().unwrap_or(0);
    if ua.contains("MSIE ") || ua.contains("Trident/") {
        return true;
    }
    if ua.contains("Edge/") {
        return true; // EdgeHTML (Edge 12-18); Chromium Edge says "Edg/"
    }
    match parsed.browser.as_str() {
        "Chrome" => major > 0 && major < 70,
        "Firefox" => major > 0 && major < 70,
        "Safari" => major > 0 && major < 12,
        "Opera" => major > 0 && major < 50,
        "Internet Explorer" => true,
        _ => false,
    }
}

/// The host of the page an item came from, when it says.
fn page_host(raw: &Value) -> Option<String> {
    let url = raw["url"].as_str().filter(|u| !u.is_empty()).or_else(|| raw["request"]["url"].as_str())?;
    url::Url::parse(url).ok()?.host_str().map(str::to_lowercase)
}

/// Is a web analytics event (it carries the page URL)?
fn is_web(raw: &Value) -> bool {
    raw["url"].as_str().is_some_and(|u| !u.is_empty())
}

/// Does a bot class drop this item type? Analytics (events, sessions) always; errors, spans and
/// the rest only with `web_crawlers`. Crawlers keep their original scope: web events only.
fn bot_applies(f: &Filters, ty: &str, class: crate::bots::BotClass, raw: &Value) -> bool {
    use crate::bots::BotClass;
    match ty {
        "event" => class != BotClass::Crawler || is_web(raw) || f.web_crawlers,
        "session" => class != BotClass::Crawler || f.web_crawlers,
        _ => f.web_crawlers,
    }
}

/// The bot reason for a request, if its class is on and the UA isn't allowed.
pub fn bot_reason(f: &Filters, ctx: &RequestCtx) -> Option<crate::bots::BotClass> {
    if !f.allowed_user_agents.is_empty() && !ctx.user_agent.is_empty() && wild_any(&f.allowed_user_agents, &ctx.user_agent) {
        return None;
    }
    crate::bots::classify(&ctx.user_agent, &ctx.automation).filter(|c| f.bots.enabled(*c))
}

/// Reasons that `bots_report_only` turns into counts instead of drops. Crawlers were always
/// dropped before, so they stay dropped.
fn report_only_reason(reason: &str) -> bool {
    reason.starts_with("bot_") || matches!(reason, "hostname" | "preview_deployment" | "user_agent")
}

/// Reasons worth keeping a sample of, to spot a wrong rule.
fn sampled_reason(reason: &str) -> bool {
    report_only_reason(reason) || reason == "web_crawler"
}

fn is_localhost(raw: &Value, ctx: &RequestCtx) -> bool {
    if ctx.ip.map(|ip| ip.is_loopback()).unwrap_or(false) {
        return true;
    }
    let url = raw["url"].as_str().filter(|u| !u.is_empty()).or_else(|| raw["request"]["url"].as_str()).unwrap_or("");
    match url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_lowercase)) {
        Some(h) => h == "localhost" || h == "127.0.0.1" || h == "[::1]" || h == "::1" || h.ends_with(".localhost"),
        None => false,
    }
}

/// Inbound filters, in the order they are checked. Returns the reason for a dropped item.
pub fn filter_reason(c: &Compiled, ty: &str, raw: &Value, ctx: &RequestCtx) -> Option<&'static str> {
    let f = &c.settings.filters;
    let release = raw["release"].as_str().unwrap_or("");
    if !f.releases.is_empty() && !release.is_empty() && wild_any(&f.releases, release) {
        return Some("release");
    }
    if !f.environments.is_empty() {
        let env = raw["environment"].as_str().filter(|e| !e.is_empty()).unwrap_or("production");
        if wild_any(&f.environments, env) {
            return Some("environment");
        }
    }
    if !c.ranges.is_empty() {
        if let Some(ip) = ctx.ip {
            if c.ranges.iter().any(|r| r.contains(ip)) {
                return Some("ip_range");
            }
        }
    }
    if f.localhost && is_localhost(raw, ctx) {
        return Some("localhost");
    }
    if let Some(host) = page_host(raw) {
        if !f.allowed_hostnames.is_empty() && !wild_any(&f.allowed_hostnames, &host) {
            return Some("hostname");
        }
        if !f.blocked_hostnames.is_empty() && wild_any(&f.blocked_hostnames, &host) {
            return Some("hostname");
        }
        if f.preview_deployments && crate::bots::is_preview_host(&host) {
            return Some("preview_deployment");
        }
    }
    let ua_allowed = !f.allowed_user_agents.is_empty() && !ctx.user_agent.is_empty() && wild_any(&f.allowed_user_agents, &ctx.user_agent);
    if !ua_allowed && !f.blocked_user_agents.is_empty() && !ctx.user_agent.is_empty() && wild_any(&f.blocked_user_agents, &ctx.user_agent) {
        return Some("user_agent");
    }
    if f.legacy_browsers && is_legacy_browser(&ctx.user_agent) {
        return Some("legacy_browser");
    }
    if let Some(class) = bot_reason(f, ctx) {
        if bot_applies(f, ty, class, raw) {
            return Some(class.reason());
        }
    }
    if ty == "error" {
        let exc = first_exception(raw);
        let ty_name = exc["type"].as_str().unwrap_or("");
        if !f.error_types.is_empty() && !ty_name.is_empty() && wild_any(&f.error_types, ty_name) {
            return Some("error_type");
        }
        if !f.error_messages.is_empty() {
            let value = exc["value"].as_str().unwrap_or("");
            let message = raw["message"].as_str().unwrap_or("");
            let full = if ty_name.is_empty() { value.to_string() } else { format!("{ty_name}: {value}") };
            if [value, message, full.as_str()].iter().any(|m| !m.is_empty() && wild_any(&f.error_messages, m)) {
                return Some("error_message");
            }
        }
        if f.browser_extensions && from_extension(raw) {
            return Some("browser_extension");
        }
    }
    None
}

/// The key that decides sampling, so related items are kept or dropped together: a whole trace
/// for spans, a whole session or person for analytics events.
fn sample_key(ty: &str, raw: &Value) -> Option<String> {
    let pick = |keys: &[&str]| keys.iter().map(|k| str_at(raw, &[k])).find(|v| !v.is_empty()).map(String::from);
    match ty {
        "span" => pick(&["trace_id"]),
        "event" => pick(&["session_id", "anon_id", "user_id"]),
        _ => pick(&["trace_id", "event_id"]),
    }
}

/// Is the item kept at this sample rate? Deterministic for a given key.
pub fn sampled_in(rate: f64, key: Option<&str>) -> bool {
    if rate >= 1.0 {
        return true;
    }
    if rate <= 0.0 {
        return false;
    }
    let bucket = match key {
        Some(k) => {
            let h = Sha256::digest(k.as_bytes());
            u32::from_be_bytes([h[0], h[1], h[2], h[3]])
        }
        None => uuid::Uuid::new_v4().as_u128() as u32,
    };
    (bucket as f64) < rate * (u32::MAX as f64 + 1.0)
}

#[derive(Debug, Default, Clone)]
struct SpikeState {
    minute: i64,
    count: u64,
    baseline: f64,
    alerted_at: i64,
}

static SPIKES: Lazy<Mutex<HashMap<(String, String), SpikeState>>> = Lazy::new(Default::default);

/// Count one item against the spike cap. Returns (allowed, alert payload if this item started a spike).
fn spike_take(project_id: &str, ty: &str, sp: &SpikeProtection, now: i64) -> (bool, Option<(u64, f64)>) {
    let minute = now / 60_000;
    let mut map = SPIKES.lock().unwrap();
    let st = map.entry((project_id.to_string(), ty.to_string())).or_default();
    if st.minute != minute {
        if st.minute > 0 {
            // Fold the finished minute into the baseline, then decay for any idle minutes.
            st.baseline = if st.baseline == 0.0 { st.count as f64 } else { st.baseline * (1.0 - BASELINE_ALPHA) + st.count as f64 * BASELINE_ALPHA };
            let idle = (minute - st.minute - 1).clamp(0, 24 * 60) as i32;
            st.baseline *= (1.0 - BASELINE_ALPHA).powi(idle);
        }
        st.minute = minute;
        st.count = 0;
    }
    let cap = (sp.multiplier * st.baseline).max(sp.min_per_minute as f64) as u64;
    if st.count >= cap {
        let alert = if now - st.alerted_at > SPIKE_ALERT_COOLDOWN_MS {
            st.alerted_at = now;
            Some((cap, st.baseline))
        } else {
            None
        };
        return (false, alert);
    }
    st.count += 1;
    (true, None)
}

/// Decide what happens to one item: filters, then sampling, then spike protection.
pub fn decide(state: &AppState, project: &ProjectInfo, c: &Compiled, ty: &str, raw: &Value, ctx: &RequestCtx) -> Outcome {
    if let Some(reason) = filter_reason(c, ty, raw, ctx) {
        if sampled_reason(reason) {
            remember(&project.id, ty, reason, ctx, page_host(raw).as_deref().unwrap_or(""));
        }
        if c.settings.filters.bots_report_only && report_only_reason(reason) {
            record(&project.id, ty, "report_only", reason, 1);
        } else {
            return Outcome::Filtered(reason);
        }
    }
    if let Some(rate) = c.settings.sample_rates.get(ty) {
        if !sampled_in(*rate, sample_key(ty, raw).as_deref()) {
            return Outcome::Sampled;
        }
    }
    let sp = &c.settings.spike_protection;
    if sp.enabled && ty != "session" && ty != "feedback" {
        let (ok, alert) = spike_take(&project.id, ty, sp, now_ms());
        if let Some((cap, baseline)) = alert {
            crate::alerts::notify_ingest_spike(state, project, ty, cap, baseline);
        }
        if !ok {
            return Outcome::Spike;
        }
    }
    Outcome::Keep
}

/// Should a replay segment be refused as coming from a bot? Returns the reason.
pub fn replay_filter(project_id: &str, c: &Compiled, ctx: &RequestCtx) -> Option<&'static str> {
    let f = &c.settings.filters;
    let ua_allowed = !f.allowed_user_agents.is_empty() && !ctx.user_agent.is_empty() && wild_any(&f.allowed_user_agents, &ctx.user_agent);
    let reason = if !ua_allowed && !f.blocked_user_agents.is_empty() && !ctx.user_agent.is_empty() && wild_any(&f.blocked_user_agents, &ctx.user_agent) {
        "user_agent"
    } else {
        bot_reason(f, ctx)?.reason()
    };
    remember(project_id, "replay", reason, ctx, "");
    if f.bots_report_only && report_only_reason(reason) {
        record(project_id, "replay", "report_only", reason, 1);
        return None;
    }
    record(project_id, "replay", "filtered", reason, 1);
    Some(reason)
}

// ---------------------------------------------------------------------------
// Recently dropped user agents (per server, in memory)
// ---------------------------------------------------------------------------

const RECENT_PER_PROJECT: usize = 20;
const RECENT_MAX_PROJECTS: usize = 10_000;

#[derive(Debug, Clone, Serialize)]
struct RecentDrop {
    time: String,
    item_type: String,
    reason: &'static str,
    user_agent: String,
    host: String,
}

static RECENT: Lazy<Mutex<HashMap<String, std::collections::VecDeque<RecentDrop>>>> = Lazy::new(Default::default);

fn remember(project_id: &str, ty: &str, reason: &'static str, ctx: &RequestCtx, host: &str) {
    let mut ua: String = ctx.user_agent.chars().take(300).collect();
    if !ctx.automation.is_empty() {
        ua = format!("{ua} [sdk: {}]", ctx.automation);
    }
    let entry = RecentDrop { time: iso_time(now_ms()), item_type: ty.chars().take(32).collect(), reason, user_agent: ua, host: host.chars().take(255).collect() };
    let mut map = RECENT.lock().unwrap();
    if !map.contains_key(project_id) && map.len() >= RECENT_MAX_PROJECTS {
        return;
    }
    let q = map.entry(project_id.to_string()).or_default();
    // Many items of one batch share a UA: keep the sample varied.
    if q.back().is_some_and(|l| l.user_agent == entry.user_agent && l.reason == entry.reason && l.host == entry.host) {
        q.back_mut().unwrap().time = entry.time;
        return;
    }
    if q.len() >= RECENT_PER_PROJECT {
        q.pop_front();
    }
    q.push_back(entry);
}

fn recent(project_id: &str) -> Vec<RecentDrop> {
    RECENT.lock().unwrap().get(project_id).map(|q| q.iter().rev().cloned().collect()).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Outcome counters
// ---------------------------------------------------------------------------

type OutcomeKey = (String, String, &'static str, &'static str);
static OUTCOMES: Lazy<Mutex<HashMap<OutcomeKey, u64>>> = Lazy::new(Default::default);

/// Count `n` items of a type with an outcome (`accepted`, `filtered`, `sampled`, `spike`,
/// `rate_limited`, `invalid`) and an optional reason.
pub fn record(project_id: &str, ty: &str, outcome: &'static str, reason: &'static str, n: u64) {
    if n == 0 {
        return;
    }
    let ty = if ty.is_empty() || ty.len() > 32 { "unknown" } else { ty };
    *OUTCOMES.lock().unwrap().entry((project_id.to_string(), ty.to_string(), outcome, reason)).or_default() += n;
}

pub fn record_outcome(project_id: &str, ty: &str, o: Outcome) {
    match o {
        Outcome::Keep => record(project_id, ty, "accepted", "", 1),
        Outcome::Filtered(r) => record(project_id, ty, "filtered", r, 1),
        Outcome::Sampled => record(project_id, ty, "sampled", "", 1),
        Outcome::Spike => record(project_id, ty, "spike", "", 1),
    }
}

#[derive(Serialize)]
struct OutcomeRow {
    timestamp: String,
    project_id: String,
    item_type: String,
    outcome: String,
    reason: String,
    n: u64,
}

/// Write the counters to ClickHouse every 10 seconds.
pub fn spawn_flusher(state: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(10));
        loop {
            tick.tick().await;
            flush(&state).await;
        }
    });
}

pub async fn flush(state: &AppState) {
    let drained: Vec<(OutcomeKey, u64)> = OUTCOMES.lock().unwrap().drain().collect();
    if drained.is_empty() {
        return;
    }
    let minute = now_ms() / 60_000 * 60_000;
    let ts = crate::util::ch_time(minute);
    let rows: Vec<OutcomeRow> = drained
        .iter()
        .map(|((p, t, o, r), n)| OutcomeRow { timestamp: ts.clone(), project_id: p.clone(), item_type: t.clone(), outcome: o.to_string(), reason: r.to_string(), n: *n })
        .collect();
    if let Err(e) = state.ch.insert("ingest_outcomes", &rows).await {
        tracing::warn!("insert ingest outcomes: {e:#}");
        // Put them back for the next try, unless ClickHouse has been down for a long time.
        let mut map = OUTCOMES.lock().unwrap();
        if map.len() < 100_000 {
            for (k, n) in drained {
                *map.entry(k).or_default() += n;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// API
// ---------------------------------------------------------------------------

async fn load(state: &AppState, project_id: &str) -> anyhow::Result<(Settings, Option<(i64, String)>)> {
    let row = sqlx::query("SELECT settings, updated_at, updated_by FROM ingest_settings WHERE project_id = $1").bind(project_id).fetch_optional(&state.db).await?;
    Ok(match row {
        Some(r) => (serde_json::from_str(&r.s("settings")).unwrap_or_default(), Some((r.i("updated_at"), r.s("updated_by")))),
        None => (Settings::default(), None),
    })
}

pub async fn get_settings(state: &AppState, p: &Principal, project: &str) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    let (settings, meta) = load(state, &proj.id).await?;
    Ok(json!({
        "project": proj.slug,
        "settings": settings,
        "updated_at": meta.as_ref().map(|m| iso_time(m.0)),
        "updated_by": meta.map(|m| m.1),
    }))
}

/// Update ingest settings. Each top-level key given (`filters`, `sample_rates`,
/// `spike_protection`) replaces that part; inside `filters` and `spike_protection` only the
/// fields given change.
pub async fn update_settings(state: &AppState, p: &Principal, project: &str, patch: &Value) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    if !p.can_write(&proj.id) {
        return Err(ApiError::forbidden());
    }
    let Some(patch) = patch.as_object() else { return Err(ApiError::bad("send an object with filters, sample_rates and/or spike_protection")) };
    let (current, _) = load(state, &proj.id).await?;
    let mut merged = serde_json::to_value(&current).map_err(anyhow::Error::from)?;
    for (k, v) in patch {
        match k.as_str() {
            "filters" | "spike_protection" => {
                let Some(obj) = v.as_object() else { return Err(ApiError::bad(format!("`{k}` must be an object"))) };
                for (fk, fv) in obj {
                    merged[k][fk] = fv.clone();
                }
            }
            "sample_rates" => merged[k] = v.clone(),
            other => return Err(ApiError::bad(format!("unknown setting `{other}`: use filters, sample_rates or spike_protection"))),
        }
    }
    let settings: Settings = serde_json::from_value(merged).map_err(|e| ApiError::bad(format!("invalid ingest settings: {e}")))?;
    settings.validate().map_err(ApiError::bad)?;
    sqlx::query(
        "INSERT INTO ingest_settings (project_id, settings, updated_at, updated_by) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (project_id) DO UPDATE SET settings = excluded.settings, updated_at = excluded.updated_at, updated_by = excluded.updated_by",
    )
    .bind(&proj.id)
    .bind(serde_json::to_string(&settings).map_err(anyhow::Error::from)?)
    .bind(now_ms())
    .bind(p.label())
    .execute(&state.db)
    .await?;
    CACHE.write().unwrap().remove(&proj.id);
    crate::auth::audit(state, &p.label(), "update_ingest_settings", &proj.id, &serde_json::to_string(patch).unwrap_or_default()).await;
    Ok(json!({"project": proj.slug, "settings": settings, "note": "Applies to items received from now on (within 30 seconds on every server)."}))
}

/// Accepted and dropped items per type and outcome in a window, optionally over time.
pub async fn stats(state: &AppState, p: &Principal, project: &str, since: Option<&str>, until: Option<&str>, interval: Option<&str>) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    let now = now_ms();
    let from = crate::util::parse_time_expr(since.unwrap_or("24h"), now).ok_or_else(|| ApiError::bad("bad `since`"))?;
    let to = match until {
        Some(u) => crate::util::parse_time_expr(u, now).ok_or_else(|| ApiError::bad("bad `until`"))?,
        None => now,
    };
    let params = [("p", proj.id.clone()), ("from", (from / 1000).to_string()), ("to", (to / 1000).to_string())];
    let totals = state
        .ch
        .query(
            "SELECT item_type, outcome, reason, sum(n) AS items FROM ingest_outcomes \
             WHERE project_id = {p:String} AND timestamp >= toDateTime({from:Int64}) AND timestamp < toDateTime({to:Int64}) \
             GROUP BY item_type, outcome, reason ORDER BY items DESC FORMAT JSON",
            &params,
        )
        .await?;
    let num = |v: &Value| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0);
    let mut by_type: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
    let mut reasons: Vec<Value> = Vec::new();
    for r in &totals {
        let ty = r["item_type"].as_str().unwrap_or("").to_string();
        let outcome = r["outcome"].as_str().unwrap_or("").to_string();
        let n = num(&r["items"]);
        *by_type.entry(ty.clone()).or_default().entry(outcome.clone()).or_default() += n;
        if !r["reason"].as_str().unwrap_or("").is_empty() {
            reasons.push(json!({"item_type": ty, "outcome": outcome, "reason": r["reason"], "items": n}));
        }
    }
    let mut out = json!({
        "project": proj.slug,
        "since": iso_time(from),
        "until": iso_time(to),
        "by_type": by_type,
        "dropped_by_reason": reasons,
        "recent_filtered": recent(&proj.id),
        "note": "Outcomes: accepted, filtered (inbound filters), sampled, spike (spike protection), rate_limited, invalid, report_only (would have been filtered; bots_report_only is on). Filter reasons for bots: bot_automation, bot_preview_renderer, bot_performance_audit, bot_link_unfurler, bot_monitor, web_crawler; and hostname, preview_deployment, user_agent. recent_filtered is a sample of the latest bot, hostname and user agent drops seen by this server (newest first). Counts are written every 10 seconds.",
    });
    if let Some(iv) = interval {
        let secs = crate::timeseries::parse_interval(Some(iv), from, to)?.seconds();
        let series = state
            .ch
            .query(
                &format!(
                    "SELECT toUnixTimestamp(toStartOfInterval(timestamp, INTERVAL {secs} SECOND)) AS t, item_type, outcome, sum(n) AS items FROM ingest_outcomes \
                     WHERE project_id = {{p:String}} AND timestamp >= toDateTime({{from:Int64}}) AND timestamp < toDateTime({{to:Int64}}) \
                     GROUP BY t, item_type, outcome ORDER BY t FORMAT JSON"
                ),
                &params,
            )
            .await?;
        out["series"] = Value::Array(
            series
                .iter()
                .map(|r| json!({"time": iso_time(num(&r["t"]) as i64 * 1000), "item_type": r["item_type"], "outcome": r["outcome"], "items": num(&r["items"])}))
                .collect(),
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::IpAddr;

    fn ctx(ip: &str, ua: &str) -> RequestCtx {
        RequestCtx { ip: ip.parse::<IpAddr>().ok(), user_agent: ua.into(), country: String::new(), sdk: Default::default(), automation: String::new() }
    }

    fn compiled(s: Settings) -> Compiled {
        let ranges = s.validate().unwrap();
        Compiled { settings: s, ranges }
    }

    #[test]
    fn filters_match_release_message_type_and_ranges() {
        let c = compiled(Settings {
            filters: Filters {
                releases: vec!["1.0.*".into()],
                error_messages: vec!["*ResizeObserver loop*".into()],
                error_types: vec!["ChunkLoadError".into()],
                ip_ranges: vec!["10.0.0.0/8".into()],
                ..Default::default()
            },
            ..Default::default()
        });
        let c0 = ctx("203.0.113.5", "");
        assert_eq!(filter_reason(&c, "error", &json!({"release": "1.0.3", "message": "x"}), &c0), Some("release"));
        assert_eq!(filter_reason(&c, "error", &json!({"release": "2.0.0", "message": "ResizeObserver loop limit exceeded"}), &c0), Some("error_message"));
        assert_eq!(filter_reason(&c, "error", &json!({"exceptions": [{"type": "ChunkLoadError", "value": "x"}]}), &c0), Some("error_type"));
        assert_eq!(filter_reason(&c, "event", &json!({"name": "x"}), &ctx("10.1.2.3", "")), Some("ip_range"));
        assert_eq!(filter_reason(&c, "error", &json!({"release": "2.0.0", "message": "fine"}), &c0), None);
    }

    #[test]
    fn localhost_legacy_and_extensions() {
        let c = compiled(Settings { filters: Filters { localhost: true, legacy_browsers: true, browser_extensions: true, ..Default::default() }, ..Default::default() });
        let public = ctx("203.0.113.5", "");
        assert_eq!(filter_reason(&c, "event", &json!({"url": "http://localhost:3000/x"}), &public), Some("localhost"));
        assert_eq!(filter_reason(&c, "event", &json!({}), &ctx("127.0.0.1", "")), Some("localhost"));
        let ie = ctx("203.0.113.5", "Mozilla/5.0 (Windows NT 6.1; Trident/7.0; rv:11.0) like Gecko");
        assert_eq!(filter_reason(&c, "error", &json!({"message": "m"}), &ie), Some("legacy_browser"));
        let modern = ctx("203.0.113.5", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36");
        assert_eq!(filter_reason(&c, "error", &json!({"message": "m"}), &modern), None);
        let ext = json!({"exception": {"type": "TypeError", "value": "x", "stacktrace": [{"function": "f", "abs_path": "chrome-extension://abc/content.js"}]}});
        assert_eq!(filter_reason(&c, "error", &ext, &modern), Some("browser_extension"));
    }

    const HEADLESS: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/131.0.0.0 Safari/537.36";
    const GOOGLEBOT: &str = "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)";
    const CHROME: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

    #[test]
    fn bots_drop_analytics_by_default_and_errors_only_with_web_crawlers() {
        let c = compiled(Settings::default());
        let pv = json!({"type": "event", "name": "pageview", "url": "https://kunveno.io/"});
        assert_eq!(filter_reason(&c, "event", &pv, &ctx("203.0.113.5", HEADLESS)), Some("bot_automation"));
        assert_eq!(filter_reason(&c, "session", &json!({"session_id": "s"}), &ctx("203.0.113.5", HEADLESS)), Some("bot_automation"));
        assert_eq!(filter_reason(&c, "event", &pv, &ctx("203.0.113.5", GOOGLEBOT)), Some("web_crawler"));
        // Crawlers keep their old scope: web events only.
        assert_eq!(filter_reason(&c, "session", &json!({"session_id": "s"}), &ctx("203.0.113.5", GOOGLEBOT)), None);
        assert_eq!(filter_reason(&c, "event", &pv, &ctx("203.0.113.5", CHROME)), None);
        let err = json!({"message": "boom", "url": "https://kunveno.io/"});
        assert_eq!(filter_reason(&c, "error", &err, &ctx("203.0.113.5", HEADLESS)), None);
        // The SDK's own report counts even with a normal UA.
        let mut auto = ctx("203.0.113.5", CHROME);
        auto.automation = "webdriver".into();
        assert_eq!(filter_reason(&c, "event", &pv, &auto), Some("bot_automation"));

        let c = compiled(Settings { filters: Filters { web_crawlers: true, ..Default::default() }, ..Default::default() });
        assert_eq!(filter_reason(&c, "error", &err, &ctx("203.0.113.5", HEADLESS)), Some("bot_automation"));
        assert_eq!(filter_reason(&c, "span", &json!({"trace_id": "t"}), &ctx("203.0.113.5", GOOGLEBOT)), Some("web_crawler"));
    }

    #[test]
    fn bot_switches_and_allowed_user_agents() {
        let mut f = Filters::default();
        f.bots.automation = false;
        let c = compiled(Settings { filters: f, ..Default::default() });
        let pv = json!({"url": "https://kunveno.io/"});
        assert_eq!(filter_reason(&c, "event", &pv, &ctx("203.0.113.5", HEADLESS)), None);
        assert_eq!(filter_reason(&c, "event", &pv, &ctx("203.0.113.5", GOOGLEBOT)), Some("web_crawler"));
        let c = compiled(Settings { filters: Filters { allowed_user_agents: vec!["*MySyntheticTest*".into()], ..Default::default() }, ..Default::default() });
        assert_eq!(filter_reason(&c, "event", &pv, &ctx("203.0.113.5", &format!("{HEADLESS} MySyntheticTest/1"))), None);
        // A partial `bots` object keeps the other classes on.
        let s: Settings = serde_json::from_value(json!({"filters": {"bots": {"monitor": false}}})).unwrap();
        assert!(!s.filters.bots.monitor && s.filters.bots.automation && s.filters.bots.crawler);
        // Settings saved before this field existed keep every class on.
        let s: Settings = serde_json::from_value(json!({"filters": {"localhost": true}})).unwrap();
        assert_eq!(s.filters.bots, crate::bots::BotSwitches::default());
    }

    #[test]
    fn hostname_and_user_agent_rules() {
        let c = compiled(Settings {
            filters: Filters {
                allowed_hostnames: vec!["jarnvidr.hellsoft.se".into(), "*.hellsoft.se".into()],
                blocked_user_agents: vec!["*MyRenderer/*".into()],
                ..Default::default()
            },
            ..Default::default()
        });
        let real = ctx("203.0.113.5", CHROME);
        assert_eq!(filter_reason(&c, "event", &json!({"url": "https://jarnvidr.hellsoft.se/play"}), &real), None);
        assert_eq!(filter_reason(&c, "event", &json!({"url": "https://jarnvidr.pages.dev/"}), &real), Some("hostname"));
        assert_eq!(filter_reason(&c, "error", &json!({"message": "m", "request": {"url": "https://jarnvidr.pages.dev/x"}}), &real), Some("hostname"));
        // Items without a page URL (backend, mobile) are not affected.
        assert_eq!(filter_reason(&c, "error", &json!({"message": "m"}), &real), None);
        assert_eq!(filter_reason(&c, "event", &json!({"url": "https://jarnvidr.hellsoft.se/"}), &ctx("203.0.113.5", "Mozilla/5.0 MyRenderer/2.0")), Some("user_agent"));

        let c = compiled(Settings { filters: Filters { blocked_hostnames: vec!["*.netlify.app".into()], preview_deployments: true, ..Default::default() }, ..Default::default() });
        assert_eq!(filter_reason(&c, "event", &json!({"url": "https://kunveno.netlify.app/"}), &real), Some("hostname"));
        let c = compiled(Settings { filters: Filters { preview_deployments: true, ..Default::default() }, ..Default::default() });
        assert_eq!(filter_reason(&c, "event", &json!({"url": "https://deploy-preview-7--kunveno.netlify.app/"}), &real), Some("preview_deployment"));
        assert_eq!(filter_reason(&c, "event", &json!({"url": "https://kunveno.netlify.app/"}), &real), None);
    }

    #[test]
    fn report_only_and_recent_sample() {
        let c = compiled(Settings { filters: Filters { bots_report_only: true, ..Default::default() }, ..Default::default() });
        let pid = "p-report-only";
        let pv = json!({"url": "https://kunveno.io/"});
        let mut seen = std::collections::HashSet::new();
        for (ua, want) in [(HEADLESS, None), (GOOGLEBOT, Some("web_crawler"))] {
            let reason = filter_reason(&c, "event", &pv, &ctx("203.0.113.5", ua)).unwrap();
            seen.insert(reason);
            remember(pid, "event", reason, &ctx("203.0.113.5", ua), "kunveno.io");
            let dropped = !(c.settings.filters.bots_report_only && report_only_reason(reason));
            assert_eq!(dropped.then_some(reason), want, "{ua}");
        }
        let r = recent(pid);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].reason, "web_crawler");
        assert_eq!(r[1].reason, "bot_automation");
        // Repeats of the same UA fold into one entry.
        remember(pid, "event", "web_crawler", &ctx("203.0.113.5", GOOGLEBOT), "kunveno.io");
        assert_eq!(recent(pid).len(), 2);
        for i in 0..30 {
            remember(pid, "event", "user_agent", &ctx("203.0.113.5", &format!("ua-{i}")), "");
        }
        assert_eq!(recent(pid).len(), RECENT_PER_PROJECT);
    }

    #[test]
    fn replay_filter_refuses_bots() {
        let c = compiled(Settings::default());
        assert_eq!(replay_filter("p-replay", &c, &ctx("203.0.113.5", HEADLESS)), Some("bot_automation"));
        assert_eq!(replay_filter("p-replay", &c, &ctx("203.0.113.5", CHROME)), None);
        let c = compiled(Settings { filters: Filters { bots_report_only: true, ..Default::default() }, ..Default::default() });
        assert_eq!(replay_filter("p-replay", &c, &ctx("203.0.113.5", HEADLESS)), None);
    }

    #[test]
    fn sampling_is_deterministic_per_key() {
        assert!(sampled_in(1.0, None));
        assert!(!sampled_in(0.0, Some("t")));
        let kept = (0..2000).filter(|i| sampled_in(0.25, Some(&format!("trace-{i}")))).count();
        assert!((350..650).contains(&kept), "{kept}");
        for i in 0..50 {
            let k = format!("trace-{i}");
            assert_eq!(sampled_in(0.5, Some(&k)), sampled_in(0.5, Some(&k)));
        }
    }

    #[test]
    fn spike_protection_caps_at_min_then_tracks_baseline() {
        let sp = SpikeProtection { enabled: true, multiplier: 10.0, min_per_minute: 20 };
        let t0 = 1_000 * 60_000;
        let allowed = (0..30).filter(|_| spike_take("p-spike", "error", &sp, t0).0).count();
        assert_eq!(allowed, 20);
        // An hour at about 10 a minute sets the baseline; a burst is cut at 10x that.
        for m in 1..60 {
            for _ in 0..10 {
                spike_take("p-spike", "error", &sp, t0 + m * 60_000);
            }
        }
        let allowed = (0..500).filter(|_| spike_take("p-spike", "error", &sp, t0 + 61 * 60_000).0).count();
        assert!((100..=150).contains(&allowed), "{allowed}");
        // After a long quiet spell the floor applies again.
        let allowed = (0..100).filter(|_| spike_take("p-spike", "error", &sp, t0 + 2000 * 60_000).0).count();
        assert_eq!(allowed, 20);
    }

    #[test]
    fn validation() {
        let mut s = Settings::default();
        s.sample_rates.insert("session".into(), 0.5);
        assert!(s.validate().is_err());
        let mut s = Settings::default();
        s.sample_rates.insert("span".into(), 1.5);
        assert!(s.validate().is_err());
        let mut s = Settings::default();
        s.filters.ip_ranges = vec!["nope".into()];
        assert!(s.validate().is_err());
        let mut s = Settings::default();
        s.filters.allowed_hostnames = vec!["  ".into()];
        assert!(s.validate().is_err());
        let mut s = Settings::default();
        s.sample_rates.insert("span".into(), 0.1);
        assert!(s.validate().is_ok());
    }
}
