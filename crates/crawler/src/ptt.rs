//! 抓取與解析 www.ptt.cc 網頁版。
//!
//! 抓取禮儀：全程序共用一個節流器，兩次請求至少間隔 1～1.5 秒；
//! 遇到 429／5xx／網路錯誤指數退避（30 秒起，最長 10 分鐘）。

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use regex::Regex;
use scraper::{ElementRef, Html, Node, Selector};
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const UA: &str = "pintt-mirror/0.1 (+https://pintt.cc)";
const BASE: &str = "https://www.ptt.cc";
/// 禮貌底線：不管設定怎麼調，兩次請求至少間隔 1 秒
const MIN_GAP_MS: u64 = 1000;
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_ATTEMPTS: u32 = 5;

/// 這一頁被對方拒絕（轉址、429 以外的 4xx、連續 500）：馬上重試同一頁多半沒用，由呼叫端決定怎麼退避。
/// 重試用完的暫時性錯誤（429、5xx、連線）不是這個型別。
#[derive(Debug)]
pub struct Rejected(pub String);

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Rejected {}

pub enum Fetched {
    Ok(String),
    NotFound,
}

pub struct Client {
    http: reqwest::Client,
    base: &'static str,
    last: Mutex<Instant>,
    gap_ms: std::sync::atomic::AtomicU64,
}

/// 補舊文用的其他來源（和 PTT 分開節流，各自的間隔互不影響）。
pub const PTTWEB_BASE: &str = "https://www.pttweb.cc";
pub const PTTBEST_BASE: &str = "https://www.ptt.best";
pub const MOPTT_BASE: &str = "https://moptt.tw";

impl Client {
    pub fn new() -> Result<Self> {
        Self::with_base(BASE)
    }

    #[cfg(test)]
    pub(crate) fn for_test(base: &'static str) -> Result<Self> {
        assert!(base.starts_with("http://127.0.0.1:"));
        let mut client = Self::with_base(base)?;
        client.http = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(5)).build()?;
        Ok(client)
    }

    /// 同樣的抓取禮儀（UA、節流、退避、大小上限、只接受看板路徑），換一個網站
    pub fn with_base(base: &'static str) -> Result<Self> {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::COOKIE, "over18=1".parse()?);
        let http = reqwest::Client::builder()
            .user_agent(UA)
            .default_headers(headers)
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            http,
            base,
            last: Mutex::new(Instant::now() - Duration::from_millis(MIN_GAP_MS)),
            gap_ms: std::sync::atomic::AtomicU64::new(MIN_GAP_MS),
        })
    }

    /// 依網站設定調整請求間隔（低於 1 秒一律以 1 秒計）
    pub fn set_gap_ms(&self, ms: u64) {
        self.gap_ms.store(ms.max(MIN_GAP_MS), std::sync::atomic::Ordering::Relaxed);
    }

    async fn pace(&self) {
        let mut last = self.last.lock().await;
        let base = self.gap_ms.load(std::sync::atomic::Ordering::Relaxed).max(MIN_GAP_MS);
        let gap = Duration::from_millis(base);
        let elapsed = last.elapsed();
        if elapsed < gap {
            tokio::time::sleep(gap - elapsed).await;
        }
        *last = Instant::now();
    }

    /// 只接受 `/bbs/`、分類看板 `/cls/<數字>` 與 moptt 文章 `/p/<看板>.<文章代碼>`，避免被拿來連到其他地方。
    pub async fn get(&self, path: &str) -> Result<Fetched> {
        let cls = path.strip_prefix("/cls/").is_some_and(|n| !n.is_empty() && n.len() <= 6 && n.bytes().all(|c| c.is_ascii_digit()));
        let moptt_p = path.strip_prefix("/p/").is_some_and(|s| !s.is_empty() && !s.contains('/') && !s.contains('?') && !s.contains('#'));
        if !(path.starts_with("/bbs/") || cls || moptt_p) || path.contains("..") {
            bail!("拒絕非看板路徑：{path}");
        }
        let url = format!("{}{path}", self.base);
        let mut backoff = Duration::from_secs(30);
        let mut err500 = 0u32;
        for attempt in 1..=MAX_ATTEMPTS {
            self.pace().await;
            match self.http.get(&url).send().await {
                Ok(resp) => {
                    let status = resp.status();
                    if status.is_success() {
                        let bytes = resp.bytes().await?;
                        if bytes.len() > MAX_BODY_BYTES {
                            bail!("回應過大：{path}");
                        }
                        return Ok(Fetched::Ok(String::from_utf8_lossy(&bytes).into_owned()));
                    }
                    if status == reqwest::StatusCode::NOT_FOUND {
                        return Ok(Fetched::NotFound);
                    }
                    if status.is_redirection() || (status.is_client_error() && status.as_u16() != 429) {
                        return Err(Rejected(format!("{path} 回應 {status}")).into());
                    }
                    // PTT 網頁版偶爾對特定損毀文章永久回 500：最多快速重試 1 次（5 秒），不原地卡死整條佇列 7.5 分鐘
                    if status == reqwest::StatusCode::INTERNAL_SERVER_ERROR {
                        err500 += 1;
                        if err500 >= 2 {
                            return Err(Rejected(format!("{path} 連續回應 {status}")).into());
                        }
                        tracing::warn!(%path, %status, attempt, "單頁 500，5 秒後快速重試一次");
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        continue;
                    }
                    tracing::warn!(%path, %status, attempt, "暫時性錯誤，稍後重試");
                }
                Err(e) => tracing::warn!(%path, error = %e, attempt, "連線錯誤，稍後重試"),
            }
            if attempt < MAX_ATTEMPTS {
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(600));
            }
        }
        bail!("放棄抓取 {path}")
    }
}

// ---------- 解析 ----------

fn sel(s: &str) -> Selector {
    Selector::parse(s).expect("selector")
}

static S_CONTAINER: LazyLock<Selector> = LazyLock::new(|| sel("div.r-list-container"));
static S_TITLE_A: LazyLock<Selector> = LazyLock::new(|| sel("div.title > a"));
static S_AUTHOR: LazyLock<Selector> = LazyLock::new(|| sel("div.meta > div.author"));
static S_NREC: LazyLock<Selector> = LazyLock::new(|| sel("div.nrec"));
static S_PAGING: LazyLock<Selector> = LazyLock::new(|| sel("div.btn-group-paging > a"));
static S_MAIN: LazyLock<Selector> = LazyLock::new(|| sel("#main-content"));
static S_META_TAG: LazyLock<Selector> = LazyLock::new(|| sel("span.article-meta-tag"));
static S_META_VAL: LazyLock<Selector> = LazyLock::new(|| sel("span.article-meta-value"));
static S_LINK: LazyLock<Selector> = LazyLock::new(|| sel("a[href]"));
static S_PUSH_TAG: LazyLock<Selector> = LazyLock::new(|| sel("span.push-tag"));
static S_PUSH_USER: LazyLock<Selector> = LazyLock::new(|| sel("span.push-userid"));
static S_PUSH_CONTENT: LazyLock<Selector> = LazyLock::new(|| sel("span.push-content"));
static S_PUSH_IPDT: LazyLock<Selector> = LazyLock::new(|| sel("span.push-ipdatetime"));

static RE_ARTICLE_HREF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/bbs/([A-Za-z0-9_-]+)/(M\.(\d{9,11})\.A\.[0-9A-F]{3})\.html$").unwrap());
static RE_PAGE_HREF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/bbs/[A-Za-z0-9_-]+/index\d+\.html$").unwrap());
static RE_BOARD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{1,32}$").unwrap());
/// 只在系統行（「※ 」開頭的發信站、編輯、轉錄，舊格式的「◆ From:」）裡遮蔽 IP，內文裡使用者自己寫的數字不動。
static RE_SYS_IP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(\d{1,3}(?:\.\d{1,3}){3})\b").unwrap());
static RE_PUSH_IPDT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:(\d{1,3}(?:\.\d{1,3}){3})\s+)?(.*?)\s*$").unwrap());

fn text_of(e: ElementRef) -> String {
    e.text().collect::<String>().trim().to_string()
}

pub fn valid_board(name: &str) -> bool {
    RE_BOARD.is_match(name)
}

pub fn index_path(board: &str) -> String {
    format!("/bbs/{board}/index.html")
}

pub fn article_path(board: &str, ptt_id: &str) -> String {
    format!("/bbs/{board}/{ptt_id}.html")
}

/// 文章 ID 的 `M.<unix 秒>.A.xxx` 就是發文時間。
pub fn id_timestamp(ptt_id: &str) -> Option<DateTime<Utc>> {
    let secs: i64 = ptt_id.strip_prefix("M.")?.split('.').next()?.parse().ok()?;
    DateTime::from_timestamp(secs, 0)
}

#[derive(Debug, Clone)]
pub struct IndexEntry {
    /// 文章所在的看板（ALLPOST 的連結直接指向原看板）
    pub board: String,
    pub ptt_id: String,
    pub title: String,
    pub author: String,
    /// 列表上的推文數（淨推文；「爆」= 100、「X1」= -10、「XX」= -100）
    pub nrec: Option<i32>,
}

/// 看板列表的推文數欄：空白 = 0、數字、「爆」（100 以上）、「X1」～「X9」（-10～-90）、「XX」（-100 以下）
pub fn parse_nrec(s: &str) -> Option<i32> {
    let t = s.trim();
    match t {
        "" => Some(0),
        "爆" => Some(100),
        "XX" => Some(-100),
        _ => {
            if let Some(d) = t.strip_prefix('X') {
                d.parse::<i32>().ok().filter(|n| (1..=9).contains(n)).map(|n| -10 * n)
            } else {
                t.parse::<i32>().ok().filter(|n| (0..=99).contains(n))
            }
        }
    }
}

#[derive(Debug)]
pub struct IndexPage {
    pub has_listing: bool,
    /// 由舊到新，不含置底文。
    pub entries: Vec<IndexEntry>,
    pub prev_path: Option<String>,
}

// ---------- 刪除原因（看板列表上的標記） ----------

static S_MARK: LazyLock<Selector> = LazyLock::new(|| sel("div.meta > div.mark"));
static S_TITLE: LazyLock<Selector> = LazyLock::new(|| sel("div.title"));
static RE_SELF_DEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\(本文已被刪除\)\s*\[([A-Za-z0-9]+)\]").unwrap());
static RE_MOD_DEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\(已被\s*([A-Za-z0-9]+)\s*刪除\)\s*<([A-Za-z0-9]+)>").unwrap());
/// 板主刪文（實際看到的格式）：「(本文已被移除) <作者>: 刪除理由」
static RE_MOD_REMOVED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\(本文已被移除\)\s*<([A-Za-z0-9]+)>\s*:?\s*(.*)$").unwrap());
static RE_PAGE_NUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/index(\d+)\.html$").unwrap());

/// 看板列表的一列（含已刪除、沒有連結的列）
#[derive(Debug, Clone)]
pub struct IndexRow {
    pub ptt_id: Option<String>,
    pub title: String,
    #[allow(dead_code)]
    pub author: String,
    /// 被標記（M）或其他記號：PTT 過期時不會刪
    pub marked: bool,
}

impl IndexRow {
    pub fn ts(&self) -> Option<i64> {
        self.ptt_id.as_deref().and_then(id_timestamp).map(|t| t.timestamp())
    }
}

/// 列表頁的所有列（由舊到新，不含置底文）與「上頁」的頁碼
pub fn parse_index_rows(html: &str) -> (Vec<IndexRow>, Option<u32>) {
    let doc = Html::parse_document(html);
    let mut rows = Vec::new();
    if let Some(container) = doc.select(&S_CONTAINER).next() {
        for child in container.children().filter_map(ElementRef::wrap) {
            let classes: Vec<&str> = child.value().classes().collect();
            if classes.contains(&"r-list-sep") {
                break;
            }
            if !classes.contains(&"r-ent") {
                continue;
            }
            let ptt_id = child
                .select(&S_TITLE_A)
                .next()
                .and_then(|a| a.value().attr("href"))
                .and_then(|h| RE_ARTICLE_HREF.captures(h))
                .map(|c| c[2].to_string());
            rows.push(IndexRow {
                ptt_id,
                title: child.select(&S_TITLE).next().map(text_of).unwrap_or_default(),
                author: child.select(&S_AUTHOR).next().map(text_of).unwrap_or_default(),
                marked: child.select(&S_MARK).next().map(text_of).is_some_and(|m| !m.trim().is_empty()),
            });
        }
    }
    let prev = doc
        .select(&S_PAGING)
        .find(|a| text_of(*a).contains("上頁"))
        .and_then(|a| a.value().attr("href"))
        .and_then(|h| RE_PAGE_NUM.captures(h))
        .and_then(|c| c[1].parse().ok());
    (rows, prev)
}

#[derive(Debug, PartialEq, Eq)]
pub enum DeleteMark {
    /// 作者自己刪除
    SelfDeleted { author: String },
    /// 板主或站方刪除（by：刪除者或板主寫的理由，看得到哪個就記哪個）
    Moderator { by: String, author: String },
}

pub fn parse_delete_mark(title: &str) -> Option<DeleteMark> {
    let t = title.trim();
    if let Some(c) = RE_SELF_DEL.captures(t) {
        return Some(DeleteMark::SelfDeleted { author: c[1].to_string() });
    }
    if let Some(c) = RE_MOD_REMOVED.captures(t) {
        return Some(DeleteMark::Moderator { by: c[2].trim().chars().take(60).collect(), author: c[1].to_string() });
    }
    RE_MOD_DEL.captures(t).map(|c| DeleteMark::Moderator { by: c[1].to_string(), author: c[2].to_string() })
}

pub fn board_page_path(board: &str, page: u32) -> String {
    format!("/bbs/{board}/index{page}.html")
}

/// ALLPOST 的標題結尾會加上「(看板名稱)」，存起來前去掉
pub fn strip_allpost_suffix(title: &str, board: &str) -> String {
    let t = title.trim_end();
    let suffix = format!("({board})");
    match t.strip_suffix(&suffix) {
        Some(rest) => rest.trim_end().to_string(),
        None => t.to_string(),
    }
}

pub fn parse_index(html: &str) -> IndexPage {
    let doc = Html::parse_document(html);
    let mut entries = Vec::new();
    let listing = doc.select(&S_CONTAINER).next();
    let has_listing = listing.is_some();
    if let Some(container) = listing {
        for child in container.children().filter_map(ElementRef::wrap) {
            let classes: Vec<&str> = child.value().classes().collect();
            if classes.contains(&"r-list-sep") {
                break; // 以下是置底文
            }
            if !classes.contains(&"r-ent") {
                continue;
            }
            // 已刪除的文章在列表上沒有連結
            let Some(a) = child.select(&S_TITLE_A).next() else { continue };
            let Some(cap) = a.value().attr("href").and_then(|h| RE_ARTICLE_HREF.captures(h)) else {
                continue;
            };
            entries.push(IndexEntry {
                board: cap[1].to_string(),
                ptt_id: cap[2].to_string(),
                title: text_of(a),
                author: child.select(&S_AUTHOR).next().map(text_of).unwrap_or_default(),
                nrec: child.select(&S_NREC).next().map(text_of).and_then(|t| parse_nrec(&t)),
            });
        }
    }
    let prev_path = doc
        .select(&S_PAGING)
        .find(|a| text_of(*a).contains("上頁"))
        .and_then(|a| a.value().attr("href"))
        .filter(|h| RE_PAGE_HREF.is_match(h))
        .map(str::to_string);
    IndexPage { entries, prev_path, has_listing }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Push {
    pub tag: String,
    pub user_id: String,
    pub content: String,
    pub time_text: String,
    pub ip: Option<String>,
}

#[derive(Debug)]
pub struct Article {
    pub author: String,
    pub title: String,
    pub time_text: String,
    /// 內文。系統行裡的 IP 已換成 `⟦ip:N⟧`，原值在 `ips`（之後加密存放）。
    pub body: String,
    pub ips: Vec<String>,
    pub pushes: Vec<Push>,
    pub links: Vec<String>,
    /// 簽名檔（另外依 PTT ID 存放，公開頁不顯示）
    pub signature: Option<String>,
}

pub fn parse_article(html: &str) -> Result<Article> {
    let doc = Html::parse_document(html);
    let main = doc.select(&S_MAIN).next().context("找不到 #main-content")?;

    let (mut author, mut title, mut time_text) = (String::new(), String::new(), String::new());
    let mut raw_body = String::new();
    let mut pushes = Vec::new();

    // 作者在推文之間補的文字（PTT 允許直接編輯文章、在推文中間加字；編輯紀錄也會出現在這裡）：
    // 前面加一行 `⟦push:N⟧`（N = 前面已經有幾則推文），公開頁據此把這段插回推文之間
    let mut marked: Option<usize> = None;
    let mut add_text = |raw_body: &mut String, pushes_len: usize, t: &str| {
        if pushes_len > 0 && !t.trim().is_empty() && marked != Some(pushes_len) {
            if !raw_body.ends_with('\n') {
                raw_body.push('\n');
            }
            raw_body.push_str(&format!("⟦push:{pushes_len}⟧\n"));
            marked = Some(pushes_len);
        }
        raw_body.push_str(t);
    };
    for node in main.children() {
        match node.value() {
            Node::Text(t) => add_text(&mut raw_body, pushes.len(), t),
            Node::Element(_) => {
                let el = ElementRef::wrap(node).expect("element");
                let classes: Vec<&str> = el.value().classes().collect();
                if classes.contains(&"article-metaline") || classes.contains(&"article-metaline-right") {
                    let tag = el.select(&S_META_TAG).next().map(text_of).unwrap_or_default();
                    let val = el.select(&S_META_VAL).next().map(text_of).unwrap_or_default();
                    match tag.as_str() {
                        "作者" => author = val,
                        "標題" => title = val,
                        "時間" => time_text = val,
                        _ => {}
                    }
                } else if classes.contains(&"push") {
                    if let Some(p) = parse_push(el) {
                        pushes.push(p);
                    }
                } else if classes.contains(&"richcontent") {
                    // ptt.cc 自動產生的圖片預覽，不屬於原文
                } else {
                    let t: String = el.text().collect();
                    add_text(&mut raw_body, pushes.len(), &t);
                }
            }
            _ => {}
        }
    }

    let raw_body = drop_forwarded_pushes(&raw_body, &mut pushes);
    let raw_body = promote_text_pushes(&raw_body, &mut pushes);
    let (body, ips) = redact_system_ips(raw_body.trim_start_matches('\n').trim_end());
    let mut links: Vec<String> = main
        .select(&S_LINK)
        .filter_map(|a| a.value().attr("href"))
        .filter(|h| h.starts_with("https://") || h.starts_with("http://"))
        .map(str::to_string)
        .collect();
    rejoin_split_urls(&pushes, &mut links);
    links.sort();
    links.dedup();
    // 簽名檔裡的連結（常是圖）不抓：只出現在簽名檔、沒出現在本文或推文的就排除
    let parts = pintt_common::ptt_text::split(&body);
    if let Some(sig) = parts.signature.as_deref() {
        links.retain(|l| !sig.contains(l.as_str()) || parts.main.contains(l.as_str()) || pushes.iter().any(|p| p.content.contains(l.as_str())));
    }
    let signature = parts.signature;

    Ok(Article { author, title, time_text, body, ips, pushes, links, signature })
}

static URL_TAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"https?://[!-~]*$").unwrap());
static URL_HEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9\-._~:/?#\[\]@!$&'()*+,;=%]+").unwrap());
/// 網址已經完整（以圖片、影片、網頁副檔名結尾）：下一行不是它的後半段
static URL_COMPLETE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(jpe?g|png|gif|webp|bmp|svg|mp4|webm|gifv|html?)$").unwrap());

/// PTT 把長推文切成好幾行，網址可能被切成兩半（例如「…/eEau9W」與下一行的「.jpg」）。
/// ptt.cc 每行各自做連結，所以連結清單裡只有前半段，抓了是 404。
/// 同一個 ID、同一分鐘的接續推文照公開頁合併推文的規則（web/public/lib/pushes.ts）接回去：
/// 補上完整的網址，拿掉被切斷的前半段
fn rejoin_split_urls(pushes: &[Push], links: &mut Vec<String>) {
    let mut open: std::collections::HashMap<(&str, &str), usize> = std::collections::HashMap::new();
    let mut merged: Vec<(&str, String)> = Vec::new();
    for p in pushes {
        let b = p.content.trim();
        if !p.user_id.is_empty() {
            let key = (p.user_id.as_str(), p.time_text.trim());
            let cont = open.get(&key).copied().filter(|&j| p.tag == "→" || p.tag == merged[j].0);
            if let Some(j) = cont {
                let a = &merged[j].1;
                let cut = if b.starts_with("http://") || b.starts_with("https://") {
                    None
                } else {
                    URL_TAIL.find(a).filter(|t| !URL_COMPLETE.is_match(t.as_str())).zip(URL_HEAD.find(b))
                };
                merged[j].1 = match cut {
                    Some((tail, head)) => {
                        let tail = tail.as_str().to_string();
                        let full = format!("{tail}{}", head.as_str());
                        links.retain(|l| *l != tail);
                        if !links.contains(&full) {
                            links.push(full);
                        }
                        format!("{a}{b}")
                    }
                    None => format!("{a} {b}"),
                };
                continue;
            }
            open.insert(key, merged.len());
        }
        merged.push((p.tag.as_str(), b.to_string()));
    }
}

/// 轉錄（Fw:）的文章：PTT 轉錄時把原文連同推文整篇複製過來，最後加上「※ 轉錄者:」那行。
/// 那行之前的推文都是原文的推文，不算這篇的（不然轉錄文一出現就是爆文）。
/// 把這些推文拿掉，原文推文之間的作者補充標記（`⟦push:N⟧`）一併拿掉，之後的標記重新編號。
fn drop_forwarded_pushes(raw_body: &str, pushes: &mut Vec<Push>) -> String {
    let lines: Vec<&str> = raw_body.split('\n').collect();
    let mark = |l: &str| l.strip_prefix("⟦push:").and_then(|x| x.strip_suffix('⟧')).and_then(|x| x.parse::<usize>().ok());
    let Some(fw) = lines.iter().rposition(|l| l.starts_with("※ 轉錄者:")) else { return raw_body.to_string() };
    let n = lines[..fw].iter().rev().find_map(|l| mark(l)).unwrap_or(0).min(pushes.len());
    if n == 0 {
        return raw_body.to_string();
    }
    pushes.drain(..n);
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    for (i, l) in lines.iter().enumerate() {
        match mark(l) {
            Some(_) if i < fw => {}
            Some(k) if k > n => out.push(format!("⟦push:{}⟧", k - n)),
            Some(_) => {}
            None => out.push((*l).to_string()),
        }
    }
    out.join("\n")
}

/// 作者編輯過文章，或替推文加上底色標記（例如發錢文）時，PTT 網頁版會把受影響的推文當成
/// 普通文字（不在 `div.push` 裡），可能出現在系統頁尾（`※ 發信站:`／`※ 文章網址:`／`※ 轉錄者:`）
/// 之後、甚至排在第一個 `div.push` 之前，或夾在 `⟦push:N⟧` 標記後面。
/// 這種行（「推 帳號: 內容 IP 月/日 時:分」）照原本的順序轉回推文，標記重新編號；
/// 真正的補充文字（例如「※ 編輯」、發錢結尾行）保留。不轉的話，它會留在內文裡、帳號沒遮、
/// IP 也露出來（2026-12-13 SportLottery、2026-12-15 C_Chat 實例）
fn promote_text_pushes(raw_body: &str, pushes: &mut Vec<Push>) -> String {
    let mark = |l: &str| l.strip_prefix("⟦push:").and_then(|x| x.strip_suffix('⟧')).and_then(|x| x.parse::<usize>().ok());
    let lines: Vec<&str> = raw_body.split('\n').collect();
    // 取最後一行系統頁尾，確保轉錄文（Fw:）或內文引用舊文的頁尾之前不會誤判推文
    let footer_end = lines
        .iter()
        .rposition(|l| l.starts_with("※ 發信站:") || l.starts_with("※ 文章網址:") || l.starts_with("※ 轉錄者:"));
    let orig = std::mem::take(pushes);
    let mut consumed = 0;
    let mut in_pushes = false;
    let mut last_mark: Option<usize> = None;
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    for (idx, l) in lines.into_iter().enumerate() {
        if let Some(n) = mark(l) {
            let n = n.min(orig.len());
            if n > consumed {
                pushes.extend(orig[consumed..n].iter().cloned());
                consumed = n;
            }
            in_pushes = true;
            continue;
        }
        if in_pushes || footer_end.is_some_and(|fe| idx > fe) {
            if let Some(p) = pintt_common::ptt_text::parse_push_line(l) {
                pushes.push(Push {
                    tag: p.tag.to_string(),
                    user_id: p.user.to_string(),
                    content: p.content.to_string(),
                    time_text: p.time.to_string(),
                    ip: p.ip.filter(|ip| !ip.starts_with('⟦')).map(str::to_string),
                });
                in_pushes = true;
                continue;
            }
            if in_pushes {
                // 補充文字前面重新標上「在第幾則推文之後」
                if !l.trim().is_empty() && last_mark != Some(pushes.len()) {
                    out.push(format!("⟦push:{}⟧", pushes.len()));
                    last_mark = Some(pushes.len());
                }
                if l.trim().is_empty() && last_mark != Some(pushes.len()) {
                    continue;
                }
            }
        }
        out.push(l.to_string());
    }
    pushes.extend(orig[consumed..].iter().cloned());
    out.join("\n")
}

fn parse_push(el: ElementRef) -> Option<Push> {
    let user_id = el.select(&S_PUSH_USER).next().map(text_of)?;
    if user_id.is_empty() {
        return None;
    }
    let tag = el.select(&S_PUSH_TAG).next().map(text_of).unwrap_or_default();
    let content = el
        .select(&S_PUSH_CONTENT)
        .next()
        .map(|c| c.text().collect::<String>())
        .unwrap_or_default();
    let content = content.strip_prefix(':').unwrap_or(&content).trim().to_string();
    let ipdt = el.select(&S_PUSH_IPDT).next().map(|e| e.text().collect::<String>()).unwrap_or_default();
    let cap = RE_PUSH_IPDT.captures(&ipdt)?;
    Some(Push {
        tag,
        user_id,
        content,
        time_text: cap.get(2).map(|m| m.as_str().to_string()).unwrap_or_default(),
        ip: cap.get(1).map(|m| m.as_str().to_string()),
    })
}

/// 系統行：「※ 」開頭（發信站、編輯、轉錄），以及 2012 年以前舊格式的「◆ From: IP」
pub(crate) fn is_system_line(line: &str) -> bool {
    line.starts_with("※ ") || line.starts_with("◆ From:")
}

fn redact_system_ips(body: &str) -> (String, Vec<String>) {
    let mut ips = Vec::new();
    let mut out = String::with_capacity(body.len());
    for (i, line) in body.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        // 系統行，以及內文裡引用的推文行（「推 帳號: 內容 IP 時間」）：IP 換成 ⟦ip:N⟧，原值加密存放
        if is_system_line(line) || pintt_common::ptt_text::parse_push_line(line).is_some() {
            let replaced = RE_SYS_IP.replace_all(line, |c: &regex::Captures| {
                ips.push(c[1].to_string());
                format!("⟦ip:{}⟧", ips.len() - 1)
            });
            out.push_str(&replaced);
        } else {
            out.push_str(line);
        }
    }
    (out, ips)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INDEX: &str = r#"<html><body>
<div class="btn-group btn-group-paging"><a class="btn wide" href="/bbs/Stock/index1.html">最舊</a><a class="btn wide" href="/bbs/Stock/index10619.html">&lsaquo; 上頁</a></div>
<div class="r-list-container action-bar-margin bbs-screen">
  <div class="search-bar"></div>
  <div class="r-ent"><div class="nrec"><span class="hl f1">爆</span></div><div class="title"><a href="/bbs/Stock/M.1796191219.A.E34.html">[閒聊] 盤後閒聊</a></div><div class="meta"><div class="author">alice</div></div></div>
  <div class="r-ent"><div class="title">(本文已被刪除) [bob]</div><div class="meta"><div class="author">-</div></div></div>
  <div class="r-ent"><div class="title"><a href="/bbs/Stock/M.1796191300.A.0AB.html">[新聞] 測試</a></div><div class="meta"><div class="author">carol</div></div></div>
  <div class="r-list-sep"></div>
  <div class="r-ent"><div class="title"><a href="/bbs/Stock/M.1700000000.A.111.html">[公告] 置底</a></div><div class="meta"><div class="author">mod</div></div></div>
</div></body></html>"#;

    const ARTICLE: &str = r#"<html><body><div id="main-content" class="bbs-screen bbs-content"><div class="article-metaline"><span class="article-meta-tag">作者</span><span class="article-meta-value">alice (愛麗絲)</span></div><div class="article-metaline-right"><span class="article-meta-tag">看板</span><span class="article-meta-value">Stock</span></div><div class="article-metaline"><span class="article-meta-tag">標題</span><span class="article-meta-value">[閒聊] 盤後閒聊</span></div><div class="article-metaline"><span class="article-meta-tag">時間</span><span class="article-meta-value">Wed Dec  2 14:00:16 2026</span></div>
內文第一行 10.0.0.1 不該被遮蔽
<a href="https://i.imgur.com/abc.jpg" target="_blank">https://i.imgur.com/abc.jpg</a>
<div class="richcontent"><img src="https://i.imgur.com/abc.jpg"></div>
--
<span class="f2">※ 發信站: 批踢踢實業坊(ptt.cc), 來自: 1.2.3.4 (臺灣)
</span><span class="f2">※ 編輯: alice (5.6.7.8 臺灣), 12/02/2026 14:02:52
</span><div class="push"><span class="hl push-tag">推 </span><span class="f3 hl push-userid">bob         </span><span class="f3 push-content">: 好文<a href="https://i.verb.tw/x.gif">https://i.verb.tw/x.gif</a></span><span class="push-ipdatetime"> 9.9.9.9 12/02 14:00
</span></div><div class="push"><span class="f1 hl push-tag">噓 </span><span class="f3 hl push-userid">carol</span><span class="f3 push-content">: 不同意</span><span class="push-ipdatetime"> 12/02 14:01
</span></div><div class="push center warning-box">檔案過大！部分文章無法顯示</div></div></body></html>"#;

    fn push(tag: &str, user: &str, content: &str, time: &str) -> Push {
        Push { tag: tag.into(), user_id: user.into(), content: content.into(), time_text: time.into(), ip: None }
    }

    #[test]
    fn urls_split_across_push_lines_are_rejoined() {
        let pushes = vec![
            push("推", "u1", "好爽！撿到 https://i.mopix.cc/eEau9W", "12/13 21:52"),
            push("推", "u2", "插話 https://example.com/a", "12/13 21:52"),
            push("→", "u1", ".jpg", "12/13 21:52"),
            // 完整的網址後面接的是別的字：不接
            push("推", "u3", "https://i.mopix.cc/YgAFnQ.jpg", "12/13 21:54"),
            push("→", "u3", "abc", "12/13 21:54"),
            // 不同分鐘：不是接續
            push("推", "u4", "https://i.mopix.cc/AbCd", "12/13 21:55"),
            push("→", "u4", "12", "12/13 21:56"),
        ];
        let mut links: Vec<String> =
            ["https://i.mopix.cc/eEau9W", "https://example.com/a", "https://i.mopix.cc/YgAFnQ.jpg", "https://i.mopix.cc/AbCd"].map(String::from).to_vec();
        rejoin_split_urls(&pushes, &mut links);
        links.sort();
        assert_eq!(links, ["https://example.com/a", "https://i.mopix.cc/AbCd", "https://i.mopix.cc/YgAFnQ.jpg", "https://i.mopix.cc/eEau9W.jpg"]);
    }

    #[test]
    fn index_push_counts() {
        let p = parse_index(INDEX);
        assert_eq!(p.entries[0].nrec, Some(100));
        assert_eq!(p.entries[1].nrec, None);
        assert_eq!(parse_nrec(" 37 "), Some(37));
        assert_eq!(parse_nrec(""), Some(0));
        assert_eq!(parse_nrec("X3"), Some(-30));
        assert_eq!(parse_nrec("XX"), Some(-100));
        assert_eq!(parse_nrec("abc"), None);
    }

    #[test]
    fn replies_between_pushes() {
        let html = r#"<div id="main-content">本文
--
※ 發信站: 批踢踢實業坊(ptt.cc), 來自: 1.2.3.4 (臺灣)
※ 文章網址: https://www.ptt.cc/bbs/Stock/M.1.A.2E3.html
<div class="push"><span class="hl push-tag">推 </span><span class="f3 hl push-userid">bob</span><span class="f3 push-content">: 一</span><span class="push-ipdatetime"> 12/06 22:18
</span></div>作者回覆一
作者回覆二
<div class="push"><span class="hl push-tag">推 </span><span class="f3 hl push-userid">amy</span><span class="f3 push-content">: 二</span><span class="push-ipdatetime"> 12/06 22:19
</span></div><div class="push"><span class="hl push-tag">推 </span><span class="f3 hl push-userid">cat</span><span class="f3 push-content">: 三</span><span class="push-ipdatetime"> 12/06 22:20
</span></div><span class="f2">※ 編輯: alice (1.2.3.4 臺灣), 12/06/2026 22:29:18
</span></div>"#;
        let a = parse_article(html).unwrap();
        assert_eq!(a.pushes.len(), 3);
        assert!(a.body.contains("⟦push:1⟧\n作者回覆一\n作者回覆二"), "{}", a.body);
        assert!(a.body.contains("⟦push:3⟧\n※ 編輯: alice"), "{}", a.body);
        assert!(!a.body.contains("⟦push:2⟧"));
        assert!(!a.body.contains("⟦push:0⟧"));
    }

    #[test]
    fn pushes_after_an_edit_are_pushes() {
        // 作者編輯後，PTT 網頁版把之後的推文當成普通文字（網址還是連結）
        let html = r#"<div id="main-content">本文
引用的推文 → abc12: 內文引用 61.230.242.148 12/13 00:23
→ quote1: 內文引用的推文 61.230.242.148 12/13 00:23
--
※ 發信站: 批踢踢實業坊(ptt.cc), 來自: 1.2.3.4 (臺灣)
<div class="push"><span class="hl push-tag">推 </span><span class="f3 hl push-userid">bob</span><span class="f3 push-content">: 一</span><span class="push-ipdatetime"> 12/12 23:40
</span></div><span class="f2">※ 編輯: alice (5.6.7.8 臺灣), 12/12/2026 23:49:19
</span>→ idtvgame: 測試留言                               61.230.242.148 12/13 00:23
推 Alexchen0704: <a href="http://i.imgur.com/Dt6xjcb.jpg">http://i.imgur.com/Dt6xjcb.jpg</a>      42.79.130.159 12/13 00:53
<div class="push"><span class="hl push-tag">噓 </span><span class="f3 hl push-userid">cat</span><span class="f3 push-content">: 三</span><span class="push-ipdatetime"> 12/13 00:54
</span></div></div>"#;
        let a = parse_article(html).unwrap();
        let users: Vec<&str> = a.pushes.iter().map(|p| p.user_id.as_str()).collect();
        assert_eq!(users, ["bob", "idtvgame", "Alexchen0704", "cat"]);
        assert_eq!(a.pushes[1].tag, "→");
        assert_eq!(a.pushes[2].content, "http://i.imgur.com/Dt6xjcb.jpg");
        assert_eq!(a.pushes[2].ip.as_deref(), Some("42.79.130.159"));
        assert_eq!(a.pushes[2].time_text, "12/13 00:53");
        // 編輯紀錄還在第 1 則之後；推文行不再留在內文裡
        assert!(a.body.contains("⟦push:1⟧\n※ 編輯: alice"), "{}", a.body);
        assert!(!a.body.contains("Alexchen0704") && !a.body.contains("42.79.130.159"), "{}", a.body);
        // 內文裡引用的推文行：IP 也加密（換成 ⟦ip:N⟧）；不是推文格式的內文（作者自己寫的字）不動
        assert!(a.body.contains("→ quote1: 內文引用的推文 ⟦ip:"), "{}", a.body);
        assert!(a.body.contains("引用的推文 → abc12: 內文引用 61.230.242.148"), "{}", a.body);
    }

    #[test]
    fn highlighted_pushes_before_first_div_push() {
        // 發錢文底色標記（b1）讓開頭多則推文脫離 div.push，出現在第一個正常 div.push 之前
        let html = r#"<div id="main-content">發30Px100樓

--
<span class="f2">※ 發信站: 批踢踢實業坊(ptt.cc), 來自: 114.25.223.82 (臺灣)
</span><span class="f2">※ 文章網址: <a href="https://www.ptt.cc/bbs/C_Chat/M.1797226854.A.5C1.html">https://www.ptt.cc/bbs/C_Chat/M.1797226854.A.5C1.html</a>
</span><span class="hl">推 </span><span class="f3 b1 hl">gsock</span><span class="f3">: 賀                                                      </span> 12/14 13:41
<span class="f1 hl">→ </span><span class="f3 b1 hl">igfyv16</span><span class="f3">: 好 但課金系統修好了嗎                                 </span> 12/14 13:41 
<div class="push"><span class="hl push-tag">推 </span><span class="f3 hl push-userid">anumber</span><span class="f3 push-content">: 好好好</span><span class="push-ipdatetime"> 12/14 13:44
</span></div><span class="hl">推 </span><span class="f3 b1 hl">Iamtheking</span><span class="f3">: 讚                                                 </span> 12/14 13:45
<span class="f1 hl">＠ 以上底色標記100位，每人30P(稅前)發送完成!  by PTT Star 4.0.0 Beta 16</span>
<div class="push"><span class="hl push-tag">推 </span><span class="f3 hl push-userid">lastuser</span><span class="f3 push-content">: 推推</span><span class="push-ipdatetime"> 12/14 16:40
</span></div><span class="f2">※ 編輯: DKEE (114.25.223.82 臺灣), 12/14/2026 16:42:59
</span></div>"#;
        let a = parse_article(html).unwrap();
        let users: Vec<&str> = a.pushes.iter().map(|p| p.user_id.as_str()).collect();
        assert_eq!(users, ["gsock", "igfyv16", "anumber", "Iamtheking", "lastuser"]);
        assert_eq!(a.pushes[0].tag, "推");
        assert_eq!(a.pushes[0].content, "賀");
        assert_eq!(a.pushes[1].tag, "→");
        assert_eq!(a.pushes[1].content, "好 但課金系統修好了嗎");
        assert!(!a.body.contains("gsock") && !a.body.contains("igfyv16") && !a.body.contains("Iamtheking"), "{}", a.body);
        assert!(a.body.contains("⟦push:4⟧\n＠ 以上底色標記100位"), "{}", a.body);
        assert!(a.body.contains("⟦push:5⟧\n※ 編輯: DKEE"), "{}", a.body);
    }

    #[test]
    fn all_pushes_highlighted_without_div_push() {
        // 整篇文章完全沒有任何 div.push（全部推文都被底色標記）
        let html = r#"<div id="main-content">發錢
--
<span class="f2">※ 發信站: 批踢踢實業坊(ptt.cc), 來自: 1.2.3.4 (臺灣)
</span><span class="f2">※ 文章網址: https://www.ptt.cc/bbs/C_Chat/M.1.A.1.html
</span><span class="hl">推 </span><span class="f3 b1 hl">alice</span><span class="f3">: 恭喜                                                    </span> 12/14 13:41
<span class="f1 hl">→ </span><span class="f3 b1 hl">bob</span><span class="f3">: 謝謝                                                      </span> 12/14 13:42
<span class="f2">※ 編輯: opuser (1.2.3.4 臺灣), 12/14/2026 14:00:00
</span></div>"#;
        let a = parse_article(html).unwrap();
        let users: Vec<&str> = a.pushes.iter().map(|p| p.user_id.as_str()).collect();
        assert_eq!(users, ["alice", "bob"]);
        assert!(!a.body.contains("alice") && !a.body.contains("bob"), "{}", a.body);
        assert!(a.body.contains("⟦push:2⟧\n※ 編輯: opuser"), "{}", a.body);
    }

    #[test]
    fn forwarded_pushes_are_not_counted() {
        let push = |u: &str, c: &str| format!(r#"<div class="push"><span class="hl push-tag">推 </span><span class="f3 hl push-userid">{u}</span><span class="f3 push-content">: {c}</span><span class="push-ipdatetime"> 12/08 13:00
</span></div>"#);
        let html = format!(
            r#"<div id="main-content">※ [本文轉錄自 NBA 看板 #1h5uvh1m ]

作者: KobeCurry (丹佛惡魔) 看板: NBA
標題: [花邊] 測試
原文內容
--
※ 發信站: 批踢踢實業坊(ptt.cc), 來自: 1.2.3.4 (臺灣)
※ 文章網址: https://www.ptt.cc/bbs/NBA/M.1796705899.A.070.html
{}原文作者補充
{}{}※ 發信站: 批踢踢實業坊(ptt.cc)
※ 轉錄者: waderu (5.6.7.8 臺灣), 12/09/2026 10:10:27
{}轉錄者補充
</div>"#,
            push("a", "一"), push("b", "二"), push("c", "三"), push("own", "自己的")
        );
        let a = parse_article(&html).unwrap();
        assert_eq!(a.pushes.iter().map(|p| p.user_id.as_str()).collect::<Vec<_>>(), vec!["own"]);
        assert!(a.body.contains("原文作者補充"), "{}", a.body);
        assert!(!a.body.contains("⟦push:1⟧\n原文") && !a.body.contains("⟦push:3⟧"), "{}", a.body);
        assert!(a.body.contains("⟦push:1⟧\n轉錄者補充"), "{}", a.body);
        // 沒有轉錄者那行：照舊
        let mut p = vec![];
        assert_eq!(drop_forwarded_pushes("本文\n⟦push:2⟧\n補充", &mut p), "本文\n⟦push:2⟧\n補充");
    }

    #[test]
    fn delete_marks() {
        assert_eq!(parse_delete_mark("(本文已被刪除) [locdan]"), Some(DeleteMark::SelfDeleted { author: "locdan".into() }));
        assert_eq!(
            parse_delete_mark("(已被Mod123刪除) <someone>"),
            Some(DeleteMark::Moderator { by: "Mod123".into(), author: "someone".into() })
        );
        assert_eq!(
            parse_delete_mark("(本文已被移除) <maki810711>: 政問政府職務"),
            Some(DeleteMark::Moderator { by: "政問政府職務".into(), author: "maki810711".into() })
        );
        assert_eq!(parse_delete_mark("[問卦] 正常標題"), None);
        let html = r#"<div class="r-list-container action-bar-margin bbs-screen">
<div class="r-ent"><div class="title"><a href="/bbs/G/M.1700000000.A.AAA.html">a</a></div><div class="meta"><div class="author">x</div><div class="mark">M</div></div></div>
<div class="r-ent"><div class="title">(本文已被刪除) [locdan]</div><div class="meta"><div class="author">-</div><div class="mark"></div></div></div>
</div><div class="btn-group btn-group-paging"><a class="btn wide" href="/bbs/G/index41.html">&lsaquo; 上頁</a></div>"#;
        let (rows, prev) = parse_index_rows(html);
        assert_eq!(prev, Some(41));
        assert_eq!(rows.len(), 2);
        assert!(rows[0].marked && rows[0].ts() == Some(1700000000));
        assert!(rows[1].ptt_id.is_none() && !rows[1].marked);
        assert_eq!(parse_delete_mark(&rows[1].title), Some(DeleteMark::SelfDeleted { author: "locdan".into() }));
    }

    #[test]
    fn allpost_title_and_board() {
        assert_eq!(strip_allpost_suffix("[問卦] 老太太是不是比較仁慈？    (Gossiping)", "Gossiping"), "[問卦] 老太太是不是比較仁慈？");
        assert_eq!(strip_allpost_suffix("沒有後綴", "Gossiping"), "沒有後綴");
        let html = r#"<div class="r-list-container action-bar-margin bbs-screen"><div class="r-ent"><div class="title"><a href="/bbs/Marginalman/M.1796369994.A.DE8.html">最近網路用太兇了               (Marginalman)</a></div><div class="meta"><div class="author">someone</div></div></div></div>"#;
        let p = parse_index(html);
        assert_eq!(p.entries.len(), 1);
        assert_eq!((p.entries[0].board.as_str(), p.entries[0].ptt_id.as_str()), ("Marginalman", "M.1796369994.A.DE8"));
    }

    #[test]
    fn old_from_line_ip_is_redacted() {
        let (b, ips) = redact_system_ips("內文 1.1.1.1\n--\n※ 發信站: 批踢踢實業坊(ptt.cc) \n◆ From: 140.112.1.2\n");
        assert_eq!(ips, ["140.112.1.2"]);
        assert!(b.contains("◆ From: ⟦ip:0⟧") && b.starts_with("內文 1.1.1.1"));
    }

    #[test]
    fn index_skips_deleted_and_pinned() {
        let p = parse_index(INDEX);
        let ids: Vec<_> = p.entries.iter().map(|e| e.ptt_id.as_str()).collect();
        assert_eq!(ids, ["M.1796191219.A.E34", "M.1796191300.A.0AB"]);
        assert_eq!(p.entries[0].author, "alice");
        assert_eq!(p.prev_path.as_deref(), Some("/bbs/Stock/index10619.html"));
    }

    #[test]
    fn article_meta_body_pushes() {
        let a = parse_article(ARTICLE).unwrap();
        assert_eq!(a.author, "alice (愛麗絲)");
        assert_eq!(a.title, "[閒聊] 盤後閒聊");
        assert!(a.body.starts_with("內文第一行 10.0.0.1 不該被遮蔽"));
        assert!(a.body.contains("來自: ⟦ip:0⟧ (臺灣)"));
        assert!(a.body.contains("alice (⟦ip:1⟧ 臺灣)"));
        assert!(!a.body.contains("1.2.3.4"));
        assert_eq!(a.ips, ["1.2.3.4", "5.6.7.8"]);
        assert!(!a.body.contains("<img"));
        assert_eq!(a.pushes.len(), 2);
        assert_eq!(a.pushes[0].user_id, "bob");
        assert_eq!(a.pushes[0].content, "好文https://i.verb.tw/x.gif");
        assert_eq!(a.pushes[0].ip.as_deref(), Some("9.9.9.9"));
        assert_eq!(a.pushes[0].time_text, "12/02 14:00");
        assert_eq!(a.pushes[1].tag, "噓");
        assert_eq!(a.pushes[1].ip, None);
        assert_eq!(a.links, ["https://i.imgur.com/abc.jpg", "https://i.verb.tw/x.gif"]);
    }

    #[test]
    fn id_time_and_paths() {
        assert_eq!(id_timestamp("M.1796191219.A.E34").unwrap().timestamp(), 1796191219);
        assert!(id_timestamp("bad").is_none());
        assert!(valid_board("C_Chat"));
        assert!(!valid_board("../etc"));
    }
}
