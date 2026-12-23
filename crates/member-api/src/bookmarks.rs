//! 會員收藏文章與梗圖。只能收藏公開站看得到的文章；列表與匯出都在這裡（匯出由瀏覽器把列表存成 JSON）。

use crate::auth::Member;
use crate::error::{ApiError, ApiResult};
use crate::AppState;
use axum::extract::{Path, State};
use axum::Json;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::Row;

/// 每位會員最多收藏幾篇
const LIMIT: i32 = 2000;

/// 只回傳收藏的文章 id（頁面用來顯示星號是否已收藏）
pub async fn ids(State(state): State<AppState>, m: Member) -> ApiResult<Json<Value>> {
    let ids: Vec<i64> = sqlx::query_scalar("SELECT article_id FROM members.bookmarks WHERE member_id = $1")
        .bind(m.id)
        .fetch_all(&state.pool)
        .await?;
    Ok(Json(json!({ "ids": ids })))
}

pub async fn list(State(state): State<AppState>, m: Member) -> ApiResult<Json<Value>> {
    let rows = sqlx::query("SELECT * FROM members.bookmark_list($1)").bind(m.id).fetch_all(&state.pool).await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.get::<i64, _>("article_id"),
                "saved_at": r.get::<DateTime<Utc>, _>("saved_at"),
                "available": r.get::<bool, _>("available"),
                "board": r.get::<Option<String>, _>("board"),
                "board_title": r.get::<Option<String>, _>("board_title"),
                "ptt_id": r.get::<Option<String>, _>("ptt_id"),
                "title": r.get::<Option<String>, _>("title"),
                "posted_ts": r.get::<Option<DateTime<Utc>>, _>("posted_ts"),
                "net": r.get::<Option<i32>, _>("net_push"),
            })
        })
        .collect();
    Ok(Json(json!({ "items": items, "limit": LIMIT })))
}

pub async fn add(State(state): State<AppState>, m: Member, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let r: String = sqlx::query_scalar("SELECT members.bookmark_add($1, $2, $3)")
        .bind(m.id)
        .bind(id)
        .bind(LIMIT)
        .fetch_one(&state.pool)
        .await?;
    match r.as_str() {
        "ok" | "exists" => Ok(Json(json!({ "ok": true }))),
        "full" => Err(ApiError::BadRequest("收藏已達上限（2000 篇），請先移除一些")),
        _ => Err(ApiError::NotFound),
    }
}

pub async fn remove(State(state): State<AppState>, m: Member, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    sqlx::query("DELETE FROM members.bookmarks WHERE member_id = $1 AND article_id = $2")
        .bind(m.id)
        .bind(id)
        .execute(&state.pool)
        .await?;
    Ok(Json(json!({ "ok": true })))
}

/// 收藏的梗圖頁編號
pub async fn meme_ids(State(state): State<AppState>, m: Member) -> ApiResult<Json<Value>> {
    let ids: Vec<i32> = sqlx::query_scalar("SELECT members.meme_bookmark_ids($1)").bind(m.id).fetch_all(&state.pool).await?;
    Ok(Json(json!({ "ids": ids })))
}

pub async fn meme_list(State(state): State<AppState>, m: Member) -> ApiResult<Json<Value>> {
    let items: Vec<Value> = sqlx::query("SELECT * FROM members.meme_bookmark_list($1)")
        .bind(m.id)
        .fetch_all(&state.pool)
        .await?
        .iter()
        .map(|r| {
            let sha: Option<String> = r.get("sha");
            let thumb = sha.filter(|_| r.get::<Option<bool>, _>("has_thumb") == Some(true)).map(|s| format!("/api/th/{s}.webp"));
            json!({
                "page": r.get::<i32, _>("group_id"), "saved_at": r.get::<DateTime<Utc>, _>("saved_at"), "available": r.get::<bool, _>("available"),
                "title": r.get::<Option<String>, _>("title"), "text": r.get::<Option<String>, _>("ocr_text"),
                "description": r.get::<Option<String>, _>("description"), "thumb": thumb, "url": r.get::<Option<String>, _>("url"),
                "width": r.get::<Option<i32>, _>("width"), "height": r.get::<Option<i32>, _>("height"), "animated": r.get::<Option<bool>, _>("animated"),
            })
        })
        .collect();
    Ok(Json(json!({ "items": items, "limit": LIMIT })))
}

pub async fn meme_add(State(state): State<AppState>, m: Member, Path(id): Path<i32>) -> ApiResult<Json<Value>> {
    let r: String = sqlx::query_scalar("SELECT members.meme_bookmark_add($1, $2, $3)").bind(m.id).bind(id).bind(LIMIT).fetch_one(&state.pool).await?;
    match r.as_str() {
        "ok" | "exists" => Ok(Json(json!({ "ok": true }))),
        "full" => Err(ApiError::BadRequest("收藏已達上限（2000 張），請先移除一些")),
        _ => Err(ApiError::NotFound),
    }
}

pub async fn meme_remove(State(state): State<AppState>, m: Member, Path(id): Path<i32>) -> ApiResult<Json<Value>> {
    sqlx::query("SELECT members.meme_bookmark_remove($1, $2)").bind(m.id).bind(id).execute(&state.pool).await?;
    Ok(Json(json!({ "ok": true })))
}
