//! 管理員帳號管理（只有超級管理員，而且要先重新輸入 TOTP）。
//! 新帳號與重設後都拿到一次性的初始密碼，第一次登入必須設定 TOTP 並改密碼。

use crate::audit;
use crate::auth::{random_bytes, Admin, Role};
use crate::error::{ApiError, ApiResult};
use crate::password;
use crate::AppState;
use axum::extract::{Path, State};
use axum::Json;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;

pub fn temp_password() -> String {
    // 20 個 base32 字元 ≈ 100 bits
    data_encoding::BASE32_NOPAD.encode(&random_bytes::<13>()).to_ascii_lowercase()[..20].to_string()
}

pub fn valid_username(u: &str) -> bool {
    (3..=32).contains(&u.len()) && u.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

pub async fn list(State(state): State<AppState>, me: Admin) -> ApiResult<Json<Value>> {
    me.require(Role::Super)?;
    let rows = sqlx::query(
        r"SELECT id, username, display_name, role::text AS role, disabled, must_change_pw, totp_enc IS NOT NULL AS has_totp,
                 locked_until, created_at, last_login_at,
                 (SELECT count(*) FROM admin.recovery_codes r WHERE r.user_id = u.id AND r.used_at IS NULL) AS recovery_left
            FROM admin.users u ORDER BY id",
    )
    .fetch_all(&state.pool)
    .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| json!({
            "id": r.get::<i32, _>("id"), "username": r.get::<String, _>("username"),
            "display_name": r.get::<Option<String>, _>("display_name"),
            "role": r.get::<String, _>("role"), "disabled": r.get::<bool, _>("disabled"),
            "must_change_password": r.get::<bool, _>("must_change_pw"), "has_totp": r.get::<bool, _>("has_totp"),
            "locked_until": r.get::<Option<DateTime<Utc>>, _>("locked_until"),
            "created_at": r.get::<DateTime<Utc>, _>("created_at"),
            "last_login_at": r.get::<Option<DateTime<Utc>>, _>("last_login_at"),
            "recovery_codes_left": r.get::<i64, _>("recovery_left"),
        }))
        .collect();
    Ok(Json(json!({ "items": items })))
}

#[derive(Deserialize)]
pub struct CreateReq {
    username: String,
    role: String,
}

pub async fn create(State(state): State<AppState>, me: Admin, Json(req): Json<CreateReq>) -> ApiResult<Json<Value>> {
    me.require(Role::Super)?;
    me.require_reauth()?;
    let username = req.username.trim().to_ascii_lowercase();
    if !valid_username(&username) {
        return Err(ApiError::BadRequest("帳號只能用 3～32 個小寫英數字或底線"));
    }
    let role = Role::parse(&req.role).ok_or(ApiError::BadRequest("角色錯誤"))?;
    let pw = temp_password();
    let h = password::hash(pw.clone()).await?;
    let mut tx = state.pool.begin().await?;
    let id: Option<i32> = sqlx::query_scalar(
        r"INSERT INTO admin.users (username, password_hash, role) VALUES ($1, $2, $3::admin.role)
          ON CONFLICT (username) DO NOTHING RETURNING id",
    )
    .bind(&username)
    .bind(h)
    .bind(role.as_str())
    .fetch_optional(&mut *tx)
    .await?;
    let Some(id) = id else { return Err(ApiError::Conflict("帳號已存在")) };
    audit::log(&mut *tx, &me.actor(), "admin_created", Some("admin"), Some(id.to_string()),
        json!({ "username": username, "role": role.as_str() })).await?;
    tx.commit().await?;
    Ok(Json(json!({ "id": id, "username": username, "temporary_password": pw })))
}

#[derive(Deserialize)]
pub struct UpdateReq {
    role: Option<String>,
    disabled: Option<bool>,
}

pub async fn update(
    State(state): State<AppState>,
    me: Admin,
    Path(id): Path<i32>,
    Json(req): Json<UpdateReq>,
) -> ApiResult<Json<Value>> {
    me.require(Role::Super)?;
    me.require_reauth()?;
    if id == me.id {
        return Err(ApiError::BadRequest("不能修改自己的角色或停用自己"));
    }
    let role = match req.role.as_deref() {
        Some(r) => Some(Role::parse(r).ok_or(ApiError::BadRequest("角色錯誤"))?),
        None => None,
    };
    let mut tx = state.pool.begin().await?;
    // 序列化管理員異動，避免兩個請求同時把最後的超級管理員拿掉
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('pintt.admin.users'))").execute(&mut *tx).await?;
    let n = sqlx::query(
        r"UPDATE admin.users
             SET role = coalesce($2::admin.role, role), disabled = coalesce($3, disabled)
           WHERE id = $1",
    )
    .bind(id)
    .bind(role.map(Role::as_str))
    .bind(req.disabled)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(ApiError::NotFound);
    }
    let supers: i64 =
        sqlx::query_scalar("SELECT count(*) FROM admin.users WHERE role = 'super' AND NOT disabled")
            .fetch_one(&mut *tx)
            .await?;
    if supers == 0 {
        return Err(ApiError::Conflict("至少要保留一位啟用中的超級管理員"));
    }
    if req.disabled == Some(true) || role.is_some() {
        // 角色變動或停用：該帳號所有登入立即失效
        sqlx::query("DELETE FROM admin.sessions WHERE user_id = $1").bind(id).execute(&mut *tx).await?;
    }
    audit::log(&mut *tx, &me.actor(), "admin_updated", Some("admin"), Some(id.to_string()),
        json!({ "role": role.map(Role::as_str), "disabled": req.disabled })).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}

/// 重設：新的初始密碼、清掉 TOTP 與復原碼、登出所有裝置。
pub async fn reset(State(state): State<AppState>, me: Admin, Path(id): Path<i32>) -> ApiResult<Json<Value>> {
    me.require(Role::Super)?;
    me.require_reauth()?;
    if id == me.id {
        return Err(ApiError::BadRequest("不能重設自己"));
    }
    let pw = temp_password();
    let h = password::hash(pw.clone()).await?;
    let mut tx = state.pool.begin().await?;
    let n = sqlx::query(
        r"UPDATE admin.users
             SET password_hash = $2, must_change_pw = true, totp_enc = NULL, totp_last_step = 0,
                 failed_logins = 0, locked_until = NULL
           WHERE id = $1",
    )
    .bind(id)
    .bind(h)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(ApiError::NotFound);
    }
    sqlx::query("DELETE FROM admin.recovery_codes WHERE user_id = $1").bind(id).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM admin.sessions WHERE user_id = $1").bind(id).execute(&mut *tx).await?;
    audit::log(&mut *tx, &me.actor(), "admin_reset", Some("admin"), Some(id.to_string()), json!({})).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true, "temporary_password": pw })))
}

/// 第一位超級管理員（命令列）。只有在還沒有任何超級管理員時才能用。
pub async fn bootstrap(pool: &sqlx::PgPool, username: &str) -> anyhow::Result<String> {
    let username = username.trim().to_ascii_lowercase();
    anyhow::ensure!(valid_username(&username), "帳號只能用 3～32 個小寫英數字或底線");
    let pw = temp_password();
    let h = password::hash(pw.clone()).await?;
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('pintt.admin.users'))").execute(&mut *tx).await?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM admin.users WHERE role = 'super')")
        .fetch_one(&mut *tx)
        .await?;
    anyhow::ensure!(!exists, "已經有超級管理員，請從後台新增帳號");
    let id: i32 = sqlx::query_scalar(
        "INSERT INTO admin.users (username, password_hash, role) VALUES ($1, $2, 'super') RETURNING id",
    )
    .bind(&username)
    .bind(h)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        r"INSERT INTO admin.audit_log (id, at, prev_hash, hash, action, target_type, target_id, detail)
          VALUES (0, now(), '\x', '\x', 'admin_bootstrap', 'admin', $1, $2::jsonb)",
    )
    .bind(id.to_string())
    .bind(json!({ "username": username }).to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(pw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usernames_and_temp_pw() {
        assert!(valid_username("alice"));
        assert!(!valid_username("Alice"));
        assert!(!valid_username("ab"));
        assert!(!valid_username("a-b-c"));
        let p = temp_password();
        assert_eq!(p.len(), 20);
        assert_ne!(p, temp_password());
    }
}
