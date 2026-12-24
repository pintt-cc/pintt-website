//! 後台「社群」：每日素材（手動貼到 Threads／IG／FB）與頻道推播（Telegram／Discord）的狀態。
//!
//! - 素材由 seo 服務準備（見 seo 的 social.rs）。這裡把文案組成可以直接貼上的樣子：
//!   Threads、Facebook 在最後加上帶來源標記的連結；Instagram 的連結不能點，改寫「連結在個人檔案」並附上標籤。
//! - 「已發」只是站長自己的紀錄（後台不會代發任何東西）。
//! - 頻道推播由 notifier 送（見 notifier 的 feed.rs）；這裡只看紀錄、排入測試訊息。憑證在「網站設定 → 頻道推播」，存了就讀不回來。

use crate::audit;
use crate::auth::{Admin, Role};
use crate::error::{ApiError, ApiResult};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::Json;
use chrono::{DateTime, NaiveDate, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use std::time::Duration;

pub const PLATFORMS: [&str; 3] = ["threads", "instagram", "facebook"];
/// 一則最多重新產生幾次（和 seo 的 social.rs 一致）
const MAX_REGEN: i16 = 5;

/// 帶來源標記的連結：之後看得出訪客從哪個平台來
pub fn link(base: &str, path: &str, source: &str) -> String {
    format!("{}{path}?utm_source={source}&utm_medium=social", base.trim_end_matches('/'))
}

/// 可以直接貼上的文字。文案還沒寫好、或缺這個平台的就回 None
pub fn final_text(platform: &str, captions: &Value, base: &str, path: &str) -> Option<String> {
    let text = captions[platform].as_str().map(str::trim).filter(|t| !t.is_empty())?;
    Some(match platform {
        "threads" => format!("{text}\n\n{}", link(base, path, "threads")),
        "facebook" => format!("{text}\n\n完整討論 👉 {}", link(base, path, "facebook")),
        "instagram" => {
            let tags: Vec<String> = captions["hashtags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str()).map(|t| format!("#{t}")).collect()).unwrap_or_default();
            format!("{text}\n\n🔗 完整討論：連結在個人檔案\n\n{}", tags.join(" ")).trim_end().to_string()
        }
        _ => return None,
    })
}

/// 圖片：公開站路徑的走後台自己的 /pubimg（同源，才顯示得出來、也才能下載）；外部網址只給連結
fn image_of(base: &str, image: Option<&str>) -> Value {
    match image {
        Some(p) if p.starts_with('/') => json!({ "preview": format!("/pubimg{p}"), "url": format!("{}{p}", base.trim_end_matches('/')) }),
        Some(u) if u.starts_with("https://") => json!({ "preview": null, "url": u }),
        _ => Value::Null,
    }
}

fn taipei_today() -> NaiveDate {
    (Utc::now() + chrono::Duration::hours(8)).date_naive()
}

#[derive(Deserialize)]
pub struct ListQuery {
    day: Option<NaiveDate>,
}

pub async fn list(State(state): State<AppState>, me: Admin, Query(q): Query<ListQuery>) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let s = state.live.get();
    let base = s.text("member.base_url").trim_end_matches('/').to_string();
    let today = taipei_today();
    let day = q.day.unwrap_or(today);
    let posts: Vec<(i64, String, DateTime<Utc>, Option<String>)> = sqlx::query_as(
        "SELECT p.item_id, p.platform, p.posted_at, u.username FROM seo.social_posts p JOIN seo.social_items i ON i.id = p.item_id
           LEFT JOIN admin.users u ON u.id = p.posted_by WHERE i.day = $1",
    )
    .bind(day)
    .fetch_all(&state.pool)
    .await?;
    let items: Vec<Value> = sqlx::query(
        "SELECT id, kind, path, image, title, board, net_push, captions::text AS captions, sensitive, reason, error, fails,
                regen_requested_at, regen_count, skipped_at, generated_at
           FROM seo.social_items WHERE day = $1 ORDER BY (kind <> 'article'), net_push DESC NULLS LAST, id",
    )
    .bind(day)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| {
        let id: i64 = r.get("id");
        let path: String = r.get("path");
        let captions: Value = r.get::<Option<String>, _>("captions").and_then(|c| serde_json::from_str(&c).ok()).unwrap_or(Value::Null);
        let texts: serde_json::Map<String, Value> = PLATFORMS.iter().map(|p| (p.to_string(), json!(final_text(p, &captions, &base, &path)))).collect();
        let posted: serde_json::Map<String, Value> =
            posts.iter().filter(|p| p.0 == id).map(|p| (p.1.clone(), json!({ "at": p.2, "by": p.3 }))).collect();
        json!({
            "id": id, "kind": r.get::<String, _>("kind"), "title": r.get::<String, _>("title"), "board": r.get::<Option<String>, _>("board"),
            "net_push": r.get::<Option<i32>, _>("net_push"), "url": format!("{base}{path}"), "image": image_of(&base, r.get::<Option<String>, _>("image").as_deref()),
            "texts": texts, "ready": !captions.is_null(), "sensitive": r.get::<bool, _>("sensitive"), "reason": r.get::<Option<String>, _>("reason"),
            "error": r.get::<Option<String>, _>("error"), "fails": r.get::<i16, _>("fails"),
            "regenerating": r.get::<Option<DateTime<Utc>>, _>("regen_requested_at").is_some(),
            "regen_left": (MAX_REGEN - r.get::<i16, _>("regen_count")).max(0),
            "skipped": r.get::<Option<DateTime<Utc>>, _>("skipped_at").is_some(), "generated_at": r.get::<Option<DateTime<Utc>>, _>("generated_at"),
            "posted": posted,
        })
    })
    .collect();
    let run = sqlx::query("SELECT requested_at, started_at, finished_at, picked, fails, error FROM seo.social_runs WHERE day = $1")
        .bind(day)
        .fetch_optional(&state.pool)
        .await?
        .map(|r| json!({
            "requested_at": r.get::<Option<DateTime<Utc>>, _>("requested_at"), "started_at": r.get::<Option<DateTime<Utc>>, _>("started_at"),
            "finished_at": r.get::<Option<DateTime<Utc>>, _>("finished_at"), "picked": r.get::<Option<i32>, _>("picked"),
            "fails": r.get::<i16, _>("fails"), "error": r.get::<Option<String>, _>("error"),
        }));
    // 最近 30 天：每天幾則、貼了幾則
    let days: Vec<Value> = sqlx::query(
        "SELECT i.day, count(*) AS items, (SELECT count(*) FROM seo.social_posts p JOIN seo.social_items x ON x.id = p.item_id WHERE x.day = i.day) AS posted
           FROM seo.social_items i WHERE i.day > $1 - 30 GROUP BY i.day ORDER BY i.day DESC",
    )
    .bind(today)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| json!({ "day": r.get::<NaiveDate, _>("day"), "items": r.get::<i64, _>("items"), "posted": r.get::<i64, _>("posted") }))
    .collect();
    let counts: serde_json::Map<String, Value> = sqlx::query(
        "SELECT platform, count(*) AS total, count(*) FILTER (WHERE posted_at > now() - interval '30 days') AS recent FROM seo.social_posts GROUP BY platform",
    )
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| (r.get::<String, _>("platform"), json!({ "total": r.get::<i64, _>("total"), "recent": r.get::<i64, _>("recent") })))
    .collect();
    Ok(Json(json!({
        "enabled": s.bool("social.enabled"), "generate_hour": s.int("social.generate_hour"), "today": today, "day": day,
        "items": items, "run": run, "days": days, "counts": counts,
    })))
}

/// 現在就準備今天的素材（seo 服務一分鐘內會看到）
pub async fn generate(State(state): State<AppState>, me: Admin) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    if !state.live.get().bool("social.enabled") {
        return Err(ApiError::BadRequest("還沒開啟：請先到「網站設定 → 社群素材」開啟"));
    }
    if !state.limiter.check(&format!("social-generate:{}", me.id), 3, Duration::from_secs(600)) {
        return Err(ApiError::TooMany);
    }
    let today = taipei_today();
    let mut tx = state.pool.begin().await?;
    sqlx::query(
        "INSERT INTO seo.social_runs (day, requested_at, requested_by) VALUES ($1, now(), $2)
         ON CONFLICT (day) DO UPDATE SET requested_at = now(), requested_by = EXCLUDED.requested_by",
    )
    .bind(today)
    .bind(me.id)
    .execute(&mut *tx)
    .await?;
    audit::log(&mut *tx, &me.actor(), "social_generate", Some("social"), Some(today.to_string()), json!({})).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct ActReq {
    /// posted／unposted（要給 platform）、skip／unskip、regenerate
    action: String,
    platform: Option<String>,
}

pub async fn act(State(state): State<AppState>, me: Admin, Path(id): Path<i64>, Json(req): Json<ActReq>) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    let item = sqlx::query("SELECT captions IS NOT NULL AS ready, regen_count, regen_requested_at IS NOT NULL AS pending FROM seo.social_items WHERE id = $1")
        .bind(id)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(ApiError::NotFound)?;
    let platform = req.platform.as_deref().and_then(|p| PLATFORMS.iter().find(|x| **x == p).copied());
    let mut tx = state.pool.begin().await?;
    match (req.action.as_str(), platform) {
        ("posted", Some(p)) => {
            if !item.get::<bool, _>("ready") {
                return Err(ApiError::BadRequest("文案還沒寫好"));
            }
            sqlx::query("INSERT INTO seo.social_posts (item_id, platform, posted_by) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING").bind(id).bind(p).bind(me.id).execute(&mut *tx).await?;
        }
        ("unposted", Some(p)) => {
            sqlx::query("DELETE FROM seo.social_posts WHERE item_id = $1 AND platform = $2").bind(id).bind(p).execute(&mut *tx).await?;
        }
        ("skip", _) => {
            sqlx::query("UPDATE seo.social_items SET skipped_at = now(), skipped_by = $2 WHERE id = $1").bind(id).bind(me.id).execute(&mut *tx).await?;
        }
        ("unskip", _) => {
            sqlx::query("UPDATE seo.social_items SET skipped_at = NULL, skipped_by = NULL WHERE id = $1").bind(id).execute(&mut *tx).await?;
        }
        ("regenerate", _) => {
            if item.get::<i16, _>("regen_count") >= MAX_REGEN {
                return Err(ApiError::BadRequest("這一則已經重新產生太多次了"));
            }
            if !state.live.get().bool("social.enabled") {
                return Err(ApiError::BadRequest("社群素材已關閉，無法重新產生"));
            }
            // 每次重新產生都要花一次 AI 費用
            if !item.get::<bool, _>("pending") && !state.limiter.check(&format!("social-regen:{}", me.id), 6, Duration::from_secs(600)) {
                return Err(ApiError::TooMany);
            }
            sqlx::query("UPDATE seo.social_items SET regen_requested_at = coalesce(regen_requested_at, now()) WHERE id = $1").bind(id).execute(&mut *tx).await?;
        }
        _ => return Err(ApiError::BadRequest("動作錯誤")),
    }
    audit::log(&mut *tx, &me.actor(), "social_item", Some("social_item"), Some(id.to_string()), json!({ "action": req.action, "platform": platform })).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}

const FEED_SECRETS: [(&str, &str); 3] = [("telegram", "feed.telegram.bot_token"), ("telegram", "feed.telegram.chat_id"), ("discord", "feed.discord.webhook_url")];

/// 頻道推播的狀態：開關、憑證設了沒、最近送了什麼、最近的錯誤、測試訊息的結果
pub async fn feed(State(state): State<AppState>, me: Admin) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let s = state.live.get();
    let set: Vec<String> = sqlx::query_scalar("SELECT key FROM config.secrets WHERE key LIKE 'feed.%'").fetch_all(&state.pool).await?;
    let mut dests = serde_json::Map::new();
    for d in ["telegram", "discord"] {
        let (sent, failed, dropped, last): (i64, i64, i64, Option<DateTime<Utc>>) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE state = 'sent' AND created_at > now() - interval '24 hours'), count(*) FILTER (WHERE state = 'failed' AND created_at > now() - interval '24 hours'),
                    count(*) FILTER (WHERE state = 'dropped' AND created_at > now() - interval '24 hours'), max(sent_at) FROM ops.feed_posts WHERE dest = $1",
        )
        .bind(d)
        .fetch_one(&state.pool)
        .await?;
        let last_error: Option<(String, DateTime<Utc>)> = sqlx::query_as(
            "SELECT error, created_at FROM ops.feed_posts WHERE dest = $1 AND state IN ('failed', 'retry') AND error IS NOT NULL AND created_at > now() - interval '7 days' ORDER BY created_at DESC LIMIT 1",
        )
        .bind(d)
        .fetch_optional(&state.pool)
        .await?;
        let test = sqlx::query("SELECT requested_at, done_at, ok, error FROM ops.feed_tests WHERE dest = $1 ORDER BY id DESC LIMIT 1")
            .bind(d)
            .fetch_optional(&state.pool)
            .await?
            .map(|r| json!({ "requested_at": r.get::<DateTime<Utc>, _>("requested_at"), "done_at": r.get::<Option<DateTime<Utc>>, _>("done_at"),
                             "ok": r.get::<Option<bool>, _>("ok"), "error": r.get::<Option<String>, _>("error") }));
        dests.insert(d.into(), json!({
            "enabled": s.bool(&format!("feed.{d}.enabled")),
            "configured": FEED_SECRETS.iter().filter(|x| x.0 == d).all(|x| set.iter().any(|k| k == x.1)),
            "sent_24h": sent, "failed_24h": failed, "dropped_24h": dropped, "last_sent_at": last,
            "last_error": last_error.map(|(e, at)| json!({ "error": e, "at": at })), "test": test,
        }));
    }
    let recent: Vec<Value> = sqlx::query(
        "SELECT article_id, dest, board, ptt_id, title, net_push, state, error, created_at, sent_at, removed_at, remove_error FROM ops.feed_posts ORDER BY created_at DESC LIMIT 60",
    )
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| json!({
        "article_id": r.get::<i64, _>("article_id"), "dest": r.get::<String, _>("dest"), "board": r.get::<String, _>("board"), "ptt_id": r.get::<String, _>("ptt_id"),
        "title": r.get::<String, _>("title"), "net_push": r.get::<i32, _>("net_push"), "state": r.get::<String, _>("state"), "error": r.get::<Option<String>, _>("error"),
        "created_at": r.get::<DateTime<Utc>, _>("created_at"), "sent_at": r.get::<Option<DateTime<Utc>>, _>("sent_at"),
        "removed_at": r.get::<Option<DateTime<Utc>>, _>("removed_at"), "remove_error": r.get::<Option<String>, _>("remove_error"),
    }))
    .collect();
    Ok(Json(json!({ "dests": dests, "recent": recent, "max_per_hour": s.int("feed.max_per_hour") })))
}

#[derive(Deserialize)]
pub struct TestReq {
    dest: String,
}

/// 排入一則測試訊息（notifier 約 15 秒內送出，結果寫回 ops.feed_tests）。不必先開啟推播，設好憑證就能測
pub async fn feed_test(State(state): State<AppState>, me: Admin, Json(req): Json<TestReq>) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    let Some(dest) = ["telegram", "discord"].into_iter().find(|d| *d == req.dest) else { return Err(ApiError::BadRequest("頻道錯誤")) };
    if !state.limiter.check(&format!("feed-test:{}", me.id), 5, Duration::from_secs(300)) {
        return Err(ApiError::TooMany);
    }
    let mut tx = state.pool.begin().await?;
    sqlx::query("INSERT INTO ops.feed_tests (dest, requested_by) VALUES ($1, $2)").bind(dest).bind(me.id).execute(&mut *tx).await?;
    audit::log(&mut *tx, &me.actor(), "feed_test", Some("feed"), Some(dest.into()), json!({})).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps() -> Value {
        json!({ "threads": "今天股板都在聊法說會 📈", "facebook": "法說會的數字出來了。多數人覺得比預期好。", "instagram": "法說會數字出爐，你怎麼看？", "hashtags": ["PTT", "台積電"] })
    }

    #[test]
    fn threads_and_facebook_end_with_a_tagged_link_and_instagram_points_to_the_profile() {
        let (base, path) = ("https://pintt.cc/", "/a/Stock/M.1.A.001");
        assert_eq!(final_text("threads", &caps(), base, path).unwrap(), "今天股板都在聊法說會 📈\n\nhttps://pintt.cc/a/Stock/M.1.A.001?utm_source=threads&utm_medium=social");
        let fb = final_text("facebook", &caps(), base, path).unwrap();
        assert!(fb.ends_with("完整討論 👉 https://pintt.cc/a/Stock/M.1.A.001?utm_source=facebook&utm_medium=social"));
        let ig = final_text("instagram", &caps(), base, path).unwrap();
        assert_eq!(ig, "法說會數字出爐，你怎麼看？\n\n🔗 完整討論：連結在個人檔案\n\n#PTT #台積電");
        assert!(!ig.contains("http"), "Instagram 的連結不能點，不放網址");
    }

    #[test]
    fn unfinished_or_unknown_captions_give_nothing_to_copy() {
        assert_eq!(final_text("threads", &Value::Null, "https://pintt.cc", "/links"), None);
        assert_eq!(final_text("threads", &json!({ "threads": "  " }), "https://pintt.cc", "/links"), None);
        assert_eq!(final_text("x", &caps(), "https://pintt.cc", "/links"), None);
        let no_tags = json!({ "instagram": "只有文字" });
        assert_eq!(final_text("instagram", &no_tags, "https://pintt.cc", "/links").unwrap(), "只有文字\n\n🔗 完整討論：連結在個人檔案");
    }

    #[test]
    fn site_images_go_through_the_admin_origin_and_others_are_links_only() {
        assert_eq!(image_of("https://pintt.cc/", Some("/api/og/a/Stock/M.1.A.001.png")),
                   json!({ "preview": "/pubimg/api/og/a/Stock/M.1.A.001.png", "url": "https://pintt.cc/api/og/a/Stock/M.1.A.001.png" }));
        assert_eq!(image_of("https://pintt.cc", Some("https://img.example/x.jpg")), json!({ "preview": null, "url": "https://img.example/x.jpg" }));
        assert_eq!(image_of("https://pintt.cc", Some("http://img.example/x.jpg")), Value::Null);
        assert_eq!(image_of("https://pintt.cc", None), Value::Null);
    }
}
