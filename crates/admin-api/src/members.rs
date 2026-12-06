//! 後台的會員管理：列表、查看（含登入事件、同 IP 註冊的其他帳號）、封鎖／解除、調整權限。
//! 後台讀不到會員的密碼雜湊、TOTP 金鑰，也沒有 Email（資料庫本來就只存雜湊）。

use crate::audit;
use crate::auth::{Admin, Role};
use crate::error::{ApiError, ApiResult};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::Json;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sqlx::Row;

const PERMS: &[&str] = &["alive_new", "alive_old", "del_expired", "del_self", "del_mod", "del_unknown", "images", "board"];

fn row_json(r: &sqlx::postgres::PgRow) -> Value {
    let mut perms = Map::new();
    for p in PERMS {
        perms.insert((*p).into(), json!(r.get::<bool, _>(format!("perm_{p}").as_str())));
    }
    json!({
        "id": r.get::<i64, _>("id"),
        "username": r.get::<String, _>("username"),
        "status": r.get::<String, _>("status"),
        "email_verified": r.get::<Option<DateTime<Utc>>, _>("email_verified_at").is_some(),
        "blocked_reason": r.get::<Option<String>, _>("blocked_reason"),
        "blocked_at": r.get::<Option<DateTime<Utc>>, _>("blocked_at"),
        "created_at": r.get::<DateTime<Utc>, _>("created_at"),
        "last_login_at": r.get::<Option<DateTime<Utc>>, _>("last_login_at"),
        "failed_logins": r.get::<i16, _>("failed_logins"),
        "locked_until": r.get::<Option<DateTime<Utc>>, _>("locked_until"),
        "same_ip_accounts": r.get::<i64, _>("same_ip"),
        "perms": perms,
    })
}

// 巨集：sqlx 只接受編譯期字串（concat! 可以）
macro_rules! member_select { () => { r"SELECT a.id, a.username, a.status, a.email_verified_at, a.blocked_reason, a.blocked_at, a.created_at,
        a.last_login_at, a.failed_logins, a.locked_until,
        a.perm_alive_new, a.perm_alive_old, a.perm_del_expired, a.perm_del_self, a.perm_del_mod, a.perm_del_unknown,
        a.perm_images, a.perm_board,
        (SELECT count(*) FROM members.accounts b WHERE b.signup_ip_hash = a.signup_ip_hash AND b.id <> a.id) AS same_ip
   FROM members.accounts a" } }

#[derive(Deserialize)]
pub struct ListQuery {
    q: Option<String>,
    status: Option<String>,
    offset: Option<i64>,
}

pub async fn list(State(state): State<AppState>, me: Admin, Query(q): Query<ListQuery>) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let text = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| format!("%{}%", s.to_ascii_lowercase().replace(['%', '_', '\\'], "")));
    let rows = sqlx::query(concat!(
        member_select!(),
        " WHERE ($1::text IS NULL OR a.username LIKE $1) AND ($2::text IS NULL OR a.status = $2) ORDER BY a.created_at DESC LIMIT 100 OFFSET $3"
    ))
    .bind(text)
    .bind(q.status.as_deref().filter(|s| !s.is_empty()))
    .bind(q.offset.unwrap_or(0).clamp(0, 100_000))
    .fetch_all(&state.pool)
    .await?;
    let stats = sqlx::query(
        r"SELECT count(*) AS total, count(*) FILTER (WHERE status = 'active') AS active,
                 count(*) FILTER (WHERE status = 'blocked') AS blocked,
                 count(*) FILTER (WHERE created_at > now() - interval '24 hours') AS new_24h
            FROM members.accounts",
    )
    .fetch_one(&state.pool)
    .await?;
    Ok(Json(json!({
        "items": rows.iter().map(row_json).collect::<Vec<_>>(),
        "stats": { "total": stats.get::<i64, _>("total"), "active": stats.get::<i64, _>("active"),
                   "blocked": stats.get::<i64, _>("blocked"), "new_24h": stats.get::<i64, _>("new_24h") },
    })))
}

pub async fn get(State(state): State<AppState>, me: Admin, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let Some(r) = sqlx::query(concat!(member_select!(), " WHERE a.id = $1")).bind(id).fetch_optional(&state.pool).await? else {
        return Err(ApiError::NotFound);
    };
    let events: Vec<Value> = sqlx::query(
        r"SELECT at, kind, detail, encode(substr(ip_hash, 1, 4), 'hex') AS ip_tag FROM members.events
           WHERE member_id = $1 ORDER BY at DESC LIMIT 100",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|e| json!({ "at": e.get::<DateTime<Utc>, _>("at"), "kind": e.get::<String, _>("kind"),
                     "detail": e.get::<sqlx::types::Json<Value>, _>("detail").0, "ip_tag": e.get::<Option<String>, _>("ip_tag") }))
    .collect();
    let same_ip: Vec<Value> = sqlx::query(
        r"SELECT b.id, b.username, b.status FROM members.accounts a JOIN members.accounts b
              ON b.signup_ip_hash = a.signup_ip_hash AND b.id <> a.id WHERE a.id = $1 ORDER BY b.id LIMIT 50",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|b| json!({ "id": b.get::<i64, _>("id"), "username": b.get::<String, _>("username"), "status": b.get::<String, _>("status") }))
    .collect();
    let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM members.sessions WHERE member_id = $1 AND stage = 'full'")
        .bind(id)
        .fetch_one(&state.pool)
        .await?;
    let mut v = row_json(&r);
    v["events"] = json!(events);
    v["same_ip"] = json!(same_ip);
    v["sessions"] = json!(sessions);
    Ok(Json(v))
}

#[derive(Deserialize)]
pub struct UpdateReq {
    /// "active" 或 "blocked"
    status: Option<String>,
    reason: Option<String>,
    perms: Option<Map<String, Value>>,
}

pub async fn update(State(state): State<AppState>, me: Admin, Path(id): Path<i64>, Json(req): Json<UpdateReq>) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    let reason = req.reason.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if reason.is_some_and(|r| r.chars().count() > 500) {
        return Err(ApiError::BadRequest("原因最多 500 字"));
    }
    let mut tx = state.pool.begin().await?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM members.accounts WHERE id = $1)").bind(id).fetch_one(&mut *tx).await?;
    if !exists {
        return Err(ApiError::NotFound);
    }
    let mut changes = Map::new();
    match req.status.as_deref() {
        Some("blocked") => {
            let Some(reason) = reason else { return Err(ApiError::BadRequest("封鎖要填原因")) };
            sqlx::query("UPDATE members.accounts SET status = 'blocked', blocked_reason = $2, blocked_at = now(), blocked_by = $3 WHERE id = $1")
                .bind(id)
                .bind(reason)
                .bind(me.id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM members.sessions WHERE member_id = $1").bind(id).execute(&mut *tx).await?;
            changes.insert("status".into(), json!("blocked"));
        }
        Some("active") => {
            // 解除封鎖：還沒設定 TOTP 的帳號會在下次登入時設定（此時仍標 active 也無妨，登入流程會要求設定）
            sqlx::query("UPDATE members.accounts SET status = 'active', blocked_reason = NULL, blocked_at = NULL, blocked_by = NULL, failed_logins = 0, locked_until = NULL WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            changes.insert("status".into(), json!("active"));
        }
        Some(_) => return Err(ApiError::BadRequest("狀態只能是 active 或 blocked")),
        None => {}
    }
    if let Some(p) = &req.perms {
        for (k, v) in p {
            let Some(name) = PERMS.iter().find(|x| **x == k.as_str()) else { return Err(ApiError::BadRequest("未知的權限")) };
            let Some(on) = v.as_bool() else { return Err(ApiError::BadRequest("權限值必須是 true/false")) };
            // 欄位名稱來自固定清單，不是使用者輸入；sqlx 要求靜態 SQL，所以逐一對應
            let sql = match *name {
                "alive_new" => "UPDATE members.accounts SET perm_alive_new = $2 WHERE id = $1",
                "alive_old" => "UPDATE members.accounts SET perm_alive_old = $2 WHERE id = $1",
                "del_expired" => "UPDATE members.accounts SET perm_del_expired = $2 WHERE id = $1",
                "del_self" => "UPDATE members.accounts SET perm_del_self = $2 WHERE id = $1",
                "del_mod" => "UPDATE members.accounts SET perm_del_mod = $2 WHERE id = $1",
                "del_unknown" => "UPDATE members.accounts SET perm_del_unknown = $2 WHERE id = $1",
                "images" => "UPDATE members.accounts SET perm_images = $2 WHERE id = $1",
                _ => "UPDATE members.accounts SET perm_board = $2 WHERE id = $1",
            };
            sqlx::query(sql).bind(id).bind(on).execute(&mut *tx).await?;
            changes.insert(format!("perm_{name}"), json!(on));
        }
    }
    sqlx::query("INSERT INTO members.events (member_id, kind, detail) VALUES ($1, 'admin_update', $2)")
        .bind(id)
        .bind(sqlx::types::Json(json!({ "by": me.username, "changes": changes, "reason": reason })))
        .execute(&mut *tx)
        .await?;
    audit::log(&mut *tx, &me.actor(), "member_updated", Some("member"), Some(id.to_string()),
        json!({ "changes": changes, "reason": reason })).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}
