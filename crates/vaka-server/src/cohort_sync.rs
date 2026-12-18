//! Cohort sync: deliver changes in a saved cohort's membership to a webhook on a schedule, so a
//! CRM, email tool or ad platform can act on "power users" or "churn risk" as they change.
//!
//! Each run evaluates the cohort, compares it with the members delivered last time, and POSTs
//! the people who joined (`added`) and left (`removed`) in batches, signed like alert webhooks
//! (`X-Vaka-Signature: sha256=<hmac of the body>`). The stored member list only advances after
//! every batch was accepted, so a failed run is repeated in full on the next attempt.

use crate::auth::{ApiError, Principal};
use crate::db::RowExt;
use crate::query::{project_for, QResult};
use crate::state::AppState;
use crate::util::{iso_time, new_id, now_ms, random_token};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::time::Duration;

const MAX_MEMBERS: usize = 100_000;
const BATCH: usize = 1000;
const MAX_SYNCS: i64 = 20;
const RETRY_MS: i64 = 5 * 60_000;

fn period_ms(freq: &str) -> i64 {
    if freq == "daily" { 86_400_000 } else { 3_600_000 }
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct SyncIn {
    pub cohort: String,
    pub url: String,
    /// hourly (default) or daily.
    pub frequency: Option<String>,
}

fn sync_json(r: &sqlx::any::AnyRow) -> Value {
    json!({
        "id": r.s("id"), "cohort": r.s("cohort"), "url": r.s("url"), "frequency": r.s("frequency"), "enabled": r.i("enabled") != 0,
        "next_run_at": iso_time(r.i("next_run_at")), "last_run_at": r.oi("last_run_at").map(iso_time),
        "last_status": r.s("last_status"), "last_error": r.s("last_error"), "members_delivered": r.i("last_size"),
        "created_at": iso_time(r.i("created_at")), "created_by": r.s("created_by"),
    })
}

async fn find(state: &AppState, project_id: &str, id: &str) -> QResult<sqlx::any::AnyRow> {
    sqlx::query("SELECT * FROM cohort_syncs WHERE project_id = $1 AND id = $2")
        .bind(project_id)
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| ApiError::not_found("cohort sync"))
}

pub async fn create(state: &AppState, p: &Principal, project: &str, s: SyncIn) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    if !p.can_write(&proj.id) {
        return Err(ApiError::forbidden());
    }
    let freq = match s.frequency.as_deref().unwrap_or("hourly") {
        f @ ("hourly" | "daily") => f,
        other => return Err(ApiError::bad(format!("frequency must be hourly or daily, not `{other}`"))),
    };
    let url = crate::netguard::check_url(&s.url, state.config.allow_private_alert_targets).map_err(ApiError::bad)?;
    // The cohort must exist (by name or id); store its name.
    let cohort = sqlx::query("SELECT name FROM cohorts WHERE project_id = $1 AND (name = $2 OR id = $2)")
        .bind(&proj.id)
        .bind(s.cohort.trim())
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| ApiError::bad(format!("unknown cohort `{}` (see list_cohorts)", s.cohort)))?
        .s("name");
    let n = sqlx::query("SELECT COUNT(*) AS n FROM cohort_syncs WHERE project_id = $1").bind(&proj.id).fetch_one(&state.db).await?.i("n");
    if n >= MAX_SYNCS {
        return Err(ApiError::bad(format!("a project holds at most {MAX_SYNCS} cohort syncs")));
    }
    let id = new_id();
    let secret = random_token(24);
    let now = now_ms();
    sqlx::query(
        "INSERT INTO cohort_syncs (id, project_id, cohort, url, secret, frequency, next_run_at, created_at, created_by) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(&id)
    .bind(&proj.id)
    .bind(&cohort)
    .bind(url.as_str())
    .bind(crate::secretbox::seal(&secret))
    .bind(freq)
    .bind(now)
    .bind(now)
    .bind(p.label())
    .execute(&state.db)
    .await?;
    crate::auth::audit(state, &p.label(), "create_cohort_sync", &proj.id, &format!("cohort={cohort} url={url}")).await;
    let mut v = sync_json(&find(state, &proj.id, &id).await?);
    v["project"] = json!(proj.slug);
    v["secret"] = json!(secret);
    v["hint"] = json!("The secret is shown once. Verify deliveries with X-Vaka-Signature: sha256=hex(hmac_sha256(secret, body)). The first run (within a minute, or run_cohort_sync now) sends every current member as added.");
    Ok(v)
}

pub async fn list(state: &AppState, p: &Principal, project: &str) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    let rows = sqlx::query("SELECT * FROM cohort_syncs WHERE project_id = $1 ORDER BY created_at").bind(&proj.id).fetch_all(&state.db).await?;
    // The URL is where member lists are sent and may carry a secret: readers see only its host.
    let can_write = p.can_write(&proj.id);
    let syncs: Vec<Value> = rows
        .iter()
        .map(|r| {
            let mut v = sync_json(r);
            if !can_write {
                v["url"] = json!(crate::alerts::redact_target("webhook", &r.s("url")));
            }
            v
        })
        .collect();
    Ok(json!({"project": proj.slug, "syncs": syncs}))
}

pub async fn delete(state: &AppState, p: &Principal, project: &str, id: &str) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    if !p.can_write(&proj.id) {
        return Err(ApiError::forbidden());
    }
    find(state, &proj.id, id).await?;
    let mut tx = state.db.begin().await?;
    sqlx::query("DELETE FROM cohort_sync_members WHERE sync_id = $1").bind(id).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM cohort_syncs WHERE id = $1").bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(json!({"deleted": id}))
}

pub async fn run_now(state: &AppState, p: &Principal, project: &str, id: &str) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    if !p.can_write(&proj.id) {
        return Err(ApiError::forbidden());
    }
    find(state, &proj.id, id).await?;
    let outcome = run(state, id).await;
    let mut v = sync_json(&find(state, &proj.id, id).await?);
    v["project"] = json!(proj.slug);
    match outcome {
        Ok((added, removed)) => {
            v["added"] = json!(added);
            v["removed"] = json!(removed);
        }
        Err(e) => v["error"] = json!(format!("{e:#}")),
    }
    Ok(v)
}

/// Members to add and remove, given the current and the last delivered membership.
pub fn diff(current: &BTreeSet<String>, previous: &BTreeSet<String>) -> (Vec<String>, Vec<String>) {
    (current.difference(previous).cloned().collect(), previous.difference(current).cloned().collect())
}

/// One sync run. Returns (added, removed) counts.
async fn run(state: &AppState, id: &str) -> anyhow::Result<(usize, usize)> {
    let r = sqlx::query("SELECT * FROM cohort_syncs WHERE id = $1").bind(id).fetch_one(&state.db).await?;
    let project_id = r.s("project_id");
    let now = now_ms();
    let result = deliver(state, &r).await;
    let (status, err, next) = match &result {
        Ok(_) => ("ok", String::new(), now + period_ms(&r.s("frequency"))),
        Err(e) => ("failed", crate::util::truncate(&format!("{e:#}"), 500), now + RETRY_MS),
    };
    sqlx::query("UPDATE cohort_syncs SET last_run_at = $2, last_status = $3, last_error = $4, next_run_at = $5 WHERE id = $1")
        .bind(id)
        .bind(now)
        .bind(status)
        .bind(&err)
        .bind(next)
        .execute(&state.db)
        .await?;
    if let Err(e) = &result {
        tracing::warn!(sync = id, project = project_id, "cohort sync failed: {e:#}");
    }
    result
}

async fn deliver(state: &AppState, r: &sqlx::any::AnyRow) -> anyhow::Result<(usize, usize)> {
    let (id, project_id, cohort) = (r.s("id"), r.s("project_id"), r.s("cohort"));
    let proj = crate::projects::find(state, &project_id).await?.ok_or_else(|| anyhow::anyhow!("project gone"))?;
    let sql = crate::cohorts::resolve(state, &project_id, &cohort, crate::cohorts::POOL_FILTER).await.map_err(|e| anyhow::anyhow!(e.1))?;
    let mut params = sql.params.clone();
    params.push(("lim", (MAX_MEMBERS + 1).to_string()));
    let rows = state.ch.query(&format!("SELECT actor FROM ({}) ORDER BY actor LIMIT {{lim:UInt32}}", sql.members), &params).await?;
    if rows.len() > MAX_MEMBERS {
        anyhow::bail!("cohort `{cohort}` has more than {MAX_MEMBERS} members; narrow it to sync it");
    }
    let current: BTreeSet<String> = rows.iter().filter_map(|r| r["actor"].as_str().map(String::from)).filter(|a| !a.is_empty()).collect();
    let previous: BTreeSet<String> =
        sqlx::query("SELECT member FROM cohort_sync_members WHERE sync_id = $1").bind(&id).fetch_all(&state.db).await?.iter().map(|r| r.s("member")).collect();
    let (added, removed) = diff(&current, &previous);
    let secret = crate::secretbox::open(&r.s("secret"))?;
    let batches = added.len().div_ceil(BATCH).max(removed.len().div_ceil(BATCH)).max(1);
    let synced_at = iso_time(now_ms());
    for b in 0..batches {
        let slice = |v: &Vec<String>| v.iter().skip(b * BATCH).take(BATCH).cloned().collect::<Vec<_>>();
        let body = serde_json::to_vec(&json!({
            "type": "cohort_sync", "project": proj.slug, "cohort": cohort, "sync_id": id, "synced_at": synced_at,
            "batch": b + 1, "batches": batches, "size": current.len(), "added": slice(&added), "removed": slice(&removed),
        }))?;
        let resp = state
            .alert_http
            .post(r.s("url"))
            .header("content-type", "application/json")
            .header("x-vaka-event", "cohort_sync")
            .header("x-vaka-signature", format!("sha256={}", crate::alerts::sign(&secret, &body)))
            .timeout(Duration::from_secs(30))
            .body(body)
            .send()
            .await?;
        if !resp.status().is_success() {
            anyhow::bail!("webhook answered {} on batch {} of {batches}", resp.status(), b + 1);
        }
    }
    // Every batch was accepted: remember the delivered membership.
    let mut tx = state.db.begin().await?;
    for chunk in removed.chunks(200) {
        for m in chunk {
            sqlx::query("DELETE FROM cohort_sync_members WHERE sync_id = $1 AND member = $2").bind(&id).bind(m).execute(&mut *tx).await?;
        }
    }
    for chunk in added.chunks(200) {
        let placeholders: Vec<String> = (0..chunk.len()).map(|i| format!("($1, ${})", i + 2)).collect();
        let sql = format!("INSERT INTO cohort_sync_members (sync_id, member) VALUES {} ON CONFLICT (sync_id, member) DO NOTHING", placeholders.join(", "));
        let mut q = sqlx::query(&sql).bind(&id);
        for m in chunk {
            q = q.bind(m);
        }
        q.execute(&mut *tx).await?;
    }
    sqlx::query("UPDATE cohort_syncs SET last_size = $2 WHERE id = $1").bind(&id).bind(current.len() as i64).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok((added.len(), removed.len()))
}

/// GDPR erasure: forget a user id in every sync of the project.
pub async fn erase_user(state: &AppState, project_id: &str, user_id: &str) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM cohort_sync_members WHERE member = $2 AND sync_id IN (SELECT id FROM cohort_syncs WHERE project_id = $1)")
        .bind(project_id)
        .bind(user_id)
        .execute(&state.db)
        .await?;
    Ok(())
}

pub fn spawn_worker(state: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            if crate::readonly::requested() {
                continue;
            }
            let due = match sqlx::query("SELECT id FROM cohort_syncs WHERE enabled = 1 AND next_run_at <= $1 ORDER BY next_run_at LIMIT 20").bind(now_ms()).fetch_all(&state.db).await {
                Ok(rows) => rows,
                Err(e) => {
                    tracing::warn!("cohort sync worker: {e}");
                    continue;
                }
            };
            for r in due {
                let _ = run(&state, &r.s("id")).await;
            }
        }
    });
}

// ---------------------------------------------------------------------------
// REST
// ---------------------------------------------------------------------------

type J = QResult<Json<Value>>;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/projects/{p}/cohort-syncs", get(rest_list).post(rest_create))
        .route("/api/v1/projects/{p}/cohort-syncs/{id}", axum::routing::delete(rest_delete))
        .route("/api/v1/projects/{p}/cohort-syncs/{id}/run", post(rest_run))
}

async fn rest_list(State(s): State<AppState>, p: Principal, Path(project): Path<String>) -> J {
    Ok(Json(list(&s, &p, &project).await?))
}

async fn rest_create(State(s): State<AppState>, p: Principal, Path(project): Path<String>, Json(b): Json<SyncIn>) -> Result<(StatusCode, Json<Value>), ApiError> {
    Ok((StatusCode::CREATED, Json(create(&s, &p, &project, b).await?)))
}

async fn rest_delete(State(s): State<AppState>, p: Principal, Path((project, id)): Path<(String, String)>) -> J {
    Ok(Json(delete(&s, &p, &project, &id).await?))
}

async fn rest_run(State(s): State<AppState>, p: Principal, Path((project, id)): Path<(String, String)>) -> J {
    Ok(Json(run_now(&s, &p, &project, &id).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diffs_membership() {
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        let (a, r) = diff(&set(&["a", "b", "c"]), &set(&["b", "d"]));
        assert_eq!(a, vec!["a", "c"]);
        assert_eq!(r, vec!["d"]);
        assert_eq!(diff(&set(&[]), &set(&[])), (vec![], vec![]));
    }
}
