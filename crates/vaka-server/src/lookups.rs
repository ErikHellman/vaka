//! Lookup tables: a CSV uploaded per project, keyed by the value of a dimension (usually an
//! event property such as `prop:plan_id`). Analytics can then break down and filter by
//! `lookup:<table>.<column>`, e.g. `lookup:plans.tier` when events only carry a plan id.
//!
//! Tables are small (they map ids to attributes) and are applied at query time with
//! ClickHouse `transform()`, so updating a table changes every past and future result.

use crate::auth::{ApiError, Principal};
use crate::db::RowExt;
use crate::query::{dimension_expr, project_for, QResult, DIMENSIONS};
use crate::state::AppState;
use crate::tracking_plan::ch_array;
use crate::util::{iso_time, new_id, now_ms};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const MAX_CSV_BYTES: usize = 1024 * 1024;
const MAX_ROWS: usize = 5000;
const MAX_COLUMNS: usize = 20;
const MAX_TABLES: i64 = 50;
/// ClickHouse caps one URL parameter value (http_max_field_value_size, 128 KiB by default).
const MAX_PARAM_BYTES: usize = 100 * 1024;

/// Parameter names for one lookup expression (keys, values).
pub type Slot = (&'static str, &'static str);
pub const SLOT_BREAKDOWN: Slot = ("lkb_k", "lkb_v");
pub const SLOT_GROUP: Slot = ("lkg_k", "lkg_v");
pub const SLOT_FUNNEL: Slot = ("lkfb_k", "lkfb_v");
/// One slot per analytics filter (at most 8 filters).
pub const SLOTS_FILTER: [Slot; 8] = [
    ("lkf0_k", "lkf0_v"),
    ("lkf1_k", "lkf1_v"),
    ("lkf2_k", "lkf2_v"),
    ("lkf3_k", "lkf3_v"),
    ("lkf4_k", "lkf4_v"),
    ("lkf5_k", "lkf5_v"),
    ("lkf6_k", "lkf6_v"),
    ("lkf7_k", "lkf7_v"),
];

fn valid_ident(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// The ClickHouse expression for a lookup key: any analytics dimension, or `user_id`.
fn key_expr(dim: &str) -> Option<String> {
    match dim {
        "user_id" => Some("user_id".into()),
        d if d.starts_with("lookup:") => None,
        d => dimension_expr(d),
    }
}

/// Parse CSV (RFC 4180: quoted fields, doubled quotes, CRLF or LF line ends).
pub fn parse_csv(text: &str) -> Result<Vec<Vec<String>>, String> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut chars = text.trim_start_matches('\u{feff}').chars().peekable();
    let mut quoted = false;
    let mut any = false;
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                '"' => quoted = false,
                c => field.push(c),
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => {
                quoted = true;
                any = true;
            }
            ',' => {
                row.push(std::mem::take(&mut field));
                any = true;
            }
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' | '\r' => {
                if any || !field.is_empty() {
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                }
                any = false;
            }
            c => {
                field.push(c);
                any = true;
            }
        }
    }
    if quoted {
        return Err("unterminated quoted field".into());
    }
    if any || !field.is_empty() {
        row.push(field);
        rows.push(row);
    }
    Ok(rows)
}

#[derive(Debug)]
pub struct Table {
    pub columns: Vec<String>,
    pub rows: BTreeMap<String, Vec<String>>,
}

/// Build a table from CSV: the header row names the columns, the first column is the key.
pub fn table_from_csv(csv: &str) -> Result<Table, String> {
    if csv.len() > MAX_CSV_BYTES {
        return Err(format!("CSV is larger than {} KiB", MAX_CSV_BYTES / 1024));
    }
    let mut rows = parse_csv(csv)?.into_iter();
    let header = rows.next().ok_or("CSV is empty; the first row must name the columns")?;
    if header.len() < 2 {
        return Err("need a key column and at least one value column".into());
    }
    if header.len() > MAX_COLUMNS + 1 {
        return Err(format!("at most {MAX_COLUMNS} value columns"));
    }
    let columns: Vec<String> = header[1..].iter().map(|c| c.trim().to_string()).collect();
    for (i, c) in columns.iter().enumerate() {
        if !valid_ident(c) {
            return Err(format!("column name `{c}` must be 1 to 64 letters, digits, _ or -"));
        }
        if columns[..i].contains(c) {
            return Err(format!("duplicate column `{c}`"));
        }
    }
    let mut out = BTreeMap::new();
    for (n, r) in rows.enumerate() {
        if r.len() != header.len() {
            return Err(format!("row {} has {} fields, the header has {}", n + 2, r.len(), header.len()));
        }
        let key = r[0].trim().to_string();
        if out.insert(key.clone(), r[1..].to_vec()).is_some() {
            return Err(format!("duplicate key `{key}` on row {}", n + 2));
        }
        if out.len() > MAX_ROWS {
            return Err(format!("at most {MAX_ROWS} rows"));
        }
    }
    if out.is_empty() {
        return Err("the CSV has a header but no rows".into());
    }
    let t = Table { columns, rows: out };
    let keys: Vec<&String> = t.rows.keys().collect();
    if ch_array(&keys).len() > MAX_PARAM_BYTES {
        return Err(format!("the key column is too large (at most {} KiB)", MAX_PARAM_BYTES / 1024));
    }
    for (i, c) in t.columns.iter().enumerate() {
        let vals: Vec<&String> = t.rows.values().map(|v| &v[i]).collect();
        if ch_array(&vals).len() > MAX_PARAM_BYTES {
            return Err(format!("column `{c}` is too large (at most {} KiB)", MAX_PARAM_BYTES / 1024));
        }
    }
    Ok(t)
}

async fn load(state: &AppState, project_id: &str, name: &str) -> QResult<(String, Table)> {
    let row = sqlx::query("SELECT key_dimension, columns, data FROM lookup_tables WHERE project_id = $1 AND name = $2")
        .bind(project_id)
        .bind(name)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| ApiError::bad(format!("unknown lookup table `{name}` (see list_lookup_tables)")))?;
    let columns: Vec<String> = serde_json::from_str(&row.s("columns")).unwrap_or_default();
    let rows: BTreeMap<String, Vec<String>> = serde_json::from_str(&row.s("data")).unwrap_or_default();
    Ok((row.s("key_dimension"), Table { columns, rows }))
}

/// SQL for `lookup:<table>.<column>`: the column's value for the event's key, '' when absent.
pub async fn lookup_expr(state: &AppState, project_id: &str, dim: &str, slot: Slot) -> QResult<(String, Vec<(&'static str, String)>)> {
    let spec = dim.strip_prefix("lookup:").unwrap_or(dim);
    let (table, column) = spec.split_once('.').ok_or_else(|| ApiError::bad(format!("use lookup:<table>.<column>, not `{dim}`")))?;
    let (key_dim, t) = load(state, project_id, table).await?;
    let idx = t
        .columns
        .iter()
        .position(|c| c == column)
        .ok_or_else(|| ApiError::bad(format!("lookup table `{table}` has no column `{column}` (columns: {})", t.columns.join(", "))))?;
    let key = key_expr(&key_dim).ok_or_else(|| ApiError::bad(format!("lookup table `{table}` has an invalid key `{key_dim}`")))?;
    let keys: Vec<&String> = t.rows.keys().collect();
    let vals: Vec<&String> = t.rows.values().map(|v| &v[idx]).collect();
    Ok((
        format!("transform(toString({key}), {{{}:Array(String)}}, {{{}:Array(String)}}, '')", slot.0, slot.1),
        vec![(slot.0, ch_array(&keys)), (slot.1, ch_array(&vals))],
    ))
}

/// A dimension's SQL expression and parameters: plain dimensions, or `lookup:<table>.<column>`.
pub async fn dim_expr(state: &AppState, project_id: &str, dim: &str, slot: Slot) -> QResult<(String, Vec<(&'static str, String)>)> {
    if dim.starts_with("lookup:") {
        return lookup_expr(state, project_id, dim, slot).await;
    }
    let e = dimension_expr(dim).ok_or_else(|| ApiError::bad(format!("unknown dimension `{dim}`; valid: {}, lookup:<table>.<column>", DIMENSIONS.join(", "))))?;
    Ok((e, Vec::new()))
}

// ---------------------------------------------------------------------------
// CRUD
// ---------------------------------------------------------------------------

pub async fn set_table(state: &AppState, p: &Principal, project: &str, name: &str, key: &str, csv: &str) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    if !p.can_write(&proj.id) {
        return Err(ApiError::forbidden());
    }
    let name = name.trim();
    if !valid_ident(name) {
        return Err(ApiError::bad("table name must be 1 to 64 letters, digits, _ or -"));
    }
    let key = key.trim();
    if key_expr(key).is_none() {
        return Err(ApiError::bad(format!("key must be a dimension such as prop:plan_id, country or user_id, not `{key}`")));
    }
    let t = table_from_csv(csv).map_err(ApiError::bad)?;
    let count = sqlx::query("SELECT COUNT(*) AS n FROM lookup_tables WHERE project_id = $1 AND name != $2").bind(&proj.id).bind(name).fetch_one(&state.db).await?.i("n");
    if count >= MAX_TABLES {
        return Err(ApiError::bad(format!("a project holds at most {MAX_TABLES} lookup tables")));
    }
    let now = now_ms();
    sqlx::query(
        "INSERT INTO lookup_tables (id, project_id, name, key_dimension, columns, data, row_count, created_at, updated_at, updated_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8, $9) ON CONFLICT (project_id, name) DO UPDATE SET key_dimension = excluded.key_dimension, \
         columns = excluded.columns, data = excluded.data, row_count = excluded.row_count, updated_at = excluded.updated_at, updated_by = excluded.updated_by",
    )
    .bind(new_id())
    .bind(&proj.id)
    .bind(name)
    .bind(key)
    .bind(serde_json::to_string(&t.columns).map_err(anyhow::Error::from)?)
    .bind(serde_json::to_string(&t.rows).map_err(anyhow::Error::from)?)
    .bind(t.rows.len() as i64)
    .bind(now)
    .bind(p.label())
    .execute(&state.db)
    .await?;
    Ok(json!({
        "project": proj.slug, "name": name, "key": key, "columns": t.columns, "rows": t.rows.len(),
        "hint": format!("Use `lookup:{name}.{}` as a breakdown, group_by or filter dimension.", t.columns[0]),
    }))
}

pub async fn list_tables(state: &AppState, p: &Principal, project: &str) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    let rows = sqlx::query("SELECT name, key_dimension, columns, row_count, updated_at, updated_by FROM lookup_tables WHERE project_id = $1 ORDER BY name")
        .bind(&proj.id)
        .fetch_all(&state.db)
        .await?;
    let tables: Vec<Value> = rows
        .iter()
        .map(|r| {
            let cols: Vec<String> = serde_json::from_str(&r.s("columns")).unwrap_or_default();
            json!({"name": r.s("name"), "key": r.s("key_dimension"), "columns": cols, "rows": r.i("row_count"), "updated_at": iso_time(r.i("updated_at")), "updated_by": r.s("updated_by"),
                   "dimensions": cols.iter().map(|c| format!("lookup:{}.{c}", r.s("name"))).collect::<Vec<_>>()})
        })
        .collect();
    Ok(json!({"project": proj.slug, "lookup_tables": tables}))
}

pub async fn get_table(state: &AppState, p: &Principal, project: &str, name: &str, limit: Option<i64>) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    let (key, t) = load(state, &proj.id, name).await?;
    let limit = limit.unwrap_or(20).clamp(1, MAX_ROWS as i64) as usize;
    let sample: Vec<Value> = t
        .rows
        .iter()
        .take(limit)
        .map(|(k, vals)| {
            let mut m = serde_json::Map::new();
            m.insert("key".into(), json!(k));
            for (c, v) in t.columns.iter().zip(vals) {
                m.insert(c.clone(), json!(v));
            }
            Value::Object(m)
        })
        .collect();
    Ok(json!({"project": proj.slug, "name": name, "key": key, "columns": t.columns, "rows": t.rows.len(), "sample": sample}))
}

pub async fn delete_table(state: &AppState, p: &Principal, project: &str, name: &str) -> QResult<Value> {
    let proj = project_for(state, p, project).await?;
    if !p.can_write(&proj.id) {
        return Err(ApiError::forbidden());
    }
    let res = sqlx::query("DELETE FROM lookup_tables WHERE project_id = $1 AND name = $2").bind(&proj.id).bind(name).execute(&state.db).await?;
    if res.rows_affected() == 0 {
        return Err(ApiError::not_found("lookup table"));
    }
    Ok(json!({"deleted": name}))
}

// ---------------------------------------------------------------------------
// REST
// ---------------------------------------------------------------------------

type J = QResult<Json<Value>>;

pub fn router() -> Router<AppState> {
    Router::new().route("/api/v1/projects/{p}/lookup-tables", get(rest_list)).route(
        "/api/v1/projects/{p}/lookup-tables/{name}",
        get(rest_get).put(rest_put).delete(rest_delete).layer(DefaultBodyLimit::max(MAX_CSV_BYTES + 64 * 1024)),
    )
}

#[derive(Deserialize, Default)]
struct PutQuery {
    key: Option<String>,
}

#[derive(Deserialize)]
struct PutJson {
    key: String,
    csv: String,
}

async fn rest_list(State(s): State<AppState>, p: Principal, Path(project): Path<String>) -> J {
    Ok(Json(list_tables(&s, &p, &project).await?))
}

#[derive(Deserialize)]
struct GetQuery {
    limit: Option<i64>,
}

async fn rest_get(State(s): State<AppState>, p: Principal, Path((project, name)): Path<(String, String)>, Query(q): Query<GetQuery>) -> J {
    Ok(Json(get_table(&s, &p, &project, &name, q.limit).await?))
}

/// Body: raw CSV (`text/csv`, key in `?key=`) or JSON `{key, csv}`.
async fn rest_put(State(s): State<AppState>, p: Principal, Path((project, name)): Path<(String, String)>, Query(q): Query<PutQuery>, headers: HeaderMap, body: Bytes) -> J {
    let text = std::str::from_utf8(&body).map_err(|_| ApiError::bad("the CSV must be UTF-8"))?;
    let is_json = headers.get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|v| v.starts_with("application/json"));
    let (key, csv) = if is_json {
        let j: PutJson = serde_json::from_str(text).map_err(|e| ApiError::bad(format!("invalid JSON body: {e}")))?;
        (j.key, j.csv)
    } else {
        (q.key.ok_or_else(|| ApiError::bad("pass the key dimension as ?key=prop:plan_id (or send JSON {key, csv})"))?, text.to_string())
    };
    Ok(Json(set_table(&s, &p, &project, &name, &key, &csv).await?))
}

async fn rest_delete(State(s): State<AppState>, p: Principal, Path((project, name)): Path<(String, String)>) -> J {
    Ok(Json(delete_table(&s, &p, &project, &name).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_csv() {
        let rows = parse_csv("id,name\r\n1,\"Pro, yearly\"\n2,\"say \"\"hi\"\"\"\n\n3,\n").unwrap();
        assert_eq!(rows, vec![vec!["id", "name"], vec!["1", "Pro, yearly"], vec!["2", "say \"hi\""], vec!["3", ""]]);
        assert!(parse_csv("a,\"b").is_err());
    }

    #[test]
    fn builds_tables() {
        let t = table_from_csv("plan_id,tier,price\np1,pro,10\np2,free,0\n").unwrap();
        assert_eq!(t.columns, vec!["tier", "price"]);
        assert_eq!(t.rows["p2"], vec!["free", "0"]);
        assert!(table_from_csv("id\n1\n").is_err());
        assert!(table_from_csv("id,a\n1,x\n1,y\n").unwrap_err().contains("duplicate key"));
        assert!(table_from_csv("id,a\n1\n").unwrap_err().contains("fields"));
        assert!(table_from_csv("id,bad col\n1,x\n").is_err());
        assert!(key_expr("prop:plan_id").is_some() && key_expr("user_id").is_some() && key_expr("lookup:x.y").is_none());
    }
}
