//! 分享圖卡與 RSS 用的精簡資料（圖和 XML 由 public-web 產生）。

use crate::{ApiError, ApiResult, AppState};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;

/// RSS 一次給幾篇
const FEED_ITEMS: i64 = 30;
/// RSS 的摘要沒有「鄉民怎麼說」時，取內文開頭這麼多字交給前台整理（去掉標頭、引文、網址）
const BODY_HEAD: i32 = 800;

/// GET /api/card/{看板}/{文章代碼}：分享圖卡上的字。只給公開文章；不記瀏覽
pub async fn card(State(state): State<AppState>, Path((board, pid)): Path<(String, String)>) -> ApiResult<Json<Value>> {
    let missing = ApiError(StatusCode::NOT_FOUND, "not_found");
    if !crate::valid_board(&board) || !crate::valid_ptt_id(&pid) {
        return Err(missing);
    }
    let s = state.live.get();
    let Some(r) = sqlx::query(
        "SELECT a.board, a.board_title, a.title, a.posted_ts, a.hot, a.net_push, a.push_up, a.push_down, d.digest ->> 'summary' AS summary
           FROM pub.articles a LEFT JOIN pub.push_digests d ON d.article_id = a.id
          WHERE a.board = $1 AND a.ptt_id = $2",
    )
    .bind(&board)
    .bind(&pid)
    .fetch_optional(&state.pool)
    .await?
    else {
        return Err(missing);
    };
    if crate::public_cutoff(&s).is_some_and(|c| r.get::<DateTime<Utc>, _>("posted_ts") < c) {
        return Err(missing);
    }
    Ok(Json(json!({
        "board": r.get::<String, _>("board"), "board_title": r.get::<String, _>("board_title"),
        "title": r.get::<Option<String>, _>("title"), "posted_ts": r.get::<DateTime<Utc>, _>("posted_ts"),
        "hot": r.get::<bool, _>("hot"), "net": r.get::<i32, _>("net_push"), "up": r.get::<i32, _>("push_up"), "down": r.get::<i32, _>("push_down"),
        "summary": r.get::<Option<String>, _>("summary"),
    })))
}

#[derive(Deserialize)]
pub struct FeedQuery {
    board: Option<String>,
    topic: Option<String>,
}

/// GET /api/feed?board=&topic=：RSS 的內容。最新的幾篇「有收錄價值」的公開文章（爆文，或有鄉民摘要的；和 sitemap 同一批）
pub async fn feed(State(state): State<AppState>, Query(q): Query<FeedQuery>) -> ApiResult<Json<Value>> {
    let missing = ApiError(StatusCode::NOT_FOUND, "not_found");
    let s = state.live.get();
    let cutoff = crate::public_cutoff(&s);
    let board = q.board.as_deref().filter(|b| !b.is_empty());
    let board_title: Option<String> = match board {
        Some(b) if crate::valid_board(b) => Some(sqlx::query_scalar("SELECT title FROM pub.boards WHERE name = $1").bind(b).fetch_optional(&state.pool).await?.ok_or(ApiError(StatusCode::NOT_FOUND, "not_found"))?),
        Some(_) => return Err(missing),
        None => None,
    };
    // 話題：別名、舊名稱都認，回正式名稱（前台用它組網址）；沒有話題頁的不給訂閱
    let topic: Option<(i64, String)> = match q.topic.as_deref().map(str::trim).filter(|t| !t.is_empty() && t.chars().count() <= 60) {
        Some(t) => {
            let hit: Option<(i64, String)> = sqlx::query_as("SELECT id, name FROM pub.topic_alias WHERE alias = $1")
                .bind(pintt_common::topic_key::topic_key(t))
                .fetch_optional(&state.pool)
                .await?;
            match hit {
                Some((id, name)) if crate::topic_list(&state).await?.iter().any(|(w, _)| *w == name) => Some((id, name)),
                _ => return Err(missing),
            }
        }
        None => None,
    };
    let items: Vec<Value> = sqlx::query(
        "SELECT a.board, a.board_title, a.ptt_id, a.title, a.posted_ts, a.hot, a.net_push, d.digest ->> 'summary' AS summary, left(a.body, $4) AS head
           FROM pub.indexable_articles a LEFT JOIN pub.push_digests d ON d.article_id = a.id
          WHERE ($1::text IS NULL OR a.board = $1) AND ($2::timestamptz IS NULL OR a.posted_ts >= $2)
            AND ($3::bigint IS NULL OR EXISTS (SELECT 1 FROM pub.article_topic_list x WHERE x.article_id = a.id AND x.topic_id = $3))
          ORDER BY a.posted_ts DESC LIMIT $5",
    )
    .bind(board)
    .bind(cutoff)
    .bind(topic.as_ref().map(|(id, _)| *id))
    .bind(BODY_HEAD)
    .bind(FEED_ITEMS)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| json!({
        "board": r.get::<String, _>("board"), "board_title": r.get::<String, _>("board_title"), "ptt_id": r.get::<String, _>("ptt_id"),
        "title": r.get::<Option<String>, _>("title"), "posted_ts": r.get::<DateTime<Utc>, _>("posted_ts"),
        "hot": r.get::<bool, _>("hot"), "net": r.get::<i32, _>("net_push"),
        "summary": r.get::<Option<String>, _>("summary"), "head": r.get::<Option<String>, _>("head"),
    }))
    .collect();
    Ok(Json(json!({
        "site": crate::site_info(&s), "board": board, "board_title": board_title, "topic": topic.map(|(_, name)| name), "items": items,
    })))
}
