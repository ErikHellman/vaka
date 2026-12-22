#![recursion_limit = "512"]
mod admin;
mod agents;
mod alerts;
mod annotations;
mod anomalies;
mod api;
mod auth;
mod autocapture;
mod bots;
mod ch;
mod channels;
mod cohort_sync;
mod cohorts;
mod config;
mod cron;
mod db;
mod docs;
mod email;
mod attachments;
mod exports;
mod minidumps;
mod feedback;
mod fixctx;
mod geoip;
mod flags;
mod github;
mod grouping;
mod grouping_rules;
mod ingest_controls;
mod ingest;
mod insights;
mod live;
mod lookups;
mod maintenance;
mod mcp;
mod metric_alerts;
mod metrics;
mod metrics_otlp;
mod migrate_db;
mod models;
mod netguard;
mod monitors;
mod probes;
mod openapi;
mod otel;
mod otp;
mod ownership;
mod people;
mod perf;
mod perfissues;
mod processor;
mod profiling;
mod product;
mod project_delete;
mod projects;
mod query;
mod ratelimit;
mod readonly;
mod replay;
mod s3;
mod spaninsights;
mod scrub;
mod secretbox;
mod sms;
mod state;
mod storage;
mod symbolicate;
mod timeline;
mod timeseries;
mod tracking_plan;
mod util;
mod websessions;

use axum::http::{HeaderValue, Method};
use axum::routing::get;
use axum::{Json, Router};
use std::net::SocketAddr;
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};
use tower_http::decompression::RequestDecompressionLayer;
use tower_http::trace::TraceLayer;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("VAKA_LOG")
                .unwrap_or_else(|_| "info,tower_http=warn,sqlx=warn".into()),
        )
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("migrate-db") => return migrate_db::run_cli(&args[1..]).await,
        Some("-h" | "--help" | "help") => {
            println!("vaka-server            run the server (configured with VAKA_* environment variables)\n{}", migrate_db::USAGE);
            return Ok(());
        }
        Some(other) => anyhow::bail!("unknown command `{other}`\n{}", migrate_db::USAGE),
        None => {}
    }
    let config = config::Config::from_env()?;
    std::fs::create_dir_all(config.artifact_dir())?;

    let db = db::connect(&config.db_url).await?;
    let ch = ch::ClickHouse::new(
        &config.clickhouse_url,
        &config.clickhouse_user,
        &config.clickhouse_password,
        &config.clickhouse_database,
    );
    // ClickHouse may still be starting (docker-compose); retry for a while.
    let mut attempt = 0;
    loop {
        match ch.migrate().await {
            Ok(()) => break,
            Err(e) if attempt < 30 => {
                attempt += 1;
                tracing::warn!("waiting for ClickHouse ({e:#})");
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
            Err(e) => return Err(e),
        }
    }

    let geoip = geoip::GeoIp::load(&config);

    let (work_tx, work_rx) = tokio::sync::mpsc::channel(100_000);
    let state: state::AppState = Arc::new(state::AppStateInner {
        config: config.clone(),
        db,
        ch,
        work_tx,
        key_cache: Default::default(),
        geoip,
        symbols: Default::default(),
        http: reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()?,
        alert_http: netguard::alert_client(config.allow_private_alert_targets)?,
        s3: s3::S3Config::from_env().map(s3::S3::new).transpose()?,
        salt: Default::default(),
        live: live::channel(),
    });
    auth::bootstrap_admin(&state).await?;
    if let Err(e) = secretbox::seal_existing(&state.db).await {
        tracing::warn!("could not encrypt stored alert secrets: {e:#}");
    }
    if matches!(
        std::env::var("VAKA_READ_ONLY")
            .map(|v| v.trim().to_lowercase())
            .as_deref(),
        Ok("1" | "true" | "yes" | "on")
    ) {
        readonly::enable(&state.db, std::time::Duration::ZERO).await?;
        tracing::warn!("VAKA_READ_ONLY is set: metadata writes are refused");
    }
    processor::spawn(state.clone(), work_rx);
    profiling::spawn(state.clone());
    metrics::spawn(state.clone());
    maintenance::spawn(state.clone());
    alerts::spawn_spike_detector(state.clone());
    ingest_controls::spawn_flusher(state.clone());
    bots::warm_up();
    alerts::spawn_digest_scheduler(state.clone());
    alerts::spawn_delivery_worker(state.clone());
    monitors::spawn_scheduler(state.clone());
    perfissues::spawn(state.clone());
    feedback::spawn_worker(state.clone());
    attachments::spawn_worker(state.clone());
    s3::spawn_startup_sync(state.clone());
    geoip::spawn_updater(state.clone());
    exports::spawn_worker(state.clone());
    cohort_sync::spawn_worker(state.clone());
    agents::spawn_settings_loader(state.clone());

    let ingest_cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::POST, Method::GET, Method::OPTIONS])
        .allow_headers(Any)
        .max_age(std::time::Duration::from_secs(86400));

    let app = Router::new()
        .merge(
            ingest::router()
                .layer(ingest_cors)
                .layer(RequestDecompressionLayer::new())
                .layer(tower_http::limit::RequestBodyLimitLayer::new(20 * 1024 * 1024)),
        )
        .merge(api_router(&config)?)
        .merge(mcp::router())
        .merge(docs::router())
        .merge(admin::router())
        .route("/health", get(health))
        .layer(TraceLayer::new_for_http())
        .layer(tower_http::set_header::SetResponseHeaderLayer::if_not_present(
            axum::http::header::HeaderName::from_static("x-content-type-options"),
            HeaderValue::from_static("nosniff"),
        ))
        // The admin UI and docs use no scripts and no third-party resources; lock that in.
        .layer(tower_http::set_header::SetResponseHeaderLayer::if_not_present(
            axum::http::header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(
                "default-src 'self'; script-src 'none'; style-src 'self' 'unsafe-inline'; img-src 'self' data: https:; frame-ancestors 'none'; form-action 'self'; base-uri 'none'; object-src 'none'",
            ),
        ))
        .layer(tower_http::set_header::SetResponseHeaderLayer::if_not_present(
            axum::http::header::X_FRAME_OPTIONS,
            HeaderValue::from_static("DENY"),
        ))
        .layer(tower_http::set_header::SetResponseHeaderLayer::if_not_present(
            axum::http::header::REFERRER_POLICY,
            HeaderValue::from_static("same-origin"),
        ))
        .layer(tower_http::set_header::SetResponseHeaderLayer::if_not_present(
            axum::http::header::STRICT_TRANSPORT_SECURITY,
            if config.public_url.starts_with("https://") {
                Some(HeaderValue::from_static("max-age=31536000"))
            } else {
                None
            },
        ))
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind(&config.listen).await?;
    tracing::info!(
        "Vaka listening on {} (public URL {})",
        config.listen,
        config.public_url
    );
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    // Metrics are aggregated in memory: write what is buffered before exiting.
    metrics::flush(&state).await;
    Ok(())
}

/// The REST API, with CORS for the origins in `VAKA_API_CORS_ORIGINS` (bearer tokens only, no cookies).
fn api_router(config: &config::Config) -> anyhow::Result<Router<state::AppState>> {
    if config.api_cors_origins.is_empty() {
        return Ok(api::router());
    }
    let origin = if config.api_cors_origins.iter().any(|o| o == "*") {
        tower_http::cors::AllowOrigin::any()
    } else {
        let list = config
            .api_cors_origins
            .iter()
            .map(|o| HeaderValue::from_str(o).map_err(|_| anyhow::anyhow!("invalid origin in VAKA_API_CORS_ORIGINS: {o}")))
            .collect::<anyhow::Result<Vec<_>>>()?;
        tower_http::cors::AllowOrigin::list(list)
    };
    let cors = CorsLayer::new()
        .allow_origin(origin)
        .allow_methods([Method::GET, Method::POST, Method::PATCH, Method::PUT, Method::DELETE, Method::OPTIONS])
        .allow_headers([axum::http::header::AUTHORIZATION, axum::http::header::CONTENT_TYPE, axum::http::header::ACCEPT, axum::http::header::CACHE_CONTROL])
        .max_age(std::time::Duration::from_secs(3600));
    Ok(api::router().layer(cors))
}

async fn health(
    axum::extract::State(s): axum::extract::State<state::AppState>,
) -> (axum::http::StatusCode, Json<serde_json::Value>) {
    let db_ok = sqlx::query("SELECT 1").execute(&s.db).await.is_ok();
    let ch_ok = s.ch.ping().await;
    let status = if db_ok && ch_ok {
        axum::http::StatusCode::OK
    } else {
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(
            serde_json::json!({"ok": db_ok && ch_ok, "db": db_ok, "clickhouse": ch_ok, "read_only": readonly::requested(), "version": env!("CARGO_PKG_VERSION")}),
        ),
    )
}
