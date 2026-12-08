//! 會員看備份圖片（需要「看我們備份的圖片」權限）。
//!
//! - `GET /a/{board}/{pid}/images`：這篇文章裡每個圖片連結對應的備份（原圖網址 → 圖片 ID）。
//! - `GET /img/{id}`：圖片內容。圖在本機就直接回；只在冷備份（異地 WebDAV）或 R2 的，
//!   排入 ops.image_restores 讓備份服務取回，先回 202「還原中」，取回後放在快取目錄，之後就直接回。
//! 圖片 ID 是內容雜湊（SHA-256）的十六進位。
use crate::auth::Member;
use crate::error::{ApiError, ApiResult};
use crate::AppState;
use axum::extract::{Path, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use sqlx::Row;
use std::path::Component;

/// 每位會員每分鐘最多看幾張備份圖（一篇文章可能有幾十張）
const IMAGES_PER_MIN: u32 = 600;

async fn require_images(state: &AppState, m: &Member) -> ApiResult<()> {
    if !state.limiter.check(&format!("img:{}", m.id), IMAGES_PER_MIN, std::time::Duration::from_secs(60)) {
        return Err(ApiError::TooMany);
    }
    let ok: Option<bool> = sqlx::query_scalar("SELECT perm_images FROM members.accounts WHERE id = $1 AND status = 'active'")
        .bind(m.id)
        .fetch_optional(&state.pool)
        .await?;
    match ok {
        Some(true) => Ok(()),
        Some(false) => Err(ApiError::Forbidden("你的帳號目前沒有看備份圖片的權限")),
        None => Err(ApiError::Unauthorized("請先登入")),
    }
}

pub async fn article_images(State(state): State<AppState>, m: Member, Path((board, pid)): Path<(String, String)>) -> ApiResult<Json<serde_json::Value>> {
    require_images(&state, &m).await?;
    // 只限還在 mem.articles 裡的文章（應要求撤下的已經排除）
    let rows = sqlx::query(
        r"SELECT ai.url, ai.sha256 FROM mem.article_images ai
           WHERE ai.article_id = (SELECT id FROM mem.articles WHERE board = $1 AND ptt_id = $2)
           LIMIT 500",
    )
    .bind(&board)
    .bind(&pid)
    .fetch_all(&state.pool)
    .await?;
    let items: Vec<_> = rows
        .iter()
        .map(|r| json!({ "url": r.get::<String, _>("url"), "id": hex::encode(r.get::<Vec<u8>, _>("sha256")) }))
        .collect();
    Ok(Json(json!({ "items": items })))
}

fn safe_rel(key: &str) -> Option<&std::path::Path> {
    let p = std::path::Path::new(key);
    (!key.is_empty() && p.components().all(|c| matches!(c, Component::Normal(_)))).then_some(p)
}

fn image_response(bytes: Vec<u8>, mime: &str) -> Response {
    let mut res = bytes.into_response();
    // 只回圖片類型；其他一律當成一般檔案（不會被瀏覽器當網頁執行）
    let ct = if mime.starts_with("image/") && mime.len() < 40 && mime.bytes().all(|c| c.is_ascii_graphic()) { mime } else { "application/octet-stream" };
    res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_str(ct).unwrap_or(HeaderValue::from_static("application/octet-stream")));
    res
}

pub async fn image(State(state): State<AppState>, m: Member, Path(id): Path<String>) -> ApiResult<Response> {
    require_images(&state, &m).await?;
    let Ok(sha) = hex::decode(&id) else { return Err(ApiError::NotFound) };
    if sha.len() != 32 {
        return Err(ApiError::NotFound);
    }
    let Some(r) = sqlx::query("SELECT mime, storage, storage_key FROM mem.images WHERE sha256 = $1")
        .bind(&sha)
        .fetch_optional(&state.pool)
        .await?
    else {
        return Err(ApiError::NotFound);
    };
    let (mime, storage, key): (String, String, String) = (r.get("mime"), r.get("storage"), r.get("storage_key"));
    let rel = safe_rel(&key).ok_or(ApiError::NotFound)?;
    if storage == "local" {
        if let Ok(b) = tokio::fs::read(state.cfg.image_dir.join(rel)).await {
            return Ok(image_response(b, &mime));
        }
    }
    // 不在本機：看快取（之前取回過的）
    let restore = sqlx::query("SELECT done_at IS NOT NULL AS done, error FROM ops.image_restores WHERE storage_key = $1")
        .bind(&key)
        .fetch_optional(&state.pool)
        .await?;
    if let Some(r) = &restore {
        if r.get::<bool, _>("done") {
            if let Ok(b) = tokio::fs::read(state.cfg.cache_dir.join(rel)).await {
                sqlx::query("UPDATE ops.image_restores SET last_access = now() WHERE storage_key = $1").bind(&key).execute(&state.pool).await?;
                return Ok(image_response(b, &mime));
            }
        } else if r.get::<Option<String>, _>("error").is_some() {
            return Ok((StatusCode::NOT_FOUND, Json(json!({ "status": "failed", "message": "這張備份圖片取不回來" }))).into_response());
        }
    }
    // 排入取回（重複要求只更新時間；之前失敗或快取被清掉的重新排）
    sqlx::query(
        r"INSERT INTO ops.image_restores (storage_key) VALUES ($1)
          ON CONFLICT (storage_key) DO UPDATE SET requested_at = now(), last_access = now(),
                 error = CASE WHEN ops.image_restores.error IS NOT NULL AND ops.image_restores.requested_at < now() - interval '1 hour'
                              THEN NULL ELSE ops.image_restores.error END",
    )
    .bind(&key)
    .execute(&state.pool)
    .await?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "status": "restoring", "message": "正在從冷備份還原…" }))).into_response())
}
