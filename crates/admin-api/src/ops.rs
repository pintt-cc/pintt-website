//! 維運：主機與容器狀態、日誌、重啟 pintt 服務、通知紀錄與設定、異常警報。
//! 主機與 Docker 的操作都透過維運代理（admin-api 本身碰不到 Docker）。

#[path = "../../ops-agent/src/proto.rs"]
#[allow(dead_code)]
mod proto;
#[path = "../../ops-agent/src/client.rs"]
mod client;

use crate::audit;
use crate::auth::{Admin, Role};
use crate::error::{ApiError, ApiResult};
use crate::AppState;
use axum::extract::{Query, State};
use axum::Json;
use chrono::{DateTime, Utc};
use pintt_common::notify::{enqueue, secret_aad, NTFY_TOKEN_KEY};
use proto::{Request, Response};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use std::time::Duration;

async fn call(state: &AppState, req: Request, secs: u64) -> anyhow::Result<Response> {
    client::call(&state.cfg.agent_socket, &req, Duration::from_secs(secs)).await
}

/// 主機、容器、警報（Dashboard 用）
pub async fn status(State(state): State<AppState>, me: Admin) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let (host, containers) = tokio::join!(call(&state, Request::Host, 15), call(&state, Request::Containers, 20));
    let mut errors = Vec::new();
    let host = match host {
        Ok(Response::Host(h)) => Some(h),
        Ok(_) => None,
        Err(e) => {
            errors.push(format!("{e:#}"));
            None
        }
    };
    let containers = match containers {
        Ok(Response::Containers { items }) => Some(items),
        Ok(_) => None,
        Err(e) => {
            errors.push(format!("{e:#}"));
            None
        }
    };
    let alerts: Vec<Value> = sqlx::query("SELECT key, firing, since, last_sent_at, detail, checked_at FROM ops.alerts ORDER BY firing DESC, key")
        .fetch_all(&state.pool)
        .await?
        .into_iter()
        .map(|r| json!({
            "key": r.get::<String, _>("key"), "firing": r.get::<bool, _>("firing"),
            "since": r.get::<DateTime<Utc>, _>("since"), "last_sent_at": r.get::<Option<DateTime<Utc>>, _>("last_sent_at"),
            "detail": r.get::<Option<String>, _>("detail"), "checked_at": r.get::<DateTime<Utc>, _>("checked_at"),
        }))
        .collect();
    Ok(Json(json!({ "host": host, "containers": containers, "alerts": alerts, "errors": errors, "generated_at": Utc::now() })))
}

#[derive(Deserialize)]
pub struct ServiceReq {
    service: String,
}

/// 重啟 pintt 的服務（只限維運代理的白名單）。超級管理員、要重新驗證。
pub async fn restart(State(state): State<AppState>, me: Admin, Json(req): Json<ServiceReq>) -> ApiResult<Json<Value>> {
    me.require(Role::Super)?;
    me.require_reauth()?;
    if !req.service.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') || req.service.len() > 32 {
        return Err(ApiError::BadRequest("服務名稱錯誤"));
    }
    // 先記錄再重啟（重啟的可能就是 admin-api 自己）
    let mut tx = state.pool.begin().await?;
    audit::log(&mut *tx, &me.actor(), "service_restart", Some("service"), Some(req.service.clone()), json!({})).await?;
    if state.live.get().bool("notify.event.service_restart") {
        enqueue(&mut *tx, "event", "event.service_restart", &format!("🔄 重啟 {}", req.service),
            &format!("{} 從後台重啟了 {}", me.username, req.service), 3, &["arrows_counterclockwise"]).await?;
    }
    tx.commit().await?;
    match call(&state, Request::Restart { service: req.service.clone() }, 60).await {
        Ok(_) => Ok(Json(json!({ "ok": true }))),
        Err(e) => {
            audit::log(&state.pool, &me.actor(), "service_restart_failed", Some("service"), Some(req.service),
                json!({ "error": format!("{e:#}") })).await?;
            Err(ApiError::BadRequestOwned(format!("{e:#}")))
        }
    }
}

#[derive(Deserialize)]
pub struct LogsQuery {
    service: String,
    lines: Option<u32>,
}

pub async fn logs(State(state): State<AppState>, me: Admin, Query(q): Query<LogsQuery>) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    if !q.service.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') || q.service.len() > 32 {
        return Err(ApiError::BadRequest("服務名稱錯誤"));
    }
    let lines = q.lines.unwrap_or(200).clamp(10, 2000);
    match call(&state, Request::Logs { service: q.service.clone(), lines }, 20).await {
        Ok(Response::Logs { text, .. }) => Ok(Json(json!({ "service": q.service, "text": text }))),
        Ok(_) => Err(ApiError::BadRequest("維運代理回應錯誤")),
        Err(e) => Err(ApiError::BadRequestOwned(format!("{e:#}"))),
    }
}

// ---------- 通知 ----------

#[derive(Deserialize)]
pub struct ListQuery {
    limit: Option<i64>,
}

pub async fn notifications(State(state): State<AppState>, me: Admin, Query(q): Query<ListQuery>) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let items: Vec<Value> = sqlx::query(
        r"SELECT id, created_at, source, kind, title, message, priority, sent_at, attempts, last_error, gave_up
            FROM ops.notifications ORDER BY id DESC LIMIT $1",
    )
    .bind(q.limit.unwrap_or(100).clamp(1, 500))
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .map(|r| json!({
        "id": r.get::<i64, _>("id"), "created_at": r.get::<DateTime<Utc>, _>("created_at"),
        "source": r.get::<String, _>("source"), "kind": r.get::<String, _>("kind"),
        "title": r.get::<String, _>("title"), "message": r.get::<String, _>("message"),
        "priority": r.get::<i16, _>("priority"), "sent_at": r.get::<Option<DateTime<Utc>>, _>("sent_at"),
        "attempts": r.get::<i16, _>("attempts"), "last_error": r.get::<Option<String>, _>("last_error"),
        "gave_up": r.get::<bool, _>("gave_up"),
    }))
    .collect();
    let token = sqlx::query("SELECT updated_at, u.username FROM config.secrets s LEFT JOIN admin.users u ON u.id = s.updated_by WHERE key = $1")
        .bind(NTFY_TOKEN_KEY)
        .fetch_optional(&state.pool)
        .await?
        .map(|r| json!({ "updated_at": r.get::<DateTime<Utc>, _>("updated_at"), "updated_by": r.get::<Option<String>, _>("username") }));
    Ok(Json(json!({ "items": items, "ntfy_token": token })))
}

pub async fn test_notification(State(state): State<AppState>, me: Admin) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    if !state.limiter.check(&format!("notify-test:{}", me.id), 5, Duration::from_secs(300)) {
        return Err(ApiError::TooMany);
    }
    enqueue(&state.pool, "test", "test", "🔔 PinTT 測試通知", &format!("{} 從後台送出的測試通知", me.username), 3, &["bell"])
        .await?;
    Ok(Json(json!({ "ok": true })))
}

/// 後台可以設定的第三方憑證（只能寫、不能讀回）
const SECRET_KEYS: &[&str] =
    &[NTFY_TOKEN_KEY, "r2.access_key_id", "r2.secret_access_key", "resend.api_key", "turnstile.secret_key", "offsite.username", "offsite.password", "mail.password"];

#[derive(Deserialize)]
pub struct TokenReq {
    /// null 或空字串 = 刪除
    token: Option<String>,
}

pub async fn set_ntfy_token(state: State<AppState>, me: Admin, req: Json<TokenReq>) -> ApiResult<Json<Value>> {
    set_secret_inner(state, me, NTFY_TOKEN_KEY, req).await
}

pub async fn set_secret(
    state: State<AppState>,
    me: Admin,
    axum::extract::Path(key): axum::extract::Path<String>,
    req: Json<TokenReq>,
) -> ApiResult<Json<Value>> {
    let Some(k) = SECRET_KEYS.iter().find(|k| **k == key) else { return Err(ApiError::NotFound) };
    set_secret_inner(state, me, k, req).await
}

/// 加密後存進資料庫，之後後台只看得到「已設定」與時間，讀不回內容。
async fn set_secret_inner(State(state): State<AppState>, me: Admin, key: &'static str, Json(req): Json<TokenReq>) -> ApiResult<Json<Value>> {
    me.require(Role::Super)?;
    me.require_reauth()?;
    let token = req.token.as_deref().map(str::trim).filter(|t| !t.is_empty());
    if token.is_some_and(|t| t.len() > 200 || !t.chars().all(|c| c.is_ascii_graphic())) {
        return Err(ApiError::BadRequest("格式錯誤"));
    }
    if let Some(t) = token {
        r2_key_format(key, t)?;
    }
    let mut tx = state.pool.begin().await?;
    sqlx::query("DELETE FROM config.secrets WHERE key = $1").bind(key).execute(&mut *tx).await?;
    if let Some(t) = token {
        let enc = state.secrets_cipher.seal_aad(t.as_bytes(), &secret_aad(key))?;
        sqlx::query("INSERT INTO config.secrets (key, value_enc, updated_by) VALUES ($1, $2, $3)")
            .bind(key)
            .bind(enc)
            .bind(me.id)
            .execute(&mut *tx)
            .await?;
    }
    audit::log(&mut *tx, &me.actor(), if token.is_some() { "secret_set" } else { "secret_deleted" },
        Some("secret"), Some(key.into()), json!({})).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}

/// R2 的 Access Key ID 是 32 碼、Secret Access Key 是 64 碼（都是十六進位）。
/// 建立 token 時畫面會同時列出 Token value、兩把金鑰，最常見的錯是貼錯欄。
fn r2_key_format(key: &str, t: &str) -> ApiResult<()> {
    let hex = t.chars().all(|c| c.is_ascii_hexdigit());
    match key {
        "r2.access_key_id" if !(hex && t.len() == 32) => Err(ApiError::BadRequest(if hex && t.len() == 64 {
            "這是 Secret Access Key（64 碼），Access Key ID 是 32 碼那一串"
        } else {
            "Access Key ID 應為 32 碼英數字；請確認不是貼到 Token value"
        })),
        "r2.secret_access_key" if !(hex && t.len() == 64) => Err(ApiError::BadRequest(if hex && t.len() == 32 {
            "這是 Access Key ID（32 碼），Secret Access Key 是 64 碼那一串"
        } else {
            "Secret Access Key 應為 64 碼英數字；請確認不是貼到 Token value"
        })),
        _ => Ok(()),
    }
}

/// 圖片儲存狀況：各後端的張數與大小、R2 金鑰是否已設定
pub async fn storage(State(state): State<AppState>, me: Admin) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let by: Vec<Value> = sqlx::query(
        "SELECT storage, count(*) AS n, coalesce(sum(bytes), 0)::bigint AS b FROM archive.images GROUP BY 1 ORDER BY 1",
    )
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| json!({ "storage": r.get::<String, _>("storage"), "count": r.get::<i64, _>("n"), "bytes": r.get::<i64, _>("b") }))
    .collect();
    let secrets: serde_json::Map<String, Value> = sqlx::query(
        "SELECT s.key, s.updated_at, u.username FROM config.secrets s LEFT JOIN admin.users u ON u.id = s.updated_by WHERE s.key NOT LIKE 'notify.%'",
    )
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| (r.get::<String, _>("key"), json!({ "updated_at": r.get::<DateTime<Utc>, _>("updated_at"), "updated_by": r.get::<Option<String>, _>("username") })))
    .collect();
    let r2 = component_status(&state.pool, "r2").await?;
    let backup = component_status(&state.pool, "backup").await?;
    let offsite = component_status(&state.pool, "offsite").await?;
    let (off_n, off_b): (i64, i64) =
        sqlx::query_as("SELECT count(*), coalesce(sum(bytes), 0)::bigint FROM ops.offsite_images WHERE gone_at IS NULL").fetch_one(&state.pool).await?;
    let (packs_n, packs_b, packed_n): (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM ops.image_packs), (SELECT coalesce(sum(bytes), 0)::bigint FROM ops.image_packs),
                (SELECT count(*) FROM ops.offsite_images WHERE pack_id IS NOT NULL AND gone_at IS NULL)",
    )
    .fetch_one(&state.pool)
    .await?;
    let (restore_wait, restore_cached, restore_failed): (i64, i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE done_at IS NULL AND error IS NULL), count(*) FILTER (WHERE done_at IS NOT NULL),
                count(*) FILTER (WHERE error IS NOT NULL) FROM ops.image_restores",
    )
    .fetch_one(&state.pool)
    .await?;
    let backups: Vec<Value> = sqlx::query(
        r"SELECT name, target, trigger, started_at, finished_at, bytes, parts, error, deleted_at,
                 offsite_at, offsite_deleted_at, offsite_error
            FROM ops.backups ORDER BY started_at DESC LIMIT 30",
    )
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| json!({
        "name": r.get::<String, _>("name"), "target": r.get::<String, _>("target"), "trigger": r.get::<String, _>("trigger"),
        "started_at": r.get::<DateTime<Utc>, _>("started_at"), "finished_at": r.get::<Option<DateTime<Utc>>, _>("finished_at"),
        "bytes": r.get::<Option<i64>, _>("bytes"), "parts": r.get::<Option<i32>, _>("parts"),
        "error": r.get::<Option<String>, _>("error"), "deleted_at": r.get::<Option<DateTime<Utc>>, _>("deleted_at"),
        "offsite_at": r.get::<Option<DateTime<Utc>>, _>("offsite_at"),
        "offsite_deleted_at": r.get::<Option<DateTime<Utc>>, _>("offsite_deleted_at"),
        "offsite_error": r.get::<Option<String>, _>("offsite_error"),
    }))
    .collect();
    let db_bytes: i64 = sqlx::query_scalar("SELECT pg_database_size(current_database())").fetch_one(&state.pool).await?;
    let s = state.live.get();
    let settings = json!({
        "r2_account_id": s.text("imager.r2.account_id"), "r2_bucket": s.text("imager.r2.bucket"),
        "images_r2": s.bool("imager.r2.enabled"), "images_migrate": s.bool("imager.r2.migrate_local"),
        "migrate_min_free_gb": s.int("imager.migrate_min_free_gb"),
        "backup_enabled": s.bool("backup.enabled"), "backup_r2": s.bool("backup.r2"),
        "backup_hour": s.int("backup.hour"), "backup_keep": s.int("backup.keep"),
        "offsite_enabled": s.bool("offsite.enabled"), "offsite_url": s.text("offsite.url"),
        "offsite_folder": s.text("offsite.folder"), "offsite_images": s.bool("offsite.images"),
        "offsite_keep": s.int("offsite.keep"), "local_keep_days": s.int("imager.local_keep_days"),
    });
    Ok(Json(json!({
        "by_storage": by, "secrets": secrets, "r2": r2, "backup": backup, "backups": backups,
        "offsite": offsite, "offsite_images": { "count": off_n, "bytes": off_b, "packed": packed_n },
        "packs": { "count": packs_n, "bytes": packs_b },
        "restores": { "waiting": restore_wait, "cached": restore_cached, "failed": restore_failed },
        "db_bytes": db_bytes, "settings": settings,
    })))
}

async fn component_status(pool: &sqlx::PgPool, c: &str) -> ApiResult<Option<Value>> {
    Ok(sqlx::query("SELECT ok, detail, checked_at, requested_at FROM ops.status WHERE component = $1")
        .bind(c)
        .fetch_optional(pool)
        .await?
        .map(|r| json!({
            "ok": r.get::<Option<bool>, _>("ok"), "detail": r.get::<sqlx::types::Json<Value>, _>("detail").0,
            "checked_at": r.get::<Option<DateTime<Utc>>, _>("checked_at"), "requested_at": r.get::<Option<DateTime<Utc>>, _>("requested_at"),
        })))
}

/// 要求 R2 重新測試連線（抓圖服務 1 分鐘內執行）
pub async fn r2_test(State(state): State<AppState>, me: Admin) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    sqlx::query("UPDATE ops.status SET requested_at = now() WHERE component = 'r2'").execute(&state.pool).await?;
    Ok(Json(json!({ "ok": true })))
}

/// 要求測試異地備份（WebDAV）連線（備份服務 30 秒內執行）
pub async fn offsite_test(State(state): State<AppState>, me: Admin) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    sqlx::query("UPDATE ops.status SET requested_at = now() WHERE component = 'offsite'").execute(&state.pool).await?;
    Ok(Json(json!({ "ok": true })))
}

/// 立即備份（備份服務 30 秒內開始）
pub async fn backup_now(State(state): State<AppState>, me: Admin) -> ApiResult<Json<Value>> {
    me.require(Role::Super)?;
    let mut tx = state.pool.begin().await?;
    sqlx::query("UPDATE ops.status SET requested_at = now() WHERE component = 'backup'").execute(&mut *tx).await?;
    audit::log(&mut *tx, &me.actor(), "backup_requested", Some("backup"), None, json!({})).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}
