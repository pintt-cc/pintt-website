//! IndexNow（https://www.indexnow.org）：把新公開的文章網址一次送給 Bing、Yandex、Naver 等搜尋引擎。
//! 金鑰放在 seo.indexnow，公開站在 /indexnow.txt 提供，搜尋引擎用它確認通知真的來自本站。

use crate::Ctx;
use anyhow::{bail, Result};
use serde_json::json;
use std::time::Duration;
use tracing::{info, warn};

const ENDPOINT: &str = "https://api.indexnow.org/indexnow";
/// 協定規定每次最多 10,000 個網址
const MAX_URLS: i64 = 10_000;

/// 只接受 https://主機名稱 這種形式（不帶路徑），取出主機名稱
pub fn host_of(base: &str) -> Option<&str> {
    let h = base.strip_prefix("https://")?;
    (!h.is_empty() && h.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')).then_some(h)
}

pub async fn run(ctx: &Ctx) -> Result<()> {
    let s = ctx.live.get();
    if !s.bool("site.indexable") || !s.bool("seo.indexnow.enabled") {
        return Ok(());
    }
    let base = s.text("member.base_url").trim_end_matches('/').to_string();
    let Some(host) = host_of(&base) else {
        warn!("網站網址（member.base_url）不是 https://主機名稱，略過 IndexNow");
        return Ok(());
    };
    let key: String = sqlx::query_scalar("SELECT key FROM seo.indexnow").fetch_one(&ctx.pool).await?;
    removals(ctx, &base, host, &key).await?;
    loop {
        let rows: Vec<(i64, String, String)> = sqlx::query_as(
            // 有設公開期限時只送期限內的（過期的文章頁回 410，不要再請搜尋引擎來抓）
            "SELECT a.id, a.board, a.ptt_id FROM pub.indexable_articles a
              WHERE NOT EXISTS (SELECT 1 FROM seo.indexnow_sent s WHERE s.article_id = a.id)
                AND ($2::int <= 0 OR a.posted_ts >= now() - make_interval(days => $2::int))
              ORDER BY a.id LIMIT $1",
        )
        .bind(MAX_URLS)
        .bind(s.int("site.public_days") as i32)
        .fetch_all(&ctx.pool)
        .await?;
        if rows.is_empty() {
            return Ok(());
        }
        let urls: Vec<String> = rows.iter().map(|(_, b, p)| format!("{base}/a/{b}/{p}")).collect();
        let st = send(ctx, &base, host, &key, &urls).await?;
        let ids: Vec<i64> = rows.iter().map(|r| r.0).collect();
        sqlx::query("INSERT INTO seo.indexnow_sent (article_id) SELECT unnest($1::bigint[]) ON CONFLICT DO NOTHING")
            .bind(&ids)
            .execute(&ctx.pool)
            .await?;
        info!(n = ids.len(), status = st, "已通知 IndexNow");
        if (rows.len() as i64) < MAX_URLS {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn send(ctx: &Ctx, base: &str, host: &str, key: &str, urls: &[String]) -> Result<u16> {
    let body = json!({ "host": host, "key": key, "keyLocation": format!("{base}/indexnow.txt"), "urlList": urls });
    let r = ctx
        .http
        .post(ENDPOINT)
        .header(reqwest::header::CONTENT_TYPE, "application/json; charset=utf-8")
        .body(body.to_string())
        .send()
        .await?;
    let st = r.status().as_u16();
    if st != 200 && st != 202 {
        let t = r.text().await.unwrap_or_default();
        bail!("IndexNow 回應 {st}：{}", t.chars().take(200).collect::<String>());
    }
    Ok(st)
}

/// 還沒送、而且現在確實不公開的下架文章（後台通過申請時排入，0101）
const REMOVALS_SQL: &str = "SELECT r.article_id, r.board, r.ptt_id, r.queued_at FROM seo.indexnow_removals r
    WHERE r.sent_at IS NULL AND NOT EXISTS (SELECT 1 FROM pub.articles a WHERE a.id = r.article_id)
    ORDER BY r.queued_at LIMIT $1";

/// 下架通知：和新文章用同一個協定，搜尋引擎重抓時看到 404 就會移除
async fn removals(ctx: &Ctx, base: &str, host: &str, key: &str) -> Result<()> {
    let rows: Vec<(i64, String, String, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(REMOVALS_SQL).bind(MAX_URLS).fetch_all(&ctx.pool).await?;
    if rows.is_empty() {
        return Ok(());
    }
    let urls: Vec<String> = rows.iter().map(|(_, b, p, _)| format!("{base}/a/{b}/{p}")).collect();
    let st = send(ctx, base, host, key, &urls).await?;
    let (ids, queued): (Vec<i64>, Vec<chrono::DateTime<chrono::Utc>>) = rows.iter().map(|r| (r.0, r.3)).unzip();
    // 送出期間又重新排入的（queued_at 變了）留到下一輪
    sqlx::query(
        "UPDATE seo.indexnow_removals r SET sent_at = now() FROM unnest($1::bigint[], $2::timestamptz[]) AS x(id, q)
          WHERE r.article_id = x.id AND r.queued_at = x.q",
    )
    .bind(&ids)
    .bind(&queued)
    .execute(&ctx.pool)
    .await?;
    info!(n = ids.len(), status = st, "已通知 IndexNow 移除下架文章");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host() {
        assert_eq!(host_of("https://pintt.cc"), Some("pintt.cc"));
        assert_eq!(host_of("http://pintt.cc"), None);
        assert_eq!(host_of("https://pintt.cc/x"), None);
        assert_eq!(host_of("https://"), None);
    }
}
