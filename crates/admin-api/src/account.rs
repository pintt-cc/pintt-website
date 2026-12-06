//! 自己的帳戶：基本資料、顯示名稱、復原碼重發、登入中的裝置。改密碼在 auth::change_password。

use crate::audit;
use crate::auth::{issue_recovery_codes, Admin};
use crate::error::{ApiError, ApiResult};
use crate::AppState;
use axum::extract::State;
use axum::Json;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;

pub async fn get(State(state): State<AppState>, me: Admin) -> ApiResult<Json<Value>> {
    let u = sqlx::query(
        r"SELECT username, display_name, role::text AS role, created_at, last_login_at,
                 (SELECT count(*) FROM admin.recovery_codes c WHERE c.user_id = u.id AND c.used_at IS NULL) AS codes_left
            FROM admin.users u WHERE id = $1",
    )
    .bind(me.id)
    .fetch_one(&state.pool)
    .await?;
    let sessions: Vec<Value> = sqlx::query(
        r"SELECT token_hash, created_at, last_seen_at, host(ip) AS ip, user_agent
            FROM admin.sessions WHERE user_id = $1 AND stage = 'full' ORDER BY last_seen_at DESC",
    )
    .bind(me.id)
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .map(|r| json!({
        "current": r.get::<Vec<u8>, _>("token_hash") == me.token_hash,
        "created_at": r.get::<DateTime<Utc>, _>("created_at"),
        "last_seen_at": r.get::<DateTime<Utc>, _>("last_seen_at"),
        "ip": r.get::<Option<String>, _>("ip"),
        "user_agent": r.get::<Option<String>, _>("user_agent"),
    }))
    .collect();
    Ok(Json(json!({
        "username": u.get::<String, _>("username"),
        "display_name": u.get::<Option<String>, _>("display_name"),
        "role": u.get::<String, _>("role"),
        "created_at": u.get::<DateTime<Utc>, _>("created_at"),
        "last_login_at": u.get::<Option<DateTime<Utc>>, _>("last_login_at"),
        "recovery_codes_left": u.get::<i64, _>("codes_left"),
        "sessions": sessions,
    })))
}

#[derive(Deserialize)]
pub struct UpdateReq {
    display_name: Option<String>,
}

pub async fn update(State(state): State<AppState>, me: Admin, Json(req): Json<UpdateReq>) -> ApiResult<Json<Value>> {
    let name = req.display_name.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if name.is_some_and(|n| n.chars().count() > 32 || n.chars().any(char::is_control)) {
        return Err(ApiError::BadRequest("顯示名稱最多 32 字"));
    }
    let mut tx = state.pool.begin().await?;
    sqlx::query("UPDATE admin.users SET display_name = $2 WHERE id = $1")
        .bind(me.id)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    audit::log(&mut *tx, &me.actor(), "account_updated", None, None, json!({ "display_name": name })).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}

/// 重發 10 組復原碼（舊的全部作廢）。要先重新輸入 TOTP。
pub async fn regenerate_codes(State(state): State<AppState>, me: Admin) -> ApiResult<Json<Value>> {
    me.require_reauth()?;
    let mut tx = state.pool.begin().await?;
    let codes = issue_recovery_codes(&mut tx, me.id).await?;
    audit::log(&mut *tx, &me.actor(), "recovery_codes_regenerated", None, None, json!({})).await?;
    tx.commit().await?;
    Ok(Json(json!({ "recovery_codes": codes })))
}

/// 登出其他所有裝置
pub async fn logout_others(State(state): State<AppState>, me: Admin) -> ApiResult<Json<Value>> {
    let mut tx = state.pool.begin().await?;
    let n = sqlx::query("DELETE FROM admin.sessions WHERE user_id = $1 AND token_hash <> $2")
        .bind(me.id)
        .bind(&me.token_hash)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    audit::log(&mut *tx, &me.actor(), "sessions_revoked", None, None, json!({ "count": n })).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true, "count": n })))
}
