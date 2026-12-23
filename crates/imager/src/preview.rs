//! 連結預覽：文章裡常見網站（新聞等，網站設定 links.preview_hosts）的連結，
//! 抓網頁開頭讀 Open Graph（og:title、og:description、og:image、og:site_name），文章頁顯示成預覽卡片。
//! - 一般文章的分享圖通過圖片來源的 robots.txt 且下載成功時，轉成 WebP 存到資料庫。
//!   下載受限或只有回填舊文引用時，留公開圖片網址供讀者瀏覽器載入。
//!
//! - 只抓清單內網域（含子網域）的 https 連結；轉址最多 3 次、只走 https 與公網位址（同抓圖的防護）
//! - 每個網域至少間隔 3 秒（不同網域同時抓）；只處理最近 30 天出現的連結
//! - 網站設定 links.preview_all 開啟時，所有網站的連結都抓（圖床、縮網址服務、PTT 本站除外）
//! - 網站回 429（太頻繁）時，那個網域暫停（10 分鐘起，連續被擋就加倍，最多 6 小時），不算失敗次數，暫停中也不領那個網域的工作
//! - YouTube 影片不抓網頁（常被回 429），改用 YouTube 官方的 oEmbed（標題、頻道名稱、縮圖）
//! - 縮圖的主機不限（新聞網站的圖常放在另一個 CDN），但一樣只連公網位址、有大小上限

use crate::{net, process, Ctx};
use anyhow::Result;
use chrono::{DateTime, Duration as CDuration, Utc};
use regex::Regex;
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use reqwest::redirect;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tracing::{info, warn};
use url::Url;

use crate::preview_media::{Fetch, ImageFetcher};

pub(crate) const UA: &str = "pintt-mirror/0.1 (+https://pintt.cc)";
const HTML_MAX: usize = 1024 * 1024;
const IMG_MAX: usize = 8 * 1024 * 1024;
const HOST_GAP: Duration = Duration::from_secs(3);
const MAX_ATTEMPTS: i16 = 3;
/// 一筆待抓的預覽。舊卡片只更新縮圖，並可重用已知的圖片網址。
struct Job {
    id: i64,
    url: String,
    attempts: i16,
    store: bool,
    legacy: bool,
    image_url: Option<String>,
}

type Claimed = (i64, String, String, i16, bool, bool, Option<String>);
/// 網站回 429 之後，這個網域暫停多久（連續再被擋就加倍，最多 MAX_COOLDOWN；抓成功一次就重新算）
const HOST_COOLDOWN: Duration = Duration::from_secs(600);
const MAX_COOLDOWN: Duration = Duration::from_secs(6 * 3600);
const YOUTUBE_HOSTS: &[&str] = &[
    "youtu.be", "youtube.com", "www.youtube.com", "m.youtube.com", "music.youtube.com",
    "tw.youtube.com", "jp.youtube.com", "hk.youtube.com", "br.youtube.com", "fr.youtube.com",
];

const CLAIM_PREVIEWS: &str = r"WITH fresh AS MATERIALIZED (
                 SELECT id, host, discovered_at, false AS legacy
                   FROM archive.link_previews
                  WHERE (status = 'pending' OR (status = 'ok' AND title = 'X' AND host = ANY($4::text[]) AND attempts < 3))
                    AND next_attempt_at <= now()
                    AND NOT (host = ANY($1::text[]) OR host = ANY($2::text[]))
                    AND NOT EXISTS (SELECT 1 FROM archive.image_hosts h WHERE h.host = link_previews.host AND h.enabled)
                  ORDER BY CASE WHEN $3 THEN discovered_at END ASC,
                           CASE WHEN NOT $3 THEN discovered_at END DESC, id
                  LIMIT 600
               ), eligible_thumbnail AS NOT MATERIALIZED (
                 SELECT id, host, discovered_at, image_url, thumbnail_attempts
                   FROM archive.link_previews
                  WHERE $5 AND status = 'ok' AND image IS NULL AND thumbnail_checked_at IS NULL AND thumbnail_attempts < 3
                    AND next_attempt_at <= now()
                    AND NOT (host = ANY($1::text[]) OR host = ANY($2::text[]) OR host = ANY($4::text[]))
                    AND NOT EXISTS (SELECT 1 FROM archive.image_hosts h WHERE h.host = link_previews.host AND h.enabled)
               ), legacy AS (
                 SELECT id, host, discovered_at, true AS legacy FROM (
                   (SELECT id, host, discovered_at, 0 AS priority FROM eligible_thumbnail
                      WHERE id = ANY($6::bigint[]) AND image_url IS NULL ORDER BY discovered_at DESC, id LIMIT 1)
                   UNION ALL
                   (SELECT id, host, discovered_at, 1 AS priority FROM eligible_thumbnail
                      WHERE thumbnail_attempts > 0 ORDER BY discovered_at DESC, id LIMIT 1)
                   UNION ALL
                   (SELECT id, host, discovered_at, 2 AS priority FROM eligible_thumbnail
                      ORDER BY discovered_at DESC, id LIMIT 1)
                 ) choices ORDER BY priority LIMIT 1
               ), candidates AS (
                 SELECT * FROM fresh UNION ALL SELECT * FROM legacy
               ), ranked AS (
                 SELECT id, discovered_at, legacy,
                        row_number() OVER (
                          PARTITION BY legacy, CASE WHEN host = ANY($4::text[]) THEN 'x-oembed' ELSE host END
                          ORDER BY legacy, CASE WHEN $3 THEN discovered_at END ASC,
                                   CASE WHEN NOT $3 THEN discovered_at END DESC, id
                        ) AS host_position
                   FROM candidates
               ), claimed AS (
                 SELECT p.id, r.legacy
                   FROM ranked r JOIN archive.link_previews p ON p.id = r.id
                  WHERE r.host_position <= 4 AND p.next_attempt_at <= now()
                    AND (p.status = 'pending' OR (p.status = 'ok' AND p.title = 'X' AND p.host = ANY($4::text[]) AND p.attempts < 3)
                         OR (r.legacy AND p.status = 'ok' AND p.image IS NULL AND p.thumbnail_checked_at IS NULL AND p.thumbnail_attempts < 3))
                  ORDER BY r.legacy DESC, r.host_position, CASE WHEN $3 THEN r.discovered_at END ASC,
                           CASE WHEN NOT $3 THEN r.discovered_at END DESC, p.id
                  LIMIT 30 FOR UPDATE OF p SKIP LOCKED
               )
               UPDATE archive.link_previews p SET next_attempt_at = now() + interval '15 minutes'
                FROM claimed WHERE p.id = claimed.id
              RETURNING p.id, p.url, p.host, CASE WHEN claimed.legacy THEN p.thumbnail_attempts ELSE p.attempts END,
                        (EXISTS (SELECT 1 FROM archive.article_links l JOIN archive.articles a ON a.id = l.article_id
                                  WHERE l.url = p.url AND a.backfill_at IS NULL)
                         OR EXISTS (SELECT 1 FROM archive.short_links s
                                    JOIN archive.article_links l ON l.url = s.url
                                    JOIN archive.articles a ON a.id = l.article_id
                                    WHERE s.status = 'ok' AND s.final_url = p.url AND a.backfill_at IS NULL)) AS with_image, claimed.legacy, p.image_url";

// 每十分鐘讀一次公開缺圖 ID。每分鐘領取只從快取 ID、重試索引和舊卡索引各挑一筆。
const PUBLIC_MISSING: &str = r"SELECT p.id
  FROM archive.link_previews p
 WHERE p.id = ANY(ARRAY(SELECT id FROM archive.preview_public_missing))
   AND p.status = 'ok' AND p.image IS NULL AND p.image_url IS NULL
   AND p.thumbnail_checked_at IS NULL AND p.thumbnail_attempts < 3
   AND NOT (p.host = ANY($1::text[]) OR p.host = ANY($2::text[]))
 ORDER BY p.discovered_at DESC, p.id LIMIT 4096";

const PROFILE: process::Profile = process::Profile {
    name: "preview",
    compress_over: 0,
    max_edge: 640,
    quality: 70.0,
    png_quality: 75.0,
    gif_edge: 480,
    gif_quality: 55.0,
    max_bytes: Some(250 * 1024),
};

fn client() -> Result<reqwest::Client> {
    let policy = redirect::Policy::custom(|attempt| {
        let u = attempt.url();
        if attempt.previous().len() >= 3 || !net::direct_https(u) || x_host(u.host_str().unwrap_or_default()) {
            return attempt.stop();
        }
        attempt.follow()
    });
    Ok(reqwest::Client::builder()
        .user_agent(UA)
        .https_only(true)
        .no_proxy()
        .redirect(policy)
        .dns_resolver(Arc::new(net::PublicOnlyResolver))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()?)
}

/// 網站設定的網域清單（逗號、空白或換行分隔，小寫）
pub fn hosts(raw: &str) -> Vec<String> {
    raw.split(|c: char| c == ',' || c.is_whitespace())
        .map(|s| s.trim().trim_start_matches("*.").to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s.contains('.'))
        .collect()
}

pub async fn run(ctx: &Ctx) {
    let http = match client() {
        Ok(c) => c,
        Err(e) => {
            warn!(error = %e, "連結預覽：建立連線失敗，停用");
            return std::future::pending().await;
        }
    };
    // 啟動時只補掃最近一天（每次重啟都掃 30 天要幾分鐘，期間佔滿資料庫連線）；執行中改了設定才重掃 30 天
    let mut since: DateTime<Utc> = Utc::now() - CDuration::days(1);
    let mut booted = false;
    let media = match ImageFetcher::new() {
        Ok(media) => Arc::new(media),
        Err(error) => {
            warn!(%error, "建立連結預覽縮圖客戶端失敗");
            return std::future::pending().await;
        }
    };
    let mut last_hit: HashMap<String, Instant> = HashMap::new();
    let mut cooldown: HashMap<String, Instant> = HashMap::new();
    let mut strikes: HashMap<String, u32> = HashMap::new();
    let mut last_hosts: Option<(bool, Vec<String>)> = None;
    let mut last_enqueue: Option<Instant> = None;
    let mut public_missing: Vec<i64> = Vec::new();
    let mut refresh_public = Instant::now();
    let mut batch = 0u8;
    let mut x_denied = 0u32;
    loop {
        let (enabled, all, list, shorteners) = {
            let s = ctx.live.get();
            (
                s.bool("links.preview_enabled"),
                s.bool("links.preview_all"),
                hosts(s.text("links.preview_hosts")),
                hosts(s.text("links.shorteners")),
            )
        };
        if !enabled {
            tokio::time::sleep(Duration::from_secs(60)).await;
            continue;
        }
        let key = (all, list.clone());
        if last_hosts.as_ref() != Some(&key) {
            // 清單有變：重新掃最近 30 天
            if booted {
                since = Utc::now() - CDuration::days(30);
            }
            booted = true;
            last_hosts = Some(key);
            last_enqueue = None;
        }
        // 每分鐘找一次新連結
        let due = last_enqueue.is_none_or(|t| t.elapsed() >= Duration::from_secs(60));
        if due {
            last_enqueue = Some(Instant::now());
        }
        if due {
            if let Err(e) = finish_media_previews(&ctx.pool).await {
                warn!(error = %e, "連結預覽：略過媒體網址失敗");
            }
        }
        match if due { enqueue(ctx, since, all, &list, &shorteners).await } else { Ok((0, since)) } {
            Ok((n, next)) => {
                since = next;
                if n > 0 {
                    info!(n, "連結預覽：新連結排入");
                }
            }
            Err(e) => warn!(error = %e, "連結預覽：排入失敗"),
        }
        if due && Instant::now() >= refresh_public {
            let priority = sqlx::query_scalar(PUBLIC_MISSING).bind(X_HOSTS).bind(YOUTUBE_HOSTS).fetch_all(&ctx.pool);
            let wait = match tokio::time::timeout(Duration::from_secs(6), priority).await {
                Ok(Ok(ids)) => {
                    public_missing = ids;
                    Duration::from_secs(600)
                }
                Ok(Err(error)) => {
                    warn!(%error, "更新公開缺圖卡片失敗");
                    Duration::from_secs(60)
                }
                Err(_) => {
                    warn!("更新公開缺圖卡片逾時");
                    Duration::from_secs(60)
                }
            };
            refresh_public = Instant::now() + wait;
        }
        // 暫停中的網域這次不領（不然佇列大半是同一個網域時，會一直領了又跳過）
        cooldown.retain(|_, until| Instant::now() < *until);
        let paused: Vec<String> = cooldown
            .keys()
            .flat_map(|h| match h.as_str() {
                "youtube" => YOUTUBE_HOSTS.iter().map(|x| x.to_string()).collect(),
                "x-oembed" => X_HOSTS.iter().map(|x| x.to_string()).collect(),
                _ => vec![h.clone()],
            })
            .collect();
        // with_image：有一般文章（不是補回的舊文）用到這個連結（直接或經過縮網址）才抓縮圖；
        // 只出現在補回舊文裡的連結保留圖片網址，由讀者瀏覽器載入。
        // 優先服務近期文章，每四批取一批最早的到期項目。限制同網域領取量，避免整批都等它。
        let oldest_first = batch == 3;
        batch = (batch + 1) % 4;
        let mut jobs: Vec<Claimed> = match sqlx::query_as(CLAIM_PREVIEWS)
        .bind(&paused)
        .bind(YOUTUBE_HOSTS)
        .bind(oldest_first)
        .bind(X_HOSTS)
        .bind(due)
        .bind(&public_missing)
        .fetch_all(&ctx.pool)
        .await
        {
            Ok(j) => j,
            Err(e) => {
                warn!(error = %e, "連結預覽：領取失敗");
                Vec::new()
            }
        };
        if jobs.is_empty() {
            tokio::time::sleep(Duration::from_secs(30)).await;
            continue;
        }
        // 保留的舊卡位置排在新預覽後面執行。
        jobs.sort_by_key(|job| job.5);
        // 依網域分組：不同網域同時抓，同一網域照順序、間隔 HOST_GAP（一個慢網站不會卡住其他網站）
        let mut groups: Vec<(String, Vec<Job>)> = Vec::new();
        for (id, url, host, attempts, store, legacy, image_url) in jobs {
            if attempts >= MAX_ATTEMPTS {
                if let Err(e) = save(&ctx.pool, id, attempts, legacy, Outcome::Fail("前次預覽中斷或儲存失敗，已達上限".into())).await {
                    warn!(%id, error = %e, "預覽結案失敗");
                }
                continue;
            }
            // x.com 和 twitter.com 都打同一個 oEmbed 端點，共用限流。
            let host = if x_host(&host) { "x-oembed".to_owned() }
                else if is_youtube_host(&host) { "youtube".to_owned() } else { host };
            if cooldown.contains_key(&host) {
                // 領取時已經把 next_attempt_at 往後延 15 分鐘，暫停結束後會再輪到
                continue;
            }
            let job = Job { id, url, attempts, store, legacy, image_url };
            match groups.iter_mut().find(|(h, _)| *h == host) {
                Some((_, v)) => v.push(job),
                None => groups.push((host, vec![job])),
            }
        }
        let mut set = tokio::task::JoinSet::new();
        for (host, items) in groups {
            let (pool, http, prev) = (ctx.pool.clone(), http.clone(), last_hit.get(&host).copied());
            let live = ctx.live.clone();
            let media = media.clone();
            let previous_denials = if host == "x-oembed" { x_denied } else { 0 };
            set.spawn(async move {
                let mut prev = prev;
                let mut throttled = false;
                let mut fetched = 0;
                let mut denied = previous_denials;
                for Job { id, url, attempts, store, legacy, image_url } in items {
                    if throttled {
                        // 這個網域剛被要求放慢：剩下的等暫停結束（next_attempt_at 已往後延）
                        break;
                    }
                    if let Some(t) = prev {
                        let wait = HOST_GAP.saturating_sub(t.elapsed());
                        if !wait.is_zero() {
                            tokio::time::sleep(wait).await;
                        }
                    }
                    prev = Some(Instant::now());
                    // 真正取用前才計次，避免同組前一個網址遇到 429，後面整組都白白消耗次數。
                    let settings = live.get();
                    let allowed = hosts(settings.text("links.preview_hosts"));
                    let enabled = settings.bool("links.preview_enabled");
                    let all = settings.bool("links.preview_all");
                    let shorteners = hosts(settings.text("links.shorteners"));
                    let target = Url::parse(&url).ok();
                    if !enabled { break; }
                    if !target.as_ref().is_some_and(|u| eligible(u, all, &allowed, &shorteners)) {
                        if let Err(e) = save(&pool, id, attempts, legacy, Outcome::None("目前設定不抓此連結".into())).await {
                            warn!(%id, error = %e, "預覽略過失敗");
                        }
                        continue;
                    }
                    let claim = sqlx::query_scalar::<_, i16>(
                        "UPDATE archive.link_previews SET attempts = attempts + CASE WHEN $3 THEN 0 ELSE 1 END,
                         thumbnail_attempts = thumbnail_attempts + CASE WHEN $3 THEN 1 ELSE 0 END,
                         next_attempt_at = now() + interval '15 minutes'
                         WHERE id = $1 AND (status = 'pending' OR (status = 'ok' AND title = 'X')
                             OR ($3 AND status = 'ok' AND image IS NULL AND thumbnail_checked_at IS NULL))
                           AND (CASE WHEN $3 THEN thumbnail_attempts ELSE attempts END) = $2
                         RETURNING CASE WHEN $3 THEN thumbnail_attempts ELSE attempts END")
                        .bind(id).bind(attempts).bind(legacy).fetch_optional(&pool).await;
                    let attempts = match claim {
                        Ok(Some(n)) => n,
                        Ok(None) => continue,
                        Err(e) => { warn!(%id, error = %e, "預覽計次失敗"); continue; }
                    };
                    let r = match image_url.as_deref().filter(|_| legacy) {
                        Some(known) => {
                            let url = Url::parse(known).ok().filter(browser_image_url);
                            Outcome::Ok(Meta::default(), preview_image(&media, url, store).await)
                        }
                        None => fetch_preview(&http, &media, &url, store).await,
                    };
                    match &r {
                        Outcome::Throttled(_) => throttled = true,
                        Outcome::Denied(_) => denied += 1,
                        Outcome::Ok(..) => { fetched += 1; denied = 0; }
                        _ => {}
                    }
                    if let Err(e) = save(&pool, id, attempts, legacy, r).await {
                        warn!(error = %e, %url, "連結預覽：儲存失敗");
                    }
                    if denied >= 10 { break; }
                }
                (host, prev, throttled, fetched, denied)
            });
        }
        while let Some(done) = set.join_next().await {
            if let Ok((host, prev, throttled, fetched, denied)) = done {
                if host == "x-oembed" {
                    x_denied = denied;
                    if denied >= 10 {
                        x_denied = 0;
                        cooldown.insert(host.clone(), Instant::now() + Duration::from_secs(1800));
                        warn!("X oEmbed 連續拒絕十筆，暫停半小時並保留既有預覽");
                        if let Err(error) = pintt_common::notify::enqueue(
                            &ctx.pool, "alert", "preview.x_denied", "X 連結預覽暫停",
                            "X oEmbed 連續拒絕十筆。暫停半小時，現有卡片仍保留。", 4, &["warning"],
                        ).await {
                            warn!(%error, "X 預覽告警排入失敗");
                        }
                    }
                }
                if let Some(t) = prev {
                    last_hit.insert(host.clone(), t);
                }
                if throttled {
                    let n = strikes.entry(host.clone()).or_insert(0);
                    *n += 1;
                    let wait = cooldown_for(*n);
                    warn!(%host, strikes = *n, minutes = wait.as_secs() / 60, "連結預覽：網站要求放慢（HTTP 429），這個網域暫停");
                    cooldown.insert(host, Instant::now() + wait);
                } else if fetched > 0 {
                    strikes.remove(&host);
                }
            }
        }
    }
}

/// 網域在清單裡（含子網域）
fn eligible(u: &Url, all: bool, list: &[String], shorteners: &[String]) -> bool {
    let h = u.host_str().unwrap_or_default().trim_end_matches('.');
    net::direct_https(u) && (all || in_list(h, list)) && !in_list(h, shorteners)
        && !matches!(h, "ptt.cc" | "www.ptt.cc" | "term.ptt.cc" | "pintt.cc" | "www.pintt.cc")
}

fn in_list(host: &str, list: &[String]) -> bool {
    list.iter().any(|d| host == d || host.strip_suffix(d.as_str()).is_some_and(|p| p.ends_with('.')))
}

/// 第 n 次連續被擋（429）要暫停多久：10 分鐘起，每次加倍，最多 6 小時
fn cooldown_for(n: u32) -> Duration {
    HOST_COOLDOWN.saturating_mul(1u32 << n.saturating_sub(1).min(10)).min(MAX_COOLDOWN)
}

/// all = true：所有網站的 https 連結都排入（圖床、縮網址服務、PTT 本站除外：它們另有處理）；
/// false：只排 list 裡的網域
const FINISH_MEDIA_PREVIEWS: &str =
    r"UPDATE archive.link_previews SET status = 'none',
          last_error = '此媒體由圖片或影片功能處理', fetched_at = now()
        WHERE id IN (
          SELECT p.id FROM archive.link_previews p WHERE p.status = 'pending'
            AND (p.host = ANY($1::text[]) OR EXISTS
                 (SELECT 1 FROM archive.image_hosts h WHERE h.host = p.host AND h.enabled))
          ORDER BY p.id LIMIT 2000 FOR UPDATE OF p SKIP LOCKED)";

async fn finish_media_previews(pool: &sqlx::PgPool) -> Result<()> {
    sqlx::query(FINISH_MEDIA_PREVIEWS).bind(YOUTUBE_HOSTS).execute(pool).await?;
    Ok(())
}

async fn enqueue(ctx: &Ctx, since: DateTime<Utc>, all: bool, list: &[String], shorteners: &[String]) -> Result<(u64, DateTime<Utc>)> {
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()").fetch_one(&ctx.pool).await?;
    let n = sqlx::query(
        r"INSERT INTO archive.link_previews (url, host)
          SELECT DISTINCT ON (x.url) x.url, x.host FROM (
            SELECT y.url, lower(substring(y.url FROM '^https://([^/:?#@\\]+)(?:[/?#]|$)')) AS host
              FROM (SELECT l.url FROM archive.article_links l WHERE l.first_seen_at >= $1
                    UNION ALL
                    -- 縮網址還原後的實際網址
                    SELECT s.final_url FROM archive.short_links s WHERE s.status = 'ok' AND s.resolved_at >= $1) y
             WHERE length(y.url) <= 1000
               -- 圖片連結（新聞網站的圖檔）不是網頁，交給抓圖
               AND y.url !~* '\.(jpe?g|png|gif|webp|avif|bmp|mp4)([?#]|$)') x
           WHERE x.host IS NOT NULL
             AND ($3 OR EXISTS (SELECT 1 FROM unnest($2::text[]) d WHERE x.host = d OR x.host LIKE '%.' || d))
             AND NOT EXISTS (SELECT 1 FROM unnest($4::text[]) d WHERE x.host = d OR x.host LIKE '%.' || d)
             AND NOT EXISTS (SELECT 1 FROM archive.image_hosts h WHERE h.enabled AND h.host = x.host)
             AND NOT (x.host = ANY($5::text[]))
             AND x.host NOT IN ('ptt.cc', 'www.ptt.cc', 'term.ptt.cc', 'pintt.cc', 'www.pintt.cc')
          ON CONFLICT (url) DO NOTHING",
    )
    .bind(since)
    .bind(list)
    .bind(all)
    .bind(shorteners)
    .bind(YOUTUBE_HOSTS)
    .execute(&ctx.pool)
    .await?
    .rows_affected();
    Ok((n, now - CDuration::minutes(10)))
}

#[derive(Debug, Default, PartialEq)]
pub struct Meta {
    pub title: Option<String>,
    pub description: Option<String>,
    pub site_name: Option<String>,
    pub image: Option<String>,
}

#[derive(Default)]
struct PreviewImage {
    thumb: Option<(Vec<u8>, u32, u32)>,
    url: Option<String>,
    retry: bool,
}

enum Outcome {
    Ok(Meta, PreviewImage),
    None(String),
    Retry(String),
    Fail(String),
    /// 網站回 429：稍後再試，不算失敗次數
    Throttled(String),
    Denied(String),
}

/// store = true：分享圖下載、轉成縮圖存起來；false：只記下分享圖的網址
async fn fetch_preview(http: &reqwest::Client, media: &ImageFetcher, url: &str, store: bool) -> Outcome {
    let Ok(u) = Url::parse(url) else { return Outcome::Fail("網址格式錯誤".into()) };
    if !net::direct_https(&u) { return Outcome::None("不允許直接抓取".into()); }
    if x_host(u.host_str().unwrap_or_default()) {
        return match x_status(&u) {
            Some((handle, id)) => x_oembed(http, &u, &handle, id).await,
            None => Outcome::None("X 僅支援公開貼文預覽".into()),
        };
    }
    let fetched = match youtube_id(&u) {
        Some(id) => youtube_oembed(http, &id).await.map(|m| (m, u.clone())),
        None if media.page_slot(&u).await => fetch_page(http, u.clone()).await,
        None => Err(Outcome::Throttled("預覽網域暫停抓取，未送出請求".into())),
    };
    let (meta, base) = match fetched { Ok(value) => value, Err(outcome) => return outcome };
    if meta.title.is_none() {
        return Outcome::None("沒有標題".into());
    }
    // 有些網站的 og:image 寫 http://，改用 https 試
    let image_url = meta
        .image
        .as_deref()
        .and_then(|i| base.join(i).ok())
        .map(|mut u| {
            if u.scheme() == "http" {
                let _ = u.set_scheme("https");
            }
            u
        })
        .filter(browser_image_url);
    let image = preview_image(media, image_url, store).await;
    Outcome::Ok(meta, image)
}

async fn preview_image(media: &ImageFetcher, url: Option<Url>, store: bool) -> PreviewImage {
    let Some(url) = url else { return PreviewImage::default() };
    if store {
        match thumbnail(media, url.clone()).await {
            Fetch::Ready(thumb) => return PreviewImage { thumb: Some(thumb), ..Default::default() },
            Fetch::Retry => return PreviewImage { url: Some(url.to_string()), retry: true, ..Default::default() },
            Fetch::Unavailable => {}
        }
    }
    PreviewImage { url: Some(url.to_string()), ..Default::default() }
}

/// 網頁的 og:image（ibb.co 這種「一張圖一個網頁」的圖床用）。Ok(None)：網頁沒有圖；Err：暫時失敗，之後再試
pub(crate) async fn og_image(http: &reqwest::Client, page: Url) -> std::result::Result<Option<Url>, String> {
    match fetch_page(http, page).await {
        Ok((meta, base)) => Ok(meta.image.and_then(|i| base.join(&i).ok()).map(|mut u| {
            let _ = u.set_scheme("https");
            u
        })),
        Err(Outcome::Retry(e) | Outcome::Throttled(e)) => Err(e),
        Err(_) => Ok(None),
    }
}

/// 抓網頁開頭、讀 meta；失敗時回該記錄的結果
async fn fetch_page(http: &reqwest::Client, u: Url) -> std::result::Result<(Meta, Url), Outcome> {
    if !net::direct_https(&u) { return Err(Outcome::None("不允許直接抓取".into())); }
    let resp = match http.get(u).header(ACCEPT, "text/html,application/xhtml+xml;q=0.9,*/*;q=0.1").send().await {
        Ok(r) => r,
        Err(e) => return Err(Outcome::Retry(format!("連線失敗：{e}"))),
    };
    let status = resp.status();
    if status.as_u16() == 429 {
        return Err(Outcome::Throttled(format!("HTTP {status}")));
    }
    if status.is_server_error() {
        return Err(Outcome::Retry(format!("HTTP {status}")));
    }
    if !status.is_success() {
        return Err(Outcome::Fail(format!("HTTP {status}")));
    }
    let final_url = resp.url().clone();
    let ct = resp.headers().get(CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
    if !ct.is_empty() && !ct.contains("html") {
        return Err(Outcome::None(format!("不是網頁（{ct}）")));
    }
    let html = match read_limited(resp, HTML_MAX, true).await {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) => return Err(Outcome::Retry(e)),
    };
    Ok((parse(&html), final_url))
}

// ---------- YouTube ----------
// 影片網頁很大、又常回 429；YouTube 官方的 oEmbed（免登入、本來就是給別的網站做預覽用的）只回標題、頻道與縮圖。

fn is_youtube_host(host: &str) -> bool {
    YOUTUBE_HOSTS.contains(&host)
}

/// YouTube 影片網址（watch?v=、youtu.be/、shorts/、live/、embed/）→ 影片編號；播放清單、頻道等不是影片的回 None（照一般網頁抓）
fn youtube_id(u: &Url) -> Option<String> {
    let host = u.host_str()?.to_ascii_lowercase();
    if !is_youtube_host(&host) {
        return None;
    }
    let seg: Vec<&str> = u.path_segments()?.filter(|s| !s.is_empty()).collect();
    let id = match (host.as_str(), seg.as_slice()) {
        ("youtu.be", [id, ..]) => id.to_string(),
        (_, ["watch"]) => u.query_pairs().find(|(k, _)| k == "v")?.1.into_owned(),
        (_, ["shorts" | "live" | "embed", id, ..]) => id.to_string(),
        _ => return None,
    };
    (id.len() == 11 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')).then_some(id)
}

async fn youtube_oembed(http: &reqwest::Client, id: &str) -> std::result::Result<Meta, Outcome> {
    let mut api = Url::parse("https://www.youtube.com/oembed").expect("固定網址");
    api.query_pairs_mut()
        .append_pair("url", &format!("https://www.youtube.com/watch?v={id}"))
        .append_pair("format", "json");
    let resp = match http.get(api).header(ACCEPT, "application/json").send().await {
        Ok(r) => r,
        Err(e) => return Err(Outcome::Retry(format!("連線失敗：{e}"))),
    };
    let status = resp.status();
    match status.as_u16() {
        429 => return Err(Outcome::Throttled(format!("HTTP {status}"))),
        // 私人、已刪除或不允許嵌入的影片
        401 | 403 | 404 => return Err(Outcome::None(format!("YouTube 影片無法預覽（HTTP {status}）"))),
        _ if status.is_server_error() => return Err(Outcome::Retry(format!("HTTP {status}"))),
        _ if !status.is_success() => return Err(Outcome::Fail(format!("HTTP {status}"))),
        _ => {}
    }
    let body = read_limited(resp, 64 * 1024, false).await.map_err(Outcome::Retry)?;
    let v: serde_json::Value = serde_json::from_slice(&body).map_err(|_| Outcome::Fail("oEmbed 回應格式不對".into()))?;
    Ok(youtube_meta(&v, id))
}

fn youtube_meta(v: &serde_json::Value, id: &str) -> Meta {
    Meta {
        title: v["title"].as_str().and_then(|s| clean(s, 300)),
        description: v["author_name"].as_str().and_then(|s| clean(s, 100)),
        site_name: Some("YouTube".into()),
        image: Some(
            v["thumbnail_url"]
                .as_str()
                .filter(|t| t.starts_with("https://i.ytimg.com/"))
                .map(str::to_string)
                .unwrap_or_else(|| format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")),
        ),
    }
}

// ---------- X（Twitter）----------
// x.com 的網頁只有「名稱 (@帳號) on X」與圖片，沒有推文內容；推文內容用 X 官方的 oEmbed（publish.x.com，免登入）補上。
// 不在本站頁面載入 X 的嵌入程式（不讓 X 追蹤讀者），卡片一樣由本站提供。

const X_HOSTS: &[&str] = &["x.com", "www.x.com", "mobile.x.com", "twitter.com", "www.twitter.com", "mobile.twitter.com"];

fn x_host(host: &str) -> bool {
    X_HOSTS.contains(&host.trim_end_matches('.'))
}

fn x_status(u: &Url) -> Option<(String, u64)> {
    if !x_host(u.host_str()?) { return None; }
    let mut seg = u.path_segments()?.filter(|s| !s.is_empty());
    let user = seg.next()?;
    if user.is_empty() || user.len() > 15 || !user.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') || seg.next()? != "status" {
        return None;
    }
    let id: u64 = seg.next()?.parse().ok()?;
    (id > 0).then(|| (user.to_owned(), id))
}

fn valid_x_handle(user: &str) -> bool {
    !user.is_empty() && !user.eq_ignore_ascii_case("i") && user.len() <= 15
        && user.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

async fn x_oembed(http: &reqwest::Client, u: &Url, handle: &str, id: u64) -> Outcome {
    let mut api = Url::parse("https://publish.x.com/oembed").expect("固定網址");
    api.query_pairs_mut().append_pair("url", u.as_str())
        .append_pair("omit_script", "1").append_pair("dnt", "true")
        .append_pair("hide_media", "true").append_pair("lang", "en");
    let resp = match http.get(api).header(ACCEPT, "application/json").send().await {
        Ok(resp) => resp,
        Err(e) => return Outcome::Retry(format!("X oEmbed 無法連線：{e}")),
    };
    match resp.status().as_u16() {
        429 => return Outcome::Throttled("X oEmbed 回應 429".into()),
        401 | 403 => return Outcome::Denied("X 不允許嵌入或暫時拒絕預覽服務".into()),
        404 => return Outcome::None("X 貼文已不可用".into()),
        code if !resp.status().is_success() => return Outcome::Retry(format!("X oEmbed 回應 {code}")),
        _ => {}
    }
    let body = match read_limited(resp, 256 * 1024, false).await {
        Ok(body) => body,
        Err(error) => return Outcome::Retry(error),
    };
    let value: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return Outcome::Retry("X oEmbed 的回應不是有效 JSON".into()),
    };
    match x_meta(&value, handle, id) {
        Some(meta) => Outcome::Ok(meta, PreviewImage::default()),
        None => Outcome::None("X 未提供可嵌入的貼文內容".into()),
    }
}

fn x_meta(value: &serde_json::Value, handle: &str, id: u64) -> Option<Meta> {
    let html = value["html"].as_str()?;
    let author = value["author_name"].as_str().and_then(|s| clean(s, 60))?;
    let warning = html.to_ascii_lowercase();
    if value["possibly_sensitive"].as_bool() == Some(true) || warning.contains("age-restricted")
        || warning.contains("may contain sensitive content") || !warning.contains("twitter-tweet") {
        return None;
    }
    let author_handle = value["author_url"].as_str().and_then(|url| {
        let u = Url::parse(url).ok()?;
        if !x_host(u.host_str()?) { return None; }
        let user = u.path().trim_matches('/');
        valid_x_handle(user).then(|| user.to_owned())
    }).or_else(|| valid_x_handle(handle).then(|| handle.to_owned()));
    let title = author_handle.map_or(author.clone(), |handle| format!("{author} (@{handle})"));
    let text = tweet_text(html);
    let site = x_post_time(id, html).map(|time| format!("X・{time}")).unwrap_or_else(|| "X".into());
    Some(Meta { title: Some(title), description: text, site_name: Some(site), image: None })
}

fn x_post_time(id: u64, html: &str) -> Option<String> {
    if id >= 100_000_000_000 {
        let millis = i64::try_from((id >> 22) + 1_288_834_974_657).ok()?;
        let time = DateTime::<Utc>::from_timestamp_millis(millis)?;
        // 太遠的未來視為無效，避免把異常 ID 顯示成發布日期。
        if time > Utc::now() + CDuration::days(1) { return None; }
        let taipei = chrono::FixedOffset::east_opt(8 * 3600)?;
        return Some(time.with_timezone(&taipei).format("%Y/%m/%d %H:%M:%S").to_string());
    }
    static DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r">([A-Z][a-z]+ [0-9]{1,2}, [0-9]{4})</a>\s*</blockquote>").unwrap());
    let date = chrono::NaiveDate::parse_from_str(&DATE.captures(html)?[1], "%B %d, %Y").ok()?;
    Some(date.format("%Y/%m/%d").to_string())
}

/// 只保留 oEmbed 的純文字，保留原段落換行。
fn tweet_text(html: &str) -> Option<String> {
    static P: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<p[^>]*>(.*?)</p>").unwrap());
    static BR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<br\s*/?>").unwrap());
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<[^>]*>").unwrap());
    static PIC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bpic\.(?:twitter|x)\.com/\S+").unwrap());
    let p = P.captures(html)?;
    let br = BR.replace_all(&p[1], "\n");
    let plain = unescape(&TAG.replace_all(&br, ""));
    let plain = PIC.replace_all(&plain, "");
    let text = plain.lines().map(|line| line.split_whitespace().collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join("\n");
    let text: String = text.trim().chars().take(300).collect();
    (!text.is_empty()).then_some(text)
}

/// 讀回應內容；truncate = true 時超過上限就只留前面（網頁只需要開頭的 <head>）
pub(crate) async fn read_limited(mut resp: reqwest::Response, max: usize, truncate: bool) -> std::result::Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        match resp.chunk().await {
            Ok(Some(c)) => {
                if out.len() + c.len() > max {
                    if truncate {
                        out.extend_from_slice(&c[..max - out.len()]);
                        return Ok(out);
                    }
                    return Err("太大".into());
                }
                out.extend_from_slice(&c);
            }
            Ok(None) => return Ok(out),
            Err(e) => return Err(format!("下載中斷：{e}")),
        }
    }
}

fn browser_image_url(u: &Url) -> bool {
    if u.scheme() != "https" || u.port().is_some() || !u.username().is_empty()
        || u.password().is_some() || u.as_str().len() > 1000 {
        return false;
    }
    matches!(u.host(), Some(url::Host::Domain(h))
        if h.trim_end_matches('.').contains('.') && ![".local", ".localhost", ".internal", ".lan"]
            .iter().any(|suffix| h.trim_end_matches('.').ends_with(suffix)))
}

async fn thumbnail(media: &ImageFetcher, u: Url) -> Fetch<(Vec<u8>, u32, u32)> {
    let bytes = match media.bytes(u, IMG_MAX).await {
        Fetch::Ready(bytes) => bytes,
        Fetch::Unavailable => return Fetch::Unavailable,
        Fetch::Retry => return Fetch::Retry,
    };
    let process::Sniffed::Image(kind) = process::sniff(&bytes) else { return Fetch::Unavailable };
    match tokio::task::spawn_blocking(move || process::process(&bytes, kind, &PROFILE)).await {
        Ok(Ok(out)) if out.bytes.len() <= 256 * 1024 => Fetch::Ready((out.bytes, out.width, out.height)),
        _ => Fetch::Unavailable,
    }
}

async fn save(pool: &sqlx::PgPool, id: i64, attempts: i16, legacy: bool, r: Outcome) -> Result<()> {
    if legacy {
        if matches!(&r, Outcome::Throttled(_)) {
            sqlx::query(
                "UPDATE archive.link_previews SET thumbnail_attempts = greatest(0, thumbnail_attempts - 1),
                   next_attempt_at = now() + interval '30 minutes' WHERE id = $1 AND status = 'ok'",
            ).bind(id).execute(pool).await?;
            return Ok(());
        }
        // 舊卡片只補圖片，原有文字和狀態照舊。暫時失敗按既有間隔稍後再試。
        let image = match r {
            Outcome::Ok(_, image) => image,
            Outcome::Retry(_) | Outcome::Denied(_) => PreviewImage { retry: true, ..Default::default() },
            _ => PreviewImage::default(),
        };
        let (bytes, w, h) = match image.thumb {
            Some((image, w, h)) => (Some(image), Some(w as i32), Some(h as i32)),
            None => (None, None, None),
        };
        sqlx::query(
            r"UPDATE archive.link_previews SET
                  thumbnail_checked_at = CASE WHEN $6 THEN NULL ELSE now() END,
                  next_attempt_at = CASE WHEN $6 THEN now() + make_interval(mins => $7) ELSE next_attempt_at END,
                  image = coalesce(image, $2), image_w = coalesce(image_w, $3),
                  image_h = coalesce(image_h, $4), image_url = coalesce(image_url, $5)
                WHERE id=$1 AND status='ok'",
        ).bind(id).bind(bytes).bind(w).bind(h).bind(image.url)
            .bind(image.retry && attempts < MAX_ATTEMPTS).bind(30 * i32::from(attempts))
            .execute(pool).await?;
        return Ok(());
    }
    match r {
        Outcome::Ok(m, image) => {
            let (bytes, w, h) = match image.thumb {
                Some((b, w, h)) => (Some(b), Some(w as i32), Some(h as i32)),
                None => (None, None, None),
            };
            sqlx::query(
                r"UPDATE archive.link_previews SET status = 'ok', title = $2, description = $3, site_name = $4,
                         image = coalesce($5::bytea, image),
                         image_w = CASE WHEN $5::bytea IS NULL THEN image_w ELSE $6 END,
                         image_h = CASE WHEN $5::bytea IS NULL THEN image_h ELSE $7 END,
                         image_url = coalesce($8::text, image_url),
                         fetched_at = now(), last_error = NULL,
                         thumbnail_checked_at = CASE WHEN $9 THEN NULL ELSE now() END,
                         thumbnail_attempts = CASE WHEN $9 THEN 1 ELSE thumbnail_attempts END,
                         next_attempt_at = CASE WHEN $9 THEN now() + interval '30 minutes' ELSE next_attempt_at END
                   WHERE id = $1",
            )
            .bind(id)
            .bind(m.title.map(|s| s.chars().take(300).collect::<String>()))
            .bind(m.description.map(|s| s.chars().take(500).collect::<String>()))
            .bind(m.site_name.map(|s| s.chars().take(100).collect::<String>()))
            .bind(bytes)
            .bind(w)
            .bind(h)
            .bind(image.url)
            .bind(image.retry)
            .execute(pool)
            .await?;
        }
        Outcome::None(e) => {
            sqlx::query("UPDATE archive.link_previews SET status = 'none', last_error = $2, fetched_at = now() WHERE id = $1")
                .bind(id)
                .bind(e.chars().take(300).collect::<String>())
                .execute(pool)
                .await?;
        }
        Outcome::Throttled(e) => {
            sqlx::query(
                "UPDATE archive.link_previews SET last_error = $2, attempts = greatest(0, attempts - 1), next_attempt_at = now() + interval '30 minutes' WHERE id = $1",
            )
            .bind(id)
            .bind(e.chars().take(300).collect::<String>())
            .execute(pool)
            .await?;
        }
        Outcome::Retry(e) | Outcome::Fail(e) | Outcome::Denied(e) => {
            // 抓不到（含 4xx）也再試幾次：有些網站偶爾擋一下
            let give_up = attempts >= MAX_ATTEMPTS;
            sqlx::query(
                r"UPDATE archive.link_previews SET status = CASE WHEN status = 'ok' THEN 'ok' WHEN $2 THEN 'failed' ELSE 'pending' END, last_error = $3,
                         next_attempt_at = now() + make_interval(mins => $4)
                   WHERE id = $1",
            )
            .bind(id)
            .bind(give_up)
            .bind(e.chars().take(300).collect::<String>())
            .bind(30 * i32::from(attempts))
            .execute(pool)
            .await?;
        }
    }
    Ok(())
}

static META: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<meta\s[^>]*>").unwrap());
static ATTR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?is)([a-z:_-]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#).unwrap());
static TITLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<title[^>]*>(.*?)</title>").unwrap());
static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

pub(crate) fn unescape(s: &str) -> String {
    static ENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"&(#x[0-9a-fA-F]{1,6}|#[0-9]{1,7}|[a-zA-Z]{2,8});").unwrap());
    ENT.replace_all(s, |c: &regex::Captures| {
        let e = &c[1];
        let ch = if let Some(h) = e.strip_prefix("#x").or_else(|| e.strip_prefix("#X")) {
            u32::from_str_radix(h, 16).ok().and_then(char::from_u32)
        } else if let Some(d) = e.strip_prefix('#') {
            d.parse().ok().and_then(char::from_u32)
        } else {
            match e {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                _ => None,
            }
        };
        ch.map(String::from).unwrap_or_else(|| c[0].to_string())
    })
    .into_owned()
}

fn clean(s: &str, max: usize) -> Option<String> {
    let t = SPACES.replace_all(&unescape(s), " ").trim().to_string();
    let t: String = t.chars().filter(|c| !c.is_control()).take(max).collect();
    (!t.is_empty()).then_some(t)
}

/// 從網頁讀 Open Graph／Twitter Card／一般 meta 的標題、說明、圖片
pub fn parse(html: &str) -> Meta {
    let head = match html.to_ascii_lowercase().find("</head") {
        Some(i) if html.is_char_boundary(i) => &html[..i],
        _ => html,
    };
    let mut kv: HashMap<String, String> = HashMap::new();
    for tag in META.find_iter(head) {
        // 同一個標籤可能同時有 property="og:image" 與 itemprop="image"：每個名稱都記
        let mut keys: Vec<String> = Vec::new();
        let mut content = None;
        for a in ATTR.captures_iter(tag.as_str()) {
            let name = a[1].to_ascii_lowercase();
            let val = a.get(2).or(a.get(3)).or(a.get(4)).map(|m| m.as_str()).unwrap_or("");
            match name.as_str() {
                "property" | "name" | "itemprop" => keys.push(val.to_ascii_lowercase()),
                "content" => content = Some(val.to_string()),
                _ => {}
            }
        }
        if let Some(c) = content {
            for k in keys {
                kv.entry(k).or_insert_with(|| c.clone());
            }
        }
    }
    let pick = |keys: &[&str], max: usize| keys.iter().find_map(|k| kv.get(*k).and_then(|v| clean(v, max)));
    let title = pick(&["og:title", "twitter:title"], 200)
        .or_else(|| TITLE.captures(head).and_then(|c| clean(&c[1], 200)));
    Meta {
        title,
        description: pick(&["og:description", "twitter:description", "description"], 300),
        site_name: pick(&["og:site_name", "application-name"], 60),
        image: pick(&["og:image:secure_url", "og:image", "og:image:url", "twitter:image", "twitter:image:src"], 1000),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_open_graph() {
        let html = r#"<html><head><title>備用標題</title>
            <meta property="og:title" content="台積電 &amp; 美國廠" />
            <meta name='description' content='一般說明'>
            <meta property="og:image" itemprop="image" content="https://img.example.com/a.jpg">
            <meta property="og:site_name" content="自由時報">
            </head><body><meta property="og:title" content="body 裡的不算"></body></html>"#;
        let m = parse(html);
        assert_eq!(m.title.as_deref(), Some("台積電 & 美國廠"));
        assert_eq!(m.description.as_deref(), Some("一般說明"));
        assert_eq!(m.image.as_deref(), Some("https://img.example.com/a.jpg"));
        assert_eq!(m.site_name.as_deref(), Some("自由時報"));
    }

    #[test]
    fn falls_back_to_title_tag() {
        let m = parse("<head><title>\n  只有 &#21488;灣 標題 </title></head>");
        assert_eq!(m.title.as_deref(), Some("只有 台灣 標題"));
        assert_eq!(m.image, None);
    }

    #[test]
    fn list_matches_subdomains_only() {
        let list = vec!["udn.com".to_string(), "x.com".to_string()];
        assert!(in_list("udn.com", &list));
        assert!(in_list("money.udn.com", &list));
        assert!(!in_list("fakeudn.com", &list));
        assert!(!in_list("box.com", &list));
    }

    #[test]
    fn cooldown_doubles_up_to_six_hours() {
        assert_eq!(cooldown_for(1), Duration::from_secs(600));
        assert_eq!(cooldown_for(2), Duration::from_secs(1200));
        assert_eq!(cooldown_for(4), Duration::from_secs(4800));
        assert_eq!(cooldown_for(6), Duration::from_secs(19200));
        assert_eq!(cooldown_for(7), MAX_COOLDOWN);
        assert_eq!(cooldown_for(40), MAX_COOLDOWN);
    }

    #[test]
    fn youtube_ids() {
        let id = |s: &str| youtube_id(&Url::parse(s).unwrap());
        assert_eq!(id("https://www.youtube.com/watch?v=xmi0_Z7qDe8").as_deref(), Some("xmi0_Z7qDe8"));
        assert_eq!(id("https://youtu.be/xmi0_Z7qDe8?si=abc").as_deref(), Some("xmi0_Z7qDe8"));
        assert_eq!(id("https://m.youtube.com/shorts/xmi0_Z7qDe8").as_deref(), Some("xmi0_Z7qDe8"));
        assert_eq!(id("https://www.youtube.com/live/xmi0_Z7qDe8?feature=share").as_deref(), Some("xmi0_Z7qDe8"));
        assert_eq!(id("https://www.youtube.com/playlist?list=PL123"), None);
        assert_eq!(id("https://www.youtube.com/@channel"), None);
        assert_eq!(id("https://example.com/watch?v=xmi0_Z7qDe8"), None);
        let v = serde_json::json!({"title": "針線緣 第93集 &amp; 預告", "author_name": "三立台劇", "thumbnail_url": "https://i.ytimg.com/vi/xmi0_Z7qDe8/hqdefault.jpg"});
        let m = youtube_meta(&v, "xmi0_Z7qDe8");
        assert_eq!(m.title.as_deref(), Some("針線緣 第93集 & 預告"));
        assert_eq!(m.description.as_deref(), Some("三立台劇"));
        assert_eq!(m.site_name.as_deref(), Some("YouTube"));
        assert_eq!(m.image.as_deref(), Some("https://i.ytimg.com/vi/xmi0_Z7qDe8/hqdefault.jpg"));
    }

    #[test]
    fn x_tweets() {
        let u = Url::parse("https://x.com/wstcg/status/2135300808392470935?s=20").unwrap();
        assert_eq!(x_status(&u), Some(("wstcg".into(), 2135300808392470935)));
        assert!(x_status(&Url::parse("https://x.com/wstcg").unwrap()).is_none());
        assert!(x_status(&Url::parse("https://notx.com/a/status/1").unwrap()).is_none());
        let html = r##"<blockquote class="twitter-tweet"><p>新卡公開<br><br>內容 <a href="https://t.co/x">https://t.co/x</a> pic.twitter.com/AbC</p>&mdash; 公式 <a href="#">December 9, 2009</a></blockquote>"##;
        let data = serde_json::json!({"author_name":"公式","author_url":"https://x.com/wstcg","html":html});
        let m = x_meta(&data, "i", 2135300808392470935).unwrap();
        assert_eq!(m.title.as_deref(), Some("公式 (@wstcg)"));
        assert_eq!(m.description.as_deref(), Some("新卡公開\n\n內容 https://t.co/x"));
        assert_eq!(m.site_name.as_deref(), Some("X・2026/12/22 17:05:59"));
        assert!(m.image.is_none());
        let media = serde_json::json!({"author_name":"Block","author_url":"https://x.com/block","html":"<blockquote class=twitter-tweet><p>pic.x.com/a</p></blockquote>"});
        let media_meta = x_meta(&media, "i", 20).unwrap();
        assert_eq!(media_meta.title.as_deref(), Some("Block (@block)"));
        assert!(media_meta.description.is_none());
        assert_eq!(x_post_time(20, html).as_deref(), Some("2009/12/09"));
        assert!(x_meta(&serde_json::json!({"author_name":"公式","html":html,"possibly_sensitive":true}), "wstcg", 20).is_none());
    }

    #[test]
    fn host_list() {
        assert_eq!(hosts("ltn.com.tw, *.udn.com\nfoo"), vec!["ltn.com.tw", "udn.com"]);
    }
}

#[tokio::test]
async fn current_preview_policy_applies_before_network() {
    let list = hosts("news.example");
    let outside = Url::parse("https://other.example/").unwrap();
    assert!(eligible(&outside, true, &list, &[]));
    assert!(!eligible(&outside, false, &list, &[]));
    assert!(!in_list(outside.host_str().unwrap(), &list));
    let http = client().unwrap();
    let media = ImageFetcher::new().unwrap();
    for h in ["i.imgur.com.", "m.imgur.io", "127.0.0.1", "[::1]"] {
        let u = Url::parse(&format!("https://{h}/image")).unwrap();
        assert!(!eligible(&u, true, &list, &[]));
        assert!(matches!(fetch_page(&http, u.clone()).await, Err(Outcome::None(_))));
        assert!(matches!(thumbnail(&media, u).await, Fetch::Unavailable));
    }
}

#[tokio::test]
async fn claims_previews_across_hosts_and_queue_ages() -> Result<()> {
    let Ok(url) = std::env::var("PINTT_TEST_DB") else { return Ok(()) };
    let pool = sqlx::PgPool::connect(&url).await?;
    let mut tx = pool.begin().await?;
    anyhow::ensure!(
        sqlx::query_scalar::<_, bool>("SELECT to_regclass('meta.test_database') IS NOT NULL")
            .fetch_one(&mut *tx).await?,
        "只接受隔離的測試資料庫",
    );
    // 測試資料在同一筆交易產生，結束時回滾。
    sqlx::query(
        "INSERT INTO archive.link_previews(url,host,discovered_at,next_attempt_at)
         SELECT 'https://' || host || '/claim-test/' || n, host,
                now() - n * interval '1 minute', '-infinity'
         FROM unnest(ARRAY['youtu.be','tw.youtube.com','other.example','visible.example','paused.example']) host
         CROSS JOIN generate_series(1,40) n",
    ).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO archive.link_previews(url,host,discovered_at,next_attempt_at)
                 VALUES ('https://i.imgur.com/fixture', 'i.imgur.com', now(), '-infinity')")
        .execute(&mut *tx).await?;
    sqlx::raw_sql("
        INSERT INTO archive.boards(name) VALUES ('TestPreviewClaims');
        INSERT INTO archive.articles(board_id,ptt_id,index_title,index_author,posted_ts)
        SELECT id,'M.1797922512.A.0FF','fixture','tester',now() FROM archive.boards WHERE name='TestPreviewClaims';
        INSERT INTO archive.article_links(article_id,url)
        SELECT a.id,u.url FROM archive.articles a
        CROSS JOIN (VALUES ('https://visible.example/claim-test/1'),('https://short.example/good'),('https://short.example/bad')) u(url)
        WHERE a.ptt_id='M.1797922512.A.0FF';
        INSERT INTO archive.short_links(url,host,status,final_url) VALUES
            ('https://short.example/good','short.example','ok','https://visible.example/claim-test/2'),
            ('https://short.example/bad','short.example','failed','https://visible.example/claim-test/3');
    ").execute(&mut *tx).await?;
    for (oldest_first, expected) in [(false, 1..=4), (true, 37..=40)] {
        sqlx::query("SAVEPOINT before_claim").execute(&mut *tx).await?;
        let jobs: Vec<Claimed> = sqlx::query_as(CLAIM_PREVIEWS)
            .bind(&["paused.example"][..]).bind(YOUTUBE_HOSTS).bind(oldest_first).bind(X_HOSTS).bind(false).bind(&[] as &[i64])
            .fetch_all(&mut *tx).await?;
        assert_eq!(jobs.len(), 8);
        assert_eq!(jobs.iter().filter(|job| job.2 == "other.example").count(), 4);
        assert!(!jobs.iter().any(|job| is_youtube_host(&job.2)));
        assert!(!jobs.iter().any(|job| job.2 == "paused.example"));
        let mut ages: Vec<i32> = jobs.iter().filter(|job| job.2 == "visible.example")
            .map(|job| job.1.rsplit('/').next().unwrap().parse().unwrap())
            .collect();
        ages.sort_unstable();
        assert_eq!(ages, expected.collect::<Vec<_>>());
        let with_image = jobs.iter().filter(|job| job.4).map(|job| job.1.as_str()).collect::<std::collections::HashSet<_>>();
        let expected_images = if oldest_first { vec![] } else {
            vec!["https://visible.example/claim-test/1", "https://visible.example/claim-test/2"]
        };
        assert_eq!(with_image, expected_images.into_iter().collect());

        sqlx::query("ROLLBACK TO SAVEPOINT before_claim").execute(&mut *tx).await?;
    }
    let finished = sqlx::query(FINISH_MEDIA_PREVIEWS).bind(YOUTUBE_HOSTS)
        .execute(&mut *tx).await?.rows_affected();
    assert_eq!(finished, 81);
    let pending: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM archive.link_previews WHERE status = 'pending' AND host = 'visible.example'",
    ).fetch_one(&mut *tx).await?;
    assert_eq!(pending, 40);
    sqlx::raw_sql("
        INSERT INTO archive.link_previews(url, host, status, discovered_at, next_attempt_at, image_url, thumbnail_attempts)
        VALUES ('https://visible.example/legacy-new', 'visible.example', 'ok', now(), '-infinity', NULL, 0),
               ('https://visible.example/legacy-retry', 'visible.example', 'ok', now() - interval '1 day', '-infinity', 'https://cdn.example/preview.webp', 1),
               ('https://visible.example/legacy-public', 'visible.example', 'ok', now() - interval '2 days', '-infinity', NULL, 0),
               ('https://x.com/post', 'x.com', 'ok', now() + interval '1 minute', '-infinity', NULL, 0);
        UPDATE archive.articles SET state='public', net_push=20, latest_body='fixture'
          WHERE ptt_id='M.1797922512.A.0FF';
        INSERT INTO archive.article_links(article_id,url)
          SELECT id,'https://visible.example/legacy-public' FROM archive.articles WHERE ptt_id='M.1797922512.A.0FF';
        INSERT INTO archive.link_previews(url,host,next_attempt_at)
          SELECT 'https://busy-'||n||'.example/a','busy-'||n||'.example','-infinity' FROM generate_series(1,50) n;
        SET LOCAL ROLE pintt_imager;
    ").execute(&mut *tx).await?;
    let priority: Vec<i64> = sqlx::query_scalar(PUBLIC_MISSING)
        .bind(X_HOSTS).bind(YOUTUBE_HOSTS).fetch_all(&mut *tx).await?;
    let jobs: Vec<Claimed> = sqlx::query_as(CLAIM_PREVIEWS)
        .bind(&[] as &[&str]).bind(YOUTUBE_HOSTS).bind(false).bind(X_HOSTS).bind(true).bind(&priority)
        .fetch_all(&mut *tx).await?;
    assert_eq!(jobs.len(), 30);
    let old: Vec<_> = jobs.iter().filter(|job| job.5).collect();
    assert_eq!(old.len(), 1);
    assert_eq!(old[0].1, "https://visible.example/legacy-public");
    assert!(priority.contains(&old[0].0));

    let jobs: Vec<Claimed> = sqlx::query_as(CLAIM_PREVIEWS)
        .bind(&[] as &[&str]).bind(YOUTUBE_HOSTS).bind(true).bind(X_HOSTS).bind(true).bind(&priority)
        .fetch_all(&mut *tx).await?;
    let old: Vec<_> = jobs.iter().filter(|job| job.5).collect();
    assert_eq!(old.len(), 1);
    assert_eq!(old[0].1, "https://visible.example/legacy-retry");
    assert_eq!(old[0].6.as_deref(), Some("https://cdn.example/preview.webp"));
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn cooldown_does_not_consume_a_waiting_page_attempt() -> Result<()> {
    let Ok(url) = std::env::var("PINTT_TEST_DB") else { return Ok(()) };
    let pool = sqlx::PgPool::connect(&url).await?;
    anyhow::ensure!(
        sqlx::query_scalar::<_, bool>("SELECT to_regclass('meta.test_database') IS NOT NULL").fetch_one(&pool).await?,
        "只接受隔離的測試資料庫",
    );
    let raw = "https://cooldown.example/link-preview-fixture";
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO archive.link_previews(url,host,status,attempts) VALUES ($1,'cooldown.example','pending',1) RETURNING id",
    ).bind(raw).fetch_one(&pool).await?;
    let media = ImageFetcher::new()?;
    media.cool_for_test("cooldown.example").await;
    let outcome = fetch_preview(&client()?, &media, raw, true).await;
    let throttled = matches!(&outcome, Outcome::Throttled(_));
    save(&pool, id, 1, false, outcome).await?;
    let state: (String, i16, bool) = sqlx::query_as(
        "SELECT status::text,attempts,next_attempt_at>now() FROM archive.link_previews WHERE id=$1",
    ).bind(id).fetch_one(&pool).await?;
    sqlx::query("DELETE FROM archive.link_previews WHERE id=$1").bind(id).execute(&pool).await?;
    assert!(throttled);
    assert_eq!(state, ("pending".into(), 0, true));
    Ok(())
}
