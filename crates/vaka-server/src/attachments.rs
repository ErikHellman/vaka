//! Event attachments: files an app uploads next to an error event (log tails, config, small data
//! files) and native crash minidumps. Bytes live in the artifact directory (mirrored to S3 when
//! configured); one metadata row per file links it to the event, and, once the event has been
//! processed, to its issue and user. Attachments follow project retention and `delete_user_data`.
//!
//! An attachment can arrive before its event has been processed: such rows stay `pending` and a
//! background worker links them. Rows whose event never shows up are deleted after a day.

use crate::auth::{ApiError, Principal};
use crate::db::RowExt;
use crate::feedback::Reject;
use crate::query::QResult;
use crate::state::{AppState, ProjectInfo};
use crate::util::{iso_time, new_id, now_ms, truncate};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::time::Duration;

/// Files per event (minidumps count too).
pub const MAX_FILES_PER_EVENT: i64 = 20;
/// Default text preview returned to agents.
pub const DEFAULT_TEXT_BYTES: usize = 64 * 1024;
pub const MAX_TEXT_BYTES: usize = 1024 * 1024;
/// How long an attachment waits for its event before it is dropped as an orphan.
const ORPHAN_AFTER_MS: i64 = 86_400_000;

/// Largest single attachment (`VAKA_ATTACHMENT_MAX_MB`, default 10).
pub fn max_file_bytes() -> usize {
    static V: once_cell::sync::Lazy<usize> = once_cell::sync::Lazy::new(|| env_mb("VAKA_ATTACHMENT_MAX_MB", 10));
    *V
}

/// Attachment bytes a project may upload per hour (`VAKA_ATTACHMENT_MB_PER_HOUR`, default 500).
fn hourly_budget() -> u32 {
    static V: once_cell::sync::Lazy<u32> =
        once_cell::sync::Lazy::new(|| env_mb("VAKA_ATTACHMENT_MB_PER_HOUR", 500).min(u32::MAX as usize) as u32);
    *V
}

fn env_mb(name: &str, default: usize) -> usize {
    std::env::var(name).ok().and_then(|v| v.trim().parse::<usize>().ok()).filter(|v| *v > 0).unwrap_or(default).saturating_mul(1024 * 1024)
}

static BYTES: once_cell::sync::Lazy<crate::ratelimit::Limiter> = once_cell::sync::Lazy::new(|| crate::ratelimit::Limiter::new(3_600_000, 100_000));

/// One uploaded file.
pub struct Upload {
    pub name: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

/// Text when it is valid UTF-8 without NUL bytes (logs, JSON, config files).
pub fn is_text(b: &[u8]) -> bool {
    !b.contains(&0) && std::str::from_utf8(b).is_ok()
}

/// A safe file name: the last path segment, printable characters only.
pub fn clean_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("").trim();
    let s: String = base.chars().filter(|c| !c.is_control() && *c != '"').collect();
    let s = truncate(s.trim(), 200);
    if s.is_empty() || s == "." || s == ".." { "attachment".into() } else { s }
}

fn clean_content_type(ct: &str, text: bool) -> String {
    let ct = ct.split(';').next().unwrap_or("").trim().to_lowercase();
    let valid = !ct.is_empty() && ct.len() <= 100 && ct.contains('/') && ct.chars().all(|c| c.is_ascii_alphanumeric() || "/.+-_".contains(c));
    match (valid, text) {
        (true, _) => ct,
        (false, true) => "text/plain".into(),
        (false, false) => "application/octet-stream".into(),
    }
}

pub fn valid_event_id(e: &str) -> Option<String> {
    uuid::Uuid::parse_str(e.trim()).ok().map(|u| u.to_string())
}

/// Store files for one event. `kind` is `attachment` or `minidump`; minidumps start in state
/// `minidump_pending` and are stack-walked by the worker.
pub async fn store(state: &AppState, project: &ProjectInfo, event_id: &str, kind: &str, uploads: Vec<Upload>, meta: &Value) -> Result<Vec<Value>, Reject> {
    if uploads.is_empty() {
        return Err(Reject::Bad("no files: send each attachment as a multipart file part".into()));
    }
    let existing = sqlx::query("SELECT COUNT(*) AS n FROM event_attachments WHERE project_id = $1 AND event_id = $2")
        .bind(&project.id)
        .bind(event_id)
        .fetch_one(&state.db)
        .await
        .map_err(|e| Reject::Unavailable(e.to_string()))?
        .i("n");
    if existing + uploads.len() as i64 > MAX_FILES_PER_EVENT {
        return Err(Reject::Bad(format!("at most {MAX_FILES_PER_EVENT} attachments per event")));
    }
    let total: usize = uploads.iter().map(|u| u.bytes.len()).sum();
    if !BYTES.take_n(&project.id, total.min(u32::MAX as usize) as u32, hourly_budget(), now_ms()) {
        return Err(Reject::RateLimited("this project is over its hourly attachment budget, retry later".into()));
    }
    // Already-processed events link right away.
    let link = event_link(state, &project.id, event_id).await;
    let dir = format!("{}/attachments/{}/{}", state.config.artifact_dir(), project.id, event_id);
    tokio::fs::create_dir_all(&dir).await.map_err(|e| Reject::Unavailable(e.to_string()))?;
    let scrubber = project.scrub_enabled.then(|| crate::scrub::Scrubber::new(&project.scrub_fields));
    let now = now_ms();
    let mut out = Vec::new();
    for u in uploads {
        let text = kind == "attachment" && is_text(&u.bytes);
        let bytes = match (&scrubber, text) {
            (Some(s), true) => s.scrub_str(std::str::from_utf8(&u.bytes).unwrap_or("")).into_bytes(),
            _ => u.bytes,
        };
        let id = new_id();
        let path = format!("{dir}/{id}");
        let name = clean_name(&u.name);
        let ct = if kind == "minidump" { "application/x-dmp".to_string() } else { clean_content_type(&u.content_type, text) };
        let res: anyhow::Result<()> = async {
            tokio::fs::write(&path, &bytes).await?;
            crate::s3::store_artifact(state, &path).await?;
            sqlx::query(
                "INSERT INTO event_attachments (id, project_id, event_id, issue_id, user_id, kind, name, content_type, size, sha256, is_text, path, state, meta, created_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
            )
            .bind(&id)
            .bind(&project.id)
            .bind(event_id)
            .bind(link.as_ref().map(|l| l.0.clone()))
            .bind(link.as_ref().map(|l| l.1.clone()).unwrap_or_default())
            .bind(kind)
            .bind(&name)
            .bind(&ct)
            .bind(bytes.len() as i64)
            .bind(hex::encode(Sha256::digest(&bytes)))
            .bind(text as i64)
            .bind(&path)
            .bind(match (kind, link.is_some()) {
                ("minidump", _) => "minidump_pending",
                (_, true) => "linked",
                _ => "pending",
            })
            .bind(if meta.is_null() { String::new() } else { meta.to_string() })
            .bind(now)
            .execute(&state.db)
            .await?;
            Ok(())
        }
        .await;
        if let Err(e) = res {
            tracing::error!("storing attachment failed: {e:#}");
            let _ = tokio::fs::remove_file(&path).await;
            return Err(Reject::Unavailable("could not store the attachment, retry later".into()));
        }
        out.push(json!({"id": id, "name": name, "size": bytes.len(), "content_type": ct}));
    }
    Ok(out)
}

/// (issue id, user id) of a processed error event.
async fn event_link(state: &AppState, project_id: &str, event_id: &str) -> Option<(String, String)> {
    let rows = state
        .ch
        .query(
            "SELECT issue_id, user_id FROM errors WHERE project_id = {p:String} AND event_id = toString(toUUIDOrZero({e:String})) LIMIT 1",
            &[("p", project_id.to_string()), ("e", event_id.to_string())],
        )
        .await
        .ok()?;
    let r = rows.first()?;
    Some((r["issue_id"].as_str()?.to_string(), r["user_id"].as_str().unwrap_or("").to_string()))
}

// ---------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------

fn row_json(state: &AppState, r: &sqlx::any::AnyRow) -> Value {
    let id = r.s("id");
    let mut v = json!({
        "id": id,
        "event_id": r.s("event_id"),
        "issue_id": r.os("issue_id"),
        "kind": r.s("kind"),
        "name": r.s("name"),
        "content_type": r.s("content_type"),
        "size": r.i("size"),
        "sha256": r.s("sha256"),
        "is_text": r.i("is_text") != 0,
        "created_at": iso_time(r.i("created_at")),
        "url": format!("{}/api/v1/attachments/{id}/download", state.config.public_url),
    });
    if r.s("kind") == "minidump" {
        v["processing"] = json!(match r.s("state").as_str() {
            "minidump_pending" => "pending",
            "minidump_failed" => "failed",
            _ => "done",
        });
        if let Ok(m) = serde_json::from_str::<Value>(&r.s("meta")) {
            if let Some(err) = m.get("error") {
                v["processing_error"] = err.clone();
            }
        }
    }
    v
}

const COLS: &str = "id, project_id, event_id, issue_id, kind, name, content_type, size, sha256, is_text, path, state, meta, created_at";

/// Attachments of one event, oldest first.
pub async fn for_event(state: &AppState, project_id: &str, event_id: &str) -> Vec<Value> {
    sqlx::query(&format!("SELECT {COLS} FROM event_attachments WHERE project_id = $1 AND event_id = $2 ORDER BY created_at, name"))
        .bind(project_id)
        .bind(event_id)
        .fetch_all(&state.db)
        .await
        .map(|rows| rows.iter().map(|r| row_json(state, r)).collect())
        .unwrap_or_default()
}

/// Count and newest attachments across an issue's events.
pub async fn for_issue(state: &AppState, issue_id: &str) -> Value {
    let rows = sqlx::query(&format!("SELECT {COLS} FROM event_attachments WHERE issue_id = $1 ORDER BY created_at DESC LIMIT 10"))
        .bind(issue_id)
        .fetch_all(&state.db)
        .await
        .unwrap_or_default();
    let n = sqlx::query("SELECT COUNT(*) AS n FROM event_attachments WHERE issue_id = $1")
        .bind(issue_id)
        .fetch_one(&state.db)
        .await
        .map(|r| r.i("n"))
        .unwrap_or(0);
    json!({"count": n, "recent": rows.iter().map(|r| row_json(state, r)).collect::<Vec<_>>()})
}

#[derive(Debug, Default, Deserialize)]
pub struct ListParams {
    #[serde(default)]
    pub project: String,
    pub event_id: Option<String>,
    /// Issue id or short id.
    pub issue: Option<String>,
    /// attachment | minidump
    pub kind: Option<String>,
    pub limit: Option<i64>,
}

pub async fn list(state: &AppState, p: &Principal, q: ListParams) -> QResult<Value> {
    let project = crate::query::project_for(state, p, &q.project).await?;
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let mut sql = format!("SELECT {COLS} FROM event_attachments WHERE project_id = $1");
    let mut binds = vec![project.id.clone()];
    if let Some(e) = q.event_id.as_deref().filter(|e| !e.trim().is_empty()) {
        let e = valid_event_id(e).ok_or_else(|| ApiError::bad("`event_id` must be a UUID"))?;
        binds.push(e);
        sql.push_str(&format!(" AND event_id = ${}", binds.len()));
    }
    if let Some(i) = q.issue.as_deref().filter(|i| !i.trim().is_empty()) {
        let issue = crate::query::get_issue_row(state, i).await?.ok_or_else(|| ApiError::not_found("issue"))?;
        if issue["project_id"].as_str() != Some(project.id.as_str()) {
            return Err(ApiError::not_found("issue"));
        }
        binds.push(issue["id"].as_str().unwrap_or("").to_string());
        sql.push_str(&format!(" AND issue_id = ${}", binds.len()));
    }
    if let Some(k) = q.kind.as_deref().filter(|k| !k.is_empty()) {
        if !matches!(k, "attachment" | "minidump") {
            return Err(ApiError::bad("`kind` must be attachment or minidump"));
        }
        binds.push(k.to_string());
        sql.push_str(&format!(" AND kind = ${}", binds.len()));
    }
    sql.push_str(&format!(" ORDER BY created_at DESC LIMIT {limit}"));
    let mut query = sqlx::query(&sql);
    for b in &binds {
        query = query.bind(b.clone());
    }
    let rows = query.fetch_all(&state.db).await?;
    Ok(json!({"project": project.slug, "attachments": rows.iter().map(|r| row_json(state, r)).collect::<Vec<_>>()}))
}

async fn find(state: &AppState, p: &Principal, id: &str) -> QResult<sqlx::any::AnyRow> {
    let row = sqlx::query(&format!("SELECT {COLS} FROM event_attachments WHERE id = $1"))
        .bind(id.trim())
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| ApiError::not_found("attachment"))?;
    if !p.can_read(&row.s("project_id")) {
        return Err(ApiError::not_found("attachment"));
    }
    Ok(row)
}

async fn read_bytes(state: &AppState, path: &str) -> QResult<Vec<u8>> {
    if !crate::s3::ensure_local(state, path).await {
        return Err(ApiError::not_found("attachment file"));
    }
    Ok(tokio::fs::read(path).await.map_err(anyhow::Error::from)?)
}

/// (file name, content type, bytes) for a download.
pub async fn download(state: &AppState, p: &Principal, id: &str) -> QResult<(String, String, Vec<u8>)> {
    let row = find(state, p, id).await?;
    let bytes = read_bytes(state, &row.s("path")).await?;
    Ok((row.s("name"), row.s("content_type"), bytes))
}

#[derive(Debug, Default, Deserialize)]
pub struct GetParams {
    /// Bytes of text to return (default 64 KB, max 1 MB).
    pub max_bytes: Option<usize>,
    /// head | tail: which end of a long text file to return (default tail: logs end at the crash).
    pub part: Option<String>,
}

/// Metadata plus, for text files, the content (or its head or tail when long).
pub async fn get(state: &AppState, p: &Principal, id: &str, q: GetParams) -> QResult<Value> {
    let row = find(state, p, id).await?;
    let mut v = row_json(state, &row);
    if row.i("is_text") == 0 {
        v["content"] = Value::Null;
        v["note"] = json!(if row.s("kind") == "minidump" {
            "Binary minidump: its stack walk is the event's stack trace (get_event). Download the file from `url` for a debugger."
        } else {
            "Binary file: download it from `url`."
        });
        return Ok(v);
    }
    let max = q.max_bytes.unwrap_or(DEFAULT_TEXT_BYTES).clamp(1, MAX_TEXT_BYTES);
    let tail = !matches!(q.part.as_deref(), Some("head"));
    let bytes = read_bytes(state, &row.s("path")).await?;
    let (text, truncated) = slice_text(&bytes, max, tail);
    v["content"] = json!(text);
    v["truncated"] = json!(truncated);
    if truncated {
        v["part"] = json!(if tail { "tail" } else { "head" });
    }
    Ok(v)
}

/// At most `max` bytes from the start or end of UTF-8 text, cut at a character boundary
/// (and at a line boundary when one is near).
pub fn slice_text(bytes: &[u8], max: usize, tail: bool) -> (String, bool) {
    let s = String::from_utf8_lossy(bytes);
    if s.len() <= max {
        return (s.into_owned(), false);
    }
    if tail {
        let mut start = s.len() - max;
        while !s.is_char_boundary(start) {
            start += 1;
        }
        let part = &s[start..];
        let part = match part.find('\n') {
            Some(i) if i < 512 && i + 1 < part.len() => &part[i + 1..],
            _ => part,
        };
        (part.to_string(), true)
    } else {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        let part = &s[..end];
        let part = match part.rfind('\n') {
            Some(i) if part.len() - i < 512 => &part[..=i],
            _ => part,
        };
        (part.to_string(), true)
    }
}

// ---------------------------------------------------------------------------
// Linking, retention, erasure
// ---------------------------------------------------------------------------

/// Link pending attachments of processed events; drop ones whose event never arrived.
pub async fn link_pending(state: &AppState, project_id: Option<&str>) -> anyhow::Result<()> {
    let rows = match project_id {
        Some(p) => {
            sqlx::query("SELECT DISTINCT project_id, event_id FROM event_attachments WHERE state = 'pending' AND project_id = $1 LIMIT 1000")
                .bind(p)
                .fetch_all(&state.db)
                .await?
        }
        None => sqlx::query("SELECT DISTINCT project_id, event_id FROM event_attachments WHERE state = 'pending' LIMIT 500").fetch_all(&state.db).await?,
    };
    let mut by_project: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for r in rows {
        by_project.entry(r.s("project_id")).or_default().push(r.s("event_id"));
    }
    for (project, events) in by_project {
        let list = events.iter().filter_map(|e| valid_event_id(e)).map(|e| format!("'{e}'")).collect::<Vec<_>>().join(",");
        if list.is_empty() {
            continue;
        }
        let found = state
            .ch
            .query(
                &format!("SELECT event_id, any(issue_id) AS issue_id, any(user_id) AS user_id FROM errors WHERE project_id = {{p:String}} AND event_id IN ({list}) GROUP BY event_id"),
                &[("p", project.clone())],
            )
            .await?;
        for f in found {
            sqlx::query("UPDATE event_attachments SET issue_id = $1, user_id = $2, state = 'linked' WHERE project_id = $3 AND event_id = $4 AND state = 'pending'")
                .bind(f["issue_id"].as_str().unwrap_or(""))
                .bind(f["user_id"].as_str().unwrap_or(""))
                .bind(&project)
                .bind(f["event_id"].as_str().unwrap_or(""))
                .execute(&state.db)
                .await?;
        }
    }
    delete_where(state, "state = 'pending' AND created_at < $1", &[Bind::I(now_ms() - ORPHAN_AFTER_MS)]).await?;
    Ok(())
}

enum Bind {
    S(String),
    I(i64),
}

async fn delete_where(state: &AppState, cond: &str, binds: &[Bind]) -> anyhow::Result<u64> {
    let sel = format!("SELECT id, path FROM event_attachments WHERE {cond}");
    let mut q = sqlx::query(&sel);
    for b in binds {
        q = match b {
            Bind::S(s) => q.bind(s.clone()),
            Bind::I(i) => q.bind(*i),
        };
    }
    let rows = q.fetch_all(&state.db).await?;
    for r in &rows {
        // Row first: if removing the file fails, the orphan sweep (storage.rs) removes it later.
        sqlx::query("DELETE FROM event_attachments WHERE id = $1").bind(r.s("id")).execute(&state.db).await?;
        let path = r.s("path");
        let _ = tokio::fs::remove_file(&path).await;
        crate::s3::delete_artifact(state, &path).await;
        if let Some(dir) = std::path::Path::new(&path).parent() {
            let _ = tokio::fs::remove_dir(dir).await;
        }
    }
    Ok(rows.len() as u64)
}

/// Delete attachments by id (file retention).
pub async fn delete_ids(state: &AppState, project_id: &str, ids: &[String]) -> anyhow::Result<u64> {
    let mut n = 0;
    for id in ids {
        n += delete_where(state, "project_id = $1 AND id = $2", &[Bind::S(project_id.into()), Bind::S(id.clone())]).await?;
    }
    Ok(n)
}

pub async fn enforce_retention(state: &AppState, project: &ProjectInfo) -> anyhow::Result<u64> {
    let cutoff = now_ms() - project.retention_days.max(1) * 86_400_000;
    delete_where(state, "project_id = $1 AND created_at < $2", &[Bind::S(project.id.clone()), Bind::I(cutoff)]).await
}

/// Delete a user's attachments. Call before the user's errors are deleted, so pending
/// attachments can still be matched to their events.
pub async fn erase_user(state: &AppState, project_id: &str, user: &str) -> anyhow::Result<u64> {
    if let Err(e) = link_pending(state, Some(project_id)).await {
        tracing::warn!("linking attachments before erasure failed: {e:#}");
    }
    delete_where(state, "project_id = $1 AND user_id = $2 AND user_id != ''", &[Bind::S(project_id.into()), Bind::S(user.into())]).await
}

/// Stack-walks minidumps and links pending attachments every few seconds.
pub fn spawn_worker(state: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        loop {
            tick.tick().await;
            if crate::readonly::requested() {
                continue;
            }
            if let Err(e) = crate::minidumps::process_pending(&state).await {
                tracing::warn!("minidump processing failed: {e:#}");
            }
            if let Err(e) = link_pending(&state, None).await {
                tracing::warn!("attachment links failed: {e:#}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_types() {
        assert_eq!(clean_name("../../etc/passwd"), "passwd");
        assert_eq!(clean_name("C:\\logs\\app.log"), "app.log");
        assert_eq!(clean_name(".."), "attachment");
        assert_eq!(clean_name("a\"b\n.txt"), "ab.txt");
        assert_eq!(clean_content_type("text/plain; charset=utf-8", true), "text/plain");
        assert_eq!(clean_content_type("<script>", false), "application/octet-stream");
        assert_eq!(clean_content_type("", true), "text/plain");
        assert!(is_text(b"hello\nworld"));
        assert!(!is_text(b"MDMP\0\0"));
        assert!(!is_text(&[0xff, 0xfe, 0x41]));
    }

    #[test]
    fn slices_text() {
        let log = (0..100).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        let (t, cut) = slice_text(log.as_bytes(), 50, true);
        assert!(cut && t.ends_with("line 99") && t.starts_with("line ") && t.len() <= 50);
        let (h, cut) = slice_text(log.as_bytes(), 50, false);
        assert!(cut && h.starts_with("line 0\n") && h.ends_with('\n'));
        let (all, cut) = slice_text(b"short", 50, true);
        assert!(!cut && all == "short");
        let (u, _) = slice_text("ååååå".as_bytes(), 5, true);
        assert_eq!(u, "åå");
    }
}
