use crate::{ch::ClickHouse, config::Config, db::Pool, processor::Work};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{mpsc, RwLock};

#[derive(Clone, Debug, Default)]
pub struct ProjectInfo {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub platform: String,
    pub retention_days: i64,
    pub scrub_enabled: bool,
    pub scrub_fields: String,
    pub replay_enabled: bool,
    pub replay_retention_days: i64,
}

pub struct AppStateInner {
    pub config: Config,
    pub db: Pool,
    pub ch: ClickHouse,
    pub work_tx: mpsc::Sender<Work>,
    pub key_cache: RwLock<HashMap<String, (ProjectInfo, i64)>>,
    pub geoip: crate::geoip::GeoIp,
    pub symbols: crate::symbolicate::SymbolCache,
    pub http: reqwest::Client,
    /// Client for user-chosen alert targets: no redirects, public addresses only.
    pub alert_http: reqwest::Client,
    /// S3-compatible storage for debug files, when configured.
    pub s3: Option<crate::s3::S3>,
    /// (day, salt) used for anonymous visitor hashing; rotated daily.
    pub salt: RwLock<(String, String)>,
    /// Fan-out of newly stored rows for `/stream` subscribers.
    pub live: tokio::sync::broadcast::Sender<std::sync::Arc<crate::live::LiveMsg>>,
}

pub type AppState = Arc<AppStateInner>;
