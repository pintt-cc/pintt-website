//! pintt-public-api：公開站的唯讀 API（由 public-web 在伺服器端呼叫）。
//!
//! - 資料庫角色 pintt_public 只能讀 pub.* 視圖、新增瀏覽紀錄；讀不到 archive、IP、會員資料。
//! - 維護模式、每 IP 流量限制、文章瀏覽紀錄（加密 IP＋帶金鑰雜湊，保留天數由設定決定）。
//! - 每個頁面一次請求：首頁回傳列表＋動態看板＋竄升；文章頁回傳全文＋推文＋圖片＋熱度。

mod limiter;

use anyhow::{bail, Context, Result};
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Duration, Utc};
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
        let key = ip.map(|i| i.to_string()).unwrap_or_default();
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

static RE_QUOTE_HEAD: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"※ 引述《([A-Za-z0-9]+)(?:\s*\([^)]*\))?》之銘言").unwrap());

/// 內文裡引用行的 ID 也遮掉
fn mask_body(body: &str, keep: usize) -> String {
    RE_QUOTE_HEAD.replace_all(body, |c: &regex::Captures| format!("※ 引述《{}》之銘言", mask_id(&c[1], keep))).into_owned()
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
    fn body(&self, b: &str) -> String {
        if self.on { mask_body(b, self.keep) } else { b.to_string() }
    }
}

fn site_info(s: &Settings) -> Value {
    json!({
        "source_url": s.text("site.source_url"),
        "indexable": s.bool("site.indexable"),
        // 正式網址（robots.txt、sitemap 用；不用請求帶來的 Host，避免被偽造）
        "base_url": s.text("member.base_url"),
        "version": env!("CARGO_PKG_VERSION"),
    })
}

// ---------- 每頁共用：跑馬燈、看板導覽列 ----------

async fn ticker_items(state: &AppState, cutoff: Option<DateTime<Utc>>) -> ApiResult<Vec<Value>> {
    Ok(sqlx::query(
        r"SELECT board, board_title, ptt_id, title, net_push FROM pub.articles
           WHERE ($1::timestamptz IS NULL OR posted_ts >= $1) ORDER BY hot_at DESC NULLS LAST LIMIT 12",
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
    // 導覽列：前幾名固定給長期大板（近 30 天爆文數），其餘給近期熱門（近 N 小時爆文數，含觀察中的爆文）。
    // 例如棒球比賽期間棒球板爆文多，就會自動排到前面；熱度退了自然掉下來。
    Ok(sqlx::query(
        r"WITH stats AS (
            SELECT a.board AS name, min(a.board_title) AS title,
                   count(*) FILTER (WHERE a.published AND a.posted_ts > now() - interval '30 days') AS long_term,
                   count(*) FILTER (WHERE a.hot_at > now() - make_interval(hours => $1)) AS recent
              FROM pub.articles a WHERE ($4::timestamptz IS NULL OR a.posted_ts >= $4) GROUP BY a.board),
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
    sort: Option<String>,
    page: Option<i64>,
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

async fn home(State(state): State<AppState>, Query(q): Query<HomeQuery>) -> ApiResult<Json<Value>> {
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
    let since = match q.range.as_deref().unwrap_or("today") {
        // 往回推 24 小時（不是從今天 0 點算，凌晨時才不會幾乎是空的）；API 參數名稱沿用 today
        "today" => Utc::now() - Duration::days(1),
        "week" => Utc::now() - Duration::days(7),
        "month" => Utc::now() - Duration::days(30),
        _ => return Err(ApiError(StatusCode::BAD_REQUEST, "bad_range")),
    };
    let cutoff = public_cutoff(&s);
    let since = cutoff.map_or(since, |c| since.max(c));
    let mk = Masker::new(&s);
    let newest = match q.sort.as_deref().unwrap_or("hot") {
        "hot" => false,
        "new" => true,
        _ => return Err(ApiError(StatusCode::BAD_REQUEST, "bad_sort")),
    };
    let size = s.int("site.page_size");
    let page = q.page.unwrap_or(1).clamp(1, 500);
    let rows = sqlx::query(
        r"SELECT a.id, a.board, a.board_title, a.ptt_id, a.source_url, a.title, a.author, a.posted_ts, a.hot_at,
                 a.net_push, a.push_up, a.push_down, a.push_arrow, a.deleted_on_ptt, a.published,
                 (SELECT count(*) FROM pub.images i WHERE i.article_id = a.id) AS image_count,
                 ARRAY(SELECT i.url FROM pub.images i WHERE i.article_id = a.id ORDER BY i.first_seen_at, i.url LIMIT 8) AS images,
                 (SELECT coalesce(json_agg(json_build_array(h.taken_at, h.net_push) ORDER BY h.taken_at), '[]'::json)
                    FROM pub.heat h WHERE h.article_id = a.id AND h.taken_at <= a.posted_ts + interval '24 hours') AS heat,
                 (SELECT coalesce(json_agg(x), '[]'::json) FROM
                    (SELECT p.tag, p.user_id, p.content, p.masked, p.time_text FROM pub.pushes p
                      WHERE p.article_id = a.id ORDER BY p.ord LIMIT 6) x) AS top
            FROM pub.articles a
           WHERE ($1::text IS NULL OR a.board = $1) AND a.posted_ts >= $2
           ORDER BY CASE WHEN $3 THEN a.hot_at END DESC NULLS LAST, a.net_push DESC, a.id DESC
           LIMIT $4 OFFSET $5",
    )
    .bind(board)
    .bind(since)
    .bind(newest)
    .bind(size + 1)
    .bind((page - 1) * size)
    .fetch_all(&state.pool)
    .await?;
    let has_more = rows.len() as i64 > size;
    let board_title: Option<String> = match board {
        Some(b) => sqlx::query_scalar("SELECT title FROM pub.boards WHERE name = $1").bind(b).fetch_optional(&state.pool).await?,
        None => None,
    };
    let items: Vec<Value> = rows
        .iter()
        .take(size as usize)
        .map(|r| {
            let mut v = list_item(r, &mk);
            v["image_count"] = json!(r.get::<i64, _>("image_count"));
            v["images"] = json!(r.get::<Vec<String>, _>("images"));
            v["heat"] = r.get::<SqlJson<Value>, _>("heat").0;
            let mut top = r.get::<SqlJson<Value>, _>("top").0;
            if let Some(arr) = top.as_array_mut() {
                for p in arr {
                    if let Some(u) = p["user_id"].as_str().map(|u| mk.id(u)) {
                        p["user_id"] = json!(u);
                    }
                }
            }
            v["top"] = top;
            v
        })
        .collect();

    let ticker = ticker_items(&state, cutoff).await?;

    // 竄升：過去一小時淨推文增加最多（以快照計）
    let rising: Vec<Value> = sqlx::query(
        r"SELECT * FROM (
            SELECT a.board, a.board_title, a.ptt_id, a.title, a.net_push,
                   a.net_push - coalesce((SELECT h.net_push FROM pub.heat h WHERE h.article_id = a.id
                                            AND h.taken_at <= now() - interval '1 hour' ORDER BY h.taken_at DESC LIMIT 1), 0) AS gain
              FROM pub.articles a
             WHERE a.last_fetched_at > now() - interval '3 hours'
               AND ($1::timestamptz IS NULL OR a.posted_ts >= $1)) x
           WHERE gain > 0 ORDER BY gain DESC LIMIT 5",
    )
    .bind(cutoff)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| json!({ "board": r.get::<String, _>("board"), "board_title": r.get::<String, _>("board_title"),
                     "ptt_id": r.get::<String, _>("ptt_id"), "title": r.get::<String, _>("title"),
                     "net": r.get::<i32, _>("net_push"), "gain": r.get::<i32, _>("gain") }))
    .collect();

    let boards = nav_boards(&state, &s, cutoff).await?;

    Ok(Json(json!({
        "site": site_info(&s), "boards": boards, "board_title": board_title, "items": items, "has_more": has_more, "page": page,
        "ticker": ticker, "rising": rising,
    })))
}

// ---------- 文章頁 ----------

fn valid_ptt_id(id: &str) -> bool {
    let p: Vec<&str> = id.split('.').collect();
    p.len() == 4 && p[0] == "M" && p[2] == "A" && !p[1].is_empty() && p[1].len() <= 12
        && p[1].bytes().all(|c| c.is_ascii_digit()) && p[3].len() == 3 && p[3].bytes().all(|c| c.is_ascii_hexdigit())
}

async fn article(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect: axum::extract::ConnectInfo<SocketAddr>,
    Path((board, pid)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    if !valid_board(&board) || !valid_ptt_id(&pid) {
        return Err(ApiError(StatusCode::NOT_FOUND, "not_found"));
    }
    let s = state.live.get();
    let Some(r) = sqlx::query(
        r"SELECT a.*, (SELECT count(*) FROM pub.images i WHERE i.article_id = a.id) AS image_count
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
        json!({ "tag": p.get::<String, _>("tag"), "user": user.map(|u| mk.id(&u)), "op": op,
                     "content": p.get::<Option<String>, _>("content"), "time": p.get::<String, _>("time_text"),
                     "masked": p.get::<bool, _>("masked") })
    })
    .collect();
    let images: Vec<String> = sqlx::query_scalar("SELECT url FROM pub.images WHERE article_id = $1 ORDER BY first_seen_at, url LIMIT 200")
        .bind(id)
        .fetch_all(&state.pool)
        .await?;
    let heat: Vec<Value> = sqlx::query("SELECT taken_at, net_push FROM pub.heat WHERE article_id = $1 ORDER BY taken_at")
        .bind(id)
        .fetch_all(&state.pool)
        .await?
        .iter()
        .map(|h| json!([h.get::<DateTime<Utc>, _>("taken_at"), h.get::<i32, _>("net_push")]))
        .collect();
    let snapshots = heat.len();
    let related: Vec<Value> = sqlx::query(
        r"SELECT board, board_title, ptt_id, title, net_push, push_up, push_down, push_arrow FROM pub.articles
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
                     "up": x.get::<i32, _>("push_up"), "down": x.get::<i32, _>("push_down"), "arrow": x.get::<i32, _>("push_arrow") }))
    .collect();

    // 瀏覽紀錄：失敗不影響顯示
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

    Ok(Json(json!({
        "site": site_info(&s), "article": a, "pushes": pushes, "images": images, "heat": heat,
        "snapshots": snapshots, "related": related,
        "boards": nav_boards(&state, &s, cutoff).await?, "ticker": ticker_items(&state, cutoff).await?,
    })))
}

/// sitemap：開放收錄時，列出公開站看得到的爆文（最多 50000 篇）與有爆文的看板
static SITEMAP_CACHE: std::sync::Mutex<Option<(std::time::Instant, Value)>> = std::sync::Mutex::new(None);

async fn sitemap(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let s = state.live.get();
    if !s.bool("site.indexable") {
        return Ok(Json(json!({ "indexable": false, "articles": [], "boards": [] })));
    }
    // 最多 5 萬筆，快取 10 分鐘（不需登入的 API，避免被大量呼叫）
    if let Some((t, v)) = SITEMAP_CACHE.lock().unwrap().as_ref() {
        if t.elapsed().as_secs() < 600 {
            return Ok(Json(v.clone()));
        }
    }
    let cutoff = public_cutoff(&s);
    let articles: Vec<Value> = sqlx::query(
        "SELECT board, ptt_id, coalesce(last_fetched_at, posted_ts) AS t FROM pub.articles
          WHERE ($1::timestamptz IS NULL OR posted_ts >= $1) ORDER BY posted_ts DESC LIMIT 50000",
    )
    .bind(cutoff)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| json!({ "board": r.get::<String, _>("board"), "ptt_id": r.get::<String, _>("ptt_id"), "lastmod": r.get::<DateTime<Utc>, _>("t") }))
    .collect();
    let boards: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT board FROM pub.articles WHERE ($1::timestamptz IS NULL OR posted_ts >= $1) ORDER BY board",
    )
    .bind(cutoff)
    .fetch_all(&state.pool)
    .await?;
    let v = json!({ "indexable": true, "articles": articles, "boards": boards });
    *SITEMAP_CACHE.lock().unwrap() = Some((std::time::Instant::now(), v.clone()));
    Ok(Json(v))
}

/// 沒有自己資料的頁面（關於、會員、申請…）用：網站資訊與看板導覽列，讓全站的看板列一致
async fn site(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let s = state.live.get();
    let boards = nav_boards(&state, &s, public_cutoff(&s)).await?;
    Ok(Json(json!({ "site": site_info(&s), "boards": boards })))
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
    let app = Router::new()
        .route("/api/site", get(site))
        .route("/api/sitemap", get(sitemap))
        .route("/api/home", get(home))
        .route("/api/a/{board}/{pid}", get(article))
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
    fn replies_split() {
        let (m, r) = super::split_replies("本文\n--\n※ 文章網址: x\n⟦push:3⟧\n回一\n回二\n⟦push:7⟧\n※ 編輯: a\n");
        assert_eq!(m, "本文\n--\n※ 文章網址: x");
        assert_eq!(r, vec![(3, "回一\n回二".to_string()), (7, "※ 編輯: a".to_string())]);
        let (m, r) = super::split_replies("沒有回覆");
        assert_eq!((m.as_str(), r.len()), ("沒有回覆", 0));
    }

    use super::*;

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
