//! 後台「梗圖」：看梗圖與檢舉，拿掉或放回去、改標題與文字、拆開併錯的圖。只影響梗圖牆與梗圖頁，不影響文章頁。
//! 一列是一組圖（archive.meme_groups），拿掉就是整組。

use crate::audit;
use crate::auth::{Admin, Role};
use crate::error::{ApiError, ApiResult};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;

/// 這個模組用到的 SQL 都放在這裡：測試會用 pintt_admin 的身分每一句跑一次（少一個權限整頁就壞）
const LIST_SQL: &str = r"WITH r AS (
                SELECT m.group_id, count(*) AS n, array_agg(DISTINCT r.reason) AS reasons, max(r.created_at) AS last
                  FROM archive.meme_reports r JOIN archive.memes m ON m.sha256 = r.sha256 WHERE r.handled_at IS NULL GROUP BY m.group_id
          ), h AS (
                SELECT DISTINCT ON (m.group_id) m.group_id, h.hidden_at, h.hidden_by, h.note
                  FROM archive.meme_hidden h JOIN archive.memes m ON m.sha256 = h.sha256 ORDER BY m.group_id, h.hidden_at
          )
          SELECT g.id, g.title, g.ocr_text, g.description, g.flag, g.read_at, g.read_error, coalesce(r.n, 0) AS reports, coalesce(r.reasons, '{}') AS reasons,
                 h.hidden_at, h.note, w.username AS hidden_by, u.articles, u.users, u.url, u.used, i.shas
            FROM archive.meme_groups g
            LEFT JOIN r ON r.group_id = g.id
            LEFT JOIN h ON h.group_id = g.id
            LEFT JOIN admin.users w ON w.id = h.hidden_by
            LEFT JOIN LATERAL (
                SELECT count(DISTINCT m.article_id) AS articles, count(DISTINCT lower(p.user_id)) AS users, max(m.url) AS url,
                       (array_agg(DISTINCT m.article_id))[1:3] AS used
                  FROM archive.memes x JOIN archive.meme_uses m ON m.sha256 = x.sha256
                  JOIN archive.pushes p ON p.article_id = m.article_id AND p.push_hash = m.push_hash AND p.occurrence = m.occurrence
                 WHERE x.group_id = g.id) u ON true
            LEFT JOIN LATERAL (
                SELECT array_agg(encode(x.sha256, 'hex') ORDER BY (SELECT count(*) FROM archive.meme_uses m WHERE m.sha256 = x.sha256) DESC, x.sha256) AS shas
                  FROM archive.memes x JOIN archive.image_thumbs t ON t.sha256 = x.sha256 WHERE x.group_id = g.id) i ON true
           WHERE g.merged_into IS NULL
             AND CASE $1 WHEN 'reported' THEN r.n > 0 WHEN 'hidden' THEN h.group_id IS NOT NULL
                         WHEN 'flagged' THEN h.group_id IS NULL AND g.flag <> 'none' ELSE h.group_id IS NULL END
           ORDER BY r.last DESC NULLS LAST, h.hidden_at DESC NULLS LAST, u.users DESC, u.articles DESC, g.id
           LIMIT 60 OFFSET $2";
const OPEN_SQL: &str = "SELECT count(DISTINCT m.group_id) FROM archive.meme_reports r JOIN archive.memes m ON m.sha256 = r.sha256 WHERE r.handled_at IS NULL";
const EXISTS_SQL: &str = "SELECT EXISTS (SELECT 1 FROM archive.meme_groups WHERE id = $1 AND merged_into IS NULL)";
const HIDE_SQL: &str = "INSERT INTO archive.meme_hidden (sha256, hidden_by, note) SELECT sha256, $2, $3 FROM archive.memes WHERE group_id = $1 ON CONFLICT DO NOTHING";
const SHOW_SQL: &str = "DELETE FROM archive.meme_hidden WHERE sha256 IN (SELECT sha256 FROM archive.memes WHERE group_id = $1)";
const CLEAR_SQL: &str = "UPDATE archive.meme_groups SET flag = 'none' WHERE id = $1";
const EDIT_SQL: &str = "UPDATE archive.meme_groups SET title = $2, ocr_text = $3, read_at = coalesce(read_at, now()), read_frames = true WHERE id = $1";
const MINE_SQL: &str = "SELECT EXISTS (SELECT 1 FROM archive.memes WHERE sha256 = $1 AND group_id = $2)";
const DETACH_SQL: &str = "SELECT archive.detach_meme($1)";
const HANDLED_SQL: &str = "UPDATE archive.meme_reports SET handled_at = now() WHERE handled_at IS NULL AND sha256 IN (SELECT sha256 FROM archive.memes WHERE group_id = $1)";

#[derive(Deserialize)]
pub struct ListQuery {
    /// reported（預設：有待處理檢舉）、flagged（AI 覺得有疑慮）、shown（牆上的）、hidden（已拿掉）
    status: Option<String>,
    offset: Option<i64>,
}

pub async fn list(State(state): State<AppState>, me: Admin, Query(q): Query<ListQuery>) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let status = q.status.unwrap_or_else(|| "reported".into());
    if !matches!(status.as_str(), "reported" | "flagged" | "shown" | "hidden") {
        return Err(ApiError::BadRequest("狀態錯誤"));
    }
    let items: Vec<Value> = sqlx::query(LIST_SQL)
    .bind(&status)
    .bind(q.offset.unwrap_or(0).clamp(0, 100_000))
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| json!({
        "id": r.get::<i32, _>("id"), "title": r.get::<Option<String>, _>("title"), "text": r.get::<Option<String>, _>("ocr_text"),
        "description": r.get::<Option<String>, _>("description"), "flag": r.get::<String, _>("flag"), "read": r.get::<Option<DateTime<Utc>>, _>("read_at").is_some(),
        "read_error": r.get::<Option<String>, _>("read_error"), "shas": r.get::<Option<Vec<String>>, _>("shas").unwrap_or_default(),
        "reports": r.get::<i64, _>("reports"), "reasons": r.get::<Vec<String>, _>("reasons"),
        "hidden_at": r.get::<Option<DateTime<Utc>>, _>("hidden_at"), "hidden_by": r.get::<Option<String>, _>("hidden_by"),
        "note": r.get::<Option<String>, _>("note"), "articles": r.get::<i64, _>("articles"), "users": r.get::<i64, _>("users"),
        "url": r.get::<Option<String>, _>("url"), "article_ids": r.get::<Option<Vec<i64>>, _>("used").unwrap_or_default(),
    }))
    .collect();
    let open: i64 = sqlx::query_scalar(OPEN_SQL).fetch_one(&state.pool).await?;
    Ok(Json(json!({ "items": items, "open": open })))
}

fn sha_of(id: &str) -> ApiResult<Vec<u8>> {
    hex::decode(id).ok().filter(|s| s.len() == 32).ok_or(ApiError::NotFound)
}

#[derive(Deserialize)]
pub struct DecideReq {
    /// hide（整組拿掉）、show（放回去）、dismiss（檢舉不成立）、clear（AI 的疑慮不成立）、
    /// edit（改標題與文字）、detach（把 sha 這張拆出去自己一組）
    action: String,
    note: Option<String>,
    title: Option<String>,
    text: Option<String>,
    sha: Option<String>,
}

pub async fn decide(State(state): State<AppState>, me: Admin, Path(id): Path<i32>, Json(req): Json<DecideReq>) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    let note = req.note.as_deref().map(str::trim).filter(|n| !n.is_empty());
    if note.is_some_and(|n| n.chars().count() > 500) {
        return Err(ApiError::BadRequest("附註最多 500 字"));
    }
    let mut tx = state.pool.begin().await?;
    if !sqlx::query_scalar::<_, bool>(EXISTS_SQL).bind(id).fetch_one(&mut *tx).await? {
        return Err(ApiError::NotFound);
    }
    let mut detail = json!({ "note": note });
    match req.action.as_str() {
        "hide" => {
            sqlx::query(HIDE_SQL)
                .bind(id).bind(me.id).bind(note).execute(&mut *tx).await?;
        }
        "show" => {
            sqlx::query(SHOW_SQL).bind(id).execute(&mut *tx).await?;
        }
        "dismiss" => {}
        "clear" => {
            sqlx::query(CLEAR_SQL).bind(id).execute(&mut *tx).await?;
        }
        "edit" => {
            let title = req.title.as_deref().map(str::trim).filter(|t| !t.is_empty()).ok_or(ApiError::BadRequest("標題不能空白"))?;
            let text = req.text.as_deref().map(str::trim).unwrap_or("");
            if title.chars().count() > 60 || text.chars().count() > 1000 {
                return Err(ApiError::BadRequest("標題最多 60 字、文字最多 1000 字"));
            }
            // 記成讀過：之後 AI 不會再蓋掉
            sqlx::query(EDIT_SQL)
                .bind(id).bind(title).bind(text).execute(&mut *tx).await?;
            detail = json!({ "title": title });
        }
        "detach" => {
            let sha = sha_of(req.sha.as_deref().unwrap_or(""))?;
            let mine: bool = sqlx::query_scalar(MINE_SQL).bind(&sha).bind(id).fetch_one(&mut *tx).await?;
            let to: Option<i32> = if mine { sqlx::query_scalar(DETACH_SQL).bind(&sha).fetch_one(&mut *tx).await? } else { None };
            let Some(to) = to else { return Err(ApiError::BadRequest("這張圖不能拆")) };
            detail = json!({ "to": to });
        }
        _ => return Err(ApiError::BadRequest("操作錯誤")),
    }
    if matches!(req.action.as_str(), "hide" | "show" | "dismiss") {
        sqlx::query(HANDLED_SQL)
            .bind(id).execute(&mut *tx).await?;
    }
    audit::log(&mut *tx, &me.actor(), &format!("meme_{}", req.action), Some("meme"), Some(id.to_string()), detail).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}

/// 縮圖（已拿掉的也看得到，才能判斷要不要放回去）
pub async fn thumb(me: Admin, Path(id): Path<String>) -> ApiResult<Response> {
    me.require(Role::Observer)?;
    let h = hex::encode(sha_of(&id)?);
    let dir = std::env::var("THUMB_DIR").unwrap_or_else(|_| "/data/thumbs".into());
    let path = std::path::Path::new(&dir).join(&h[0..2]).join(format!("{h}.webp"));
    let Ok(Ok(b)) = tokio::task::spawn_blocking(move || std::fs::read(path)).await else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    let mut res = b.into_response();
    res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("image/webp"));
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 後台梗圖頁用到的每一句 SQL，都以 pintt_admin 的身分跑一次。
    /// 0101–0103 加了 archive.image_thumbs 的 JOIN 卻沒給讀取權限，正式站整頁「內部錯誤」；這個測試就是防這個。
    #[tokio::test]
    async fn every_meme_query_runs_as_the_admin_role() -> anyhow::Result<()> {
        let Ok(url) = std::env::var("PINTT_TEST_DB") else { return Ok(()) };
        assert!(url.contains("@127.0.0.1:") || url.contains("@localhost:"));
        let pool = sqlx::PgPool::connect(&url).await?;
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT 1 FROM meta.test_database").execute(&mut *tx).await?;
        sqlx::query("SET LOCAL ROLE pintt_admin").execute(&mut *tx).await?;
        for status in ["reported", "flagged", "shown", "hidden"] {
            sqlx::query(LIST_SQL).bind(status).bind(0i64).fetch_all(&mut *tx).await.map_err(|e| anyhow::anyhow!("列表（{status}）：{e}"))?;
        }
        let sha = vec![7u8; 32];
        sqlx::query_scalar::<_, i64>(OPEN_SQL).fetch_one(&mut *tx).await?;
        sqlx::query_scalar::<_, bool>(EXISTS_SQL).bind(-1).fetch_one(&mut *tx).await?;
        sqlx::query(HIDE_SQL).bind(-1).bind(None::<i32>).bind(None::<&str>).execute(&mut *tx).await?;
        sqlx::query(SHOW_SQL).bind(-1).execute(&mut *tx).await?;
        sqlx::query(CLEAR_SQL).bind(-1).execute(&mut *tx).await?;
        sqlx::query(EDIT_SQL).bind(-1).bind("標題").bind("文字").execute(&mut *tx).await?;
        sqlx::query_scalar::<_, bool>(MINE_SQL).bind(&sha).bind(-1).fetch_one(&mut *tx).await?;
        sqlx::query_scalar::<_, Option<i32>>(DETACH_SQL).bind(&sha).fetch_one(&mut *tx).await?;
        sqlx::query(HANDLED_SQL).bind(-1).execute(&mut *tx).await?;
        tx.rollback().await?;
        Ok(())
    }
}
