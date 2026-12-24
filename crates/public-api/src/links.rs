//! 轉貼排行：這段時間 PTT 上被轉貼、討論最熱的外部連結（新聞、影片、貼文），用連結預覽卡片呈現。
//!
//! 資料全部來自已經有的連結預覽（pub.link_previews）與公開文章，不另外存表。
//! 近兩個月的一次載入、快取 5 分鐘，範圍、看板、排序、分頁都在記憶體裡做。
//! 「這段時間才出現」的連結才上榜：公開資訊觀測站、賽程表這類天天有人貼的常駐連結，第一次出現早於範圍就不算。
//! 站上的資料還不夠久時「第一次出現」分不出常駐連結，所以另外看天數：貼它的文章分散在 4 個以上不同的日子，也算常駐。
//! 例行文章（置底、每日閒聊這類，見 routine_ids）裡的連結不算。
//! X（推特）的預覽標題只有帳號名、甚至只有「X」：卡片標題改用貼文內容，帳號放到來源那一行。

use crate::{ApiError, ApiResult, AppState};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Duration, FixedOffset, Utc};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

pub const PAGE: usize = 30;
/// 每個連結附幾篇討論它的文章
const ARTICLES: usize = 5;
/// 往回看幾天（最長的範圍是一個月；多看一倍才分得出常駐連結）
const LOOKBACK_DAYS: i64 = 62;
/// 討論熱度（各篇推文數合計）不到這個數的不上榜
const MIN_HEAT: i64 = 10;
/// 貼它的文章分散在這麼多個不同的日子（台北時間）以上：常駐連結
const STANDING_DAYS: usize = 4;
/// 連結頁列出幾篇貼過它的文章、幾個相關連結
const PAGE_ARTICLES: usize = 100;
const PAGE_RELATED: usize = 6;
/// 連結頁給搜尋引擎收錄的門檻：至少這麼多篇公開文章貼過它。
/// 頁面上別處沒有的內容就是「哪些文章在討論這個連結」；只有一兩篇時，頁面幾乎只是那篇文章的重複。
pub const INDEX_MIN_ARTICLES: usize = 3;
/// X 的貼文內容當標題時最多幾個字
const X_TITLE_CHARS: usize = 90;

static ACCOUNT_ONLY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^.{0,80}\(@[A-Za-z0-9_]{1,30}\)$").unwrap());

/// 卡片上的（標題, 來源, 說明）。X 的貼文用內容當標題；標題和內容都沒用的回 None（不上榜）
fn card_text(url: &str, title: &str, description: Option<&str>, site: Option<&str>) -> Option<(String, Option<String>, Option<String>)> {
    let title = title.trim();
    let desc = description.map(str::trim).filter(|d| !d.is_empty());
    let host = url::Url::parse(url).ok().and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_ascii_lowercase())).unwrap_or_default();
    // 標題只有「X」的一律當成 X 的貼文：縮網址轉過去的，網域和站名都看不出來
    let is_x = matches!(host.as_str(), "x.com" | "twitter.com" | "mobile.twitter.com") || site.is_some_and(|s| s == "X" || s.starts_with("X・")) || title == "X";
    if !is_x {
        return Some((title.to_owned(), site.map(str::to_owned), desc.map(str::to_owned)));
    }
    let bare = title.eq_ignore_ascii_case("x") || title.is_empty();
    if !bare && !ACCOUNT_ONLY.is_match(title) {
        return Some((title.to_owned(), site.map(str::to_owned), desc.map(str::to_owned)));
    }
    let text = desc?;
    let mut head: String = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(X_TITLE_CHARS).collect();
    if text.chars().count() > X_TITLE_CHARS {
        head.push('…');
    }
    Some((head, Some(if bare { "X".to_owned() } else { format!("X・{title}") }), None))
}

#[derive(Clone)]
struct Share {
    article_id: i64,
    board: String,
    board_title: String,
    ptt_id: String,
    title: String,
    at: DateTime<Utc>,
    net: i32,
    up: i32,
    down: i32,
    arrow: i32,
}

struct Link {
    id: i64,
    url: String,
    title: String,
    description: Option<String>,
    site: Option<String>,
    hosted: bool,
    image_url: Option<String>,
    w: Option<i32>,
    h: Option<i32>,
    version: i64,
    /// 新的在前
    shares: Vec<Share>,
    /// 併成這一張的所有連結編號（含自己，小到大）；沒有併過就只有自己
    members: Vec<i64>,
}

impl Link {
    /// 往回看的期間內第一次被貼出來的時間
    fn first(&self) -> DateTime<Utc> {
        self.shares.last().map(|s| s.at).unwrap_or_default()
    }

    /// 天天有人貼的連結（行情表、賽程表）：貼它的文章分散在好幾個不同的日子
    fn standing(&self) -> bool {
        let tz = FixedOffset::east_opt(8 * 3600).expect("offset");
        self.shares.iter().map(|s| s.at.with_timezone(&tz).date_naive()).collect::<HashSet<_>>().len() >= STANDING_DAYS
    }
}

/// 查回來的列（一列 = 一個連結被一篇文章貼了一次，新的文章在前）整理成連結；skip 裡的文章不算
fn gather(rows: &[sqlx::postgres::PgRow], skip: &HashSet<i64>) -> Vec<Link> {
    let mut order: Vec<i64> = Vec::new();
    let mut by_id: HashMap<i64, Link> = HashMap::new();
    for r in rows {
        let article_id: i64 = r.get("article_id");
        if skip.contains(&article_id) {
            continue;
        }
        let id: i64 = r.get("id");
        if !by_id.contains_key(&id) {
            let url: String = r.get("url");
            // 標題和內容都沒用的預覽（只有「X」）：不上榜
            let Some((title, site, description)) = card_text(&url, &r.get::<String, _>("title"), r.get::<Option<String>, _>("description").as_deref(), r.get::<Option<String>, _>("site_name").as_deref()) else {
                continue;
            };
            order.push(id);
            by_id.insert(id, Link {
                id,
                url,
                title,
                description,
                site,
                hosted: r.get("has_image"),
                image_url: r.get::<Option<String>, _>("image_url").filter(|u| u.starts_with("https://")),
                w: r.get("image_w"),
                h: r.get("image_h"),
                version: r.get::<Option<DateTime<Utc>>, _>("fetched_at").map(|t| t.timestamp()).unwrap_or(0),
                shares: Vec::new(),
                members: vec![id],
            });
        }
        let link = by_id.get_mut(&id).expect("inserted above");
        // 同一篇文章用原網址和縮網址各貼一次：只算一次
        if link.shares.iter().any(|s| s.article_id == article_id) {
            continue;
        }
        link.shares.push(Share {
            article_id,
            board: r.get("board"),
            board_title: r.get("board_title"),
            ptt_id: r.get("ptt_id"),
            title: r.get::<Option<String>, _>("article_title").unwrap_or_default(),
            at: r.get("posted_ts"),
            net: r.get("net_push"),
            up: r.get("push_up"),
            down: r.get("push_down"),
            arrow: r.get("push_arrow"),
        });
    }
    merge(order.into_iter().filter_map(|id| by_id.remove(&id)).collect())
}

/// 看起來一模一樣的連結併成一張：同一篇文章裡貼了好幾個網址、預覽卻完全相同（同網站、同標題、同說明、同一張圖），
/// 例如同一個網站的好幾張卡片頁。只看預覽相同不併：「Login • Instagram」這種標題底下是成千上萬個不相干的網址，
/// 所以還要「至少在同一篇文章裡一起出現過」。A、B 同文，B、C 同文，三個就是同一張。
/// 留下編號最小的那個當代表（編號不會變，連結頁的網址才穩定），文章是全部的聯集。
fn merge(links: Vec<Link>) -> Vec<Link> {
    fn find(p: &mut [usize], mut i: usize) -> usize {
        while p[i] != i {
            p[i] = p[p[i]];
            i = p[i];
        }
        i
    }
    let sig = |l: &Link| (host(&l.url), l.title.clone(), l.description.clone(), l.image_url.clone(), l.hosted);
    let sigs: Vec<_> = links.iter().map(sig).collect();
    let mut parent: Vec<usize> = (0..links.len()).collect();
    // （文章、預覽長相）相同的第一個連結：之後遇到的都跟它併
    let mut seen: HashMap<(i64, usize), usize> = HashMap::new();
    let mut sig_no: HashMap<&(String, String, Option<String>, Option<String>, bool), usize> = HashMap::new();
    for (i, l) in links.iter().enumerate() {
        let n = sig_no.len();
        let k = *sig_no.entry(&sigs[i]).or_insert(n);
        for s in &l.shares {
            match seen.entry((s.article_id, k)) {
                std::collections::hash_map::Entry::Occupied(e) => {
                    let (a, b) = (find(&mut parent, *e.get()), find(&mut parent, i));
                    if a != b {
                        parent[a.max(b)] = a.min(b);
                    }
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(i);
                }
            }
        }
    }
    if (0..links.len()).all(|i| parent[i] == i) {
        return links;
    }
    let roots: Vec<usize> = (0..links.len()).map(|i| find(&mut parent, i)).collect();
    let mut slots: Vec<Option<Link>> = links.into_iter().map(Some).collect();
    // 每一組的位置：照第一個成員出現的順序
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut at: HashMap<usize, usize> = HashMap::new();
    for (i, r) in roots.iter().enumerate() {
        let n = groups.len();
        let g = *at.entry(*r).or_insert(n);
        if g == n {
            groups.push(Vec::new());
        }
        groups[g].push(i);
    }
    groups
        .into_iter()
        .map(|g| {
            let mut all: Vec<Link> = g.into_iter().filter_map(|i| slots[i].take()).collect();
            all.sort_by_key(|l| l.id);
            let mut it = all.into_iter();
            let mut keep = it.next().expect("group has a member");
            for l in it {
                keep.members.extend(l.members);
                for s in l.shares {
                    if !keep.shares.iter().any(|x| x.article_id == s.article_id) {
                        keep.shares.push(s);
                    }
                }
            }
            keep.members.sort_unstable();
            keep.shares.sort_by_key(|s| (std::cmp::Reverse(s.at), std::cmp::Reverse(s.article_id)));
            keep
        })
        .collect()
}

/// 連結與貼它的文章：排行和連結頁查同樣的欄位，只有條件不同（SQL 要是寫死的字串，所以用巨集接起來）
macro_rules! link_sql {
    ($tail:literal) => {
        concat!(
            "SELECT p.id, p.url, p.title, p.description, p.site_name, p.has_image, p.image_w, p.image_h, p.fetched_at, p.image_url,
                    a.id AS article_id, a.board, a.board_title, a.ptt_id, a.title AS article_title, a.posted_ts,
                    a.net_push, a.push_up, a.push_down, a.push_arrow
               FROM pub.link_previews p JOIN pub.articles a ON a.id = p.article_id
              WHERE p.title IS NOT NULL AND btrim(p.title) <> '' AND ",
            $tail
        )
    };
}

type Cache = Option<(std::time::Instant, Arc<Vec<Link>>)>;
static CACHE: tokio::sync::Mutex<Cache> = tokio::sync::Mutex::const_new(None);

async fn load(state: &AppState) -> ApiResult<Arc<Vec<Link>>> {
    // 鎖住整個載入過程：同時失效時只有一個去查資料庫
    let mut c = CACHE.lock().await;
    if let Some((t, v)) = c.as_ref() {
        if t.elapsed().as_secs() < 300 {
            return Ok(v.clone());
        }
    }
    let routine = crate::routine_ids(state).await?;
    let rows = sqlx::query(link_sql!("a.posted_ts > now() - make_interval(days => $1) ORDER BY a.posted_ts DESC, a.id DESC"))
    .bind(LOOKBACK_DAYS as i32)
    .fetch_all(&state.pool)
    .await?;
    let v: Arc<Vec<Link>> = Arc::new(gather(&rows, &routine));
    *c = Some((std::time::Instant::now(), v.clone()));
    Ok(v)
}

fn heat<'a>(shares: impl Iterator<Item = &'a Share>) -> i64 {
    shares.map(|s| i64::from(s.net.max(0))).sum()
}

/// 依範圍、看板篩選並排序；每個連結只帶符合條件的文章
fn select<'a>(all: &'a [Link], since: DateTime<Utc>, board: Option<&str>, by_shares: bool) -> Vec<(&'a Link, Vec<&'a Share>)> {
    let mut v: Vec<(&Link, Vec<&Share>)> = all
        .iter()
        // 第一次出現早於範圍的是常駐連結，不算這段時間的新東西
        .filter(|l| l.first() > since && !l.standing())
        .map(|l| (l, l.shares.iter().filter(|s| board.is_none_or(|b| s.board.eq_ignore_ascii_case(b))).collect::<Vec<_>>()))
        .filter(|(_, s)| !s.is_empty() && heat(s.iter().copied()) >= MIN_HEAT)
        .collect();
    v.sort_by_cached_key(|(l, s)| {
        let (n, h) = (s.len(), heat(s.iter().copied()));
        let key = if by_shares { (n as i64, h) } else { (h, n as i64) };
        (std::cmp::Reverse(key), std::cmp::Reverse(s[0].at), l.id)
    });
    v
}

fn item(l: &Link, shares: &[&Share], limit: usize) -> Value {
    // 推文多的討論在前
    let mut top: Vec<&&Share> = shares.iter().collect();
    top.sort_by_key(|s| (std::cmp::Reverse(s.net), std::cmp::Reverse(s.at)));
    json!({
        "id": l.id, "url": l.url, "title": l.title, "description": l.description, "site": l.site,
        // 有本站縮圖時優先使用；否則由讀者瀏覽器載入原圖
        "ext": !l.hosted && l.image_url.is_some(),
        "img": l.hosted.then(|| format!("/api/lp/{}.webp?v={}", l.id, l.version)).or_else(|| l.image_url.clone()),
        "w": l.w, "h": l.h,
        "n": shares.len(), "heat": heat(shares.iter().copied()),
        "boards": shares.iter().map(|s| s.board.as_str()).collect::<HashSet<_>>().len(),
        "first": shares.last().map(|s| s.at), "last": shares.first().map(|s| s.at),
        "articles": top.iter().take(limit).map(|s| json!({
            "board": s.board, "board_title": s.board_title, "ptt_id": s.ptt_id, "title": s.title, "net": s.net,
            "up": s.up, "down": s.down, "arrow": s.arrow, "posted_ts": s.at,
        })).collect::<Vec<_>>(),
    })
}

/// 某個看板這幾天討論最熱的連結（看板數據頁用）
pub async fn board_top(state: &AppState, board: &str, days: i64, n: usize) -> ApiResult<Vec<Value>> {
    if !state.live.get().bool("links.preview_enabled") {
        return Ok(Vec::new());
    }
    let all = load(state).await?;
    Ok(select(&all, Utc::now() - Duration::days(days), Some(board), false).iter().take(n).map(|(l, s)| item(l, s, ARTICLES)).collect())
}

#[derive(Deserialize)]
pub struct ListQuery {
    range: Option<String>,
    sort: Option<String>,
    board: Option<String>,
    page: Option<usize>,
}

/// GET /api/links?range=today|week|month&sort=hot|shares&board=&page=
pub async fn list(State(state): State<AppState>, Query(q): Query<ListQuery>) -> ApiResult<Json<Value>> {
    let s = state.live.get();
    if !s.bool("links.preview_enabled") {
        return Err(ApiError(StatusCode::NOT_FOUND, "not_found"));
    }
    let (range, days) = match q.range.as_deref() {
        Some("week") => ("week", 7),
        Some("month") => ("month", 31),
        _ => ("today", 1),
    };
    let by_shares = q.sort.as_deref() == Some("shares");
    let board = q.board.as_deref().filter(|b| !b.is_empty());
    if board.is_some_and(|b| !crate::valid_board(b)) {
        return Err(ApiError(StatusCode::NOT_FOUND, "not_found"));
    }
    let page = q.page.unwrap_or(1).clamp(1, 200);
    let all = load(&state).await?;
    let since = Utc::now() - Duration::days(days);
    // 有上榜連結的看板（不受目前選的看板影響），多的在前
    let mut boards: HashMap<&str, (&str, usize)> = HashMap::new();
    for (_, shares) in select(&all, since, None, false) {
        for (b, t) in shares.iter().map(|x| (x.board.as_str(), x.board_title.as_str())).collect::<HashSet<_>>() {
            boards.entry(b).or_insert((t, 0)).1 += 1;
        }
    }
    let mut boards: Vec<_> = boards.into_iter().collect();
    boards.sort_by(|a, b| b.1 .1.cmp(&a.1 .1).then(a.0.cmp(b.0)));
    let picked = select(&all, since, board, by_shares);
    Ok(Json(json!({
        "site": crate::site_info(&s), "range": range, "sort": if by_shares { "shares" } else { "hot" }, "board": board,
        "page": page, "total": picked.len(), "has_more": picked.len() > page * PAGE,
        "items": picked.iter().skip((page - 1) * PAGE).take(PAGE).map(|(l, sh)| item(l, sh, ARTICLES)).collect::<Vec<_>>(),
        "boards": boards.iter().take(12).map(|(n, (t, c))| json!({ "name": n, "title": t, "n": c })).collect::<Vec<_>>(),
        "nav_boards": crate::nav_boards(&state, &s, crate::public_cutoff(&s)).await?,
    })))
}

fn host(url: &str) -> String {
    url::Url::parse(url).ok().and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_ascii_lowercase())).unwrap_or_default()
}

/// 相關的連結：同樣那幾篇文章也貼了的在前，再來是同一個網站的（討論熱的在前）
fn related<'a>(all: &'a [Link], l: &Link) -> Vec<&'a Link> {
    let here: HashSet<i64> = l.shares.iter().map(|s| s.article_id).collect();
    let site = host(&l.url);
    let mut v: Vec<(usize, i64, &Link)> = all
        .iter()
        .filter(|x| x.id != l.id && !x.standing())
        .filter_map(|x| {
            let together = x.shares.iter().filter(|s| here.contains(&s.article_id)).count();
            let same_site = usize::from(!site.is_empty() && host(&x.url) == site);
            (together * 2 + same_site > 0).then(|| (together * 2 + same_site, heat(x.shares.iter()), x))
        })
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.id.cmp(&b.2.id)));
    v.into_iter().take(PAGE_RELATED).map(|x| x.2).collect()
}

/// 連結頁：GET /api/link/{編號}。編號是 link_previews 的編號，網址上的代號由前台換算（pintt_common::slug）。
/// 不限最近兩個月：頁面一旦有了就一直在，文章下架後它也跟著少一篇（從 pub.* 讀）
pub async fn page(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let s = state.live.get();
    let missing = ApiError(StatusCode::NOT_FOUND, "not_found");
    if !s.bool("links.preview_enabled") || id < 1 {
        return Err(missing);
    }
    let all = load(&state).await?;
    // 和別的連結併成一張的：代表以外的編號轉到代表那一頁
    let ids = match all.iter().find(|l| l.members.len() > 1 && l.members.contains(&id)) {
        Some(l) if l.id != id => return Ok(Json(json!({ "moved": l.id }))),
        Some(l) => l.members.clone(),
        None => vec![id],
    };
    let rows = sqlx::query(link_sql!("p.id = ANY($1) AND ($2::timestamptz IS NULL OR a.posted_ts >= $2) ORDER BY a.posted_ts DESC, a.id DESC LIMIT 500"))
    .bind(&ids)
    .bind(crate::public_cutoff(&s))
    .fetch_all(&state.pool)
    .await?;
    let Some(l) = gather(&rows, &HashSet::new()).into_iter().find(|l| l.members.contains(&id)) else { return Err(missing) };
    let shares: Vec<&Share> = l.shares.iter().collect();
    let mut v = item(&l, &shares, PAGE_ARTICLES);
    v["host"] = json!(host(&l.url));
    Ok(Json(json!({
        "site": crate::site_info(&s), "link": v, "indexable": shares.len() >= INDEX_MIN_ARTICLES,
        "related": related(&all, &l).iter().map(|x| item(x, &x.shares.iter().collect::<Vec<_>>(), 0)).collect::<Vec<_>>(),
        "nav_boards": crate::nav_boards(&state, &s, crate::public_cutoff(&s)).await?,
    })))
}

/// 收藏清單用：一批連結編號目前的卡片（照 ids 的順序；已經看不到的是 None）。併進別張的回代表那一張。
pub async fn cards(state: &AppState, ids: &[i64]) -> ApiResult<Vec<Option<Value>>> {
    let s = state.live.get();
    if ids.is_empty() || !s.bool("links.preview_enabled") {
        return Ok(ids.iter().map(|_| None).collect());
    }
    let all = load(state).await?;
    let mut want: Vec<i64> = ids.to_vec();
    for l in all.iter().filter(|l| l.members.len() > 1 && l.members.iter().any(|m| ids.contains(m))) {
        want.extend(&l.members);
    }
    want.sort_unstable();
    want.dedup();
    let rows = sqlx::query(link_sql!("p.id = ANY($1) AND ($2::timestamptz IS NULL OR a.posted_ts >= $2) ORDER BY a.posted_ts DESC, a.id DESC LIMIT 20000"))
    .bind(&want)
    .bind(crate::public_cutoff(&s))
    .fetch_all(&state.pool)
    .await?;
    let found = gather(&rows, &HashSet::new());
    Ok(ids.iter().map(|id| found.iter().find(|l| l.members.contains(id)).map(|l| item(l, &l.shares.iter().collect::<Vec<_>>(), 0))).collect())
}

/// sitemap 用：可以收錄的連結頁（最近兩個月裡至少 INDEX_MIN_ARTICLES 篇文章貼過的；常駐連結也算，它們的頁面一樣有內容）
pub async fn indexable(state: &AppState) -> ApiResult<Vec<i64>> {
    if !state.live.get().bool("links.preview_enabled") {
        return Ok(Vec::new());
    }
    let mut v: Vec<i64> = load(state).await?.iter().filter(|l| l.shares.len() >= INDEX_MIN_ARTICLES).map(|l| l.id).collect();
    v.sort_unstable();
    v.truncate(5000);
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn share(id: i64, board: &str, days_ago: i64, net: i32) -> Share {
        Share { article_id: id, board: board.into(), board_title: board.into(), ptt_id: format!("M.{id}"), title: String::new(), at: Utc::now() - Duration::days(days_ago) - Duration::minutes(id), net, up: net, down: 0, arrow: 0 }
    }

    fn link(id: i64, mut shares: Vec<Share>) -> Link {
        shares.sort_by_key(|s| std::cmp::Reverse(s.at));
        Link { id, url: format!("https://example.com/{id}"), title: format!("t{id}"), description: None, site: None, hosted: false, image_url: None, w: None, h: None, version: 0, shares, members: vec![id] }
    }

    #[test]
    fn standing_links_and_quiet_ones_stay_off_the_chart() {
        let all = vec![
            link(1, vec![share(1, "Stock", 0, 500), share(2, "Stock", 20, 500)]), // 常駐：二十天前就有人貼
            link(2, vec![share(3, "Gossiping", 0, 80), share(4, "NBA", 0, 30)]),
            link(3, vec![share(5, "Gossiping", 0, 300)]),
            link(4, vec![share(6, "Gossiping", 0, 3)]), // 沒什麼人討論
        ];
        let since = Utc::now() - Duration::days(1);
        let ids = |v: Vec<(&Link, Vec<&Share>)>| v.iter().map(|(l, _)| l.id).collect::<Vec<_>>();
        assert_eq!(ids(select(&all, since, None, false)), vec![3, 2], "熱度：推文合計多的在前");
        assert_eq!(ids(select(&all, since, None, true)), vec![2, 3], "轉貼篇數多的在前");
        assert_eq!(ids(select(&all, since, Some("nba"), false)), vec![2], "看板不分大小寫，只算那個看板的討論");
        // 範圍拉長到一個月：連結 1 在範圍內才第一次出現，就算
        assert_eq!(ids(select(&all, Utc::now() - Duration::days(31), None, false)), vec![1, 3, 2]);
        // 站上資料不夠久、看不到更早的：分散在四個日子就算常駐
        let daily = vec![link(5, (0..4).map(|d| share(10 + d, "Stock", d, 200)).collect()), link(6, (0..3).map(|d| share(20 + d, "Stock", d, 50)).collect())];
        assert_eq!(ids(select(&daily, Utc::now() - Duration::days(31), None, false)), vec![6]);
    }

    #[test]
    fn x_posts_use_their_text_as_the_title() {
        let t = |url, title, desc: Option<&str>, site: Option<&str>| card_text(url, title, desc, site);
        assert_eq!(t("https://x.com/a/status/1", "某人 (@someone)", Some("貼文  內容\n第二行"), Some("X・2026/12/23")),
                   Some(("貼文 內容 第二行".into(), Some("X・某人 (@someone)".into()), None)));
        assert_eq!(t("https://x.com/a/status/1", "X", Some("只有內容"), None), Some(("只有內容".into(), Some("X".into()), None)));
        assert_eq!(t("https://x.com/a/status/1", "X", None, Some("X")), None, "標題和內容都沒用");
        assert_eq!(t("https://lihi1.me/abc", "X", None, None), None, "縮網址轉到 X、只剩一個 X 的也不要");
        assert_eq!(t("https://twitter.com/a/status/1", "某人 (@someone)", Some(" "), None), None);
        // 其他網站照舊
        assert_eq!(t("https://news.example.com/1", " 新聞標題 ", Some("說明"), Some("範例新聞")), Some(("新聞標題".into(), Some("範例新聞".into()), Some("說明".into()))));
    }

    #[test]
    fn identical_previews_in_the_same_article_become_one_link() {
        // 長得一樣：同網站、同標題、同說明、同一張圖
        let same = |id: i64, arts: &[i64]| Link {
            url: format!("https://cards.example.com/card/?card_id={id}"), title: "卡片一覽".into(), description: Some("官方卡片資料".into()),
            image_url: Some("https://cards.example.com/og.png".into()), ..link(id, arts.iter().map(|a| share(*a, "C_Chat", 0, 40)).collect())
        };
        let ids = |v: &[Link]| v.iter().map(|l| (l.id, l.members.clone(), l.shares.iter().map(|s| s.article_id).collect::<HashSet<_>>())).collect::<Vec<_>>();
        // 同一篇文章貼了三個：併成一張，文章只算一篇
        let v = merge(vec![same(12, &[1]), same(11, &[1]), same(13, &[1])]);
        assert_eq!(ids(&v), vec![(11, vec![11, 12, 13], HashSet::from([1]))], "代表是編號最小的");
        assert_eq!(v[0].url, "https://cards.example.com/card/?card_id=11");
        // 長得一樣但不在同一篇文章：不併（「Login • Instagram」底下是不相干的網址）
        let v = merge(vec![same(21, &[1]), same(22, &[2])]);
        assert_eq!(v.iter().map(|l| l.id).collect::<Vec<_>>(), vec![21, 22]);
        assert!(v.iter().all(|l| l.members.len() == 1));
        // 同一篇文章但長得不一樣：不併
        let other = Link { title: "另一頁".into(), ..same(32, &[1]) };
        assert_eq!(merge(vec![same(31, &[1]), other]).len(), 2);
        // 連起來的：A、B 同文，B、C 同文，三個併成一張，文章是聯集
        let v = merge(vec![same(41, &[1]), same(42, &[1, 2]), same(43, &[2]), same(44, &[9])]);
        assert_eq!(ids(&v), vec![(41, vec![41, 42, 43], HashSet::from([1, 2])), (44, vec![44], HashSet::from([9]))]);
        // 併過之後照新到舊排，排行才拿得到最近一次
        assert!(v[0].shares.windows(2).all(|w| w[0].at >= w[1].at));
    }

    #[test]
    fn related_prefers_links_shared_by_the_same_articles() {
        let l = |id: i64, url: &str, arts: &[i64]| Link { url: url.into(), ..link(id, arts.iter().map(|a| share(*a, "Gossiping", 0, 50)).collect()) };
        let all = vec![
            l(1, "https://news.example.com/a", &[1, 2]),
            l(2, "https://other.example.org/x", &[2]),      // 同一篇文章也貼了
            l(3, "https://www.news.example.com/b", &[9]),   // 同一個網站
            l(4, "https://unrelated.example.net/", &[8]),
        ];
        assert_eq!(related(&all, &all[0]).iter().map(|x| x.id).collect::<Vec<_>>(), vec![2, 3]);
        // 每篇文章的推、噓、箭頭都帶出去
        let v = item(&all[0], &all[0].shares.iter().collect::<Vec<_>>(), 5);
        assert_eq!((v["articles"][0]["up"].as_i64(), v["articles"][0]["down"].as_i64(), v["articles"][0]["arrow"].as_i64()), (Some(50), Some(0), Some(0)));
        assert_eq!(item(&all[0], &all[0].shares.iter().collect::<Vec<_>>(), 0)["articles"].as_array().map(Vec::len), Some(0));
    }
}
