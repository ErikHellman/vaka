//! AI agent and MCP server monitoring.
//!
//! Spans that follow the OpenTelemetry GenAI semantic conventions (`gen_ai.*`) or the MCP
//! conventions (`mcp.method.name`, `mcp.session.id`) get dedicated columns at ingest, whether
//! they arrive over OTLP or as native span items. On top of them: agent runs (one run per
//! trace), a readable run transcript, tool failures, token usage and cost, and an MCP server
//! summary. Prompt and completion text is dropped at ingest unless the project opts in.

use crate::auth::{ApiError, Principal};
use crate::db::RowExt;
use crate::perf::{where_for, PerfParams};
use crate::query::{project_for, QResult};
use crate::state::{AppState, ProjectInfo};
use crate::util::{iso_time, now_ms, truncate};
use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Json, Router};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::RwLock;

// ---------------------------------------------------------------------------
// Ingest
// ---------------------------------------------------------------------------

/// The AI columns of a `spans` row (flattened into `SpanRow`).
#[derive(Debug, Default, Serialize, Clone, PartialEq)]
pub struct AiCols {
    pub ai_operation: String,
    pub ai_provider: String,
    pub ai_model: String,
    pub ai_input_tokens: u64,
    pub ai_output_tokens: u64,
    pub ai_cached_tokens: u64,
    pub ai_tool: String,
    pub ai_agent: String,
    pub ai_conversation: String,
    pub mcp_method: String,
    pub mcp_target: String,
    pub mcp_session: String,
}

impl AiCols {
    pub fn is_ai(&self) -> bool {
        !self.ai_operation.is_empty() || !self.mcp_method.is_empty()
    }
}

fn text(a: &BTreeMap<String, Value>, keys: &[&str]) -> String {
    for k in keys {
        let s = match a.get(*k) {
            Some(Value::String(s)) => s.trim().to_string(),
            Some(Value::Number(n)) => n.to_string(),
            Some(Value::Array(v)) => v.first().map(crate::models::value_to_string).unwrap_or_default(),
            _ => String::new(),
        };
        if !s.is_empty() {
            return s;
        }
    }
    String::new()
}

fn count(a: &BTreeMap<String, Value>, keys: &[&str]) -> u64 {
    for k in keys {
        let n = match a.get(*k) {
            Some(Value::Number(n)) => n.as_u64().or_else(|| n.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)),
            Some(Value::String(s)) => s.trim().parse::<u64>().ok(),
            _ => None,
        };
        if let Some(n) = n {
            return n;
        }
    }
    0
}

/// Read GenAI and MCP attributes. `name` and `kind` are the span's own.
pub fn extract(a: &BTreeMap<String, Value>, name: &str) -> AiCols {
    let mut c = AiCols {
        ai_operation: text(a, &["gen_ai.operation.name", "llm.request.type"]).to_lowercase(),
        ai_provider: text(a, &["gen_ai.provider.name", "gen_ai.system"]).to_lowercase(),
        ai_model: text(a, &["gen_ai.response.model", "gen_ai.request.model", "llm.response.model", "llm.request.model", "ai.model.id"]),
        ai_input_tokens: count(a, &["gen_ai.usage.input_tokens", "gen_ai.usage.prompt_tokens", "llm.usage.prompt_tokens", "ai.usage.promptTokens", "ai.usage.inputTokens"]),
        ai_output_tokens: count(a, &["gen_ai.usage.output_tokens", "gen_ai.usage.completion_tokens", "llm.usage.completion_tokens", "ai.usage.completionTokens", "ai.usage.outputTokens"]),
        ai_cached_tokens: count(a, &["gen_ai.usage.cache_read.input_tokens", "gen_ai.usage.cache_read_input_tokens", "gen_ai.usage.cached_tokens", "ai.usage.cachedInputTokens"]),
        ai_tool: text(a, &["gen_ai.tool.name", "mcp.tool.name", "ai.toolCall.name"]),
        ai_agent: text(a, &["gen_ai.agent.name", "gen_ai.agent.id"]),
        ai_conversation: text(a, &["gen_ai.conversation.id"]),
        mcp_method: text(a, &["mcp.method.name"]),
        mcp_target: String::new(),
        mcp_session: text(a, &["mcp.session.id"]),
    };
    if c.mcp_method.is_empty() && text(a, &["rpc.system"]).eq_ignore_ascii_case("mcp") {
        c.mcp_method = text(a, &["rpc.method"]);
    }
    if c.ai_operation == "completion" {
        c.ai_operation = "text_completion".into();
    }
    if !c.mcp_method.is_empty() {
        if c.mcp_method == "tools/call" {
            if c.ai_tool.is_empty() {
                // Span names follow `{mcp.method.name} {target}`.
                c.ai_tool = name.strip_prefix("tools/call").map(str::trim).unwrap_or("").to_string();
            }
            if c.ai_operation.is_empty() {
                c.ai_operation = "execute_tool".into();
            }
            c.mcp_target = c.ai_tool.clone();
        } else {
            c.mcp_target = text(a, &["mcp.resource.uri", "gen_ai.prompt.name"]);
            if c.mcp_target.is_empty() {
                c.mcp_target = name.strip_prefix(c.mcp_method.as_str()).map(str::trim).unwrap_or("").to_string();
            }
        }
    }
    if c.ai_operation.is_empty() && !c.ai_model.is_empty() {
        c.ai_operation = "chat".into();
    }
    if c.ai_operation.is_empty() && !c.ai_tool.is_empty() {
        c.ai_operation = "execute_tool".into();
    }
    c.ai_operation = truncate(&c.ai_operation, 32);
    c.ai_provider = truncate(&c.ai_provider, 64);
    c.ai_model = truncate(&c.ai_model, 128);
    c.ai_tool = truncate(&c.ai_tool, 200);
    c.ai_agent = truncate(&c.ai_agent, 200);
    c.ai_conversation = truncate(&c.ai_conversation, 200);
    c.mcp_method = truncate(&c.mcp_method, 64);
    c.mcp_target = truncate(&c.mcp_target, 300);
    c.mcp_session = truncate(&c.mcp_session, 128);
    c
}

/// The op to store for an AI span that came without one.
pub fn default_op(c: &AiCols, kind: &str) -> Option<String> {
    if !c.mcp_method.is_empty() {
        return Some(if kind == "client" { "mcp.client" } else { "mcp.server" }.into());
    }
    if !c.ai_operation.is_empty() {
        return Some(format!("gen_ai.{}", c.ai_operation));
    }
    None
}

/// Attributes that carry prompts, completions, tool arguments or tool results.
pub fn is_content_key(k: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "gen_ai.prompt",
        "gen_ai.completion",
        "gen_ai.input.messages",
        "gen_ai.output.messages",
        "gen_ai.system_instructions",
        "gen_ai.tool.call.arguments",
        "gen_ai.tool.call.result",
        "gen_ai.tool.definitions",
        "llm.prompts",
        "llm.completions",
        "traceloop.entity.input",
        "traceloop.entity.output",
        "input.value",
        "output.value",
        "ai.prompt",
        "ai.response.text",
        "ai.response.object",
        "ai.response.toolCalls",
        "ai.toolCall.args",
        "ai.toolCall.result",
        "mcp.request.argument",
        "mcp.response",
    ];
    // gen_ai.prompt.name is the name of an MCP prompt, not prompt text.
    k != "gen_ai.prompt.name" && PREFIXES.iter().any(|p| k == *p || (k.starts_with(p) && k[p.len()..].starts_with('.')))
}

/// Max stored characters of one content attribute (when the project captures content).
pub const CONTENT_MAX: usize = 4000;

/// Span attributes as stored: content dropped unless the project captures it, then scrubbed
/// and truncated.
pub fn span_attributes(project: &ProjectInfo, attrs: &BTreeMap<String, Value>) -> BTreeMap<String, String> {
    let capture = settings_cached(&project.id).capture_content;
    let scrubber = crate::scrub::Scrubber::new(&project.scrub_fields);
    attrs
        .iter()
        .filter(|(k, _)| capture || !is_content_key(k))
        .take(64)
        .map(|(k, v)| {
            let s = crate::models::value_to_string(v);
            let s = if is_content_key(k) { scrubber.scrub_str(&truncate(&s, CONTENT_MAX)) } else { truncate(&s, 1024) };
            (truncate(k, 128), s)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Settings: content capture and model prices
// ---------------------------------------------------------------------------

/// USD per million tokens.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    /// Cached (cache-read) input tokens; defaults to `input`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct AiSettings {
    pub capture_content: bool,
    pub prices: BTreeMap<String, Price>,
}

static SETTINGS: Lazy<RwLock<HashMap<String, AiSettings>>> = Lazy::new(|| RwLock::new(HashMap::new()));

/// Instance-wide default prices from `VAKA_AI_PRICES` (JSON: {"model": {"input": 3, "output": 15}}).
static ENV_PRICES: Lazy<BTreeMap<String, Price>> = Lazy::new(|| {
    let raw = std::env::var("VAKA_AI_PRICES").unwrap_or_default();
    if raw.trim().is_empty() {
        return BTreeMap::new();
    }
    match parse_prices(&raw) {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("ignoring VAKA_AI_PRICES: {e}");
            BTreeMap::new()
        }
    }
});

fn parse_prices(raw: &str) -> Result<BTreeMap<String, Price>, String> {
    let m: BTreeMap<String, Price> = serde_json::from_str(raw).map_err(|e| format!("prices must be {{\"model\": {{\"input\": n, \"output\": n, \"cached_input\"?: n}}}}: {e}"))?;
    validate_prices(m)
}

fn validate_prices(m: BTreeMap<String, Price>) -> Result<BTreeMap<String, Price>, String> {
    if m.len() > 500 {
        return Err("at most 500 model prices".into());
    }
    let mut out = BTreeMap::new();
    for (k, p) in m {
        let ok = |v: f64| v.is_finite() && (0.0..=1_000_000.0).contains(&v);
        if !ok(p.input) || !ok(p.output) || !p.cached_input.map(ok).unwrap_or(true) {
            return Err(format!("prices for `{k}` must be between 0 and 1000000 (USD per million tokens)"));
        }
        let key = k.trim().to_lowercase();
        if key.is_empty() || key.len() > 128 {
            return Err("model names must be 1 to 128 characters".into());
        }
        out.insert(key, p);
    }
    Ok(out)
}

fn settings_cached(project_id: &str) -> AiSettings {
    SETTINGS.read().map(|m| m.get(project_id).cloned().unwrap_or_default()).unwrap_or_default()
}

async fn load_settings(state: &AppState) -> anyhow::Result<()> {
    let rows = sqlx::query("SELECT project_id, capture_content, prices FROM ai_settings").fetch_all(&state.db).await?;
    let mut m = HashMap::new();
    for r in rows {
        let prices = parse_prices(&r.s("prices")).unwrap_or_default();
        m.insert(r.s("project_id"), AiSettings { capture_content: r.i("capture_content") != 0, prices });
    }
    if let Ok(mut w) = SETTINGS.write() {
        *w = m;
    }
    Ok(())
}

/// Load settings now and refresh them every minute (so several server processes converge).
pub fn spawn_settings_loader(state: AppState) {
    tokio::spawn(async move {
        loop {
            if let Err(e) = load_settings(&state).await {
                tracing::warn!("loading ai settings: {e}");
            }
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        }
    });
}

/// Effective prices for a project: `VAKA_AI_PRICES`, overridden per model by the project's own.
pub fn prices_for(project_id: &str) -> BTreeMap<String, Price> {
    let mut m = ENV_PRICES.clone();
    m.extend(settings_cached(project_id).prices);
    m
}

/// Price for a model: exact (case-insensitive) match, else the longest configured name the
/// model starts with (`claude-sonnet-4-5` matches `claude-sonnet-4-5-20250929`).
pub fn price_of<'a>(prices: &'a BTreeMap<String, Price>, model: &str) -> Option<&'a Price> {
    let m = model.trim().to_lowercase();
    if let Some(p) = prices.get(&m) {
        return Some(p);
    }
    prices.iter().filter(|(k, _)| m.starts_with(k.as_str())).max_by_key(|(k, _)| k.len()).map(|(_, p)| p)
}

pub fn cost_of(p: &Price, input: u64, output: u64, cached: u64) -> f64 {
    let uncached = input.saturating_sub(cached) as f64;
    (uncached * p.input + cached as f64 * p.cached_input.unwrap_or(p.input) + output as f64 * p.output) / 1_000_000.0
}

fn settings_json(project: &ProjectInfo) -> Value {
    let s = settings_cached(&project.id);
    json!({
        "project": project.slug,
        "capture_content": s.capture_content,
        "prices": s.prices,
        "instance_prices": *ENV_PRICES,
        "units": "USD per million tokens; cached_input defaults to input",
    })
}

pub async fn get_settings(state: &AppState, p: &Principal, project: &str) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    Ok(settings_json(&proj))
}

#[derive(Debug, Default, Deserialize)]
pub struct SettingsIn {
    pub capture_content: Option<bool>,
    /// Replaces the project's price table. `{}` clears it.
    pub prices: Option<BTreeMap<String, Price>>,
}

/// Prices need write access; turning prompt capture on or off needs an admin.
pub async fn update_settings(state: &AppState, p: &Principal, project: &str, u: SettingsIn) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    if !p.can_write(&proj.id) || (u.capture_content.is_some() && !p.is_admin()) {
        return Err(ApiError::forbidden());
    }
    let mut cur = settings_cached(&proj.id);
    if let Some(c) = u.capture_content {
        cur.capture_content = c;
    }
    if let Some(prices) = u.prices {
        cur.prices = validate_prices(prices).map_err(ApiError::bad)?;
    }
    let prices = serde_json::to_string(&cur.prices).unwrap_or_else(|_| "{}".into());
    sqlx::query(
        "INSERT INTO ai_settings (project_id, capture_content, prices, updated_at) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (project_id) DO UPDATE SET capture_content = $2, prices = $3, updated_at = $4",
    )
    .bind(&proj.id)
    .bind(cur.capture_content as i64)
    .bind(&prices)
    .bind(now_ms())
    .execute(&state.db)
    .await
    .map_err(anyhow::Error::from)?;
    if let Ok(mut w) = SETTINGS.write() {
        w.insert(proj.id.clone(), cur);
    }
    Ok(settings_json(&proj))
}

// ---------------------------------------------------------------------------
// Queries
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Deserialize)]
pub struct AiParams {
    #[serde(default)]
    pub project: String,
    pub since: Option<String>,
    pub until: Option<String>,
    pub environment: Option<String>,
    pub release: Option<String>,
    pub service: Option<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub tool: Option<String>,
    pub conversation: Option<String>,
    pub sort: Option<String>,
    pub limit: Option<i64>,
    pub min_count: Option<i64>,
    /// llm_usage: model (default), agent, provider, operation, release, service, environment.
    pub group_by: Option<String>,
    /// llm_usage: add a time series with this bucket (hour, day, 15m, ...).
    pub interval: Option<String>,
    /// agent_runs: only runs with errors.
    pub errors_only: Option<bool>,
    /// mcp_server_summary: server (default), client or all.
    pub side: Option<String>,
}

struct Where {
    sql: String,
    params: Vec<(&'static str, String)>,
    since: i64,
    until: i64,
}

fn base_where(project_id: &str, a: &AiParams) -> Where {
    let pp = PerfParams { project: a.project.clone(), since: a.since.clone(), until: a.until.clone(), environment: a.environment.clone(), release: a.release.clone(), ..Default::default() };
    let w = where_for(project_id, &pp, false);
    let mut sql = w.sql;
    let mut params = w.params;
    if let Some(s) = a.service.as_deref().filter(|s| !s.is_empty()) {
        sql.push_str(" AND service = {svc:String}");
        params.push(("svc", s.to_string()));
    }
    Where { sql, params, since: w.since, until: w.until }
}

/// One model call (not an agent wrapper or tool span).
const LLM: &str = "(ai_model != '' AND ai_operation NOT IN ('invoke_agent', 'create_agent', 'execute_tool'))";
const AGENT: &str = "(ai_operation IN ('invoke_agent', 'create_agent'))";
const TOOL: &str = "(ai_operation = 'execute_tool')";

fn ch_str_array(items: &[String]) -> String {
    let parts: Vec<String> = items.iter().map(|s| format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))).collect();
    format!("[{}]", parts.join(","))
}

fn ch_f64_array(items: &[f64]) -> String {
    let parts: Vec<String> = items.iter().map(|f| format!("{f:?}")).collect();
    format!("[{}]", parts.join(","))
}

/// Prices resolved for the models seen in a window, as ClickHouse query params, plus the
/// cost SQL for spans matching `cond`. Models without a price cost 0 and are reported.
struct Pricing {
    priced: Vec<String>,
    unpriced: Vec<String>,
}

async fn pricing(state: &AppState, project_id: &str, w: &Where, params: &mut Vec<(&'static str, String)>) -> QResult<Pricing> {
    let prices = prices_for(project_id);
    let models = state
        .ch
        .query(&format!("SELECT DISTINCT ai_model AS m FROM spans WHERE {} AND ai_model != '' AND (ai_input_tokens + ai_output_tokens) > 0 LIMIT 1000", w.sql), &w.params)
        .await?;
    let (mut names, mut pin, mut pout, mut pcached, mut unpriced) = (vec![], vec![], vec![], vec![], vec![]);
    for r in models {
        let m = r["m"].as_str().unwrap_or("").to_string();
        match price_of(&prices, &m) {
            Some(p) => {
                names.push(m);
                pin.push(p.input);
                pout.push(p.output);
                pcached.push(p.cached_input.unwrap_or(p.input));
            }
            None => unpriced.push(m),
        }
    }
    params.push(("pm", ch_str_array(&names)));
    params.push(("pin", ch_f64_array(&pin)));
    params.push(("pout", ch_f64_array(&pout)));
    params.push(("pcached", ch_f64_array(&pcached)));
    Ok(Pricing { priced: names, unpriced })
}

impl Pricing {
    /// SQL summing the USD cost of spans matching `cond`.
    fn cost_sql(&self, cond: &str) -> String {
        if self.priced.is_empty() {
            return "toFloat64(0)".into();
        }
        format!(
            "sumIf((toFloat64(greatest(toInt64(ai_input_tokens) - toInt64(ai_cached_tokens), 0)) * transform(toString(ai_model), {{pm:Array(String)}}, {{pin:Array(Float64)}}, toFloat64(0)) \
             + toFloat64(ai_cached_tokens) * transform(toString(ai_model), {{pm:Array(String)}}, {{pcached:Array(Float64)}}, toFloat64(0)) \
             + toFloat64(ai_output_tokens) * transform(toString(ai_model), {{pm:Array(String)}}, {{pout:Array(Float64)}}, toFloat64(0))) / 1000000, {cond})"
        )
    }

    fn note(&self) -> Value {
        if self.priced.is_empty() && self.unpriced.is_empty() {
            return Value::Null;
        }
        if self.unpriced.is_empty() {
            return Value::Null;
        }
        json!(format!(
            "No price configured for: {}. Their tokens count as $0; set prices with update_ai_settings (USD per million tokens) or VAKA_AI_PRICES.",
            self.unpriced.join(", ")
        ))
    }
}

fn num(v: &Value) -> f64 {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0.0)
}

fn int(v: &Value) -> i64 {
    num(v) as i64
}

fn round(v: f64, digits: i32) -> Value {
    if !v.is_finite() {
        return Value::Null;
    }
    let m = 10f64.powi(digits);
    json!((v * m).round() / m)
}

fn cost_value(v: f64, pricing: &Pricing) -> Value {
    if pricing.priced.is_empty() {
        Value::Null
    } else {
        round(v, 6)
    }
}

fn opt_filter(conds: &mut Vec<String>, params: &mut Vec<(&'static str, String)>, v: Option<&str>, col: &str, key: &'static str) {
    if let Some(v) = v.filter(|s| !s.is_empty()) {
        conds.push(format!("{col} = {{{key}:String}}"));
        params.push((key, v.to_string()));
    }
}

/// Agent runs: one per trace that has at least one model call or agent span.
pub async fn agent_runs(state: &AppState, p: &Principal, a: AiParams) -> QResult<Value> {
    let proj = project_for(state, p, &a.project).await?;
    let w = base_where(&proj.id, &a);
    let mut params = w.params.clone();
    let pr = pricing(state, &proj.id, &w, &mut params).await?;
    // Trace-level filters: the agent name, model or conversation can sit on any span of the run.
    let mut tconds = Vec::new();
    opt_filter(&mut tconds, &mut params, a.agent.as_deref(), "ai_agent", "agent");
    opt_filter(&mut tconds, &mut params, a.model.as_deref(), "ai_model", "model");
    opt_filter(&mut tconds, &mut params, a.conversation.as_deref(), "ai_conversation", "conv");
    opt_filter(&mut tconds, &mut params, a.tool.as_deref(), "ai_tool", "tool");
    let trace_filter = tconds.iter().map(|c| format!(" AND trace_id IN (SELECT trace_id FROM spans WHERE {} AND {c})", w.sql)).collect::<String>();
    let order = match a.sort.as_deref().unwrap_or("recent") {
        "cost" => "cost_llm + cost_agent DESC",
        "tokens" => "in_llm + out_llm + in_agent + out_agent DESC",
        "duration" => "run_end_ms - run_start_ms DESC",
        "errors" => "n_errors DESC, run_start_ms DESC",
        "tool_calls" => "n_tool_calls DESC",
        _ => "run_start_ms DESC",
    };
    let having = if a.errors_only.unwrap_or(false) { " AND n_errors > 0" } else { "" };
    params.push(("lim", a.limit.unwrap_or(20).clamp(1, 200).to_string()));
    let sql = format!(
        "SELECT trace_id, min(toUnixTimestamp64Milli(start)) AS run_start_ms, max(toUnixTimestamp64Milli(start) + toInt64(duration_ms)) AS run_end_ms, \
         argMin(name, start) AS first_name, groupUniqArrayIf(10)(ai_agent, ai_agent != '') AS agents, anyIf(ai_conversation, ai_conversation != '') AS conv, \
         groupUniqArrayIf(10)(toString(ai_model), {LLM}) AS models, any(service) AS svc, any(release) AS rel, \
         countIf({LLM}) AS n_llm, countIf({TOOL}) AS n_tool_calls, countIf({TOOL} AND status = 'error') AS n_tool_errors, countIf(status = 'error') AS n_errors, \
         sumIf(ai_input_tokens, {LLM}) AS in_llm, sumIf(ai_output_tokens, {LLM}) AS out_llm, sumIf(ai_cached_tokens, {LLM}) AS cached_llm, \
         sumIf(ai_input_tokens, {AGENT}) AS in_agent, sumIf(ai_output_tokens, {AGENT}) AS out_agent, sumIf(ai_cached_tokens, {AGENT}) AS cached_agent, \
         {} AS cost_llm, {} AS cost_agent \
         FROM spans WHERE {} AND (ai_operation != '' OR mcp_method != ''){trace_filter} \
         GROUP BY trace_id HAVING (n_llm > 0 OR countIf({AGENT}) > 0){having} ORDER BY {order} LIMIT {{lim:UInt32}}",
        pr.cost_sql(LLM),
        pr.cost_sql(AGENT),
        w.sql
    );
    let rows = state.ch.query(&sql, &params).await?;
    let (mut t_in, mut t_out, mut t_cost, mut t_err) = (0i64, 0i64, 0f64, 0i64);
    let runs: Vec<Value> = rows
        .iter()
        .map(|r| {
            // Model-call spans carry usage; agent spans only count when no model call did.
            let llm = int(&r["in_llm"]) + int(&r["out_llm"]) > 0;
            let (i, o, c, cost) = if llm {
                (int(&r["in_llm"]), int(&r["out_llm"]), int(&r["cached_llm"]), num(&r["cost_llm"]))
            } else {
                (int(&r["in_agent"]), int(&r["out_agent"]), int(&r["cached_agent"]), num(&r["cost_agent"]))
            };
            t_in += i;
            t_out += o;
            t_cost += cost;
            t_err += (int(&r["n_errors"]) > 0) as i64;
            let start = int(&r["run_start_ms"]);
            json!({
                "trace_id": r["trace_id"], "started_at": iso_time(start), "duration_ms": int(&r["run_end_ms"]) - start,
                "name": r["first_name"], "agents": r["agents"], "conversation_id": r["conv"], "models": r["models"],
                "service": r["svc"], "release": r["rel"],
                "llm_calls": r["n_llm"], "tool_calls": r["n_tool_calls"], "tool_errors": r["n_tool_errors"], "errors": r["n_errors"],
                "input_tokens": i, "output_tokens": o, "cached_tokens": c, "cost_usd": cost_value(cost, &pr),
            })
        })
        .collect();
    let mut out = json!({
        "project": proj.slug, "since": iso_time(w.since), "until": iso_time(w.until.min(now_ms())),
        "runs": runs,
        "totals": {"runs": rows.len(), "runs_with_errors": t_err, "input_tokens": t_in, "output_tokens": t_out, "cost_usd": cost_value(t_cost, &pr)},
        "hint": "A run is one trace with model calls or agent spans. Open one with get_agent_run; see tool_failures and llm_usage for aggregates.",
    });
    if let Some(n) = pr.note().as_str() {
        out["pricing_note"] = json!(n);
    }
    Ok(out)
}

/// Kind of step in a run transcript.
fn step_kind(op: &str, mcp: &str) -> &'static str {
    if !mcp.is_empty() && op != "execute_tool" {
        return "mcp";
    }
    match op {
        "invoke_agent" | "create_agent" => "agent",
        "execute_tool" => "tool",
        "" => "span",
        _ => "llm",
    }
}

fn fmt_ms(ms: f64) -> String {
    if ms >= 1000.0 {
        format!("{:.1} s", ms / 1000.0)
    } else {
        format!("{ms:.0} ms")
    }
}

/// One agent run (a trace) as a readable transcript of agent, model and tool steps.
pub async fn get_agent_run(state: &AppState, p: &Principal, project: &str, trace_id: &str) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    let tid = trace_id.trim().to_lowercase();
    let params = vec![("p", proj.id.clone()), ("t", tid.clone())];
    let rows = state
        .ch
        .query(
            "SELECT span_id, parent_span_id, name, op, status, toUnixTimestamp64Milli(start) AS start_ms, duration_ms, service, release, attributes, \
             ai_operation, ai_provider, toString(ai_model) AS model_name, ai_input_tokens, ai_output_tokens, ai_cached_tokens, ai_tool, ai_agent, ai_conversation, \
             mcp_method, mcp_target, mcp_session FROM spans WHERE project_id = {p:String} AND trace_id = {t:String} ORDER BY start LIMIT 2000",
            &params,
        )
        .await?;
    if rows.is_empty() {
        return Err(ApiError::not_found("agent run"));
    }
    let errors = state
        .ch
        .query(
            "SELECT toString(event_id) AS event_id, issue_id, exception_type, exception_value, message, toUnixTimestamp64Milli(timestamp) AS ts FROM errors \
             WHERE project_id = {p:String} AND trace_id = {t:String} ORDER BY timestamp LIMIT 50",
            &params,
        )
        .await?;
    let prices = prices_for(&proj.id);
    let t0 = rows.iter().map(|r| int(&r["start_ms"])).min().unwrap_or(0);
    let t1 = rows.iter().map(|r| num(&r["start_ms"]) + num(&r["duration_ms"])).fold(0.0, f64::max);
    let ids: std::collections::HashSet<&str> = rows.iter().filter_map(|r| r["span_id"].as_str()).collect();
    let mut children: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut roots = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        let parent = r["parent_span_id"].as_str().unwrap_or("");
        if parent.is_empty() || !ids.contains(parent) {
            roots.push(i);
        } else {
            children.entry(parent.to_string()).or_default().push(i);
        }
    }
    struct Acc {
        steps: Vec<Value>,
        lines: Vec<String>,
        tokens: (u64, u64, u64),
        agent_tokens: (u64, u64, u64),
        cost: f64,
        unpriced: Vec<String>,
        llm_calls: i64,
        tool_calls: i64,
        tool_errors: i64,
        other_spans: i64,
    }
    let mut acc = Acc { steps: vec![], lines: vec![], tokens: (0, 0, 0), agent_tokens: (0, 0, 0), cost: 0.0, unpriced: vec![], llm_calls: 0, tool_calls: 0, tool_errors: 0, other_spans: 0 };
    // Depth counts AI steps only, so plain spans (HTTP, DB) between them don't indent the transcript.
    fn walk(i: usize, depth: usize, rows: &[Value], children: &BTreeMap<String, Vec<usize>>, t0: i64, prices: &BTreeMap<String, Price>, acc: &mut Acc) {
        let r = &rows[i];
        let op = r["ai_operation"].as_str().unwrap_or("");
        let mcp = r["mcp_method"].as_str().unwrap_or("");
        let kind = step_kind(op, mcp);
        let mut next_depth = depth;
        if kind == "span" {
            acc.other_spans += 1;
        } else if acc.steps.len() < 500 {
            next_depth = depth + 1;
            let dur = num(&r["duration_ms"]);
            let status = r["status"].as_str().unwrap_or("ok");
            let attrs = r["attributes"].as_object().cloned().unwrap_or_default();
            let model = r["model_name"].as_str().unwrap_or("");
            let (inp, outp, cached) = (num(&r["ai_input_tokens"]) as u64, num(&r["ai_output_tokens"]) as u64, num(&r["ai_cached_tokens"]) as u64);
            let mut step = json!({
                "kind": kind, "depth": depth, "offset_ms": int(&r["start_ms"]) - t0, "duration_ms": round(dur, 1), "status": status,
                "span_id": r["span_id"], "name": r["name"],
            });
            let mut line = match kind {
                "agent" => format!("agent {}", r["ai_agent"].as_str().filter(|s| !s.is_empty()).unwrap_or(r["name"].as_str().unwrap_or(""))),
                "tool" => format!("tool {}", r["ai_tool"].as_str().filter(|s| !s.is_empty()).unwrap_or(r["name"].as_str().unwrap_or(""))),
                "mcp" => format!("mcp {} {}", mcp, r["mcp_target"].as_str().unwrap_or("")).trim_end().to_string(),
                _ => format!("{op} {model}"),
            };
            for (k, col) in [("agent", "ai_agent"), ("tool", "ai_tool"), ("provider", "ai_provider"), ("mcp_method", "mcp_method"), ("mcp_target", "mcp_target"), ("mcp_session", "mcp_session"), ("conversation_id", "ai_conversation")] {
                if r[col].as_str().map(|s| !s.is_empty()).unwrap_or(false) {
                    step[k] = r[col].clone();
                }
            }
            if !model.is_empty() {
                step["model"] = json!(model);
            }
            if kind == "llm" {
                acc.llm_calls += 1;
                acc.tokens.0 += inp;
                acc.tokens.1 += outp;
                acc.tokens.2 += cached;
            } else if kind == "agent" {
                acc.agent_tokens.0 += inp;
                acc.agent_tokens.1 += outp;
                acc.agent_tokens.2 += cached;
            } else if kind == "tool" {
                acc.tool_calls += 1;
                if status == "error" {
                    acc.tool_errors += 1;
                }
            }
            if inp + outp > 0 {
                step["input_tokens"] = json!(inp);
                step["output_tokens"] = json!(outp);
                if cached > 0 {
                    step["cached_tokens"] = json!(cached);
                }
                line.push_str(&format!(": {inp} in / {outp} out tokens"));
                if cached > 0 {
                    line.push_str(&format!(" ({cached} cached)"));
                }
                if kind == "llm" {
                    match price_of(prices, model) {
                        Some(pr) => {
                            let c = cost_of(pr, inp, outp, cached);
                            acc.cost += c;
                            step["cost_usd"] = round(c, 6);
                        }
                        None if !acc.unpriced.contains(&model.to_string()) => acc.unpriced.push(model.to_string()),
                        None => {}
                    }
                }
            }
            if let Some(f) = attrs.get("gen_ai.response.finish_reasons").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                step["finish_reasons"] = json!(f);
                line.push_str(&format!(", finish {f}"));
            }
            line.push_str(&format!(", {}", fmt_ms(dur)));
            if status == "error" {
                let et = attrs.get("error.type").and_then(|v| v.as_str()).unwrap_or("");
                step["error_type"] = json!(et);
                line.push_str(&if et.is_empty() { " [error]".to_string() } else { format!(" [error: {et}]") });
            }
            let content: Map<String, Value> = attrs.iter().filter(|(k, _)| is_content_key(k)).map(|(k, v)| (k.clone(), v.clone())).collect();
            if !content.is_empty() {
                step["content"] = Value::Object(content);
            }
            acc.lines.push(format!("{}+{} {line}", "  ".repeat(depth), fmt_ms(int(&r["start_ms"]) as f64 - t0 as f64)));
            acc.steps.push(step);
        }
        for k in children.get(r["span_id"].as_str().unwrap_or("")).cloned().unwrap_or_default() {
            walk(k, next_depth, rows, children, t0, prices, acc);
        }
    }
    for r in &roots {
        walk(*r, 0, &rows, &children, t0, &prices, &mut acc);
    }
    let (inp, outp, cached) = if acc.tokens.0 + acc.tokens.1 > 0 { acc.tokens } else { acc.agent_tokens };
    if acc.tokens.0 + acc.tokens.1 == 0 {
        // Usage only on agent spans: price it by the agent span's model.
        for r in rows.iter().filter(|r| step_kind(r["ai_operation"].as_str().unwrap_or(""), "") == "agent") {
            if let Some(pr) = price_of(&prices, r["model_name"].as_str().unwrap_or("")) {
                acc.cost += cost_of(pr, num(&r["ai_input_tokens"]) as u64, num(&r["ai_output_tokens"]) as u64, num(&r["ai_cached_tokens"]) as u64);
            }
        }
    }
    let errs: Vec<Value> = errors
        .iter()
        .map(|e| {
            let title = if e["exception_type"].as_str().unwrap_or("").is_empty() {
                e["message"].clone()
            } else {
                json!(format!("{}: {}", e["exception_type"].as_str().unwrap_or(""), e["exception_value"].as_str().unwrap_or("")))
            };
            json!({"event_id": e["event_id"], "issue_id": e["issue_id"], "offset_ms": int(&e["ts"]) - t0, "title": title})
        })
        .collect();
    let agents: Vec<&str> = {
        let mut v: Vec<&str> = rows.iter().filter_map(|r| r["ai_agent"].as_str()).filter(|s| !s.is_empty()).collect();
        v.dedup();
        v.sort();
        v.dedup();
        v
    };
    let mut out = json!({
        "project": proj.slug, "trace_id": tid, "started_at": iso_time(t0), "duration_ms": round(t1 - t0 as f64, 1),
        "agents": agents,
        "conversation_id": rows.iter().filter_map(|r| r["ai_conversation"].as_str()).find(|s| !s.is_empty()),
        "summary": {
            "llm_calls": acc.llm_calls, "tool_calls": acc.tool_calls, "tool_errors": acc.tool_errors, "other_spans": acc.other_spans,
            "input_tokens": inp, "output_tokens": outp, "cached_tokens": cached,
            "cost_usd": if prices.is_empty() { Value::Null } else { round(acc.cost, 6) },
        },
        "transcript": acc.lines.join("\n"),
        "steps": acc.steps,
        "errors": errs,
        "hint": "Steps are depth-first agent, model (llm), tool and MCP spans; other spans are counted in other_spans and shown by get_trace. \
                 Prompt and completion text appears under `content` only when the app sends it and the project captures it.",
    });
    if !acc.unpriced.is_empty() {
        out["pricing_note"] = json!(format!("No price configured for: {}.", acc.unpriced.join(", ")));
    }
    Ok(out)
}

fn quantiles(r: &Value) -> (Value, Value) {
    let q = r["q"].as_array().cloned().unwrap_or_default();
    (round(num(q.first().unwrap_or(&Value::Null)), 1), round(num(q.get(1).unwrap_or(&Value::Null)), 1))
}

/// Tool calls by tool: count, failures, error rate, latency and the most common error types.
pub async fn tool_failures(state: &AppState, p: &Principal, a: AiParams) -> QResult<Value> {
    let proj = project_for(state, p, &a.project).await?;
    let w = base_where(&proj.id, &a);
    let mut params = w.params.clone();
    let mut conds = vec![];
    opt_filter(&mut conds, &mut params, a.tool.as_deref(), "ai_tool", "tool");
    opt_filter(&mut conds, &mut params, a.agent.as_deref(), "ai_agent", "agent");
    let extra: String = conds.iter().map(|c| format!(" AND {c}")).collect();
    params.push(("lim", a.limit.unwrap_or(20).clamp(1, 200).to_string()));
    params.push(("minc", a.min_count.unwrap_or(1).max(1).to_string()));
    let order = match a.sort.as_deref().unwrap_or("errors") {
        "error_rate" => "error_rate DESC, n_errors DESC",
        "count" | "calls" => "n_calls DESC",
        "p95" => "q[2] DESC",
        _ => "n_errors DESC, error_rate DESC",
    };
    let rows = state
        .ch
        .query(
            &format!(
                "SELECT ai_tool AS tool_name, service AS svc, count() AS n_calls, countIf(status = 'error') AS n_errors, n_errors / n_calls AS error_rate, \
                 quantiles(0.5, 0.95)(duration_ms) AS q, topKIf(3)(attributes['error.type'], status = 'error' AND attributes['error.type'] != '') AS error_types, \
                 maxIf(start, status = 'error') AS last_error, argMaxIf(trace_id, start, status = 'error') AS example_trace, groupUniqArrayIf(5)(ai_agent, ai_agent != '') AS agents \
                 FROM spans WHERE {} AND {TOOL} AND ai_tool != ''{extra} GROUP BY tool_name, svc HAVING n_calls >= {{minc:UInt32}} ORDER BY {order} LIMIT {{lim:UInt32}}",
                w.sql
            ),
            &params,
        )
        .await?;
    let tools: Vec<Value> = rows
        .iter()
        .map(|r| {
            let (p50, p95) = quantiles(r);
            let errs = int(&r["n_errors"]);
            let mut v = json!({
                "tool": r["tool_name"], "service": r["svc"], "calls": r["n_calls"], "errors": errs, "error_rate": round(num(&r["error_rate"]), 4),
                "p50_ms": p50, "p95_ms": p95, "agents": r["agents"],
            });
            if errs > 0 {
                v["error_types"] = r["error_types"].clone();
                v["last_error_at"] = r["last_error"].clone();
                v["example_trace_id"] = r["example_trace"].clone();
            }
            v
        })
        .collect();
    Ok(json!({
        "project": proj.slug, "since": iso_time(w.since), "until": iso_time(w.until.min(now_ms())), "tools": tools,
        "hint": "Tool spans are gen_ai execute_tool spans and MCP tools/call spans. Open example_trace_id with get_agent_run to see the failing call in context.",
    }))
}

const USAGE_GROUPS: &[&str] = &["model", "agent", "provider", "operation", "release", "service", "environment"];

fn usage_group_expr(g: &str) -> Option<&'static str> {
    Some(match g {
        "model" => "toString(ai_model)",
        "agent" => "run_agent",
        "provider" => "toString(ai_provider)",
        "operation" => "toString(ai_operation)",
        "release" => "release",
        "service" => "toString(service)",
        "environment" => "toString(environment)",
        _ => return None,
    })
}

/// Token usage and cost of model calls, grouped by model (default), agent, provider, ... with an
/// optional time series.
pub async fn llm_usage(state: &AppState, p: &Principal, a: AiParams) -> QResult<Value> {
    let proj = project_for(state, p, &a.project).await?;
    let w = base_where(&proj.id, &a);
    let mut params = w.params.clone();
    let pr = pricing(state, &proj.id, &w, &mut params).await?;
    let group = a.group_by.clone().filter(|g| !g.is_empty()).unwrap_or_else(|| "model".into());
    let gexpr = usage_group_expr(&group).ok_or_else(|| ApiError::bad(format!("unknown group_by `{group}`; one of {}", USAGE_GROUPS.join(", "))))?;
    let mut conds = vec![];
    opt_filter(&mut conds, &mut params, a.model.as_deref(), "ai_model", "model");
    let mut extra: String = conds.iter().map(|c| format!(" AND {c}")).collect();
    // The agent name usually sits on the run's invoke_agent span, not on each model call.
    let agent_join = format!(
        "LEFT JOIN (SELECT trace_id AS run_trace, anyIf(ai_agent, ai_agent != '') AS run_agent FROM spans WHERE {} AND ai_agent != '' GROUP BY trace_id) AS ra ON spans.trace_id = ra.run_trace",
        w.sql
    );
    if let Some(ag) = a.agent.as_deref().filter(|s| !s.is_empty()) {
        extra.push_str(" AND run_agent = {agent:String}");
        params.push(("agent", ag.to_string()));
    }
    let metrics = format!(
        "count() AS n_calls, sum(ai_input_tokens) AS in_tok, sum(ai_output_tokens) AS out_tok, sum(ai_cached_tokens) AS cached_tok, \
         {} AS cost, countIf(status = 'error') AS n_errors, quantile(0.95)(duration_ms) AS p95",
        pr.cost_sql("1")
    );
    params.push(("lim", a.limit.unwrap_or(20).clamp(1, 200).to_string()));
    let order = match a.sort.as_deref().unwrap_or("tokens") {
        "cost" => "cost DESC",
        "calls" | "count" => "n_calls DESC",
        _ => "in_tok + out_tok DESC",
    };
    let from = format!("FROM spans {agent_join} WHERE {} AND {LLM}{extra}", w.sql);
    let rows = state.ch.query(&format!("SELECT {gexpr} AS grp, {metrics} {from} GROUP BY grp ORDER BY {order} LIMIT {{lim:UInt32}}"), &params).await?;
    let total = state.ch.query(&format!("SELECT {metrics} {from}"), &params).await?;
    let row_json = |r: &Value| {
        json!({
            "calls": r["n_calls"], "input_tokens": r["in_tok"], "output_tokens": r["out_tok"], "cached_tokens": r["cached_tok"],
            "cost_usd": cost_value(num(&r["cost"]), &pr), "errors": r["n_errors"], "p95_ms": round(num(&r["p95"]), 1),
        })
    };
    let groups: Vec<Value> = rows
        .iter()
        .map(|r| {
            let mut v = row_json(r);
            v["key"] = r["grp"].clone();
            v
        })
        .collect();
    let until = w.until.min(now_ms());
    let mut out = json!({
        "project": proj.slug, "since": iso_time(w.since), "until": iso_time(until), "group_by": group,
        "totals": total.first().map(row_json).unwrap_or(Value::Null), "groups": groups,
    });
    if let Some(iv) = a.interval.as_deref().filter(|s| !s.is_empty()) {
        let b = crate::timeseries::parse_interval(Some(iv), w.since, until)?;
        let bucket = b.sql("start");
        let rows = state.ch.query(&format!("SELECT {bucket} AS bucket, {metrics} {from} GROUP BY bucket ORDER BY bucket"), &params).await?;
        let series: Vec<Value> = rows
            .iter()
            .map(|r| {
                let mut v = row_json(r);
                v["bucket"] = r["bucket"].clone();
                v
            })
            .collect();
        out["interval"] = json!(b.name());
        out["series"] = json!(series);
    }
    if let Some(n) = pr.note().as_str() {
        out["pricing_note"] = json!(n);
    }
    Ok(out)
}

/// MCP traffic per method and target (tool, resource or prompt): calls, errors, latency, sessions.
pub async fn mcp_server_summary(state: &AppState, p: &Principal, a: AiParams) -> QResult<Value> {
    let proj = project_for(state, p, &a.project).await?;
    let w = base_where(&proj.id, &a);
    let mut params = w.params.clone();
    let side = a.side.clone().unwrap_or_else(|| "server".into());
    let side_cond = match side.as_str() {
        "server" => " AND kind != 'client'",
        "client" => " AND kind = 'client'",
        "all" => "",
        other => return Err(ApiError::bad(format!("side must be server, client or all, not `{other}`"))),
    };
    params.push(("lim", a.limit.unwrap_or(50).clamp(1, 500).to_string()));
    let order = match a.sort.as_deref().unwrap_or("calls") {
        "errors" => "n_errors DESC",
        "p95" => "q[2] DESC",
        _ => "n_calls DESC",
    };
    let from = format!("FROM spans WHERE {} AND mcp_method != ''{side_cond}", w.sql);
    let rows = state
        .ch
        .query(
            &format!(
                "SELECT toString(mcp_method) AS method, mcp_target AS target, count() AS n_calls, countIf(status = 'error') AS n_errors, \
                 quantiles(0.5, 0.95)(duration_ms) AS q, uniqExactIf(mcp_session, mcp_session != '') AS n_sessions, groupUniqArray(5)(toString(service)) AS services, \
                 topKIf(3)(attributes['error.type'], status = 'error' AND attributes['error.type'] != '') AS error_types \
                 {from} GROUP BY method, target ORDER BY {order} LIMIT {{lim:UInt32}}"
            ),
            &params,
        )
        .await?;
    let totals = state
        .ch
        .query(
            &format!("SELECT count() AS n_calls, countIf(status = 'error') AS n_errors, uniqExactIf(mcp_session, mcp_session != '') AS n_sessions, quantiles(0.5, 0.95)(duration_ms) AS q {from}"),
            &params,
        )
        .await?;
    let ops: Vec<Value> = rows
        .iter()
        .map(|r| {
            let (p50, p95) = quantiles(r);
            let calls = num(&r["n_calls"]).max(1.0);
            let mut v = json!({
                "method": r["method"], "target": r["target"], "calls": r["n_calls"], "errors": r["n_errors"], "error_rate": round(num(&r["n_errors"]) / calls, 4),
                "p50_ms": p50, "p95_ms": p95, "sessions": r["n_sessions"], "services": r["services"],
            });
            if int(&r["n_errors"]) > 0 {
                v["error_types"] = r["error_types"].clone();
            }
            v
        })
        .collect();
    let t = totals.first().cloned().unwrap_or(Value::Null);
    let (p50, p95) = quantiles(&t);
    Ok(json!({
        "project": proj.slug, "since": iso_time(w.since), "until": iso_time(w.until.min(now_ms())), "side": side,
        "totals": {"calls": t["n_calls"], "errors": t["n_errors"], "sessions": t["n_sessions"], "p50_ms": p50, "p95_ms": p95},
        "operations": ops,
        "hint": "MCP spans carry mcp.method.name (tools/call, resources/read, prompts/get, ...). target is the tool name, resource URI or prompt name. Use tool_failures for tool error details.",
    }))
}

// ---------------------------------------------------------------------------
// Alerts: ai_spend and tool_error_rate
// ---------------------------------------------------------------------------

pub const ALERT_TRIGGERS: &[&str] = &["ai_spend", "tool_error_rate"];

pub fn is_alert_trigger(t: &str) -> bool {
    ALERT_TRIGGERS.contains(&t)
}

fn fmt_usd(v: f64) -> String {
    if v >= 100.0 {
        format!("${v:.0}")
    } else {
        format!("${v:.2}")
    }
}

/// One-line text of an AI alert payload, for Slack, email and SMS.
pub fn alert_text(trigger: &str, payload: &Value) -> String {
    let project = payload["project"]["name"].as_str().unwrap_or("");
    let d = &payload["details"];
    match trigger {
        "ai_spend" if d["unit"] == "tokens" => format!(
            "AI token use in {project}: {} tokens in the last 24 h (threshold {})",
            int(&d["value"]),
            int(&d["threshold"])
        ),
        "ai_spend" => format!("AI spend in {project}: {} in the last 24 h (threshold {})", fmt_usd(num(&d["value"])), fmt_usd(num(&d["threshold"]))),
        _ => format!(
            "Tool {} in {project}: {:.0}% of calls failed in the last hour ({} of {}, threshold {}%)",
            d["tool"].as_str().unwrap_or(""),
            num(&d["error_rate"]) * 100.0,
            int(&d["errors"]),
            int(&d["calls"]),
            int(&d["threshold"])
        ),
    }
}

async fn already_sent(state: &AppState, rule_id: &str, key: &str) -> anyhow::Result<bool> {
    Ok(sqlx::query("SELECT COUNT(*) AS n FROM alert_deliveries WHERE rule_id = $1 AND issue_id = $2").bind(rule_id).bind(key).fetch_one(&state.db).await?.i("n") > 0)
}

/// Evaluate `ai_spend` (rolling 24 h cost in USD, or tokens with `filters.unit = "tokens"`; once
/// per project per UTC day) and `tool_error_rate` (per tool over the last hour, at least
/// `filters.min_calls` calls, default 10; once per tool per UTC day) rules.
pub async fn check_alerts(state: &AppState) -> anyhow::Result<()> {
    let rules = sqlx::query(&format!(
        "SELECT {} FROM alert_rules WHERE enabled = 1 AND trigger IN ('ai_spend', 'tool_error_rate')",
        crate::alerts::RULE_COLS
    ))
    .fetch_all(&state.db)
    .await?;
    for row in rules {
        let rule = crate::alerts::rule_from_row(&row);
        let secret = crate::secretbox::open(&row.s("secret"))?;
        eval_rule(state, &rule, &secret, false).await?;
    }
    Ok(())
}

/// Evaluate one AI rule and deliver what fires. `force` (rule tests) sends the current numbers
/// even below the threshold or when already sent today, marked `"test": true`.
pub async fn eval_rule(state: &AppState, rule: &crate::alerts::Rule, secret: &str, force: bool) -> anyhow::Result<Vec<String>> {
    let mut out = Vec::new();
    let day = iso_time(now_ms())[..10].to_string();
    let sys = Principal::system();
    let projects: Vec<String> = match rule.project_id.as_deref() {
        Some(p) => vec![p.to_string()],
        None => sqlx::query("SELECT id FROM projects").fetch_all(&state.db).await?.iter().map(|r| r.s("id")).collect(),
    };
    let env = rule.filters["environment"].as_str().map(str::to_string);
    for pid in projects {
        let Some(project) = crate::projects::find(state, &pid).await? else { continue };
        let base = AiParams { project: project.id.clone(), environment: env.clone(), ..Default::default() };
        let pinfo = json!({"id": project.id, "slug": project.slug, "name": project.name});
        let public = &state.config.public_url;
        if rule.trigger == "ai_spend" {
            let key = format!("ai_spend:{}:{day}", project.id);
            if !force && already_sent(state, &rule.id, &key).await? {
                continue;
            }
            let usage = llm_usage(state, &sys, AiParams { since: Some("24h".into()), limit: Some(3), sort: Some("cost".into()), ..base }).await.map_err(|e| anyhow::anyhow!(e.1))?;
            let tokens = rule.filters["unit"] == "tokens";
            let t = &usage["totals"];
            let value = if tokens { num(&t["input_tokens"]) + num(&t["output_tokens"]) } else { num(&t["cost_usd"]) };
            let threshold = rule.threshold.max(1) as f64;
            let fires = value >= threshold && (tokens || !t["cost_usd"].is_null());
            if !fires && !(force && num(&t["calls"]) > 0.0) {
                continue;
            }
            let mut payload = json!({
                "trigger": "ai_spend", "project": pinfo,
                "details": {"unit": if tokens { "tokens" } else { "usd" }, "window": "24h", "value": round(value, 4), "threshold": threshold, "totals": t, "top_models": usage["groups"]},
                "url": format!("{public}/ui/projects/{}", project.slug),
                "api_url": format!("{public}/api/v1/projects/{}/agents/usage?since=24h&group_by=model", project.slug),
                "sent_at": iso_time(now_ms()),
            });
            if !fires {
                payload["test"] = json!(true);
            }
            let key = if force { format!("test:{key}") } else { key };
            out.push(crate::alerts::deliver_new(state, rule, secret, "ai_spend", &key, payload).await?);
        } else {
            let min_calls = rule.filters["min_calls"].as_i64().unwrap_or(10).max(1);
            let tools = tool_failures(state, &sys, AiParams { since: Some("1h".into()), min_count: Some(min_calls), sort: Some("error_rate".into()), limit: Some(50), ..base }).await.map_err(|e| anyhow::anyhow!(e.1))?;
            let threshold = if rule.threshold > 0 { rule.threshold } else { 20 };
            for t in tools["tools"].as_array().into_iter().flatten() {
                let tool = t["tool"].as_str().unwrap_or("");
                if let Some(g) = rule.filters["tool"].as_str().filter(|g| !g.is_empty()) {
                    if !crate::ownership::glob(g, tool) {
                        continue;
                    }
                }
                let fires = num(&t["error_rate"]) * 100.0 >= threshold as f64;
                if !fires && !force {
                    continue;
                }
                let key = format!("tool_error_rate:{}:{}:{tool}:{day}", project.id, t["service"].as_str().unwrap_or(""));
                if !force && already_sent(state, &rule.id, &key).await? {
                    continue;
                }
                let mut payload = json!({
                    "trigger": "tool_error_rate", "project": pinfo,
                    "details": {"tool": tool, "service": t["service"], "window": "1h", "calls": t["calls"], "errors": t["errors"], "error_rate": t["error_rate"],
                        "threshold": threshold, "error_types": t["error_types"], "p95_ms": t["p95_ms"], "example_trace_id": t["example_trace_id"]},
                    "url": format!("{public}/ui/projects/{}", project.slug),
                    "api_url": format!("{public}/api/v1/projects/{}/agents/tools?since=1h", project.slug),
                    "sent_at": iso_time(now_ms()),
                });
                if !fires {
                    payload["test"] = json!(true);
                }
                let key = if force { format!("test:{key}") } else { key };
                out.push(crate::alerts::deliver_new(state, rule, secret, "tool_error_rate", &key, payload).await?);
                if force {
                    break;
                }
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// REST
// ---------------------------------------------------------------------------

type J = Result<Json<Value>, ApiError>;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/projects/{p}/agents/runs", get(rest_runs))
        .route("/api/v1/projects/{p}/agents/runs/{trace_id}", get(rest_run))
        .route("/api/v1/projects/{p}/agents/tools", get(rest_tools))
        .route("/api/v1/projects/{p}/agents/usage", get(rest_usage))
        .route("/api/v1/projects/{p}/agents/mcp", get(rest_mcp))
        .route("/api/v1/projects/{p}/agents/settings", get(rest_get_settings).patch(rest_update_settings))
}

async fn rest_runs(State(s): State<AppState>, p: Principal, Path(project): Path<String>, Query(mut q): Query<AiParams>) -> J {
    q.project = project;
    Ok(Json(agent_runs(&s, &p, q).await?))
}

async fn rest_run(State(s): State<AppState>, p: Principal, Path((project, trace_id)): Path<(String, String)>) -> J {
    Ok(Json(get_agent_run(&s, &p, &project, &trace_id).await?))
}

async fn rest_tools(State(s): State<AppState>, p: Principal, Path(project): Path<String>, Query(mut q): Query<AiParams>) -> J {
    q.project = project;
    Ok(Json(tool_failures(&s, &p, q).await?))
}

async fn rest_usage(State(s): State<AppState>, p: Principal, Path(project): Path<String>, Query(mut q): Query<AiParams>) -> J {
    q.project = project;
    Ok(Json(llm_usage(&s, &p, q).await?))
}

async fn rest_mcp(State(s): State<AppState>, p: Principal, Path(project): Path<String>, Query(mut q): Query<AiParams>) -> J {
    q.project = project;
    Ok(Json(mcp_server_summary(&s, &p, q).await?))
}

async fn rest_get_settings(State(s): State<AppState>, p: Principal, Path(project): Path<String>) -> J {
    Ok(Json(get_settings(&s, &p, &project).await?))
}

async fn rest_update_settings(State(s): State<AppState>, p: Principal, Path(project): Path<String>, Json(u): Json<SettingsIn>) -> J {
    Ok(Json(update_settings(&s, &p, &project, u).await?))
}

/// OpenAPI paths for this module (merged into openapi.rs).
pub fn openapi_paths(p: (&'static str, &'static str, bool), op: impl Fn(&str, &[(&str, &str, bool)], Option<&str>) -> Value) -> Vec<(&'static str, Value)> {
    let w = |extra: &[(&'static str, &'static str, bool)]| {
        let mut v = vec![p, ("since", "query", false), ("until", "query", false), ("environment", "query", false), ("release", "query", false), ("service", "query", false)];
        v.extend_from_slice(extra);
        v
    };
    vec![
        ("/api/v1/projects/{p}/agents/runs", json!({"get": op("Agent runs (one per trace with model calls): duration, tokens, cost, tool calls, errors", &w(&[("agent", "query", false), ("model", "query", false), ("tool", "query", false), ("conversation", "query", false), ("errors_only", "query", false), ("sort", "query", false), ("limit", "query", false)]), None)})),
        ("/api/v1/projects/{p}/agents/runs/{trace_id}", json!({"get": op("One agent run as a transcript of agent, model, tool and MCP steps", &[p, ("trace_id", "path", true)], None)})),
        ("/api/v1/projects/{p}/agents/tools", json!({"get": op("Tool calls by tool: calls, errors, error rate, p50/p95, error types", &w(&[("tool", "query", false), ("agent", "query", false), ("min_count", "query", false), ("sort", "query", false), ("limit", "query", false)]), None)})),
        ("/api/v1/projects/{p}/agents/usage", json!({"get": op("Model token usage and cost; group_by model|agent|provider|operation|release|service|environment; optional interval", &w(&[("group_by", "query", false), ("interval", "query", false), ("model", "query", false), ("agent", "query", false), ("sort", "query", false), ("limit", "query", false)]), None)})),
        ("/api/v1/projects/{p}/agents/mcp", json!({"get": op("MCP traffic per method and tool/resource/prompt: calls, errors, p50/p95, sessions", &w(&[("side", "query", false), ("sort", "query", false), ("limit", "query", false)]), None)})),
        ("/api/v1/projects/{p}/agents/settings", json!({
            "get": op("AI monitoring settings: prompt capture and model prices", &[p], None),
            "patch": op("Update AI settings (capture_content needs an admin)", &[p], Some("{capture_content?: bool, prices?: {\"<model>\": {input, output, cached_input?}} (USD per million tokens; replaces the table)}")),
        })),
    ]
}

// ---------------------------------------------------------------------------
// MCP tools
// ---------------------------------------------------------------------------

pub const TOOL_NAMES: &[&str] = &["agent_runs", "get_agent_run", "tool_failures", "llm_usage", "mcp_server_summary", "get_ai_settings", "update_ai_settings"];

/// Tools whose output carries app-sent text.
pub const UNTRUSTED: &[&str] = &["agent_runs", "get_agent_run", "tool_failures", "llm_usage", "mcp_server_summary"];

fn params_from(a: &Value) -> Result<AiParams, String> {
    let mut v = a.clone();
    // Accept numbers and booleans for the string-typed fields agents sometimes send.
    if let Some(o) = v.as_object_mut() {
        for (_, x) in o.iter_mut() {
            if let Value::Number(n) = x {
                *x = Value::String(n.to_string());
            }
        }
        for k in ["limit", "min_count"] {
            if let Some(Value::String(s)) = o.get(k).cloned() {
                o.insert(k.into(), s.parse::<i64>().map(Value::from).unwrap_or(Value::Null));
            }
        }
        if let Some(Value::String(s)) = o.get("errors_only").cloned() {
            o.insert("errors_only".into(), Value::Bool(s == "true"));
        }
    }
    serde_json::from_value(v).map_err(|e| format!("invalid arguments: {e}"))
}

/// Run one of this module's MCP tools. `None` if the name is not ours.
pub async fn call(state: &AppState, p: &Principal, name: &str, a: &Value) -> Option<Result<Value, String>> {
    if !TOOL_NAMES.contains(&name) {
        return None;
    }
    let project = a.get("project").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if project.is_empty() {
        return Some(Err("missing required argument `project`".into()));
    }
    let r = async {
        let params = params_from(a).map_err(ApiError::bad)?;
        match name {
            "agent_runs" => agent_runs(state, p, params).await,
            "get_agent_run" => {
                let t = a.get("trace_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).ok_or_else(|| ApiError::bad("missing required argument `trace_id`"))?;
                get_agent_run(state, p, &project, t).await
            }
            "tool_failures" => tool_failures(state, p, params).await,
            "llm_usage" => llm_usage(state, p, params).await,
            "mcp_server_summary" => mcp_server_summary(state, p, params).await,
            "get_ai_settings" => get_settings(state, p, &project).await,
            _ => {
                let u: SettingsIn = serde_json::from_value(a.clone()).map_err(|e| ApiError::bad(format!("invalid arguments: {e}")))?;
                if u.capture_content.is_none() && u.prices.is_none() {
                    return Err(ApiError::bad("give capture_content and/or prices"));
                }
                update_settings(state, p, &project, u).await
            }
        }
    }
    .await;
    Some(r.map_err(|e| e.1))
}

fn prop(ty: &str, desc: &str) -> Value {
    json!({"type": ty, "description": desc})
}

fn def(name: &str, title: &str, desc: &str, props: Vec<(&str, Value)>, required: &[&str], read_only: bool) -> Value {
    let m: Map<String, Value> = props.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    json!({
        "name": name, "title": title, "description": desc,
        "inputSchema": {"type": "object", "properties": m, "required": required},
        "annotations": {"title": title, "readOnlyHint": read_only, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
    })
}

fn window(extra: Vec<(&'static str, Value)>) -> Vec<(&'static str, Value)> {
    let mut v = vec![
        ("project", prop("string", "Project slug or id (see list_projects)")),
        ("since", prop("string", "Start: relative (30m, 24h, 7d) or RFC 3339 (default 24h)")),
        ("until", prop("string", "End (default now)")),
        ("environment", prop("string", "Environment")),
        ("release", prop("string", "Release")),
        ("service", prop("string", "Service name (OTel service.name)")),
    ];
    v.extend(extra);
    v
}

pub fn tool_defs() -> Vec<Value> {
    vec![
        def(
            "agent_runs",
            "Agent runs",
            "AI agent runs (one per trace with LLM calls or invoke_agent spans, from OpenTelemetry GenAI spans or Vaka SDK helpers): start, duration, agent names, models, LLM and tool calls, tool errors, input/output/cached tokens and cost in USD (when model prices are set). Sort by recent, cost, tokens, duration, errors or tool_calls. Open one with get_agent_run.",
            window(vec![
                ("agent", prop("string", "Only runs of this agent (gen_ai.agent.name)")),
                ("model", prop("string", "Only runs that called this model")),
                ("tool", prop("string", "Only runs that called this tool")),
                ("conversation", prop("string", "Only runs in this conversation (gen_ai.conversation.id)")),
                ("errors_only", prop("boolean", "Only runs with an error span")),
                ("sort", prop("string", "recent (default), cost, tokens, duration, errors or tool_calls")),
                ("limit", prop("integer", "Max runs (default 20, max 200)")),
            ]),
            &["project"],
            true,
        ),
        def(
            "get_agent_run",
            "Get agent run",
            "One agent run as a readable transcript: agent, LLM (model, tokens, cost, finish reason) and tool / MCP steps in order with timing and errors, plus errors reported in the same trace. Prompt and completion text only when the app sends it and the project captures content.",
            vec![("project", prop("string", "Project slug or id")), ("trace_id", prop("string", "Trace id of the run (from agent_runs)"))],
            &["project", "trace_id"],
            true,
        ),
        def(
            "tool_failures",
            "Tool failures",
            "Agent tool calls (gen_ai execute_tool and MCP tools/call spans) by tool and service: calls, errors, error rate, p50/p95 latency, top error types, the last failure and an example trace for get_agent_run.",
            window(vec![
                ("tool", prop("string", "Only this tool")),
                ("agent", prop("string", "Only calls made by this agent (when tool spans carry gen_ai.agent.name)")),
                ("min_count", prop("integer", "Minimum calls per tool (default 1)")),
                ("sort", prop("string", "errors (default), error_rate, calls or p95")),
                ("limit", prop("integer", "Max tools (default 20)")),
            ]),
            &["project"],
            true,
        ),
        def(
            "llm_usage",
            "LLM usage and cost",
            "Token usage and cost of model calls, grouped by model (default), agent, provider, operation, release, service or environment, with totals and an optional time series (interval). Cost uses the project's model prices (update_ai_settings) or the instance's VAKA_AI_PRICES; unpriced models are listed.",
            window(vec![
                ("group_by", prop("string", "model (default), agent, provider, operation, release, service or environment")),
                ("interval", prop("string", "Add a series: minute, hour, day, week or a duration like 15m")),
                ("model", prop("string", "Only this model")),
                ("agent", prop("string", "Only calls inside runs of this agent")),
                ("sort", prop("string", "tokens (default), cost or calls")),
                ("limit", prop("integer", "Max groups (default 20)")),
            ]),
            &["project"],
            true,
        ),
        def(
            "mcp_server_summary",
            "MCP server summary",
            "Traffic of an MCP server you run (spans with mcp.method.name): per method and tool / resource / prompt, calls, errors, error rate, p50/p95 latency, sessions and error types. side=client shows calls your agents make to MCP servers.",
            window(vec![
                ("side", prop("string", "server (default), client or all")),
                ("sort", prop("string", "calls (default), errors or p95")),
                ("limit", prop("integer", "Max rows (default 50)")),
            ]),
            &["project"],
            true,
        ),
        def(
            "get_ai_settings",
            "Get AI settings",
            "A project's AI monitoring settings: whether prompt and completion text is stored, and model prices (USD per million tokens) used for cost.",
            vec![("project", prop("string", "Project slug or id"))],
            &["project"],
            true,
        ),
        def(
            "update_ai_settings",
            "Update AI settings",
            "Set model prices (USD per million input, output and cached input tokens; replaces the project's table; a name matches models that start with it) and, admins only, whether prompt and completion text is stored (scrubbed, at most 4000 characters per attribute). Needs a write token.",
            vec![
                ("project", prop("string", "Project slug or id")),
                ("prices", json!({"type": "object", "description": "{\"claude-sonnet-4-5\": {\"input\": 3, \"output\": 15, \"cached_input\": 0.3}}", "additionalProperties": {"type": "object", "properties": {"input": {"type": "number"}, "output": {"type": "number"}, "cached_input": {"type": "number"}}, "required": ["input", "output"]}})),
                ("capture_content", prop("boolean", "Store prompt/completion/tool argument attributes (default false: dropped at ingest)")),
            ],
            &["project"],
            false,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attrs(v: Value) -> BTreeMap<String, Value> {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn extracts_genai_chat() {
        let c = extract(
            &attrs(json!({"gen_ai.operation.name": "chat", "gen_ai.provider.name": "anthropic", "gen_ai.request.model": "claude-x", "gen_ai.response.model": "claude-x-2025",
                "gen_ai.usage.input_tokens": 1200, "gen_ai.usage.output_tokens": "300", "gen_ai.usage.cache_read.input_tokens": 1000, "gen_ai.agent.name": "triage"})),
            "chat claude-x",
        );
        assert_eq!((c.ai_operation.as_str(), c.ai_provider.as_str(), c.ai_model.as_str()), ("chat", "anthropic", "claude-x-2025"));
        assert_eq!((c.ai_input_tokens, c.ai_output_tokens, c.ai_cached_tokens), (1200, 300, 1000));
        assert_eq!(c.ai_agent, "triage");
        assert_eq!(default_op(&c, "client").as_deref(), Some("gen_ai.chat"));
    }

    #[test]
    fn extracts_legacy_and_mcp() {
        let c = extract(&attrs(json!({"gen_ai.system": "openai", "gen_ai.request.model": "gpt-x", "gen_ai.usage.prompt_tokens": 5, "gen_ai.usage.completion_tokens": 7})), "x");
        assert_eq!((c.ai_operation.as_str(), c.ai_provider.as_str(), c.ai_input_tokens, c.ai_output_tokens), ("chat", "openai", 5, 7));
        let m = extract(&attrs(json!({"mcp.method.name": "tools/call", "mcp.session.id": "s1"})), "tools/call get_weather");
        assert_eq!((m.ai_operation.as_str(), m.ai_tool.as_str(), m.mcp_target.as_str(), m.mcp_session.as_str()), ("execute_tool", "get_weather", "get_weather", "s1"));
        assert_eq!(default_op(&m, "server").as_deref(), Some("mcp.server"));
        let r = extract(&attrs(json!({"mcp.method.name": "resources/read", "mcp.resource.uri": "file:///a"})), "resources/read file:///a");
        assert_eq!((r.ai_operation.as_str(), r.mcp_target.as_str()), ("", "file:///a"));
        let rpc = extract(&attrs(json!({"rpc.system": "mcp", "rpc.method": "prompts/get"})), "prompts/get review");
        assert_eq!((rpc.mcp_method.as_str(), rpc.mcp_target.as_str()), ("prompts/get", "review"));
        assert!(!extract(&attrs(json!({"http.request.method": "GET"})), "GET").is_ai());
    }

    #[test]
    fn content_keys() {
        for k in ["gen_ai.input.messages", "gen_ai.prompt.0.content", "gen_ai.completion", "gen_ai.tool.call.arguments", "ai.prompt.messages", "input.value"] {
            assert!(is_content_key(k), "{k}");
        }
        for k in ["gen_ai.prompt.name", "gen_ai.request.model", "gen_ai.promptx", "ai.prompt_tokens", "gen_ai.usage.input_tokens"] {
            assert!(!is_content_key(k), "{k}");
        }
    }

    #[test]
    fn prices_match_prefix_and_cost() {
        let prices = parse_prices(r#"{"Claude-Sonnet-4-5": {"input": 3, "output": 15, "cached_input": 0.3}, "claude": {"input": 1, "output": 1}}"#).unwrap();
        let p = price_of(&prices, "claude-sonnet-4-5-20250929").unwrap();
        assert_eq!(p.input, 3.0);
        assert_eq!(price_of(&prices, "claude-haiku").unwrap().input, 1.0);
        assert!(price_of(&prices, "gpt-5").is_none());
        // 1M input of which 500k cached, 100k output: 0.5*3 + 0.5*0.3 + 0.1*15
        assert!((cost_of(p, 1_000_000, 100_000, 500_000) - 3.15).abs() < 1e-9);
        assert!(parse_prices(r#"{"x": {"input": -1, "output": 1}}"#).is_err());
    }

    #[test]
    fn arrays_are_escaped() {
        assert_eq!(ch_str_array(&["a'b".into(), "c\\d".into()]), r"['a\'b','c\\d']");
        assert_eq!(ch_f64_array(&[3.0, 0.25]), "[3.0,0.25]");
    }
}
