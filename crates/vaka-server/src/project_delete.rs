//! Deleting a project and everything stored for it.
//!
//! Order matters so that a failure part-way can simply be retried:
//! 1. stop new data: ingest keys are revoked and the project's monitors, alert rules, export
//!    schedules and cohort syncs are switched off;
//! 2. delete the project's rows from every ClickHouse table;
//! 3. delete its files (debug files, attachments, feedback screenshots, replays, exports) on
//!    local disk and in S3;
//! 4. delete its metadata rows in one transaction, the `projects` row last.
//!
//! Until step 4 commits the project still exists, so the admin can run the deletion again.
//! The audit log is kept: it records who deleted the project.

use crate::db::RowExt;
use crate::state::{AppState, ProjectInfo};
use crate::util::now_ms;
use serde::Serialize;

/// ClickHouse tables that hold per-project rows (all keyed by `project_id`).
pub const CH_TABLES: &[&str] = &[
    "errors",
    "sessions",
    "events",
    "spans",
    "logs",
    "monitor_checks",
    "profile_ops",
    "identities",
    "profile_samples",
    "metrics",
    "ingest_outcomes",
    "replay_segments",
    "perf_issue_occurrences",
];

/// Metadata tables that hang off another per-project table instead of carrying `project_id`.
/// Run before the tables they refer to are emptied. `$1` is the project id.
const CHILD_DELETES: &[(&str, &str)] = &[
    ("issue_comments", "DELETE FROM issue_comments WHERE issue_id IN (SELECT id FROM issues WHERE project_id = $1)"),
    ("issue_links", "DELETE FROM issue_links WHERE issue_id IN (SELECT id FROM issues WHERE project_id = $1)"),
    (
        "alert_deliveries",
        "DELETE FROM alert_deliveries WHERE rule_id IN (SELECT id FROM alert_rules WHERE project_id = $1) \
         OR issue_id IN (SELECT id FROM issues WHERE project_id = $1) \
         OR issue_id IN (SELECT id FROM monitor_incidents WHERE project_id = $1)",
    ),
    ("monitor_secrets", "DELETE FROM monitor_secrets WHERE monitor_id IN (SELECT id FROM monitors WHERE project_id = $1)"),
    ("cohort_sync_members", "DELETE FROM cohort_sync_members WHERE sync_id IN (SELECT id FROM cohort_syncs WHERE project_id = $1)"),
];

/// Metadata tables with a `project_id` column. Global alert rules and all-project tokens have
/// a NULL `project_id` and are not touched.
pub const META_TABLES: &[&str] = &[
    "ingest_keys",
    "api_tokens",
    "issue_fingerprints",
    "issues",
    "releases",
    "release_commits",
    "artifacts",
    "alert_rules",
    "ownership_rules",
    "goals",
    "code_mappings",
    "cohorts",
    "flags",
    "experiments",
    "feedback_attachments",
    "feedback",
    "monitor_incidents",
    "monitors",
    "ai_settings",
    "grouping_rules",
    "ingest_settings",
    "event_attachments",
    "annotations",
    "tracking_plan",
    "lookup_tables",
    "exports",
    "export_schedules",
    "cohort_syncs",
];

/// What a project holds, shown before deletion and returned after it.
#[derive(Serialize, Default, Debug, Clone)]
pub struct Impact {
    pub errors: u64,
    pub events: u64,
    pub sessions: u64,
    pub spans: u64,
    pub logs: u64,
    pub replays: u64,
    pub issues: i64,
    pub feedback: i64,
    pub attachments: i64,
    pub debug_files: i64,
    pub monitors: i64,
    pub flags: i64,
    pub alert_rules: i64,
}

async fn meta_count(state: &AppState, sql: &str, project_id: &str) -> anyhow::Result<i64> {
    Ok(sqlx::query(sql).bind(project_id).fetch_one(&state.db).await?.i("n"))
}

/// Count what deleting `project` would remove.
pub async fn impact(state: &AppState, project: &ProjectInfo) -> anyhow::Result<Impact> {
    let p = [("p", project.id.clone())];
    let ch = |sql: &'static str| {
        let p = p.clone();
        async move {
            let rows = state.ch.query(sql, &p).await?;
            anyhow::Ok(rows.first().and_then(|r| r["n"].as_u64()).unwrap_or(0))
        }
    };
    Ok(Impact {
        errors: ch("SELECT count() AS n FROM errors WHERE project_id = {p:String}").await?,
        events: ch("SELECT count() AS n FROM events WHERE project_id = {p:String}").await?,
        sessions: ch("SELECT uniqExact(session_id) AS n FROM sessions WHERE project_id = {p:String}").await?,
        spans: ch("SELECT count() AS n FROM spans WHERE project_id = {p:String}").await?,
        logs: ch("SELECT count() AS n FROM logs WHERE project_id = {p:String}").await?,
        replays: ch("SELECT uniqExact(replay_id) AS n FROM replay_segments WHERE project_id = {p:String}").await?,
        issues: meta_count(state, "SELECT COUNT(*) AS n FROM issues WHERE project_id = $1 AND merged_into IS NULL", &project.id).await?,
        feedback: meta_count(state, "SELECT COUNT(*) AS n FROM feedback WHERE project_id = $1", &project.id).await?,
        attachments: meta_count(state, "SELECT COUNT(*) AS n FROM event_attachments WHERE project_id = $1", &project.id).await?,
        debug_files: meta_count(state, "SELECT COUNT(*) AS n FROM artifacts WHERE project_id = $1", &project.id).await?,
        monitors: meta_count(state, "SELECT COUNT(*) AS n FROM monitors WHERE project_id = $1", &project.id).await?,
        flags: meta_count(state, "SELECT COUNT(*) AS n FROM flags WHERE project_id = $1", &project.id).await?,
        alert_rules: meta_count(state, "SELECT COUNT(*) AS n FROM alert_rules WHERE project_id = $1", &project.id).await?,
    })
}

#[derive(Serialize, Debug)]
pub struct Deleted {
    pub project_id: String,
    pub slug: String,
    pub name: String,
    pub deleted: Impact,
    pub files_deleted: u64,
}

/// Project ids are generated UUIDs; refuse anything that could escape a directory.
fn is_safe_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Permanently delete `project` and all its data. The work runs on its own task, so a client
/// that disconnects mid-way does not leave it half done.
pub async fn delete(state: &AppState, project: &ProjectInfo, actor: &str) -> anyhow::Result<Deleted> {
    if crate::readonly::requested() {
        anyhow::bail!("{}", crate::readonly::MESSAGE);
    }
    if !is_safe_id(&project.id) {
        anyhow::bail!("unexpected project id");
    }
    let (s, p, a) = (state.clone(), project.clone(), actor.to_string());
    tokio::spawn(async move { run(&s, &p, &a).await }).await?
}

async fn run(state: &AppState, project: &ProjectInfo, actor: &str) -> anyhow::Result<Deleted> {
    let pid = project.id.as_str();
    let counts = impact(state, project).await.unwrap_or_default();

    // 1. Stop new data and scheduled work for the project.
    let now = now_ms();
    sqlx::query("UPDATE ingest_keys SET revoked_at = $1 WHERE project_id = $2 AND revoked_at IS NULL").bind(now).bind(pid).execute(&state.db).await?;
    for table in ["monitors", "alert_rules", "export_schedules", "cohort_syncs"] {
        sqlx::query(&format!("UPDATE {table} SET enabled = 0 WHERE project_id = $1")).bind(pid).execute(&state.db).await?;
    }
    crate::projects::invalidate_cache(state).await;

    // Where the project's files live in S3, collected before the rows that name them go.
    let s3_keys = s3_keys(state, pid).await?;

    // 2. Analytics and error data.
    for table in CH_TABLES {
        state.ch.execute_with(&format!("DELETE FROM {table} WHERE project_id = {{p:String}}"), &[("p", pid.to_string())]).await?;
    }

    // 3. Files.
    let mut s3_deleted = 0u64;
    if let Some(s3) = &state.s3 {
        for key in &s3_keys {
            match s3.delete(key).await {
                Ok(()) => s3_deleted += 1,
                Err(e) => tracing::warn!("deleting {key} from S3 failed: {e:#}"),
            }
        }
    }
    let mut local_deleted = 0u64;
    for dir in project_dirs(state, pid) {
        local_deleted += remove_tree(&dir).await?;
    }
    // Files are mirrored to S3, so the larger count is the number of distinct files.
    let files_deleted = local_deleted.max(s3_deleted);

    // 4. Metadata, in one transaction.
    let mut tx = state.db.begin().await?;
    for (_, sql) in CHILD_DELETES {
        sqlx::query(sql).bind(pid).execute(&mut *tx).await?;
    }
    for table in META_TABLES {
        sqlx::query(&format!("DELETE FROM {table} WHERE project_id = $1")).bind(pid).execute(&mut *tx).await?;
    }
    sqlx::query("DELETE FROM projects WHERE id = $1").bind(pid).execute(&mut *tx).await?;
    tx.commit().await?;
    crate::projects::invalidate_cache(state).await;

    crate::auth::audit(
        state,
        actor,
        "delete_project",
        pid,
        &format!(
            "slug={} name={} errors={} events={} sessions={} issues={} replays={} files={files_deleted}",
            project.slug, project.name, counts.errors, counts.events, counts.sessions, counts.issues, counts.replays
        ),
    )
    .await;
    tracing::info!("project {} ({pid}) deleted by {actor}", project.slug);
    Ok(Deleted { project_id: pid.into(), slug: project.slug.clone(), name: project.name.clone(), deleted: counts, files_deleted })
}

/// Local directories that only hold this project's files.
pub fn project_dirs(state: &AppState, pid: &str) -> Vec<String> {
    let root = state.config.artifact_dir();
    vec![
        format!("{root}/{pid}"),
        format!("{root}/attachments/{pid}"),
        format!("{root}/feedback/{pid}"),
        format!("{root}/replays/{pid}"),
        format!("{}/exports/{pid}", state.config.data_dir.trim_end_matches('/')),
    ]
}

/// Remove a directory tree and return how many files it held. A missing directory is fine.
async fn remove_tree(dir: &str) -> anyhow::Result<u64> {
    let mut n = 0u64;
    let mut stack = vec![std::path::PathBuf::from(dir)];
    while let Some(d) = stack.pop() {
        let Ok(mut rd) = tokio::fs::read_dir(&d).await else { continue };
        while let Ok(Some(e)) = rd.next_entry().await {
            match e.file_type().await {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(_) => n += 1,
                Err(_) => {}
            }
        }
    }
    match tokio::fs::remove_dir_all(dir).await {
        Ok(()) => Ok(n),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(anyhow::anyhow!("removing {dir}: {e}")),
    }
}

/// Object keys of every file the project stored in S3.
async fn s3_keys(state: &AppState, pid: &str) -> anyhow::Result<Vec<String>> {
    let Some(s3) = &state.s3 else { return Ok(Vec::new()) };
    let mut paths: Vec<String> = Vec::new();
    for sql in [
        "SELECT DISTINCT path FROM artifacts WHERE project_id = $1",
        "SELECT path FROM event_attachments WHERE project_id = $1",
        "SELECT path FROM feedback_attachments WHERE project_id = $1",
    ] {
        for r in sqlx::query(sql).bind(pid).fetch_all(&state.db).await? {
            paths.push(r.s("path"));
        }
    }
    let rows = state
        .ch
        .query(
            "SELECT DISTINCT replay_id, segment FROM replay_segments WHERE project_id = {p:String}",
            &[("p", pid.to_string())],
        )
        .await?;
    for r in rows {
        if let (Some(id), Some(seg)) = (r["replay_id"].as_str(), r["segment"].as_u64()) {
            paths.push(crate::replay::segment_path(state, pid, id, seg as u32));
        }
    }
    let mut keys: Vec<String> = paths.iter().filter(|p| !p.is_empty()).filter_map(|p| crate::s3::artifact_key(state, s3, p)).collect();
    for r in sqlx::query("SELECT path FROM exports WHERE project_id = $1 AND path <> ''").bind(pid).fetch_all(&state.db).await? {
        if let Some(file) = std::path::Path::new(&r.s("path")).file_name() {
            keys.push(s3.key_for(&format!("exports/{pid}/{}", file.to_string_lossy())));
        }
    }
    keys.sort();
    keys.dedup();
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// Every ClickHouse table with a `project_id` column must be emptied on delete. Fails when a
    /// new table is added to the schema without being added to `CH_TABLES`.
    #[test]
    fn every_clickhouse_table_is_covered() {
        let mut found = HashSet::new();
        for stmt in crate::ch::SCHEMA.split(";\n") {
            let stmt = stmt.trim();
            let Some(rest) = stmt.strip_prefix("CREATE TABLE IF NOT EXISTS ") else { continue };
            let name = rest.split(|c: char| c.is_whitespace() || c == '(').next().unwrap();
            if stmt.contains("project_id") {
                found.insert(name.to_string());
            }
        }
        let listed: HashSet<String> = CH_TABLES.iter().map(|s| s.to_string()).collect();
        assert_eq!(found, listed, "CH_TABLES must list exactly the ClickHouse tables with project_id");
    }

    /// Every metadata table either has its rows deleted with the project or is known to hold
    /// no per-project data. Fails when a migration adds a table nobody thought about here.
    #[tokio::test]
    async fn every_metadata_table_is_covered() {
        let dir = std::env::temp_dir().join(format!("vaka-del-{}", uuid::Uuid::new_v4()));
        let url = format!("sqlite://{}/vaka.db?mode=rwc", dir.display());
        let pool = crate::db::connect(&url).await.unwrap();
        let tables: Vec<String> = sqlx::query("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")
            .fetch_all(&pool)
            .await
            .unwrap()
            .iter()
            .map(|r| r.s("name"))
            .collect();
        let global: HashSet<&str> =
            ["users", "web_sessions", "invites", "daily_salts", "audit_log", "counters", "login_codes", "perf_detector_state", "schema_migrations", "projects"].into();
        let children: HashSet<&str> = CHILD_DELETES.iter().map(|c| c.0).collect();
        let listed: HashSet<&str> = META_TABLES.iter().copied().collect();
        for t in &tables {
            let cols: Vec<String> =
                sqlx::query(&format!("SELECT name FROM pragma_table_info('{t}')")).fetch_all(&pool).await.unwrap().iter().map(|r| r.s("name")).collect();
            let has_pid = cols.iter().any(|c| c == "project_id");
            if has_pid {
                assert!(listed.contains(t.as_str()), "table {t} has project_id but is not in META_TABLES");
            } else {
                assert!(
                    global.contains(t.as_str()) || children.contains(t.as_str()),
                    "table {t} has no project_id: add it to CHILD_DELETES or to the global list in this test"
                );
            }
        }
        for t in listed.iter().chain(children.iter()) {
            assert!(tables.iter().any(|x| x == t), "{t} is listed but does not exist");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn safe_ids() {
        assert!(is_safe_id("0b9c6f9e-1d2c-4b8a-9c1e-1234567890ab"));
        assert!(!is_safe_id(""));
        assert!(!is_safe_id("../etc"));
        assert!(!is_safe_id("a/b"));
    }

    #[tokio::test]
    async fn remove_tree_counts_files_and_tolerates_missing_dirs() {
        let dir = std::env::temp_dir().join(format!("vaka-del-tree-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        std::fs::write(dir.join("x"), b"1").unwrap();
        std::fs::write(dir.join("a/y"), b"2").unwrap();
        std::fs::write(dir.join("a/b/z"), b"3").unwrap();
        let d = dir.to_string_lossy().to_string();
        assert_eq!(remove_tree(&d).await.unwrap(), 3);
        assert!(!dir.exists());
        assert_eq!(remove_tree(&d).await.unwrap(), 0);
    }
}
