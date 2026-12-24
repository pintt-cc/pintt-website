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
    let mut problems: Vec<String> = Vec::new();
    let mut incomplete: Vec<String> = Vec::new();
    let containers = match containers {
        Ok(Response::Containers { items, required, incomplete: inc }) => {
            problems = proto::container_problems(&items, &required);
            incomplete = inc;
            Some(items)
        }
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
    Ok(Json(json!({ "host": host, "containers": containers, "problems": problems, "incomplete": incomplete, "alerts": alerts, "errors": errors, "generated_at": Utc::now() })))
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
    // 先只記「有人要求重啟」：這時還不知道結果，不能先發「已重啟」的通知。
    // 例外是重啟 admin-api 自己——代理一動手這個程序就沒了，回不來寫結果，所以先留一則「結果待確認」。
    let notify = state.live.get().bool("notify.event.service_restart");
    let mut tx = state.pool.begin().await?;
    audit::log(&mut *tx, &me.actor(), "service_restart_requested", Some("service"), Some(req.service.clone()), json!({})).await?;
    if notify && req.service == "admin-api" {
        let r = restart_report(&req.service, &me.username, &RestartOutcome::Unconfirmed("重啟的是後台自己，無法回報結果".into()));
        enqueue(&mut *tx, "event", "event.service_restart", &r.title, &r.message, r.priority, r.tags).await?;
    }
    tx.commit().await?;
    let outcome = restart_outcome(&call(&state, Request::Restart { service: req.service.clone() }, 60).await);
    let r = restart_report(&req.service, &me.username, &outcome);
    let mut tx = state.pool.begin().await?;
    audit::log(&mut *tx, &me.actor(), r.audit, Some("service"), Some(req.service.clone()), r.detail.clone()).await?;
    if notify {
        enqueue(&mut *tx, "event", "event.service_restart", &r.title, &r.message, r.priority, r.tags).await?;
    }
    tx.commit().await?;
    match outcome {
        RestartOutcome::Done => Ok(Json(json!({ "ok": true }))),
        RestartOutcome::Failed(e) => Err(ApiError::BadRequestOwned(e)),
        RestartOutcome::Unconfirmed(e) => Err(ApiError::BadRequestOwned(format!("無法確認是否已重啟（{e}），請看服務狀態"))),
    }
}

/// 重啟要求的結果
#[derive(Debug, PartialEq)]
enum RestartOutcome {
    /// 代理回報已重啟
    Done,
    /// 代理明確拒絕或執行失敗（不在清單、冷卻中、找不到服務、Docker 回錯誤）
    Failed(String),
    /// 不知道有沒有重啟：連不到代理、等不到回應、Docker 逾時
    Unconfirmed(String),
}

fn restart_outcome(r: &anyhow::Result<Response>) -> RestartOutcome {
    match r {
        Ok(Response::Restarted { .. }) => RestartOutcome::Done,
        Ok(_) => RestartOutcome::Unconfirmed("維運代理的回應不是重啟結果".into()),
        Err(e) => {
            let msg = format!("{e:#}");
            // 代理有回、而且不是逾時：確定沒有重啟成功。其他（連不到、等不到、Docker 逾時）都可能已經動手了
            if e.downcast_ref::<client::Refused>().is_some() && !msg.contains("逾時") {
                RestartOutcome::Failed(msg)
            } else {
                RestartOutcome::Unconfirmed(msg)
            }
        }
    }
}

struct RestartReport {
    audit: &'static str,
    detail: Value,
    title: String,
    message: String,
    priority: i16,
    tags: &'static [&'static str],
}

/// 依結果決定稽核紀錄與通知的內容：只有代理回報成功才說「已重啟」
fn restart_report(service: &str, user: &str, outcome: &RestartOutcome) -> RestartReport {
    match outcome {
        RestartOutcome::Done => RestartReport {
            audit: "service_restart",
            detail: json!({}),
            title: format!("🔄 已重啟 {service}"),
            message: format!("{user} 從後台重啟了 {service}"),
            priority: 3,
            tags: &["arrows_counterclockwise"],
        },
        RestartOutcome::Failed(e) => RestartReport {
            audit: "service_restart_failed",
            detail: json!({ "error": e }),
            title: format!("❌ 重啟 {service} 失敗"),
            message: format!("{user} 從後台要求重啟 {service}，沒有成功：{e}"),
            priority: 4,
            tags: &["x"],
        },
        RestartOutcome::Unconfirmed(e) => RestartReport {
            audit: "service_restart_unconfirmed",
            detail: json!({ "error": e }),
            title: format!("❓ 重啟 {service}：結果待確認"),
            message: format!("{user} 從後台要求重啟 {service}，無法確認是否完成（{e}），請到後台看服務狀態"),
            priority: 4,
            tags: &["question"],
        },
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
    &[NTFY_TOKEN_KEY, "r2.access_key_id", "r2.secret_access_key", "resend.api_key", "turnstile.secret_key", "offsite.username", "offsite.password", "mail.password", "anthropic.api_key",
      "feed.telegram.bot_token", "feed.telegram.chat_id", "feed.discord.webhook_url"];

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
        "anthropic.api_key" if !t.starts_with("sk-ant-") => Err(ApiError::BadRequest("Anthropic API Key 應以 sk-ant- 開頭")),
        // 頻道推播的憑證：格式不對的話 notifier 會當成沒設定，在這裡就擋下來、說清楚哪裡不對
        "feed.telegram.bot_token" if !feed_token_ok(t) => Err(ApiError::BadRequest("機器人 token 的格式是「數字:一長串英數字」（BotFather 給的那一整串）")),
        "feed.telegram.chat_id" if !feed_chat_ok(t) => Err(ApiError::BadRequest("頻道 ID 請填 @頻道名稱（公開頻道），或 -100 開頭的數字 ID")),
        "feed.discord.webhook_url" if !feed_webhook_ok(t) => Err(ApiError::BadRequest("Webhook 網址應以 https://discord.com/api/webhooks/ 開頭，後面是數字與一串英數字，不要帶 ? 之後的參數")),
        _ => Ok(()),
    }
}

// 和 notifier 的 feed.rs 同一套規則（那邊在送出前也會再檢查一次）
fn feed_token_ok(t: &str) -> bool {
    t.split_once(':').is_some_and(|(id, s)| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && s.len() >= 30 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
}

fn feed_chat_ok(c: &str) -> bool {
    match c.strip_prefix('@') {
        Some(name) => name.len() >= 4 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        None => c.trim_start_matches('-').len() >= 5 && c.trim_start_matches('-').bytes().all(|b| b.is_ascii_digit()) && c.matches('-').count() <= 1,
    }
}

fn feed_webhook_ok(u: &str) -> bool {
    let Some(rest) = u.strip_prefix("https://discord.com/api/webhooks/").or_else(|| u.strip_prefix("https://discordapp.com/api/webhooks/")) else { return false };
    let mut p = rest.split('/');
    let (Some(id), Some(tok), None) = (p.next(), p.next(), p.next()) else { return false };
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && tok.len() >= 20 && tok.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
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
    // 舊文冷儲存
    let a = sqlx::query(
        r"SELECT (SELECT count(*) FROM ops.archive_packs) AS packs,
                 (SELECT coalesce(sum(bytes), 0)::bigint FROM ops.archive_packs) AS bytes,
                 (SELECT coalesce(sum(records), 0)::bigint FROM ops.archive_packs) AS records,
                 (SELECT count(DISTINCT board) FROM ops.archive_months) AS boards,
                 (SELECT count(*) FROM ops.archive_requests WHERE done_at IS NULL) AS waiting,
                 (SELECT count(*) FROM ops.archive_cache) AS cached,
                 (SELECT coalesce(sum(bytes), 0)::bigint FROM ops.archive_cache) AS cache_bytes,
                 (SELECT count(*) FROM ops.archive_gone WHERE done_at IS NULL) AS gone_pending,
                 (SELECT count(*) FROM ops.archive_gone WHERE done_at IS NOT NULL) AS gone_done,
                 (SELECT detail FROM ops.status WHERE component = 'archive') AS detail,
                 (SELECT ok FROM ops.status WHERE component = 'archive') AS ok",
    )
    .fetch_one(&state.pool)
    .await?;
    let archive = json!({
        "enabled": s.bool("archive.enabled"), "keep_days": s.int("archive.keep_days"),
        "packs": a.get::<i64, _>("packs"), "bytes": a.get::<i64, _>("bytes"), "records": a.get::<i64, _>("records"),
        "boards": a.get::<i64, _>("boards"), "waiting": a.get::<i64, _>("waiting"), "cached": a.get::<i64, _>("cached"),
        "cache_bytes": a.get::<i64, _>("cache_bytes"), "gone_pending": a.get::<i64, _>("gone_pending"),
        "gone_done": a.get::<i64, _>("gone_done"), "ok": a.get::<Option<bool>, _>("ok"),
        "detail": a.get::<Option<Value>, _>("detail"),
    });
    Ok(Json(json!({
        "archive": archive,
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

/// 要求測試冷儲存（WebDAV）連線（備份服務 30 秒內執行）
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

#[derive(serde::Deserialize)]
pub struct ArchivePurgeReq {
    /// 文章網址（PTT 或 PinTT）
    url: String,
    note: Option<String>,
}

/// 從冷儲存刪除一篇舊文：立刻不再提供，備份服務會重寫所在的包真正刪掉（隱私權政策：14 天內）
pub async fn archive_purge(State(state): State<AppState>, me: Admin, Json(req): Json<ArchivePurgeReq>) -> ApiResult<Json<Value>> {
    me.require(Role::Super)?;
    me.require_reauth()?;
    if req.note.as_deref().is_some_and(|n| n.chars().count() > 200) {
        return Err(ApiError::BadRequest("備註太長"));
    }
    let (board, pid) = parse_article_url(&req.url).ok_or(ApiError::BadRequest("文章網址格式不正確"))?;
    let board: String = sqlx::query_scalar("SELECT board FROM ops.archive_months WHERE lower(board) = lower($1) LIMIT 1")
        .bind(&board)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(ApiError::BadRequest("冷儲存裡沒有這個看板的舊文"))?;
    let article_id: Option<i64> = sqlx::query_scalar(
        "SELECT (data->>'id')::bigint FROM ops.archive_cache WHERE kind = 'article' AND board = $1 AND key = $2",
    )
    .bind(&board)
    .bind(&pid)
    .fetch_optional(&state.pool)
    .await?;
    let mut tx = state.pool.begin().await?;
    let n = sqlx::query(
        "INSERT INTO ops.archive_gone (board, ptt_id, article_id, requested_by) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
    )
    .bind(&board)
    .bind(&pid)
    .bind(article_id)
    .bind(me.id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(ApiError::Conflict("這篇已經在刪除清單裡"));
    }
    sqlx::query("DELETE FROM ops.archive_cache WHERE kind = 'article' AND board = $1 AND key = $2")
        .bind(&board)
        .bind(&pid)
        .execute(&mut *tx)
        .await?;
    crate::audit::log(&mut *tx, &me.actor(), "archive_purge", Some("article"), Some(format!("{board}/{pid}")),
        json!({ "note": req.note, "article_id": article_id })).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true, "board": board, "ptt_id": pid })))
}

/// 文章網址 → （看板, 文章代碼）（PTT 或 PinTT 的網址都可以）
fn parse_article_url(url: &str) -> Option<(String, String)> {
    let path = url.trim().split(['?', '#']).next()?;
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let i = segs.iter().position(|s| *s == "bbs" || *s == "a")?;
    let board = *segs.get(i + 1)?;
    let pid = segs.get(i + 2)?.trim_end_matches(".html");
    let board_ok = (1..=20).contains(&board.len()) && board.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    let p: Vec<&str> = pid.split('.').collect();
    let pid_ok = p.len() == 4 && p[0] == "M" && !p[1].is_empty() && p[1].len() <= 12 && p[1].bytes().all(|b| b.is_ascii_digit())
        && p[2] == "A" && p[3].len() == 3 && p[3].bytes().all(|b| b.is_ascii_hexdigit());
    (board_ok && pid_ok).then(|| (board.to_string(), pid.to_string()))
}

#[cfg(test)]
mod restart_tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// 假的維運代理：收到請求後回 reply；None = 一直不回（逾時）
    fn fake_agent(tag: &str, reply: Option<&'static str>) -> String {
        let path = std::env::temp_dir().join(format!("pintt-fake-agent-{}-{tag}.sock", std::process::id())).to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path);
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((s, _)) = listener.accept().await else { return };
                tokio::spawn(async move {
                    let (rd, mut wr) = s.into_split();
                    let mut line = String::new();
                    let _ = BufReader::new(rd).read_line(&mut line).await;
                    match reply {
                        Some(r) => {
                            let _ = wr.write_all(format!("{r}\n").as_bytes()).await;
                        }
                        None => std::future::pending::<()>().await,
                    }
                });
            }
        });
        path
    }

    async fn ask(socket: &str) -> RestartOutcome {
        restart_outcome(&client::call(socket, &Request::Restart { service: "crawler".into() }, Duration::from_millis(300)).await)
    }

    /// P2-22：代理拒絕、逾時、成功三種結果，失敗與不明都不能報成「已重啟」
    #[tokio::test]
    async fn restart_result_is_reported_as_it_happened() {
        // 成功
        let ok = ask(&fake_agent("ok", Some(r#"{"result":"restarted","service":"crawler"}"#))).await;
        assert_eq!(ok, RestartOutcome::Done);
        let r = restart_report("crawler", "amy", &ok);
        assert_eq!((r.audit, r.title.as_str()), ("service_restart", "🔄 已重啟 crawler"));

        // 代理拒絕（冷卻中）
        let refused = ask(&fake_agent("refused", Some(r#"{"result":"error","message":"crawler 剛重啟過，請稍候再試"}"#))).await;
        assert_eq!(refused, RestartOutcome::Failed("crawler 剛重啟過，請稍候再試".into()));
        let r = restart_report("crawler", "amy", &refused);
        assert_eq!(r.audit, "service_restart_failed");
        assert!(r.title.contains("失敗") && !r.title.contains("已重啟") && r.message.contains("沒有成功"));

        // 代理一直不回（逾時）：不知道做了沒
        let timeout = ask(&fake_agent("timeout", None)).await;
        assert_eq!(timeout, RestartOutcome::Unconfirmed("維運代理逾時".into()));
        let r = restart_report("crawler", "amy", &timeout);
        assert_eq!(r.audit, "service_restart_unconfirmed");
        assert!(r.title.contains("待確認") && !r.title.contains("已重啟"));

        // 連不到代理、代理回報 Docker 逾時：也是不明
        assert!(matches!(ask("/nonexistent/agent.sock").await, RestartOutcome::Unconfirmed(_)));
        let docker_slow = ask(&fake_agent("docker", Some(r#"{"result":"error","message":"Docker 逾時"}"#))).await;
        assert_eq!(docker_slow, RestartOutcome::Unconfirmed("Docker 逾時".into()));
        // 代理回了不相干的東西
        let odd = ask(&fake_agent("odd", Some(r#"{"result":"logs","service":"crawler","text":""}"#))).await;
        assert!(matches!(odd, RestartOutcome::Unconfirmed(_)));
    }
}
