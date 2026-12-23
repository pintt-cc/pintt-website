//! 後台的線上申請案件：列表、通過、駁回、撤銷。
//!
//! - 立即處理的案件在申請人驗證 Email 時已生效（status = applied）：通過 = 維持；駁回 = 還原。
//! - 審核處理的案件（pending）：通過才套用；有留 Email 的由會員服務寄通過通知（後台看不到 Email）。
//! - 通過後把下架的文章排入 IndexNow 移除通知（請搜尋引擎重抓、看到 404 就移除）；還沒通過的不通知。
//! - 已通過的案件可以撤銷（還原這個案件改的部分）。
//! 證明圖片在這裡解密後直接回傳（每次檢視都寫稽核紀錄）。
//! 套用／還原都由資料庫函式 requests.apply／requests.revert 執行，和會員服務走同一套邏輯。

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

#[derive(Deserialize)]
pub struct ListQuery {
    /// open（預設：待處理）、all，或單一狀態
    status: Option<String>,
    offset: Option<i64>,
}

pub async fn list(State(state): State<AppState>, me: Admin, Query(q): Query<ListQuery>) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let status = q.status.unwrap_or_else(|| "open".into());
    if !matches!(status.as_str(), "open" | "all" | "unverified" | "applied" | "pending" | "approved" | "rejected" | "reverted" | "expired") {
        return Err(ApiError::BadRequest("狀態錯誤"));
    }
    let offset = q.offset.unwrap_or(0).clamp(0, 100_000);
    let rows = sqlx::query(
        r"SELECT c.id, c.kind, c.mode, c.status, c.article_id, c.ptt_user, c.target, c.relation, c.reason_code, c.reason,
                 c.proofs_deleted_at,
                 coalesce((SELECT json_agg(json_build_object('n', p.n, 'width', p.width, 'height', p.height, 'bytes', p.bytes) ORDER BY p.n)
                             FROM requests.proofs p WHERE p.case_id = c.id), '[]') AS proofs,
                 c.has_email, c.email_verified_at, c.notify_pending, c.notified_at, c.created_at, c.applied_at,
                 c.applied_hidden, c.applied_rule_id, c.applied_rule_created, c.applied_hide_articles,
                 c.decided_at, c.decision_note, u.username AS decided_by,
                 b.name AS board, a.ptt_id, coalesce(a.title, a.index_title) AS title, a.state::text AS article_state,
                 a.public_hidden,
                 (SELECT count(*) FROM archive.pushes p WHERE p.mask_rule_id = c.applied_rule_id) AS masked_count
            FROM requests.cases c
            LEFT JOIN admin.users u ON u.id = c.decided_by
            LEFT JOIN archive.articles a ON a.id = c.article_id
            LEFT JOIN archive.boards b ON b.id = a.board_id
           WHERE CASE $1 WHEN 'open' THEN c.status IN ('applied', 'pending')
                         WHEN 'all' THEN true
                         ELSE c.status = $1 END
           ORDER BY (c.status IN ('applied', 'pending')) DESC, c.created_at DESC
           LIMIT 50 OFFSET $2",
    )
    .bind(&status)
    .bind(offset)
    .fetch_all(&state.pool)
    .await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| json!({
            "id": r.get::<i64, _>("id"), "kind": r.get::<String, _>("kind"), "mode": r.get::<String, _>("mode"),
            "status": r.get::<String, _>("status"), "article_id": r.get::<Option<i64>, _>("article_id"),
            "ptt_user": r.get::<Option<String>, _>("ptt_user"), "target": r.get::<Option<String>, _>("target"),
            "relation": r.get::<String, _>("relation"), "reason_code": r.get::<String, _>("reason_code"),
            "reason": r.get::<String, _>("reason"),
            "proofs": r.get::<sqlx::types::Json<Value>, _>("proofs").0,
            "proofs_deleted_at": r.get::<Option<DateTime<Utc>>, _>("proofs_deleted_at"),
            "has_email": r.get::<bool, _>("has_email"),
            "email_verified_at": r.get::<Option<DateTime<Utc>>, _>("email_verified_at"),
            "notify_pending": r.get::<bool, _>("notify_pending"),
            "notified_at": r.get::<Option<DateTime<Utc>>, _>("notified_at"),
            "created_at": r.get::<DateTime<Utc>, _>("created_at"),
            "applied_at": r.get::<Option<DateTime<Utc>>, _>("applied_at"),
            "applied": {
                "hidden": r.get::<bool, _>("applied_hidden"),
                "rule_id": r.get::<Option<i64>, _>("applied_rule_id"),
                "rule_created": r.get::<bool, _>("applied_rule_created"),
                "hide_articles": r.get::<bool, _>("applied_hide_articles"),
                "masked_count": r.get::<i64, _>("masked_count"),
            },
            "decided_at": r.get::<Option<DateTime<Utc>>, _>("decided_at"),
            "decided_by": r.get::<Option<String>, _>("decided_by"),
            "decision_note": r.get::<Option<String>, _>("decision_note"),
            "article": r.get::<Option<String>, _>("board").map(|b| json!({
                "board": b, "ptt_id": r.get::<Option<String>, _>("ptt_id"), "title": r.get::<Option<String>, _>("title"),
                "state": r.get::<Option<String>, _>("article_state"), "public_hidden": r.get::<Option<bool>, _>("public_hidden"),
            })),
        }))
        .collect();
    let open: i64 = sqlx::query_scalar("SELECT count(*) FROM requests.cases WHERE status IN ('applied', 'pending')")
        .fetch_one(&state.pool)
        .await?;
    Ok(Json(json!({ "items": items, "open": open })))
}

#[derive(Deserialize)]
pub struct DecideReq {
    /// approve／reject／revert
    action: String,
    note: Option<String>,
}

pub async fn decide(
    State(state): State<AppState>,
    me: Admin,
    Path(id): Path<i64>,
    Json(req): Json<DecideReq>,
) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    let note = req.note.as_deref().map(str::trim).filter(|n| !n.is_empty());
    if note.is_some_and(|n| n.chars().count() > 1000) {
        return Err(ApiError::BadRequest("附註最多 1000 字"));
    }
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT requests.lock_effects()").execute(&mut *tx).await?;
    let row = sqlx::query("SELECT status, has_email FROM requests.cases WHERE id = $1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(ApiError::NotFound)?;
    let status: String = row.get("status");
    let has_email: bool = row.get("has_email");
    let (new_status, notify) = match (req.action.as_str(), status.as_str()) {
        ("approve", "pending") => {
            sqlx::query("SELECT requests.apply($1, $2)").bind(id).bind(me.id).execute(&mut *tx).await?;
            ("approved", has_email)
        }
        ("approve", "applied") => ("approved", false),
        ("reject", "pending") => ("rejected", false),
        ("reject", "applied") => {
            sqlx::query("SELECT requests.revert($1)").bind(id).execute(&mut *tx).await?;
            ("rejected", false)
        }
        ("revert", "approved") => {
            sqlx::query("SELECT requests.revert($1)").bind(id).execute(&mut *tx).await?;
            ("reverted", false)
        }
        ("approve" | "reject" | "revert", _) => return Err(ApiError::Conflict("案件目前的狀態不能這樣處理")),
        _ => return Err(ApiError::BadRequest("操作錯誤")),
    };
    // 不需要寄通知的，Email 立刻清掉
    sqlx::query(
        r"UPDATE requests.cases
             SET status = $2, decided_at = now(), decided_by = $3, decision_note = $4,
                 notify_pending = $5
           WHERE id = $1",
    )
    .bind(id)
    .bind(new_status)
    .bind(me.id)
    .bind(note)
    .bind(notify)
    .execute(&mut *tx)
    .await?;
    if !notify {
        sqlx::query("UPDATE requests.cases SET email_enc = NULL WHERE id = $1").bind(id).execute(&mut *tx).await?;
    }
    match new_status {
        "approved" => { sqlx::query("SELECT requests.queue_removal_notice($1)").bind(id).execute(&mut *tx).await?; }
        "reverted" => { sqlx::query("SELECT requests.cancel_removal_notice($1)").bind(id).execute(&mut *tx).await?; }
        _ => {}
    }
    audit::log(&mut *tx, &me.actor(), &format!("request_{}", req.action), Some("request"), Some(id.to_string()),
        json!({ "from": status, "to": new_status, "note": note })).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true, "status": new_status })))
}

/// 證明圖片（解密後回傳）
pub async fn proof(
    State(state): State<AppState>,
    me: Admin,
    Path((id, n)): Path<(i64, i16)>,
) -> ApiResult<axum::response::Response> {
    use axum::http::{header, HeaderValue};
    use axum::response::IntoResponse;
    me.require(Role::Observer)?;
    let row = sqlx::query("SELECT mime, data_enc FROM requests.proofs WHERE case_id = $1 AND n = $2")
        .bind(id)
        .bind(n)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(ApiError::NotFound)?;
    let mime: String = row.get("mime");
    let data = state.secrets_cipher.open_aad(&row.get::<Vec<u8>, _>("data_enc"), format!("pintt-request-proof:{id}:{n}").as_bytes())?;
    audit::log(&state.pool, &me.actor(), "request_proof_viewed", Some("request"), Some(id.to_string()), json!({ "n": n })).await?;
    let mut res = data.into_response();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_str(&mime)?);
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; sandbox"));
    h.insert(header::CONTENT_DISPOSITION, HeaderValue::from_static("inline"));
    Ok(res)
}
