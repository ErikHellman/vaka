//! Per-project grouping control: fingerprint rules, stack trace (in-app) rules, issue merge and
//! unmerge.
//!
//! Rules text, one rule per line (`#` starts a comment):
//!
//! ```text
//! # Fingerprint rule: matchers -> fingerprint parts [title="..."]; first match wins.
//! error.type:DatabaseError error.value:"*connection refused*" -> database-unavailable
//! function:fetch* path:**/api/** -> {{ default }}, {{ tags.endpoint }}
//! level:warning message:"Retrying *" -> retries title="Retries: {{ message }}"
//!
//! # Stack trace rule: stack.<function|module|path|package>:<glob> ... +app | -app; last match wins.
//! stack.path:**/node_modules/** -app
//! stack.module:com.example.* +app
//! ```

use crate::auth::{ApiError, Principal};
use crate::db::RowExt;
use crate::models::{ExceptionData, Frame};
use crate::query::{issue_for, project_for, short_id, QResult};
use crate::state::AppState;
use crate::util::{iso_time, now_ms};
use once_cell::sync::Lazy;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};

const MAX_RULES_BYTES: usize = 64 * 1024;
const CACHE_TTL_MS: i64 = 30_000;

#[derive(Debug, Clone, PartialEq)]
enum Key {
    Type,
    Value,
    Message,
    Module,
    Function,
    Path,
    Package,
    App,
    Level,
    Release,
    Environment,
    Platform,
    Tag(String),
}

impl Key {
    fn parse(s: &str) -> Option<Key> {
        Some(match s {
            "error.type" | "type" => Key::Type,
            "error.value" | "value" => Key::Value,
            "message" => Key::Message,
            "module" => Key::Module,
            "function" => Key::Function,
            "path" => Key::Path,
            "package" => Key::Package,
            "app" => Key::App,
            "level" => Key::Level,
            "release" => Key::Release,
            "environment" => Key::Environment,
            "platform" => Key::Platform,
            _ => Key::Tag(s.strip_prefix("tags.")?.to_string()),
        })
    }

    fn name(&self) -> String {
        match self {
            Key::Type => "error.type".into(),
            Key::Value => "error.value".into(),
            Key::Message => "message".into(),
            Key::Module => "module".into(),
            Key::Function => "function".into(),
            Key::Path => "path".into(),
            Key::Package => "package".into(),
            Key::App => "app".into(),
            Key::Level => "level".into(),
            Key::Release => "release".into(),
            Key::Environment => "environment".into(),
            Key::Platform => "platform".into(),
            Key::Tag(t) => format!("tags.{t}"),
        }
    }

    fn is_frame(&self) -> bool {
        matches!(self, Key::Module | Key::Function | Key::Path | Key::Package | Key::App)
    }
}

#[derive(Debug, Clone)]
struct Matcher {
    key: Key,
    negate: bool,
    pattern: String,
}

impl Matcher {
    fn text(&self) -> String {
        let v = if self.pattern.contains(char::is_whitespace) { format!("\"{}\"", self.pattern) } else { self.pattern.clone() };
        format!("{}{}:{}", if self.negate { "!" } else { "" }, self.key.name(), v)
    }
}

#[derive(Debug, Clone)]
pub struct FingerprintRule {
    matchers: Vec<Matcher>,
    parts: Vec<String>,
    title: Option<String>,
    line: usize,
    text: String,
}

#[derive(Debug, Clone)]
pub struct StackRule {
    matchers: Vec<Matcher>,
    in_app: bool,
    line: usize,
    text: String,
}

#[derive(Debug, Clone, Default)]
pub struct Rules {
    pub fingerprint: Vec<FingerprintRule>,
    pub stack: Vec<StackRule>,
}

/// Split a rule line into tokens, keeping double-quoted strings (with `\"` escapes) together.
fn tokenize(line: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if quoted => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if quoted {
        return Err("unterminated quote".into());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    Ok(out)
}

fn parse_matcher(tok: &str, stack: bool) -> Result<Matcher, String> {
    let (negate, tok) = match tok.strip_prefix('!') {
        Some(t) => (true, t),
        None => (false, tok),
    };
    let (key, pattern) = tok.split_once(':').ok_or_else(|| format!("`{tok}` is not a matcher (expected key:pattern)"))?;
    if pattern.is_empty() {
        return Err(format!("`{tok}` has an empty pattern"));
    }
    let key = if stack {
        let k = key.strip_prefix("stack.").ok_or_else(|| format!("stack rules only take stack.* matchers, not `{key}`"))?;
        Key::parse(k).filter(|k| k.is_frame()).ok_or_else(|| format!("unknown stack matcher `{key}` (use stack.function, stack.module, stack.path, stack.package or stack.app)"))?
    } else {
        Key::parse(key).ok_or_else(|| format!("unknown matcher `{key}`"))?
    };
    if key == Key::App && !matches!(pattern, "yes" | "no" | "true" | "false") {
        return Err("app: takes yes or no".into());
    }
    Ok(Matcher { key, negate, pattern: pattern.to_string() })
}

/// Parse rules text. Returns the rules that parsed and one problem per bad line.
pub fn parse(text: &str) -> (Rules, Vec<String>) {
    let mut rules = Rules::default();
    let mut problems = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line_no = i + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        match parse_line(line, line_no) {
            Ok(Parsed::Fp(r)) => rules.fingerprint.push(r),
            Ok(Parsed::Stack(r)) => rules.stack.push(r),
            Err(e) => problems.push(format!("line {line_no}: {e}")),
        }
    }
    (rules, problems)
}

enum Parsed {
    Fp(FingerprintRule),
    Stack(StackRule),
}

fn parse_line(line: &str, line_no: usize) -> Result<Parsed, String> {
    if let Some((lhs, rhs)) = line.split_once("->") {
        let matchers = tokenize(lhs)?.iter().map(|t| parse_matcher(t, false)).collect::<Result<Vec<_>, _>>()?;
        if matchers.is_empty() {
            return Err("a fingerprint rule needs at least one matcher before ->".into());
        }
        let (parts_text, title) = match rhs.find("title=") {
            Some(at) => {
                let t = tokenize(&rhs[at + "title=".len()..])?;
                (&rhs[..at], Some(t.join(" ")))
            }
            None => (rhs, None),
        };
        let parts: Vec<String> = parts_text.split(',').map(|p| p.trim().trim_matches('"').to_string()).filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            return Err("a fingerprint rule needs at least one fingerprint part after ->".into());
        }
        for p in &parts {
            check_vars(p)?;
        }
        if let Some(t) = &title {
            check_vars(t)?;
        }
        return Ok(Parsed::Fp(FingerprintRule { matchers, parts, title, line: line_no, text: line.to_string() }));
    }
    let mut toks = tokenize(line)?;
    let action = toks.pop().unwrap_or_default();
    let in_app = match action.as_str() {
        "+app" => true,
        "-app" => false,
        _ => return Err("expected `matchers -> fingerprint` or `stack.* matchers +app|-app`".into()),
    };
    let matchers = toks.iter().map(|t| parse_matcher(t, true)).collect::<Result<Vec<_>, _>>()?;
    if matchers.is_empty() {
        return Err("a stack rule needs at least one stack.* matcher".into());
    }
    Ok(Parsed::Stack(StackRule { matchers, in_app, line: line_no, text: line.to_string() }))
}

const VARS: &[&str] = &["default", "type", "error.type", "value", "error.value", "message", "function", "module", "path", "level", "release", "environment", "platform"];

fn check_vars(s: &str) -> Result<(), String> {
    let mut rest = s;
    while let Some(start) = rest.find("{{") {
        let end = rest[start..].find("}}").ok_or_else(|| format!("unclosed {{{{ in `{s}`"))? + start;
        let var = rest[start + 2..end].trim();
        if !VARS.contains(&var) && !var.starts_with("tags.") {
            return Err(format!("unknown variable {{{{ {var} }}}} (use default, type, value, message, function, module, path, level, release, environment, platform or tags.<key>)"));
        }
        rest = &rest[end + 2..];
    }
    Ok(())
}

/// Case-insensitive wildcard match where `*` matches any run of characters and `?` one.
fn wild(pattern: &str, text: &str) -> bool {
    fn go(p: &[char], t: &[char]) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some('*') => (0..=t.len()).any(|i| go(&p[1..], &t[i..])),
            Some('?') => !t.is_empty() && go(&p[1..], &t[1..]),
            Some(c) => t.first() == Some(c) && go(&p[1..], &t[1..]),
        }
    }
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    go(&p, &t)
}

fn frame_path(f: &Frame) -> String {
    let p = f.abs_path.as_deref().or(f.filename.as_deref()).unwrap_or("");
    crate::ownership::clean_path(p)
}

fn frame_value(key: &Key, f: &Frame) -> Option<String> {
    match key {
        Key::Function => f.function.clone(),
        Key::Module => f.module.clone(),
        Key::Path => Some(frame_path(f)).filter(|p| !p.is_empty()),
        Key::Package => f.package.clone(),
        Key::App => Some(if f.in_app.unwrap_or(true) { "yes".into() } else { "no".into() }),
        _ => None,
    }
}

fn frame_matches(m: &Matcher, f: &Frame) -> bool {
    let hit = match frame_value(&m.key, f) {
        Some(v) => match m.key {
            Key::Path => {
                let pat = m.pattern.to_lowercase();
                let v = v.to_lowercase();
                crate::ownership::glob(&pat, &v) || crate::ownership::glob(&format!("**/{pat}"), &v)
            }
            Key::App => matches!(m.pattern.as_str(), "yes" | "true") == (v == "yes"),
            _ => wild(&m.pattern, &v),
        },
        None => false,
    };
    hit != m.negate
}

/// Apply stack trace rules to every frame: the last matching rule sets `in_app`.
pub fn apply_stack_rules(rules: &Rules, exceptions: &mut [ExceptionData]) -> usize {
    if rules.stack.is_empty() {
        return 0;
    }
    let mut changed = 0;
    for exc in exceptions.iter_mut() {
        for f in exc.stacktrace.iter_mut() {
            if let Some(r) = rules.stack.iter().rev().find(|r| r.matchers.iter().all(|m| frame_matches(m, f))) {
                if f.in_app != Some(r.in_app) {
                    changed += 1;
                }
                f.in_app = Some(r.in_app);
            }
        }
    }
    changed
}

/// What fingerprint rules look at.
pub struct EventView<'a> {
    pub platform: &'a str,
    pub exceptions: &'a [ExceptionData],
    pub message: &'a str,
    pub level: &'a str,
    pub release: &'a str,
    pub environment: &'a str,
    pub tags: &'a BTreeMap<String, Value>,
}

impl EventView<'_> {
    fn first(&self) -> Option<&ExceptionData> {
        self.exceptions.first()
    }

    fn scalar(&self, key: &Key) -> Option<String> {
        Some(match key {
            Key::Type => self.first()?.ty.clone(),
            Key::Value => self.first()?.value.clone(),
            Key::Message => {
                if self.message.is_empty() {
                    self.first()?.value.clone()
                } else {
                    self.message.to_string()
                }
            }
            Key::Level => self.level.to_string(),
            Key::Release => self.release.to_string(),
            Key::Environment => self.environment.to_string(),
            Key::Platform => self.platform.to_string(),
            Key::Tag(t) => crate::models::value_to_string(self.tags.get(t)?),
            _ => return None,
        })
    }

    fn matches(&self, m: &Matcher) -> bool {
        if m.key.is_frame() {
            // A frame matcher matches when any frame of any exception matches.
            let any = self.exceptions.iter().flat_map(|e| e.stacktrace.iter()).any(|f| frame_matches(&Matcher { negate: false, ..m.clone() }, f));
            return any != m.negate;
        }
        let hit = match self.scalar(&m.key) {
            Some(v) => wild(&m.pattern, &v),
            None => false,
        };
        hit != m.negate
    }

    fn top_frame(&self) -> Option<&Frame> {
        let frames = &self.first()?.stacktrace;
        frames.iter().find(|f| f.in_app.unwrap_or(true) && f.function.is_some()).or_else(|| frames.iter().find(|f| f.function.is_some()))
    }

    fn var(&self, name: &str, default_fp: &str) -> String {
        match name {
            "default" => default_fp.to_string(),
            "type" | "error.type" => self.first().map(|e| e.ty.clone()).unwrap_or_default(),
            "value" | "error.value" => crate::grouping::normalize_message(&self.first().map(|e| e.value.clone()).unwrap_or_default()),
            "message" => crate::grouping::normalize_message(&self.scalar(&Key::Message).unwrap_or_default()),
            "function" => self.top_frame().and_then(|f| f.function.clone()).unwrap_or_default(),
            "module" => self.top_frame().and_then(|f| f.module.clone()).unwrap_or_default(),
            "path" => self.top_frame().map(frame_path).unwrap_or_default(),
            "level" => self.level.to_string(),
            "release" => self.release.to_string(),
            "environment" => self.environment.to_string(),
            "platform" => self.platform.to_string(),
            t => t.strip_prefix("tags.").and_then(|k| self.tags.get(k)).map(crate::models::value_to_string).unwrap_or_default(),
        }
    }

    fn expand(&self, s: &str, default_fp: &str) -> String {
        let mut out = String::new();
        let mut rest = s;
        while let Some(start) = rest.find("{{") {
            out.push_str(&rest[..start]);
            let Some(end) = rest[start..].find("}}").map(|e| e + start) else { break };
            out.push_str(&self.var(rest[start + 2..end].trim(), default_fp));
            rest = &rest[end + 2..];
        }
        out.push_str(rest);
        out
    }
}

/// The grouping decision for one event.
#[derive(Debug, Clone)]
pub struct Grouping {
    pub fingerprint: String,
    pub default_fingerprint: String,
    pub title: Option<String>,
    /// "rule" (a fingerprint rule matched), "sdk" (the event's own fingerprint) or "default".
    pub source: &'static str,
    pub rule: Option<String>,
    pub parts: Vec<String>,
}

fn hash_parts(parts: &[String]) -> String {
    let mut h = Sha256::new();
    h.update(b"custom\0");
    for p in parts {
        h.update(p.as_bytes());
        h.update(b"\0");
    }
    hex::encode(&h.finalize()[..16])
}

/// Group an event: the first matching fingerprint rule wins, then the SDK-sent fingerprint
/// (`{{ default }}` allowed in either), then the built-in stack-based fingerprint.
pub fn group(rules: &Rules, ev: &EventView, sdk_fingerprint: Option<&[String]>) -> Grouping {
    let default_fp = crate::grouping::fingerprint(ev.platform, ev.exceptions, Some(ev.message), None);
    if let Some(r) = rules.fingerprint.iter().find(|r| r.matchers.iter().all(|m| ev.matches(m))) {
        let parts: Vec<String> = r.parts.iter().map(|p| ev.expand(p, &default_fp)).collect();
        return Grouping {
            fingerprint: hash_parts(&parts),
            default_fingerprint: default_fp.clone(),
            title: r.title.as_ref().map(|t| crate::util::truncate(&ev.expand(t, &default_fp), 200)),
            source: "rule",
            rule: Some(format!("line {}: {}", r.line, r.text)),
            parts,
        };
    }
    if let Some(sdk) = sdk_fingerprint.filter(|p| !p.is_empty()) {
        let parts: Vec<String> = sdk.iter().map(|p| ev.expand(p, &default_fp)).collect();
        return Grouping { fingerprint: hash_parts(&parts), default_fingerprint: default_fp, title: None, source: "sdk", rule: None, parts };
    }
    Grouping { fingerprint: default_fp.clone(), default_fingerprint: default_fp, title: None, source: "default", rule: None, parts: vec![] }
}

static CACHE: Lazy<RwLock<HashMap<String, (Arc<Rules>, i64)>>> = Lazy::new(Default::default);

/// The project's parsed rules, cached for a short time.
pub async fn for_project(state: &AppState, project_id: &str) -> Arc<Rules> {
    let now = now_ms();
    if let Some((r, at)) = CACHE.read().unwrap().get(project_id) {
        if now - at < CACHE_TTL_MS {
            return r.clone();
        }
    }
    let text = sqlx::query("SELECT rules FROM grouping_rules WHERE project_id = $1")
        .bind(project_id)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten()
        .map(|r| r.s("rules"))
        .unwrap_or_default();
    let rules = Arc::new(parse(&text).0);
    CACHE.write().unwrap().insert(project_id.to_string(), (rules.clone(), now));
    rules
}

fn rules_json(rules: &Rules) -> Value {
    json!({
        "fingerprint_rules": rules.fingerprint.iter().map(|r| json!({
            "line": r.line, "rule": r.text, "matchers": r.matchers.iter().map(Matcher::text).collect::<Vec<_>>(), "fingerprint": r.parts, "title": r.title,
        })).collect::<Vec<_>>(),
        "stack_rules": rules.stack.iter().map(|r| json!({
            "line": r.line, "rule": r.text, "matchers": r.matchers.iter().map(Matcher::text).collect::<Vec<_>>(), "in_app": r.in_app,
        })).collect::<Vec<_>>(),
    })
}

pub async fn get_rules(state: &AppState, p: &Principal, project: &str) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    let row = sqlx::query("SELECT rules, updated_at, updated_by FROM grouping_rules WHERE project_id = $1").bind(&proj.id).fetch_optional(&state.db).await?;
    let text = row.as_ref().map(|r| r.s("rules")).unwrap_or_default();
    let (rules, problems) = parse(&text);
    Ok(json!({
        "project": proj.slug,
        "rules": text,
        "parsed": rules_json(&rules),
        "problems": problems,
        "updated_at": row.as_ref().map(|r| iso_time(r.i("updated_at"))),
        "updated_by": row.as_ref().map(|r| r.s("updated_by")),
    }))
}

pub async fn set_rules(state: &AppState, p: &Principal, project: &str, text: &str) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    if !p.can_write(&proj.id) {
        return Err(ApiError::forbidden());
    }
    if text.len() > MAX_RULES_BYTES {
        return Err(ApiError::bad("grouping rules are limited to 64 KB"));
    }
    let (rules, problems) = parse(text);
    if !problems.is_empty() {
        return Err(ApiError::bad(format!("invalid grouping rules: {}", problems.join("; "))));
    }
    sqlx::query(
        "INSERT INTO grouping_rules (project_id, rules, updated_at, updated_by) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (project_id) DO UPDATE SET rules = excluded.rules, updated_at = excluded.updated_at, updated_by = excluded.updated_by",
    )
    .bind(&proj.id)
    .bind(text)
    .bind(now_ms())
    .bind(p.label())
    .execute(&state.db)
    .await?;
    CACHE.write().unwrap().remove(&proj.id);
    crate::auth::audit(state, &p.label(), "set_grouping_rules", &proj.id, &proj.slug).await;
    Ok(json!({
        "project": proj.slug,
        "parsed": rules_json(&rules),
        "note": "Rules apply to events received from now on; existing issues keep their events. Use merge_issues to combine existing issues.",
    }))
}

/// Which issue would an event go to under the current (or proposed) rules?
pub async fn preview(state: &AppState, p: &Principal, project: &str, event_id: &str, rules_text: Option<&str>) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    let rules = match rules_text {
        Some(t) => {
            let (r, problems) = parse(t);
            if !problems.is_empty() {
                return Err(ApiError::bad(format!("invalid grouping rules: {}", problems.join("; "))));
            }
            Arc::new(r)
        }
        None => for_project(state, &proj.id).await,
    };
    let rows = state
        .ch
        .query(
            "SELECT issue_id, fingerprint, platform, level, release, environment, message, exceptions, tags \
             FROM errors WHERE project_id = {p:String} AND event_id = toUUIDOrZero({e:String}) LIMIT 1 FORMAT JSON",
            &[("p", proj.id.clone()), ("e", event_id.to_string())],
        )
        .await?;
    let row = rows.first().ok_or_else(|| ApiError::not_found("event"))?;
    let st = |k: &str| row[k].as_str().unwrap_or("").to_string();
    let mut exceptions: Vec<ExceptionData> = serde_json::from_str(&st("exceptions")).unwrap_or_default();
    let tags: BTreeMap<String, Value> = row["tags"].as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
    let changed_frames = apply_stack_rules(&rules, &mut exceptions);
    let (platform, level, release, environment, message) = (st("platform"), st("level"), st("release"), st("environment"), st("message"));
    let ev = EventView { platform: &platform, exceptions: &exceptions, message: &message, level: &level, release: &release, environment: &environment, tags: &tags };
    let g = group(&rules, &ev, None);
    let current = crate::query::get_issue_row(state, &st("issue_id")).await?;
    let target_id = resolve_fingerprint(state, &proj.id, &g.fingerprint).await?;
    let target = match &target_id {
        Some(id) => crate::query::get_issue_row(state, id).await?,
        None => None,
    };
    let slim = |i: &Value| json!({"short_id": i["short_id"], "title": i["title"], "status": i["status"]});
    let same = target.as_ref().zip(current.as_ref()).map(|(t, c)| t["id"] == c["id"]).unwrap_or(false);
    Ok(json!({
        "event_id": event_id,
        "fingerprint": g.fingerprint,
        "source": g.source,
        "matched_rule": g.rule,
        "fingerprint_parts": g.parts,
        "default_fingerprint": g.default_fingerprint,
        "title": g.title,
        "frames_changed_by_stack_rules": changed_frames,
        "current_issue": current.as_ref().map(slim),
        "would_group_into": match &target { Some(t) => slim(t), None => json!("a new issue") },
        "changes_issue": !same,
        "note": "The SDK-sent fingerprint of stored events is not kept, so this preview ignores it.",
    }))
}

/// The issue a fingerprint belongs to: a merge redirect first, else the issue with that fingerprint.
pub async fn resolve_fingerprint(state: &AppState, project_id: &str, fingerprint: &str) -> anyhow::Result<Option<String>> {
    if let Some(r) = sqlx::query("SELECT issue_id FROM issue_fingerprints WHERE project_id = $1 AND fingerprint = $2")
        .bind(project_id)
        .bind(fingerprint)
        .fetch_optional(&state.db)
        .await?
    {
        return Ok(Some(r.s("issue_id")));
    }
    Ok(sqlx::query("SELECT id FROM issues WHERE project_id = $1 AND fingerprint = $2")
        .bind(project_id)
        .bind(fingerprint)
        .fetch_optional(&state.db)
        .await?
        .map(|r| r.s("id")))
}

/// Move stored error events from some issues to another.
async fn move_events(state: &AppState, project_id: &str, from: &[String], to: &str, fingerprint: Option<&str>) -> anyhow::Result<()> {
    let from = serde_json::to_string(from)?.replace('"', "'");
    let fp_filter = if fingerprint.is_some() { " AND fingerprint = {f:String}" } else { "" };
    let params = [("p", project_id.to_string()), ("t", to.to_string()), ("f", fingerprint.unwrap_or("").to_string()), ("from", from)];
    // `issue_id` is part of the sort key, so rows are copied and the originals deleted.
    state
        .ch
        .execute_with(
            &format!("INSERT INTO errors SELECT * REPLACE ({{t:String}} AS issue_id) FROM errors WHERE project_id = {{p:String}} AND has({{from:Array(String)}}, issue_id){fp_filter}"),
            &params,
        )
        .await?;
    state
        .ch
        .execute_with(&format!("DELETE FROM errors WHERE project_id = {{p:String}} AND has({{from:Array(String)}}, issue_id){fp_filter}"), &params)
        .await?;
    Ok(())
}

/// Merge `sources` into `target`: their events, comments, links and feedback move to the target,
/// and future events with their fingerprints go to the target.
pub async fn merge(state: &AppState, p: &Principal, target: &str, sources: &[String]) -> QResult<Value> {
    if sources.is_empty() {
        return Err(ApiError::bad("give at least one issue to merge into the target"));
    }
    if sources.len() > 50 {
        return Err(ApiError::bad("merge at most 50 issues at a time"));
    }
    let t = issue_for(state, p, target).await?;
    let project_id = t["project_id"].as_str().unwrap_or("").to_string();
    if !p.can_write(&project_id) {
        return Err(ApiError::forbidden());
    }
    if t["status"] == "merged" {
        return Err(ApiError::bad(format!("{} was merged into {}; merge into that issue instead", t["short_id"].as_str().unwrap_or(""), t["merged_into"].as_str().unwrap_or("?"))));
    }
    let tid = t["id"].as_str().unwrap_or("").to_string();
    let mut src = Vec::new();
    for s in sources {
        let i = issue_for(state, p, s).await?;
        if i["project_id"] != t["project_id"] {
            return Err(ApiError::bad(format!("{s} is in another project")));
        }
        if i["id"] == t["id"] {
            return Err(ApiError::bad("an issue cannot be merged into itself"));
        }
        if i["status"] == "merged" {
            return Err(ApiError::bad(format!("{s} is already merged into {}", i["merged_into"].as_str().unwrap_or("?"))));
        }
        if !src.iter().any(|x: &Value| x["id"] == i["id"]) {
            src.push(i);
        }
    }
    let ids: Vec<String> = src.iter().map(|i| i["id"].as_str().unwrap_or("").to_string()).collect();
    // Events first: if this fails nothing has changed and the merge can simply be retried.
    move_events(state, &project_id, &ids, &tid, None).await?;
    let now = now_ms();
    let mut tx = state.db.begin().await?;
    for id in &ids {
        let row = sqlx::query("SELECT fingerprint, times_seen, first_seen, last_seen, first_release FROM issues WHERE id = $1").bind(id).fetch_one(&mut *tx).await?;
        sqlx::query(
            "INSERT INTO issue_fingerprints (project_id, fingerprint, issue_id, created_at) VALUES ($1, $2, $3, $4) \
             ON CONFLICT (project_id, fingerprint) DO UPDATE SET issue_id = excluded.issue_id",
        )
        .bind(&project_id).bind(row.s("fingerprint")).bind(&tid).bind(now)
        .execute(&mut *tx).await?;
        sqlx::query("UPDATE issue_fingerprints SET issue_id = $1 WHERE issue_id = $2").bind(&tid).bind(id).execute(&mut *tx).await?;
        sqlx::query("UPDATE issues SET merged_into = $1 WHERE merged_into = $2").bind(&tid).bind(id).execute(&mut *tx).await?;
        sqlx::query("UPDATE issues SET status = 'merged', merged_into = $1 WHERE id = $2").bind(&tid).bind(id).execute(&mut *tx).await?;
        sqlx::query(
            "UPDATE issues SET times_seen = times_seen + $1, \
             first_release = CASE WHEN first_seen > $2 THEN $3 ELSE first_release END, \
             first_seen = CASE WHEN first_seen > $2 THEN $2 ELSE first_seen END, \
             last_seen = CASE WHEN last_seen < $4 THEN $4 ELSE last_seen END WHERE id = $5",
        )
        .bind(row.i("times_seen")).bind(row.i("first_seen")).bind(row.s("first_release")).bind(row.i("last_seen")).bind(&tid)
        .execute(&mut *tx).await?;
        for table in ["issue_comments", "issue_links", "feedback"] {
            sqlx::query(&format!("UPDATE {table} SET issue_id = $1 WHERE issue_id = $2")).bind(&tid).bind(id).execute(&mut *tx).await?;
        }
    }
    tx.commit().await?;
    let merged: Vec<Value> = src.iter().map(|i| i["short_id"].clone()).collect();
    crate::auth::audit(state, &p.label(), "merge_issues", &tid, &serde_json::to_string(&merged).unwrap_or_default()).await;
    let after = crate::query::get_issue_row(state, &tid).await?.unwrap_or(Value::Null);
    Ok(json!({"issue": after["short_id"], "merged": merged, "times_seen": after["times_seen"], "first_seen": after["first_seen"], "last_seen": after["last_seen"]}))
}

/// The fingerprints whose events make up an issue, and which of them can be split out again.
pub async fn fingerprints(state: &AppState, p: &Principal, issue: &str) -> QResult<Value> {
    let i = issue_for(state, p, issue).await?;
    let project_id = i["project_id"].as_str().unwrap_or("").to_string();
    let rows = state
        .ch
        .query(
            "SELECT fingerprint, count() AS n_events, min(timestamp) AS first_ts, max(timestamp) AS last_ts, any(exception_type) AS ex_type, \
             any(culprit) AS ex_culprit FROM errors WHERE project_id = {p:String} AND issue_id = {i:String} GROUP BY fingerprint ORDER BY n_events DESC LIMIT 100 FORMAT JSON",
            &[("p", project_id.clone()), ("i", i["id"].as_str().unwrap_or("").to_string())],
        )
        .await?;
    let merged = sqlx::query("SELECT fingerprint, short_id, title FROM issues WHERE merged_into = $1").bind(i["id"].as_str().unwrap_or("")).fetch_all(&state.db).await?;
    let slug = i["project"].as_str().unwrap_or("");
    let by_fp: HashMap<String, (String, String)> = merged.iter().map(|r| (r.s("fingerprint"), (short_id(slug, r.i("short_id")), r.s("title")))).collect();
    let list: Vec<Value> = rows
        .iter()
        .map(|r| {
            let fp = r["fingerprint"].as_str().unwrap_or("").to_string();
            let from = by_fp.get(&fp);
            json!({
                "fingerprint": fp, "events": r["n_events"], "first_seen": r["first_ts"], "last_seen": r["last_ts"],
                "exception_type": r["ex_type"], "culprit": r["ex_culprit"],
                "merged_from": from.map(|(s, t)| json!({"short_id": s, "title": t})),
                "can_unmerge": from.is_some(),
            })
        })
        .collect();
    Ok(json!({"issue": i["short_id"], "fingerprints": list}))
}

/// Split the events of one merged-in fingerprint back out into its original issue.
pub async fn unmerge(state: &AppState, p: &Principal, issue: &str, fingerprint: &str) -> QResult<Value> {
    let t = issue_for(state, p, issue).await?;
    let project_id = t["project_id"].as_str().unwrap_or("").to_string();
    if !p.can_write(&project_id) {
        return Err(ApiError::forbidden());
    }
    let tid = t["id"].as_str().unwrap_or("").to_string();
    let src = sqlx::query("SELECT id, short_id FROM issues WHERE project_id = $1 AND fingerprint = $2 AND merged_into = $3")
        .bind(&project_id)
        .bind(fingerprint)
        .bind(&tid)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| ApiError::bad("that fingerprint was not merged into this issue (see list_issue_fingerprints for what can be unmerged)"))?;
    let sid = src.s("id");
    move_events(state, &project_id, std::slice::from_ref(&tid), &sid, Some(fingerprint)).await?;
    let stats = state
        .ch
        .query(
            "SELECT count() AS n_events, toUnixTimestamp64Milli(min(timestamp)) AS first_ms, toUnixTimestamp64Milli(max(timestamp)) AS last_ms \
             FROM errors WHERE project_id = {p:String} AND issue_id = {i:String} FORMAT JSON",
            &[("p", project_id.clone()), ("i", sid.clone())],
        )
        .await?;
    let num = |v: &Value| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0);
    let s = stats.first().cloned().unwrap_or(Value::Null);
    let (n, first, last) = (num(&s["n_events"]), num(&s["first_ms"]), num(&s["last_ms"]));
    let mut tx = state.db.begin().await?;
    sqlx::query("DELETE FROM issue_fingerprints WHERE project_id = $1 AND fingerprint = $2").bind(&project_id).bind(fingerprint).execute(&mut *tx).await?;
    sqlx::query(
        "UPDATE issues SET status = 'open', merged_into = NULL, times_seen = $1, \
         first_seen = CASE WHEN $2 > 0 THEN $2 ELSE first_seen END, last_seen = CASE WHEN $3 > 0 THEN $3 ELSE last_seen END WHERE id = $4",
    )
    .bind(n).bind(first).bind(last).bind(&sid)
    .execute(&mut *tx).await?;
    sqlx::query("UPDATE issues SET times_seen = CASE WHEN times_seen > $1 THEN times_seen - $1 ELSE 0 END WHERE id = $2").bind(n).bind(&tid).execute(&mut *tx).await?;
    tx.commit().await?;
    let restored = short_id(t["project"].as_str().unwrap_or(""), src.i("short_id"));
    crate::auth::audit(state, &p.label(), "unmerge_issue", &tid, &restored).await;
    Ok(json!({"issue": t["short_id"], "restored": restored, "events_moved": n}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exc(ty: &str, value: &str, frames: &[(&str, &str)]) -> ExceptionData {
        ExceptionData {
            ty: ty.into(),
            value: value.into(),
            module: None,
            stacktrace: frames
                .iter()
                .map(|(f, path)| Frame { function: Some(f.to_string()), abs_path: Some(path.to_string()), lineno: Some(1), ..Default::default() })
                .collect(),
        }
    }

    fn view<'a>(exceptions: &'a [ExceptionData], tags: &'a BTreeMap<String, Value>) -> EventView<'a> {
        EventView { platform: "javascript", exceptions, message: "", level: "error", release: "1.0", environment: "production", tags }
    }

    #[test]
    fn parses_rules_and_reports_problems() {
        let (r, problems) = parse(
            "# comment\nerror.type:DatabaseError error.value:\"*connection refused*\" -> db-down title=\"DB down: {{ value }}\"\n\
             stack.path:**/node_modules/** -app\nbogus line\nfunction:x -> {{ nope }}\n",
        );
        assert_eq!(r.fingerprint.len(), 1);
        assert_eq!(r.stack.len(), 1);
        assert_eq!(r.fingerprint[0].title.as_deref(), Some("DB down: {{ value }}"));
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].starts_with("line 4"));
        assert!(problems[1].contains("unknown variable"));
    }

    #[test]
    fn fingerprint_rule_groups_different_stacks_together() {
        let (rules, _) = parse("error.type:DatabaseError error.value:\"*connection refused*\" -> db-down\n");
        let tags = BTreeMap::new();
        let a = [exc("DatabaseError", "connection refused on 10.0.0.1", &[("query", "/app/db.js")])];
        let b = [exc("DatabaseError", "Connection refused (pool)", &[("other", "/app/x.js")])];
        let ga = group(&rules, &view(&a, &tags), None);
        let gb = group(&rules, &view(&b, &tags), None);
        assert_eq!(ga.source, "rule");
        assert_eq!(ga.fingerprint, gb.fingerprint);
        let c = [exc("DatabaseError", "timeout", &[("query", "/app/db.js")])];
        assert_eq!(group(&rules, &view(&c, &tags), None).source, "default");
    }

    #[test]
    fn default_variable_and_tags_split_issues() {
        let (rules, _) = parse("function:fetch* -> {{ default }}, {{ tags.endpoint }}\n");
        let e = [exc("TypeError", "x", &[("fetchUser", "/app/api.js")])];
        let mut t1 = BTreeMap::new();
        t1.insert("endpoint".to_string(), json!("/users"));
        let mut t2 = BTreeMap::new();
        t2.insert("endpoint".to_string(), json!("/orders"));
        let g1 = group(&rules, &view(&e, &t1), None);
        let g2 = group(&rules, &view(&e, &t2), None);
        assert_ne!(g1.fingerprint, g2.fingerprint);
        assert_eq!(g1.parts[0], g1.default_fingerprint);
        assert_eq!(g1.parts[1], "/users");
    }

    #[test]
    fn negation_and_first_match_wins() {
        let (rules, _) = parse("!environment:production -> non-prod\nlevel:error -> errors\n");
        let tags = BTreeMap::new();
        let e = [exc("E", "v", &[])];
        let g = group(&rules, &view(&e, &tags), None);
        assert_eq!(g.parts, vec!["errors"]);
    }

    #[test]
    fn sdk_fingerprint_supports_default() {
        let rules = Rules::default();
        let tags = BTreeMap::new();
        let e = [exc("E", "v", &[("f", "/a.js")])];
        let g = group(&rules, &view(&e, &tags), Some(&["{{ default }}".to_string(), "tenant-a".to_string()]));
        assert_eq!(g.source, "sdk");
        assert_eq!(g.parts, vec![g.default_fingerprint.clone(), "tenant-a".to_string()]);
    }

    #[test]
    fn stack_rules_mark_frames_and_change_default_grouping() {
        let (rules, problems) = parse("stack.path:**/node_modules/** -app\nstack.function:myVendored* +app\n");
        assert!(problems.is_empty(), "{problems:?}");
        let mut e = vec![exc("TypeError", "x", &[("lodashThing", "webpack:///node_modules/lodash/index.js"), ("handler", "/app/src/h.js")])];
        let before = crate::grouping::culprit(&e);
        assert_eq!(apply_stack_rules(&rules, &mut e), 1);
        assert_eq!(e[0].stacktrace[0].in_app, Some(false));
        assert_eq!(e[0].stacktrace[1].in_app, None);
        assert_ne!(before, crate::grouping::culprit(&e));
        assert!(crate::grouping::culprit(&e).starts_with("handler"));
    }

    #[test]
    fn wildcards_are_case_insensitive() {
        assert!(wild("*Connection Refused*", "error: connection refused by host"));
        assert!(!wild("conn?", "connection"));
        assert!(wild("conn*", "connection"));
    }
}
