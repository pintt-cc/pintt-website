//! 客服信箱：列表、檢視、標成已讀、回覆（排入 mail.outbox，由 notifier 寄出）。
//! 信件內容加密存放（secrets_key，AAD 與 notifier 相同），這裡解密後給後台顯示；回覆寫稽核紀錄。

use crate::audit;
use crate::auth::{Admin, Role};
use crate::error::{ApiError, ApiResult};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::Json;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;

const MESSAGE_AAD: &[u8] = b"pintt-mail:message";
const OUTBOX_AAD: &[u8] = b"pintt-mail:outbox";
const PAGE: i64 = 50;

fn open(state: &AppState, enc: &[u8], aad: &[u8]) -> Value {
    state
        .secrets_cipher
        .open_aad(enc, aad)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| json!({ "subject": "（無法解密）", "text": "" }))
}

fn first_addr(v: &Value, key: &str) -> Option<String> {
    v[key].get(0).and_then(|x| x["address"].as_str()).map(str::to_string)
}

#[derive(Deserialize)]
pub struct ListQuery {
    page: Option<i64>,
}

pub async fn list(State(state): State<AppState>, me: Admin, Query(q): Query<ListQuery>) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    let page = q.page.unwrap_or(1).clamp(1, 10_000);
    let rows = sqlx::query(
        "SELECT id, received_at, data_enc, seen, replied_at, folder FROM mail.messages ORDER BY received_at DESC, id DESC LIMIT $1 OFFSET $2",
    )
    .bind(PAGE + 1)
    .bind((page - 1) * PAGE)
    .fetch_all(&state.pool)
    .await?;
    let has_more = rows.len() as i64 > PAGE;
    let items: Vec<Value> = rows
        .iter()
        .take(PAGE as usize)
        .map(|r| {
            let d = open(&state, &r.get::<Vec<u8>, _>("data_enc"), MESSAGE_AAD);
            let snippet: String = d["text"].as_str().unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ").chars().take(120).collect();
            json!({
                "id": r.get::<i64, _>("id"),
                "received_at": r.get::<DateTime<Utc>, _>("received_at"),
                "seen": r.get::<bool, _>("seen"),
                "replied_at": r.get::<Option<DateTime<Utc>>, _>("replied_at"),
                "junk": r.get::<String, _>("folder") == "Junk",
                "from": d["from"].get(0),
                "subject": d["subject"],
                "snippet": snippet,
                "attachments": d["attachments"].as_array().map_or(0, |a| a.len()),
            })
        })
        .collect();
    let unread: i64 = sqlx::query_scalar("SELECT count(*) FROM mail.messages WHERE NOT seen").fetch_one(&state.pool).await?;
    let s = state.live.get();
    Ok(Json(json!({
        "items": items, "has_more": has_more, "page": page, "unread": unread,
        "enabled": s.bool("mail.enabled"), "address": s.text("mail.address"),
    })))
}

pub async fn get(State(state): State<AppState>, me: Admin, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    let Some(r) = sqlx::query("SELECT id, received_at, data_enc, seen, replied_at FROM mail.messages WHERE id = $1")
        .bind(id)
        .fetch_optional(&state.pool)
        .await?
    else {
        return Err(ApiError::NotFound);
    };
    // 打開就標成已讀
    if !r.get::<bool, _>("seen") {
        sqlx::query("UPDATE mail.messages SET seen = true WHERE id = $1").bind(id).execute(&state.pool).await?;
    }
    let d = open(&state, &r.get::<Vec<u8>, _>("data_enc"), MESSAGE_AAD);
    let replies: Vec<Value> = sqlx::query(
        "SELECT o.id, o.data_enc, o.created_at, o.sent_at, o.attempts, o.last_error, o.gave_up, u.username
           FROM mail.outbox o LEFT JOIN admin.users u ON u.id = o.created_by WHERE o.reply_to = $1 ORDER BY o.created_at",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|o| {
        let od = open(&state, &o.get::<Vec<u8>, _>("data_enc"), OUTBOX_AAD);
        json!({
            "id": o.get::<i64, _>("id"), "to": od["to"], "subject": od["subject"], "text": od["text"],
            "created_at": o.get::<DateTime<Utc>, _>("created_at"), "sent_at": o.get::<Option<DateTime<Utc>>, _>("sent_at"),
            "attempts": o.get::<i32, _>("attempts"), "last_error": o.get::<Option<String>, _>("last_error"),
            "gave_up": o.get::<bool, _>("gave_up"), "by": o.get::<Option<String>, _>("username"),
        })
    })
    .collect();
    Ok(Json(json!({
        "id": id, "received_at": r.get::<DateTime<Utc>, _>("received_at"), "replied_at": r.get::<Option<DateTime<Utc>>, _>("replied_at"),
        "message": d, "replies": replies,
    })))
}

#[derive(Deserialize)]
pub struct SeenReq {
    seen: bool,
}

pub async fn set_seen(State(state): State<AppState>, me: Admin, Path(id): Path<i64>, Json(req): Json<SeenReq>) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    sqlx::query("UPDATE mail.messages SET seen = $2 WHERE id = $1").bind(id).bind(req.seen).execute(&state.pool).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct ReplyReq {
    text: String,
}

/// 簡單檢查 Email 地址（不允許換行等，避免標頭注入；寄出前 notifier 會再檢查一次）
fn valid_address(a: &str) -> bool {
    let Some((local, domain)) = a.rsplit_once('@') else { return false };
    !local.is_empty()
        && a.len() <= 254
        && domain.contains('.')
        && domain.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-')
        && local.bytes().all(|c| c.is_ascii_graphic() && !matches!(c, b'<' | b'>' | b'(' | b')' | b',' | b';' | b':' | b'"' | b'\\' | b'[' | b']'))
}

pub async fn reply(State(state): State<AppState>, me: Admin, Path(id): Path<i64>, Json(req): Json<ReplyReq>) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    let text = req.text.trim_end();
    if text.trim().is_empty() || text.chars().count() > 20_000 {
        return Err(ApiError::BadRequest("回覆內容不能空白，也不能超過 20000 字"));
    }
    let Some(enc) = sqlx::query_scalar::<_, Vec<u8>>("SELECT data_enc FROM mail.messages WHERE id = $1")
        .bind(id)
        .fetch_optional(&state.pool)
        .await?
    else {
        return Err(ApiError::NotFound);
    };
    let d = open(&state, &enc, MESSAGE_AAD);
    let to = first_addr(&d, "reply_to").or_else(|| first_addr(&d, "from")).unwrap_or_default();
    if !valid_address(&to) {
        return Err(ApiError::BadRequest("這封信沒有可以回覆的地址"));
    }
    let subject = d["subject"].as_str().unwrap_or("");
    let subject = if subject.to_ascii_lowercase().starts_with("re:") { subject.to_string() } else { format!("Re: {subject}") };
    let refs = d["references"].clone();
    let out = json!({
        "to": to, "subject": subject, "text": text,
        "in_reply_to": d["message_id"].as_str().map(|m| format!("<{m}>")), "references": refs,
    });
    let sealed = state.secrets_cipher.seal_aad(&serde_json::to_vec(&out).map_err(anyhow::Error::from)?, OUTBOX_AAD)?;
    let mut tx = state.pool.begin().await?;
    let oid: i64 = sqlx::query_scalar("INSERT INTO mail.outbox (reply_to, data_enc, created_by) VALUES ($1, $2, $3) RETURNING id")
        .bind(id)
        .bind(sealed)
        .bind(me.id)
        .fetch_one(&mut *tx)
        .await?;
    // 稽核紀錄只記「誰回了哪封信」，不記內容與收件人
    audit::log(&mut *tx, &me.actor(), "mail_reply", Some("mail"), Some(id.to_string()), json!({ "outbox": oid })).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true, "outbox": oid })))
}

pub async fn retry_reply(State(state): State<AppState>, me: Admin, Path((id, reply)): Path<(i64, i64)>) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    let mut tx = state.pool.begin().await?;
    let changed = sqlx::query(
        r"UPDATE mail.outbox SET attempts = 0, gave_up = false, last_error = NULL, next_attempt_at = now()
           WHERE id = $1 AND reply_to = $2 AND sent_at IS NULL AND gave_up",
    ).bind(reply).bind(id).execute(&mut *tx).await?.rows_affected();
    if changed == 0 { return Err(ApiError::Conflict("只有寄送失敗的回覆可以重寄")); }
    audit::log(&mut *tx, &me.actor(), "mail_reply_retry", Some("mail"), Some(id.to_string()), json!({ "outbox": reply })).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}
