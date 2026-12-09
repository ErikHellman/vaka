//! Session metrics for web and app analytics (GA4 definitions), built at query time from the
//! `events` table: sessions, engagement and bounce rate, session duration, pages per session,
//! engagement time, entry and exit pages, and session-scoped attribution (a session's channel,
//! source and UTM tags come from its first page).
//!
//! A session is a `session_id` sent by the SDK (30 minutes idle). Events without one fall back
//! to the visitor id, which rotates daily, so they form at most one session per visitor per day.

use crate::query::{expr_cond, QResult, Where};
use crate::state::AppState;
use serde_json::{json, Value};

/// The session key of an `events` row.
pub const SKEY: &str = "if(session_id != '', session_id, concat('v:', visitor_id))";

/// Event types that count as a page (a web pageview or an app screen view).
const PAGE: &str = "type IN ('pageview', 'screen_view')";

/// Dimensions whose value belongs to the session rather than each event: a session is
/// attributed to the channel, referrer and UTM tags of its first page.
pub const SESSION_DIMS: &[&str] = &[
    "channel", "referrer", "source", "referrer_url", "utm_source", "utm_medium", "utm_campaign", "utm_term", "utm_content", "entry_page", "exit_page",
];

pub fn is_session_dim(d: &str) -> bool {
    SESSION_DIMS.contains(&d)
}

/// Value of `expr` on the session's first page (its first event when it has no pages).
fn landing(expr: &str) -> String {
    format!("if(countIf({PAGE}) > 0, argMinIf({expr}, timestamp, {PAGE}), argMin({expr}, timestamp))")
}

/// Aggregate expression for a session-scoped dimension, used inside `GROUP BY session`.
pub fn session_value(dim: &str) -> Option<String> {
    Some(match dim {
        "entry_page" => format!("argMinIf(path, timestamp, {PAGE})"),
        "exit_page" => format!("argMaxIf(path, timestamp, {PAGE})"),
        "channel" => landing(&crate::channels::channel_expr()),
        d if is_session_dim(d) => landing(&crate::query::dimension_expr(d)?),
        _ => return None,
    })
}

/// Filter condition on an `events` query keeping events of sessions whose `dim` matches `val`
/// (`~` contains and `!` not-equal prefixes as for other filters). Uses the `p`, `since` and
/// `until` parameters every analytics query has.
pub fn membership_cond(dim: &str, val: &str, name: &str) -> Option<(String, String)> {
    let agg = session_value(dim)?;
    let (cond, value) = expr_cond(&agg, val, name);
    Some((
        format!(
            "{SKEY} IN (SELECT {SKEY} AS skey FROM events WHERE project_id = {{p:String}} AND timestamp >= fromUnixTimestamp64Milli({{since:Int64}}) \
             AND timestamp <= fromUnixTimestamp64Milli({{until:Int64}}) GROUP BY skey HAVING {cond})"
        ),
        value,
    ))
}

/// One row per session that had at least one page and an event matching `w`, with the session
/// columns the metrics need, plus `dim_value` when `dim` is given.
fn sessions_sql(w: &Where, goal_cond: &str, dim: Option<&str>, bucket: Option<&str>) -> String {
    let extra = match (dim.and_then(session_value), bucket) {
        (Some(v), _) => format!(", toString({v}) AS dim_value"),
        (None, Some(b)) => format!(", {b} AS bucket"),
        _ => String::new(),
    };
    format!(
        "SELECT {SKEY} AS skey, any(visitor_id) AS visitor, uniqIf(user_id, user_id != '') AS users, \
         min(timestamp) AS s_start, toUInt64(greatest(dateDiff('millisecond', min(timestamp), max(timestamp)), 0)) AS dur_ms, \
         countIf(type = 'pageview') AS pv, countIf(type = 'screen_view') AS sv, countIf(type = 'custom') AS ce, \
         countIf(type != 'engagement') AS ev, countIf({PAGE}) AS pages, \
         sumIf(toUInt64OrZero(props['engaged_ms']), type = 'engagement') AS eng_ms, countIf({goal_cond}) AS conv \
         {extra} \
         FROM events WHERE project_id = {{p:String}} AND timestamp >= fromUnixTimestamp64Milli({{since:Int64}}) \
         AND timestamp <= fromUnixTimestamp64Milli({{until:Int64}}) AND {SKEY} IN (SELECT {SKEY} FROM events WHERE {w}) \
         GROUP BY skey HAVING pages > 0",
        w = w.sql
    )
}

/// Session metrics over the session rows of `sessions_sql`.
const SESSION_METRICS: &str = "count() AS sessions, \
    round(countIf(eng_ms >= 10000 OR pages >= 2 OR conv > 0) / greatest(count(), 1), 4) AS engagement_rate, \
    round(1 - engagement_rate, 4) AS bounce_rate, \
    round(ifNotFinite(avg(dur_ms), 0) / 1000, 1) AS avg_session_duration_s, \
    round(sum(pages) / greatest(count(), 1), 2) AS pages_per_session, \
    round(sum(eng_ms) / greatest(uniq(visitor), 1) / 1000, 1) AS avg_engagement_time_s";

/// The metric names `SESSION_METRICS` returns.
pub const SESSION_FIELDS: &[&str] = &["sessions", "engagement_rate", "bounce_rate", "avg_session_duration_s", "pages_per_session", "avg_engagement_time_s"];

async fn params(state: &AppState, project_id: &str, w: &Where) -> QResult<(String, Vec<(String, String)>)> {
    let (goal, mut ps) = crate::product::goals_condition(state, project_id).await?;
    ps.extend(w.params.iter().map(|(k, v)| (k.to_string(), v.clone())));
    Ok((goal, ps))
}

fn refs(ps: &[(String, String)]) -> Vec<(&str, String)> {
    ps.iter().map(|(k, v)| (k.as_str(), v.clone())).collect()
}

/// Session metrics for the whole filtered window.
pub async fn totals(state: &AppState, project_id: &str, w: &Where) -> QResult<Value> {
    let (goal, ps) = params(state, project_id, w).await?;
    let rows = state.ch.query(&format!("SELECT {SESSION_METRICS} FROM ({})", sessions_sql(w, &goal, None, None)), &refs(&ps)).await?;
    Ok(rows.into_iter().next().unwrap_or_else(|| json!({})))
}

/// Session metrics per time bucket (by session start), keyed by bucket label.
pub async fn series(state: &AppState, project_id: &str, w: &Where, bucket_of_start: &str) -> QResult<Vec<Value>> {
    let (goal, ps) = params(state, project_id, w).await?;
    let sql = format!(
        "SELECT bucket, {SESSION_METRICS} FROM ({}) GROUP BY bucket ORDER BY bucket",
        sessions_sql(w, &goal, None, Some(bucket_of_start))
    );
    Ok(state.ch.query(&sql, &refs(&ps)).await?)
}

/// Breakdown by a session-scoped dimension: the usual analytics columns plus session metrics.
pub async fn breakdown(state: &AppState, project_id: &str, w: &Where, dim: &str, limit: i64) -> QResult<Vec<Value>> {
    let (goal, mut ps) = params(state, project_id, w).await?;
    ps.push(("lim".into(), limit.to_string()));
    let sql = format!(
        "SELECT dim_value AS value, uniq(visitor) AS visitors, sum(pv) AS pageviews, sum(sv) AS screen_views, sum(ce) AS custom_events, \
         sum(ev) AS events, sum(users) AS identified_users, {SESSION_METRICS} FROM ({}) GROUP BY value ORDER BY visitors DESC, sessions DESC LIMIT {{lim:UInt32}}",
        sessions_sql(w, &goal, Some(dim), None)
    );
    Ok(state.ch.query(&sql, &refs(&ps)).await?)
}

/// Copy the session metrics of `from` into `into` (zeros when `from` lacks them).
pub fn merge(into: &mut Value, from: Option<&Value>) {
    if !into.is_object() {
        return;
    }
    for f in SESSION_FIELDS {
        into[*f] = from.and_then(|r| r.get(*f)).cloned().unwrap_or(json!(0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w() -> Where {
        Where { sql: "project_id = {p:String}".into(), params: vec![], since: 0, until: 1 }
    }

    #[test]
    fn session_dims_have_aggregate_values() {
        for d in SESSION_DIMS {
            let v = session_value(d).unwrap_or_else(|| panic!("{d}"));
            assert_eq!(v.matches('(').count(), v.matches(')').count(), "{d}");
        }
        assert!(session_value("path").is_none());
        assert!(session_value("country").is_none());
        assert!(session_value("entry_page").unwrap().starts_with("argMinIf(path"));
        assert!(session_value("exit_page").unwrap().starts_with("argMaxIf(path"));
        assert!(session_value("channel").unwrap().contains("'Organic Search'"));
    }

    #[test]
    fn membership_filter_uses_parameters() {
        let (cond, v) = membership_cond("entry_page", "~/blog", "f0").unwrap();
        assert_eq!(v, "/blog");
        assert!(cond.contains("positionCaseInsensitive(argMinIf(path"));
        assert!(cond.contains("{f0:String}") && cond.contains("{p:String}") && cond.contains("{since:Int64}"));
        let (cond, v) = membership_cond("channel", "!Direct", "f1").unwrap();
        assert_eq!(v, "Direct");
        assert!(cond.contains("!= {f1:String}"));
        assert!(membership_cond("path", "/", "f0").is_none());
    }

    #[test]
    fn session_rows_need_a_page_and_a_matching_event() {
        let s = sessions_sql(&w(), "0", Some("channel"), None);
        assert!(s.contains("HAVING pages > 0"));
        assert!(s.contains("IN (SELECT if(session_id != '', session_id, concat('v:', visitor_id)) FROM events WHERE project_id = {p:String})"));
        assert!(s.contains("AS dim_value"));
        let s = sessions_sql(&w(), "0", None, Some("b(s)"));
        assert!(s.contains("b(s) AS bucket") && !s.contains("dim_value"));
        // GA4: an engaged session has 10 s of engagement, 2+ pages or a conversion.
        assert!(SESSION_METRICS.contains("eng_ms >= 10000 OR pages >= 2 OR conv > 0"));
    }

    #[test]
    fn merge_fills_missing_metrics_with_zero() {
        let mut row = json!({"visitors": 3});
        merge(&mut row, Some(&json!({"sessions": 4, "bounce_rate": 0.25})));
        assert_eq!(row["sessions"], 4);
        assert_eq!(row["bounce_rate"], 0.25);
        assert_eq!(row["pages_per_session"], 0);
        assert_eq!(row["visitors"], 3);
    }
}
