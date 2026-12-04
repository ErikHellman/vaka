//! Raw data export: events, errors, sessions and spans as NDJSON or Parquet.
//!
//! - On demand: `export_data` creates a job; a background task streams the rows from
//!   ClickHouse into a file under the data directory (and the server's S3 bucket when one is
//!   configured), and the file can be downloaded for 7 days.
//! - Scheduled: an export schedule writes each completed hour or day of the chosen datasets to
//!   S3-compatible storage (the server's own bucket or a customer bucket), one file per dataset
//!   and period, and remembers how far it got so no window is skipped or written twice.

use crate::auth::{ApiError, Principal};
use crate::db::RowExt;
use crate::query::{project_for, QResult};
use crate::s3::{S3Config, S3};
use crate::state::AppState;
use crate::util::{iso_time, new_id, now_ms, parse_time_expr};
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// (dataset, ClickHouse table, time column)
const DATASETS: &[(&str, &str, &str)] = &[("events", "events", "timestamp"), ("errors", "errors", "timestamp"), ("sessions", "sessions", "started"), ("spans", "spans", "start")];
const FORMATS: &[&str] = &["ndjson", "parquet"];
const DOWNLOAD_DAYS: i64 = 7;
/// Seconds after a period ends before it is exported, for late events.
const SCHEDULE_LAG_MS: i64 = 5 * 60_000;
/// Periods one schedule catches up on per pass.
const MAX_PERIODS_PER_PASS: usize = 48;
/// Longest window for one on-demand export.
const MAX_WINDOW_MS: i64 = 400 * 86_400_000;

fn max_rows() -> u64 {
    std::env::var("VAKA_EXPORT_MAX_ROWS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(5_000_000)
}

fn dataset(name: &str) -> QResult<(&'static str, &'static str, &'static str)> {
    DATASETS
        .iter()
        .copied()
        .find(|d| d.0 == name)
        .ok_or_else(|| ApiError::bad(format!("dataset must be one of {}, not `{name}`", DATASETS.iter().map(|d| d.0).collect::<Vec<_>>().join(", "))))
}

fn format_arg(f: Option<&str>) -> QResult<&'static str> {
    let f = f.map(str::trim).filter(|f| !f.is_empty()).unwrap_or("ndjson").to_lowercase();
    FORMATS.iter().copied().find(|x| *x == f).ok_or_else(|| ApiError::bad(format!("format must be ndjson or parquet, not `{f}`")))
}

fn ext(format: &str) -> &'static str {
    if format == "parquet" { "parquet" } else { "ndjson" }
}

fn export_sql(table: &str, col: &str, format: &str, uuid_cols: &[String]) -> String {
    // Parquet has no UUID type in ClickHouse 24.x: export those columns as strings.
    let replace = if format == "parquet" && !uuid_cols.is_empty() {
        format!(" REPLACE ({})", uuid_cols.iter().map(|c| format!("toString(`{c}`) AS `{c}`")).collect::<Vec<_>>().join(", "))
    } else {
        String::new()
    };
    format!(
        "SELECT * EXCEPT (retention_days){replace} FROM {table} WHERE project_id = {{p:String}} \
         AND {col} >= fromUnixTimestamp64Milli({{since:Int64}}) AND {col} < fromUnixTimestamp64Milli({{until:Int64}}) \
         ORDER BY {col} LIMIT {{lim:UInt64}} FORMAT {}",
        if format == "parquet" { "Parquet" } else { "JSONEachRow" }
    )
}

fn window_params(project_id: &str, since: i64, until: i64) -> Vec<(&'static str, String)> {
    vec![("p", project_id.to_string()), ("since", since.to_string()), ("until", until.to_string()), ("lim", max_rows().to_string())]
}

async fn count_rows(state: &AppState, table: &str, col: &str, ps: &[(&'static str, String)]) -> anyhow::Result<u64> {
    let rows = state
        .ch
        .query(
            &format!("SELECT count() AS n FROM {table} WHERE project_id = {{p:String}} AND {col} >= fromUnixTimestamp64Milli({{since:Int64}}) AND {col} < fromUnixTimestamp64Milli({{until:Int64}})"),
            ps,
        )
        .await?;
    Ok(rows.first().and_then(|r| r["n"].as_u64()).unwrap_or(0).min(max_rows()))
}

/// Stream one window of a dataset into `path`. Returns (rows, bytes).
async fn write_window(state: &AppState, project_id: &str, ds: &str, format: &str, since: i64, until: i64, path: &str) -> anyhow::Result<(u64, u64)> {
    let (_, table, col) = dataset(ds).map_err(|e| anyhow::anyhow!(e.1))?;
    let ps = window_params(project_id, since, until);
    let rows = count_rows(state, table, col, &ps).await?;
    if let Some(dir) = std::path::Path::new(path).parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    let tmp = format!("{path}.part");
    let mut f = tokio::fs::File::create(&tmp).await?;
    let uuid_cols: Vec<String> = state
        .ch
        .query("SELECT name FROM system.columns WHERE database = currentDatabase() AND table = {t:String} AND type LIKE '%UUID%'", &[("t", table.to_string())])
        .await?
        .iter()
        .filter_map(|r| r["name"].as_str().map(String::from))
        .collect();
    let mut resp = state.ch.query_stream(&export_sql(table, col, format, &uuid_cols), &ps, 1800).await?;
    let mut bytes = 0u64;
    while let Some(chunk) = resp.chunk().await? {
        bytes += chunk.len() as u64;
        f.write_all(&chunk).await?;
    }
    f.flush().await?;
    drop(f);
    tokio::fs::rename(&tmp, path).await?;
    Ok((rows, bytes))
}

fn export_dir(state: &AppState, project_id: &str) -> String {
    format!("{}/exports/{project_id}", state.config.data_dir.trim_end_matches('/'))
}

fn s3_key(state: &AppState, project_id: &str, file: &str) -> Option<String> {
    state.s3.as_ref().map(|s3| s3.key_for(&format!("exports/{project_id}/{file}")))
}

// ---------------------------------------------------------------------------
// On-demand exports
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Deserialize)]
pub struct ExportIn {
    /// events (default), errors, sessions or spans.
    pub dataset: Option<String>,
    /// ndjson (default) or parquet.
    pub format: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
}

fn job_json(state: &AppState, slug: &str, r: &sqlx::any::AnyRow) -> Value {
    let id = r.s("id");
    let status = r.s("status");
    let mut v = json!({
        "id": id, "project": slug, "dataset": r.s("dataset"), "format": r.s("format"), "status": status,
        "window": {"since": iso_time(r.i("since_ms")), "until": iso_time(r.i("until_ms"))},
        "rows": r.i("row_count"), "bytes": r.i("bytes"),
        "created_at": iso_time(r.i("created_at")), "finished_at": r.oi("finished_at").map(iso_time),
        "expires_at": r.oi("expires_at").map(iso_time), "created_by": r.s("created_by"),
    });
    if status == "done" {
        v["download_url"] = json!(format!("{}/api/v1/projects/{slug}/exports/{id}/download", state.config.public_url.trim_end_matches('/')));
        v["download_hint"] = json!("GET with the same Authorization: Bearer token, e.g. curl -fLo export.file -H \"Authorization: Bearer $VAKA_TOKEN\" <download_url>");
        if (r.i("row_count") as u64) >= max_rows() {
            v["truncated"] = json!(format!("capped at {} rows (VAKA_EXPORT_MAX_ROWS); export a shorter window", max_rows()));
        }
    }
    if status == "failed" {
        v["error"] = json!(r.s("error"));
    }
    v
}

async fn job_row(state: &AppState, project_id: &str, id: &str) -> QResult<sqlx::any::AnyRow> {
    sqlx::query("SELECT * FROM exports WHERE project_id = $1 AND id = $2")
        .bind(project_id)
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| ApiError::not_found("export"))
}

/// Claim and run one pending job. Returns false when another task already claimed it.
async fn run_job(state: &AppState, id: &str) -> anyhow::Result<bool> {
    let claimed = sqlx::query("UPDATE exports SET status = 'running' WHERE id = $1 AND status = 'pending'").bind(id).execute(&state.db).await?.rows_affected();
    if claimed == 0 {
        return Ok(false);
    }
    let r = sqlx::query("SELECT * FROM exports WHERE id = $1").bind(id).fetch_one(&state.db).await?;
    let (project_id, format) = (r.s("project_id"), r.s("format"));
    let file = format!("{id}.{}", ext(&format));
    let path = format!("{}/{file}", export_dir(state, &project_id));
    let result = async {
        let (rows, bytes) = write_window(state, &project_id, &r.s("dataset"), &format, r.i("since_ms"), r.i("until_ms"), &path).await?;
        if let (Some(s3), Some(key)) = (&state.s3, s3_key(state, &project_id, &file)) {
            s3.put(&key, &tokio::fs::read(&path).await?).await?;
        }
        anyhow::Ok((rows, bytes))
    }
    .await;
    let now = now_ms();
    match result {
        Ok((rows, bytes)) => {
            sqlx::query("UPDATE exports SET status = 'done', row_count = $2, bytes = $3, path = $4, finished_at = $5, expires_at = $6 WHERE id = $1")
                .bind(id)
                .bind(rows as i64)
                .bind(bytes as i64)
                .bind(&path)
                .bind(now)
                .bind(now + DOWNLOAD_DAYS * 86_400_000)
                .execute(&state.db)
                .await?;
        }
        Err(e) => {
            tracing::warn!(export = id, "export failed: {e:#}");
            let _ = tokio::fs::remove_file(&path).await;
            sqlx::query("UPDATE exports SET status = 'failed', error = $2, finished_at = $3 WHERE id = $1")
                .bind(id)
                .bind(crate::util::truncate(&format!("{e:#}"), 500))
                .bind(now)
                .execute(&state.db)
                .await?;
        }
    }
    Ok(true)
}

/// Start an export. With `wait_secs`, wait up to that long for it to finish.
pub async fn create(state: &AppState, p: &Principal, project: &str, e: ExportIn, wait_secs: u64) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    // Raw rows can include user ids and event properties, so exports need write access.
    if !p.can_write(&proj.id) {
        return Err(ApiError::forbidden());
    }
    let ds = dataset(e.dataset.as_deref().unwrap_or("events"))?.0;
    let format = format_arg(e.format.as_deref())?;
    let now = now_ms();
    let since = e.since.as_deref().map(|s| parse_time_expr(s, now).ok_or_else(|| ApiError::bad(format!("bad since `{s}`")))).transpose()?.unwrap_or(now - 86_400_000);
    let until = e.until.as_deref().map(|s| parse_time_expr(s, now).ok_or_else(|| ApiError::bad(format!("bad until `{s}`")))).transpose()?.unwrap_or(now);
    if until <= since || until - since > MAX_WINDOW_MS {
        return Err(ApiError::bad("until must be after since, and the window at most 400 days"));
    }
    let running = sqlx::query("SELECT COUNT(*) AS n FROM exports WHERE project_id = $1 AND status IN ('pending', 'running')").bind(&proj.id).fetch_one(&state.db).await?.i("n");
    if running >= 3 {
        return Err(ApiError::bad("3 exports are already running for this project; wait for one to finish"));
    }
    let id = new_id();
    sqlx::query("INSERT INTO exports (id, project_id, dataset, format, since_ms, until_ms, status, created_at, created_by) VALUES ($1, $2, $3, $4, $5, $6, 'pending', $7, $8)")
        .bind(&id)
        .bind(&proj.id)
        .bind(ds)
        .bind(format)
        .bind(since)
        .bind(until)
        .bind(now)
        .bind(p.label())
        .execute(&state.db)
        .await?;
    crate::auth::audit(state, &p.label(), "export_data", &proj.id, &format!("dataset={ds} format={format} since={since} until={until}")).await;
    let st = state.clone();
    let job = id.clone();
    let handle = tokio::spawn(async move {
        if let Err(e) = run_job(&st, &job).await {
            tracing::warn!("export job {job}: {e:#}");
        }
    });
    if wait_secs > 0 {
        let _ = tokio::time::timeout(Duration::from_secs(wait_secs.min(60)), handle).await;
    }
    let r = job_row(state, &proj.id, &id).await?;
    Ok(job_json(state, &proj.slug, &r))
}

pub async fn get_one(state: &AppState, p: &Principal, project: &str, id: &str) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    if !p.can_write(&proj.id) {
        return Err(ApiError::forbidden());
    }
    Ok(job_json(state, &proj.slug, &job_row(state, &proj.id, id).await?))
}

pub async fn list(state: &AppState, p: &Principal, project: &str) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    if !p.can_write(&proj.id) {
        return Err(ApiError::forbidden());
    }
    let rows = sqlx::query("SELECT * FROM exports WHERE project_id = $1 ORDER BY created_at DESC LIMIT 50").bind(&proj.id).fetch_all(&state.db).await?;
    Ok(json!({"project": proj.slug, "exports": rows.iter().map(|r| job_json(state, &proj.slug, r)).collect::<Vec<_>>()}))
}

async fn download(state: &AppState, p: &Principal, project: &str, id: &str) -> QResult<Response> {
    let proj = project_for(state, p, project).await?;
    if !p.can_write(&proj.id) {
        return Err(ApiError::forbidden());
    }
    let r = job_row(state, &proj.id, id).await?;
    if r.s("status") != "done" {
        return Err(ApiError::bad(format!("export is {}, not done", r.s("status"))));
    }
    let path = r.s("path");
    let file = format!("{id}.{}", ext(&r.s("format")));
    if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
        let found = match (&state.s3, s3_key(state, &proj.id, &file)) {
            (Some(s3), Some(key)) => s3.get_to_file(&key, &path).await.unwrap_or(false),
            _ => false,
        };
        if !found {
            return Err(ApiError::not_found("export file"));
        }
    }
    let f = tokio::fs::File::open(&path).await.map_err(anyhow::Error::from)?;
    let stream = futures::stream::unfold(f, |mut f| async move {
        use tokio::io::AsyncReadExt;
        let mut buf = vec![0u8; 64 * 1024];
        match f.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<_, std::io::Error>(bytes::Bytes::from(buf)), f))
            }
            Err(e) => Some((Err(e), f)),
        }
    });
    let ct = if r.s("format") == "parquet" { "application/vnd.apache.parquet" } else { "application/x-ndjson" };
    let name = format!("{}-{}-{}.{}", proj.slug, r.s("dataset"), &iso_time(r.i("since_ms"))[..10], ext(&r.s("format")));
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, ct.to_string()), (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"")), (header::CONTENT_LENGTH, r.i("bytes").to_string())],
        Body::from_stream(stream),
    )
        .into_response())
}

// ---------------------------------------------------------------------------
// Scheduled exports
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Deserialize, serde::Serialize)]
pub struct Destination {
    /// `server` (the Vaka server's own S3 bucket, VAKA_S3_*) or `s3` (your bucket).
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_style: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_key_id: Option<String>,
    /// Write-only: stored encrypted, never returned.
    #[serde(default, skip_serializing)]
    pub secret_access_key: Option<String>,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct ScheduleIn {
    pub name: String,
    /// Datasets to export (default ["events"]).
    #[serde(default)]
    pub datasets: Vec<String>,
    pub format: Option<String>,
    /// hourly (default) or daily.
    pub frequency: Option<String>,
    pub destination: Destination,
    /// Backfill from this time (default: the current period; nothing older is written).
    pub start: Option<String>,
}

fn step_ms(freq: &str) -> i64 {
    if freq == "daily" { 86_400_000 } else { 3_600_000 }
}

fn export_client(allow_private: bool) -> anyhow::Result<reqwest::Client> {
    let mut b = reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).redirect(reqwest::redirect::Policy::none());
    if !allow_private {
        b = b.dns_resolver(std::sync::Arc::new(crate::netguard::PublicResolver));
    }
    Ok(b.build()?)
}

/// The S3 client and key prefix for a destination.
fn destination_client(state: &AppState, d: &Destination, secret: &str) -> Result<(S3, String), String> {
    match d.kind.as_str() {
        "server" => {
            let s3 = state.s3.clone().ok_or("this server has no S3 bucket configured (VAKA_S3_BUCKET); use kind `s3` with your bucket")?;
            let prefix = s3.key_for("exports/");
            Ok((s3, prefix))
        }
        "s3" => {
            let bucket = d.bucket.clone().map(|b| b.trim().to_string()).filter(|b| !b.is_empty()).ok_or("destination.bucket is required")?;
            if !valid_bucket(&bucket) {
                return Err("destination.bucket must be an S3 bucket name: 3 to 63 lowercase letters, digits, `.` or `-`".into());
            }
            let region = d.region.clone().map(|r| r.trim().to_string()).filter(|r| !r.is_empty()).unwrap_or_else(|| "us-east-1".into());
            if region.len() > 32 || !region.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                return Err("destination.region must be letters, digits and `-` (e.g. eu-north-1)".into());
            }
            let endpoint = d.endpoint.clone().filter(|e| !e.trim().is_empty()).unwrap_or_else(|| format!("https://s3.{region}.amazonaws.com"));
            crate::netguard::check_url(&endpoint, state.config.allow_private_alert_targets)?;
            let mut prefix = d.prefix.clone().unwrap_or_default().trim_start_matches('/').to_string();
            if !prefix.is_empty() && !prefix.ends_with('/') {
                prefix.push('/');
            }
            let cfg = S3Config {
                endpoint: endpoint.trim_end_matches('/').to_string(),
                bucket,
                region,
                access_key: d.access_key_id.clone().unwrap_or_default(),
                secret_key: secret.to_string(),
                prefix: String::new(),
                path_style: d.path_style.unwrap_or(d.endpoint.is_some()),
            };
            // The bucket ends up in the host name (virtual-hosted style), so check the final URL too.
            crate::netguard::check_url(&cfg.url_for(""), state.config.allow_private_alert_targets)?;
            let http = export_client(state.config.allow_private_alert_targets).map_err(|e| e.to_string())?;
            Ok((S3::with_client(cfg, http), prefix))
        }
        other => Err(format!("destination.kind must be server or s3, not `{other}`")),
    }
}

/// S3 bucket naming rules (also keeps the name from changing the request's host or path).
fn valid_bucket(b: &str) -> bool {
    (3..=63).contains(&b.len())
        && b.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'.' || c == b'-')
        && b.as_bytes()[0].is_ascii_alphanumeric()
        && b.as_bytes()[b.len() - 1].is_ascii_alphanumeric()
        && !b.contains("..")
}

/// Object key for one dataset and period: `<prefix><project>/<dataset>/<YYYY-MM-DD>/<HH>.<ext>`
/// (daily: `<prefix><project>/<dataset>/<YYYY-MM-DD>.<ext>`), in UTC.
pub fn object_key(prefix: &str, project_slug: &str, ds: &str, freq: &str, start_ms: i64, format: &str) -> String {
    let t = iso_time(start_ms);
    let (date, hour) = (&t[..10], &t[11..13]);
    if freq == "daily" {
        format!("{prefix}{project_slug}/{ds}/{date}.{}", ext(format))
    } else {
        format!("{prefix}{project_slug}/{ds}/{date}/{hour}.{}", ext(format))
    }
}

fn schedule_json(r: &sqlx::any::AnyRow) -> Value {
    let dest: Destination = serde_json::from_str(&r.s("destination")).unwrap_or_default();
    let datasets: Vec<String> = serde_json::from_str(&r.s("datasets")).unwrap_or_default();
    json!({
        "id": r.s("id"), "name": r.s("name"), "datasets": datasets, "format": r.s("format"), "frequency": r.s("frequency"),
        "destination": dest, "enabled": r.i("enabled") != 0, "exported_until": iso_time(r.i("cursor_ms")),
        "last_run_at": r.oi("last_run_at").map(iso_time), "last_error": r.s("last_error"), "files_written": r.i("files_written"),
        "created_at": iso_time(r.i("created_at")), "created_by": r.s("created_by"),
    })
}

pub async fn create_schedule(state: &AppState, p: &Principal, project: &str, s: ScheduleIn) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    if !p.can_write(&proj.id) {
        return Err(ApiError::forbidden());
    }
    let name = s.name.trim().to_string();
    if name.is_empty() || name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)) {
        return Err(ApiError::bad("name must be 1 to 64 letters, digits, - or _"));
    }
    let mut datasets = Vec::new();
    for d in if s.datasets.is_empty() { vec!["events".to_string()] } else { s.datasets } {
        let ds = dataset(d.trim())?.0.to_string();
        if !datasets.contains(&ds) {
            datasets.push(ds);
        }
    }
    let format = format_arg(s.format.as_deref())?;
    let freq = match s.frequency.as_deref().unwrap_or("hourly") {
        f @ ("hourly" | "daily") => f,
        other => return Err(ApiError::bad(format!("frequency must be hourly or daily, not `{other}`"))),
    };
    let mut dest = s.destination;
    let secret = dest.secret_access_key.take().unwrap_or_default();
    if dest.kind == "s3" && (secret.is_empty() || dest.access_key_id.as_deref().unwrap_or("").is_empty()) {
        return Err(ApiError::bad("destination needs access_key_id and secret_access_key"));
    }
    let (client, prefix) = destination_client(state, &dest, &secret).map_err(ApiError::bad)?;
    // Check the credentials and bucket now rather than at the first export.
    client
        .put(&format!("{prefix}{}/.vaka-export-check", proj.slug), format!("Vaka export schedule `{name}` can write here.\n").as_bytes())
        .await
        .map_err(|e| ApiError::bad(format!("can't write to the destination: {e:#}")))?;
    let now = now_ms();
    let step = step_ms(freq);
    let start = match s.start.as_deref().filter(|x| !x.is_empty()) {
        Some(x) => parse_time_expr(x, now).ok_or_else(|| ApiError::bad(format!("bad start `{x}`")))?,
        None => now,
    };
    let cursor = start.div_euclid(step) * step;
    let id = new_id();
    let res = sqlx::query(
        "INSERT INTO export_schedules (id, project_id, name, datasets, format, frequency, destination, secret, cursor_ms, created_at, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) ON CONFLICT (project_id, name) DO NOTHING",
    )
    .bind(&id)
    .bind(&proj.id)
    .bind(&name)
    .bind(serde_json::to_string(&datasets).map_err(anyhow::Error::from)?)
    .bind(format)
    .bind(freq)
    .bind(serde_json::to_string(&dest).map_err(anyhow::Error::from)?)
    .bind(if secret.is_empty() { String::new() } else { crate::secretbox::seal(&secret) })
    .bind(cursor)
    .bind(now)
    .bind(p.label())
    .execute(&state.db)
    .await?;
    if res.rows_affected() == 0 {
        return Err(ApiError::bad(format!("an export schedule named `{name}` already exists")));
    }
    crate::auth::audit(state, &p.label(), "create_export_schedule", &proj.id, &format!("name={name} kind={} datasets={}", dest.kind, datasets.join(","))).await;
    let r = sqlx::query("SELECT * FROM export_schedules WHERE id = $1").bind(&id).fetch_one(&state.db).await?;
    let mut v = schedule_json(&r);
    v["project"] = json!(proj.slug);
    v["layout"] = json!(if freq == "daily" {
        format!("{prefix}{}/<dataset>/<YYYY-MM-DD>.{}", proj.slug, ext(format))
    } else {
        format!("{prefix}{}/<dataset>/<YYYY-MM-DD>/<HH>.{}", proj.slug, ext(format))
    });
    Ok(v)
}

pub async fn list_schedules(state: &AppState, p: &Principal, project: &str) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    let rows = sqlx::query("SELECT * FROM export_schedules WHERE project_id = $1 ORDER BY name").bind(&proj.id).fetch_all(&state.db).await?;
    Ok(json!({"project": proj.slug, "schedules": rows.iter().map(schedule_json).collect::<Vec<_>>()}))
}

pub async fn delete_schedule(state: &AppState, p: &Principal, project: &str, name: &str) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    if !p.can_write(&proj.id) {
        return Err(ApiError::forbidden());
    }
    let res = sqlx::query("DELETE FROM export_schedules WHERE project_id = $1 AND (name = $2 OR id = $2)").bind(&proj.id).bind(name).execute(&state.db).await?;
    if res.rows_affected() == 0 {
        return Err(ApiError::not_found("export schedule"));
    }
    Ok(json!({"deleted": name}))
}

/// Write every completed period of one schedule that has not been written yet.
async fn process_schedule(state: &AppState, id: &str) -> anyhow::Result<usize> {
    let r = sqlx::query("SELECT * FROM export_schedules WHERE id = $1").bind(id).fetch_one(&state.db).await?;
    let proj = crate::projects::find(state, &r.s("project_id")).await?.ok_or_else(|| anyhow::anyhow!("project gone"))?;
    let dest: Destination = serde_json::from_str(&r.s("destination"))?;
    let secret = if r.s("secret").is_empty() { String::new() } else { crate::secretbox::open(&r.s("secret"))? };
    let (freq, format) = (r.s("frequency"), r.s("format"));
    let datasets: Vec<String> = serde_json::from_str(&r.s("datasets"))?;
    let step = step_ms(&freq);
    let mut cursor = r.i("cursor_ms");
    let now = now_ms();
    let mut written = 0usize;
    let result: anyhow::Result<()> = async {
        let (client, prefix) = destination_client(state, &dest, &secret).map_err(|e| anyhow::anyhow!(e))?;
        let mut periods = 0;
        while cursor + step + SCHEDULE_LAG_MS <= now && periods < MAX_PERIODS_PER_PASS {
            for ds in &datasets {
                let path = format!("{}/schedule-{id}.{}", export_dir(state, &proj.id), ext(&format));
                write_window(state, &proj.id, ds, &format, cursor, cursor + step, &path).await?;
                let bytes = tokio::fs::read(&path).await?;
                let _ = tokio::fs::remove_file(&path).await;
                client.put(&object_key(&prefix, &proj.slug, ds, &freq, cursor, &format), &bytes).await?;
                written += 1;
            }
            cursor += step;
            periods += 1;
            sqlx::query("UPDATE export_schedules SET cursor_ms = $2, files_written = files_written + $3 WHERE id = $1").bind(id).bind(cursor).bind(datasets.len() as i64).execute(&state.db).await?;
        }
        Ok(())
    }
    .await;
    let err = result.as_ref().err().map(|e| crate::util::truncate(&format!("{e:#}"), 500)).unwrap_or_default();
    sqlx::query("UPDATE export_schedules SET last_run_at = $2, last_error = $3 WHERE id = $1").bind(id).bind(now).bind(&err).execute(&state.db).await?;
    result.map(|_| written)
}

/// Run a schedule now: write every completed period that is due.
pub async fn run_schedule(state: &AppState, p: &Principal, project: &str, name: &str) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    if !p.can_write(&proj.id) {
        return Err(ApiError::forbidden());
    }
    let id = sqlx::query("SELECT id FROM export_schedules WHERE project_id = $1 AND (name = $2 OR id = $2)")
        .bind(&proj.id)
        .bind(name)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| ApiError::not_found("export schedule"))?
        .s("id");
    let written = process_schedule(state, &id).await;
    let r = sqlx::query("SELECT * FROM export_schedules WHERE id = $1").bind(&id).fetch_one(&state.db).await?;
    let mut v = schedule_json(&r);
    v["project"] = json!(proj.slug);
    v["files_written_now"] = json!(written.as_ref().map(|n| *n).unwrap_or(0));
    if let Err(e) = written {
        v["error"] = json!(format!("{e:#}"));
    }
    Ok(v)
}

/// Background work: pending on-demand jobs (after a restart), expiry, and schedules.
pub fn spawn_worker(state: AppState) {
    tokio::spawn(async move {
        // Jobs that were running when the server stopped start again.
        let _ = sqlx::query("UPDATE exports SET status = 'pending' WHERE status = 'running'").execute(&state.db).await;
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            if crate::readonly::requested() {
                continue;
            }
            if let Err(e) = worker_pass(&state).await {
                tracing::warn!("export worker: {e:#}");
            }
        }
    });
}

async fn worker_pass(state: &AppState) -> anyhow::Result<()> {
    let now = now_ms();
    for r in sqlx::query("SELECT id FROM exports WHERE status = 'pending' AND created_at < $1 ORDER BY created_at LIMIT 10").bind(now - 30_000).fetch_all(&state.db).await? {
        run_job(state, &r.s("id")).await?;
    }
    for r in sqlx::query("SELECT id, project_id, path, format FROM exports WHERE status = 'done' AND expires_at < $1").bind(now).fetch_all(&state.db).await? {
        let _ = tokio::fs::remove_file(r.s("path")).await;
        if let (Some(s3), Some(key)) = (&state.s3, s3_key(state, &r.s("project_id"), &format!("{}.{}", r.s("id"), ext(&r.s("format"))))) {
            let _ = s3.delete(&key).await;
        }
        sqlx::query("UPDATE exports SET status = 'expired', path = '' WHERE id = $1").bind(r.s("id")).execute(&state.db).await?;
    }
    sqlx::query("DELETE FROM exports WHERE created_at < $1 AND status IN ('expired', 'failed')").bind(now - 30 * 86_400_000).execute(&state.db).await?;
    for r in sqlx::query("SELECT id, frequency, cursor_ms FROM export_schedules WHERE enabled = 1").fetch_all(&state.db).await? {
        if r.i("cursor_ms") + step_ms(&r.s("frequency")) + SCHEDULE_LAG_MS > now {
            continue;
        }
        if let Err(e) = process_schedule(state, &r.s("id")).await {
            tracing::warn!(schedule = r.s("id"), "export schedule failed: {e:#}");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// REST
// ---------------------------------------------------------------------------

type J = QResult<Json<Value>>;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/projects/{p}/exports", get(rest_list).post(rest_create))
        .route("/api/v1/projects/{p}/exports/{id}", get(rest_get))
        .route("/api/v1/projects/{p}/exports/{id}/download", get(rest_download))
        .route("/api/v1/projects/{p}/export-schedules", get(rest_list_schedules).post(rest_create_schedule))
        .route("/api/v1/projects/{p}/export-schedules/{name}", axum::routing::delete(rest_delete_schedule))
        .route("/api/v1/projects/{p}/export-schedules/{name}/run", post(rest_run_schedule))
}

#[derive(Deserialize, Default)]
struct WaitQuery {
    wait: Option<u64>,
}

async fn rest_list(State(s): State<AppState>, p: Principal, Path(project): Path<String>) -> J {
    Ok(Json(list(&s, &p, &project).await?))
}

async fn rest_create(State(s): State<AppState>, p: Principal, Path(project): Path<String>, Query(q): Query<WaitQuery>, Json(e): Json<ExportIn>) -> Result<(StatusCode, Json<Value>), ApiError> {
    Ok((StatusCode::ACCEPTED, Json(create(&s, &p, &project, e, q.wait.unwrap_or(0)).await?)))
}

async fn rest_get(State(s): State<AppState>, p: Principal, Path((project, id)): Path<(String, String)>) -> J {
    Ok(Json(get_one(&s, &p, &project, &id).await?))
}

async fn rest_download(State(s): State<AppState>, p: Principal, Path((project, id)): Path<(String, String)>) -> Result<Response, ApiError> {
    download(&s, &p, &project, &id).await
}

async fn rest_list_schedules(State(s): State<AppState>, p: Principal, Path(project): Path<String>) -> J {
    Ok(Json(list_schedules(&s, &p, &project).await?))
}

async fn rest_create_schedule(State(s): State<AppState>, p: Principal, Path(project): Path<String>, Json(b): Json<ScheduleIn>) -> Result<(StatusCode, Json<Value>), ApiError> {
    Ok((StatusCode::CREATED, Json(create_schedule(&s, &p, &project, b).await?)))
}

async fn rest_delete_schedule(State(s): State<AppState>, p: Principal, Path((project, name)): Path<(String, String)>) -> J {
    Ok(Json(delete_schedule(&s, &p, &project, &name).await?))
}

async fn rest_run_schedule(State(s): State<AppState>, p: Principal, Path((project, name)): Path<(String, String)>) -> J {
    Ok(Json(run_schedule(&s, &p, &project, &name).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_names() {
        assert!(valid_bucket("my-exports.2026"));
        for bad in ["ab", "127.0.0.1:8123/x#", "evil.com/", "a@b", "UPPER", "-lead", "trail.", "a..b", "x?y"] {
            assert!(!valid_bucket(bad), "{bad}");
        }
    }

    #[test]
    fn keys_and_sql() {
        // 2026-12-04T10:00:00Z
        let t = 1_796_378_400_000;
        assert_eq!(object_key("exp/", "web", "events", "hourly", t, "ndjson"), "exp/web/events/2026-12-04/10.ndjson");
        assert_eq!(object_key("", "web", "spans", "daily", t, "parquet"), "web/spans/2026-12-04.parquet");
        let sql = export_sql("spans", "start", "parquet", &["span_id".into()]);
        assert!(sql.contains("start >= fromUnixTimestamp64Milli({since:Int64})") && sql.ends_with("FORMAT Parquet"), "{sql}");
        assert!(sql.contains("REPLACE (toString(`span_id`) AS `span_id`)"), "{sql}");
        assert!(!export_sql("spans", "start", "ndjson", &["span_id".into()]).contains("REPLACE"));
        assert!(dataset("logs").is_err() && format_arg(Some("CSV")).is_err() && format_arg(None).unwrap() == "ndjson");
    }
}
