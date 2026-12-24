//! pintt-public-api：公開站的唯讀 API（由 public-web 在伺服器端呼叫）。
//!
//! - 資料庫角色 pintt_public 只能讀 pub.* 視圖、新增瀏覽紀錄；讀不到 archive、IP、會員資料。
//! - 維護模式、每 IP 流量限制、文章瀏覽紀錄（加密 IP＋帶金鑰雜湊，保留天數由設定決定）。
//! - 每個頁面一次請求：首頁回傳列表＋動態看板＋竄升；文章頁回傳全文＋推文＋圖片＋熱度。

mod bookmarks;
mod counts;
mod limiter;
mod feeds;
mod links;
mod memes;
mod ranks;

use anyhow::{bail, Context, Result};
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use pintt_common::crypto::Cipher;
use pintt_common::settings::{Live, Settings};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::types::Json as SqlJson;
use sqlx::Row;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use tracing::{info, warn};

#[derive(Clone)]
struct AppState {
    pool: sqlx::PgPool,
    live: Live,
    limiter: Arc<limiter::Limiter>,
    ip_cipher: Arc<Cipher>,
    ip_hash_key: Arc<Vec<u8>>,
    trust_proxy: bool,
}

struct ApiError(StatusCode, &'static str);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        warn!(error = %e, "資料庫錯誤");
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "internal")
    }
}

type ApiResult<T> = std::result::Result<T, ApiError>;

fn env(k: &str, d: Option<&str>) -> Result<String> {
    match (std::env::var(k), d) {
        (Ok(v), _) => Ok(v),
        (Err(_), Some(d)) => Ok(d.into()),
        _ => bail!("缺少環境變數 {k}"),
    }
}

// ---------- 用戶端 IP、維護模式、流量限制 ----------

fn client_ip(state: &AppState, headers: &HeaderMap, peer: Option<IpAddr>) -> Option<IpAddr> {
    if state.trust_proxy {
        if let Some(ip) = headers.get("x-real-ip").and_then(|v| v.to_str().ok()).and_then(|s| s.trim().parse().ok()) {
            return Some(ip);
        }
    }
    peer
}

fn ip_in(ip: IpAddr, rule: &str) -> bool {
    let (net, bits) = match rule.split_once('/') {
        Some((n, b)) => (n, b.parse::<u32>().ok()),
        None => (rule, None),
    };
    let Ok(net) = net.parse::<IpAddr>() else { return false };
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            let bits = bits.unwrap_or(32).min(32);
            let mask = if bits == 0 { 0 } else { u32::MAX << (32 - bits) };
            u32::from(a) & mask == u32::from(b) & mask
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => {
            let bits = bits.unwrap_or(128).min(128);
            let mask = if bits == 0 { 0 } else { u128::MAX << (128 - bits) };
            u128::from(a) & mask == u128::from(b) & mask
        }
        _ => false,
    }
}

fn maintenance(s: &Settings, ip: Option<IpAddr>) -> Option<Value> {
    if !s.bool("site.maintenance.enabled") {
        return None;
    }
    let now = Utc::now();
    if s.opt_time("site.maintenance.starts_at").is_some_and(|t| now < t)
        || s.opt_time("site.maintenance.ends_at").is_some_and(|t| now >= t)
    {
        return None;
    }
    if ip.is_some_and(|ip| s.str_list("site.maintenance.allow_ips").iter().any(|r| ip_in(ip, r))) {
        return None;
    }
    Some(json!({ "message": s.text("site.maintenance.message"), "ends_at": s.opt_time("site.maintenance.ends_at") }))
}

async fn guard(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let peer = req.extensions().get::<axum::extract::ConnectInfo<SocketAddr>>().map(|c| c.0.ip());
    let ip = client_ip(&state, req.headers(), peer);
    let s = state.live.get();
    if req.uri().path() != "/healthz" {
        // 頁面統計（/api/nav）每次換頁都會送：另外計額度，不佔一般 API 的流量限制
        let prefix = if req.uri().path() == "/api/nav" { "nav:" } else { "" };
        let key = format!("{prefix}{}", ip.map(|i| i.to_string()).unwrap_or_default());
        let max = s.int("site.rate_limit_per_min").clamp(1, u32::MAX as i64) as u32;
        if !state.limiter.check(&key, max, std::time::Duration::from_secs(60)) {
            let mut r = ApiError(StatusCode::TOO_MANY_REQUESTS, "rate_limited").into_response();
            r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
            return r;
        }
        if let Some(m) = maintenance(&s, ip) {
            return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": "maintenance", "maintenance": m }))).into_response();
        }
    }
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    res
}

/// 台灣時間某一天（YYYY-MM-DD）的起訖（UTC）；未來的日期或 2000 年以前不接受
fn taipei_day(d: &str) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    let date = NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()?;
    let tz = chrono::FixedOffset::east_opt(8 * 3600)?;
    let from = tz.from_local_datetime(&date.and_hms_opt(0, 0, 0)?).single()?.with_timezone(&Utc);
    if from > Utc::now() || date < NaiveDate::from_ymd_opt(2000, 1, 1)? {
        return None;
    }
    Some((from, from + Duration::days(1)))
}

/// 台灣時間某一年（YYYY）、某月（YYYY-MM）或某天（YYYY-MM-DD）的起訖（UTC）
fn taipei_period(p: &str) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    let tz = chrono::FixedOffset::east_opt(8 * 3600)?;
    let (start, end) = match p.len() {
        4 => {
            let y: i32 = p.parse().ok()?;
            (NaiveDate::from_ymd_opt(y, 1, 1)?, NaiveDate::from_ymd_opt(y + 1, 1, 1)?)
        }
        7 => {
            let d = NaiveDate::parse_from_str(&format!("{p}-01"), "%Y-%m-%d").ok()?;
            let next = if d.format("%m").to_string() == "12" {
                NaiveDate::from_ymd_opt(d.format("%Y").to_string().parse::<i32>().ok()? + 1, 1, 1)?
            } else {
                NaiveDate::parse_from_str(&format!("{}-{:02}-01", d.format("%Y"), d.format("%m").to_string().parse::<u32>().ok()? + 1), "%Y-%m-%d").ok()?
            };
            (d, next)
        }
        10 => return taipei_day(p),
        _ => return None,
    };
    let from = tz.from_local_datetime(&start.and_hms_opt(0, 0, 0)?).single()?.with_timezone(&Utc);
    let to = tz.from_local_datetime(&end.and_hms_opt(0, 0, 0)?).single()?.with_timezone(&Utc);
    if from > Utc::now() || start < NaiveDate::from_ymd_opt(2000, 1, 1)? {
        return None;
    }
    Some((from, to))
}

/// 話題清單（快取）：Claude 標註、Opus 審核過的話題字典（已啟用、文章數達門檻），每 10 分鐘重讀
static TOPICS: std::sync::Mutex<Option<(std::time::Instant, Vec<(String, usize)>)>> = std::sync::Mutex::new(None);

async fn topic_list(state: &AppState) -> ApiResult<Vec<(String, usize)>> {
    if let Some((t, v)) = TOPICS.lock().unwrap().as_ref() {
        if t.elapsed().as_secs() < 600 {
            return Ok(v.clone());
        }
    }
    let list: Vec<(String, usize)> =
        sqlx::query_as::<_, (String, i64)>("SELECT name, n FROM pub.topic_stats WHERE n >= $1 ORDER BY n DESC, name LIMIT 3000")
            .bind(state.live.get().int("seo.topics.min_articles"))
            .fetch_all(&state.pool)
            .await?
            .into_iter()
            .map(|(w, n)| (w, n as usize))
            .collect();
    *TOPICS.lock().unwrap() = Some((std::time::Instant::now(), list.clone()));
    Ok(list)
}

/// 話題頁開放搜尋引擎收錄、列進 sitemap 的最少文章數（太少的頁面內容單薄，對整站評價不利；頁面照樣可以看）
const TOPIC_INDEX_MIN: usize = 5;

/// 本週熱門話題（最近 7 天文章數最多的已啟用話題，快取 10 分鐘）
static TRENDING: std::sync::Mutex<Option<(std::time::Instant, Vec<(String, i64)>)>> = std::sync::Mutex::new(None);

async fn trending(state: &AppState) -> ApiResult<Vec<(String, i64)>> {
    if let Some((t, v)) = TRENDING.lock().unwrap().as_ref() {
        if t.elapsed().as_secs() < 600 {
            return Ok(v.clone());
        }
    }
    let listed = topic_list(state).await?;
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT x.name, count(*) AS n FROM pub.article_topic_list x JOIN pub.articles a ON a.id = x.article_id
          WHERE a.posted_ts > now() - interval '7 days' GROUP BY x.name ORDER BY count(*) DESC, x.name LIMIT 200",
    )
    .fetch_all(&state.pool)
    .await?;
    let list: Vec<(String, i64)> = rows.into_iter().filter(|(w, _)| listed.iter().any(|(l, _)| l == w)).take(40).collect();
    *TRENDING.lock().unwrap() = Some((std::time::Instant::now(), list.clone()));
    Ok(list)
}

/// 例行文（頭條、竄升區不列）：每天固定會有的文章，推文一定很多，但不是「現在發生什麼事」。
/// - 同看板、標題去掉數字與日期後相同，最近 14 天在 3 個不同的日子出現過（盤後閒聊、直播單、三大法人統計表）
/// - 實況／直播類（[Live]、[直播]、[實況]、集中串）
/// 快取 10 分鐘。
static ROUTINE: std::sync::Mutex<Option<(std::time::Instant, std::sync::Arc<std::collections::HashSet<i64>>)>> = std::sync::Mutex::new(None);

async fn routine_ids(state: &AppState) -> ApiResult<std::sync::Arc<std::collections::HashSet<i64>>> {
    if let Some((t, v)) = ROUTINE.lock().unwrap().as_ref() {
        if t.elapsed().as_secs() < 600 {
            return Ok(v.clone());
        }
    }
    let ids: Vec<i64> = sqlx::query_scalar(
        r"WITH r AS (SELECT id, board, title, posted_ts,
                            regexp_replace(regexp_replace(title, '^\s*((Re|Fw)\s*[:：]\s*)+', '', 'i'), '[0-9０-９\s/.()（）:：-]+', '', 'g') AS k,
                            (posted_ts AT TIME ZONE 'Asia/Taipei')::date AS d
                       FROM pub.articles WHERE posted_ts > now() - interval '14 days'),
               s AS (SELECT board, k FROM r GROUP BY board, k HAVING count(DISTINCT d) >= 3)
          SELECT r.id FROM r
           WHERE r.posted_ts > now() - interval '3 days'
             AND (EXISTS (SELECT 1 FROM s WHERE s.board = r.board AND s.k = r.k)
                  OR r.title ~* '^\s*((Re|Fw)\s*[:：]\s*)*\[\s*(live|直播|實況|閒聊區)'
                  OR r.title ~ '(盤中閒聊|盤後閒聊|盤前閒聊|直播單|集中串|集中討論|閒聊區)')",
    )
    .fetch_all(&state.pool)
    .await?;
    let set = std::sync::Arc::new(ids.into_iter().collect::<std::collections::HashSet<i64>>());
    *ROUTINE.lock().unwrap() = Some((std::time::Instant::now(), set.clone()));
    Ok(set)
}

/// 竄升最快：過去一小時淨推文增加最多的文章（以快照計），不含例行文。首頁與文章頁共用，快取 1 分鐘。
/// 一小時前沒有快照的，只有剛發的文（兩小時內）才從 0 算起；補回的舊文剛抓進來也沒有舊快照，不能把整篇推文數當成竄升
type RisingCache = std::sync::Mutex<Option<(std::time::Instant, Option<DateTime<Utc>>, Vec<(i64, Value)>)>>;
static RISING: RisingCache = std::sync::Mutex::new(None);

async fn rising_list(state: &AppState, cutoff: Option<DateTime<Utc>>) -> ApiResult<Vec<(i64, Value)>> {
    if let Some((t, c, v)) = RISING.lock().unwrap().as_ref() {
        if t.elapsed().as_secs() < 60 && *c == cutoff {
            return Ok(v.clone());
        }
    }
    let routine = routine_ids(state).await?;
    let list: Vec<(i64, Value)> = sqlx::query(
        r"SELECT * FROM (
            SELECT a.id, a.board, a.board_title, a.ptt_id, a.title, a.net_push, a.hot,
                   a.net_push - coalesce((SELECT h.net_push FROM pub.heat h WHERE h.article_id = a.id
                                            AND h.taken_at <= now() - interval '1 hour' ORDER BY h.taken_at DESC LIMIT 1),
                                         CASE WHEN a.posted_ts > now() - interval '2 hours' THEN 0 END) AS gain
              FROM pub.articles a
             WHERE a.last_fetched_at > now() - interval '3 hours'
               AND ($1::timestamptz IS NULL OR a.posted_ts >= $1)) x
           WHERE gain > 0 ORDER BY gain DESC, net_push DESC LIMIT 40",
    )
    .bind(cutoff)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .filter(|r| !routine.contains(&r.get::<i64, _>("id")))
    .take(8)
    .map(|r| (r.get::<i64, _>("id"), json!({ "board": r.get::<String, _>("board"), "board_title": r.get::<String, _>("board_title"),
                     "ptt_id": r.get::<String, _>("ptt_id"), "title": r.get::<String, _>("title"),
                     "net": r.get::<i32, _>("net_push"), "gain": r.get::<i32, _>("gain"), "hot": r.get::<bool, _>("hot") })))
    .collect();
    *RISING.lock().unwrap() = Some((std::time::Instant::now(), cutoff, list.clone()));
    Ok(list)
}

/// 話題頁的補充資訊：類別、討論期間、主要看板、相關話題（常一起出現的話題，依關聯強度排序，不只是篇數多的大話題）
static TOPIC_INFO: std::sync::Mutex<Option<std::collections::HashMap<i64, (std::time::Instant, Value)>>> = std::sync::Mutex::new(None);

async fn topic_info(state: &AppState, id: i64) -> ApiResult<Value> {
    if let Some((t, v)) = TOPIC_INFO.lock().unwrap().as_ref().and_then(|m| m.get(&id)) {
        if t.elapsed().as_secs() < 600 {
            return Ok(v.clone());
        }
    }
    let v = topic_info_load(state, id).await?;
    let mut g = TOPIC_INFO.lock().unwrap();
    let m = g.get_or_insert_with(Default::default);
    if m.len() > 5000 {
        m.retain(|_, (t, _)| t.elapsed().as_secs() < 600);
    }
    m.insert(id, (std::time::Instant::now(), v.clone()));
    Ok(v)
}

async fn topic_info_load(state: &AppState, id: i64) -> ApiResult<Value> {
    let (kind, n): (String, i64) = sqlx::query_as("SELECT kind, n FROM pub.topic_stats WHERE id = $1").bind(id).fetch_one(&state.pool).await?;
    let (first, last): (Option<DateTime<Utc>>, Option<DateTime<Utc>>) = sqlx::query_as(
        "SELECT min(a.posted_ts), max(a.posted_ts) FROM pub.article_topic_list x JOIN pub.articles a ON a.id = x.article_id WHERE x.topic_id = $1",
    )
    .bind(id)
    .fetch_one(&state.pool)
    .await?;
    let boards: Vec<Value> = sqlx::query_as::<_, (String, String, i64)>(
        "SELECT a.board, a.board_title, count(*) FROM pub.article_topic_list x JOIN pub.articles a ON a.id = x.article_id
          WHERE x.topic_id = $1 GROUP BY a.board, a.board_title ORDER BY count(*) DESC, a.board LIMIT 6",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .map(|(b, t, n)| json!({ "board": b, "board_title": t, "n": n }))
    .collect();
    // 共同出現次數 ÷ √(對方的文章數)：不讓「國民黨」這種到處都有的大話題蓋掉真正相關的
    let listed = topic_list(state).await?;
    let co: Vec<(String, i64)> = sqlx::query_as(
        "SELECT y.name, count(*) AS c FROM pub.article_topic_list x
           JOIN pub.article_topic_list y ON y.article_id = x.article_id AND y.topic_id <> x.topic_id
           JOIN pub.articles a ON a.id = x.article_id
          WHERE x.topic_id = $1
          GROUP BY y.name HAVING count(*) >= 2 ORDER BY count(*) DESC, y.name LIMIT 300",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?;
    let mut scored: Vec<(f64, String)> = co
        .into_iter()
        .filter_map(|(w, c)| listed.iter().find(|(l, _)| *l == w).map(|(_, n)| (c as f64 / (*n as f64).sqrt(), w)))
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let related: Vec<Value> = scored.into_iter().take(12).map(|(_, w)| json!({ "t": w })).collect();
    Ok(json!({ "kind": kind, "n": n, "first": first, "last": last, "boards": boards, "related": related }))
}

/// 話題列表（/topics 頁、sitemap）
/// IndexNow 金鑰（公開站在 /indexnow.txt 提供給搜尋引擎驗證；本來就是公開的值）
async fn indexnow_key(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let key: Option<String> = sqlx::query_scalar("SELECT key FROM pub.indexnow_key").fetch_optional(&state.pool).await?;
    Ok(Json(json!({ "key": key })))
}

async fn topics_api(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let s = state.live.get();
    let list = topic_list(&state).await?;
    let hot = trending(&state).await?;
    Ok(Json(json!({
        "site": site_info(&s),
        "topics": list.iter().map(|(w, n)| json!({ "t": w, "n": n })).collect::<Vec<_>>(),
        "trending": hot.iter().map(|(w, n)| json!({ "t": w, "n": n })).collect::<Vec<_>>(),
    })))
}

/// 公開期限：發文時間早於這個時間的爆文不在公開站顯示（None = 永久公開）
fn public_cutoff(s: &Settings) -> Option<DateTime<Utc>> {
    match s.int("site.public_days") {
        d if d > 0 => Some(Utc::now() - Duration::days(d)),
        _ => None,
    }
}

// ---------- PTT ID 遮蔽 ----------

/// octobird → octXXXXX（保留前 keep 個字，其餘換成 X；太短的至少遮一半）
fn mask_id(id: &str, keep: usize) -> String {
    let n = id.chars().count();
    let keep = keep.min(n / 2).max(1).min(n);
    id.chars().take(keep).collect::<String>() + &"X".repeat(n - keep)
}

/// 「comp2468 (ilikemiku)」→ 只留遮蔽後的 ID，暱稱不顯示
fn mask_author(author: &str, keep: usize) -> String {
    let id = author.split_whitespace().next().unwrap_or("");
    mask_id(id, keep)
}

/// 內文裡引用行、編輯紀錄、轉錄信頭等固定格式的 ID 也遮掉
fn mask_body(body: &str, keep: usize) -> String {
    pintt_common::ptt_text::mask_body_ids(body, |id| mask_id(id, keep))
}

/// 內文裡的 `⟦push:N⟧`（爬蟲標記：作者在第 N 則推文之後補的文字）→（本文, [(N, 文字)]）
fn split_replies(body: &str) -> (String, Vec<(usize, String)>) {
    let mut main = String::new();
    let mut replies: Vec<(usize, String)> = Vec::new();
    for line in body.split('\n') {
        let n = line.strip_prefix("⟦push:").and_then(|x| x.strip_suffix('⟧')).and_then(|x| x.parse::<usize>().ok());
        match (n, replies.last_mut()) {
            (Some(n), _) => replies.push((n, String::new())),
            (None, Some((_, t))) => {
                t.push_str(line);
                t.push('\n');
            }
            (None, None) => {
                main.push_str(line);
                main.push('\n');
            }
        }
    }
    for r in &mut replies {
        r.1 = r.1.trim_matches('\n').to_string();
    }
    replies.retain(|r| !r.1.trim().is_empty());
    (main.trim_end().to_string(), replies)
}

struct Masker {
    on: bool,
    keep: usize,
}

/// 推文預覽從每篇的前幾則裡挑
const PREVIEW_POOL: i32 = 300;
/// 推文預覽一則最多幾個字
const PREVIEW_CHARS: usize = 60;
/// 每篇挑 3 則不同帳號的推文（$1 文章編號、$2 只看前幾則、$3 true = 每篇固定挑同樣三則，分享圖卡用：圖要能快取）。
/// 應要求遮蔽的、沒有內容的不挑。挑出來的照原本的先後排
const PUSH_PREVIEW_SQL: &str = "SELECT article_id, tag, user_id, content, time_text FROM (
        SELECT d.*, row_number() OVER (PARTITION BY article_id ORDER BY CASE WHEN $3 THEN hashtext(user_id || article_id::text) ELSE (random() * 2147483647)::int END) AS rn
          FROM (SELECT DISTINCT ON (article_id, user_id) article_id, ord, tag, user_id, content, time_text
                  FROM pub.pushes
                 WHERE article_id = ANY($1) AND ord < $2 AND NOT masked AND user_id IS NOT NULL AND length(btrim(coalesce(content, ''))) >= 2
                 ORDER BY article_id, user_id, CASE WHEN $3 THEN ord::float8 ELSE random() END) d
     ) x WHERE rn <= 3 ORDER BY article_id, ord";

/// 最多 max 個字，超過的截掉加「…」
fn clip(s: &str, max: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= max {
        return t.to_owned();
    }
    let mut out: String = t.chars().take(max).collect();
    out.push('…');
    out
}

impl Masker {
    fn new(s: &Settings) -> Masker {
        Masker { on: s.bool("site.mask_ids"), keep: s.int("site.mask_keep").clamp(1, 8) as usize }
    }
    fn id(&self, id: &str) -> String {
        if self.on { mask_id(id, self.keep) } else { id.to_string() }
    }
    fn author(&self, a: &str) -> String {
        if self.on { mask_author(a, self.keep) } else { a.to_string() }
    }
    /// 內文：引用行的 ID 遮蔽；文字形式的推文行（作者編輯後的推文、內文引用的推文）
    /// 帳號照遮蔽設定、IP 一律拿掉
    fn body(&self, b: &str) -> String {
        let b = pintt_common::ptt_text::redact_line_ips(&pintt_common::ptt_text::redact_push_lines(b, |u| self.id(u)));
        if self.on { mask_body(&b, self.keep) } else { b }
    }
}

fn site_info(s: &Settings) -> Value {
    json!({
        "source_url": s.text("site.source_url"),
        "indexable": s.bool("site.indexable"),
        // 梗圖牆有開才顯示入口
        "memes": s.bool("memes.enabled"),
        // 轉貼排行用連結預覽的資料，預覽關掉就沒有
        "links": s.bool("links.preview_enabled"),
        // 正式網址（robots.txt、sitemap 用；不用請求帶來的 Host，避免被偽造）
        "base_url": s.text("member.base_url"),
        "version": env!("CARGO_PKG_VERSION"),
    })
}

// ---------- 每頁共用：跑馬燈、看板導覽列 ----------

/// 跑馬燈與導覽列每一頁都要，內容對所有人都一樣：各快取 1 分鐘（每頁少兩個要掃過全部爆文的查詢）
type ListCache = std::sync::Mutex<Option<(std::time::Instant, Vec<Value>)>>;
static TICKER: ListCache = std::sync::Mutex::new(None);
static NAV: ListCache = std::sync::Mutex::new(None);

fn cached_list(c: &ListCache) -> Option<Vec<Value>> {
    c.lock().unwrap().as_ref().filter(|(t, _)| t.elapsed().as_secs() < 60).map(|(_, v)| v.clone())
}

async fn ticker_items(state: &AppState, cutoff: Option<DateTime<Utc>>) -> ApiResult<Vec<Value>> {
    if let Some(v) = cached_list(&TICKER) {
        return Ok(v);
    }
    let v = ticker_load(state, cutoff).await?;
    *TICKER.lock().unwrap() = Some((std::time::Instant::now(), v.clone()));
    Ok(v)
}

async fn ticker_load(state: &AppState, cutoff: Option<DateTime<Utc>>) -> ApiResult<Vec<Value>> {
    Ok(sqlx::query(
        r"SELECT board, board_title, ptt_id, title, net_push FROM pub.articles
           WHERE hot AND ($1::timestamptz IS NULL OR posted_ts >= $1) ORDER BY hot_at DESC NULLS LAST LIMIT 12",
    )
    .bind(cutoff)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| json!({ "board": r.get::<String, _>("board"), "board_title": r.get::<String, _>("board_title"),
                     "ptt_id": r.get::<String, _>("ptt_id"), "title": r.get::<String, _>("title"), "net": r.get::<i32, _>("net_push") }))
    .collect())
}

async fn nav_boards(state: &AppState, s: &Settings, cutoff: Option<DateTime<Utc>>) -> ApiResult<Vec<Value>> {
    if let Some(v) = cached_list(&NAV) {
        return Ok(v);
    }
    let v = nav_load(state, s, cutoff).await?;
    *NAV.lock().unwrap() = Some((std::time::Instant::now(), v.clone()));
    Ok(v)
}

async fn nav_load(state: &AppState, s: &Settings, cutoff: Option<DateTime<Utc>>) -> ApiResult<Vec<Value>> {
    // 導覽列：前幾名固定給長期大板（近 30 天爆文數），其餘給近期熱門（近 N 小時爆文數，含觀察中的爆文）。
    // 例如棒球比賽期間棒球板爆文多，就會自動排到前面；熱度退了自然掉下來。
    Ok(sqlx::query(
        r"WITH stats AS (
            SELECT a.board AS name, min(a.board_title) AS title,
                   count(*) FILTER (WHERE a.published AND a.posted_ts > now() - interval '30 days') AS long_term,
                   count(*) FILTER (WHERE a.hot_at > now() - make_interval(hours => $1)) AS recent
              FROM pub.articles a WHERE a.hot AND ($4::timestamptz IS NULL OR a.posted_ts >= $4) GROUP BY a.board),
          fixed AS (SELECT name, title, 0 AS grp, long_term AS score FROM stats WHERE long_term > 0
                     ORDER BY long_term DESC, name LIMIT $2),
          trending AS (SELECT name, title, 1 AS grp, recent AS score FROM stats
                        WHERE recent > 0 AND name NOT IN (SELECT name FROM fixed)
                        ORDER BY recent DESC, name LIMIT greatest($3 - (SELECT count(*) FROM fixed), 0))
         SELECT name, title FROM (SELECT * FROM fixed UNION ALL SELECT * FROM trending) x ORDER BY grp, score DESC, name",
    )
    .bind(i32::try_from(s.int("site.nav.window_hours")).unwrap_or(48))
    .bind(s.int("site.nav.fixed"))
    .bind(s.int("site.nav.total"))
    .bind(cutoff)
    .fetch_all(&state.pool)
        .await?
        .iter()
        .map(|r| json!({ "name": r.get::<String, _>("name"), "title": r.get::<String, _>("title") }))
        .collect())
}

// ---------- 首頁 ----------

#[derive(Deserialize)]
struct HomeQuery {
    board: Option<String>,
    range: Option<String>,
    /// 單日爆文頁（YYYY-MM-DD，台灣時間的那一天）；有給就不看 range
    date: Option<String>,
    /// 年／月／日爆文頁（YYYY、YYYY-MM、YYYY-MM-DD，台灣時間）；有給就不看 range
    period: Option<String>,
    /// 1 = 全部公開文章（不只爆文）：看板「全部」、分類頁、話題頁
    all: Option<u8>,
    /// 看板分類（標題開頭的 [分類]）
    cat: Option<String>,
    /// 話題詞（標題含這個詞）
    topic: Option<String>,
    /// 討論串：串裡任何一篇的文章代碼（要同時給 board）。列出同看板、同標題的原文與回文
    thread: Option<String>,
    sort: Option<String>,
    page: Option<i64>,
}

#[derive(Deserialize)]
struct SearchQuery {
    q: Option<String>,
    board: Option<String>,
    page: Option<i64>,
    /// 1：推文內容也搜（任一則推文含全部關鍵字）
    pushes: Option<u8>,
    /// 1：文章內文也搜（內文含全部關鍵字）
    body: Option<u8>,
}

/// 搜尋公開的爆文標題（新到舊）。會員看得到的更多文章由會員 API 的 /search 搜尋。
fn search_error(e: sqlx::Error) -> ApiError {
    if pintt_common::search::timed_out(&e) {
        ApiError(StatusCode::GATEWAY_TIMEOUT, "search_timeout")
    } else {
        e.into()
    }
}

async fn search(State(state): State<AppState>, Query(q): Query<SearchQuery>) -> ApiResult<Json<Value>> {
    let s = state.live.get();
    let Some(pats) = pintt_common::search::patterns(q.q.as_deref().unwrap_or("")) else {
        return Err(ApiError(StatusCode::BAD_REQUEST, "bad_query"));
    };
    let board = q.board.as_deref().filter(|b| !b.is_empty());
    if board.is_some_and(|b| !valid_board(b)) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "bad_board"));
    }
    const SIZE: i64 = 30;
    let page = q.page.unwrap_or(1).clamp(1, 50);
    let mk = Masker::new(&s);
    let with_pushes = q.pushes == Some(1);
    let with_body = q.body == Some(1);
    // 搜尋詞剛好是某個話題（或它的別名、暱稱）：這個話題是主角的文章也算符合（標題沒寫到那個詞也找得到）
    // 即使爬蟲不遵守 robots.txt，全文搜尋仍會留一個名額給只查標題的人。
    static FULL_TEXT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(3);
    let _full_text = if with_pushes || with_body {
        Some(FULL_TEXT.try_acquire().map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS, "rate_limited"))?)
    } else { None };
    let _permit = pintt_common::search::try_search(None).ok_or(ApiError(StatusCode::TOO_MANY_REQUESTS, "rate_limited"))?;
    let mut tx = pintt_common::search::transaction(&state.pool).await?;
    let topic_hit: Option<(i64, String)> = match q.q.as_deref().map(str::trim).filter(|t| !t.is_empty() && t.chars().count() <= 60) {
        Some(t) => sqlx::query_as("SELECT id, name FROM pub.topic_alias WHERE alias = $1")
            .bind(pintt_common::topic_key::topic_key(t))
            .fetch_optional(&mut *tx)
            .await.map_err(search_error)?,
        None => None,
    };
    let topic_id = topic_hit.as_ref().map(|(id, _)| *id);
    // 內層先篩選、排序、分頁（count(*) OVER () 是符合的總數）；外層只替這一頁找出符合的內文、推文與一張縮圖
    let rows = sqlx::query(
        r"SELECT x.*,
                 CASE WHEN x.body_hit AND NOT x.title_hit THEN x.body END AS body_text,
                 CASE WHEN $6 AND NOT x.title_hit AND NOT x.body_hit THEN
                   (SELECT json_build_object('tag', p.tag, 'user', p.user_id, 'content', p.content) FROM pub.pushes p
                     WHERE p.article_id = x.id AND (p.content ILIKE ALL($3::text[]))
                     ORDER BY p.ord LIMIT 1) END AS hit,
                 (SELECT '/api/th/' || encode(t.sha256, 'hex') || '.webp' FROM pub.image_thumbs t WHERE t.article_id = x.id LIMIT 1) AS own_thumb,
                 (SELECT coalesce(i.direct_url, i.url) FROM pub.images i WHERE i.article_id = x.id ORDER BY i.first_seen_at, i.url LIMIT 1) AS img_url,
                 (SELECT CASE WHEN lp.has_image THEN '/api/lp/' || lp.id || '.webp?v=' || coalesce(extract(epoch FROM lp.fetched_at)::bigint, 0)
                               ELSE lp.image_url END
                    FROM pub.link_previews lp WHERE $8 AND lp.article_id = x.id
                     AND (lp.has_image OR lp.image_url LIKE 'https://%')
                     AND coalesce(lp.site_name <> 'X' AND lp.site_name NOT LIKE 'X・%', true)
                   ORDER BY lp.has_image DESC, lp.id LIMIT 1) AS lp_thumb
            FROM (SELECT a.id, a.board, a.board_title, a.ptt_id, a.source_url, a.title, a.author, a.posted_ts, a.hot_at,
                         a.net_push, a.push_up, a.push_down, a.push_arrow, a.deleted_on_ptt, a.published,
                         coalesce((a.title ILIKE ALL($3::text[])), false) AS title_hit,
                         $7 AND coalesce((a.body ILIKE ALL($3::text[])) AND (regexp_replace(split_part(a.body, E'\n--\n', 1), '※ 引述《[^》]*》', '', 'g') ILIKE ALL($3::text[])), false) AS body_hit,
                         a.body, count(*) OVER () AS total
                    FROM pub.articles a
                   WHERE ($1::text IS NULL OR a.board = $1) AND ($2::timestamptz IS NULL OR a.posted_ts >= $2)
                     AND ((a.title ILIKE ALL($3::text[]))
                          OR ($7 AND (a.body ILIKE ALL($3::text[])) AND (regexp_replace(split_part(a.body, E'\n--\n', 1), '※ 引述《[^》]*》', '', 'g') ILIKE ALL($3::text[])))
                          OR ($6 AND (
                               ($1::text IS NULL AND NOT (cardinality($3::text[]) = 1 AND ($3::text[])[1] ~ '^%[A-Za-z0-9]%$') AND a.id IN (SELECT DISTINCT p.article_id FROM pub.pushes p WHERE p.content ILIKE ALL($3::text[])))
                               OR (($1::text IS NOT NULL OR (cardinality($3::text[]) = 1 AND ($3::text[])[1] ~ '^%[A-Za-z0-9]%$')) AND EXISTS (SELECT 1 FROM pub.pushes p WHERE p.article_id = a.id
                                              AND (p.content ILIKE ALL($3::text[]))))))
                          OR ($9::bigint IS NOT NULL AND EXISTS (SELECT 1 FROM pub.article_topic_list t
                                                                  WHERE t.article_id = a.id AND t.topic_id = $9 AND t.rank <= 1)))
                   ORDER BY a.posted_ts DESC, a.id DESC
                   LIMIT $4 OFFSET $5) x
           ORDER BY x.posted_ts DESC, x.id DESC",
    )
    .bind(board)
    .bind(public_cutoff(&s))
    .bind(&pats)
    .bind(SIZE)
    .bind((page - 1) * SIZE)
    .bind(with_pushes)
    .bind(with_body)
    .bind(s.bool("links.preview_enabled"))
    .bind(topic_id)
    .fetch_all(&mut *tx)
    .await.map_err(search_error)?;
    tx.commit().await?;
    let total: i64 = rows.first().map(|r| r.get("total")).unwrap_or(0);
    let pages = ((total + SIZE - 1) / SIZE).min(50);
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            let mut v = list_item(r, &mk);
            let title: String = r.get("title");
            v["excerpt"] = json!(r.get::<Option<String>, _>("body").and_then(|b| pintt_common::ptt_text::excerpt(Some(&title), &mk.body(&b), 140)));
            let cands: Vec<String> = [
                r.get::<Option<String>, _>("own_thumb"),
                r.get::<Option<String>, _>("img_url"),
                r.get::<Option<String>, _>("lp_thumb"),
            ]
            .into_iter()
            .flatten()
            .collect();
            v["thumb"] = json!(cands.first());
            v["preview_thumb"] = json!(r.get::<Option<String>, _>("lp_thumb"));
            v["thumb_fb"] = json!(cands.get(1));
            let body_snip = r.get::<Option<String>, _>("body_text").and_then(|b| pintt_common::search::snippet(&mk.body(&pintt_common::ptt_text::main_text(&b)), q.q.as_deref().unwrap_or(""), 80));
            if let Some(t) = body_snip {
                v["hit"] = json!({ "kind": "body", "content": t });
            } else if let Some(SqlJson(mut h)) = r.get::<Option<SqlJson<Value>>, _>("hit") {
                if let Some(u) = h["user"].as_str().map(|u| mk.id(u)) {
                    h["user"] = json!(u);
                }
                v["hit"] = h;
            }
            v
        })
        .collect();
    // 搜尋詞剛好是某個話題（或它的別名）：結果上方顯示話題
    let topic: Option<Value> = match topic_hit {
        Some((_, name)) => topic_list(&state).await?.into_iter().find(|(w, _)| *w == name).map(|(w, n)| json!({ "t": w, "n": n })),
        None => None,
    };
    Ok(Json(json!({ "items": items, "page": page, "has_more": page < pages, "pages": pages, "total": total, "topic": topic })))
}

fn valid_board(b: &str) -> bool {
    (1..=32).contains(&b.len()) && b.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

fn list_item(r: &sqlx::postgres::PgRow, mk: &Masker) -> Value {
    json!({
        "id": r.get::<i64, _>("id"),
        "board": r.get::<String, _>("board"),
        "board_title": r.get::<String, _>("board_title"),
        "ptt_id": r.get::<String, _>("ptt_id"),
        "source_url": r.get::<String, _>("source_url"),
        "title": r.get::<String, _>("title"),
        "author": mk.author(&r.get::<String, _>("author")),
        "posted_ts": r.get::<DateTime<Utc>, _>("posted_ts"),
        "hot_at": r.get::<Option<DateTime<Utc>>, _>("hot_at"),
        "net": r.get::<i32, _>("net_push"),
        "up": r.get::<i32, _>("push_up"),
        "down": r.get::<i32, _>("push_down"),
        "arrow": r.get::<i32, _>("push_arrow"),
        "deleted_on_ptt": r.get::<bool, _>("deleted_on_ptt"),
        "published": r.get::<bool, _>("published"),
    })
}

/// 列表的回應快取 30 秒：內容對所有人都一樣（公開資料），首頁與熱門看板被大量讀取時不用每次重查。
/// - 鍵是全部查詢參數
/// - 同一個鍵同時來好幾個要求時只查一次，其他的等那一次的結果（不然快取過期的瞬間會同時重查好幾次）
/// - 全域的鎖只在查表、存表時拿一下；複製整份 JSON 在鎖外做
/// - 最多留 HOME_CACHE_MAX 筆：滿了先清過期的，還是滿就丟掉最舊的一半
struct HomeEntry {
    at: std::time::Instant,
    value: Arc<Value>,
}
#[derive(Default)]
struct HomeCacheState {
    entries: std::collections::HashMap<String, HomeEntry>,
    /// 正在查的鍵 → 那個鍵的鎖（查完就移除）
    loading: std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>,
}
static HOME_CACHE: std::sync::LazyLock<std::sync::Mutex<HomeCacheState>> = std::sync::LazyLock::new(Default::default);
const HOME_TTL_SECS: u64 = 30;
const HOME_CACHE_MAX: usize = 2000;
/// 實際查了幾次（測試用）
static HOME_LOADS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn home_cached(key: &str) -> Option<Arc<Value>> {
    let g = HOME_CACHE.lock().unwrap();
    g.entries.get(key).filter(|e| e.at.elapsed().as_secs() < HOME_TTL_SECS).map(|e| e.value.clone())
}

fn home_store(key: &str, value: Arc<Value>) {
    let mut g = HOME_CACHE.lock().unwrap();
    if g.entries.len() >= HOME_CACHE_MAX {
        g.entries.retain(|_, e| e.at.elapsed().as_secs() < HOME_TTL_SECS);
        if g.entries.len() >= HOME_CACHE_MAX {
            let mut ages: Vec<std::time::Instant> = g.entries.values().map(|e| e.at).collect();
            ages.sort();
            let cut = ages[ages.len() / 2];
            g.entries.retain(|_, e| e.at > cut);
        }
    }
    g.entries.insert(key.to_string(), HomeEntry { at: std::time::Instant::now(), value });
}

/// 同一個鍵只讓一個要求去查，其他的等它查完再讀快取。`load` 失敗時不存，下一個等待者會自己再查一次。
async fn single_flight<F, Fut>(key: String, load: F) -> ApiResult<Arc<Value>>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ApiResult<Value>>,
{
    if let Some(v) = home_cached(&key) {
        return Ok(v);
    }
    // 離開時（正常結束、失敗、或等到一半這個要求被取消）把這個鍵的鎖從表裡移除——只要沒有別人還拿著它。
    // 放在取得鎖之前宣告：解構順序相反，會先放開鎖、再做這個清理
    let _cleanup = LoadingCleanup { key: key.clone(), lock: HOME_CACHE.lock().unwrap().loading.entry(key.clone()).or_default().clone() };
    let _guard = _cleanup.lock.lock().await;
    // 等的時候別人可能已經查好了
    if let Some(v) = home_cached(&key) {
        return Ok(v);
    }
    HOME_LOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    load().await.map(|v| {
        let v = Arc::new(v);
        home_store(&key, v.clone());
        v
    })
}

struct LoadingCleanup {
    key: String,
    lock: Arc<tokio::sync::Mutex<()>>,
}

impl Drop for LoadingCleanup {
    fn drop(&mut self) {
        // 表裡一份、自己一份：沒有其他要求在等這個鍵了
        let mut g = HOME_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if Arc::strong_count(&self.lock) <= 2 {
            g.loading.remove(&self.key);
        }
    }
}

fn home_key(q: &HomeQuery) -> String {
    format!(
        "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
        q.board, q.range, q.date, q.period, q.all, q.cat, q.topic, q.thread, q.sort, q.page
    )
}

async fn home(State(state): State<AppState>, Query(q): Query<HomeQuery>) -> ApiResult<Json<Value>> {
    let v = single_flight(home_key(&q), || async { home_load(&state, q).await.map(|j| j.0) }).await?;
    Ok(Json((*v).clone()))
}

/// 首頁預設畫面（即時熱門第一頁）的資料。參數和前台開首頁時送的一樣，所以是同一段程式、同一份快取：
/// 「上過首頁即時熱門」的紀錄（feeds::trend_loop）看到的，就是訪客看到的那一頁。
pub(crate) async fn home_default(state: &AppState) -> ApiResult<Arc<Value>> {
    let q = HomeQuery {
        board: None, range: Some("today".into()), date: None, period: None, all: None, cat: None, topic: None, thread: None,
        sort: Some("trend".into()), page: Some(1),
    };
    single_flight(home_key(&q), || async { home_load(state, q).await.map(|j| j.0) }).await
}

async fn home_load(state: &AppState, q: HomeQuery) -> ApiResult<Json<Value>> {
    let s = state.live.get();
    let board = q.board.as_deref().filter(|b| !b.is_empty());
    if board.is_some_and(|b| !valid_board(b)) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "bad_board"));
    }
    if let Some(b) = board {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pub.boards WHERE name = $1)")
            .bind(b)
            .fetch_one(&state.pool)
            .await?;
        if !exists {
            return Err(ApiError(StatusCode::NOT_FOUND, "not_found"));
        }
    }
    let (since, until) = if let Some(d) = q.period.as_deref().or(q.date.as_deref()) {
        let (from, to) = taipei_period(d).ok_or(ApiError(StatusCode::BAD_REQUEST, "bad_date"))?;
        (from, Some(to))
    } else {
        let since = match q.range.as_deref().unwrap_or("today") {
            "all" => DateTime::<Utc>::UNIX_EPOCH,
            // 往回推 24 小時（不是從今天 0 點算，凌晨時才不會幾乎是空的）；API 參數名稱沿用 today
            "today" => Utc::now() - Duration::days(1),
            "week" => Utc::now() - Duration::days(7),
            "month" => Utc::now() - Duration::days(30),
            _ => return Err(ApiError(StatusCode::BAD_REQUEST, "bad_range")),
        };
        (since, None)
    };
    let cutoff = public_cutoff(&s);
    let since = cutoff.map_or(since, |c| since.max(c));
    let mk = Masker::new(&s);
    // rel（話題頁）：這個話題是文章主角的排前面，其餘依時間新到舊
    let (newest, rel, oldest, trend) = match q.sort.as_deref().unwrap_or("hot") {
        "hot" => (false, false, false, false),
        "new" => (true, false, false, false),
        "rel" => (true, true, false, false),
        // 討論串：最早的在前（原文 → 回文）
        "old" => (false, false, true, false),
        // 即時熱門：最近一小時推文增加最多的在前（還沒爆的也列），沒有增加的依推文數
        "trend" => (false, false, false, true),
        _ => return Err(ApiError(StatusCode::BAD_REQUEST, "bad_sort")),
    };
    let size = s.int("site.page_size");
    let page = q.page.unwrap_or(1).clamp(1, 500);
    let hot_only = q.all != Some(1);
    // 分類：標題開頭是「[分類]」（LIKE 的萬用字元先跳脫）
    let esc = |t: &str| t.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
    let title_pat: Option<String> = match q.cat.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
        Some(c) if c.chars().count() <= 8 && !c.contains(']') => Some(format!("[{}]%", esc(c))),
        Some(_) => return Err(ApiError(StatusCode::BAD_REQUEST, "bad_cat")),
        None => None,
    };
    // Claude 話題：網址可以是任何別名或合併掉的舊名稱，不是正式名稱就請前端轉址；文章數未達門檻當作不存在
    let topic_id: Option<i64> = match q.topic.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        None => None,
        Some(t) if t.chars().count() > 80 => return Err(ApiError(StatusCode::NOT_FOUND, "not_found")),
        Some(t) => {
            let hit: Option<(i64, String)> = sqlx::query_as("SELECT id, name FROM pub.topic_alias WHERE alias = $1")
                .bind(pintt_common::topic_key::topic_key(t))
                .fetch_optional(&state.pool)
                .await?;
            let Some((id, name)) = hit else { return Err(ApiError(StatusCode::NOT_FOUND, "not_found")) };
            if !topic_list(&state).await?.iter().any(|(w, _)| *w == name) {
                return Err(ApiError(StatusCode::NOT_FOUND, "not_found"));
            }
            if name != t {
                return Ok(Json(json!({ "redirect_topic": name })));
            }
            Some(id)
        }
    };
    // 討論串：網址用串裡最早那篇的代碼；給的不是最早那篇就請前端轉址。只有一篇的不算討論串
    let mut thread_info: Option<Value> = None;
    let thread_key: Option<String> = match (q.thread.as_deref().filter(|t| !t.is_empty()), board) {
        (None, _) => None,
        (Some(t), Some(b)) if valid_ptt_id(t) => {
            let key: Option<String> = sqlx::query_scalar("SELECT thread_key FROM pub.articles WHERE board = $1 AND ptt_id = $2")
                .bind(b)
                .bind(t)
                .fetch_optional(&state.pool)
                .await?
                .flatten();
            let Some(key) = key else { return Err(ApiError(StatusCode::NOT_FOUND, "not_found")) };
            let root: Option<(String, String, i64)> = sqlx::query_as(
                "SELECT ptt_id, title, count(*) OVER () FROM pub.articles
                  WHERE board = $1 AND thread_key = $2 AND ($3::timestamptz IS NULL OR posted_ts >= $3) ORDER BY posted_ts, id LIMIT 1",
            )
            .bind(b)
            .bind(&key)
            .bind(cutoff)
            .fetch_optional(&state.pool)
            .await?;
            match root {
                Some((root, title, n)) if n >= 2 => {
                    if root != t {
                        return Ok(Json(json!({ "redirect_thread": root })));
                    }
                    thread_info = Some(json!({ "root": root, "title": thread_title(&title), "n": n }));
                }
                _ => return Err(ApiError(StatusCode::NOT_FOUND, "not_found")),
            }
            Some(key)
        }
        _ => return Err(ApiError(StatusCode::NOT_FOUND, "not_found")),
    };
    // 篩選條件依實際有的組出來（不用「參數是 NULL 就略過」的寫法：那樣資料庫沒辦法走索引，每次都掃過全部公開文章）
    let add_filters = |qb: &mut sqlx::QueryBuilder<sqlx::Postgres>| {
        qb.push(" WHERE a.posted_ts >= ").push_bind(since);
        if let Some(u) = until {
            qb.push(" AND a.posted_ts < ").push_bind(u);
        }
        if hot_only {
            qb.push(" AND a.hot");
        }
        if let Some(b) = board {
            qb.push(" AND a.board = ").push_bind(b.to_string());
        }
        if let Some(p) = &title_pat {
            qb.push(" AND a.title ILIKE ").push_bind(p.clone()).push(r" ESCAPE '\'");
        }
        if let Some(t) = topic_id {
            qb.push(" AND EXISTS (SELECT 1 FROM pub.article_topic_list x WHERE x.article_id = a.id AND x.topic_id = ").push_bind(t).push(")");
        }
        if let Some(k) = &thread_key {
            qb.push(" AND a.thread_key = ").push_bind(k.clone());
        }
    };
    // 即時熱門：最近一小時淨推文增加多少（一小時前沒有快照的，只有兩小時內的新文從 0 算起）
    const GAIN: &str = "a.net_push - coalesce(
        (SELECT h.net_push FROM pub.heat h WHERE h.article_id = a.id AND h.taken_at <= now() - interval '1 hour' ORDER BY h.taken_at DESC LIMIT 1),
        CASE WHEN a.posted_ts > now() - interval '2 hours' THEN 0 END)";
    let mut qb = sqlx::QueryBuilder::<sqlx::Postgres>::new(
        "SELECT a.id, a.board, a.board_title, a.ptt_id, a.source_url, a.title, a.author, a.posted_ts, a.hot_at,
                a.net_push, a.push_up, a.push_down, a.push_arrow, a.deleted_on_ptt, a.published, a.body, ",
    );
    // 話題頁：這個話題是不是文章主角（標註排序前兩名）
    match topic_id {
        Some(t) => {
            qb.push("EXISTS (SELECT 1 FROM pub.article_topic_list x WHERE x.article_id = a.id AND x.topic_id = ").push_bind(t).push(" AND x.rank <= 1) AS topic_main, ");
        }
        None => {
            qb.push("false AS topic_main, ");
        }
    }
    if trend {
        qb.push(GAIN).push(" AS gain");
    } else {
        qb.push("NULL::int AS gain");
    }
    qb.push(" FROM pub.articles a");
    add_filters(&mut qb);
    qb.push(" ORDER BY ");
    if oldest {
        qb.push("a.posted_ts ASC, ");
    }
    if trend {
        // 每天固定的例行文（LIVE 場中、盤中閒聊、直播單）推文一定增加得快：權重打四折，不讓它們長期佔住最上面
        let routine: Vec<i64> = routine_ids(&state).await?.iter().copied().collect();
        qb.push("greatest(").push(GAIN).push(", 0) * CASE WHEN a.id = ANY(").push_bind(routine).push(") THEN 0.4 ELSE 1 END DESC NULLS LAST, ");
    }
    if rel && topic_id.is_some() {
        qb.push("topic_main DESC, ");
    }
    if newest {
        qb.push("a.posted_ts DESC, ");
    }
    qb.push("a.net_push DESC, a.id DESC LIMIT ").push_bind(size + 1).push(" OFFSET ").push_bind((page - 1) * size);
    let rows = qb.build().fetch_all(&state.pool).await?;
    let has_more = rows.len() as i64 > size;
    // 總頁數（頁碼按鈕用）
    let mut qc = sqlx::QueryBuilder::<sqlx::Postgres>::new("SELECT count(*) FROM pub.articles a");
    add_filters(&mut qc);
    let total: i64 = qc.build_query_scalar().fetch_one(&state.pool).await?;
    let pages = ((total + size - 1) / size).clamp(1, 500);
    let board_title: Option<String> = match board {
        Some(b) => sqlx::query_scalar("SELECT title FROM pub.boards WHERE name = $1").bind(b).fetch_optional(&state.pool).await?,
        None => None,
    };
    // 看板的文章分類（標題開頭的 [分類]，至少 5 篇）：看板頁顯示分類連結
    let categories: Vec<Value> = match board {
        Some(b) => sqlx::query(
            // 有設公開期限時只算期限內的文章（分類頁也只列期限內的；不能靠過期文章湊到 5 篇）
            r"SELECT c, count(*) AS n FROM (SELECT substring(a.title from '^\[([^\]]{1,8})\]') AS c FROM pub.articles a
                                             WHERE a.board = $1 AND ($2::timestamptz IS NULL OR a.posted_ts >= $2)) x
               WHERE c IS NOT NULL AND btrim(c) <> '' GROUP BY c HAVING count(*) >= 5 ORDER BY count(*) DESC, c LIMIT 24",
        )
        .bind(b)
        .bind(cutoff)
        .fetch_all(&state.pool)
        .await?
        .iter()
        .map(|r| json!({ "c": r.get::<String, _>("c"), "n": r.get::<i64, _>("n") }))
        .collect(),
        None => vec![],
    };
    let shown = &rows[..rows.len().min(size as usize)];
    let mut items = card_items(state, &s, &mk, shown).await?;
    for (v, r) in items.iter_mut().zip(shown) {
        if topic_id.is_some() {
            v["topic_main"] = json!(r.get::<bool, _>("topic_main"));
        }
        if trend {
            v["gain"] = json!(r.get::<Option<i32>, _>("gain").unwrap_or(0).max(0));
        }
    }
    // 查不到收錄清單時回 null，讓正常公開頁面保留既有的收錄狀態。
    let indexable = match list_sitemap_key(&q) {
        Some((group, field, key)) if page == 1 && !items.is_empty() && s.bool("site.indexable") => {
            sitemap_snapshot(state, &s).await.map(|snapshot| sitemap_has_list(&snapshot, group, field, key, board))
        }
        _ => None,
    };
    let topic = match topic_id {
        Some(id) => {
            let mut info = topic_info(state, id).await?;
            info["indexable"] = json!(indexable);
            Some(info)
        }
        None => None,
    };
    // 首頁（沒有任何篩選）：本週熱門話題
    let front = board.is_none() && q.cat.is_none() && topic_id.is_none() && q.period.is_none() && q.date.is_none() && page == 1;
    let hot_topics: Vec<Value> = if front {
        trending(&state).await?.into_iter().take(16).map(|(w, n)| json!({ "t": w, "n": n })).collect()
    } else {
        vec![]
    };

    let ticker = ticker_items(&state, cutoff).await?;

    // 竄升最快（不含每天固定的例行文）
    let rising: Vec<Value> = rising_list(&state, cutoff).await?.into_iter().take(5).map(|(_, v)| v).collect();

    let boards = nav_boards(&state, &s, cutoff).await?;

    Ok(Json(json!({
        "site": site_info(&s), "boards": boards, "board_title": board_title, "categories": categories, "total": total, "items": items, "has_more": has_more, "page": page,
        "pages": pages, "ticker": ticker, "rising": rising, "topic": topic, "trending_topics": hot_topics, "thread": thread_info, "indexable": indexable,
    })))
}

// ---------- 文章頁 ----------

/// 列表卡片要的資料（圖、預覽縮圖、熱度曲線、推文預覽、內文開頭）：rows 是 pub.articles 的列
/// （要有 list_item 用的欄位和 body），回傳順序和 rows 一樣。首頁列表和爆文排行共用。
async fn card_items(state: &AppState, s: &Settings, mk: &Masker, rows: &[sqlx::postgres::PgRow]) -> ApiResult<Vec<Value>> {
    // 卡片上的圖、預覽縮圖、熱度曲線、前幾則推文：這一頁的文章一次查完（每種一個查詢）。
    // 原本寫成每篇文章各自的子查詢，每個子查詢都要重新確認文章是公開的，一頁 30 篇要 1～2 秒
    let ids: Vec<i64> = rows.iter().map(|r| r.get::<i64, _>("id")).collect();
    type ById<T> = std::collections::HashMap<i64, Vec<T>>;
    // (顯示的網址, 長寬比, 本站縮圖的雜湊)，依文章裡出現的順序。卡片只顯示前 8 張：每篇只取 8 張回來，另外帶總張數
    // （量過：推文最多的那種列表頁，20 篇文章有 964 張圖，用得到的只有 160 張）
    let mut cards: ById<(String, f64, Option<Vec<u8>>)> = ById::new();
    let mut image_total: std::collections::HashMap<i64, i64> = std::collections::HashMap::new();
    for c in sqlx::query(
        "SELECT article_id, shown_url, ratio, thumb_sha, total FROM (
            SELECT article_id, shown_url, ratio, thumb_sha, first_seen_at, url,
                   row_number() OVER (PARTITION BY article_id ORDER BY first_seen_at, url) AS rn,
                   count(*) OVER (PARTITION BY article_id) AS total
              FROM pub.image_cards WHERE article_id = ANY($1)) x
          WHERE rn <= 8 ORDER BY article_id, first_seen_at, url",
    )
    .bind(&ids)
    .fetch_all(&state.pool)
    .await?
    {
        let aid: i64 = c.get("article_id");
        image_total.insert(aid, c.get("total"));
        cards.entry(aid).or_default().push((c.get("shown_url"), c.get("ratio"), c.get("thumb_sha")));
    }
    let mut previews: ById<Value> = ById::new();
    if s.bool("links.preview_enabled") {
        for p in sqlx::query(
            r"SELECT * FROM (
                 SELECT DISTINCT ON (article_id, id) article_id, id, extract(epoch FROM fetched_at)::bigint AS v,
                        url, site_name, has_image, image_url
                   FROM pub.link_previews WHERE article_id = ANY($1)
                      AND (has_image OR image_url LIKE 'https://%')
                      AND coalesce(site_name <> 'X' AND site_name NOT LIKE 'X・%', true)
                   ORDER BY article_id, id
               ) p ORDER BY article_id, has_image DESC, id",
        )
        .bind(&ids)
        .fetch_all(&state.pool)
        .await?
        {
            let list = previews.entry(p.get("article_id")).or_default();
            if list.len() < 4 {
                let src = if p.get::<bool, _>("has_image") {
                    format!("/api/lp/{}.webp?v={}", p.get::<i64, _>("id"), p.get::<Option<i64>, _>("v").unwrap_or(0))
                } else {
                    let Some(src) = p.get::<Option<String>, _>("image_url") else { continue };
                    src
                };
                list.push(json!({
                    "src": src,
                    "href": p.get::<String, _>("url"), "site": p.get::<Option<String>, _>("site_name"),
                }));
            }
        }
    }
    let mut heat: ById<(DateTime<Utc>, i32)> = ById::new();
    for h in sqlx::query("SELECT article_id, taken_at, net_push FROM pub.heat WHERE article_id = ANY($1) ORDER BY article_id, taken_at")
        .bind(&ids)
        .fetch_all(&state.pool)
        .await?
    {
        heat.entry(h.get("article_id")).or_default().push((h.get("taken_at"), h.get("net_push")));
    }
    // 卡片上的推文預覽：每篇隨機挑 3 則，三則是不同帳號（同一個人只取一則），太長的截斷。
    // 以前固定顯示開頭幾則，每篇都是搶頭香的那幾句。只從前 PREVIEW_POOL 則裡挑，大文章不用整篇讀；
    // 列表有 30 秒快取，所以大約每半分鐘換一批。
    let mut tops: ById<Value> = ById::new();
    for p in sqlx::query(PUSH_PREVIEW_SQL).bind(&ids).bind(PREVIEW_POOL).bind(false).fetch_all(&state.pool).await? {
        tops.entry(p.get("article_id")).or_default().push(json!({
            "tag": p.get::<String, _>("tag"), "user_id": p.get::<Option<String>, _>("user_id").map(|u| mk.id(&u)),
            "content": p.get::<Option<String>, _>("content").map(|c| clip(&c, PREVIEW_CHARS)), "masked": false,
            "time_text": p.get::<String, _>("time_text"),
        }));
    }
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            let mut v = list_item(r, mk);
            let id: i64 = r.get("id");
            let title: String = r.get("title");
            v["excerpt"] = json!(r.get::<Option<String>, _>("body").and_then(|b| pintt_common::ptt_text::excerpt(Some(&title), &mk.body(&b), 140)));
            let imgs = cards.get(&id).map(Vec::as_slice).unwrap_or(&[]);
            v["image_count"] = json!(image_total.get(&id).copied().unwrap_or(0));
            let images: Vec<String> = imgs.iter().take(8).map(|c| c.0.clone()).collect();
            let pairs: Vec<String> = imgs.iter().filter_map(|c| c.2.as_ref().map(|h| format!("{} {}", c.0, hex::encode(h)))).collect();
            v["thumbs"] = json!(card_thumbs(&images, &pairs));
            v["images"] = json!(images);
            v["ratios"] = json!(imgs.iter().take(8).map(|c| c.1).collect::<Vec<f64>>());
            v["previews"] = json!(previews.get(&id).cloned().unwrap_or_default());
            // 熱度曲線：發文後 24 小時內
            let posted: DateTime<Utc> = r.get("posted_ts");
            v["heat"] = json!(heat
                .get(&id)
                .map(|h| h.iter().filter(|(t, _)| *t <= posted + Duration::hours(24)).map(|(t, n)| json!([t, n])).collect::<Vec<_>>())
                .unwrap_or_default());
            v["top"] = json!(tops.get(&id).cloned().unwrap_or_default());
            v
        })
        .collect();
    Ok(items)
}

/// 討論串顯示用的標題：去掉開頭的 Re:／Fw:
fn thread_title(t: &str) -> String {
    let mut s = t.trim_start();
    loop {
        let l = s.to_ascii_lowercase();
        let Some(p) = ["re:", "fw:", "re：", "fw：", "r:"].iter().find(|p| l.starts_with(**p)) else { break };
        s = s[p.len()..].trim_start();
    }
    s.to_string()
}

fn valid_ptt_id(id: &str) -> bool {
    let p: Vec<&str> = id.split('.').collect();
    p.len() == 4 && p[0] == "M" && p[2] == "A" && !p[1].is_empty() && p[1].len() <= 12
        && p[1].bytes().all(|c| c.is_ascii_digit()) && p[3].len() == 3 && p[3].bytes().all(|c| c.is_ascii_hexdigit())
}

#[derive(Deserialize)]
struct ArticleQuery {
    /// pintt-viewer 預先載入（讀者還沒打開）：不算一次瀏覽。讀者真的打開時 App 會再要一次（不帶 peek）
    peek: Option<String>,
}

async fn article(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect: axum::extract::ConnectInfo<SocketAddr>,
    Path((board, pid)): Path<(String, String)>,
    Query(aq): Query<ArticleQuery>,
) -> ApiResult<Json<Value>> {
    if !valid_board(&board) || !valid_ptt_id(&pid) {
        return Err(ApiError(StatusCode::NOT_FOUND, "not_found"));
    }
    let s = state.live.get();
    let Some(r) = sqlx::query(
        r"SELECT a.*, (SELECT count(*) FROM pub.images i WHERE i.article_id = a.id) AS image_count,
                  EXISTS (SELECT 1 FROM pub.indexable_articles i WHERE i.id = a.id) AS indexable
            FROM pub.articles a WHERE a.board = $1 AND a.ptt_id = $2",
    )
    .bind(&board)
    .bind(&pid)
    .fetch_optional(&state.pool)
    .await?
    else {
        return Err(ApiError(StatusCode::NOT_FOUND, "not_found"));
    };
    // 超過公開期間：告訴前台「已下架、會員可看」（410 讓搜尋引擎移除）
    let cutoff = public_cutoff(&s);
    if cutoff.is_some_and(|c| r.get::<DateTime<Utc>, _>("posted_ts") < c) {
        return Err(ApiError(StatusCode::GONE, "public_expired"));
    }
    let id: i64 = r.get("id");
    let mk = Masker::new(&s);
    let author_id = r.get::<String, _>("author").split_whitespace().next().unwrap_or("").to_string();
    let mut a = list_item(&r, &mk);
    // 簽名檔不在公開頁顯示
    let (body, replies) = match r.get::<Option<String>, _>("body") {
        Some(b) => {
            let (main, replies) = split_replies(&mk.body(&pintt_common::ptt_text::without_signature(&b)));
            (Some(main), replies)
        }
        None => (None, Vec::new()),
    };
    a["body"] = json!(body);
    a["replies"] = json!(replies.iter().map(|(after, text)| json!({ "after": after, "text": text })).collect::<Vec<_>>());
    a["last_fetched_at"] = json!(r.get::<Option<DateTime<Utc>>, _>("last_fetched_at"));

    let pushes: Vec<Value> = sqlx::query(
        "SELECT tag, user_id, content, time_text, masked FROM pub.pushes WHERE article_id = $1 ORDER BY ord LIMIT 5000",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|p| {
        let user = p.get::<Option<String>, _>("user_id");
        // 「原PO」在遮蔽前判斷（遮蔽後不同 ID 可能長得一樣）
        let op = user.as_deref().is_some_and(|u| u.eq_ignore_ascii_case(&author_id));
        // 同作者代號：點推文凸顯同一人的推文用。遮蔽後的 ID 可能撞在一起，所以另外給一個
        // 以伺服器密鑰＋文章編號雜湊的短代號（每篇不同、反推不回 ID）
        let uk = user.as_deref().filter(|_| !p.get::<bool, _>("masked")).map(|u| {
            let mut h = Sha256::new();
            h.update(state.ip_hash_key.as_slice());
            h.update(b"push-author\0");
            h.update(id.to_le_bytes());
            h.update(u.to_ascii_lowercase().as_bytes());
            h.finalize()[..6].iter().map(|b| format!("{b:02x}")).collect::<String>()
        });
        json!({ "tag": p.get::<String, _>("tag"), "user": user.map(|u| mk.id(&u)), "op": op, "uk": uk,
                     "content": p.get::<Option<String>, _>("content"), "time": p.get::<String, _>("time_text"),
                     "masked": p.get::<bool, _>("masked") })
    })
    .collect();
    // 文章裡常見網站連結的預覽卡片（Open Graph）
    let previews: Vec<Value> = if state.live.get().bool("links.preview_enabled") {
        sqlx::query(
            "SELECT DISTINCT ON (url) id, url, title, description, site_name, has_image, image_w, image_h, fetched_at, image_url
               FROM pub.link_previews WHERE article_id = $1 ORDER BY url LIMIT 50",
        )
        .bind(id)
        .fetch_all(&state.pool)
        .await?
        .iter()
        .map(|p| {
            let pid: i64 = p.get("id");
            let v = p.get::<Option<DateTime<Utc>>, _>("fetched_at").map(|t| t.timestamp()).unwrap_or(0);
            let external = p.get::<Option<String>, _>("image_url").filter(|url| url.starts_with("https://"));
            let hosted = p.get::<bool, _>("has_image");
            json!({
                "url": p.get::<String, _>("url"), "title": p.get::<Option<String>, _>("title"),
                "description": p.get::<Option<String>, _>("description"), "site": p.get::<Option<String>, _>("site_name"),
                // 有本站縮圖時優先使用；否則由讀者瀏覽器載入原圖。
                "ext": !hosted && external.is_some(),
                "img": hosted.then(|| format!("/api/lp/{pid}.webp?v={v}")).or(external),
                "w": p.get::<Option<i32>, _>("image_w"), "h": p.get::<Option<i32>, _>("image_h"),
            })
        })
        .collect()
    } else {
        Vec::new()
    };
    // 縮網址還原後的實際網址
    let shortlinks: Vec<Value> = if state.live.get().bool("links.shortlinks_enabled") {
        sqlx::query("SELECT DISTINCT url, final_url FROM pub.short_links WHERE article_id = $1 ORDER BY url LIMIT 200")
            .bind(id)
            .fetch_all(&state.pool)
            .await?
            .iter()
            .map(|r| json!({ "url": r.get::<String, _>("url"), "final": r.get::<String, _>("final_url") }))
            .collect()
    } else {
        Vec::new()
    };
    let image_rows = sqlx::query("SELECT url, direct_url FROM pub.images WHERE article_id = $1 ORDER BY first_seen_at, url LIMIT 200")
        .bind(id)
        .fetch_all(&state.pool)
        .await?;
    let mut images: Vec<String> = image_rows.iter().map(|r| r.get::<String, _>("url")).collect();
    // 白名單以外、網址是圖片／影片副檔名的連結：讀者的瀏覽器直接載入原檔（本站不備份）
    let mut videos: Vec<String> = Vec::new();
    for r in sqlx::query("SELECT url, kind FROM pub.article_media WHERE article_id = $1 LIMIT 200")
        .bind(id)
        .fetch_all(&state.pool)
        .await?
    {
        let url: String = r.get("url");
        if r.get::<String, _>("kind") == "video" {
            videos.push(url);
        } else if !images.contains(&url) {
            images.push(url);
        }
    }
    // 有梗圖頁的圖：網址後面加「梗圖」標籤。查不到不影響文章
    let meme_links = memes::links(&state, id).await.unwrap_or_default();
    // ibb.co 分享頁 → 真正的圖片網址（網站用它顯示原圖）
    let image_direct: serde_json::Map<String, Value> = image_rows
        .iter()
        .filter_map(|r| r.get::<Option<String>, _>("direct_url").map(|d| (r.get::<String, _>("url"), Value::String(d))))
        .collect();
    let heat: Vec<Value> = sqlx::query("SELECT taken_at, net_push FROM pub.heat WHERE article_id = $1 ORDER BY taken_at")
        .bind(id)
        .fetch_all(&state.pool)
        .await?
        .iter()
        .map(|h| json!([h.get::<DateTime<Utc>, _>("taken_at"), h.get::<i32, _>("net_push")]))
        .collect();
    let snapshots = heat.len();
    let related: Vec<Value> = sqlx::query(
        r"SELECT board, board_title, ptt_id, title, net_push, push_up, push_down, push_arrow, hot FROM pub.articles
           WHERE board = $1 AND id <> $2 AND posted_ts > now() - interval '2 days'
           ORDER BY net_push DESC LIMIT 5",
    )
    .bind(&board)
    .bind(id)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|x| json!({ "board": x.get::<String, _>("board"), "ptt_id": x.get::<String, _>("ptt_id"),
                     "title": x.get::<String, _>("title"), "net": x.get::<i32, _>("net_push"),
                     "up": x.get::<i32, _>("push_up"), "down": x.get::<i32, _>("push_down"), "arrow": x.get::<i32, _>("push_arrow"),
                     "hot": x.get::<bool, _>("hot") }))
    .collect();
    // PTT 頭條：不分看板、近 24 小時淨推文最多的 4 篇（不含這篇與上面「近期熱門」已列的同板文章）。
    // 每天固定的例行文（盤後閒聊、直播單、LIVE 場中）不算頭條；同一個看板最多 2 篇
    let routine = routine_ids(&state).await?;
    let mut per_board: std::collections::HashMap<String, u8> = std::collections::HashMap::new();
    let headlines: Vec<Value> = sqlx::query(
        r"SELECT id, board, board_title, ptt_id, title, net_push, push_up, push_down, push_arrow, hot FROM pub.articles
           WHERE id <> $1 AND board <> $2 AND posted_ts > now() - interval '24 hours'
           ORDER BY net_push DESC LIMIT 40",
    )
    .bind(id)
    .bind(&board)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .filter(|x| !routine.contains(&x.get::<i64, _>("id")))
    .filter(|x| {
        let n = per_board.entry(x.get::<String, _>("board")).or_insert(0);
        *n += 1;
        *n <= 2
    })
    .take(4)
    .map(|x| json!({ "board": x.get::<String, _>("board"), "board_title": x.get::<String, _>("board_title"),
                     "ptt_id": x.get::<String, _>("ptt_id"), "title": x.get::<String, _>("title"),
                     "net": x.get::<i32, _>("net_push"), "hot": x.get::<bool, _>("hot"),
                     "up": x.get::<i32, _>("push_up"), "down": x.get::<i32, _>("push_down"), "arrow": x.get::<i32, _>("push_arrow") }))
    .collect();
    // 爬升最快：現在推文增加最快的文章（不含這篇）
    let rising: Vec<Value> = rising_list(&state, cutoff).await?.into_iter().filter(|(rid, _)| *rid != id).take(5).map(|(_, v)| v).collect();

    // 相關話題：這篇標註到的已啟用話題（文章數達門檻的才連結，最多 8 個）
    let all_topics = topic_list(&state).await.unwrap_or_default();
    let names: Vec<String> = sqlx::query_scalar("SELECT name FROM pub.article_topic_list WHERE article_id = $1 ORDER BY rank, name")
        .bind(id)
        .fetch_all(&state.pool)
        .await?;
    let art_topics: Vec<Value> = names
        .iter()
        .filter_map(|n| all_topics.iter().find(|(w, _)| w == n))
        .take(8)
        .map(|(w, n)| json!({ "t": w, "n": n }))
        .collect();

    // 討論串：同看板、同標題的原文與回文（最多列 30 篇；只有這一篇就不列）
    let brief = |x: &sqlx::postgres::PgRow| {
        json!({ "board": x.get::<String, _>("board"), "ptt_id": x.get::<String, _>("ptt_id"), "title": x.get::<String, _>("title"),
                "net": x.get::<i32, _>("net_push"), "hot": x.get::<bool, _>("hot"), "posted_ts": x.get::<DateTime<Utc>, _>("posted_ts") })
    };
    // 側欄「同話題」：多帶看板名稱、推、噓、箭頭
    let brief_counts = |x: &sqlx::postgres::PgRow| {
        let mut v = brief(x);
        v["board_title"] = json!(x.get::<String, _>("board_title"));
        for (k, col) in [("up", "push_up"), ("down", "push_down"), ("arrow", "push_arrow")] {
            v[k] = json!(x.get::<i32, _>(col));
        }
        v
    };
    let thread_key: Option<String> = r.get("thread_key");
    let thread: Value = match &thread_key {
        Some(k) => {
            let rows = sqlx::query(
                "SELECT board, ptt_id, title, net_push, hot, posted_ts, count(*) OVER () AS n FROM pub.articles
                  WHERE board = $1 AND thread_key = $2 AND ($3::timestamptz IS NULL OR posted_ts >= $3) ORDER BY posted_ts, id LIMIT 30",
            )
            .bind(&board)
            .bind(k)
            .bind(cutoff)
            .fetch_all(&state.pool)
            .await?;
            match rows.first() {
                Some(first) if rows.len() >= 2 => json!({
                    "root": first.get::<String, _>("ptt_id"), "n": first.get::<i64, _>("n"),
                    "items": rows.iter().map(&brief).collect::<Vec<_>>(),
                }),
                _ => Value::Null,
            }
        }
        None => Value::Null,
    };
    // 同看板的上一篇、下一篇（依發文時間）
    let posted: DateTime<Utc> = r.get("posted_ts");
    let prev = sqlx::query(
        "SELECT board, ptt_id, title, net_push, hot, posted_ts FROM pub.articles WHERE board = $1 AND posted_ts < $2 ORDER BY posted_ts DESC LIMIT 1",
    )
    .bind(&board)
    .bind(posted)
    .fetch_optional(&state.pool)
    .await?
    .as_ref()
    .map(&brief);
    let next = sqlx::query(
        "SELECT board, ptt_id, title, net_push, hot, posted_ts FROM pub.articles WHERE board = $1 AND posted_ts > $2 ORDER BY posted_ts ASC LIMIT 1",
    )
    .bind(&board)
    .bind(posted)
    .fetch_optional(&state.pool)
    .await?
    .as_ref()
    .map(&brief);
    // 同話題的其他文章：這篇的第一個話題（主角），最新 6 篇
    let same_topic: Value = match art_topics.first().and_then(|t| t["t"].as_str()) {
        Some(name) => {
            let rows = sqlx::query(
                "SELECT a.board, a.board_title, a.ptt_id, a.title, a.net_push, a.push_up, a.push_down, a.push_arrow, a.hot, a.posted_ts FROM pub.article_topic_list x
                   JOIN pub.articles a ON a.id = x.article_id
                  WHERE x.name = $1 AND x.rank <= 1 AND a.id <> $2 ORDER BY a.posted_ts DESC LIMIT 6",
            )
            .bind(name)
            .bind(id)
            .fetch_all(&state.pool)
            .await?;
            if rows.is_empty() { Value::Null } else { json!({ "t": name, "items": rows.iter().map(&brief_counts).collect::<Vec<_>>() }) }
        }
        None => Value::Null,
    };
    // 推文重點（Claude 整理；沒有就不顯示）
    let digest: Option<Value> = sqlx::query_scalar("SELECT digest FROM pub.push_digests WHERE article_id = $1")
        .bind(id)
        .fetch_optional(&state.pool)
        .await?;

    // 瀏覽紀錄：失敗不影響顯示。預先載入（peek）不記
    if aq.peek.as_deref() != Some("1") {
        let ip = client_ip(&state, &headers, Some(connect.0.ip()));
        let ua: Option<String> = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).map(|s| s.chars().take(300).collect());
        let (hash, enc) = match ip {
            Some(ip) => {
                let mut h = Sha256::new();
                h.update(state.ip_hash_key.as_slice());
                h.update(ip.to_string().as_bytes());
                (Some(h.finalize().to_vec()), state.ip_cipher.seal(ip.to_string().as_bytes()).ok())
            }
            None => (None, None),
        };
        if let Err(e) = sqlx::query("INSERT INTO ops.pageviews (article_id, ip_hash, ip_enc, user_agent) VALUES ($1, $2, $3, $4)")
            .bind(id)
            .bind(hash)
            .bind(enc)
            .bind(ua)
            .execute(&state.pool)
            .await
        {
            warn!(error = %e, "寫入瀏覽紀錄失敗");
        }
    }

    Ok(Json(json!({
        "site": site_info(&s), "article": a, "indexable": r.get::<bool, _>("indexable"), "pushes": pushes, "images": images, "videos": videos, "image_direct": image_direct, "memes": meme_links, "heat": heat, "previews": previews, "shortlinks": shortlinks,
        "snapshots": snapshots, "related": related, "headlines": headlines, "topics": art_topics,
        "thread": thread, "prev": prev, "next": next, "same_topic": same_topic, "digest": digest, "rising": rising,
        "boards": nav_boards(&state, &s, cutoff).await?, "ticker": ticker_items(&state, cutoff).await?,
    })))
}

#[derive(Deserialize)]
struct NavBody {
    /// 頁面路徑（不含網域）
    p: String,
    /// 進站時的來源網址（document.referrer）
    r: Option<String>,
    /// 是不是進站的第一頁（站內換頁為 false）
    #[serde(default)]
    f: bool,
}

/// 頁面統計：當天（台灣時間）各類計數加一。不記 IP、不用 Cookie；失敗也回 204
async fn nav(State(state): State<AppState>, headers: HeaderMap, Json(b): Json<NavBody>) -> StatusCode {
    let ua = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("");
    let path: String = b.p.chars().take(300).collect();
    let r: Option<String> = b.r.map(|r| r.chars().take(500).collect());
    let keys = counts::keys(&path, r.as_deref(), b.f, ua);
    let (kinds, ks): (Vec<&str>, Vec<String>) = keys.into_iter().unzip();
    if let Err(e) = sqlx::query(
        r"INSERT INTO ops.page_counts (day, kind, key, n)
          SELECT (now() AT TIME ZONE 'Asia/Taipei')::date, k, v, 1 FROM unnest($1::text[], $2::text[]) AS x(k, v)
          ON CONFLICT (day, kind, key) DO UPDATE SET n = ops.page_counts.n + 1",
    )
    .bind(&kinds)
    .bind(&ks)
    .execute(&state.pool)
    .await
    {
        warn!(error = %e, "寫入頁面統計失敗");
    }
    StatusCode::NO_CONTENT
}

/// 快取只在公開期限相同時沿用。產生失敗時保留舊資料，短暫抑制重試。
#[derive(Default)]
struct SitemapCache {
    snapshot: Option<(i64, std::time::Instant, Arc<Value>)>,
    retry_after: Option<(i64, std::time::Instant)>,
}

impl SitemapCache {
    fn read(&self, public_days: i64, now: std::time::Instant) -> (Option<Arc<Value>>, bool) {
        let snapshot = self.snapshot.as_ref().filter(|(days, _, _)| *days == public_days);
        let fresh = snapshot.is_some_and(|(_, until, _)| *until > now);
        let cooling = self.retry_after.is_some_and(|(days, until)| days == public_days && until > now);
        (snapshot.map(|(_, _, value)| value.clone()), fresh || cooling)
    }

    fn finish(&mut self, public_days: i64, now: std::time::Instant, snapshot: Option<Arc<Value>>) -> Option<Arc<Value>> {
        if let Some(snapshot) = snapshot {
            self.snapshot = Some((public_days, now + std::time::Duration::from_secs(600), snapshot));
            self.retry_after = None;
        } else {
            self.retry_after = Some((public_days, now + std::time::Duration::from_secs(30)));
        }
        self.read(public_days, now).0
    }
}

static SITEMAP_CACHE: std::sync::LazyLock<std::sync::Mutex<SitemapCache>> =
    std::sync::LazyLock::new(Default::default);
static SITEMAP_REFRESH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn list_sitemap_key(q: &HomeQuery) -> Option<(&'static str, &'static str, &str)> {
    if let Some(period) = q.period.as_deref().or(q.date.as_deref()) {
        return Some(if period.len() == 10 { ("days", "date", period) } else { ("periods", "p", period) });
    }
    if let Some(cat) = q.cat.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return Some(("cats", "c", cat));
    }
    if let Some(root) = q.thread.as_deref().filter(|s| !s.is_empty()) {
        return Some(("threads", "root", root));
    }
    q.topic.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|topic| ("topics", "", topic))
}

fn sitemap_has_list(snapshot: &Value, group: &str, field: &str, key: &str, board: Option<&str>) -> bool {
    snapshot[group].as_array().is_some_and(|rows| {
        rows.iter().any(|row| {
            if group == "topics" {
                row.as_str() == Some(key)
            } else {
                row["board"].as_str() == board && row[field].as_str() == Some(key)
            }
        })
    })
}

async fn sitemap(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let s = state.live.get();
    if !s.bool("site.indexable") {
        return Ok(Json(json!({ "indexable": false, "articles": [], "boards": [] })));
    }
    let snapshot = sitemap_snapshot(&state, &s).await.ok_or(ApiError(StatusCode::SERVICE_UNAVAILABLE, "sitemap_unavailable"))?;
    Ok(Json((*snapshot).clone()))
}

async fn sitemap_snapshot(state: &AppState, s: &Settings) -> Option<Arc<Value>> {
    let public_days = s.int("site.public_days");
    let read = || SITEMAP_CACHE.lock().unwrap().read(public_days, std::time::Instant::now());
    let (snapshot, current) = read();
    if current {
        return snapshot;
    }
    start_sitemap_refresh(state, s);
    if snapshot.is_some() {
        return snapshot;
    }

    // 剛啟動最多等 4 秒。重算在背景繼續，請求離開也不會取消。
    let _finished = tokio::time::timeout(std::time::Duration::from_secs(4), SITEMAP_REFRESH.lock()).await;
    read().0
}

fn start_sitemap_refresh(state: &AppState, s: &Settings) {
    if !s.bool("site.indexable") {
        return;
    }
    let public_days = s.int("site.public_days");
    if SITEMAP_CACHE.lock().unwrap().read(public_days, std::time::Instant::now()).1 {
        return;
    }
    if let Ok(refresh) = SITEMAP_REFRESH.try_lock() {
        let state = state.clone();
        let cutoff = public_cutoff(s);
        tokio::spawn(async move {
            let _refresh = refresh;
            refresh_sitemap(&state, public_days, cutoff).await;
        });
    }
}

async fn sitemap_refresh_loop(state: AppState) {
    loop {
        start_sitemap_refresh(&state, &state.live.get());
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    }
}

async fn refresh_sitemap(state: &AppState, public_days: i64, cutoff: Option<DateTime<Utc>>) {
    let loaded = tokio::time::timeout(std::time::Duration::from_secs(30), build_sitemap(state, cutoff)).await;
    let snapshot = match loaded {
        Ok(Ok(value)) => Some(value),
        Ok(Err(error)) => {
            warn!(status = %error.0, reason = error.1, "無法更新 sitemap");
            None
        }
        Err(_) => {
            warn!("更新 sitemap 逾時");
            None
        }
    };
    let ok = snapshot.is_some();
    SITEMAP_CACHE.lock().unwrap().finish(public_days, std::time::Instant::now(), snapshot);
    let report = sqlx::query("SELECT ops.report_sitemap_refresh($1)").bind(ok).execute(&state.pool);
    match tokio::time::timeout(std::time::Duration::from_secs(2), report).await {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => warn!(%error, "無法登記 sitemap 更新結果"),
        Err(_) => warn!("登記 sitemap 更新結果逾時"),
    }
}

async fn build_sitemap(state: &AppState, cutoff: Option<DateTime<Utc>>) -> ApiResult<Arc<Value>> {
    let articles: Vec<Value> = sqlx::query(
        // lastmod 也算進「鄉民怎麼說」加上去的時間：那是頁面內容真的變了。
        // 2026-12-24 的 Search Console 匯出：539 篇「已檢索－尚未建立索引」的文章都是加摘要之前抓的，
        // 而 sitemap 上的日期還停在當時，Google 看不出頁面改過、不回來重抓。
        "SELECT a.board, a.ptt_id, greatest(coalesce(a.last_fetched_at, a.posted_ts), d.created_at) AS t
           FROM pub.indexable_articles a LEFT JOIN pub.push_digests d ON d.article_id = a.id
          WHERE ($1::timestamptz IS NULL OR a.posted_ts >= $1) ORDER BY a.posted_ts DESC LIMIT 200000",
    )
    .bind(cutoff)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| json!({ "board": r.get::<String, _>("board"), "ptt_id": r.get::<String, _>("ptt_id"), "lastmod": r.get::<DateTime<Utc>, _>("t") }))
    .collect();
    let boards: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT board FROM pub.indexable_articles WHERE ($1::timestamptz IS NULL OR posted_ts >= $1) ORDER BY board",
    )
    .bind(cutoff)
    .fetch_all(&state.pool)
    .await?;
    // 看板首頁預設列近 24 小時的即時熱門，含還在觀察的公開文章。
    // 和首頁相同的時間範圍，避免列出會導向 /all 的空入口。
    let trend_since = Utc::now() - Duration::days(1);
    let trend_boards: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT board FROM pub.articles WHERE posted_ts >= $1 ORDER BY board",
    )
    .bind(cutoff.map_or(trend_since, |c| trend_since.max(c)))
    .fetch_all(&state.pool)
    .await?;
    // 單日爆文頁：全站每天一頁、看板每天一頁（那天至少 3 篇爆文才列，避免內容太少的頁面）
    let days: Vec<Value> = sqlx::query(
        r"SELECT board, d::text AS d, n FROM (
            SELECT y.board, y.d, count(*) AS n
              FROM (SELECT a.board, (a.posted_ts AT TIME ZONE 'Asia/Taipei')::date AS d FROM pub.indexable_articles a
                     WHERE a.hot AND ($1::timestamptz IS NULL OR a.posted_ts >= $1)) y
             GROUP BY GROUPING SETS ((y.board, y.d), (y.d))) x
          WHERE n >= 3 OR board IS NULL ORDER BY d DESC, board NULLS FIRST LIMIT 20000",
    )
    .bind(cutoff)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| json!({ "board": r.get::<Option<String>, _>("board"), "date": r.get::<String, _>("d") }))
    .collect();
    // 年／月熱門文章頁（全部公開文章，不只爆文）：全站每個有文章的年、月；看板那個月（年）至少 5 篇才列
    let periods: Vec<Value> = sqlx::query(
        r"SELECT board, p, n FROM (
            SELECT y.board, y.p, count(*) AS n
              FROM (SELECT a.board, to_char(a.posted_ts AT TIME ZONE 'Asia/Taipei', 'YYYY-MM') AS p FROM pub.indexable_articles a
                     WHERE ($1::timestamptz IS NULL OR a.posted_ts >= $1)
                    UNION ALL
                    SELECT a.board, to_char(a.posted_ts AT TIME ZONE 'Asia/Taipei', 'YYYY') FROM pub.indexable_articles a
                     WHERE ($1::timestamptz IS NULL OR a.posted_ts >= $1)) y
             GROUP BY GROUPING SETS ((y.board, y.p), (y.p))) x
          WHERE n >= 5 OR board IS NULL ORDER BY p DESC, board NULLS FIRST LIMIT 20000",
    )
    .bind(cutoff)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| json!({ "board": r.get::<Option<String>, _>("board"), "p": r.get::<String, _>("p") }))
    .collect();
    // 看板分類頁（至少 5 篇）
    let cats: Vec<Value> = sqlx::query(
        r"SELECT board, c FROM (SELECT a.board, substring(a.title from '^\[([^\]]{1,8})\]') AS c FROM pub.indexable_articles a
                                 WHERE ($1::timestamptz IS NULL OR a.posted_ts >= $1)) x
           WHERE c IS NOT NULL AND btrim(c) <> '' GROUP BY board, c HAVING count(*) >= 5 ORDER BY board, c",
    )
    .bind(cutoff)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| json!({ "board": r.get::<String, _>("board"), "c": r.get::<String, _>("c") }))
    .collect();
    let stable_topics: std::collections::HashSet<String> = sqlx::query_scalar::<_, String>(
        r"SELECT t.name FROM pub.article_topic_list t JOIN pub.indexable_articles a ON a.id = t.article_id
           WHERE ($1::timestamptz IS NULL OR a.posted_ts >= $1)
           GROUP BY t.topic_id, t.name HAVING count(*) >= $2",
    )
    .bind(cutoff)
    .bind(TOPIC_INDEX_MIN as i64)
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .collect();
    let topic_words: Vec<String> = topic_list(&state).await?.into_iter()
        .filter_map(|(w, _)| stable_topics.contains(&w).then_some(w)).collect();
    // 討論串會用最早的公開文章當網址。只有該文章本身可收錄、且至少三篇符合時才列。
    let threads: Vec<Value> = sqlx::query(
        r"SELECT a.board, (array_agg(a.ptt_id ORDER BY a.posted_ts, a.id))[1] AS root
            FROM pub.articles a LEFT JOIN pub.indexable_articles i ON i.id = a.id
           WHERE a.thread_key IS NOT NULL AND ($1::timestamptz IS NULL OR a.posted_ts >= $1)
           GROUP BY a.board, a.thread_key HAVING count(i.id) >= 3
              AND (array_agg(i.id ORDER BY a.posted_ts, a.id))[1] IS NOT NULL
           ORDER BY max(a.posted_ts) DESC LIMIT 20000",
    )
    .bind(cutoff)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| json!({ "board": r.get::<String, _>("board"), "root": r.get::<String, _>("root") }))
    .collect();
    let v = Arc::new(json!({ "indexable": true, "articles": articles, "boards": boards, "trend_boards": trend_boards,
        "days": days, "periods": periods, "cats": cats, "topics": topic_words, "threads": threads,
        "memes": state.live.get().bool("memes.enabled"), "links": state.live.get().bool("links.preview_enabled"), "board_stats": ranks::indexable_boards(state).await?, "meme_pages": memes::indexable(state).await?, "link_pages": links::indexable(state).await? }));
    Ok(v)
}

/// 沒有自己資料的頁面（關於、會員、申請…）用：網站資訊與看板導覽列，讓全站的看板列一致
#[derive(Deserialize)]
struct SiteQuery {
    /// 1：連跑馬燈一起回傳（搜尋頁等沒有自己資料、但要顯示跑馬燈的頁面）
    ticker: Option<u8>,
}

async fn site(State(state): State<AppState>, Query(q): Query<SiteQuery>) -> ApiResult<Json<Value>> {
    let s = state.live.get();
    let cutoff = public_cutoff(&s);
    let boards = nav_boards(&state, &s, cutoff).await?;
    let mut v = json!({ "site": site_info(&s), "boards": boards });
    if q.ticker == Some(1) {
        v["ticker"] = json!(ticker_items(&state, cutoff).await?);
    }
    Ok(Json(v))
}

/// 卡片圖片對應的本站縮圖網址（和 images 同順序；沒有縮圖的是 null）
fn card_thumbs(images: &[String], pairs: &[String]) -> Vec<Option<String>> {
    let map: std::collections::HashMap<&str, &str> = pairs.iter().filter_map(|p| p.rsplit_once(' ')).collect();
    images.iter().map(|u| map.get(u.as_str()).map(|h| format!("/api/th/{h}.webp"))).collect()
}

static THUMB_DIR: std::sync::LazyLock<std::path::PathBuf> =
    std::sync::LazyLock::new(|| std::env::var("THUMB_DIR").unwrap_or_else(|_| "/data/thumbs".into()).into());

/// 首頁卡片的縮圖（imager 從備份的圖做的 WebP）。只給 pub.image_thumbs 查得到的：文章下架或被遮蔽就 404。
/// 內容由雜湊決定、不會變，但下架後要能停止提供，所以只快取一天。
async fn card_thumb(State(state): State<AppState>, Path(name): Path<String>) -> Response {
    let Some(h) = name.strip_suffix(".webp").filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(sha) = hex::decode(h) else { return StatusCode::NOT_FOUND.into_response() };
    // pub.thumb_ok：從縮圖往回找公開文章（pub.image_thumbs 要掃過全部公開文章，慢）
    let ok: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pub.thumb_ok WHERE sha256 = $1)")
        .bind(&sha)
        .fetch_one(&state.pool)
        .await
        .unwrap_or(false);
    if !ok {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = THUMB_DIR.join(&h[0..2]).join(format!("{h}.webp"));
    match tokio::fs::read(&path).await {
        Ok(b) => {
            let mut res = b.into_response();
            let hd = res.headers_mut();
            hd.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/webp"));
            hd.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=604800"));
            hd.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
            res
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

/// 連結預覽的縮圖（WebP，只給公開文章引用的）。網址帶版本參數，可以長時間快取。
/// 網站產生的網址以 .webp 結尾（/api/lp/123.webp?v=…）：CDN 只快取看得出是圖片的網址；這裡由前端去掉副檔名再轉過來。
async fn preview_image(State(state): State<AppState>, Path(id): Path<i64>) -> Response {
    let img: Option<Vec<u8>> = sqlx::query_scalar("SELECT image FROM pub.link_preview_images WHERE id = $1")
        .bind(id)
        .fetch_optional(&state.pool)
        .await
        .ok()
        .flatten();
    match img {
        Some(b) => {
            let mut res = b.into_response();
            let h = res.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/webp"));
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=604800"));
            h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
            res
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let pw_file = env("DB_PASSWORD_FILE", None)?;
    let pw = std::fs::read_to_string(&pw_file).with_context(|| format!("無法讀取 {pw_file}"))?;
    let opts = PgConnectOptions::new()
        .host(&env("DB_HOST", Some("db"))?)
        .database(&env("DB_NAME", Some("pintt"))?)
        .username(&env("DB_USER", Some("pintt_public"))?)
        .password(pw.trim())
        .application_name("pintt-public-api");
    let pool = PgPoolOptions::new().max_connections(8).connect_with(opts).await?;
    let key_file = env("IP_KEY_FILE", None)?;
    let key_hex = std::fs::read_to_string(&key_file).with_context(|| format!("無法讀取 {key_file}"))?;
    // 雜湊用的金鑰由 IP 加密金鑰衍生（不同用途不共用同一把）
    let hash_key = Sha256::digest(format!("pintt-pageview-ip-hash:{}", key_hex.trim()).as_bytes()).to_vec();
    let state = AppState {
        live: Live::start(pool.clone()).await?,
        pool,
        limiter: Arc::new(limiter::Limiter::default()),
        ip_cipher: Arc::new(Cipher::from_file(&key_file)?),
        ip_hash_key: Arc::new(hash_key),
        trust_proxy: env("TRUST_PROXY", Some("false"))? == "true",
    };
    tokio::spawn(sitemap_refresh_loop(state.clone()));
    // 記下上過首頁即時熱門的文章（頻道推播、全站 RSS 用）
    tokio::spawn(feeds::trend_loop(state.clone()));
    let app = Router::new()
        .route("/api/site", get(site))
        .route("/api/sitemap", get(sitemap))
        .route("/api/home", get(home))
        .route("/api/topics", get(topics_api))
        .route("/api/indexnow-key", get(indexnow_key))
        .route("/api/search", get(search))
        .route("/api/a/{board}/{pid}", get(article))
        .route("/api/lp/{id}", get(preview_image))
        .route("/api/th/{name}", get(card_thumb))
        .route("/api/nav", post(nav))
        .route("/api/links", get(links::list))
        .route("/api/link/{id}", get(links::page))
        .route("/api/bookmarks", post(bookmarks::resolve))
        .route("/api/fastest", get(ranks::fastest))
        .route("/api/board-stats/{board}", get(ranks::board_stats))
        .route("/api/card/{board}/{pid}", get(feeds::card))
        .route("/api/feed", get(feeds::feed))
        .route("/api/memes", get(memes::list))
        .route("/api/meme/{id}", get(memes::page))
        .route("/api/memes/{id}/report", post(memes::report))
        .route("/healthz", get(|| async { Json(json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") })) }))
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state);
    let addr: SocketAddr = env("LISTEN", Some("0.0.0.0:8082"))?.parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    info!(%addr, version = env!("CARGO_PKG_VERSION"), commit = option_env!("GIT_COMMIT").unwrap_or("dev"), "pintt-public-api 啟動");
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async move {
            let _ = term.recv().await;
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {

    #[test]
    fn sitemap_refresh_failure_keeps_previous_scope_and_backs_off() {
        use super::{sitemap_has_list, SitemapCache};
        use serde_json::json;
        use std::{sync::Arc, time::{Duration, Instant}};

        let mut cache = SitemapCache::default();
        let start = Instant::now();
        assert!(cache.finish(30, start, None).is_none());
        assert_eq!(cache.read(30, start + Duration::from_secs(1)), (None, true));
        assert_eq!(cache.read(30, start + Duration::from_secs(31)), (None, false));

        let snapshot = Arc::new(json!({ "cats": [{ "board": "Test", "c": "新聞" }] }));
        cache.finish(30, start, Some(snapshot.clone()));
        let expired = start + Duration::from_secs(601);
        assert_eq!(cache.read(30, expired), (Some(snapshot.clone()), false));
        let kept = cache.finish(30, expired, None).unwrap();
        assert!(Arc::ptr_eq(&kept, &snapshot));
        assert!(sitemap_has_list(&kept, "cats", "c", "新聞", Some("Test")));
        assert!(!sitemap_has_list(&kept, "cats", "c", "問卦", Some("Test")));
        assert!(cache.read(30, expired + Duration::from_secs(1)).1);
        assert_eq!(cache.read(0, expired), (None, false));
    }

    #[tokio::test]
    async fn search_timeout_has_a_distinct_response() -> anyhow::Result<()> {
        let Ok(url) = std::env::var("PINTT_TEST_DB") else { return Ok(()) };
        let pool = sqlx::PgPool::connect(&url).await?;
        let mut tx = pintt_common::search::transaction(&pool).await?;
        let limit: String = sqlx::query_scalar("SHOW statement_timeout").fetch_one(&mut *tx).await?;
        assert_eq!(limit, "20s");
        sqlx::query("SET LOCAL statement_timeout = '15ms'").execute(&mut *tx).await?;
        let err = sqlx::query("SELECT pg_sleep(1)").execute(&mut *tx).await.unwrap_err();
        let response = super::search_error(err);
        assert_eq!(response.0, super::StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(response.1, "search_timeout");
        tx.rollback().await?;
        Ok(())
    }

    #[tokio::test]
    async fn list_cache_loads_once_for_concurrent_requests() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static CALLS: AtomicU32 = AtomicU32::new(0);
        let key = "test-single-flight".to_string();
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..20 {
            let key = key.clone();
            set.spawn(async move {
                single_flight(key, || async {
                    CALLS.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    Ok(json!({ "n": 1 }))
                })
                .await
                .map(|v| v["n"].as_i64())
                .ok()
            });
        }
        let mut ok = 0;
        while let Some(r) = set.join_next().await {
            assert_eq!(r.unwrap(), Some(Some(1)));
            ok += 1;
        }
        assert_eq!(ok, 20);
        assert_eq!(CALLS.load(Ordering::SeqCst), 1, "同一個鍵同時 20 個要求只查一次");
        assert!(HOME_CACHE.lock().unwrap().loading.get(&key).is_none(), "查完要把那個鍵的鎖移除");
        // 查到一半被取消（用戶端斷線）：鎖要清掉，不能留在表裡
        let h = tokio::spawn(single_flight("test-abort".to_string(), || async {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            Ok(json!(1))
        }));
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(HOME_CACHE.lock().unwrap().loading.contains_key("test-abort"));
        h.abort();
        assert!(matches!(h.await, Err(e) if e.is_cancelled()));
        assert!(!HOME_CACHE.lock().unwrap().loading.contains_key("test-abort"), "取消後不能殘留");
        // 第一個查到一半被取消時，同一個鍵還在等的要求接手，而且只查一次
        static CALLS2: AtomicU32 = AtomicU32::new(0);
        let first = tokio::spawn(single_flight("test-handover".to_string(), || async {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            Ok(json!(0))
        }));
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let mut waiters = tokio::task::JoinSet::new();
        for _ in 0..5 {
            waiters.spawn(single_flight("test-handover".to_string(), || async {
                CALLS2.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                Ok(json!(7))
            }));
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        first.abort();
        while let Some(r) = waiters.join_next().await {
            assert!(matches!(r.unwrap(), Ok(v) if *v == json!(7)));
        }
        assert_eq!(CALLS2.load(Ordering::SeqCst), 1, "接手的等待者只查一次");
        assert!(!HOME_CACHE.lock().unwrap().loading.contains_key("test-handover"));
        // 失敗不存：下一次會再查
        let r = single_flight("test-fail".to_string(), || async { Err(ApiError(StatusCode::BAD_GATEWAY, "x")) }).await;
        assert!(r.is_err() && home_cached("test-fail").is_none());
    }

    #[test]
    fn list_cache_evicts_oldest_half_when_full() {
        for i in 0..(HOME_CACHE_MAX + 10) {
            home_store(&format!("evict-{i}"), Arc::new(json!(i)));
        }
        let n = HOME_CACHE.lock().unwrap().entries.len();
        assert!(n <= HOME_CACHE_MAX && n >= HOME_CACHE_MAX / 2 - 20, "{n}");
        assert!(home_cached(&format!("evict-{}", HOME_CACHE_MAX + 9)).is_some(), "最新的要留著");
    }

    #[test]
    fn thread_titles() {
        assert_eq!(thread_title("Re: [新聞] 標題"), "[新聞] 標題");
        assert_eq!(thread_title("Re: Fw: [新聞] 標題"), "[新聞] 標題");
        assert_eq!(thread_title("[問卦] Re: 不在開頭的不動"), "[問卦] Re: 不在開頭的不動");
    }

    #[test]
    fn replies_split() {
        let (m, r) = super::split_replies("本文\n--\n※ 文章網址: x\n⟦push:3⟧\n回一\n回二\n⟦push:7⟧\n※ 編輯: a\n");
        assert_eq!(m, "本文\n--\n※ 文章網址: x");
        assert_eq!(r, vec![(3, "回一\n回二".to_string()), (7, "※ 編輯: a".to_string())]);
        let (m, r) = super::split_replies("沒有回覆");
        assert_eq!((m.as_str(), r.len()), ("沒有回覆", 0));
    }

    use super::*;

    #[test]
    fn card_thumbs_follow_image_order() {
        let h = "ab".repeat(32);
        let images = vec!["https://a.example/1.jpg".to_string(), "https://i.ibb.co/x/y.png".to_string()];
        let pairs = vec![format!("https://i.ibb.co/x/y.png {h}")];
        assert_eq!(card_thumbs(&images, &pairs), vec![None, Some(format!("/api/th/{h}.webp"))]);
    }

    #[test]
    fn cidr_and_ids() {
        let ip: IpAddr = "192.168.1.5".parse().unwrap();
        assert!(ip_in(ip, "192.168.1.0/24"));
        assert!(ip_in(ip, "192.168.1.5"));
        assert!(!ip_in(ip, "192.168.2.0/24"));
        assert!(ip_in(ip, "0.0.0.0/0"));
        assert!(!ip_in(ip, "::/0"));
        assert!(valid_ptt_id("M.1796259575.A.87D"));
        assert!(!valid_ptt_id("M.1796259575.A.87D/../x"));
        assert!(!valid_board("../x"));
        assert!(valid_board("C_Chat"));
        assert_eq!(mask_id("octobird", 3), "octXXXXX");
        assert_eq!(mask_id("ab", 3), "aX");
        assert_eq!(mask_author("comp2468 (ilikemiku)", 3), "comXXXXX");
        assert_eq!(mask_body("※ 引述《wei115 (社畜)》之銘言：\n: 如題", 3), "※ 引述《weiXXX》之銘言：\n: 如題");
    }
}
