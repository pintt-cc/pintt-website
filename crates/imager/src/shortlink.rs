//! 縮網址還原：文章裡縮網址服務（網站設定 links.shorteners）的連結，查出實際指向的網址存下來。
//! 縮網址服務常常停止營運（goo.gl）或連結被回收，先存下來，之後還查得到原本指向哪裡；
//! 文章頁也能在連結旁邊顯示目的網域，讀者點之前就知道會連去哪裡。
//!
//! - 只讀縮網址服務的轉址回應（HEAD，不支援才用 GET），不連目的網站、不下載目的網頁
//! - 縮網址轉到另一個縮網址就繼續查，最多 5 層；只連公網位址（同抓圖的防護）、只接受 http/https
//! - 回 200 的（要密碼、用 JavaScript 跳轉的中間頁）只看開頭 64 KB 有沒有 <meta http-equiv="refresh">，沒有就標記還原不了、不重試
//! - 每個網域至少間隔 3 秒；每個縮網址只還原一次

use crate::{preview, Ctx};
use anyhow::Result;
use chrono::{DateTime, Duration as CDuration, Utc};
use regex::Regex;
use reqwest::header::{ACCEPT, LOCATION};
use reqwest::{redirect, StatusCode};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tracing::{info, warn};
use url::Url;

const UA: &str = "pintt-mirror/0.1 (+https://pintt.cc)";
const HOST_GAP: Duration = Duration::from_secs(3);
const MAX_HOPS: usize = 5;
const MAX_ATTEMPTS: i16 = 3;
const PAGE_MAX: usize = 64 * 1024;
const URL_MAX: usize = 2000;

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent(UA)
        .no_proxy()
        // 自己一層一層跟：每一層都要檢查，而且不連目的網站
        .redirect(redirect::Policy::none())
        .dns_resolver(Arc::new(crate::net::PublicOnlyResolver))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()?)
}

/// 主機是否屬於清單裡的網域（含子網域）
pub fn in_list(host: &str, list: &[String]) -> bool {
    let h = host.to_ascii_lowercase();
    list.iter().any(|d| h == *d || h.strip_suffix(d.as_str()).is_some_and(|p| p.ends_with('.')))
}

pub async fn run(ctx: &Ctx) {
    let http = match client() {
        Ok(c) => c,
        Err(e) => {
            warn!(error = %e, "縮網址：建立連線失敗，停用");
            return std::future::pending().await;
        }
    };
    // 啟動時只補掃最近一天（之前的在上次執行時就掃過了；每次重啟都掃全部要好幾分鐘，期間佔滿資料庫連線）。
    // 執行中改了縮網址清單才掃全部（舊文章的縮網址也要還原）
    let mut since: DateTime<Utc> = Utc::now() - chrono::Duration::days(1);
    let mut booted = false;
    let mut last_hit: HashMap<String, Instant> = HashMap::new();
    let mut last_list: Vec<String> = Vec::new();
    let mut last_enqueue: Option<Instant> = None;
    loop {
        let (enabled, list) = {
            let s = ctx.live.get();
            (s.bool("links.shortlinks_enabled"), preview::hosts(s.text("links.shorteners")))
        };
        if !enabled || list.is_empty() {
            tokio::time::sleep(Duration::from_secs(60)).await;
            continue;
        }
        if list != last_list {
            if booted {
                since = DateTime::<Utc>::UNIX_EPOCH;
            }
            booted = true;
            last_list = list.clone();
            last_enqueue = None;
        }
        if last_enqueue.is_none_or(|t| t.elapsed() >= Duration::from_secs(60)) {
            last_enqueue = Some(Instant::now());
            match enqueue(ctx, since, &list).await {
                Ok((n, next)) => {
                    since = next;
                    if n > 0 {
                        info!(n, "縮網址：新連結排入");
                    }
                }
                Err(e) => warn!(error = %e, "縮網址：排入失敗"),
            }
        }
        let jobs: Vec<(i64, String, String, i16)> = match sqlx::query_as(
            r"UPDATE archive.short_links SET next_attempt_at = now() + interval '15 minutes'
               WHERE id IN (SELECT id FROM archive.short_links
                             WHERE status = 'pending' AND next_attempt_at <= now()
                             ORDER BY discovered_at DESC, id DESC LIMIT 10 FOR UPDATE SKIP LOCKED)
              RETURNING id, url, host, attempts",
        )
        .fetch_all(&ctx.pool)
        .await
        {
            Ok(j) => j,
            Err(e) => {
                warn!(error = %e, "縮網址：領取失敗");
                Vec::new()
            }
        };
        if jobs.is_empty() {
            tokio::time::sleep(Duration::from_secs(30)).await;
            continue;
        }
        for (id, url, host, attempts) in jobs {
            let r = resolve(&http, &url, &list, &mut last_hit, &host).await;
            if let Err(e) = save(ctx, id, attempts, r).await {
                warn!(error = %e, %url, "縮網址：儲存失敗");
            }
        }
    }
}

async fn enqueue(ctx: &Ctx, since: DateTime<Utc>, list: &[String]) -> Result<(u64, DateTime<Utc>)> {
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()").fetch_one(&ctx.pool).await?;
    let n = sqlx::query(
        r"INSERT INTO archive.short_links (url, host)
          SELECT DISTINCT ON (x.url) x.url, x.host FROM (
            SELECT l.url, lower(substring(l.url FROM '^https?://([^/:?#@\\]+)/[^/?#]')) AS host
              FROM archive.article_links l
             WHERE l.first_seen_at >= $1 AND length(l.url) <= 500) x
           WHERE x.host IS NOT NULL
             AND EXISTS (SELECT 1 FROM unnest($2::text[]) d WHERE x.host = d OR x.host LIKE '%.' || d)
          ON CONFLICT (url) DO NOTHING",
    )
    .bind(since)
    .bind(list)
    .execute(&ctx.pool)
    .await?
    .rows_affected();
    Ok((n, now - CDuration::minutes(10)))
}

#[derive(Debug, PartialEq)]
enum Outcome {
    Ok(String),
    /// 縮網址已失效（404／410）
    Gone(String),
    /// 稍後再試（連線失敗、429、5xx）
    Retry(String),
    /// 還原不了（中間頁、要密碼、轉到奇怪的地方），不再重試
    Fail(String),
}

fn short(s: &str) -> String {
    s.chars().take(200).collect()
}

async fn resolve(
    http: &reqwest::Client,
    start: &str,
    list: &[String],
    last_hit: &mut HashMap<String, Instant>,
    first_host: &str,
) -> Outcome {
    let Ok(mut url) = Url::parse(start) else { return Outcome::Fail("網址格式錯誤".into()) };
    let mut host = first_host.to_string();
    for _ in 0..MAX_HOPS {
        if !crate::net::direct_host(&url) || !matches!(url.scheme(), "http" | "https") || url.port().is_some() {
            return Outcome::Fail(format!("不查這種網址：{}", short(url.as_str())));
        }
        if let Some(t) = last_hit.get(&host) {
            let wait = HOST_GAP.saturating_sub(t.elapsed());
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
        }
        last_hit.insert(host.clone(), Instant::now());
        let next = match step(http, &url).await {
            Step::Redirect(loc) => loc,
            Step::Done(o) => return o,
        };
        let Ok(next) = url.join(&next) else { return Outcome::Fail(format!("轉址網址不合法：{}", short(&next))) };
        if !matches!(next.scheme(), "http" | "https") || next.host_str().is_none() {
            return Outcome::Fail(format!("轉到不是網頁的網址：{}", short(next.as_str())));
        }
        if next.as_str().len() > URL_MAX {
            return Outcome::Fail("實際網址太長".into());
        }
        let nh = next.host_str().unwrap_or("").to_ascii_lowercase();
        if !in_list(&nh, list) {
            // 到了縮網址服務以外的網站：就是實際網址（不連過去）
            return Outcome::Ok(unwrap_known(next).into());
        }
        url = next;
        host = nh;
    }
    Outcome::Fail("轉址次數過多".into())
}

enum Step {
    Redirect(String),
    Done(Outcome),
}

/// 問一層：HEAD 拿轉址；不支援 HEAD 或回 200 的改用 GET，看開頭有沒有 meta refresh 或中間頁寫的目標網址
async fn step(http: &reqwest::Client, url: &Url) -> Step {
    let head = match http.head(url.clone()).send().await {
        Ok(r) => r,
        Err(e) => return Step::Done(Outcome::Retry(format!("連線失敗：{e}"))),
    };
    if let Some(s) = redirect_or_status(&head) {
        return s;
    }
    let resp = match http.get(url.clone()).header(ACCEPT, "text/html;q=0.9,*/*;q=0.1").send().await {
        Ok(r) => r,
        Err(e) => return Step::Done(Outcome::Retry(format!("連線失敗：{e}"))),
    };
    if let Some(s) = redirect_or_status(&resp) {
        return s;
    }
    let status = resp.status();
    if !status.is_success() {
        return Step::Done(Outcome::Fail(format!("HTTP {status}")));
    }
    let mut resp = resp;
    let mut page = Vec::new();
    while page.len() < PAGE_MAX {
        match resp.chunk().await {
            Ok(Some(c)) => page.extend_from_slice(&c[..c.len().min(PAGE_MAX - page.len())]),
            Ok(None) => break,
            Err(e) => return Step::Done(Outcome::Retry(format!("下載中斷：{e}"))),
        }
    }
    let html = String::from_utf8_lossy(&page);
    match meta_refresh(&html).or_else(|| hidden_target(&html)) {
        Some(u) => Step::Redirect(u),
        None => Step::Done(Outcome::Fail("沒有轉址（可能要密碼、廣告頁或用 JavaScript 跳轉）".into())),
    }
}

/// 3xx → 轉址；404/410 → 失效；429/5xx → 重試；其他交給呼叫端（200 等）
fn redirect_or_status(resp: &reqwest::Response) -> Option<Step> {
    let status = resp.status();
    if status.is_redirection() {
        let loc = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()).unwrap_or("").trim().to_string();
        return Some(if loc.is_empty() {
            Step::Done(Outcome::Fail(format!("HTTP {status} 沒有轉址目標")))
        } else {
            Step::Redirect(loc)
        });
    }
    if matches!(status, StatusCode::NOT_FOUND | StatusCode::GONE) {
        return Some(Step::Done(Outcome::Gone(format!("HTTP {status}"))));
    }
    if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        return Some(Step::Done(Outcome::Retry(format!("HTTP {status}"))));
    }
    None
}

static REFRESH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<meta\s[^>]*http-equiv\s*=\s*["']?refresh["']?[^>]*>"#).unwrap()
});
static REFRESH_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?is)content\s*=\s*["']?\s*\d*\s*;?\s*url\s*=\s*['"]?([^"'>\s]+)"#).unwrap());

static TARGET_INPUT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?is)<input\s[^>]*\bid\s*=\s*["']target["'][^>]*>"#).unwrap());
static VALUE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?is)\bvalue\s*=\s*["']([^"']+)["']"#).unwrap());

/// 中間頁（reurl.cc）用 JavaScript 跳轉，目標寫在 <input type="hidden" id="target" value="…">
fn hidden_target(html: &str) -> Option<String> {
    let tag = TARGET_INPUT.find(html)?;
    let v = preview::unescape(VALUE.captures(tag.as_str())?[1].trim());
    (v.starts_with("https://") || v.starts_with("http://")).then_some(v)
}

/// 實際網址是常見的「確認頁」時，換成它要去的地方（PTT 的滿 18 歲確認頁 → 文章網址）
fn unwrap_known(u: Url) -> Url {
    if matches!(u.host_str(), Some("www.ptt.cc" | "ptt.cc")) && u.path() == "/ask/over18" {
        if let Some((_, from)) = u.query_pairs().find(|(k, _)| k == "from") {
            if from.starts_with("/bbs/") {
                if let Ok(t) = Url::parse("https://www.ptt.cc").and_then(|b| b.join(&from)) {
                    return t;
                }
            }
        }
    }
    u
}

/// <meta http-equiv="refresh" content="0; url=…"> 的網址
fn meta_refresh(html: &str) -> Option<String> {
    let tag = REFRESH.find(html)?;
    let u = REFRESH_URL.captures(tag.as_str())?;
    Some(preview::unescape(&u[1]))
}

async fn save(ctx: &Ctx, id: i64, attempts: i16, r: Outcome) -> Result<()> {
    match r {
        Outcome::Ok(final_url) => {
            sqlx::query(
                r"UPDATE archive.short_links SET status = 'ok', final_url = $2, resolved_at = now(), last_error = NULL,
                         attempts = attempts + 1
                   WHERE id = $1",
            )
            .bind(id)
            .bind(final_url)
            .execute(&ctx.pool)
            .await?;
        }
        Outcome::Gone(_) | Outcome::Fail(_) => {
            // 失效／還原不了：不再重試
            let (status, e) = match r {
                Outcome::Gone(e) => ("gone", e),
                Outcome::Fail(e) => ("failed", e),
                _ => unreachable!(),
            };
            sqlx::query(
                r"UPDATE archive.short_links SET status = $2, last_error = $3, resolved_at = now(), attempts = attempts + 1
                   WHERE id = $1",
            )
            .bind(id)
            .bind(status)
            .bind(short(&e))
            .execute(&ctx.pool)
            .await?;
        }
        Outcome::Retry(e) => {
            let give_up = attempts + 1 >= MAX_ATTEMPTS;
            sqlx::query(
                r"UPDATE archive.short_links SET status = CASE WHEN $2 THEN 'failed' ELSE 'pending' END, last_error = $3,
                         attempts = attempts + 1, next_attempt_at = now() + make_interval(mins => $4)
                   WHERE id = $1",
            )
            .bind(id)
            .bind(give_up)
            .bind(short(&e))
            .bind(30 * (attempts as i32 + 1))
            .execute(&ctx.pool)
            .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortener_hosts() {
        let list = preview::hosts("reurl.cc, goo.gl, bit.ly");
        assert!(in_list("reurl.cc", &list));
        assert!(in_list("maps.app.goo.gl", &list));
        assert!(in_list("BIT.LY", &list));
        assert!(!in_list("notreurl.cc", &list));
        assert!(!in_list("youtu.be", &list));
    }

    #[test]
    fn reads_meta_refresh() {
        assert_eq!(
            meta_refresh(r#"<head><META HTTP-EQUIV="refresh" CONTENT="0;URL='https://example.com/a?x=1&amp;y=2'"></head>"#).as_deref(),
            Some("https://example.com/a?x=1&y=2")
        );
        assert_eq!(
            meta_refresh(r#"<meta content="0; url=https://news.ltn.com.tw/1" http-equiv="refresh">"#).as_deref(),
            Some("https://news.ltn.com.tw/1")
        );
        assert_eq!(meta_refresh(r#"<meta http-equiv="content-type" content="text/html">"#), None);
    }

    #[test]
    fn reads_interstitial_target() {
        let html = r#"<body><input type="hidden" id="target" name="target" value="https://cn.nytimes.com/a/?x=1&amp;y=2"></body>"#;
        assert_eq!(hidden_target(html).as_deref(), Some("https://cn.nytimes.com/a/?x=1&y=2"));
        assert_eq!(hidden_target(r#"<input id="target" value="javascript:alert(1)">"#), None);
        assert_eq!(hidden_target(r#"<input id="q" value="https://x.com">"#), None);
    }

    #[test]
    fn unwraps_ptt_over18() {
        let u = Url::parse("https://www.ptt.cc/ask/over18?from=%2Fbbs%2FGossiping%2FM.1768407536.A.A61.html").unwrap();
        assert_eq!(unwrap_known(u).as_str(), "https://www.ptt.cc/bbs/Gossiping/M.1768407536.A.A61.html");
        let u = Url::parse("https://www.ptt.cc/ask/over18?from=https://evil.example/").unwrap();
        assert_eq!(unwrap_known(u.clone()), u);
    }
}
