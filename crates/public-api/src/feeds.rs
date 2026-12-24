//! 分享圖卡與 RSS 用的精簡資料（圖和 XML 由 public-web 產生）；以及「上過首頁即時熱門」的紀錄。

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
        "SELECT a.id, a.board, a.board_title, a.title, a.author, a.posted_ts, a.hot, a.net_push, a.push_up, a.push_down, a.push_arrow,
                left(a.body, 2000) AS body, d.digest ->> 'summary' AS summary,
                a.net_push - coalesce(
                  (SELECT h.net_push FROM pub.heat h WHERE h.article_id = a.id AND h.taken_at <= now() - interval '1 hour' ORDER BY h.taken_at DESC LIMIT 1),
                  CASE WHEN a.posted_ts > now() - interval '2 hours' THEN 0 END) AS gain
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
    let mk = crate::Masker::new(&s);
    let title: Option<String> = r.get("title");
    // 圖上的三則推文每篇固定（同一張圖才能快取）；帳號照站上的遮蔽設定
    let pushes: Vec<Value> = sqlx::query(crate::PUSH_PREVIEW_SQL)
        .bind(vec![r.get::<i64, _>("id")])
        .bind(crate::PREVIEW_POOL)
        .bind(true)
        .fetch_all(&state.pool)
        .await?
        .iter()
        .map(|p| json!({
            "tag": p.get::<String, _>("tag"), "user_id": p.get::<Option<String>, _>("user_id").map(|u| mk.id(&u)),
            "content": p.get::<Option<String>, _>("content").map(|c| crate::clip(&c, crate::PREVIEW_CHARS)),
        }))
        .collect();
    Ok(Json(json!({
        "board": r.get::<String, _>("board"), "board_title": r.get::<String, _>("board_title"),
        "title": title, "posted_ts": r.get::<DateTime<Utc>, _>("posted_ts"),
        "author": mk.author(&r.get::<String, _>("author")),
        "hot": r.get::<bool, _>("hot"), "net": r.get::<i32, _>("net_push"), "up": r.get::<i32, _>("push_up"), "down": r.get::<i32, _>("push_down"),
        "arrow": r.get::<i32, _>("push_arrow"), "gain": r.get::<Option<i32>, _>("gain"),
        "summary": r.get::<Option<String>, _>("summary"),
        "excerpt": r.get::<Option<String>, _>("body").and_then(|b| pintt_common::ptt_text::excerpt(title.as_deref(), &mk.body(&b), 140)),
        "pushes": pushes,
    })))
}

/// 首頁那一頁的資料 →（文章編號, 一小時內增加的淨推文）。沒有增加的不算：那是深夜拿來補滿版面的舊文
pub fn trending_rows(home: &Value) -> (Vec<i64>, Vec<i32>) {
    home["items"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[])
        .iter()
        .filter_map(|it| Some((it["id"].as_i64()?, i32::try_from(it["gain"].as_i64()?).ok()?)))
        .filter(|(_, gain)| *gain > 0)
        .unzip()
}

async fn record_trending(state: &AppState) -> ApiResult<i32> {
    let home = crate::home_default(state).await?;
    let (ids, gains) = trending_rows(&home);
    if ids.is_empty() {
        return Ok(0);
    }
    // 只記第一次出現的；公開與否、是不是補回的舊文由資料庫那邊再確認一次（pub.record_trending）
    Ok(sqlx::query_scalar("SELECT pub.record_trending($1, $2)").bind(&ids).bind(&gains).fetch_one(&state.pool).await?)
}

/// 每 90 秒看一次首頁即時熱門第一頁，把新上榜的文章記進 archive.trend_seen。
/// 頻道推播（notifier）和全站 RSS 都以這份紀錄為準：只要上過首頁即時熱門就算，不論是不是爆文。
/// 用的是訪客看到的同一份首頁資料（30 秒快取），所以多數時候不會多查資料庫。
pub async fn trend_loop(state: AppState) {
    tokio::time::sleep(std::time::Duration::from_secs(45)).await;
    loop {
        match record_trending(&state).await {
            Ok(n) if n > 0 => tracing::info!(n, "新上首頁即時熱門的文章已記錄"),
            Ok(_) => {}
            Err(e) => tracing::warn!(status = %e.0, reason = e.1, "記錄首頁即時熱門失敗"),
        }
        tokio::time::sleep(std::time::Duration::from_secs(90)).await;
    }
}

#[derive(Deserialize)]
pub struct FeedQuery {
    board: Option<String>,
    topic: Option<String>,
}

/// GET /api/feed?board=&topic=：RSS 的內容。
/// - 全站：上過首頁即時熱門的文章，剛上榜的在前（seen_at = 第一次上榜的時間）；紀錄還是空的（剛部署）就先用下面那一種
/// - 看板、話題：最新的幾篇「有收錄價值」的公開文章（爆文，或有鄉民摘要的；和 sitemap 同一批）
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
    let to_item = |r: &sqlx::postgres::PgRow| json!({
        "board": r.get::<String, _>("board"), "board_title": r.get::<String, _>("board_title"), "ptt_id": r.get::<String, _>("ptt_id"),
        "title": r.get::<Option<String>, _>("title"), "posted_ts": r.get::<DateTime<Utc>, _>("posted_ts"),
        "seen_at": r.get::<Option<DateTime<Utc>>, _>("seen_at"),
        "hot": r.get::<bool, _>("hot"), "net": r.get::<i32, _>("net_push"),
        "summary": r.get::<Option<String>, _>("summary"), "head": r.get::<Option<String>, _>("head"),
    });
    if board.is_none() && topic.is_none() {
        let items: Vec<Value> = sqlx::query(
            "SELECT a.board, a.board_title, a.ptt_id, a.title, a.posted_ts, t.first_seen_at AS seen_at, a.hot, a.net_push,
                    d.digest ->> 'summary' AS summary, left(a.body, $2) AS head
               FROM pub.trend_seen t JOIN pub.articles a ON a.id = t.article_id LEFT JOIN pub.push_digests d ON d.article_id = a.id
              WHERE t.first_seen_at > now() - interval '14 days' AND ($1::timestamptz IS NULL OR a.posted_ts >= $1)
              ORDER BY t.first_seen_at DESC, t.article_id DESC LIMIT $3",
        )
        .bind(cutoff)
        .bind(BODY_HEAD)
        .bind(FEED_ITEMS)
        .fetch_all(&state.pool)
        .await?
        .iter()
        .map(to_item)
        .collect();
        if !items.is_empty() {
            return Ok(Json(json!({ "site": crate::site_info(&s), "board": board, "board_title": board_title, "topic": Value::Null, "trending": true, "items": items })));
        }
    }
    let items: Vec<Value> = sqlx::query(
        "SELECT a.board, a.board_title, a.ptt_id, a.title, a.posted_ts, NULL::timestamptz AS seen_at, a.hot, a.net_push, d.digest ->> 'summary' AS summary, left(a.body, $4) AS head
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
    .map(to_item)
    .collect();
    Ok(Json(json!({
        "site": crate::site_info(&s), "board": board, "board_title": board_title, "topic": topic.map(|(_, name)| name), "items": items,
    })))
}

#[cfg(test)]
mod trend_tests {
    use super::*;

    #[test]
    fn only_items_that_gained_pushes_count_as_trending() {
        let home = json!({ "items": [{ "id": 11, "gain": 40 }, { "id": 12, "gain": 0 }, { "id": 13 }, { "id": 14, "gain": 3 }, { "gain": 9 }] });
        assert_eq!(trending_rows(&home), (vec![11, 14], vec![40, 3]));
        assert_eq!(trending_rows(&json!({ "redirect_topic": "x" })), (vec![], vec![]));
    }
}
