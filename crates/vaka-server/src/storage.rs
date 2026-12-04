//! Retention for stored files, configured per project.
//!
//! - Debug files (source maps, ProGuard mappings, native debug files): keep the newest N releases,
//!   optionally cap their age and total size, and drop uploads that symbolication can never read
//!   because a newer upload replaced them (duplicates). Releases that still get errors are kept.
//! - Event attachments and minidumps: already follow the project's event retention; a shorter
//!   age and a size budget can be set on top.
//! - A sweep removes files that no database row points to (interrupted uploads, replay segments
//!   whose ClickHouse rows expired before the hourly job saw them, failed deletes).
//!
//! Rows are always deleted before their files, and a file is only removed once no row refers
//! to it, so a failure leaves at worst an orphaned file that the next sweep removes.

use crate::db::RowExt;
use crate::state::{AppState, ProjectInfo};
use crate::util::now_ms;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, SystemTime};

const DAY_MS: i64 = 86_400_000;
const MB: i64 = 1_048_576;
/// Files younger than this are never treated as orphans (an upload may still be writing them).
const ORPHAN_GRACE: Duration = Duration::from_secs(6 * 3600);
/// Replay segment files are written before their ClickHouse row; give the row a day.
const REPLAY_ORPHAN_GRACE: Duration = Duration::from_secs(26 * 3600);

/// A project's file retention settings.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct FilePolicy {
    /// Keep debug files of this many newest releases (by upload time). 0 = no limit.
    pub debug_keep_releases: i64,
    /// Never delete debug files of a release that had errors in this many days. 0 = off.
    pub debug_active_days: i64,
    /// Delete debug files of releases whose newest upload is older than this. 0 = off.
    pub debug_max_age_days: i64,
    /// Delete the oldest releases' debug files while the project uses more than this (default
    /// 2 GB, well under `VAKA_ARTIFACT_QUOTA_MB`). 0 = off.
    pub debug_max_storage_mb: i64,
    /// Delete uploads that a newer upload of the same file replaced, and store identical
    /// uploads only once.
    pub debug_dedupe: bool,
    /// Delete attachments and minidumps older than this (when shorter than the event
    /// retention). 0 = event retention.
    pub attachment_max_age_days: i64,
    /// Delete the oldest attachments while the project uses more than this (default 1 GB). 0 = off.
    pub attachment_max_storage_mb: i64,
}

impl Default for FilePolicy {
    fn default() -> Self {
        Self {
            debug_keep_releases: 10,
            debug_active_days: 30,
            debug_max_age_days: 0,
            debug_max_storage_mb: 2048,
            debug_dedupe: true,
            attachment_max_age_days: 0,
            attachment_max_storage_mb: 1024,
        }
    }
}

/// A partial update of [`FilePolicy`] (REST PATCH and MCP update_project).
#[derive(Deserialize, Default, Debug)]
#[serde(deny_unknown_fields)]
pub struct FilePolicyUpdate {
    pub debug_keep_releases: Option<i64>,
    pub debug_active_days: Option<i64>,
    pub debug_max_age_days: Option<i64>,
    pub debug_max_storage_mb: Option<i64>,
    pub debug_dedupe: Option<bool>,
    pub attachment_max_age_days: Option<i64>,
    pub attachment_max_storage_mb: Option<i64>,
}

impl FilePolicyUpdate {
    pub fn validate(&self) -> Result<(), String> {
        let checks = [
            ("debug_keep_releases", self.debug_keep_releases, 1000),
            ("debug_active_days", self.debug_active_days, 365),
            ("debug_max_age_days", self.debug_max_age_days, 3650),
            ("debug_max_storage_mb", self.debug_max_storage_mb, 10_000_000),
            ("attachment_max_age_days", self.attachment_max_age_days, 3650),
            ("attachment_max_storage_mb", self.attachment_max_storage_mb, 10_000_000),
        ];
        for (name, v, max) in checks {
            if let Some(v) = v {
                if !(0..=max).contains(&v) {
                    return Err(format!("file_retention.{name} must be between 0 and {max} (0 turns it off)"));
                }
            }
        }
        Ok(())
    }

    pub fn summary(&self) -> String {
        serde_json::to_value(FilePolicyEcho(self)).map(|v| v.to_string()).unwrap_or_default()
    }
}

struct FilePolicyEcho<'a>(&'a FilePolicyUpdate);

impl Serialize for FilePolicyEcho<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let u = self.0;
        let mut m = serde_json::Map::new();
        let mut put = |k: &str, v: Option<Value>| {
            if let Some(v) = v {
                m.insert(k.into(), v);
            }
        };
        put("debug_keep_releases", u.debug_keep_releases.map(Value::from));
        put("debug_active_days", u.debug_active_days.map(Value::from));
        put("debug_max_age_days", u.debug_max_age_days.map(Value::from));
        put("debug_max_storage_mb", u.debug_max_storage_mb.map(Value::from));
        put("debug_dedupe", u.debug_dedupe.map(Value::from));
        put("attachment_max_age_days", u.attachment_max_age_days.map(Value::from));
        put("attachment_max_storage_mb", u.attachment_max_storage_mb.map(Value::from));
        m.serialize(s)
    }
}

const POLICY_COLS: &str = "debug_keep_releases, debug_active_days, debug_max_age_days, debug_max_storage_mb, debug_dedupe, \
    attachment_max_age_days, attachment_max_storage_mb";

pub async fn load_policy(state: &AppState, project_id: &str) -> anyhow::Result<FilePolicy> {
    let r = sqlx::query(&format!("SELECT {POLICY_COLS} FROM projects WHERE id = $1"))
        .bind(project_id)
        .fetch_optional(&state.db)
        .await?;
    Ok(match r {
        Some(r) => FilePolicy {
            debug_keep_releases: r.i("debug_keep_releases"),
            debug_active_days: r.i("debug_active_days"),
            debug_max_age_days: r.i("debug_max_age_days"),
            debug_max_storage_mb: r.i("debug_max_storage_mb"),
            debug_dedupe: r.i("debug_dedupe") != 0,
            attachment_max_age_days: r.i("attachment_max_age_days"),
            attachment_max_storage_mb: r.i("attachment_max_storage_mb"),
        },
        None => FilePolicy::default(),
    })
}

pub async fn save_policy(state: &AppState, project_id: &str, u: &FilePolicyUpdate) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE projects SET debug_keep_releases = COALESCE($1, debug_keep_releases), debug_active_days = COALESCE($2, debug_active_days), \
         debug_max_age_days = COALESCE($3, debug_max_age_days), debug_max_storage_mb = COALESCE($4, debug_max_storage_mb), \
         debug_dedupe = COALESCE($5, debug_dedupe), attachment_max_age_days = COALESCE($6, attachment_max_age_days), \
         attachment_max_storage_mb = COALESCE($7, attachment_max_storage_mb) WHERE id = $8",
    )
    .bind(u.debug_keep_releases)
    .bind(u.debug_active_days)
    .bind(u.debug_max_age_days)
    .bind(u.debug_max_storage_mb)
    .bind(u.debug_dedupe.map(|b| b as i64))
    .bind(u.attachment_max_age_days)
    .bind(u.attachment_max_storage_mb)
    .bind(project_id)
    .execute(&state.db)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Debug files: planning (pure, unit tested)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct DebugFile {
    pub id: String,
    pub release: String,
    pub kind: String,
    pub name: String,
    pub debug_id: String,
    pub path: String,
    pub size: i64,
    pub created_at: i64,
}

#[derive(Debug, Default)]
pub struct DebugPlan {
    /// (row index, reason)
    pub delete: Vec<(usize, &'static str)>,
    /// Releases whose debug files are all deleted.
    pub releases: Vec<String>,
    pub bytes_before: i64,
    pub bytes_after: i64,
    /// Files (distinct paths) that no remaining row refers to.
    pub files_freed: usize,
    /// The storage budget could not be met without touching protected releases.
    pub over_budget: bool,
}

/// Which uploads replace each other. Symbolication reads only the newest row of a group: native
/// files by debug id, ProGuard mappings per release, source maps per release and file name.
fn group_key(f: &DebugFile, i: usize) -> String {
    match f.kind.as_str() {
        "native" if !f.debug_id.is_empty() => format!("n\0{}", f.debug_id),
        "proguard" => format!("p\0{}", f.release),
        "sourcemap" => format!("s\0{}\0{}", f.release, f.name),
        _ => format!("x\0{i}"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Unit<'a> {
    Release(&'a str),
    File(usize),
}

pub fn plan_debug(files: &[DebugFile], p: &FilePolicy, active: &HashSet<String>, now: i64) -> DebugPlan {
    // Releases ordered by their newest upload, newest first.
    let mut newest: HashMap<&str, i64> = HashMap::new();
    for f in files.iter().filter(|f| !f.release.is_empty()) {
        let e = newest.entry(f.release.as_str()).or_insert(i64::MIN);
        *e = (*e).max(f.created_at);
    }
    let mut order: Vec<(&str, i64)> = newest.into_iter().collect();
    order.sort_by(|a, b| b.1.cmp(&a.1).then(b.0.cmp(a.0)));
    let protected: HashSet<&str> = order.iter().take(1).map(|r| r.0).chain(order.iter().map(|r| r.0).filter(|r| active.contains(*r))).collect();

    let age_cutoff = (p.debug_max_age_days > 0).then(|| now - p.debug_max_age_days * DAY_MS);
    let mut dropped: HashMap<Unit, &'static str> = HashMap::new();
    for (i, (r, ts)) in order.iter().enumerate() {
        if protected.contains(r) {
            continue;
        }
        if p.debug_keep_releases > 0 && i as i64 >= p.debug_keep_releases {
            dropped.insert(Unit::Release(r), "release_limit");
        } else if age_cutoff.is_some_and(|c| *ts < c) {
            dropped.insert(Unit::Release(r), "max_age");
        }
    }
    for (i, f) in files.iter().enumerate() {
        if f.release.is_empty() && age_cutoff.is_some_and(|c| f.created_at < c) {
            dropped.insert(Unit::File(i), "max_age");
        }
    }

    // Groups of uploads that replace each other, newest first.
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, f) in files.iter().enumerate() {
        let key = if p.debug_dedupe { group_key(f, i) } else { format!("x\0{i}") };
        groups.entry(key).or_default().push(i);
    }
    for g in groups.values_mut() {
        g.sort_by(|a, b| files[*b].created_at.cmp(&files[*a].created_at).then(files[*b].id.cmp(&files[*a].id)));
    }
    let unit = |i: usize| if files[i].release.is_empty() { Unit::File(i) } else { Unit::Release(files[i].release.as_str()) };

    let evaluate = |dropped: &HashMap<Unit, &'static str>| -> (Vec<(usize, &'static str)>, i64) {
        let mut del = Vec::new();
        let mut kept_paths: HashMap<&str, i64> = HashMap::new();
        for g in groups.values() {
            // A group is needed while any of its rows belongs to a kept release; then its
            // newest row (the one symbolication reads) stays, whichever release it was uploaded with.
            let needed = g.iter().any(|i| !dropped.contains_key(&unit(*i)));
            for (k, i) in g.iter().enumerate() {
                if k == 0 && needed {
                    kept_paths.insert(files[*i].path.as_str(), files[*i].size);
                } else {
                    del.push((*i, dropped.get(&unit(*i)).copied().unwrap_or("superseded")));
                }
            }
        }
        (del, kept_paths.values().sum())
    };

    let mut all_paths: HashMap<&str, i64> = HashMap::new();
    for f in files {
        all_paths.insert(f.path.as_str(), f.size);
    }
    let bytes_before: i64 = all_paths.values().sum();
    let (mut del, mut bytes_after) = evaluate(&dropped);

    let budget = p.debug_max_storage_mb * MB;
    let mut over_budget = false;
    if p.debug_max_storage_mb > 0 && bytes_after > budget {
        // Oldest first: releases by their newest upload, release-less files by upload time.
        let mut candidates: Vec<(i64, Unit)> = order
            .iter()
            .filter(|(r, _)| !protected.contains(r) && !dropped.contains_key(&Unit::Release(r)))
            .map(|(r, ts)| (*ts, Unit::Release(r)))
            .collect();
        candidates.extend(
            files.iter().enumerate().filter(|(i, f)| f.release.is_empty() && !dropped.contains_key(&Unit::File(*i))).map(|(i, f)| (f.created_at, Unit::File(i))),
        );
        candidates.sort();
        for (_, u) in candidates {
            dropped.insert(u, "storage_budget");
            (del, bytes_after) = evaluate(&dropped);
            if bytes_after <= budget {
                break;
            }
        }
        over_budget = bytes_after > budget;
    }

    del.sort();
    let deleted: HashSet<usize> = del.iter().map(|d| d.0).collect();
    let kept_paths: HashSet<&str> = files.iter().enumerate().filter(|(i, _)| !deleted.contains(i)).map(|(_, f)| f.path.as_str()).collect();
    let freed: HashSet<&str> = del.iter().map(|d| files[d.0].path.as_str()).filter(|p| !kept_paths.contains(p)).collect();
    let mut releases: Vec<String> = order
        .iter()
        .filter(|(r, _)| files.iter().enumerate().filter(|(_, f)| f.release == *r).all(|(i, _)| deleted.contains(&i)))
        .map(|(r, _)| r.to_string())
        .collect();
    releases.sort();
    DebugPlan { delete: del, releases, bytes_before, bytes_after, files_freed: freed.len(), over_budget }
}

// ---------------------------------------------------------------------------
// Debug files: applying
// ---------------------------------------------------------------------------

async fn load_debug_files(state: &AppState, project_id: &str) -> anyhow::Result<Vec<DebugFile>> {
    let rows = sqlx::query("SELECT id, release, kind, name, debug_id, path, size, created_at FROM artifacts WHERE project_id = $1")
        .bind(project_id)
        .fetch_all(&state.db)
        .await?;
    Ok(rows
        .iter()
        .map(|r| DebugFile {
            id: r.s("id"),
            release: r.s("release"),
            kind: r.s("kind"),
            name: r.s("name"),
            debug_id: r.s("debug_id"),
            path: r.s("path"),
            size: r.i("size"),
            created_at: r.i("created_at"),
        })
        .collect())
}

/// Releases that had errors in the last `days` days.
async fn active_releases(state: &AppState, project_id: &str, days: i64) -> anyhow::Result<HashSet<String>> {
    if days <= 0 {
        return Ok(HashSet::new());
    }
    let rows = state
        .ch
        .query(
            "SELECT DISTINCT release FROM errors WHERE project_id = {p:String} AND release != '' \
             AND timestamp > now64(3) - toIntervalDay({d:UInt16}) LIMIT 100000",
            &[("p", project_id.to_string()), ("d", days.min(65_535).to_string())],
        )
        .await?;
    Ok(rows.iter().filter_map(|r| r["release"].as_str().map(str::to_string)).collect())
}

/// Delete debug file rows, then every file that no row refers to any more.
/// Returns (files removed, bytes freed).
pub async fn delete_debug_rows(state: &AppState, project_id: &str, ids: &[String]) -> anyhow::Result<(u64, i64)> {
    let mut paths: BTreeMap<String, i64> = BTreeMap::new();
    for id in ids {
        let row = sqlx::query("SELECT path, size FROM artifacts WHERE id = $1 AND project_id = $2").bind(id).bind(project_id).fetch_optional(&state.db).await?;
        let Some(row) = row else { continue };
        sqlx::query("DELETE FROM artifacts WHERE id = $1").bind(id).execute(&state.db).await?;
        paths.insert(row.s("path"), row.i("size"));
    }
    let (mut files, mut bytes) = (0, 0);
    for (path, size) in paths {
        let still_used = sqlx::query("SELECT COUNT(*) AS n FROM artifacts WHERE path = $1").bind(&path).fetch_one(&state.db).await?.i("n");
        if still_used == 0 {
            let _ = tokio::fs::remove_file(&path).await;
            crate::s3::delete_artifact(state, &path).await;
            files += 1;
            bytes += size;
        }
    }
    Ok((files, bytes))
}

#[derive(Serialize, Default, Debug)]
pub struct DebugReport {
    pub uploads_deleted: u64,
    pub files_deleted: u64,
    pub bytes_freed: i64,
    pub releases_deleted: Vec<String>,
    pub by_reason: BTreeMap<String, u64>,
    pub bytes_remaining: i64,
    pub over_budget: bool,
}

async fn enforce_debug(state: &AppState, project_id: &str, p: &FilePolicy, dry_run: bool) -> anyhow::Result<DebugReport> {
    let files = load_debug_files(state, project_id).await?;
    if files.is_empty() {
        return Ok(DebugReport::default());
    }
    // Without the list of releases that still crash, deleting by release is not safe: skip.
    let active = active_releases(state, project_id, p.debug_active_days).await?;
    let plan = plan_debug(&files, p, &active, now_ms());
    let mut report = DebugReport {
        uploads_deleted: plan.delete.len() as u64,
        files_deleted: plan.files_freed as u64,
        bytes_freed: plan.bytes_before - plan.bytes_after,
        releases_deleted: plan.releases.clone(),
        bytes_remaining: plan.bytes_after,
        over_budget: plan.over_budget,
        ..Default::default()
    };
    for (_, reason) in &plan.delete {
        *report.by_reason.entry(reason.to_string()).or_default() += 1;
    }
    if !dry_run && !plan.delete.is_empty() {
        let ids: Vec<String> = plan.delete.iter().map(|(i, _)| files[*i].id.clone()).collect();
        let (n, bytes) = delete_debug_rows(state, project_id, &ids).await?;
        report.files_deleted = n;
        report.bytes_freed = bytes;
    }
    Ok(report)
}

// ---------------------------------------------------------------------------
// Attachments and minidumps
// ---------------------------------------------------------------------------

#[derive(Serialize, Default, Debug)]
pub struct AttachmentReport {
    pub files_deleted: u64,
    pub bytes_freed: i64,
    pub by_reason: BTreeMap<String, u64>,
}

async fn enforce_attachments(state: &AppState, project: &ProjectInfo, p: &FilePolicy, dry_run: bool) -> anyhow::Result<AttachmentReport> {
    let mut report = AttachmentReport::default();
    let mut ids: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    if p.attachment_max_age_days > 0 && p.attachment_max_age_days < project.retention_days {
        let cutoff = now_ms() - p.attachment_max_age_days * DAY_MS;
        let rows = sqlx::query("SELECT id, size FROM event_attachments WHERE project_id = $1 AND created_at < $2")
            .bind(&project.id)
            .bind(cutoff)
            .fetch_all(&state.db)
            .await?;
        for r in rows {
            report.bytes_freed += r.i("size");
            *report.by_reason.entry("max_age".into()).or_default() += 1;
            seen.insert(r.s("id"));
            ids.push(r.s("id"));
        }
    }
    if p.attachment_max_storage_mb > 0 {
        // Newest first; everything past the budget goes. Minidumps still being processed stay.
        let rows = sqlx::query("SELECT id, size FROM event_attachments WHERE project_id = $1 AND state != 'minidump_pending' ORDER BY created_at DESC, id DESC")
            .bind(&project.id)
            .fetch_all(&state.db)
            .await?;
        let budget = p.attachment_max_storage_mb * MB;
        let mut used = 0i64;
        for r in rows {
            let id = r.s("id");
            if seen.contains(&id) {
                continue;
            }
            used += r.i("size");
            if used > budget {
                report.bytes_freed += r.i("size");
                *report.by_reason.entry("storage_budget".into()).or_default() += 1;
                ids.push(id);
            }
        }
    }
    report.files_deleted = ids.len() as u64;
    if !dry_run && !ids.is_empty() {
        crate::attachments::delete_ids(state, &project.id, &ids).await?;
    }
    Ok(report)
}

fn is_safe_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

// ---------------------------------------------------------------------------
// Orphaned files
// ---------------------------------------------------------------------------

#[derive(Serialize, Default, Debug)]
pub struct OrphanReport {
    pub files_deleted: u64,
    pub bytes_freed: i64,
}

/// The last `n` path components, used to match files on disk to database rows independently of
/// where the data directory was mounted when the row was written.
fn tail(path: &str, n: usize) -> String {
    let parts: Vec<&str> = path.trim_end_matches('/').rsplit('/').take(n).collect();
    parts.into_iter().rev().collect::<Vec<_>>().join("/")
}

fn older_than(meta: &std::fs::Metadata, grace: Duration) -> bool {
    meta.modified().ok().and_then(|m| SystemTime::now().duration_since(m).ok()).is_some_and(|age| age > grace)
}

/// Files directly in `dir`, or (depth 2) in its subdirectories, as (path, relative tail, metadata).
async fn list_files(dir: &str, depth: usize) -> Vec<(String, String, std::fs::Metadata)> {
    let mut out = Vec::new();
    let Ok(mut rd) = tokio::fs::read_dir(dir).await else { return out };
    while let Ok(Some(e)) = rd.next_entry().await {
        let Ok(meta) = e.metadata().await else { continue };
        let path = e.path().to_string_lossy().to_string();
        if meta.is_file() && depth == 1 {
            let t = tail(&path, 1);
            out.push((path, t, meta));
        } else if meta.is_dir() && depth == 2 {
            let Ok(mut sub) = tokio::fs::read_dir(&path).await else { continue };
            while let Ok(Some(e2)) = sub.next_entry().await {
                let Ok(m2) = e2.metadata().await else { continue };
                if m2.is_file() {
                    let p2 = e2.path().to_string_lossy().to_string();
                    let t = tail(&p2, 2);
                    out.push((p2, t, m2));
                }
            }
        }
    }
    out
}

async fn known_tails(state: &AppState, sql: &str, project_id: &str, n: usize) -> anyhow::Result<HashSet<String>> {
    let rows = sqlx::query(sql).bind(project_id).fetch_all(&state.db).await?;
    Ok(rows.iter().map(|r| tail(&r.s("path"), n)).collect())
}

async fn remove_orphan(state: &AppState, path: &str, size: u64, dry_run: bool, report: &mut OrphanReport) {
    report.files_deleted += 1;
    report.bytes_freed += size as i64;
    if dry_run {
        return;
    }
    if tokio::fs::remove_file(path).await.is_ok() {
        crate::s3::delete_artifact(state, path).await;
        if let Some(dir) = std::path::Path::new(path).parent() {
            let _ = tokio::fs::remove_dir(dir).await; // only succeeds when empty
        }
    }
}

async fn sweep_orphans(state: &AppState, project_id: &str, dry_run: bool) -> anyhow::Result<OrphanReport> {
    let mut report = OrphanReport::default();
    let root = state.config.artifact_dir();
    if !is_safe_id(project_id) {
        return Ok(report);
    }
    // (directory, depth, query for the paths rows refer to, components to compare)
    let sets: [(String, usize, &str, usize); 3] = [
        (format!("{root}/{project_id}"), 1, "SELECT DISTINCT path FROM artifacts WHERE project_id = $1", 1),
        (format!("{root}/attachments/{project_id}"), 2, "SELECT path FROM event_attachments WHERE project_id = $1", 2),
        (
            format!("{root}/feedback/{project_id}"),
            2,
            "SELECT a.path AS path FROM feedback_attachments a JOIN feedback f ON f.id = a.feedback_id WHERE f.project_id = $1",
            2,
        ),
    ];
    for (dir, depth, sql, n) in sets {
        let files = list_files(&dir, depth).await;
        if files.is_empty() {
            continue;
        }
        let known = known_tails(state, sql, project_id, n).await?;
        for (path, t, meta) in files {
            if !known.contains(&t) && older_than(&meta, ORPHAN_GRACE) {
                remove_orphan(state, &path, meta.len(), dry_run, &mut report).await;
            }
        }
    }
    sweep_replays(state, &format!("{root}/replays/{project_id}"), project_id, dry_run, &mut report).await?;
    Ok(report)
}

/// Replay directories whose segments are all gone from ClickHouse (its TTL can remove them
/// before the hourly retention job sees them).
async fn sweep_replays(state: &AppState, dir: &str, project_id: &str, dry_run: bool, report: &mut OrphanReport) -> anyhow::Result<()> {
    let Ok(mut rd) = tokio::fs::read_dir(dir).await else { return Ok(()) };
    let mut candidates: Vec<(String, Vec<(String, u64)>)> = Vec::new();
    while let Ok(Some(e)) = rd.next_entry().await {
        let name = e.file_name().to_string_lossy().to_string();
        let Ok(meta) = e.metadata().await else { continue };
        if !meta.is_dir() || !is_safe_id(&name) {
            continue;
        }
        let path = e.path().to_string_lossy().to_string();
        let mut segs = Vec::new();
        let mut fresh = false;
        if let Ok(mut sub) = tokio::fs::read_dir(&path).await {
            while let Ok(Some(f)) = sub.next_entry().await {
                if let Ok(m) = f.metadata().await {
                    fresh |= !older_than(&m, REPLAY_ORPHAN_GRACE);
                    if m.is_file() {
                        segs.push((f.path().to_string_lossy().to_string(), m.len()));
                    }
                }
            }
        }
        if !fresh {
            candidates.push((name, segs));
        }
    }
    for chunk in candidates.chunks(500) {
        let ids: Vec<&str> = chunk.iter().map(|c| c.0.as_str()).collect();
        let rows = state
            .ch
            .query(
                "SELECT DISTINCT replay_id FROM replay_segments WHERE project_id = {p:String} AND has({ids:Array(String)}, replay_id)",
                &[("p", project_id.to_string()), ("ids", crate::tracking_plan::ch_array(&ids))],
            )
            .await?;
        let live: HashSet<&str> = rows.iter().filter_map(|r| r["replay_id"].as_str()).collect();
        for (id, segs) in chunk {
            if live.contains(id.as_str()) {
                continue;
            }
            for (path, size) in segs {
                remove_orphan(state, path, *size, dry_run, report).await;
            }
            if !dry_run {
                let _ = tokio::fs::remove_dir(format!("{dir}/{id}")).await;
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

#[derive(Serialize, Default, Debug)]
pub struct CleanupReport {
    pub project: String,
    pub dry_run: bool,
    pub debug_files: DebugReport,
    pub attachments: AttachmentReport,
    pub orphaned_files: OrphanReport,
}

impl CleanupReport {
    fn is_empty(&self) -> bool {
        self.debug_files.uploads_deleted == 0 && self.attachments.files_deleted == 0 && self.orphaned_files.files_deleted == 0
    }
}

/// Apply a project's file retention (or, with `dry_run`, report what it would delete).
pub async fn cleanup_project(state: &AppState, project: &ProjectInfo, dry_run: bool) -> anyhow::Result<CleanupReport> {
    let policy = load_policy(state, &project.id).await?;
    let report = CleanupReport {
        project: project.slug.clone(),
        dry_run,
        debug_files: enforce_debug(state, &project.id, &policy, dry_run).await?,
        attachments: enforce_attachments(state, project, &policy, dry_run).await?,
        orphaned_files: sweep_orphans(state, &project.id, dry_run).await?,
    };
    if !dry_run && !report.is_empty() {
        tracing::info!(
            "file retention for {}: {} debug uploads ({} bytes), {} attachments ({} bytes), {} orphaned files ({} bytes) deleted",
            project.slug,
            report.debug_files.uploads_deleted,
            report.debug_files.bytes_freed,
            report.attachments.files_deleted,
            report.attachments.bytes_freed,
            report.orphaned_files.files_deleted,
            report.orphaned_files.bytes_freed
        );
    }
    Ok(report)
}

/// Stored files per kind, the project's retention settings, and what the next cleanup would delete.
pub async fn usage(state: &AppState, project: &ProjectInfo) -> anyhow::Result<Value> {
    let pid = &project.id;
    let debug = sqlx::query(
        "SELECT COUNT(*) AS files, CAST(COALESCE(SUM(size), 0) AS BIGINT) AS bytes FROM (SELECT DISTINCT path, size FROM artifacts WHERE project_id = $1) t",
    )
    .bind(pid)
    .fetch_one(&state.db)
    .await?;
    let debug_meta = sqlx::query("SELECT COUNT(*) AS uploads, COUNT(DISTINCT CASE WHEN release != '' THEN release END) AS releases FROM artifacts WHERE project_id = $1")
        .bind(pid)
        .fetch_one(&state.db)
        .await?;
    let mut debug_by_kind = serde_json::Map::new();
    for r in sqlx::query("SELECT kind, COUNT(*) AS files, CAST(COALESCE(SUM(size), 0) AS BIGINT) AS bytes FROM (SELECT DISTINCT kind, path, size FROM artifacts WHERE project_id = $1) t GROUP BY kind")
        .bind(pid)
        .fetch_all(&state.db)
        .await?
    {
        debug_by_kind.insert(r.s("kind"), json!({"files": r.i("files"), "bytes": r.i("bytes")}));
    }
    let mut att = serde_json::Map::new();
    for r in sqlx::query("SELECT kind, COUNT(*) AS files, CAST(COALESCE(SUM(size), 0) AS BIGINT) AS bytes FROM event_attachments WHERE project_id = $1 GROUP BY kind")
        .bind(pid)
        .fetch_all(&state.db)
        .await?
    {
        att.insert(r.s("kind"), json!({"files": r.i("files"), "bytes": r.i("bytes")}));
    }
    let fb = sqlx::query(
        "SELECT COUNT(*) AS files, CAST(COALESCE(SUM(a.size), 0) AS BIGINT) AS bytes FROM feedback_attachments a JOIN feedback f ON f.id = a.feedback_id WHERE f.project_id = $1",
    )
    .bind(pid)
    .fetch_one(&state.db)
    .await?;
    let replays = match state
        .ch
        .query(
            "SELECT uniqExact(replay_id) AS replays, count() AS files, sum(bytes) AS bytes FROM replay_segments WHERE project_id = {p:String}",
            &[("p", pid.clone())],
        )
        .await
    {
        Ok(rows) => rows.into_iter().next().unwrap_or(Value::Null),
        Err(e) => json!({"error": e.to_string()}),
    };
    let pending = match cleanup_project(state, project, true).await {
        Ok(r) => json!(r),
        Err(e) => json!({"error": e.to_string()}),
    };
    Ok(json!({
        "project": project.slug,
        "debug_files": {"files": debug.i("files"), "uploads": debug_meta.i("uploads"), "releases": debug_meta.i("releases"), "bytes": debug.i("bytes"), "by_kind": debug_by_kind},
        "attachments": att,
        "feedback_attachments": {"files": fb.i("files"), "bytes": fb.i("bytes")},
        "replays": replays,
        "file_retention": load_policy(state, pid).await?,
        "event_retention_days": project.retention_days,
        "replay_retention_days": crate::replay::row_retention(project),
        "pending_cleanup": pending,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;

    #[allow(clippy::too_many_arguments)]
    fn f(id: &str, release: &str, kind: &str, name: &str, debug_id: &str, path: &str, size: i64, days_ago: i64) -> DebugFile {
        DebugFile {
            id: id.into(),
            release: release.into(),
            kind: kind.into(),
            name: name.into(),
            debug_id: debug_id.into(),
            path: path.into(),
            size,
            created_at: NOW - days_ago * DAY_MS,
        }
    }

    fn deleted(files: &[DebugFile], plan: &DebugPlan) -> Vec<(String, &'static str)> {
        plan.delete.iter().map(|(i, r)| (files[*i].id.clone(), *r)).collect()
    }

    fn policy(keep: i64) -> FilePolicy {
        FilePolicy { debug_keep_releases: keep, ..Default::default() }
    }

    #[test]
    fn keeps_newest_releases() {
        let files: Vec<DebugFile> = (0..5).map(|i| f(&format!("a{i}"), &format!("1.{i}"), "sourcemap", "/app.js", "", &format!("/d/{i}"), 100, 10 - i)).collect();
        let plan = plan_debug(&files, &policy(2), &HashSet::new(), NOW);
        assert_eq!(deleted(&files, &plan), vec![("a0".into(), "release_limit"), ("a1".into(), "release_limit"), ("a2".into(), "release_limit")]);
        assert_eq!(plan.releases, vec!["1.0", "1.1", "1.2"]);
        assert_eq!((plan.bytes_before, plan.bytes_after, plan.files_freed), (500, 200, 3));
        // 0 = no limit
        assert!(plan_debug(&files, &policy(0), &HashSet::new(), NOW).delete.is_empty());
    }

    #[test]
    fn active_releases_are_kept() {
        let files: Vec<DebugFile> = (0..4).map(|i| f(&format!("a{i}"), &format!("1.{i}"), "proguard", "m.txt", "", &format!("/d/{i}"), 1, 10 - i)).collect();
        let active: HashSet<String> = ["1.0".to_string()].into();
        let plan = plan_debug(&files, &policy(1), &active, NOW);
        assert_eq!(deleted(&files, &plan), vec![("a1".into(), "release_limit"), ("a2".into(), "release_limit")]);
    }

    #[test]
    fn duplicates_are_superseded() {
        let files = vec![
            f("old", "2.0", "sourcemap", "/app.js", "", "/d/1", 10, 3),
            f("new", "2.0", "sourcemap", "/app.js", "", "/d/2", 10, 1),
            f("other", "2.0", "sourcemap", "/vendor.js", "", "/d/3", 10, 3),
            f("n1", "", "native", "lib.so", "abc", "/d/4", 10, 5),
            f("n2", "", "native", "lib.so", "abc", "/d/5", 10, 2),
        ];
        let plan = plan_debug(&files, &FilePolicy::default(), &HashSet::new(), NOW);
        assert_eq!(deleted(&files, &plan), vec![("old".into(), "superseded"), ("n1".into(), "superseded")]);
        // Off: nothing is deleted.
        let plan = plan_debug(&files, &FilePolicy { debug_dedupe: false, ..Default::default() }, &HashSet::new(), NOW);
        assert!(plan.delete.is_empty());
    }

    #[test]
    fn shared_paths_are_freed_only_when_unused() {
        // One multi-arch file uploaded for an old and a new release (stored once).
        let files = vec![
            f("o1", "1.0", "native", "App", "x86", "/d/fat", 50, 9),
            f("o2", "1.0", "native", "App", "arm", "/d/fat", 50, 9),
            f("n1", "2.0", "native", "App", "x86-2", "/d/fat", 50, 1),
        ];
        let plan = plan_debug(&files, &policy(1), &HashSet::new(), NOW);
        assert_eq!(plan.delete.len(), 2);
        assert_eq!(plan.files_freed, 0);
        assert_eq!(plan.bytes_after, 50);
    }

    #[test]
    fn native_debug_id_survives_through_newest_row() {
        // Same debug id uploaded for 3.0 (kept) and later re-uploaded under 1.0 (dropped):
        // symbolication reads the newest row, so that one stays and the older is the duplicate.
        let files = vec![
            f("k", "3.0", "native", "lib", "dbg", "/d/a", 10, 5),
            f("r", "1.0", "native", "lib", "dbg", "/d/b", 10, 1),
            f("x", "1.0", "native", "lib", "other", "/d/c", 10, 1),
            f("y", "2.0", "native", "lib", "y", "/d/d", 10, 0),
        ];
        let plan = plan_debug(&files, &policy(2), &HashSet::new(), NOW);
        // Releases by newest upload: 2.0 (day 0), 1.0 (day 1), 3.0 (day 5) -> 3.0 is dropped,
        // but its debug id lives on through the newer upload in 1.0.
        assert_eq!(deleted(&files, &plan), vec![("k".into(), "release_limit")]);
        assert_eq!(plan.releases, vec!["3.0"]);
    }

    #[test]
    fn max_age_and_newest_release_protection() {
        let files = vec![
            f("a", "1.0", "sourcemap", "/a.js", "", "/d/a", 1, 100),
            f("b", "1.1", "sourcemap", "/a.js", "", "/d/b", 1, 50),
            f("c", "", "native", "x", "dx", "/d/c", 1, 100),
        ];
        let p = FilePolicy { debug_keep_releases: 0, debug_max_age_days: 30, ..Default::default() };
        let plan = plan_debug(&files, &p, &HashSet::new(), NOW);
        // 1.1 is the newest release and is never deleted, however old.
        assert_eq!(deleted(&files, &plan), vec![("a".into(), "max_age"), ("c".into(), "max_age")]);
    }

    #[test]
    fn storage_budget_deletes_oldest_first() {
        let files: Vec<DebugFile> = (0..5).map(|i| f(&format!("a{i}"), &format!("1.{i}"), "sourcemap", "/a.js", "", &format!("/d/{i}"), MB, 10 - i)).collect();
        let p = FilePolicy { debug_keep_releases: 0, debug_max_storage_mb: 3, ..Default::default() };
        let plan = plan_debug(&files, &p, &HashSet::new(), NOW);
        assert_eq!(deleted(&files, &plan), vec![("a0".into(), "storage_budget"), ("a1".into(), "storage_budget")]);
        assert!(!plan.over_budget);
        // The newest release alone is over budget: kept, and reported.
        let p = FilePolicy { debug_keep_releases: 0, debug_max_storage_mb: 1, ..Default::default() };
        let big = vec![f("only", "9", "sourcemap", "/a.js", "", "/d/x", 5 * MB, 1)];
        let plan = plan_debug(&big, &p, &HashSet::new(), NOW);
        assert!(plan.delete.is_empty() && plan.over_budget);
    }

    #[test]
    fn validation_and_tails() {
        assert!(FilePolicyUpdate { debug_keep_releases: Some(-1), ..Default::default() }.validate().is_err());
        assert!(FilePolicyUpdate { debug_keep_releases: Some(0), debug_max_storage_mb: Some(500), ..Default::default() }.validate().is_ok());
        assert!(serde_json::from_value::<FilePolicyUpdate>(json!({"keep": 1})).is_err());
        assert_eq!(tail("/data/artifacts/attachments/p/e/log.txt", 2), "e/log.txt");
        assert_eq!(tail("/x/artifacts/p/abc", 1), "abc");
    }
}
