//! 沒登入的收藏：編號只存在讀者的瀏覽器，這裡把一批編號換成目前公開看得到的標題與縮圖。
//! 只讀 pub.*：已經下架、遮蔽或拿掉的一律回 available=false，不帶標題與圖片。什麼都不保存。

use crate::{ApiResult, AppState};
use axum::extract::State;
use axum::Json;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use std::collections::HashMap;

/// 每一種一次最多查幾個（和瀏覽器端的上限一樣）
const MAX: usize = 500;

#[derive(Deserialize)]
pub struct Req {
    #[serde(default)]
    articles: Vec<i64>,
    #[serde(default)]
    memes: Vec<i32>,
    #[serde(default)]
    links: Vec<i64>,
}

pub(crate) const ARTICLES_SQL: &str = "SELECT a.id, a.board, a.board_title, a.ptt_id, a.title, a.posted_ts, a.net_push
       FROM pub.articles a WHERE a.id = ANY($1) AND ($2::timestamptz IS NULL OR a.posted_ts >= $2)";

/// 併進別組的換成留下的那組；拿掉的、出處都下架的查不到
pub(crate) const MEMES_SQL: &str = "
    WITH x AS (
        SELECT q.id AS asked, coalesce((SELECT v.merged_into FROM pub.meme_moved v WHERE v.id = q.id), q.id) AS id FROM unnest($1::integer[]) AS q(id)
    )
    SELECT x.asked, x.id, i.title, i.ocr_text, i.description, i.sha, i.width, i.height, i.animated, i.has_thumb, i.url
      FROM x JOIN LATERAL (
        SELECT p.title, p.ocr_text, p.description, encode(m.sha256, 'hex') AS sha, m.width, m.height, m.animated, m.has_thumb, u.url
          FROM pub.meme_groups p JOIN pub.memes m ON m.group_id = p.id
          JOIN LATERAL (SELECT max(v.url) AS url, count(*) AS n FROM pub.meme_uses v WHERE v.sha256 = m.sha256) u ON u.n > 0
         WHERE p.id = x.id ORDER BY m.has_thumb DESC, u.n DESC, m.sha256 LIMIT 1) i ON true";

/// POST /api/bookmarks  {"articles":[編號…],"memes":[梗圖頁編號…],"links":[連結編號…]}
/// 回傳的每一項照送來的順序，id 是送來的那個編號。
pub async fn resolve(State(state): State<AppState>, Json(mut q): Json<Req>) -> ApiResult<Json<Value>> {
    q.articles.truncate(MAX);
    q.memes.truncate(MAX);
    q.links.truncate(MAX);
    let s = state.live.get();

    let mut articles: HashMap<i64, Value> = HashMap::new();
    if !q.articles.is_empty() {
        for r in sqlx::query(ARTICLES_SQL).bind(&q.articles).bind(crate::public_cutoff(&s)).fetch_all(&state.pool).await? {
            let id: i64 = r.get("id");
            articles.insert(id, json!({
                "id": id, "available": true, "board": r.get::<String, _>("board"), "board_title": r.get::<String, _>("board_title"),
                "ptt_id": r.get::<String, _>("ptt_id"), "title": r.get::<Option<String>, _>("title"),
                "posted_ts": r.get::<DateTime<Utc>, _>("posted_ts"), "net": r.get::<i32, _>("net_push"),
            }));
        }
    }

    let mut memes: HashMap<i32, Value> = HashMap::new();
    if !q.memes.is_empty() && s.bool("memes.enabled") {
        for r in sqlx::query(MEMES_SQL).bind(&q.memes).fetch_all(&state.pool).await? {
            let asked: i32 = r.get("asked");
            let sha: String = r.get("sha");
            memes.insert(asked, json!({
                "id": asked, "page": r.get::<i32, _>("id"), "available": true, "title": r.get::<Option<String>, _>("title"),
                "text": r.get::<Option<String>, _>("ocr_text"), "description": r.get::<Option<String>, _>("description"),
                "thumb": r.get::<bool, _>("has_thumb").then(|| format!("/api/th/{sha}.webp")), "url": r.get::<Option<String>, _>("url"),
                "width": r.get::<i32, _>("width"), "height": r.get::<i32, _>("height"), "animated": r.get::<bool, _>("animated"),
            }));
        }
    }

    let links = crate::links::cards(&state, &q.links).await?;
    let gone = |id: Value| json!({ "id": id, "available": false });
    Ok(Json(json!({
        "articles": q.articles.iter().map(|id| articles.remove(id).unwrap_or_else(|| gone(json!(id)))).collect::<Vec<_>>(),
        "memes": q.memes.iter().map(|id| memes.remove(id).unwrap_or_else(|| gone(json!(id)))).collect::<Vec<_>>(),
        "links": q.links.iter().zip(links).map(|(id, l)| match l {
            Some(l) => json!({ "id": id, "available": true, "link": l }),
            None => gone(json!(id)),
        }).collect::<Vec<_>>(),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 以 pintt_public 的身分跑：只讀得到 pub.*，下架的文章查不到
    #[tokio::test]
    async fn resolves_only_public_items_as_the_public_role() -> anyhow::Result<()> {
        let Ok(url) = std::env::var("PINTT_TEST_DB") else { return Ok(()) };
        assert!(url.contains("@127.0.0.1:") || url.contains("@localhost:"));
        let pool = sqlx::PgPool::connect(&url).await?;
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT 1 FROM meta.test_database").execute(&mut *tx).await?;
        sqlx::raw_sql("
          INSERT INTO archive.boards(name) VALUES ('TestBmPub');
          INSERT INTO archive.articles (board_id,ptt_id,index_author,index_title,title,posted_ts,captured_at,state,latest_body,net_push,hot_at)
          SELECT id,'M.1700000002.A.123','tester','bmpub','bmpub',now()-interval '1 day',now(),'public','body',150,now() FROM archive.boards WHERE name='TestBmPub';
        ").execute(&mut *tx).await?;
        let art: i64 = sqlx::query_scalar("SELECT id FROM archive.articles WHERE index_title='bmpub'").fetch_one(&mut *tx).await?;
        for (hidden, n) in [(false, 1), (true, 0)] {
            sqlx::query("UPDATE archive.articles SET public_hidden = $2 WHERE id = $1").bind(art).bind(hidden).execute(&mut *tx).await?;
            sqlx::query("SET LOCAL ROLE pintt_public").execute(&mut *tx).await?;
            let rows = sqlx::query(ARTICLES_SQL).bind(vec![art, -1]).bind(None::<DateTime<Utc>>).fetch_all(&mut *tx).await?;
            assert_eq!(rows.len(), n, "public_hidden = {hidden}");
            sqlx::query(MEMES_SQL).bind(vec![1i32, 2]).fetch_all(&mut *tx).await?;
            sqlx::query("RESET ROLE").execute(&mut *tx).await?;
        }
        tx.rollback().await?;
        Ok(())
    }
}
