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

/// 收藏的連結編號（轉貼排行的連結）
pub async fn link_ids(State(state): State<AppState>, m: Member) -> ApiResult<Json<Value>> {
    let ids: Vec<i64> = sqlx::query_scalar("SELECT link_id FROM members.link_bookmarks WHERE member_id = $1").bind(m.id).fetch_all(&state.pool).await?;
    Ok(Json(json!({ "ids": ids })))
}

/// 只有編號與收藏時間：標題、圖片由瀏覽器向公開 API 查（只回目前公開看得到的）
pub async fn link_list(State(state): State<AppState>, m: Member) -> ApiResult<Json<Value>> {
    let items: Vec<Value> = sqlx::query("SELECT link_id, created_at FROM members.link_bookmarks WHERE member_id = $1 ORDER BY created_at DESC, link_id")
        .bind(m.id)
        .fetch_all(&state.pool)
        .await?
        .iter()
        .map(|r| json!({ "id": r.get::<i64, _>("link_id"), "saved_at": r.get::<DateTime<Utc>, _>("created_at") }))
        .collect();
    Ok(Json(json!({ "items": items, "limit": LIMIT })))
}

pub async fn link_add(State(state): State<AppState>, m: Member, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let r: String = sqlx::query_scalar("SELECT members.link_bookmark_add($1, $2, $3)").bind(m.id).bind(id).bind(LIMIT).fetch_one(&state.pool).await?;
    match r.as_str() {
        "ok" | "exists" => Ok(Json(json!({ "ok": true }))),
        "full" => Err(ApiError::BadRequest("收藏已達上限（2000 個），請先移除一些")),
        _ => Err(ApiError::NotFound),
    }
}

pub async fn link_remove(State(state): State<AppState>, m: Member, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    sqlx::query("DELETE FROM members.link_bookmarks WHERE member_id = $1 AND link_id = $2").bind(m.id).bind(id).execute(&state.pool).await?;
    Ok(Json(json!({ "ok": true })))
}

/// 一次最多匯入幾筆（每一種；和瀏覽器端的上限一樣）
const IMPORT_MAX: usize = 500;

#[derive(serde::Deserialize)]
pub struct ImportReq {
    #[serde(default)]
    articles: Vec<i64>,
    #[serde(default)]
    memes: Vec<i32>,
    #[serde(default)]
    links: Vec<i64>,
}

/// 登入後把瀏覽器裡的收藏匯進帳戶：看不到的、已經有的、超過上限的略過
pub async fn import(State(state): State<AppState>, m: Member, Json(mut q): Json<ImportReq>) -> ApiResult<Json<Value>> {
    q.articles.truncate(IMPORT_MAX);
    q.memes.truncate(IMPORT_MAX);
    q.links.truncate(IMPORT_MAX);
    let r = sqlx::query("SELECT articles, memes, links FROM members.bookmark_import($1, $2, $3, $4, $5)")
        .bind(m.id)
        .bind(&q.articles)
        .bind(&q.memes)
        .bind(&q.links)
        .bind(LIMIT)
        .fetch_one(&state.pool)
        .await?;
    Ok(Json(json!({ "ok": true, "articles": r.get::<i32, _>("articles"), "memes": r.get::<i32, _>("memes"), "links": r.get::<i32, _>("links") })))
}

#[cfg(test)]
mod tests {
    /// 以 pintt_member 的身分跑收藏連結與匯入：權限少一個就會在這裡失敗
    #[tokio::test]
    async fn link_bookmarks_and_import_work_as_the_member_role() -> anyhow::Result<()> {
        let Ok(url) = std::env::var("PINTT_TEST_DB") else { return Ok(()) };
        assert!(url.contains("@127.0.0.1:") || url.contains("@localhost:"));
        let pool = sqlx::PgPool::connect(&url).await?;
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT 1 FROM meta.test_database").execute(&mut *tx).await?;
        sqlx::raw_sql("
          INSERT INTO archive.boards(name) VALUES ('TestBm');
          INSERT INTO archive.articles (board_id,ptt_id,index_author,index_title,title,posted_ts,captured_at,state,latest_body,net_push,hot_at)
          SELECT id,'M.1700000001.A.123','tester','bm','bm',now()-interval '1 day',now(),'public','body',150,now() FROM archive.boards WHERE name='TestBm';
          INSERT INTO archive.article_links(article_id,url) SELECT id,'https://example.org/bm' FROM archive.articles WHERE index_title='bm';
          INSERT INTO archive.link_previews(url,host,status,title) VALUES('https://example.org/bm','example.org','ok','有標題'),('https://example.org/nobody','example.org','ok','沒人貼');
          INSERT INTO members.accounts(username,email_hash,password_hash,perm_alive_new,perm_alive_old,perm_del_expired,perm_del_self,perm_del_mod,perm_del_unknown,perm_images,perm_board)
          VALUES('bmtester',decode(repeat('ab',32),'hex'),'x',true,true,false,false,false,false,false,false);
        ").execute(&mut *tx).await?;
        let me: i64 = sqlx::query_scalar("SELECT id FROM members.accounts WHERE username='bmtester'").fetch_one(&mut *tx).await?;
        let art: i64 = sqlx::query_scalar("SELECT id FROM archive.articles WHERE index_title='bm'").fetch_one(&mut *tx).await?;
        let shown: i64 = sqlx::query_scalar("SELECT id FROM archive.link_previews WHERE url='https://example.org/bm'").fetch_one(&mut *tx).await?;
        let unseen: i64 = sqlx::query_scalar("SELECT id FROM archive.link_previews WHERE url='https://example.org/nobody'").fetch_one(&mut *tx).await?;
        assert!(sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM pub.articles WHERE id = $1)").bind(art).fetch_one(&mut *tx).await?, "測試文章要是公開的");
        sqlx::query("SET LOCAL ROLE pintt_member").execute(&mut *tx).await?;
        let add = "SELECT members.link_bookmark_add($1, $2, $3)";
        assert_eq!(sqlx::query_scalar::<_, String>(add).bind(me).bind(unseen).bind(10).fetch_one(&mut *tx).await?, "not_found", "沒有公開文章貼的連結不能收藏");
        assert_eq!(sqlx::query_scalar::<_, String>(add).bind(me).bind(shown).bind(0).fetch_one(&mut *tx).await?, "full");
        assert_eq!(sqlx::query_scalar::<_, String>(add).bind(me).bind(shown).bind(10).fetch_one(&mut *tx).await?, "ok");
        assert_eq!(sqlx::query_scalar::<_, String>(add).bind(me).bind(shown).bind(10).fetch_one(&mut *tx).await?, "exists");
        assert_eq!(sqlx::query_scalar::<_, Vec<i64>>("SELECT array_agg(link_id) FROM members.link_bookmarks WHERE member_id = $1").bind(me).fetch_one(&mut *tx).await?, vec![shown]);
        sqlx::query("DELETE FROM members.link_bookmarks WHERE member_id = $1 AND link_id = $2").bind(me).bind(shown).execute(&mut *tx).await?;
        // 匯入：看得到的進去，看不到的與不存在的略過；再匯一次不重複
        let import = "SELECT articles, memes, links FROM members.bookmark_import($1, $2, $3, $4, $5)";
        let r: (i32, i32, i32) = sqlx::query_as(import).bind(me).bind(vec![art, -5]).bind(vec![-1i32]).bind(vec![shown, unseen]).bind(10).fetch_one(&mut *tx).await?;
        assert_eq!(r, (1, 0, 1));
        let r: (i32, i32, i32) = sqlx::query_as(import).bind(me).bind(vec![art]).bind(Vec::<i32>::new()).bind(vec![shown]).bind(10).fetch_one(&mut *tx).await?;
        assert_eq!(r, (0, 0, 0));
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM members.bookmarks WHERE member_id = $1").bind(me).fetch_one(&mut *tx).await?, 1);
        tx.rollback().await?;
        Ok(())
    }
}
