//! Public ingest API: `/ingest/v1/*`. Authenticated by a per-project ingest key
//! (write-only, safe to embed in apps). Requests are validated, enriched and
//! queued; heavy work (symbolication, grouping) happens in the processor.

use crate::models::*;
use crate::processor::{EventRow, SessionRow, Work};
use crate::state::{AppState, ProjectInfo};
use crate::util::{ch_time, new_id, now_ms, parse_timestamp, sha256_hex, truncate};
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};

pub const MAX_ITEMS_PER_REQUEST: usize = 1000;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/ingest/v1/batch", post(batch))
        .route("/ingest/v1/flags", post(flags))
        .route("/ingest/v1/replay", post(replay).layer(axum::extract::DefaultBodyLimit::max(crate::replay::MAX_SEGMENT_BYTES)))
        .route("/ingest/v1/feedback", post(feedback).layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024)))
        .route("/ingest/v1/profiles", post(profiles).layer(axum::extract::DefaultBodyLimit::max(20 * 1024 * 1024)))
        .route("/ingest/v1/profiles/pprof", post(profile_pprof).layer(axum::extract::DefaultBodyLimit::max(20 * 1024 * 1024)))
        .route("/ingest/v1/attachments", post(attachments).layer(axum::extract::DefaultBodyLimit::max(64 * 1024 * 1024)))
        .route("/ingest/v1/minidump", post(minidump).layer(axum::extract::DefaultBodyLimit::max(128 * 1024 * 1024)))
        .route("/ingest/v1/{kind}", post(single_kind))
        .route("/ingest/v1/monitors/{slug}/check-ins", post(monitor_check_in))
        .route("/ingest/v1/monitors/{slug}/{status}", get(monitor_check_in_short).post(monitor_check_in_short))
        .route("/ingest/v1/ping", get(|| async { Json(json!({"ok": true})) }))
        // OTLP/HTTP: set OTEL_EXPORTER_OTLP_ENDPOINT to <vaka>/ingest/otlp (the SDK appends /v1/traces).
        .route("/ingest/otlp/v1/traces", post(otlp_traces).layer(axum::extract::DefaultBodyLimit::max(20 * 1024 * 1024)))
        .route("/ingest/otlp/v1/logs", post(otlp_logs).layer(axum::extract::DefaultBodyLimit::max(20 * 1024 * 1024)))
        .route("/ingest/otlp/v1/metrics", post(otlp_metrics).layer(axum::extract::DefaultBodyLimit::max(20 * 1024 * 1024)))
}

#[derive(Deserialize)]
pub struct KeyQuery {
    key: Option<String>,
}

#[derive(Serialize)]
struct Rejected {
    index: usize,
    error: String,
}

pub struct IngestError(StatusCode, String);

impl IntoResponse for IngestError {
    fn into_response(self) -> Response {
        let retry = self.0 == StatusCode::SERVICE_UNAVAILABLE || self.0 == StatusCode::TOO_MANY_REQUESTS;
        let mut r = (self.0, Json(json!({"error": self.1, "docs": "/docs/ingest.md"}))).into_response();
        if retry {
            r.headers_mut().insert(axum::http::header::RETRY_AFTER, axum::http::HeaderValue::from_static("30"));
        }
        r
    }
}

fn read_only_error() -> IngestError {
    IngestError(
        StatusCode::SERVICE_UNAVAILABLE,
        "Vaka is in read-only maintenance mode: error and feedback items are paused, retry later (events, sessions and spans are accepted)".into(),
    )
}

fn extract_key(headers: &HeaderMap, q: &KeyQuery) -> Option<String> {
    if let Some(k) = headers.get("x-vaka-key").and_then(|v| v.to_str().ok()) {
        return Some(k.trim().to_string());
    }
    if let Some(k) = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    {
        return Some(k.trim().to_string());
    }
    q.key.clone()
}

async fn authenticate(state: &AppState, headers: &HeaderMap, q: &KeyQuery) -> Result<ProjectInfo, IngestError> {
    let key = extract_key(headers, q).ok_or_else(|| {
        IngestError(
            StatusCode::UNAUTHORIZED,
            "missing ingest key: send it as the `X-Vaka-Key` header (or `?key=` for sendBeacon)".into(),
        )
    })?;
    match crate::projects::by_ingest_key(state, &key).await {
        Ok(Some(p)) => Ok(p),
        Ok(None) => Err(IngestError(
            StatusCode::UNAUTHORIZED,
            "unknown or revoked ingest key: check the key in the project settings (keys start with `vk_`)".into(),
        )),
        Err(e) => {
            tracing::error!("ingest key lookup failed: {e:#}");
            Err(IngestError(StatusCode::SERVICE_UNAVAILABLE, "temporarily unavailable, retry later".into()))
        }
    }
}

/// Request-level context used to enrich items.
pub struct RequestCtx {
    pub ip: Option<IpAddr>,
    pub user_agent: String,
    pub country: String,
    pub sdk: SdkInfo,
    /// What the SDK saw in the page: `webdriver` or `headless` when the browser is automated.
    pub automation: String,
}

/// The client's address. Forwarding headers are only believed when the TCP peer is a trusted
/// proxy (`VAKA_TRUSTED_PROXIES`); otherwise anyone could pick their own address and dodge the
/// per-address limits. In `X-Forwarded-For` the rightmost hop that isn't itself trusted wins.
pub(crate) fn client_ip(headers: &HeaderMap, peer: SocketAddr, trusted: &[crate::config::Cidr]) -> Option<IpAddr> {
    let is_trusted = |ip: IpAddr| trusted.iter().any(|c| c.contains(ip));
    if !is_trusted(peer.ip()) {
        return Some(peer.ip());
    }
    if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        let hops: Vec<IpAddr> = xff.split(',').filter_map(|s| s.trim().parse().ok()).collect();
        if let Some(ip) = hops.iter().rev().find(|ip| !is_trusted(**ip)).or(hops.first()) {
            return Some(*ip);
        }
    }
    if let Some(ip) = headers.get("x-real-ip").and_then(|v| v.to_str().ok()).and_then(|s| s.trim().parse().ok()) {
        return Some(ip);
    }
    Some(peer.ip())
}

fn country(state: &AppState, headers: &HeaderMap, ip: Option<IpAddr>) -> String {
    for h in ["cf-ipcountry", "x-vercel-ip-country", "x-country-code"] {
        if let Some(c) = headers.get(h).and_then(|v| v.to_str().ok()) {
            let c = c.trim().to_uppercase();
            if c.len() == 2 && c != "XX" {
                return c;
            }
        }
    }
    ip.and_then(|ip| state.geoip.country(ip)).unwrap_or_default()
}

fn parse_body(body: &Bytes) -> Result<Value, IngestError> {
    serde_json::from_slice(body).map_err(|e| {
        IngestError(StatusCode::BAD_REQUEST, format!("request body is not valid JSON: {e}"))
    })
}

async fn batch(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<KeyQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, IngestError> {
    let project = authenticate(&state, &headers, &q).await?;
    let v = parse_body(&body)?;
    let batch: Batch = serde_json::from_value(v).map_err(|e| {
        IngestError(StatusCode::BAD_REQUEST, format!("expected {{\"sdk\": {{...}}, \"items\": [...]}}: {e}"))
    })?;
    let mut ctx = build_ctx(&state, &headers, peer, batch.sdk.unwrap_or_default());
    if let Some(a) = batch.client.as_ref().and_then(|c| c.automation.as_deref()) {
        ctx.automation = automation_value(a);
    }
    accept(&state, &project, &ctx, batch.items, None).await
}

/// Evaluate all feature flags for one identity: `{distinct_id, user_id?, properties?, environment?}`.
async fn flags(State(state): State<AppState>, Query(q): Query<KeyQuery>, headers: HeaderMap, body: Bytes) -> Result<Response, IngestError> {
    let project = authenticate(&state, &headers, &q).await?;
    let req: crate::flags::EvalRequest = serde_json::from_value(parse_body(&body)?).map_err(|e| IngestError(StatusCode::BAD_REQUEST, format!("invalid flag request: {e}")))?;
    match crate::flags::evaluate_all(&state, &project, &req).await {
        Ok(v) => Ok(Json(v).into_response()),
        Err(e) if e.to_string().contains("required") => Err(IngestError(StatusCode::BAD_REQUEST, e.to_string())),
        Err(e) => {
            tracing::error!("flag evaluation failed: {e:#}");
            Err(IngestError(StatusCode::INTERNAL_SERVER_ERROR, "flag evaluation failed".into()))
        }
    }
}

/// Query-string form of a check-in, for crontab one-liners (`curl .../ok?key=...`).
#[derive(Deserialize)]
pub struct CheckInQuery {
    key: Option<String>,
    check_in_id: Option<String>,
    duration_ms: Option<i64>,
    release: Option<String>,
    environment: Option<String>,
    message: Option<String>,
}

fn check_in_error(e: crate::monitors::CheckInError) -> IngestError {
    use crate::monitors::CheckInError::*;
    match e {
        NotFound(m) => IngestError(StatusCode::NOT_FOUND, m),
        Bad(m) => IngestError(StatusCode::BAD_REQUEST, m),
        RateLimited => IngestError(StatusCode::TOO_MANY_REQUESTS, "at most one check-in per second per monitor and status".into()),
        Internal(e) => {
            tracing::error!("monitor check-in failed: {e:#}");
            IngestError(StatusCode::SERVICE_UNAVAILABLE, "temporarily unavailable, retry later".into())
        }
    }
}

async fn monitor_check_in(State(state): State<AppState>, Path(slug): Path<String>, Query(q): Query<KeyQuery>, headers: HeaderMap, body: Bytes) -> Result<Response, IngestError> {
    let project = authenticate(&state, &headers, &q).await?;
    if crate::readonly::requested() {
        return Err(read_only_error());
    }
    let ci: crate::monitors::CheckIn = if body.is_empty() {
        Default::default()
    } else {
        serde_json::from_value(parse_body(&body)?).map_err(|e| IngestError(StatusCode::BAD_REQUEST, format!("invalid check-in: {e}")))?
    };
    let v = crate::monitors::check_in(&state, &project, &slug, ci).await.map_err(check_in_error)?;
    Ok((StatusCode::ACCEPTED, Json(v)).into_response())
}

async fn monitor_check_in_short(State(state): State<AppState>, Path((slug, status)): Path<(String, String)>, Query(q): Query<CheckInQuery>, headers: HeaderMap) -> Result<Response, IngestError> {
    let project = authenticate(&state, &headers, &KeyQuery { key: q.key.clone() }).await?;
    if crate::readonly::requested() {
        return Err(read_only_error());
    }
    let status = match status.as_str() {
        "start" | "in_progress" => "in_progress",
        "ok" | "success" => "ok",
        "error" | "fail" => "error",
        _ => return Err(IngestError(StatusCode::NOT_FOUND, "use /ok, /error or /start (or POST /check-ins with a JSON body)".into())),
    };
    let ci = crate::monitors::CheckIn {
        status: Some(status.into()),
        check_in_id: q.check_in_id,
        duration_ms: q.duration_ms,
        release: q.release,
        environment: q.environment,
        message: q.message,
        monitor: None,
    };
    let v = crate::monitors::check_in(&state, &project, &slug, ci).await.map_err(check_in_error)?;
    Ok((StatusCode::ACCEPTED, Json(v)).into_response())
}

async fn single_kind(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(kind): Path<String>,
    Query(q): Query<KeyQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, IngestError> {
    let ty = match kind.as_str() {
        "errors" => "error",
        "sessions" => "session",
        "events" => "event",
        "spans" => "span",
        "metrics" => "metric",
        "users" => "user",
        "groups" => "group",
        "identify" => "identify",
        other => {
            return Err(IngestError(
                StatusCode::NOT_FOUND,
                format!("unknown ingest endpoint `{other}`: use errors, sessions, events, spans, metrics, users, groups, identify or batch"),
            ))
        }
    };
    let project = authenticate(&state, &headers, &q).await?;
    let v = parse_body(&body)?;
    let sdk = sdk_from_headers(&headers);
    let items = match v {
        Value::Array(a) => a,
        other => vec![other],
    };
    let ctx = build_ctx(&state, &headers, peer, sdk);
    accept(&state, &project, &ctx, items, Some(ty)).await
}

/// Profiles: one profile item (or an array). Its own route for the 20 MB body limit.
async fn profiles(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<KeyQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, IngestError> {
    let project = authenticate(&state, &headers, &q).await?;
    let items = match parse_body(&body)? {
        Value::Array(a) => a,
        other => vec![other],
    };
    let ctx = build_ctx(&state, &headers, peer, sdk_from_headers(&headers));
    accept(&state, &project, &ctx, items, Some("profile")).await
}

/// A pprof CPU profile (protobuf, gzipped or not) with metadata in the query string.
async fn profile_pprof(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<KeyQuery>,
    Query(meta): Query<crate::profiling::PprofMeta>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, IngestError> {
    let project = authenticate(&state, &headers, &q).await?;
    let ctx = build_ctx(&state, &headers, peer, sdk_from_headers(&headers));
    let now = now_ms();
    if let Some(ip) = ctx.ip {
        let key = format!("{}|{}", project.id, crate::ratelimit::ip_key(ip));
        if !crate::ratelimit::INGEST.take_n(&key, 1, state.config.ingest_per_ip_minute, now) {
            return Err(IngestError(StatusCode::TOO_MANY_REQUESTS, "too many items from this address for this project, retry with backoff".into()));
        }
    }
    if !crate::ratelimit::INGEST.take_n(&project.id, 1, state.config.ingest_per_project_minute, now) {
        return Err(IngestError(StatusCode::TOO_MANY_REQUESTS, "this project is over its ingest rate limit, retry with backoff".into()));
    }
    // Gunzip and protobuf decoding are CPU-heavy: keep them off the async workers.
    let item = tokio::task::spawn_blocking(move || crate::profiling::from_pprof(&body, meta))
        .await
        .map_err(|e| IngestError(StatusCode::INTERNAL_SERVER_ERROR, format!("profile decoding failed: {e}")))?
        .map_err(|e| IngestError(StatusCode::BAD_REQUEST, e))?;
    crate::profiling::enqueue(&project, item).map_err(|e| {
        let code = if e.contains("queue") || e.contains("not running") { StatusCode::TOO_MANY_REQUESTS } else { StatusCode::BAD_REQUEST };
        IngestError(code, e)
    })?;
    Ok((StatusCode::ACCEPTED, Json(json!({"accepted": 1, "rejected": []}))).into_response())
}

/// The SDK's automation report, kept to a short known word.
fn automation_value(v: &str) -> String {
    match v.trim().to_ascii_lowercase().as_str() {
        "" | "none" | "false" | "null" => String::new(),
        "webdriver" => "webdriver".into(),
        _ => "headless".into(),
    }
}

fn sdk_from_headers(headers: &HeaderMap) -> SdkInfo {
    headers
        .get("x-vaka-sdk")
        .and_then(|v| v.to_str().ok())
        .map(|s| {
            let (name, version) = s.split_once('/').unwrap_or((s, ""));
            SdkInfo { name: truncate(name, 64), version: truncate(version, 32) }
        })
        .unwrap_or_default()
}

fn feedback_error(r: crate::feedback::Reject) -> IngestError {
    use crate::feedback::Reject;
    match r {
        Reject::Bad(m) => IngestError(StatusCode::BAD_REQUEST, m),
        Reject::RateLimited(m) => IngestError(StatusCode::TOO_MANY_REQUESTS, m),
        Reject::Unavailable(m) => {
            tracing::error!("feedback ingest failed: {m}");
            IngestError(StatusCode::SERVICE_UNAVAILABLE, "temporarily unavailable, retry later".into())
        }
    }
}

/// User feedback: a JSON object, or `multipart/form-data` with a `feedback` JSON part and up to
/// three image parts (PNG, JPEG, WebP; 5 MB each).
async fn feedback(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<KeyQuery>,
    req: axum::extract::Request,
) -> Result<Response, IngestError> {
    use axum::extract::FromRequest;
    let headers = req.headers().clone();
    let project = authenticate(&state, &headers, &q).await?;
    let _slot = crate::readonly::Pending::try_acquire(1).ok_or_else(read_only_error)?;
    let ct = headers.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_lowercase();
    let mut item: Option<crate::feedback::FeedbackItem> = None;
    let mut uploads = Vec::new();
    let bad_json = |e: serde_json::Error| IngestError(StatusCode::BAD_REQUEST, format!("invalid feedback JSON: {e}"));
    if ct.starts_with("multipart/form-data") {
        let mut mp = axum::extract::Multipart::from_request(req, &state).await.map_err(|e| IngestError(StatusCode::BAD_REQUEST, format!("bad multipart body: {e}")))?;
        while let Some(mut field) = mp.next_field().await.map_err(|e| IngestError(StatusCode::BAD_REQUEST, format!("bad multipart body: {e}")))? {
            let name = field.name().unwrap_or("").to_string();
            if name == "feedback" && field.file_name().is_none() {
                let text = field.text().await.map_err(|e| IngestError(StatusCode::BAD_REQUEST, e.to_string()))?;
                item = Some(serde_json::from_str(&text).map_err(bad_json)?);
                continue;
            }
            if uploads.len() >= crate::feedback::MAX_ATTACHMENTS {
                return Err(IngestError(StatusCode::BAD_REQUEST, format!("at most {} attachments per feedback", crate::feedback::MAX_ATTACHMENTS)));
            }
            let file_name = field.file_name().map(String::from).unwrap_or_else(|| name.clone());
            let mut bytes = Vec::new();
            while let Some(chunk) = field.chunk().await.map_err(|e| IngestError(StatusCode::BAD_REQUEST, format!("upload interrupted: {e}")))? {
                bytes.extend_from_slice(&chunk);
                if bytes.len() > crate::feedback::MAX_ATTACHMENT_BYTES {
                    return Err(IngestError(StatusCode::PAYLOAD_TOO_LARGE, format!("attachment `{file_name}` is larger than 5 MB")));
                }
            }
            uploads.push(crate::feedback::Upload { name: file_name, bytes });
        }
    } else {
        let body = Bytes::from_request(req, &state).await.map_err(|e| IngestError(StatusCode::BAD_REQUEST, e.to_string()))?;
        item = Some(serde_json::from_value(parse_body(&body)?).map_err(bad_json)?);
    }
    let item = item.ok_or_else(|| IngestError(StatusCode::BAD_REQUEST, "missing `feedback` part (a JSON object with at least `message`)".into()))?;
    let ctx = build_ctx(&state, &headers, peer, sdk_from_headers(&headers));
    let v = crate::feedback::ingest(&state, &project, &ctx, item, uploads).await.map_err(feedback_error)?;
    Ok((StatusCode::ACCEPTED, Json(v)).into_response())
}

/// A session replay segment: rrweb events in a JSON envelope, gzipped or plain.
async fn replay(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<KeyQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, IngestError> {
    use crate::replay::Reject;
    let project = authenticate(&state, &headers, &q).await?;
    let _slot = crate::readonly::Pending::try_acquire(1).ok_or_else(read_only_error)?;
    let seg = crate::replay::parse_body(&body).map_err(|e| IngestError(StatusCode::BAD_REQUEST, e))?;
    let ctx = build_ctx(&state, &headers, peer, sdk_from_headers(&headers));
    let controls = crate::ingest_controls::for_project(&state, &project.id).await;
    if let Some(reason) = crate::ingest_controls::replay_filter(&project.id, &controls, &ctx) {
        // 403 tells the SDK to stop recording for this page.
        return Err(IngestError(StatusCode::FORBIDDEN, format!("replay from this client is filtered ({reason})")));
    }
    match crate::replay::ingest(&state, &project, &ctx, seg).await {
        Ok(v) => Ok((StatusCode::ACCEPTED, Json(v)).into_response()),
        Err(Reject::Bad(m)) => Err(IngestError(StatusCode::BAD_REQUEST, m)),
        // 403 tells the SDK to stop recording for this page.
        Err(Reject::Disabled) => Err(IngestError(StatusCode::FORBIDDEN, "session replay is turned off for this project (enable it in the project settings)".into())),
        Err(Reject::RateLimited(m)) => Err(IngestError(StatusCode::TOO_MANY_REQUESTS, m)),
        Err(Reject::Unavailable(m)) => {
            tracing::error!("replay ingest failed: {m}");
            Err(IngestError(StatusCode::SERVICE_UNAVAILABLE, "temporarily unavailable, retry later".into()))
        }
    }
}

/// Event attachments: `multipart/form-data` with an `event_id` field (the error event's UUID)
/// and one or more file parts (logs, config, small files).
async fn attachments(
    State(state): State<AppState>,
    Query(q): Query<KeyQuery>,
    req: axum::extract::Request,
) -> Result<Response, IngestError> {
    use axum::extract::FromRequest;
    let headers = req.headers().clone();
    let project = authenticate(&state, &headers, &q).await?;
    let _slot = crate::readonly::Pending::try_acquire(1).ok_or_else(read_only_error)?;
    let max = crate::attachments::max_file_bytes();
    let bad = |m: String| IngestError(StatusCode::BAD_REQUEST, m);
    let mut mp = axum::extract::Multipart::from_request(req, &state)
        .await
        .map_err(|e| bad(format!("send multipart/form-data with an `event_id` field and file parts: {e}")))?;
    let mut event_id = None;
    let mut uploads = Vec::new();
    while let Some(mut field) = mp.next_field().await.map_err(|e| bad(format!("bad multipart body: {e}")))? {
        let name = field.name().unwrap_or("").to_string();
        if field.file_name().is_none() && name == "event_id" {
            let text = field.text().await.map_err(|e| bad(e.to_string()))?;
            event_id = Some(crate::attachments::valid_event_id(&text).ok_or_else(|| bad("`event_id` must be the error event's UUID".into()))?);
            continue;
        }
        if field.file_name().is_none() && name != "file" && name != "attachment" {
            continue; // other text fields are ignored
        }
        let file_name = field.file_name().map(String::from).unwrap_or_else(|| name.clone());
        let content_type = field.content_type().unwrap_or("").to_string();
        let mut bytes = Vec::new();
        while let Some(chunk) = field.chunk().await.map_err(|e| bad(format!("upload interrupted: {e}")))? {
            bytes.extend_from_slice(&chunk);
            if bytes.len() > max {
                return Err(IngestError(StatusCode::PAYLOAD_TOO_LARGE, format!("attachment `{file_name}` is larger than {} MB", max / (1024 * 1024))));
            }
        }
        uploads.push(crate::attachments::Upload { name: file_name, content_type, bytes });
    }
    let event_id = event_id.ok_or_else(|| bad("missing `event_id` field (the error event's UUID)".into()))?;
    let stored = crate::attachments::store(&state, &project, &event_id, "attachment", uploads, &Value::Null).await.map_err(feedback_error)?;
    Ok((StatusCode::ACCEPTED, Json(json!({"event_id": event_id, "attachments": stored}))).into_response())
}

/// Native crash minidumps, in the Breakpad/Crashpad upload form: the dump in the
/// `upload_file_minidump` part (or any file part starting with `MDMP`), annotations as text
/// fields, other files as attachments. The key may be `?key=` since crash reporters are
/// configured with a URL. Answers `200` with the event id as plain text, as Crashpad expects.
async fn minidump(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<KeyQuery>,
    req: axum::extract::Request,
) -> Result<Response, IngestError> {
    use axum::extract::FromRequest;
    let headers = req.headers().clone();
    let project = authenticate(&state, &headers, &q).await?;
    let _slot = crate::readonly::Pending::try_acquire(1).ok_or_else(read_only_error)?;
    let now = now_ms();
    if !crate::ratelimit::INGEST.take_n(&project.id, 1, state.config.ingest_per_project_minute, now) {
        return Err(IngestError(StatusCode::TOO_MANY_REQUESTS, "this project is over its ingest rate limit, retry with backoff".into()));
    }
    let bad = |m: String| IngestError(StatusCode::BAD_REQUEST, m);
    let mut mp = axum::extract::Multipart::from_request(req, &state)
        .await
        .map_err(|e| bad(format!("send multipart/form-data with the dump in an `upload_file_minidump` part: {e}")))?;
    let mut fields = BTreeMap::new();
    let mut dump: Option<crate::attachments::Upload> = None;
    let mut extra = Vec::new();
    while let Some(mut field) = mp.next_field().await.map_err(|e| bad(format!("bad multipart body: {e}")))? {
        let name = field.name().unwrap_or("").to_string();
        if field.file_name().is_none() && name != "upload_file_minidump" {
            if fields.len() < 100 {
                let text = field.text().await.map_err(|e| bad(e.to_string()))?;
                fields.insert(truncate(&name, 128), truncate(&text, 4096));
            }
            continue;
        }
        let file_name = field.file_name().map(String::from).unwrap_or_else(|| name.clone());
        let content_type = field.content_type().unwrap_or("").to_string();
        let limit = if name == "upload_file_minidump" { crate::minidumps::max_bytes() } else { crate::attachments::max_file_bytes() };
        let mut bytes = Vec::new();
        while let Some(chunk) = field.chunk().await.map_err(|e| bad(format!("upload interrupted: {e}")))? {
            bytes.extend_from_slice(&chunk);
            if bytes.len() > limit {
                return Err(IngestError(StatusCode::PAYLOAD_TOO_LARGE, format!("`{file_name}` is larger than {} MB", limit / (1024 * 1024))));
            }
        }
        let upload = crate::attachments::Upload { name: file_name, content_type, bytes };
        if dump.is_none() && (name == "upload_file_minidump" || crate::minidumps::is_minidump(&upload.bytes)) {
            if !crate::minidumps::is_minidump(&upload.bytes) {
                return Err(bad("`upload_file_minidump` is not a minidump (no MDMP header)".into()));
            }
            dump = Some(upload);
        } else {
            extra.push(upload);
        }
    }
    let mut dump = dump.ok_or_else(|| bad("missing minidump: send it in an `upload_file_minidump` file part".into()))?;
    if dump.name.is_empty() || dump.name == "upload_file_minidump" {
        dump.name = "minidump.dmp".into();
    }
    let event_id = fields.get("event_id").and_then(|e| crate::attachments::valid_event_id(e)).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let ctx = build_ctx(&state, &headers, peer, sdk_from_headers(&headers));
    let meta = crate::minidumps::meta_from_fields(&fields, &ctx.sdk, &ctx.country, &ctx.user_agent);
    crate::attachments::store(&state, &project, &event_id, "minidump", vec![dump], &meta).await.map_err(feedback_error)?;
    if !extra.is_empty() {
        if let Err(e) = crate::attachments::store(&state, &project, &event_id, "attachment", extra, &Value::Null).await {
            tracing::warn!("minidump extra attachments dropped: {}", e.message());
        }
    }
    Ok((StatusCode::OK, [(axum::http::header::CONTENT_TYPE, "text/plain; charset=utf-8")], event_id).into_response())
}

fn build_ctx(state: &AppState, headers: &HeaderMap, peer: SocketAddr, sdk: SdkInfo) -> RequestCtx {
    let ip = client_ip(headers, peer, &state.config.trusted_proxies);
    RequestCtx {
        automation: headers.get("x-vaka-automation").and_then(|v| v.to_str().ok()).map(automation_value).unwrap_or_default(),
        country: country(state, headers, ip),
        ip,
        user_agent: headers
            .get("user-agent")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string(),
        sdk,
    }
}

async fn accept(
    state: &AppState,
    project: &ProjectInfo,
    ctx: &RequestCtx,
    items: Vec<Value>,
    forced_type: Option<&str>,
) -> Result<Response, IngestError> {
    if items.len() > MAX_ITEMS_PER_REQUEST {
        return Err(IngestError(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("too many items ({}), the limit is {MAX_ITEMS_PER_REQUEST} per request", items.len()),
        ));
    }
    let (accepted, rejected) = accept_items(state, project, ctx, items, forced_type).await?;
    let status = if accepted == 0 && !rejected.is_empty() { StatusCode::BAD_REQUEST } else { StatusCode::ACCEPTED };
    Ok((status, Json(json!({"accepted": accepted, "rejected": rejected}))).into_response())
}

async fn accept_items(
    state: &AppState,
    project: &ProjectInfo,
    ctx: &RequestCtx,
    items: Vec<Value>,
    forced_type: Option<&str>,
) -> Result<(usize, Vec<Rejected>), IngestError> {
    // Per-project and per-address quotas: ingest keys are public, so without them one key could
    // fill the shared queue for every project.
    let now = now_ms();
    let n = items.len() as u32;
    let type_of = |v: &Value| v.get("type").and_then(|t| t.as_str()).or(forced_type).unwrap_or("unknown").to_string();
    let record_all = |outcome: &'static str| {
        for v in &items {
            crate::ingest_controls::record(&project.id, &type_of(v), outcome, "", 1);
        }
    };
    if let Some(ip) = ctx.ip {
        let key = format!("{}|{}", project.id, crate::ratelimit::ip_key(ip));
        if !crate::ratelimit::INGEST.take_n(&key, n, state.config.ingest_per_ip_minute, now) {
            record_all("rate_limited");
            return Err(IngestError(
                StatusCode::TOO_MANY_REQUESTS,
                "too many items from this address for this project, retry with backoff".into(),
            ));
        }
    }
    if !crate::ratelimit::INGEST.take_n(&project.id, n, state.config.ingest_per_project_minute, now)
    {
        record_all("rate_limited");
        return Err(IngestError(
            StatusCode::TOO_MANY_REQUESTS,
            "this project is over its ingest rate limit, retry with backoff".into(),
        ));
    }
    // Refuse the whole batch up front when the queue is nearly full, so SDKs can retry it
    // without creating duplicates of items that were already enqueued.
    if state.work_tx.capacity() < items.len() {
        return Err(IngestError(StatusCode::TOO_MANY_REQUESTS, "ingest queue is full, retry with backoff".into()));
    }
    // Error and feedback items write metadata (issues, releases, feedback rows). Reserve a
    // slot for each before accepting anything, so read-only mode refuses the whole batch
    // (and the SDK retries it later) instead of half of it.
    let meta_items = items
        .iter()
        .filter(|v| {
            let t = v.get("type").and_then(|t| t.as_str()).or(forced_type);
            matches!(t, Some("error" | "feedback"))
        })
        .count() as i64;
    let mut slots = crate::readonly::Pending::try_acquire(meta_items).ok_or_else(read_only_error)?;
    let mut accepted = 0usize;
    let mut rejected = Vec::new();
    let salt = current_salt(state).await;
    let controls = crate::ingest_controls::for_project(state, &project.id).await;
    let mut types: Vec<String> = Vec::new();
    for (index, mut raw) in items.into_iter().enumerate() {
        if let (Some(t), Value::Object(o)) = (forced_type, &mut raw) {
            o.entry("type").or_insert_with(|| Value::String(t.to_string()));
        }
        let item_type = type_of(&raw);
        types.push(item_type.clone());
        if item_type != "feedback" {
            let outcome = crate::ingest_controls::decide(state, project, &controls, &item_type, &raw, ctx);
            if outcome != crate::ingest_controls::Outcome::Keep {
                // Dropped on purpose: report it as accepted so SDKs don't retry it.
                crate::ingest_controls::record_outcome(&project.id, &item_type, outcome);
                accepted += 1;
                continue;
            }
        }
        if raw.get("type").and_then(|t| t.as_str()) == Some("feedback") {
            match serde_json::from_value::<crate::feedback::FeedbackItem>(raw) {
                Ok(item) => match crate::feedback::ingest(state, project, ctx, item, vec![]).await {
                    Ok(_) => {
                        crate::ingest_controls::record(&project.id, "feedback", "accepted", "", 1);
                        accepted += 1
                    }
                    Err(r @ crate::feedback::Reject::Unavailable(_)) => return Err(feedback_error(r)),
                    Err(r) => rejected.push(Rejected { index, error: r.message().to_string() }),
                },
                Err(e) => rejected.push(Rejected { index, error: format!("invalid feedback item: {e}") }),
            }
            continue;
        }
        if raw.get("type").and_then(|t| t.as_str()).is_some_and(crate::people::is_people_type) {
            let work = match crate::people::parse_item(project, ctx, &salt, raw) {
                Ok(crate::people::Parsed::Ops(rows)) => Work::Profile(rows),
                Ok(crate::people::Parsed::Identity(row)) => Work::Identity(row),
                Err(error) => {
                    rejected.push(Rejected { index, error });
                    continue;
                }
            };
            enqueue(state, work).await?;
            accepted += 1;
            continue;
        }
        if raw.get("type").and_then(|t| t.as_str()) == Some("profile") {
            match crate::profiling::accept(project, raw) {
                Ok(()) => accepted += 1,
                Err(error) => rejected.push(Rejected { index, error }),
            }
            continue;
        }
        if raw.get("type").and_then(|t| t.as_str()) == Some("metric") {
            // Aggregated in memory and written by the metrics flusher, not the work queue.
            match crate::metrics::accept(project, raw) {
                Ok(()) => accepted += 1,
                Err(error) => rejected.push(Rejected { index, error }),
            }
            continue;
        }
        let item: Item = match serde_json::from_value(raw) {
            Ok(i) => i,
            Err(e) => {
                rejected.push(Rejected {
                    index,
                    error: format!("invalid item: {e} (each item needs \"type\": \"error\" | \"session\" | \"event\" | \"span\" | \"metric\" | \"feedback\" | \"profile\" | \"user\" | \"group\" | \"identify\")"),
                });
                continue;
            }
        };
        let is_error = matches!(item, Item::Error(_));
        let work = match item {
            Item::Error(e) => {
                if e.exceptions.is_empty() && e.exception.is_none() && e.message.as_deref().unwrap_or("").is_empty() {
                    rejected.push(Rejected { index, error: "error items need `exceptions`, `exception` or `message`".into() });
                    continue;
                }
                Work::Error {
                    project: project.clone(),
                    item: e,
                    country: ctx.country.clone(),
                    user_agent: ctx.user_agent.clone(),
                    sdk: ctx.sdk.clone(),
                    received_at: now_ms(),
                }
            }
            Item::Session(s) => {
                if s.session_id.is_empty() {
                    rejected.push(Rejected { index, error: "session items need a non-empty `session_id`".into() });
                    continue;
                }
                Work::Session(session_row(project, &s, &salt, ctx))
            }
            Item::Event(e) => {
                if e.name.trim().is_empty() {
                    rejected.push(Rejected { index, error: "event items need a non-empty `name`".into() });
                    continue;
                }
                let row = event_row(project, &e, &salt, ctx);
                // An identified event links its visitor to the user (identity merge).
                if let Some(link) = crate::people::implicit_identity(project, &row.visitor_id, &row.user_id, &row.timestamp) {
                    let _ = state.work_tx.try_send(Work::Identity(link));
                }
                Work::Event(Box::new(row))
            }
            Item::Span(sp) => match crate::perf::span_row(project, &sp, now_ms()) {
                Ok(row) => Work::Span(Box::new(row)),
                Err(error) => {
                    rejected.push(Rejected { index, error });
                    continue;
                }
            },
        };
        enqueue(state, work).await?;
        if is_error {
            // The processor releases this slot once the error event is stored.
            slots.transfer_one();
        }
        crate::ingest_controls::record(&project.id, &item_type, "accepted", "", 1);
        accepted += 1;
    }
    for r in &rejected {
        crate::ingest_controls::record(&project.id, types.get(r.index).map(String::as_str).unwrap_or("unknown"), "invalid", "", 1);
    }
    Ok((accepted, rejected))
}

async fn enqueue(state: &AppState, work: Work) -> Result<(), IngestError> {
    if let Err(tokio::sync::mpsc::error::TrySendError::Full(work)) = state.work_tx.try_send(work) {
        // Lost a race for the last slots: wait briefly rather than failing half a batch.
        if tokio::time::timeout(std::time::Duration::from_secs(5), state.work_tx.send(work)).await.map(|r| r.is_err()).unwrap_or(true) {
            return Err(IngestError(StatusCode::SERVICE_UNAVAILABLE, "ingest queue is full, retry with backoff".into()));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// OTLP/HTTP
// ---------------------------------------------------------------------------

fn otlp_reply(signal: crate::otel::Signal, proto: bool, rejected: i64, message: &str) -> Response {
    let (body, ct) = crate::otel::response(signal, proto, rejected, message);
    (StatusCode::OK, [(axum::http::header::CONTENT_TYPE, ct)], body).into_response()
}

fn otlp_decode(signal: crate::otel::Signal, headers: &HeaderMap, body: &Bytes) -> Result<(Value, bool), IngestError> {
    let ct = headers.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("");
    crate::otel::decode(signal, ct, body).map_err(|e| {
        if e.starts_with("unsupported content type") {
            IngestError(StatusCode::UNSUPPORTED_MEDIA_TYPE, e)
        } else {
            IngestError(StatusCode::BAD_REQUEST, e)
        }
    })
}

fn otlp_ctx(state: &AppState, headers: &HeaderMap, peer: SocketAddr) -> RequestCtx {
    let ua = headers.get("user-agent").and_then(|v| v.to_str().ok()).unwrap_or("otlp");
    let (name, version) = ua.split(' ').next().unwrap_or("otlp").split_once('/').unwrap_or((ua, ""));
    build_ctx(state, headers, peer, SdkInfo { name: truncate(name, 64), version: truncate(version, 32) })
}

/// Enqueue converted items in chunks (OTLP batches can be larger than our per-request limit).
async fn accept_chunks(state: &AppState, project: &ProjectInfo, ctx: &RequestCtx, items: Vec<Value>) -> Result<(usize, Vec<String>), IngestError> {
    let mut accepted = 0;
    let mut errors = Vec::new();
    let mut items = items;
    while !items.is_empty() {
        let rest = items.split_off(items.len().min(MAX_ITEMS_PER_REQUEST));
        let (a, r) = accept_items(state, project, ctx, std::mem::replace(&mut items, rest), None).await?;
        accepted += a;
        errors.extend(r.into_iter().map(|r| r.error));
    }
    Ok((accepted, errors))
}

async fn otlp_traces(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<KeyQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, IngestError> {
    use crate::otel::Signal;
    let project = authenticate(&state, &headers, &q).await?;
    let (req, proto) = otlp_decode(Signal::Traces, &headers, &body)?;
    let items = crate::otel::trace_items(&req);
    let ctx = otlp_ctx(&state, &headers, peer);
    let (_, errors) = accept_chunks(&state, &project, &ctx, items).await?;
    Ok(otlp_reply(Signal::Traces, proto, errors.len() as i64, errors.first().map(String::as_str).unwrap_or("")))
}

async fn otlp_logs(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<KeyQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, IngestError> {
    use crate::otel::Signal;
    let project = authenticate(&state, &headers, &q).await?;
    let (req, proto) = otlp_decode(Signal::Logs, &headers, &body)?;
    let (rows, error_items) = crate::otel::log_rows(&project, &req, now_ms());
    if let Err(e) = state.ch.insert("logs", &rows).await {
        tracing::warn!("insert logs: {e:#}");
        return Err(IngestError(StatusCode::SERVICE_UNAVAILABLE, "could not store logs, retry later".into()));
    }
    let ctx = otlp_ctx(&state, &headers, peer);
    let (_, errors) = accept_chunks(&state, &project, &ctx, error_items).await?;
    Ok(otlp_reply(Signal::Logs, proto, 0, errors.first().map(String::as_str).unwrap_or("")))
}

/// OTLP metrics become custom metrics (see `metrics_otlp.rs`); summaries are reported as rejected.
async fn otlp_metrics(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<KeyQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, IngestError> {
    use crate::otel::Signal;
    let project = authenticate(&state, &headers, &q).await?;
    let (req, proto) = otlp_decode(Signal::Metrics, &headers, &body)?;
    let (items, skipped) = crate::metrics_otlp::metric_items(&project.id, &req, now_ms());
    let ctx = otlp_ctx(&state, &headers, peer);
    let (_, errors) = accept_chunks(&state, &project, &ctx, items).await?;
    let rejected = errors.len() + skipped;
    let msg = errors.first().cloned().unwrap_or_else(|| if skipped > 0 { "summary data points are not supported".into() } else { String::new() });
    Ok(otlp_reply(Signal::Metrics, proto, rejected as i64, &msg))
}

pub async fn current_salt(state: &AppState) -> String {
    let today = crate::util::iso_time(now_ms())[..10].to_string();
    {
        let s = state.salt.read().await;
        if s.0 == today {
            return s.1.clone();
        }
    }
    if crate::readonly::requested() {
        // Read-only maintenance: use today's salt if it exists, but never create one. The
        // stand-in keeps the old day, so the real salt is loaded once writes are back.
        use crate::db::RowExt;
        if let Ok(Some(r)) = sqlx::query("SELECT salt FROM daily_salts WHERE day = $1").bind(&today).fetch_optional(&state.db).await {
            let salt = r.s("salt");
            *state.salt.write().await = (today, salt.clone());
            return salt;
        }
        let mut w = state.salt.write().await;
        if w.1.is_empty() {
            w.1 = crate::util::random_token(32);
        }
        return w.1.clone();
    }
    let salt = match crate::maintenance::salt_for_day(state, &today).await {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("could not load daily salt: {e:#}");
            return state.salt.read().await.1.clone();
        }
    };
    *state.salt.write().await = (today, salt.clone());
    salt
}

/// Hash a mobile/app install id so it is never stored raw (stable, so users can be counted).
pub fn hash_install_id(project_id: &str, anon_id: &str) -> String {
    sha256_hex(&format!("install|{project_id}|{anon_id}"))[..16].to_string()
}

/// Anonymous, non-reversible visitor id that changes every day (Plausible-style).
pub fn visitor_id(salt: &str, project_id: &str, ctx: &RequestCtx, anon_id: Option<&str>) -> String {
    let input = match anon_id.filter(|a| !a.is_empty()) {
        // Mobile apps send a random install id; hash it so it is never stored raw.
        Some(a) => return hash_install_id(project_id, a),
        None => format!(
            "{salt}|{project_id}|{}|{}",
            ctx.ip.map(|i| i.to_string()).unwrap_or_default(),
            ctx.user_agent
        ),
    };
    sha256_hex(&input)[..16].to_string()
}

pub(crate) struct Ua {
    pub(crate) browser: String,
    pub(crate) browser_version: String,
    pub(crate) os_name: String,
    pub(crate) os_version: String,
    pub(crate) device_type: String,
    pub(crate) bot: bool,
}

pub(crate) fn parse_ua(ua: &str) -> Ua {
    let parser = woothee::parser::Parser::new();
    match parser.parse(ua) {
        Some(r) => Ua {
            browser: if r.name == "UNKNOWN" { String::new() } else { r.name.to_string() },
            browser_version: r.version.split('.').next().unwrap_or("").to_string(),
            os_name: if r.os == "UNKNOWN" { String::new() } else { r.os.to_string() },
            os_version: if r.os_version == "UNKNOWN" { String::new() } else { r.os_version.to_string() },
            device_type: match r.category {
                "pc" => "desktop",
                "smartphone" | "mobilephone" => "mobile",
                "appliance" => "other",
                _ => "",
            }
            .to_string(),
            bot: r.category == "crawler",
        },
        None => Ua {
            browser: String::new(),
            browser_version: String::new(),
            os_name: String::new(),
            os_version: String::new(),
            device_type: String::new(),
            bot: ua.to_lowercase().contains("bot"),
        },
    }
}

fn session_row(project: &ProjectInfo, s: &SessionItem, salt: &str, ctx: &RequestCtx) -> SessionRow {
    let now = now_ms();
    let ts = s.timestamp.as_ref().and_then(parse_timestamp).unwrap_or(now);
    let started = s.started.as_ref().and_then(parse_timestamp).unwrap_or(ts);
    SessionRow {
        session_id: truncate(&s.session_id, 128),
        project_id: project.id.clone(),
        distinct_id: s
            .user_id
            .clone()
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| visitor_id(salt, &project.id, ctx, s.anon_id.as_deref())),
        user_id: s.user_id.clone().unwrap_or_default(),
        release: s.release.clone().unwrap_or_default(),
        environment: s.environment.clone().unwrap_or_else(|| "production".into()),
        platform: s.platform.clone().unwrap_or_else(|| project.platform.clone()),
        status: match s.status.as_deref().unwrap_or("ok") {
            "exited" => "exited",
            "crashed" => "crashed",
            "errored" => "errored",
            "abnormal" => "abnormal",
            _ => "ok",
        }
        .to_string(),
        started: ch_time(started),
        timestamp: ch_time(ts.max(started)),
        duration_ms: s.duration_ms.unwrap_or_else(|| (ts - started).max(0) as u64),
        error_count: s.errors.unwrap_or(0),
        flags: crate::models::flag_map(&s.flags),
        retention_days: project.retention_days as u16,
    }
}

fn event_row(project: &ProjectInfo, e: &EventItem, salt: &str, ctx: &RequestCtx) -> EventRow {
    // Bots were already dropped by the inbound filters (ingest_controls::filter_reason).
    let ua = parse_ua(&ctx.user_agent);
    let ts = e.timestamp.as_ref().and_then(parse_timestamp).unwrap_or_else(now_ms);
    let (hostname, path, query) = match e.url.as_deref().and_then(|u| url::Url::parse(u).ok()) {
        Some(u) => (
            u.host_str().unwrap_or("").to_string(),
            u.path().to_string(),
            u.query_pairs().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>(),
        ),
        None => (String::new(), e.screen.clone().unwrap_or_default(), BTreeMap::new()),
    };
    let mut referrer_host = e
        .referrer
        .as_deref()
        .and_then(|r| url::Url::parse(r).ok())
        .and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_string()))
        .unwrap_or_default();
    if !hostname.is_empty() && referrer_host == hostname.trim_start_matches("www.") {
        referrer_host.clear(); // internal navigation, not a referral
    }
    let device = e.device.clone().unwrap_or_default();
    let ty = match e.name.as_str() {
        "pageview" => "pageview",
        "$engagement" => "engagement",
        "screen_view" => "screen_view",
        n if crate::autocapture::is_autocapture(n) => "autocapture",
        _ => "custom",
    };
    let q = |k: &str| query.get(k).cloned().unwrap_or_default();
    let mut props: BTreeMap<String, String> = e
        .props
        .iter()
        .take(64)
        .map(|(k, v)| (truncate(k, 128), truncate(&value_to_string(v), 1024)))
        .collect();
    if let Some(screen) = &e.screen {
        props.entry("screen".into()).or_insert_with(|| screen.clone());
    }
    let mut row = EventRow {
        event_id: e.event_id.clone().filter(|i| uuid::Uuid::parse_str(i).is_ok()).unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        project_id: project.id.clone(),
        timestamp: ch_time(ts),
        r#type: ty.into(),
        name: truncate(&e.name, 200),
        url: truncate(e.url.as_deref().unwrap_or(""), 2048),
        hostname,
        path: truncate(&path, 1024),
        referrer: truncate(e.referrer.as_deref().unwrap_or(""), 2048),
        referrer_host,
        utm_source: q("utm_source"),
        utm_medium: q("utm_medium"),
        utm_campaign: q("utm_campaign"),
        utm_term: q("utm_term"),
        utm_content: q("utm_content"),
        country: ctx.country.clone(),
        device_type: if ua.device_type.is_empty() && device.model.is_some() { "mobile".into() } else { ua.device_type },
        browser: ua.browser,
        browser_version: ua.browser_version,
        os_name: device.os_name.clone().unwrap_or(ua.os_name),
        os_version: device.os_version.clone().unwrap_or(ua.os_version),
        device_model: device.model.clone().unwrap_or_default(),
        app_version: device.app_version.clone().unwrap_or_default(),
        release: e.release.clone().unwrap_or_default(),
        environment: e.environment.clone().unwrap_or_else(|| "production".into()),
        platform: e.platform.clone().unwrap_or_else(|| project.platform.clone()),
        visitor_id: visitor_id(salt, &project.id, ctx, e.anon_id.as_deref()),
        user_id: e.user_id.clone().unwrap_or_default(),
        session_id: e.session_id.clone().unwrap_or_default(),
        props,
        flags: crate::models::flag_map(&e.flags),
        groups: crate::people::group_map(&e.groups),
        retention_days: project.retention_days as u16,
    };
    if row.event_id.is_empty() {
        row.event_id = new_id();
    }
    row
}

#[cfg(test)]
mod client_ip_tests {
    use super::client_ip;
    use crate::config::{parse_trusted_proxies, DEFAULT_TRUSTED_PROXIES};
    use axum::http::HeaderMap;
    use std::net::{IpAddr, SocketAddr};

    fn ip(headers: &[(&'static str, &str)], peer: &str, trusted: &str) -> IpAddr {
        let mut h = HeaderMap::new();
        for (k, v) in headers {
            h.insert(*k, v.parse().unwrap());
        }
        let peer = SocketAddr::new(peer.parse().unwrap(), 443);
        client_ip(&h, peer, &parse_trusted_proxies(trusted)).unwrap()
    }

    #[test]
    fn forwarding_headers_need_a_trusted_peer() {
        let d = DEFAULT_TRUSTED_PROXIES;
        // A public caller can't choose its own address.
        assert_eq!(ip(&[("x-forwarded-for", "1.2.3.4")], "203.0.113.9", d).to_string(), "203.0.113.9");
        assert_eq!(ip(&[("x-real-ip", "1.2.3.4")], "203.0.113.9", d).to_string(), "203.0.113.9");
        // A proxy on the private network is believed; the rightmost untrusted hop wins.
        assert_eq!(ip(&[("x-forwarded-for", "6.6.6.6, 1.2.3.4, 10.0.0.2")], "10.0.0.1", d).to_string(), "1.2.3.4");
        assert_eq!(ip(&[("x-forwarded-for", "1.2.3.4")], "127.0.0.1", d).to_string(), "1.2.3.4");
        assert_eq!(ip(&[("x-real-ip", "1.2.3.4")], "fdaa::1", d).to_string(), "1.2.3.4");
        // A backend added by address may forward its users' addresses.
        assert_eq!(ip(&[("x-forwarded-for", "1.2.3.4")], "203.0.113.9", "203.0.113.0/24").to_string(), "1.2.3.4");
        // none trusts nobody, even loopback.
        assert_eq!(ip(&[("x-forwarded-for", "1.2.3.4")], "127.0.0.1", "none").to_string(), "127.0.0.1");
        assert_eq!(ip(&[], "10.0.0.1", d).to_string(), "10.0.0.1");
    }

    #[test]
    fn cidr_parsing() {
        assert_eq!(parse_trusted_proxies("10.0.0.0/8, 2001:db8::/32, 1.2.3.4, bogus, 1.2.3.4/33").len(), 3);
        let c = crate::config::Cidr::parse("192.168.0.0/16").unwrap();
        assert!(c.contains("192.168.4.5".parse().unwrap()));
        assert!(c.contains("::ffff:192.168.4.5".parse().unwrap()));
        assert!(!c.contains("192.169.0.1".parse().unwrap()));
    }
}
