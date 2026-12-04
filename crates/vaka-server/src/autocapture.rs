//! Web autocapture signals sent by the browser SDK (`$rage_click`, `$dead_click`, `$outbound`,
//! `$download`, `$form_submit`) and the `frustration_signals` query over them.

use crate::auth::{ApiError, Principal};
use crate::query::{analytics_where, get_issue_row, project_for, AnalyticsParams, QResult};
use crate::state::AppState;
use crate::util::iso_time;
use serde_json::{json, Value};
use std::collections::HashMap;

/// Event names the browser SDK's autocapture sends. They are stored with type `autocapture`, so
/// they don't inflate custom event counts.
pub const EVENTS: &[&str] = &["$rage_click", "$dead_click", "$outbound", "$download", "$form_submit"];

pub fn is_autocapture(name: &str) -> bool {
    EVENTS.contains(&name)
}

/// Errors in the same session from this long before a click to this long after it count as linked.
const LINK_BEFORE_S: i64 = 5;
const LINK_AFTER_S: i64 = 10;

/// Rage and dead clicks by page and element selector, with the issues whose errors happened in the
/// same session around those clicks.
pub async fn frustration_signals(state: &AppState, p: &Principal, mut a: AnalyticsParams, signal: Option<&str>, limit: Option<i64>) -> QResult<Value> {
    let project = project_for(state, p, &a.project).await?;
    let names = match signal.unwrap_or("all") {
        "all" | "" => "('$rage_click', '$dead_click')",
        "rage" | "rage_click" | "$rage_click" => "('$rage_click')",
        "dead" | "dead_click" | "$dead_click" => "('$dead_click')",
        other => return Err(ApiError::bad(format!("unknown signal `{other}`; use rage, dead or all"))),
    };
    a.r#type = None;
    let mut w = analytics_where(state, &project.id, &a).await?;
    w.sql = format!("{} AND type = 'autocapture' AND name IN {names}", w.sql);
    w.params.push(("lim", limit.unwrap_or(20).clamp(1, 200).to_string()));

    let totals = state
        .ch
        .query(
            &format!(
                "SELECT countIf(name = '$rage_click') AS rage_clicks, countIf(name = '$dead_click') AS dead_clicks, \
                 uniqIf(session_id, session_id != '') AS sessions, uniq(visitor_id) AS visitors FROM events WHERE {}",
                w.sql
            ),
            &w.params,
        )
        .await?;
    let pages = state
        .ch
        .query(
            &format!(
                "SELECT path, countIf(name = '$rage_click') AS rage_clicks, countIf(name = '$dead_click') AS dead_clicks, \
                 uniq(visitor_id) AS visitors FROM events WHERE {} GROUP BY path ORDER BY rage_clicks + dead_clicks DESC LIMIT 10",
                w.sql
            ),
            &w.params,
        )
        .await?;
    let mut rows = state
        .ch
        .query(
            &format!(
                "SELECT path, props['selector'] AS selector, anyIf(props['text'], props['text'] != '') AS text, any(props['tag']) AS tag, \
                 countIf(name = '$rage_click') AS rage_clicks, countIf(name = '$dead_click') AS dead_clicks, \
                 uniqIf(session_id, session_id != '') AS sessions, uniq(visitor_id) AS visitors, \
                 max(timestamp) AS last_seen, anyIf(session_id, session_id != '') AS sample_session_id, \
                 groupUniqArrayIf(3)(release, release != '') AS releases \
                 FROM events WHERE {} GROUP BY path, selector ORDER BY rage_clicks + dead_clicks DESC, visitors DESC LIMIT {{lim:UInt32}}",
                w.sql
            ),
            &w.params,
        )
        .await?;

    // Issues whose errors happened in the same session shortly before or after the clicks.
    let linked = state
        .ch
        .query(
            &format!(
                "SELECT f.path AS path, f.selector AS selector, er.issue_id AS issue_id, uniqExact(er.event_id) AS errors \
                 FROM (SELECT path, props['selector'] AS selector, session_id, timestamp AS t FROM events WHERE {} AND session_id != '') AS f \
                 INNER JOIN (SELECT session_id, issue_id, event_id, timestamp AS et FROM errors WHERE project_id = {{p:String}} AND session_id != '' \
                   AND timestamp >= fromUnixTimestamp64Milli({{since:Int64}}) - toIntervalSecond({LINK_BEFORE_S}) \
                   AND timestamp <= fromUnixTimestamp64Milli({{until:Int64}}) + toIntervalSecond({LINK_AFTER_S})) AS er \
                 ON f.session_id = er.session_id \
                 WHERE er.et >= f.t - toIntervalSecond({LINK_BEFORE_S}) AND er.et <= f.t + toIntervalSecond({LINK_AFTER_S}) \
                 GROUP BY path, selector, issue_id ORDER BY errors DESC LIMIT 500",
                w.sql
            ),
            &w.params,
        )
        .await?;
    let mut by_row: HashMap<(String, String), Vec<(String, i64)>> = HashMap::new();
    for l in &linked {
        let key = (l["path"].as_str().unwrap_or("").to_string(), l["selector"].as_str().unwrap_or("").to_string());
        by_row.entry(key).or_default().push((l["issue_id"].as_str().unwrap_or("").to_string(), l["errors"].as_i64().unwrap_or(0)));
    }
    let mut issues: HashMap<String, Value> = HashMap::new();
    for r in rows.iter_mut() {
        let key = (r["path"].as_str().unwrap_or("").to_string(), r["selector"].as_str().unwrap_or("").to_string());
        let mut out = vec![];
        for (id, errors) in by_row.get(&key).map(|v| v.as_slice()).unwrap_or(&[]).iter().take(3) {
            if !issues.contains_key(id) {
                let slim = get_issue_row(state, id)
                    .await?
                    .map(|i| json!({"short_id": i["short_id"], "title": i["title"], "culprit": i["culprit"], "status": i["status"]}))
                    .unwrap_or(Value::Null);
                issues.insert(id.clone(), slim);
            }
            if let Some(i) = issues.get(id).filter(|i| !i.is_null()) {
                let mut i = i.clone();
                i["errors_near_clicks"] = json!(errors);
                out.push(i);
            }
        }
        r["linked_issues"] = json!(out);
    }

    let mut next = vec![];
    if let Some(r) = rows.iter().find(|r| r["linked_issues"].as_array().is_some_and(|a| !a.is_empty())) {
        next.push(json!({"tool": "get_fix_context", "args": {"issue": r["linked_issues"][0]["short_id"]}, "why": "an error follows clicks on this element"}));
    }
    if let Some(sid) = rows.first().and_then(|r| r["sample_session_id"].as_str()).filter(|s| !s.is_empty()) {
        next.push(json!({"tool": "get_session_timeline", "args": {"project": project.slug, "session_id": sid}, "why": "what the visitor did around the top signal"}));
    }
    Ok(json!({
        "project": project.slug,
        "window": {"since": iso_time(w.since), "until": iso_time(w.until)},
        "filters": a.filters,
        "signal": signal.unwrap_or("all"),
        "totals": totals.into_iter().next().unwrap_or_else(|| json!({})),
        "pages": pages,
        "rows": rows,
        "notes": format!(
            "Rage click: 3+ clicks within 1 s on one spot. Dead click: a click on a link or button with no DOM change, scroll or navigation within the SDK's timeout (2.5 s by default). \
             linked_issues: errors in the same session from {LINK_BEFORE_S} s before to {LINK_AFTER_S} s after a click. Needs the browser SDK's autocapture (on by default)."
        ),
        "next": next,
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_sdk_autocapture_names_are_autocapture() {
        for n in super::EVENTS {
            assert!(super::is_autocapture(n));
        }
        assert!(!super::is_autocapture("signup"));
        assert!(!super::is_autocapture("$custom"));
        assert!(!super::is_autocapture("rage_click"));
    }
}
