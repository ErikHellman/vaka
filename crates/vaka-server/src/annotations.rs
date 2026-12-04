//! Annotations: short notes pinned to a point (or span) in time, such as "pricing page
//! redesign shipped" or "Black Friday campaign". Releases annotate themselves: the time Vaka
//! first saw a release is listed as an annotation with source `release`. Timeseries and anomaly
//! tools include the annotations in their window so an agent can tie a change to its cause.

use crate::auth::{ApiError, Principal};
use crate::db::RowExt;
use crate::query::{project_for, QResult};
use crate::state::AppState;
use crate::util::{iso_time, new_id, now_ms, parse_time_expr};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{delete, get};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

const MAX_TEXT: usize = 500;
const MAX_TAGS: usize = 10;
const MAX_TAG_LEN: usize = 50;
/// Annotations attached to a timeseries or anomaly result.
const MAX_IN_RANGE: i64 = 100;

#[derive(Debug, Default, Clone, Deserialize)]
pub struct AnnotationIn {
    pub text: String,
    /// When it happened: relative (2h) or RFC 3339 / unix ms (default now).
    #[serde(default)]
    pub time: Option<String>,
    /// Optional end, for something that lasted (a campaign, an outage).
    #[serde(default)]
    pub end: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct ListParams {
    pub since: Option<String>,
    pub until: Option<String>,
    pub tag: Option<String>,
    /// Include release annotations (default true).
    pub releases: Option<bool>,
    pub limit: Option<i64>,
}

fn time_arg(v: Option<&str>, now: i64, what: &str) -> QResult<Option<i64>> {
    match v.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => parse_time_expr(s, now).map(Some).ok_or_else(|| ApiError::bad(format!("bad {what} `{s}`; use e.g. 2h, 7d or an RFC 3339 time"))),
    }
}

fn normalize_tags(tags: Vec<String>) -> QResult<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for t in tags {
        let t = t.trim().to_lowercase();
        if t.is_empty() {
            continue;
        }
        if t.len() > MAX_TAG_LEN || !t.chars().all(|c| c.is_alphanumeric() || "-_.:/".contains(c)) {
            return Err(ApiError::bad(format!("tags are up to {MAX_TAG_LEN} letters, digits or -_.:/ (got `{t}`)")));
        }
        if !out.contains(&t) {
            out.push(t);
        }
    }
    if out.len() > MAX_TAGS {
        return Err(ApiError::bad(format!("at most {MAX_TAGS} tags")));
    }
    Ok(out)
}

fn row_json(r: &sqlx::any::AnyRow) -> Value {
    let tags: Vec<String> = serde_json::from_str(&r.s("tags")).unwrap_or_default();
    json!({
        "id": r.s("id"),
        "time": iso_time(r.i("ts")),
        "end": r.oi("end_ts").map(iso_time),
        "text": r.s("text"),
        "tags": tags,
        "source": "manual",
        "created_by": r.s("created_by"),
    })
}

pub async fn create(state: &AppState, p: &Principal, project: &str, a: AnnotationIn) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    if !p.can_write(&proj.id) {
        return Err(ApiError::forbidden());
    }
    let text = a.text.trim().to_string();
    if text.is_empty() || text.chars().count() > MAX_TEXT {
        return Err(ApiError::bad(format!("text must be 1 to {MAX_TEXT} characters")));
    }
    let now = now_ms();
    let ts = time_arg(a.time.as_deref(), now, "time")?.unwrap_or(now);
    let end = time_arg(a.end.as_deref(), now, "end")?;
    if end.is_some_and(|e| e < ts) {
        return Err(ApiError::bad("end must not be before time"));
    }
    let tags = normalize_tags(a.tags)?;
    let id = new_id();
    sqlx::query("INSERT INTO annotations (id, project_id, ts, end_ts, text, tags, created_at, created_by) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)")
        .bind(&id)
        .bind(&proj.id)
        .bind(ts)
        .bind(end)
        .bind(&text)
        .bind(serde_json::to_string(&tags).map_err(anyhow::Error::from)?)
        .bind(now)
        .bind(p.label())
        .execute(&state.db)
        .await?;
    Ok(json!({"id": id, "project": proj.slug, "time": iso_time(ts), "end": end.map(iso_time), "text": text, "tags": tags, "source": "manual", "created_by": p.label()}))
}

/// Manual annotations overlapping `[since, until]` plus releases first seen in it, oldest first.
async fn query_range(state: &AppState, project_id: &str, since: i64, until: i64, tag: Option<&str>, releases: bool, limit: i64) -> QResult<Vec<Value>> {
    let mut out: Vec<(i64, Value)> = Vec::new();
    let mut sql = "SELECT id, ts, end_ts, text, tags, created_by FROM annotations WHERE project_id = $1 AND ts <= $3 AND COALESCE(end_ts, ts) >= $2".to_string();
    let tag_like = tag.map(|t| format!("%\"{}\"%", t.trim().to_lowercase().replace(['%', '_', '"'], "")));
    if tag_like.is_some() {
        sql.push_str(" AND tags LIKE $4");
    }
    sql.push_str(&format!(" ORDER BY ts DESC LIMIT {limit}"));
    let mut q = sqlx::query(&sql).bind(project_id).bind(since).bind(until);
    if let Some(t) = &tag_like {
        q = q.bind(t);
    }
    for r in q.fetch_all(&state.db).await? {
        out.push((r.i("ts"), row_json(&r)));
    }
    if releases && tag.is_none_or(|t| t.eq_ignore_ascii_case("release")) {
        let rows = sqlx::query(&format!(
            "SELECT version, created_at FROM releases WHERE project_id = $1 AND created_at >= $2 AND created_at <= $3 ORDER BY created_at DESC LIMIT {limit}"
        ))
        .bind(project_id)
        .bind(since)
        .bind(until)
        .fetch_all(&state.db)
        .await?;
        for r in rows {
            let v = r.s("version");
            out.push((
                r.i("created_at"),
                json!({"id": format!("release:{v}"), "time": iso_time(r.i("created_at")), "end": null, "text": format!("Release {v} first seen"),
                       "tags": ["release"], "source": "release", "release": v}),
            ));
        }
    }
    out.sort_by_key(|(t, _)| *t);
    let skip = out.len().saturating_sub(limit as usize);
    Ok(out.into_iter().skip(skip).map(|(_, v)| v).collect())
}

/// Annotations for a result window (used by timeseries and anomaly tools). Errors are logged,
/// not returned: annotations are context and must never break the main answer.
pub async fn in_range(state: &AppState, project_id: &str, since: i64, until: i64) -> Value {
    match query_range(state, project_id, since, until, None, true, MAX_IN_RANGE).await {
        Ok(v) => Value::Array(v),
        Err(e) => {
            tracing::warn!("annotations for window: {}", e.1);
            json!([])
        }
    }
}

pub async fn list(state: &AppState, p: &Principal, project: &str, l: ListParams) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    let now = now_ms();
    let since = time_arg(l.since.as_deref(), now, "since")?.unwrap_or(now - 30 * 86_400_000);
    let until = time_arg(l.until.as_deref(), now, "until")?.unwrap_or(now);
    let limit = l.limit.unwrap_or(100).clamp(1, 1000);
    let items = query_range(state, &proj.id, since, until, l.tag.as_deref().filter(|t| !t.is_empty()), l.releases.unwrap_or(true), limit).await?;
    Ok(json!({"project": proj.slug, "window": {"since": iso_time(since), "until": iso_time(until)}, "annotations": items}))
}

pub async fn delete_one(state: &AppState, p: &Principal, project: &str, id: &str) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    if !p.can_write(&proj.id) {
        return Err(ApiError::forbidden());
    }
    if id.starts_with("release:") {
        return Err(ApiError::bad("release annotations come from the release list and can't be deleted"));
    }
    let res = sqlx::query("DELETE FROM annotations WHERE project_id = $1 AND id = $2").bind(&proj.id).bind(id).execute(&state.db).await?;
    if res.rows_affected() == 0 {
        return Err(ApiError::not_found("annotation"));
    }
    Ok(json!({"deleted": id}))
}

// ---------------------------------------------------------------------------
// REST
// ---------------------------------------------------------------------------

type J = QResult<Json<Value>>;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/projects/{p}/annotations", get(rest_list).post(rest_create))
        .route("/api/v1/projects/{p}/annotations/{id}", delete(rest_delete))
}

async fn rest_list(State(s): State<AppState>, p: Principal, Path(project): Path<String>, Query(q): Query<ListParams>) -> J {
    Ok(Json(list(&s, &p, &project, q).await?))
}

async fn rest_create(State(s): State<AppState>, p: Principal, Path(project): Path<String>, Json(a): Json<AnnotationIn>) -> Result<(StatusCode, Json<Value>), ApiError> {
    Ok((StatusCode::CREATED, Json(create(&s, &p, &project, a).await?)))
}

async fn rest_delete(State(s): State<AppState>, p: Principal, Path((project, id)): Path<(String, String)>) -> J {
    Ok(Json(delete_one(&s, &p, &project, &id).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_are_normalized() {
        assert_eq!(normalize_tags(vec![" Deploy ".into(), "deploy".into(), "".into(), "campaign:bf".into()]).unwrap(), vec!["deploy", "campaign:bf"]);
        assert!(normalize_tags(vec!["has space".into()]).is_err());
        assert!(normalize_tags((0..11).map(|i| format!("t{i}")).collect()).is_err());
    }

    #[test]
    fn time_args() {
        assert_eq!(time_arg(Some("2h"), 10_000_000, "time").unwrap(), Some(10_000_000 - 7_200_000));
        assert_eq!(time_arg(None, 1, "time").unwrap(), None);
        assert!(time_arg(Some("yesterday-ish"), 1, "time").is_err());
    }
}
