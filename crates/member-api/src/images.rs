//! 會員看備份圖片（需要「看我們備份的圖片」權限）。
//!
//! - `GET /a/{board}/{pid}/images`：這篇文章裡每個圖片連結對應的備份（原圖網址 → 圖片 ID）。
//! - `GET /img/{id}`：圖片內容。圖在本機就直接回；只在冷儲存（WebDAV）或 R2 的，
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

fn throttle_images(state: &AppState, m: &Member) -> ApiResult<()> {
    if !state.limiter.check(&format!("img:{}", m.id), IMAGES_PER_MIN, std::time::Duration::from_secs(60)) {
        return Err(ApiError::TooMany);
    }
    Ok(())
}

pub async fn article_images(State(state): State<AppState>, m: Member, Path((board, pid)): Path<(String, String)>) -> ApiResult<Json<serde_json::Value>> {
    throttle_images(&state, &m)?;
    let (rows, scoped) = match crate::reading::readable_article_id(&state, m.id, &board, &pid).await {
        Ok(article) => (sqlx::query("SELECT url, sha256 FROM mem.article_images WHERE article_id = $1 LIMIT 500")
            .bind(article).fetch_all(&state.pool).await?, false),
        Err(ApiError::NotFound | ApiError::Forbidden(_)) => {
            let urls = crate::reading::cold_image_urls(&state, m.id, &board, &pid).await?;
            (sqlx::query("SELECT url, sha256 FROM mem.stored_image_urls WHERE url = ANY($1) LIMIT 500")
                .bind(urls).fetch_all(&state.pool).await?, true)
        }
        Err(e) => return Err(e),
    };
    let items: Vec<_> = rows.iter()
        .map(|r| json!({ "url": r.get::<String, _>("url"), "id": hex::encode(r.get::<Vec<u8>, _>("sha256")) }))
        .collect();
    Ok(Json(json!({ "items": items, "scoped": scoped })))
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
    throttle_images(&state, &m)?;
    let Ok(sha) = hex::decode(&id) else { return Err(ApiError::NotFound) };
    if sha.len() != 32 {
        return Err(ApiError::NotFound);
    }
    let r = crate::reading::readable_image(&state, m.id, &sha).await?;
    deliver_image(&state, r).await
}

pub async fn cold_image(State(state): State<AppState>, m: Member, Path((board, pid, id)): Path<(String, String, String)>) -> ApiResult<Response> {
    throttle_images(&state, &m)?;
    let Ok(sha) = hex::decode(&id) else { return Err(ApiError::NotFound) };
    if sha.len() != 32 { return Err(ApiError::NotFound); }
    let urls = crate::reading::cold_image_urls(&state, m.id, &board, &pid).await?;
    let r = sqlx::query(
        r"SELECT mime, storage, storage_key FROM mem.images i WHERE i.sha256 = $1
          AND EXISTS (SELECT 1 FROM mem.stored_image_urls u WHERE u.sha256 = i.sha256 AND u.url = ANY($2))",
    ).bind(sha).bind(urls).fetch_optional(&state.pool).await?.ok_or(ApiError::NotFound)?;
    deliver_image(&state, r).await
}

async fn deliver_image(state: &AppState, r: sqlx::postgres::PgRow) -> ApiResult<Response> {
    let (mime, storage, key): (String, String, String) = (r.get("mime"), r.get("storage"), r.get("storage_key"));
    let rel = safe_rel(&key).ok_or(ApiError::NotFound)?;
    let failed = |msg: &'static str| Ok((StatusCode::NOT_FOUND, Json(json!({ "status": "failed", "message": msg }))).into_response());
    if storage == "local" {
        // 資料庫說在本機：讀不到就是檔案遺失或磁碟有問題。直接回報，不排入取回
        // （取回程式看到「在本機」會當成不用處理，使用者只會一直等）
        return match tokio::fs::read(state.cfg.image_dir.join(rel)).await {
            Ok(b) => Ok(image_response(b, &mime)),
            Err(e) => {
                tracing::warn!(key = %key, error = %e, "備份圖片在本機但讀不到");
                failed("這張備份圖片讀不到")
            }
        };
    }
    // 不在本機：看取回的狀態
    let restore = sqlx::query(
        "SELECT done_at IS NOT NULL AS done, error IS NOT NULL AS failed,
                coalesce(failed_at, requested_at) < now() - interval '1 hour' AS retry
           FROM ops.image_restores WHERE storage_key = $1",
    )
    .bind(&key)
    .fetch_optional(&state.pool)
    .await?;
    match restore.as_ref().map(|r| (r.get::<bool, _>("done"), r.get::<bool, _>("failed"), r.get::<bool, _>("retry"))) {
        // 取回過：讀快取
        Some((true, _, _)) => {
            if let Ok(b) = tokio::fs::read(state.cfg.cache_dir.join(rel)).await {
                sqlx::query("UPDATE ops.image_restores SET last_access = now() WHERE storage_key = $1").bind(&key).execute(&state.pool).await?;
                return Ok(image_response(b, &mime));
            }
            // 標成完成但快取檔不見了（被清掉、磁碟換過）：清掉完成狀態重新排。
            // 只在還是「已完成」時才改，同時來的兩個要求不會重複重設
            sqlx::query(
                "UPDATE ops.image_restores SET done_at = NULL, error = NULL, failed_at = NULL, requested_at = now(), last_access = now()
                  WHERE storage_key = $1 AND done_at IS NOT NULL",
            )
            .bind(&key)
            .execute(&state.pool)
            .await?;
        }
        // 取回失敗：一小時內回報失敗；滿一小時再試一次
        Some((false, true, retry)) => {
            if !retry {
                return failed("這張備份圖片取不回來");
            }
            sqlx::query(
                "UPDATE ops.image_restores SET error = NULL, failed_at = NULL, requested_at = now(), last_access = now()
                  WHERE storage_key = $1 AND error IS NOT NULL",
            )
            .bind(&key)
            .execute(&state.pool)
            .await?;
        }
        // 排隊中：只記「還有人在等」，不動排隊時間（不然一直輪詢的反而被排到最後）
        Some((false, false, _)) => {
            sqlx::query("UPDATE ops.image_restores SET last_access = now() WHERE storage_key = $1").bind(&key).execute(&state.pool).await?;
        }
        None => {
            sqlx::query("INSERT INTO ops.image_restores (storage_key) VALUES ($1) ON CONFLICT (storage_key) DO NOTHING")
                .bind(&key)
                .execute(&state.pool)
                .await?;
        }
    }
    Ok((StatusCode::ACCEPTED, Json(json!({ "status": "restoring", "message": "正在從冷儲存還原…" }))).into_response())
}
