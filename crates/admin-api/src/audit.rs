//! 稽核紀錄。雜湊鏈由資料庫觸發器計算（admin.audit_chain），程式這邊只負責寫入。

use crate::auth::{Admin, Role};
use crate::error::ApiResult;
use crate::AppState;
use axum::extract::{Query, State};
use axum::Json;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgExecutor, Row};
use std::net::IpAddr;

pub struct Actor<'a> {
    pub id: i32,
    pub name: &'a str,
    pub ip: Option<IpAddr>,
}

async fn insert<'e>(
    ex: impl PgExecutor<'e>,
    actor: Option<&Actor<'_>>,
    ip: Option<IpAddr>,
    action: &str,
    target_type: Option<&str>,
    target_id: Option<String>,
    detail: Value,
) -> ApiResult<()> {
    sqlx::query(
        r"INSERT INTO admin.audit_log (id, at, prev_hash, hash, actor_id, actor_name, action, target_type, target_id, detail, ip)
          VALUES (0, now(), '\x', '\x', $1, $2, $3, $4, $5, $6::jsonb, $7::inet)",
    )
    .bind(actor.map(|a| a.id))
    .bind(actor.map(|a| a.name))
    .bind(action)
    .bind(target_type)
    .bind(target_id)
    .bind(detail.to_string())
    .bind(ip.map(|i| i.to_string()))
    .execute(ex)
    .await?;
    Ok(())
}

pub async fn log<'e>(
    ex: impl PgExecutor<'e>,
    actor: &Actor<'_>,
    action: &str,
    target_type: Option<&str>,
    target_id: Option<String>,
    detail: Value,
) -> ApiResult<()> {
    insert(ex, Some(actor), actor.ip, action, target_type, target_id, detail).await
}

/// 還沒登入的事件（例如登入失敗）
pub async fn log_anon<'e>(ex: impl PgExecutor<'e>, action: &str, detail: Value, ip: Option<IpAddr>) -> ApiResult<()> {
    insert(ex, None, ip, action, None, None, detail).await
}

#[derive(Deserialize)]
pub struct ListQuery {
    before_id: Option<i64>,
    limit: Option<i64>,
    action: Option<String>,
}

#[derive(Serialize)]
struct Entry {
    id: i64,
    at: DateTime<Utc>,
    actor_name: Option<String>,
    action: String,
    target_type: Option<String>,
    target_id: Option<String>,
    detail: Value,
    ip: Option<String>,
}

pub async fn list(State(state): State<AppState>, me: Admin, Query(q): Query<ListQuery>) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let rows = sqlx::query(
        r"SELECT id, at, actor_name, action, target_type, target_id, detail::text AS detail, host(ip) AS ip
            FROM admin.audit_log
           WHERE ($1::bigint IS NULL OR id < $1) AND ($2::text IS NULL OR action = $2)
           ORDER BY id DESC LIMIT $3",
    )
    .bind(q.before_id)
    .bind(q.action)
    .bind(limit)
    .fetch_all(&state.pool)
    .await?;
    let entries: Vec<Entry> = rows
        .into_iter()
        .map(|r| Entry {
            id: r.get("id"),
            at: r.get("at"),
            actor_name: r.get("actor_name"),
            action: r.get("action"),
            target_type: r.get("target_type"),
            target_id: r.get("target_id"),
            detail: serde_json::from_str(&r.get::<String, _>("detail")).unwrap_or(Value::Null),
            ip: r.get("ip"),
        })
        .collect();
    Ok(Json(json!({ "entries": entries })))
}

pub async fn verify(State(state): State<AppState>, me: Admin) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let bad: Option<i64> = sqlx::query_scalar("SELECT admin.audit_verify()").fetch_one(&state.pool).await?;
    let (count, last): (i64, Option<Vec<u8>>) =
        sqlx::query_as("SELECT count(*), (SELECT hash FROM admin.audit_log ORDER BY id DESC LIMIT 1) FROM admin.audit_log")
            .fetch_one(&state.pool)
            .await?;
    audit_self(&state, &me, "audit_verified", json!({ "ok": bad.is_none() })).await?;
    Ok(Json(json!({
        "ok": bad.is_none(),
        "first_bad_id": bad,
        "entries": count,
        "head_hash": last.map(hex::encode),
    })))
}

async fn audit_self(state: &AppState, me: &Admin, action: &str, detail: Value) -> ApiResult<()> {
    log(&state.pool, &me.actor(), action, None, None, detail).await
}
