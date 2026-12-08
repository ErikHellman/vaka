//! Minimal ClickHouse client over the HTTP interface.
//!
//! Inserts use `JSONEachRow`; selects use `FORMAT JSON` with server-side query
//! parameters (`{name:Type}`) so user input is never interpolated into SQL.

use serde_json::Value;

#[derive(Clone)]
pub struct ClickHouse {
    http: reqwest::Client,
    url: String,
    user: String,
    password: String,
    pub database: String,
}

impl ClickHouse {
    pub fn new(url: &str, user: &str, password: &str, database: &str) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(60))
                .build()
                .expect("http client"),
            url: url.trim_end_matches('/').to_string(),
            user: user.to_string(),
            password: password.to_string(),
            database: database.to_string(),
        }
    }

    fn req(&self, db: bool) -> reqwest::RequestBuilder {
        let mut r = self
            .http
            .post(&self.url)
            .header("X-ClickHouse-User", &self.user)
            .header("X-ClickHouse-Key", &self.password);
        if db {
            r = r.query(&[("database", &self.database)]);
        }
        r
    }

    pub async fn execute_raw(&self, sql: &str, use_db: bool) -> anyhow::Result<String> {
        let resp = self.req(use_db).body(sql.to_string()).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            anyhow::bail!("clickhouse error ({status}): {}", text.trim());
        }
        Ok(text)
    }

    pub async fn execute(&self, sql: &str) -> anyhow::Result<()> {
        self.execute_raw(sql, true).await.map(|_| ())
    }

    pub async fn execute_with(&self, sql: &str, params: &[(&str, String)]) -> anyhow::Result<()> {
        let mut r = self.req(true);
        for (k, v) in params {
            r = r.query(&[(format!("param_{k}"), v)]);
        }
        let resp = r.body(sql.to_string()).send().await?;
        let status = resp.status();
        if !status.is_success() {
            anyhow::bail!("clickhouse error ({status}): {}", resp.text().await?.trim());
        }
        Ok(())
    }

    pub async fn insert<T: serde::Serialize>(&self, table: &str, rows: &[T]) -> anyhow::Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut body = String::new();
        for row in rows {
            body.push_str(&serde_json::to_string(row)?);
            body.push('\n');
        }
        let resp = self
            .req(true)
            .query(&[
                ("query", format!("INSERT INTO {table} FORMAT JSONEachRow")),
                ("date_time_input_format", "best_effort".to_string()),
                ("input_format_skip_unknown_fields", "1".to_string()),
            ])
            .body(body)
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            anyhow::bail!("clickhouse insert into {table} failed ({status}): {}", resp.text().await?.trim());
        }
        Ok(())
    }

    /// Run a SELECT and return rows as JSON objects.
    pub async fn query(&self, sql: &str, params: &[(&str, String)]) -> anyhow::Result<Vec<Value>> {
        let mut r = self.req(true).query(&[
            ("default_format", "JSON"),
            ("output_format_json_quote_64bit_integers", "0"),
            // Reads only, with a time and memory budget, so one heavy dashboard or MCP query
            // can't write data or starve ingest. readonly=2 still allows per-query settings.
            ("readonly", "2"),
        ]);
        let limits = query_limits();
        r = r.query(&[
            ("max_execution_time", limits.0.to_string()),
            ("max_memory_usage", limits.1.to_string()),
        ]);
        for (k, v) in params {
            r = r.query(&[(format!("param_{k}"), v)]);
        }
        let resp = r.body(sql.to_string()).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            anyhow::bail!("clickhouse query failed ({status}): {}", text.trim());
        }
        let v: Value = serde_json::from_str(&text)?;
        Ok(v.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default())
    }

    /// Run a read-only SELECT (with its own FORMAT clause) and return the HTTP response so a
    /// large result can be streamed, e.g. to an export file.
    pub async fn query_stream(&self, sql: &str, params: &[(&str, String)], timeout_secs: u64) -> anyhow::Result<reqwest::Response> {
        let mut r = self.req(true).query(&[("readonly", "2"), ("max_execution_time", &timeout_secs.to_string())]);
        for (k, v) in params {
            r = r.query(&[(format!("param_{k}"), v)]);
        }
        let resp = r.body(sql.to_string()).timeout(std::time::Duration::from_secs(timeout_secs + 30)).send().await?;
        if !resp.status().is_success() {
            let status = resp.status();
            anyhow::bail!("clickhouse query failed ({status}): {}", resp.text().await.unwrap_or_default().trim());
        }
        Ok(resp)
    }

    pub async fn ping(&self) -> bool {
        self.execute_raw("SELECT 1", false).await.is_ok()
    }

    pub async fn migrate(&self) -> anyhow::Result<()> {
        self.execute_raw(&format!("CREATE DATABASE IF NOT EXISTS {}", self.database), false).await?;
        for stmt in SCHEMA.split(";\n").map(str::trim).filter(|s| !s.is_empty()) {
            self.execute(stmt).await?;
        }
        Ok(())
    }
}

/// ClickHouse schema. Every table carries `retention_days`, set per row from the
/// project's setting at ingest time, and a TTL that drops rows when they expire.
pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS errors (
    event_id UUID,
    project_id LowCardinality(String),
    issue_id String,
    fingerprint String,
    timestamp DateTime64(3, 'UTC'),
    received_at DateTime64(3, 'UTC'),
    platform LowCardinality(String),
    level LowCardinality(String),
    release String,
    environment LowCardinality(String),
    exception_type String,
    exception_value String,
    message String,
    culprit String,
    handled UInt8,
    fatal UInt8,
    frames String,
    exceptions String,
    breadcrumbs String,
    tags Map(String, String),
    contexts String,
    debug_images String,
    user_id String,
    anon_id String,
    session_id String,
    device_model LowCardinality(String),
    os_name LowCardinality(String),
    os_version LowCardinality(String),
    browser LowCardinality(String),
    country LowCardinality(String),
    url String,
    sdk_name LowCardinality(String),
    sdk_version LowCardinality(String),
    symbolicated UInt8,
    retention_days UInt16
) ENGINE = MergeTree
PARTITION BY toYYYYMM(timestamp)
ORDER BY (project_id, issue_id, timestamp)
TTL toDateTime(timestamp) + toIntervalDay(retention_days);

CREATE TABLE IF NOT EXISTS sessions (
    session_id String,
    project_id LowCardinality(String),
    distinct_id String,
    user_id String,
    release String,
    environment LowCardinality(String),
    platform LowCardinality(String),
    status LowCardinality(String),
    started DateTime64(3, 'UTC'),
    timestamp DateTime64(3, 'UTC'),
    duration_ms UInt64,
    error_count UInt32,
    retention_days UInt16
) ENGINE = ReplacingMergeTree(timestamp)
PARTITION BY toYYYYMM(started)
ORDER BY (project_id, session_id)
TTL toDateTime(started) + toIntervalDay(retention_days);

CREATE TABLE IF NOT EXISTS events (
    event_id UUID,
    project_id LowCardinality(String),
    timestamp DateTime64(3, 'UTC'),
    type LowCardinality(String),
    name String,
    url String,
    hostname String,
    path String,
    referrer String,
    referrer_host String,
    utm_source String,
    utm_medium String,
    utm_campaign String,
    utm_term String,
    utm_content String,
    country LowCardinality(String),
    device_type LowCardinality(String),
    browser LowCardinality(String),
    browser_version LowCardinality(String),
    os_name LowCardinality(String),
    os_version LowCardinality(String),
    device_model LowCardinality(String),
    app_version LowCardinality(String),
    release String,
    environment LowCardinality(String),
    platform LowCardinality(String),
    visitor_id String,
    user_id String,
    session_id String,
    props Map(String, String),
    retention_days UInt16
) ENGINE = MergeTree
PARTITION BY toYYYYMM(timestamp)
ORDER BY (project_id, type, timestamp)
TTL toDateTime(timestamp) + toIntervalDay(retention_days);

ALTER TABLE errors ADD COLUMN IF NOT EXISTS trace_id String DEFAULT '';
ALTER TABLE errors ADD COLUMN IF NOT EXISTS flags Map(String, String);
ALTER TABLE events ADD COLUMN IF NOT EXISTS flags Map(String, String);
ALTER TABLE sessions ADD COLUMN IF NOT EXISTS flags Map(String, String);

CREATE TABLE IF NOT EXISTS spans (
    project_id LowCardinality(String),
    trace_id String,
    span_id String,
    parent_span_id String,
    name String,
    op LowCardinality(String),
    kind LowCardinality(String),
    status LowCardinality(String),
    transaction String,
    is_root UInt8,
    start DateTime64(3, 'UTC'),
    duration_ms Float64,
    release String,
    environment LowCardinality(String),
    platform LowCardinality(String),
    service LowCardinality(String),
    session_id String,
    user_id String,
    http_method LowCardinality(String),
    http_status UInt16,
    attributes Map(String, String),
    measurements Map(String, Float64),
    retention_days UInt16
) ENGINE = MergeTree
PARTITION BY toYYYYMM(start)
ORDER BY (project_id, is_root, transaction, start)
TTL toDateTime(start) + toIntervalDay(retention_days);

CREATE TABLE IF NOT EXISTS logs (
    project_id LowCardinality(String),
    timestamp DateTime64(3, 'UTC'),
    severity LowCardinality(String),
    severity_number UInt8,
    body String,
    trace_id String,
    span_id String,
    service LowCardinality(String),
    release String,
    environment LowCardinality(String),
    user_id String,
    attributes Map(String, String),
    retention_days UInt16,
    INDEX trace_idx trace_id TYPE bloom_filter GRANULARITY 4
) ENGINE = MergeTree
PARTITION BY toYYYYMM(timestamp)
ORDER BY (project_id, timestamp)
TTL toDateTime(timestamp) + toIntervalDay(retention_days);

CREATE TABLE IF NOT EXISTS monitor_checks (
    project_id LowCardinality(String),
    monitor_id String,
    timestamp DateTime64(3, 'UTC'),
    result LowCardinality(String),
    duration_ms UInt32,
    http_status UInt16,
    error String,
    tls_days_left Int32,
    check_in_id String,
    release String,
    environment LowCardinality(String),
    trace_id String,
    retention_days UInt16
) ENGINE = MergeTree
PARTITION BY toYYYYMM(timestamp)
ORDER BY (project_id, monitor_id, timestamp)
TTL toDateTime(timestamp) + toIntervalDay(retention_days);

ALTER TABLE events ADD COLUMN IF NOT EXISTS groups Map(String, String);

CREATE TABLE IF NOT EXISTS profile_ops (
    project_id LowCardinality(String),
    kind LowCardinality(String),
    entity_id String,
    key String,
    op LowCardinality(String),
    value String,
    num Float64,
    timestamp DateTime64(3, 'UTC'),
    retention_days UInt16
) ENGINE = MergeTree
PARTITION BY toYYYYMM(timestamp)
ORDER BY (project_id, kind, entity_id, key, timestamp)
TTL toDateTime(timestamp) + toIntervalDay(retention_days);

CREATE TABLE IF NOT EXISTS identities (
    project_id LowCardinality(String),
    visitor_id String,
    user_id String,
    timestamp DateTime64(3, 'UTC'),
    retention_days UInt16
) ENGINE = ReplacingMergeTree(timestamp)
PARTITION BY toYYYYMM(timestamp)
ORDER BY (project_id, visitor_id, user_id)
TTL toDateTime(timestamp) + toIntervalDay(retention_days);

CREATE TABLE IF NOT EXISTS profile_samples (
    project_id LowCardinality(String),
    profile_id String,
    timestamp DateTime64(3, 'UTC'),
    transaction String,
    trace_id String,
    span_id String,
    release String,
    environment LowCardinality(String),
    platform LowCardinality(String),
    service LowCardinality(String),
    thread String,
    stack_hash String,
    functions Array(String),
    modules Array(String),
    files Array(String),
    lines Array(UInt32),
    in_app Array(UInt8),
    samples UInt32,
    weight_ms Float64,
    retention_days UInt16,
    INDEX trace_idx trace_id TYPE bloom_filter GRANULARITY 4
) ENGINE = MergeTree
PARTITION BY toYYYYMM(timestamp)
ORDER BY (project_id, transaction, timestamp)
TTL toDateTime(timestamp) + toIntervalDay(retention_days);

CREATE TABLE IF NOT EXISTS metrics (
    project_id LowCardinality(String),
    name String,
    kind LowCardinality(String),
    unit LowCardinality(String),
    timestamp DateTime('UTC'),
    tags Map(String, String),
    release String,
    environment LowCardinality(String),
    count UInt64,
    sum Float64,
    min Float64,
    max Float64,
    last Float64,
    last_at DateTime64(3, 'UTC'),
    values Array(Float64),
    set_hashes Array(UInt64),
    trace_ids Array(String),
    retention_days UInt16
) ENGINE = MergeTree
PARTITION BY toYYYYMM(timestamp)
ORDER BY (project_id, name, timestamp)
TTL timestamp + toIntervalDay(retention_days);

CREATE TABLE IF NOT EXISTS ingest_outcomes (
    timestamp DateTime64(3, 'UTC'),
    project_id LowCardinality(String),
    item_type LowCardinality(String),
    outcome LowCardinality(String),
    reason LowCardinality(String),
    n UInt64
) ENGINE = SummingMergeTree(n)
PARTITION BY toYYYYMM(timestamp)
ORDER BY (project_id, timestamp, item_type, outcome, reason)
TTL toDateTime(timestamp) + toIntervalDay(90);

ALTER TABLE spans ADD COLUMN IF NOT EXISTS ai_operation LowCardinality(String) DEFAULT '';
ALTER TABLE spans ADD COLUMN IF NOT EXISTS ai_provider LowCardinality(String) DEFAULT '';
ALTER TABLE spans ADD COLUMN IF NOT EXISTS ai_model LowCardinality(String) DEFAULT '';
ALTER TABLE spans ADD COLUMN IF NOT EXISTS ai_input_tokens UInt64 DEFAULT 0;
ALTER TABLE spans ADD COLUMN IF NOT EXISTS ai_output_tokens UInt64 DEFAULT 0;
ALTER TABLE spans ADD COLUMN IF NOT EXISTS ai_cached_tokens UInt64 DEFAULT 0;
ALTER TABLE spans ADD COLUMN IF NOT EXISTS ai_tool String DEFAULT '';
ALTER TABLE spans ADD COLUMN IF NOT EXISTS ai_agent String DEFAULT '';
ALTER TABLE spans ADD COLUMN IF NOT EXISTS ai_conversation String DEFAULT '';
ALTER TABLE spans ADD COLUMN IF NOT EXISTS mcp_method LowCardinality(String) DEFAULT '';
ALTER TABLE spans ADD COLUMN IF NOT EXISTS mcp_target String DEFAULT '';
ALTER TABLE spans ADD COLUMN IF NOT EXISTS mcp_session String DEFAULT '';

CREATE TABLE IF NOT EXISTS replay_segments (
    project_id LowCardinality(String),
    replay_id String,
    session_id String,
    segment UInt32,
    start_ts DateTime64(3, 'UTC'),
    end_ts DateTime64(3, 'UTC'),
    received_at DateTime64(3, 'UTC'),
    trigger LowCardinality(String),
    bytes UInt32,
    event_count UInt32,
    has_full_snapshot UInt8,
    urls Array(String),
    clicks UInt32,
    rage_clicks UInt32,
    dead_clicks UInt32,
    error_event_ids Array(String),
    user_id String,
    release String,
    environment LowCardinality(String),
    browser LowCardinality(String),
    os_name LowCardinality(String),
    device_type LowCardinality(String),
    country LowCardinality(String),
    viewport String,
    retention_days UInt16
) ENGINE = MergeTree
PARTITION BY toYYYYMM(start_ts)
ORDER BY (project_id, replay_id, segment)
TTL toDateTime(start_ts) + toIntervalDay(retention_days);

CREATE TABLE IF NOT EXISTS perf_issue_occurrences (
    project_id LowCardinality(String),
    issue_id String,
    fingerprint String,
    detector LowCardinality(String),
    timestamp DateTime64(3, 'UTC'),
    trace_id String,
    transaction String,
    release String,
    environment LowCardinality(String),
    parent_span_id String,
    span_ids Array(String),
    offender String,
    span_count UInt32,
    total_ms Float64,
    max_ms Float64,
    savings_ms Float64,
    weight UInt32,
    evidence String,
    retention_days UInt16
) ENGINE = MergeTree
PARTITION BY toYYYYMM(timestamp)
ORDER BY (project_id, issue_id, timestamp)
TTL toDateTime(timestamp) + toIntervalDay(retention_days);
"#;

/// Per-query budget for reads: `VAKA_CH_MAX_EXECUTION_SECS` (default 60) and
/// `VAKA_CH_MAX_MEMORY_MB` (default 4096; 0 = ClickHouse's own limit).
fn query_limits() -> (u64, u64) {
    static L: once_cell::sync::Lazy<(u64, u64)> = once_cell::sync::Lazy::new(|| {
        let n = |k: &str, d: u64| {
            std::env::var(k)
                .ok()
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(d)
        };
        (
            n("VAKA_CH_MAX_EXECUTION_SECS", 60),
            n("VAKA_CH_MAX_MEMORY_MB", 4096) * 1024 * 1024,
        )
    });
    *L
}
