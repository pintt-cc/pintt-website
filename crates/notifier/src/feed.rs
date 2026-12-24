//! 頻道推播：文章上到首頁「即時熱門」第一頁時，發一則到 Telegram 頻道與 Discord 頻道（不論是不是爆文）。
//!
//! - 發什麼：archive.trend_seen 裡的文章（public-api 每 90 秒把首頁即時熱門第一頁新出現的記進去），
//!   現在仍公開、不是補回的舊文、不在排除看板裡，而且是「推播開啟之後」才上榜的。開啟的當下不會把之前的補發。
//! - 每篇每個頻道只發一次（ops.feed_posts 的主鍵）。送出前先記一列「送出時中斷」，送完才改成已送：
//!   程式剛好在中間掛掉的話寧可少發，不重發。
//! - 每小時上限（feed.max_per_hour）：超過時留推文最多的，其餘記成「略過」，不排隊補發。安靜時段的也是略過。
//! - 429 照對方說的秒數等；連線失敗、5xx 退避重試最多 4 次；其他 4xx 不重試，錯誤留在紀錄裡給後台看。
//! - 文章下架後（不在 pub.feed_articles 裡了）把發出去的訊息刪掉，盡力而為。
//! - 憑證（機器人 token、頻道 ID、Webhook 網址）在後台輸入、加密存放；token 在網址裡，錯誤訊息一律不帶網址。

use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use pintt_common::crypto::Cipher;
use pintt_common::notify::secret_aad;
use pintt_common::settings::Settings;
use serde_json::{json, Value};
use sqlx::{PgPool, Row};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tracing::{info, warn};

pub const TELEGRAM_API: &str = "https://api.telegram.org";
pub const KEY_TG_TOKEN: &str = "feed.telegram.bot_token";
pub const KEY_TG_CHAT: &str = "feed.telegram.chat_id";
pub const KEY_DISCORD: &str = "feed.discord.webhook_url";
const DESTS: [&str; 2] = ["telegram", "discord"];
/// 上榜多久以內的才發（被要求等待、重試之後還在這段時間內就照發）
const WINDOW_HOURS: i32 = 6;
const MAX_ATTEMPTS: i16 = 4;

#[derive(Debug, Clone, PartialEq)]
pub struct Article {
    pub id: i64,
    pub board: String,
    pub board_title: String,
    pub ptt_id: String,
    pub title: String,
    pub net: i32,
    pub up: i32,
    pub down: i32,
    /// 上榜時一小時內增加的淨推文
    pub gain: Option<i32>,
    pub summary: Option<String>,
}

/// 送出的結果
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Sent(String),
    /// 對方要求等幾秒（429）
    Wait(u64),
    /// 暫時性的問題（連線、5xx）：稍後重試
    Temporary(String),
    /// 對方拒絕（429 以外的 4xx）：不重試
    Rejected(String),
}

pub struct Feed {
    pub pool: PgPool,
    pub cipher: Cipher,
    pub http: reqwest::Client,
    /// Telegram API 的位址（測試時換成本機的假伺服器）
    pub telegram_api: String,
    /// 正式環境只接受 discord.com 的 Webhook 網址；測試時放行本機
    pub strict_discord: bool,
    /// 各頻道從什麼時候開始算（開啟推播、或服務啟動的時間）
    since: HashMap<&'static str, DateTime<Utc>>,
    /// 被要求暫停到什麼時候（429）
    paused: HashMap<&'static str, Instant>,
    ticks: u64,
}

fn cut(s: &str, n: usize) -> String {
    let t: String = s.chars().take(n).collect();
    if t.chars().count() < s.chars().count() { format!("{}…", t.trim_end()) } else { t }
}

fn html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub fn article_url(base: &str, a: &Article, source: &str) -> String {
    format!("{}/a/{}/{}?utm_source={source}&utm_medium=social", base.trim_end_matches('/'), a.board, a.ptt_id)
}

pub fn card_url(base: &str, a: &Article) -> String {
    format!("{}/api/og/a/{}/{}.png", base.trim_end_matches('/'), a.board, a.ptt_id)
}

/// Telegram 的訊息（HTML）。附圖時說明最多 1024 字，留餘裕
pub fn telegram_text(base: &str, a: &Article) -> String {
    let mut t = format!("<b>{}</b>\n{}・推 {}", html(&cut(&a.title, 120)), html(&a.board_title), a.up);
    if a.down > 0 {
        t.push_str(&format!("・噓 {}", a.down));
    }
    if let Some(g) = a.gain.filter(|g| *g > 0) {
        t.push_str(&format!("・一小時 +{g}"));
    }
    if let Some(s) = a.summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        t.push_str(&format!("\n\n{}", html(&cut(s, 200))));
    }
    t.push_str(&format!("\n\n<a href=\"{}\">看完整討論</a>", html(&article_url(base, a, "telegram"))));
    t
}

pub fn discord_body(base: &str, a: &Article) -> Value {
    let mut embed = json!({
        "title": cut(&a.title, 200),
        "url": article_url(base, a, "discord"),
        "color": 0xD70000,
        "fields": [
            { "name": "看板", "value": cut(&a.board_title, 40), "inline": true },
            { "name": "推／噓", "value": format!("{}／{}", a.up, a.down), "inline": true },
            { "name": "一小時內", "value": a.gain.filter(|g| *g > 0).map_or("—".to_string(), |g| format!("+{g} 推")), "inline": true },
        ],
        "image": { "url": card_url(base, a) },
        "footer": { "text": "PinTT" },
    });
    if let Some(s) = a.summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        embed["description"] = json!(cut(s, 300));
    }
    // 標題裡的 @everyone 之類不會變成提及
    json!({ "embeds": [embed], "allowed_mentions": { "parse": [] } })
}

/// Discord Webhook 網址：只接受官方網域的 /api/webhooks/<數字>/<token>
pub fn discord_url_ok(u: &str) -> bool {
    let Some(rest) = u.strip_prefix("https://discord.com/api/webhooks/").or_else(|| u.strip_prefix("https://discordapp.com/api/webhooks/")) else { return false };
    let mut p = rest.split('/');
    let (Some(id), Some(tok), None) = (p.next(), p.next(), p.next()) else { return false };
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && tok.len() >= 20 && tok.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn telegram_token_ok(t: &str) -> bool {
    t.split_once(':').is_some_and(|(id, s)| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && s.len() >= 30 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
}

pub fn telegram_chat_ok(c: &str) -> bool {
    match c.strip_prefix('@') {
        Some(name) => name.len() >= 4 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        None => c.trim_start_matches('-').len() >= 5 && c.trim_start_matches('-').bytes().all(|b| b.is_ascii_digit()) && c.matches('-').count() <= 1,
    }
}

/// Telegram 的回應 → 結果
pub fn classify_telegram(status: u16, body: &str) -> Outcome {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    if status == 200 && v["ok"] == true {
        return match v["result"]["message_id"].as_i64() {
            Some(id) => Outcome::Sent(id.to_string()),
            // deleteMessage 等沒有訊息編號的呼叫
            None => Outcome::Sent(String::new()),
        };
    }
    let why = format!("Telegram 回應 {status}：{}", cut(v["description"].as_str().unwrap_or(""), 200));
    match status {
        429 => Outcome::Wait(v["parameters"]["retry_after"].as_u64().unwrap_or(30).clamp(1, 3600)),
        400..=499 => Outcome::Rejected(why),
        _ => Outcome::Temporary(why),
    }
}

/// Discord 的回應 → 結果。retry_after 是秒（可能有小數），在本文或標頭裡
pub fn classify_discord(status: u16, retry_header: Option<&str>, body: &str) -> Outcome {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    if (200..300).contains(&status) {
        return Outcome::Sent(v["id"].as_str().unwrap_or("").to_string());
    }
    let why = format!("Discord 回應 {status}：{}", cut(v["message"].as_str().unwrap_or(""), 200));
    match status {
        429 => {
            let secs = v["retry_after"].as_f64().or_else(|| retry_header.and_then(|h| h.trim().parse::<f64>().ok())).unwrap_or(30.0);
            Outcome::Wait((secs.ceil() as u64).clamp(1, 3600))
        }
        400..=499 => Outcome::Rejected(why),
        _ => Outcome::Temporary(why),
    }
}

/// 這一輪發哪幾篇：推文多的優先，名額外的略過
pub fn choose(mut cands: Vec<Article>, room: usize) -> (Vec<Article>, Vec<Article>) {
    cands.sort_by(|a, b| b.net.cmp(&a.net).then(a.id.cmp(&b.id)));
    let rest = cands.split_off(room.min(cands.len()));
    (cands, rest)
}

/// 安靜時段裡增加量還不到門檻的文章，上榜後最多等這麼久（期間一到門檻就發）
const QUIET_HOLD_HOURS: i32 = 2;

/// 安靜時段：分成（現在就發, 還不夠）。門檻 0 = 一律不發
pub fn quiet_split(cands: Vec<Article>, min_gain: i64) -> (Vec<Article>, Vec<Article>) {
    cands.into_iter().partition(|a| min_gain > 0 && i64::from(a.gain.unwrap_or(0)) >= min_gain)
}

/// 安靜時段（台北時間的整點，含起不含迄；可以跨午夜；起迄相同 = 沒有）
pub fn quiet(hour: i64, from: i64, to: i64) -> bool {
    if from == to {
        false
    } else if from < to {
        hour >= from && hour < to
    } else {
        hour >= from || hour < to
    }
}

pub fn boards_of(text: &str) -> Vec<String> {
    text.split([',', '，', ' ', '\n']).map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect()
}

fn net_error(e: reqwest::Error) -> String {
    // token 在網址裡：錯誤訊息不能帶網址
    cut(&format!("連線失敗：{}", e.without_url()), 200)
}

struct Creds {
    tg: Option<(String, String)>,
    discord: Option<String>,
}

impl Feed {
    pub fn new(pool: PgPool, cipher: Cipher, http: reqwest::Client) -> Self {
        Feed { pool, cipher, http, telegram_api: TELEGRAM_API.into(), strict_discord: true, since: HashMap::new(), paused: HashMap::new(), ticks: 0 }
    }

    async fn secret(&self, key: &str) -> Result<Option<String>> {
        let enc: Option<Vec<u8>> = sqlx::query_scalar("SELECT value_enc FROM config.secrets WHERE key = $1").bind(key).fetch_optional(&self.pool).await?;
        match enc {
            Some(e) => Ok(Some(String::from_utf8(self.cipher.open_aad(&e, &secret_aad(key))?)?)),
            None => Ok(None),
        }
    }

    async fn creds(&self) -> Result<Creds> {
        let tg = match (self.secret(KEY_TG_TOKEN).await?, self.secret(KEY_TG_CHAT).await?) {
            (Some(t), Some(c)) if telegram_token_ok(&t) && telegram_chat_ok(&c) => Some((t, c)),
            _ => None,
        };
        let discord = self.secret(KEY_DISCORD).await?.filter(|u| if self.strict_discord { discord_url_ok(u) } else { u.starts_with("http://127.0.0.1:") });
        Ok(Creds { tg, discord })
    }

    fn jpost(&self, url: String, body: &Value) -> reqwest::RequestBuilder {
        self.http.post(url).header("Content-Type", "application/json").body(body.to_string())
    }

    async fn tg_call(&self, token: &str, method: &str, body: Value) -> Outcome {
        match self.jpost(format!("{}/bot{token}/{method}", self.telegram_api), &body).send().await {
            Ok(r) => {
                let st = r.status().as_u16();
                classify_telegram(st, &r.text().await.unwrap_or_default())
            }
            Err(e) => Outcome::Temporary(net_error(e)),
        }
    }

    /// 先試附圖（分享圖卡）；圖抓不到之類被拒絕時改發純文字
    async fn send_telegram(&self, token: &str, chat: &str, base: &str, a: &Article) -> Outcome {
        let text = telegram_text(base, a);
        match self.tg_call(token, "sendPhoto", json!({ "chat_id": chat, "photo": card_url(base, a), "caption": text, "parse_mode": "HTML" })).await {
            Outcome::Rejected(_) => self.tg_call(token, "sendMessage", json!({ "chat_id": chat, "text": text, "parse_mode": "HTML" })).await,
            other => other,
        }
    }

    async fn discord_call(&self, req: reqwest::RequestBuilder) -> Outcome {
        match req.send().await {
            Ok(r) => {
                let st = r.status().as_u16();
                let retry = r.headers().get("retry-after").and_then(|h| h.to_str().ok()).map(str::to_string);
                classify_discord(st, retry.as_deref(), &r.text().await.unwrap_or_default())
            }
            Err(e) => Outcome::Temporary(net_error(e)),
        }
    }

    async fn send(&self, dest: &str, c: &Creds, base: &str, a: &Article) -> Outcome {
        match (dest, &c.tg, &c.discord) {
            ("telegram", Some((t, chat)), _) => self.send_telegram(t, chat, base, a).await,
            ("discord", _, Some(u)) => self.discord_call(self.jpost(format!("{u}?wait=true"), &discord_body(base, a))).await,
            _ => Outcome::Rejected("憑證還沒設定".into()),
        }
    }

    async fn delete(&self, dest: &str, c: &Creds, message_id: &str) -> Outcome {
        match (dest, &c.tg, &c.discord) {
            ("telegram", Some((t, chat)), _) => self.tg_call(t, "deleteMessage", json!({ "chat_id": chat, "message_id": message_id.parse::<i64>().unwrap_or(0) })).await,
            ("discord", _, Some(u)) if !message_id.is_empty() && message_id.bytes().all(|b| b.is_ascii_digit()) => self.discord_call(self.http.delete(format!("{u}/messages/{message_id}"))).await,
            _ => Outcome::Rejected("憑證還沒設定".into()),
        }
    }

    /// 後台按的「傳送測試訊息」
    async fn tests(&self, c: &Creds) -> Result<()> {
        let rows: Vec<(i64, String)> = sqlx::query_as("SELECT id, dest FROM ops.feed_tests WHERE done_at IS NULL AND requested_at > now() - interval '10 minutes' ORDER BY id LIMIT 4")
            .fetch_all(&self.pool)
            .await?;
        for (id, dest) in rows {
            let text = "PinTT 測試訊息：頻道推播設定正確。";
            let out = match (dest.as_str(), &c.tg, &c.discord) {
                ("telegram", Some((t, chat)), _) => self.tg_call(t, "sendMessage", json!({ "chat_id": chat, "text": text })).await,
                ("discord", _, Some(u)) => self.discord_call(self.jpost(format!("{u}?wait=true"), &json!({ "content": text, "allowed_mentions": { "parse": [] } }))).await,
                _ => Outcome::Rejected("憑證還沒設定，或格式不對".into()),
            };
            let (ok, err) = match out {
                Outcome::Sent(_) => (true, None),
                Outcome::Wait(s) => (false, Some(format!("對方要求稍後再試（{s} 秒）"))),
                Outcome::Temporary(e) | Outcome::Rejected(e) => (false, Some(e)),
            };
            sqlx::query("UPDATE ops.feed_tests SET done_at = now(), ok = $2, error = $3 WHERE id = $1").bind(id).bind(ok).bind(err).execute(&self.pool).await?;
        }
        Ok(())
    }

    async fn article(&self, id: i64) -> Result<Option<Article>> {
        Ok(sqlx::query("SELECT id, board, board_title, ptt_id, title, net_push, push_up, push_down, gain, summary FROM pub.feed_articles WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .map(|r| row_article(&r)))
    }

    /// 送一篇並記錄結果。回傳 false = 這個頻道先停（被要求等待、或暫時連不上）
    async fn deliver(&mut self, dest: &'static str, c: &Creds, base: &str, a: &Article, attempts: i16) -> Result<bool> {
        // 先記「送出時中斷」：中途掛掉的話不會重發
        sqlx::query(
            "INSERT INTO ops.feed_posts (article_id, dest, board, ptt_id, title, net_push, state, attempts, error)
             VALUES ($1, $2, $3, $4, $5, $6, 'failed', $7, '送出時中斷')
             ON CONFLICT (article_id, dest) DO UPDATE SET state = 'failed', attempts = EXCLUDED.attempts, error = EXCLUDED.error, next_try_at = NULL",
        )
        .bind(a.id)
        .bind(dest)
        .bind(&a.board)
        .bind(&a.ptt_id)
        .bind(cut(&a.title, 300))
        .bind(a.net)
        .bind(attempts + 1)
        .execute(&self.pool)
        .await?;
        let out = self.send(dest, c, base, a).await;
        let (state, msg, wait, err): (&str, Option<String>, Option<i64>, Option<String>) = match out {
            Outcome::Sent(id) => ("sent", Some(id), None, None),
            Outcome::Wait(s) if attempts + 1 < MAX_ATTEMPTS => ("retry", None, Some(s as i64 + 1), Some(format!("對方要求等 {s} 秒"))),
            Outcome::Temporary(e) if attempts + 1 < MAX_ATTEMPTS => ("retry", None, Some(60i64 << attempts.clamp(0, 4)), Some(e)),
            Outcome::Wait(s) => ("failed", None, None, Some(format!("對方一直要求等待（{s} 秒），放棄"))),
            Outcome::Temporary(e) | Outcome::Rejected(e) => ("failed", None, None, Some(e)),
        };
        sqlx::query(
            "UPDATE ops.feed_posts SET state = $3, message_id = $4, error = $5, sent_at = CASE WHEN $3 = 'sent' THEN now() END,
                    next_try_at = now() + make_interval(secs => $6::int) WHERE article_id = $1 AND dest = $2",
        )
        .bind(a.id)
        .bind(dest)
        .bind(state)
        .bind(msg)
        .bind(err.as_deref().map(|e| cut(e, 480)))
        .bind(wait.map(|w| w as i32))
        .execute(&self.pool)
        .await?;
        match state {
            "sent" => info!(dest, board = %a.board, id = %a.ptt_id, "頻道推播已送出"),
            _ => warn!(dest, board = %a.board, id = %a.ptt_id, state, "頻道推播沒送出：{}", err.as_deref().unwrap_or("")),
        }
        if let Some(w) = wait {
            self.paused.insert(dest, Instant::now() + Duration::from_secs(w as u64));
            return Ok(false);
        }
        Ok(true)
    }

    async fn dest(&mut self, dest: &'static str, s: &Settings, c: &Creds, base: &str) -> Result<()> {
        if !s.bool(&format!("feed.{dest}.enabled")) {
            self.since.remove(dest);
            return Ok(());
        }
        // 剛開啟（或服務剛啟動）：只算從現在往前 10 分鐘起才上榜的，不補發更早的
        let since = *self.since.entry(dest).or_insert_with(|| Utc::now() - chrono::Duration::minutes(10));
        if self.paused.get(dest).is_some_and(|t| Instant::now() < *t) {
            return Ok(());
        }
        // 1. 之前沒送成、該重試的
        let retries: Vec<(i64, i16)> = sqlx::query_as("SELECT article_id, attempts FROM ops.feed_posts WHERE dest = $1 AND state = 'retry' AND next_try_at <= now() ORDER BY next_try_at LIMIT 5")
            .bind(dest)
            .fetch_all(&self.pool)
            .await?;
        for (id, attempts) in retries {
            match self.article(id).await? {
                Some(a) => {
                    if !self.deliver(dest, c, base, &a, attempts).await? {
                        return Ok(());
                    }
                }
                None => {
                    sqlx::query("UPDATE ops.feed_posts SET state = 'failed', error = '文章已經不在公開站上', next_try_at = NULL WHERE article_id = $1 AND dest = $2").bind(id).bind(dest).execute(&self.pool).await?;
                }
            }
        }
        // 2. 新上榜的
        let excluded = boards_of(s.text("feed.exclude_boards"));
        let rows = sqlx::query(
            "SELECT f.id, f.board, f.board_title, f.ptt_id, f.title, f.net_push, f.push_up, f.push_down, f.gain, f.summary,
                    f.trend_at < now() - make_interval(hours => $5) AS held_long
               FROM pub.feed_articles f
              WHERE f.trend_at > $1 AND f.trend_at > now() - make_interval(hours => $4)
                AND lower(f.board) <> ALL($2)
                AND NOT EXISTS (SELECT 1 FROM ops.feed_posts p WHERE p.article_id = f.id AND p.dest = $3)
              ORDER BY f.net_push DESC LIMIT 40",
        )
        .bind(since)
        .bind(&excluded)
        .bind(dest)
        .bind(WINDOW_HOURS)
        .bind(QUIET_HOLD_HOURS)
        .fetch_all(&self.pool)
        .await?;
        if rows.is_empty() {
            return Ok(());
        }
        let mut cands: Vec<Article> = rows.iter().map(row_article).collect();
        let mut skip: Vec<(Article, &str)> = Vec::new();
        let hour = { use chrono::Timelike; i64::from((Utc::now() + chrono::Duration::hours(8)).hour()) };
        if quiet(hour, s.int("feed.quiet_from"), s.int("feed.quiet_to")) {
            // 安靜時段：一小時內增加夠多的照發（半夜的地震文）。還不夠的先留著不記，之後每一輪再看
            // （增加量由 public-api 持續更新成看過的最高值）；上榜超過 QUIET_HOLD_HOURS 還沒到門檻才略過
            let min_gain = s.int("feed.quiet_min_gain");
            let held_long: std::collections::HashSet<i64> = rows.iter().filter(|r| r.get::<bool, _>("held_long")).map(|r| r.get("id")).collect();
            let (go, wait) = quiet_split(std::mem::take(&mut cands), min_gain);
            cands = go;
            skip.extend(wait.into_iter().filter(|a| min_gain <= 0 || held_long.contains(&a.id)).map(|a| (a, "安靜時段")));
        }
        let room = {
            let sent: i64 = sqlx::query_scalar("SELECT count(*) FROM ops.feed_posts WHERE dest = $1 AND state IN ('sent', 'retry') AND created_at > now() - interval '1 hour'")
                .bind(dest)
                .fetch_one(&self.pool)
                .await?;
            (s.int("feed.max_per_hour") - sent).max(0) as usize
        };
        let (go, over) = choose(cands, room);
        skip.extend(over.into_iter().map(|a| (a, "超過每小時上限")));
        for (a, why) in &skip {
            sqlx::query(
                "INSERT INTO ops.feed_posts (article_id, dest, board, ptt_id, title, net_push, state, error) VALUES ($1, $2, $3, $4, $5, $6, 'dropped', $7)
                 ON CONFLICT (article_id, dest) DO NOTHING",
            )
            .bind(a.id)
            .bind(dest)
            .bind(&a.board)
            .bind(&a.ptt_id)
            .bind(cut(&a.title, 300))
            .bind(a.net)
            .bind(*why)
            .execute(&self.pool)
            .await?;
        }
        for a in &go {
            if !self.deliver(dest, c, base, a, 0).await? {
                break;
            }
            // 兩個平台都有每秒的速率限制
            tokio::time::sleep(Duration::from_millis(if self.strict_discord { 1200 } else { 10 })).await;
        }
        Ok(())
    }

    /// 文章下架了：把發出去的訊息刪掉（30 天內發的；刪不掉就記下原因，不再試）
    async fn removals(&self, c: &Creds) -> Result<()> {
        let rows: Vec<(i64, String, String)> = sqlx::query_as(
            r"SELECT p.article_id, p.dest, coalesce(p.message_id, '') FROM ops.feed_posts p
               WHERE p.state = 'sent' AND p.removed_at IS NULL AND p.remove_error IS NULL AND p.sent_at > now() - interval '30 days'
                 AND NOT EXISTS (SELECT 1 FROM pub.feed_articles f WHERE f.id = p.article_id)
               ORDER BY p.sent_at DESC LIMIT 10",
        )
        .fetch_all(&self.pool)
        .await?;
        for (id, dest, msg) in rows {
            let out = if msg.is_empty() { Outcome::Rejected("沒有記到訊息編號".into()) } else { self.delete(&dest, c, &msg).await };
            let (removed, err) = match out {
                Outcome::Sent(_) => (true, None),
                // 稍後下一輪再試
                Outcome::Wait(_) | Outcome::Temporary(_) => continue,
                Outcome::Rejected(e) => (false, Some(e)),
            };
            sqlx::query("UPDATE ops.feed_posts SET removed_at = CASE WHEN $3 THEN now() END, remove_error = $4 WHERE article_id = $1 AND dest = $2")
                .bind(id)
                .bind(&dest)
                .bind(removed)
                .bind(err.as_deref().map(|e| cut(e, 480)))
                .execute(&self.pool)
                .await?;
            info!(dest, article = id, removed, "文章已下架，處理頻道上的訊息");
        }
        Ok(())
    }

    /// 每 15 秒呼叫一次：測試訊息每次都看，推播每分鐘一次，下架每 5 分鐘一次
    pub async fn tick(&mut self, s: &Settings) -> Result<()> {
        self.ticks += 1;
        let pending_tests: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM ops.feed_tests WHERE done_at IS NULL AND requested_at > now() - interval '10 minutes')")
            .fetch_one(&self.pool)
            .await?;
        let any = DESTS.iter().any(|d| s.bool(&format!("feed.{d}.enabled")));
        let minute = self.ticks % 4 == 1;
        if !pending_tests && !(any && minute) {
            if !any {
                self.since.clear();
            }
            return Ok(());
        }
        let c = self.creds().await?;
        if pending_tests {
            self.tests(&c).await?;
        }
        if !(any && minute) {
            return Ok(());
        }
        let base = s.text("member.base_url").trim_end_matches('/').to_string();
        if !base.starts_with("https://") {
            return Err(anyhow!("網站網址（member.base_url）不是 https://，頻道推播沒有送出"));
        }
        for d in DESTS {
            if let Err(e) = self.dest(d, s, &c, &base).await {
                warn!(dest = d, "頻道推播失敗：{e:#}");
            }
        }
        if self.ticks % 20 == 1 {
            self.removals(&c).await?;
        }
        Ok(())
    }
}

fn row_article(r: &sqlx::postgres::PgRow) -> Article {
    Article {
        id: r.get("id"),
        board: r.get("board"),
        board_title: r.get("board_title"),
        ptt_id: r.get("ptt_id"),
        title: r.get::<Option<String>, _>("title").unwrap_or_default(),
        net: r.get("net_push"),
        up: r.get("push_up"),
        down: r.get("push_down"),
        gain: r.get("gain"),
        summary: r.get("summary"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn art(id: i64, net: i32) -> Article {
        Article { id, board: "Stock".into(), board_title: "股票".into(), ptt_id: format!("M.{id}.A.001"), title: "[新聞] 台積電 <法說會> & 展望".into(), net, up: net + 5, down: 5, gain: Some(42), summary: Some("多數人覺得比預期好。".into()) }
    }

    #[test]
    fn telegram_message_is_escaped_and_links_with_a_source_tag() {
        let t = telegram_text("https://pintt.cc/", &art(1, 150));
        assert!(t.starts_with("<b>[新聞] 台積電 &lt;法說會&gt; &amp; 展望</b>\n股票・推 155・噓 5・一小時 +42\n\n多數人覺得比預期好。"));
        assert!(t.ends_with("<a href=\"https://pintt.cc/a/Stock/M.1.A.001?utm_source=telegram&amp;utm_medium=social\">看完整討論</a>"));
        let mut long = art(2, 150);
        long.title = "長".repeat(500);
        long.summary = Some("摘".repeat(900));
        assert!(telegram_text("https://pintt.cc", &long).chars().count() < 1024, "附圖說明的上限是 1024 字");
        let mut bare = art(3, 150);
        bare.summary = None;
        bare.down = 0;
        bare.gain = None;
        assert!(!telegram_text("https://pintt.cc", &bare).contains("噓") && !telegram_text("https://pintt.cc", &bare).contains("一小時"));
    }

    #[test]
    fn discord_embed_has_the_card_and_cannot_mention_anyone() {
        let mut a = art(1, 150);
        a.title = "@everyone 快來看".into();
        let b = discord_body("https://pintt.cc", &a);
        assert_eq!(b["allowed_mentions"]["parse"], json!([]));
        assert_eq!(b["embeds"][0]["url"], "https://pintt.cc/a/Stock/M.1.A.001?utm_source=discord&utm_medium=social");
        assert_eq!(b["embeds"][0]["image"]["url"], "https://pintt.cc/api/og/a/Stock/M.1.A.001.png");
        assert_eq!(b["embeds"][0]["fields"][1]["value"], "155／5");
        assert_eq!(b["embeds"][0]["fields"][2]["value"], "+42 推");
        assert!(b.get("content").is_none());
    }

    #[test]
    fn credentials_are_checked_for_shape() {
        assert!(discord_url_ok("https://discord.com/api/webhooks/123456789012345678/abcDEF_ghi-jklMNOpqrstUVWxyz0123456789"));
        for bad in ["http://discord.com/api/webhooks/1/abcdefghijklmnopqrstuvwxyz", "https://discord.com.evil.example/api/webhooks/1/abcdefghijklmnopqrstuvwxyz",
                    "https://discord.com/api/webhooks/1/abcdefghijklmnopqrstuvwxyz/slack", "https://discord.com/api/webhooks/x/abcdefghijklmnopqrstuvwxyz",
                    "https://discord.com/api/webhooks/1/abc?wait=true&thread_id=1aaaaaaaaaaaaaaaaaaaaaa", "https://example.com/hook"] {
            assert!(!discord_url_ok(bad), "{bad}");
        }
        assert!(telegram_token_ok("123456789:AAFakeFakeFakeFakeFakeFakeFakeFake_-1"));
        assert!(!telegram_token_ok("AAFakeFakeFakeFakeFakeFakeFakeFake") && !telegram_token_ok("123:short") && !telegram_token_ok("12 3:AAFakeFakeFakeFakeFakeFakeFakeFake_-1"));
        assert!(telegram_chat_ok("@pintt_hot") && telegram_chat_ok("-1001234567890") && telegram_chat_ok("123456"));
        assert!(!telegram_chat_ok("@ab") && !telegram_chat_ok("pintt") && !telegram_chat_ok("--123456") && !telegram_chat_ok("@pin tt"));
    }

    #[test]
    fn responses_map_to_send_wait_retry_or_give_up() {
        assert_eq!(classify_telegram(200, r#"{"ok":true,"result":{"message_id":42}}"#), Outcome::Sent("42".into()));
        assert_eq!(classify_telegram(200, r#"{"ok":true,"result":true}"#), Outcome::Sent(String::new()));
        assert_eq!(classify_telegram(429, r#"{"ok":false,"error_code":429,"description":"Too Many Requests","parameters":{"retry_after":17}}"#), Outcome::Wait(17));
        assert!(matches!(classify_telegram(400, r#"{"ok":false,"description":"Bad Request: chat not found"}"#), Outcome::Rejected(e) if e.contains("chat not found")));
        assert!(matches!(classify_telegram(403, "{}"), Outcome::Rejected(_)));
        assert!(matches!(classify_telegram(502, "<html>"), Outcome::Temporary(_)));
        assert!(matches!(classify_telegram(200, "not json"), Outcome::Temporary(_)), "200 但看不懂：當成暫時性問題");
        assert_eq!(classify_discord(200, None, r#"{"id":"998877"}"#), Outcome::Sent("998877".into()));
        assert_eq!(classify_discord(204, None, ""), Outcome::Sent(String::new()));
        assert_eq!(classify_discord(429, None, r#"{"message":"You are being rate limited.","retry_after":2.3}"#), Outcome::Wait(3));
        assert_eq!(classify_discord(429, Some("7"), "{}"), Outcome::Wait(7));
        assert!(matches!(classify_discord(404, None, r#"{"message":"Unknown Webhook"}"#), Outcome::Rejected(e) if e.contains("Unknown Webhook")));
        assert!(matches!(classify_discord(500, None, ""), Outcome::Temporary(_)));
    }

    #[test]
    fn over_the_hourly_limit_the_most_pushed_go_first() {
        let (go, over) = choose(vec![art(1, 120), art(2, 400), art(3, 250), art(4, 250)], 2);
        assert_eq!(go.iter().map(|a| a.id).collect::<Vec<_>>(), vec![2, 3]);
        assert_eq!(over.iter().map(|a| a.id).collect::<Vec<_>>(), vec![4, 1]);
        let (go, over) = choose(vec![art(1, 120)], 0);
        assert!(go.is_empty() && over.len() == 1);
        assert_eq!(choose(vec![art(1, 120)], 9).0.len(), 1);
    }

    #[test]
    fn quiet_hours_let_fast_rising_articles_through() {
        let a = |id, gain| { let mut x = art(id, 100); x.gain = gain; x };
        let ids = |v: &[Article]| v.iter().map(|x| x.id).collect::<Vec<_>>();
        let (go, wait) = quiet_split(vec![a(1, Some(250)), a(2, Some(8)), a(3, None), a(4, Some(30))], 30);
        assert_eq!((ids(&go), ids(&wait)), (vec![1, 4], vec![2, 3]), "半夜的地震文照發，其餘先等");
        let (go, wait) = quiet_split(vec![a(1, Some(250))], 0);
        assert_eq!((go.len(), wait.len()), (0, 1), "門檻 0 = 安靜時段一律不發");
    }

    #[test]
    fn quiet_hours_can_wrap_past_midnight() {
        assert!(!quiet(3, 0, 0), "起迄相同 = 沒有安靜時段");
        assert!(quiet(2, 1, 7) && !quiet(7, 1, 7) && !quiet(0, 1, 7));
        assert!(quiet(23, 23, 7) && quiet(3, 23, 7) && !quiet(7, 23, 7) && !quiet(12, 23, 7));
        assert_eq!(boards_of("HatePolitics， sex ,"), vec!["hatepolitics", "sex"]);
    }

    // ---------- 整段流程：測試資料庫（PINTT_TEST_DB）＋本機的假 Telegram／Discord 伺服器 ----------

    type Log = std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>;
    type Script = std::sync::Arc<std::sync::Mutex<HashMap<String, std::collections::VecDeque<(u16, String)>>>>;

    async fn fake(log: Log, script: Script) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let srv = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", srv.local_addr().unwrap());
        let counter = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(100));
        tokio::spawn(async move {
            loop {
                let (mut conn, _) = srv.accept().await.unwrap();
                let (log, script, counter) = (log.clone(), script.clone(), counter.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 8192];
                    let (head, body) = loop {
                        let n = conn.read(&mut chunk).await.unwrap();
                        buf.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&buf).into_owned();
                        if let Some(at) = text.find("\r\n\r\n") {
                            let len: usize = text[..at].lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())).unwrap_or(0);
                            if buf.len() >= at + 4 + len {
                                break (text[..at].to_string(), String::from_utf8_lossy(&buf[at + 4..at + 4 + len]).into_owned());
                            }
                        }
                        assert!(n > 0, "連線提早關閉");
                    };
                    let line = head.lines().next().unwrap().to_string();
                    let (method, path) = { let mut p = line.split(' '); (p.next().unwrap().to_string(), p.next().unwrap().to_string()) };
                    let key = if path.contains("/bot") { path.rsplit('/').next().unwrap().to_string() } else { format!("discord {method}") };
                    log.lock().unwrap().push((key.clone(), body));
                    let scripted = script.lock().unwrap().get_mut(&key).and_then(|q| q.pop_front());
                    let id = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let (status, reply) = scripted.unwrap_or_else(|| match key.as_str() {
                        "discord POST" => (200, format!("{{\"id\":\"{id}\"}}")),
                        "discord DELETE" => (204, String::new()),
                        "deleteMessage" => (200, "{\"ok\":true,\"result\":true}".into()),
                        _ => (200, format!("{{\"ok\":true,\"result\":{{\"message_id\":{id}}}}}")),
                    });
                    conn.write_all(format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}", reply.len()).as_bytes()).await.unwrap();
                });
            }
        });
        base
    }

    #[tokio::test]
    async fn hot_articles_reach_both_channels_once_and_are_withdrawn() {
        use sqlx::Executor;
        let Some(url) = std::env::var("PINTT_TEST_DB").ok().filter(|u| !u.is_empty()) else {
            eprintln!("略過：沒有設定 PINTT_TEST_DB（見 scripts/test-db.sh）");
            return;
        };
        assert!(url.contains("@127.0.0.1:") || url.contains("@localhost:"), "PINTT_TEST_DB 只能指向本機的測試資料庫");
        let owner = sqlx::PgPool::connect(&url).await.unwrap();
        assert!(sqlx::query_scalar::<_, bool>("SELECT to_regclass('meta.test_database') IS NOT NULL").fetch_one(&owner).await.unwrap());
        let (log, script): (Log, Script) = Default::default();
        let base = fake(log.clone(), script.clone()).await;
        let cipher = Cipher::from_key(&[7u8; 32]).unwrap();
        const TOKEN: &str = "123456789:AAFakeFakeFakeFakeFakeFakeFakeFake_-1";
        owner.execute(r"
            TRUNCATE archive.articles, archive.boards CASCADE;
            TRUNCATE ops.feed_posts, ops.feed_tests, archive.trend_seen;
            DELETE FROM config.settings WHERE key LIKE 'feed.%' OR key = 'member.base_url';
            DELETE FROM config.secrets WHERE key LIKE 'feed.%';
            INSERT INTO config.settings (key, value) VALUES ('feed.telegram.enabled', 'true'), ('feed.discord.enabled', 'true'), ('feed.max_per_hour', '2'),
                   ('member.base_url', to_jsonb('https://pintt.test'::text));
            INSERT INTO archive.boards (name, title) VALUES ('Stock', '股票'), ('HatePolitics', '政黑'), ('NBA', 'NBA');
            INSERT INTO archive.articles (board_id, ptt_id, index_title, index_author, posted_ts, captured_at, last_fetched_at, latest_body, hot_at, state, net_push, push_up, push_down, push_arrow, backfill_at)
            SELECT b.id, 'M.' || (1798000000 + x.n) || '.A.00' || x.n, x.title, 'author', now() - interval '3 hours', now(), now(), '內文', now() - x.ago, 'public', x.net, x.net + 5, 5, 3,
                   CASE WHEN x.old THEN now() END
              FROM (VALUES (1, 'Stock', '[新聞] A 台積電', 300, false, interval '0'), (2, 'Stock', '[新聞] B 聯發科', 200, false, interval '0'),
                           (3, 'NBA', '[新聞] C 交易', 150, false, interval '0'), (4, 'HatePolitics', '[討論] D 選舉', 500, false, interval '0'),
                           (5, 'NBA', '[新聞] E 沒上過首頁', 900, false, interval '0'), (6, 'Stock', '[請益] F 之後才上榜', 90, false, interval '0'),
                           (7, 'Stock', '[新聞] G 補回的舊文', 800, true, interval '0'), (8, 'Stock', '[新聞] H 開啟前就上榜了', 400, false, interval '2 hours')) AS x(n, board, title, net, old, ago)
              JOIN archive.boards b ON b.name = x.board;
            -- 上過首頁即時熱門的：A、B、C、D（政黑，排除的看板）、G（補回的舊文，不算）、H（兩小時前就上榜，開啟推播之前）
            INSERT INTO archive.trend_seen (article_id, first_seen_at, gain, net_push)
            SELECT id, CASE WHEN index_title LIKE '%H 開啟前%' THEN now() - interval '2 hours' ELSE now() END, 30, net_push
              FROM archive.articles WHERE index_title !~ '(E 沒上過|F 之後才)';
            INSERT INTO seo.push_digests (article_id, digest, model, pushes)
            SELECT id, jsonb_build_object('summary', '多數人覺得比預期好。', 'views', '[]'::jsonb), 'test', 60 FROM archive.articles WHERE index_title LIKE '%A 台積電';
        ").await.unwrap();
        for (k, v) in [(KEY_TG_TOKEN, TOKEN.to_string()), (KEY_TG_CHAT, "@pintt_test".to_string()), (KEY_DISCORD, format!("{base}/api/webhooks/1/hooktoken"))] {
            sqlx::query("INSERT INTO config.secrets (key, value_enc) VALUES ($1, $2)").bind(k).bind(cipher.seal_aad(v.as_bytes(), &secret_aad(k)).unwrap()).execute(&owner).await.unwrap();
        }
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(3)
            .after_connect(|conn, _| Box::pin(async move { conn.execute("SET ROLE pintt_notifier").await.map(|_| ()) }))
            .connect(&url)
            .await
            .unwrap();
        let s = pintt_common::settings::load(&pool).await.unwrap();
        let http = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(10)).redirect(reqwest::redirect::Policy::none()).build().unwrap();
        let mut feed = Feed::new(pool.clone(), cipher, http);
        feed.telegram_api = base.clone();
        feed.strict_discord = false;
        // 第一張圖卡被 Telegram 拒絕（改發純文字）；Discord 第一次要求等 0.2 秒
        script.lock().unwrap().insert("sendPhoto".into(), [(400, r#"{"ok":false,"description":"Bad Request: failed to get HTTP URL content"}"#.to_string())].into());
        script.lock().unwrap().insert("discord POST".into(), [(429, r#"{"message":"You are being rate limited.","retry_after":0.2}"#.to_string())].into());

        feed.tick(&s).await.unwrap();
        let rows = |dest: &'static str| { let owner = owner.clone(); async move {
            sqlx::query_as::<_, (String, String, Option<String>, i16)>("SELECT left(split_part(title, ' ', 2), 1), state, error, attempts FROM ops.feed_posts WHERE dest = $1 ORDER BY 1")
                .bind(dest).fetch_all(&owner).await.unwrap()
        } };
        let tg = rows("telegram").await;
        assert_eq!(tg.iter().map(|r| (r.0.as_str(), r.1.as_str())).collect::<Vec<_>>(), vec![("A", "sent"), ("B", "sent"), ("C", "dropped")],
                   "上限 2 則：推文多的 A、B 送出，C 略過；政黑、沒上過首頁的、補回的、開啟前就上榜的都不算");
        assert_eq!(tg[2].2.as_deref(), Some("超過每小時上限"));
        let calls = |k: &str| log.lock().unwrap().iter().filter(|c| c.0 == k).map(|c| c.1.clone()).collect::<Vec<_>>();
        assert_eq!((calls("sendPhoto").len(), calls("sendMessage").len()), (2, 1), "A 的圖被拒絕 → 改發文字；B 直接附圖");
        let first: Value = serde_json::from_str(&calls("sendMessage")[0]).unwrap();
        assert_eq!(first["chat_id"], "@pintt_test");
        assert!(first["text"].as_str().unwrap().contains("A 台積電") && first["text"].as_str().unwrap().contains("多數人覺得比預期好") && first["text"].as_str().unwrap().contains("https://pintt.test/a/Stock/M.1798000001.A.001?utm_source=telegram"));
        let photo: Value = serde_json::from_str(&calls("sendPhoto")[1]).unwrap();
        assert_eq!(photo["photo"], "https://pintt.test/api/og/a/Stock/M.1798000002.A.002.png");
        // Discord：A 被要求等待 → 這一輪停住，B 還沒送
        let dc = rows("discord").await;
        assert_eq!(dc.iter().map(|r| (r.0.as_str(), r.1.as_str())).collect::<Vec<_>>(), vec![("A", "retry"), ("C", "dropped")]);
        assert_eq!(calls("discord POST").len(), 1);

        // 等過了對方要求的時間，下一分鐘：A 重送成功，B 也送出
        tokio::time::sleep(Duration::from_millis(2300)).await;
        for _ in 0..4 { feed.tick(&s).await.unwrap(); }
        let dc = rows("discord").await;
        assert_eq!(dc.iter().map(|r| (r.0.as_str(), r.1.as_str(), r.3)).collect::<Vec<_>>(), vec![("A", "sent", 2), ("B", "sent", 1), ("C", "dropped", 0)]);
        let embed: Value = serde_json::from_str(&calls("discord POST")[1]).unwrap();
        assert_eq!(embed["embeds"][0]["url"], "https://pintt.test/a/Stock/M.1798000001.A.001?utm_source=discord&utm_medium=social");

        // 再跑幾分鐘：發過的不會再發
        let before = log.lock().unwrap().len();
        for _ in 0..8 { feed.tick(&s).await.unwrap(); }
        assert_eq!(log.lock().unwrap().len(), before, "沒有新的請求");

        // 文章下架 → 兩邊的訊息都刪掉
        sqlx::query("UPDATE archive.articles SET public_hidden = true WHERE index_title LIKE '%A 台積電'").execute(&owner).await.unwrap();
        for _ in 0..20 { feed.tick(&s).await.unwrap(); }
        assert_eq!((calls("deleteMessage").len(), log.lock().unwrap().iter().filter(|c| c.0 == "discord DELETE").count()), (1, 1));
        let removed: i64 = sqlx::query_scalar("SELECT count(*) FROM ops.feed_posts WHERE removed_at IS NOT NULL AND title LIKE '%A 台積電'").fetch_one(&owner).await.unwrap();
        assert_eq!(removed, 2);

        // 後台的測試訊息：一個成功、一個被拒絕（錯誤寫回去，不含 token）
        script.lock().unwrap().insert("sendMessage".into(), [(403, r#"{"ok":false,"description":"Forbidden: bot is not a member of the channel chat"}"#.to_string())].into());
        sqlx::query("INSERT INTO ops.feed_tests (dest) VALUES ('telegram'), ('discord')").execute(&owner).await.unwrap();
        feed.tick(&s).await.unwrap();
        let tests: Vec<(String, Option<bool>, Option<String>)> = sqlx::query_as("SELECT dest, ok, error FROM ops.feed_tests ORDER BY id").fetch_all(&owner).await.unwrap();
        assert_eq!((tests[0].1, tests[1].1), (Some(false), Some(true)));
        assert!(tests[0].2.as_deref().unwrap().contains("bot is not a member"));
        let leaked: i64 = sqlx::query_scalar("SELECT (SELECT count(*) FROM ops.feed_posts WHERE error LIKE '%AAFake%' OR error LIKE '%hooktoken%') + (SELECT count(*) FROM ops.feed_tests WHERE error LIKE '%AAFake%' OR error LIKE '%hooktoken%')")
            .fetch_one(&owner).await.unwrap();
        assert_eq!(leaked, 0);

        // 關掉推播時什麼都不做
        sqlx::query("UPDATE config.settings SET value = 'false' WHERE key IN ('feed.telegram.enabled', 'feed.discord.enabled')").execute(&owner).await.unwrap();
        sqlx::query("INSERT INTO archive.trend_seen (article_id, gain, net_push) SELECT id, 50, net_push FROM archive.articles WHERE index_title LIKE '%F 之後才上榜'").execute(&owner).await.unwrap();
        let off = pintt_common::settings::load(&pool).await.unwrap();
        let before = log.lock().unwrap().len();
        for _ in 0..8 { feed.tick(&off).await.unwrap(); }
        assert_eq!(log.lock().unwrap().len(), before);
    }
}
