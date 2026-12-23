//! 梗圖牆：推文裡被貼在好幾篇文章、不只一個人用過的圖（archive.memes，imager 每 5 分鐘重算）。
//!
//! 一張梗圖是一組圖（不同圖床、不同大小；分組在 archive.meme_groups），有固定的頁面 /meme/<編號>。
//! 全部符合的圖一次載入（約幾百組）、快取 1 分鐘，範圍、看板、排序、搜尋、分頁都在記憶體裡做。
//! 排名看「幾個不同的人用過」，再看幾篇文章：同一個人到處貼不會排到前面。

use crate::{ApiError, ApiResult, AppState, Masker};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::{DateTime, Duration, Utc};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

pub const PAGE: usize = 40;
/// 每張圖附最近幾次使用
const USES: usize = 8;
/// 梗圖頁列出最近幾次使用、幾個圖床網址、幾張相關的圖
const PAGE_USES: usize = 60;
const PAGE_URLS: usize = 100;
const PAGE_SIMILAR: usize = 12;

#[derive(Clone)]
struct Use {
    sha: Vec<u8>,
    url: String,
    article_id: i64,
    board: String,
    board_title: String,
    ptt_id: String,
    title: String,
    at: DateTime<Utc>,
    tag: String,
    /// 沒遮蔽的 ID：只用來數人數，輸出時一律遮蔽
    user: String,
    text: String,
}

#[derive(Clone, Default)]
struct Meme {
    /// 梗圖頁編號
    id: i32,
    /// 代表圖（這一組裡最多人用的）
    sha: Vec<u8>,
    added_at: DateTime<Utc>,
    width: i32,
    height: i32,
    animated: bool,
    has_thumb: bool,
    /// AI 讀過了才有
    text: String,
    title: String,
    description: String,
    tags: Vec<String>,
    /// 讀過、沒有疑慮：可以給搜尋引擎收錄
    indexable: bool,
    /// 新的在前
    uses: Vec<Use>,
}

type Cache = Option<(std::time::Instant, Arc<Vec<Meme>>)>;
static CACHE: tokio::sync::Mutex<Cache> = tokio::sync::Mutex::const_new(None);

static URL_IN_TEXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"https?://[!-~]+").unwrap());

fn people<'a>(uses: impl Iterator<Item = &'a Use>) -> usize {
    uses.map(|u| u.user.to_ascii_lowercase()).collect::<HashSet<_>>().len()
}

fn articles<'a>(uses: impl Iterator<Item = &'a Use>) -> usize {
    uses.map(|u| u.article_id).collect::<HashSet<_>>().len()
}

async fn load(state: &AppState) -> ApiResult<Arc<Vec<Meme>>> {
    // 鎖住整個載入過程：同時失效時只有一個去查資料庫
    let mut c = CACHE.lock().await;
    if let Some((t, v)) = c.as_ref() {
        if t.elapsed().as_secs() < 60 {
            return Ok(v.clone());
        }
    }
    let mut uses: HashMap<i32, Vec<Use>> = HashMap::new();
    for r in sqlx::query("SELECT sha256, group_id, url, article_id, board, board_title, ptt_id, title, posted_ts, tag, user_id, content FROM pub.meme_uses ORDER BY posted_ts DESC, article_id DESC")
        .fetch_all(&state.pool)
        .await?
    {
        let content: String = r.get("content");
        uses.entry(r.get("group_id")).or_default().push(Use {
            sha: r.get("sha256"),
            url: r.get("url"),
            article_id: r.get("article_id"),
            board: r.get("board"),
            board_title: r.get("board_title"),
            ptt_id: r.get("ptt_id"),
            title: r.get::<Option<String>, _>("title").unwrap_or_default(),
            at: r.get("posted_ts"),
            tag: r.get("tag"),
            user: r.get("user_id"),
            text: URL_IN_TEXT.replace_all(&content, "").trim().to_string(),
        });
    }
    let images: HashMap<Vec<u8>, (i32, i32, bool, bool)> = sqlx::query_as::<_, (Vec<u8>, i32, i32, bool, bool)>("SELECT sha256, width, height, animated, has_thumb FROM pub.memes")
        .fetch_all(&state.pool)
        .await?
        .into_iter()
        .map(|(sha, w, h, a, t)| (sha, (w, h, a, t)))
        .collect();
    let s = state.live.get();
    let (min_a, min_u) = (s.int("memes.min_articles").max(1) as usize, s.int("memes.min_users").max(1) as usize);
    let all: Vec<Meme> = sqlx::query("SELECT id, created_at, ocr_text, title, description, tags, flag, read FROM pub.meme_groups")
        .fetch_all(&state.pool)
        .await?
        .iter()
        .filter_map(|r| {
            let id: i32 = r.get("id");
            // 門檻再看一次：文章下架、推文遮蔽後可能已經不到門檻，不用等下一次重算
            let u = uses.remove(&id).filter(|u| articles(u.iter()) >= min_a && people(u.iter()) >= min_u)?;
            let sha = lead(&u, |sha| images.get(sha).is_some_and(|i| i.3))?;
            let &(width, height, animated, has_thumb) = images.get(&sha)?;
            let text = |k: &str| r.get::<Option<String>, _>(k).unwrap_or_default();
            Some(Meme {
                id, sha, uses: u, width, height, animated, has_thumb,
                added_at: r.get("created_at"),
                text: text("ocr_text"), title: text("title"), description: text("description"), tags: r.get("tags"),
                indexable: r.get::<bool, _>("read") && r.get::<String, _>("flag") == "none",
            })
        })
        .collect();
    let v = Arc::new(all);
    *c = Some((std::time::Instant::now(), v.clone()));
    Ok(v)
}

/// 代表圖：有縮圖的優先，再看幾個人用過
fn lead(uses: &[Use], has_thumb: impl Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
    let mut by: HashMap<&[u8], HashSet<String>> = HashMap::new();
    for u in uses {
        by.entry(&u.sha).or_default().insert(u.user.to_ascii_lowercase());
    }
    by.into_iter().map(|(sha, who)| (has_thumb(sha), who.len(), std::cmp::Reverse(sha))).max().map(|(_, _, sha)| sha.0.to_vec())
}

/// 搜尋：空白分開的每個詞都要出現在文字、標題、說明或標籤裡（不分大小寫，忽略圖上文字的空白）
fn matches(m: &Meme, terms: &[String]) -> bool {
    let hay = squash(&format!("{}\n{}\n{}\n{}", m.text, m.title, m.description, m.tags.join("\n")));
    terms.iter().all(|t| hay.contains(t.as_str()))
}

fn squash(s: &str) -> String {
    s.chars().filter(|c| *c == '\n' || !c.is_whitespace()).flat_map(char::to_lowercase).collect()
}

fn terms(q: &str) -> Vec<String> {
    q.split_whitespace().map(squash).filter(|t| !t.is_empty()).take(8).collect()
}

#[derive(Deserialize)]
pub struct ListQuery {
    range: Option<String>,
    sort: Option<String>,
    board: Option<String>,
    q: Option<String>,
    page: Option<usize>,
}

fn item(m: &Meme, uses: &[&Use], limit: usize, mk: &Masker) -> Value {
    let mut seen = HashSet::new();
    let recent: Vec<Value> = uses.iter().filter(|u| seen.insert(u.article_id)).take(limit).map(|u| json!({
        "board": u.board, "board_title": u.board_title, "ptt_id": u.ptt_id, "title": u.title, "at": u.at,
        "tag": u.tag, "user": mk.id(&u.user), "text": u.text,
    })).collect();
    let id = hex::encode(&m.sha);
    json!({
        "id": id, "page": m.id, "text": m.text, "title": m.title, "description": m.description, "tags": m.tags,
        "url": lead_url(m, uses), "width": m.width, "height": m.height, "animated": m.animated,
        "thumb": m.has_thumb.then(|| format!("/api/th/{id}.webp")),
        "users": people(uses.iter().copied()), "articles": articles(uses.iter().copied()),
        "last_at": uses[0].at, "uses": recent,
    })
}

/// 代表圖最近一次的網址（這個範圍裡沒有就用全部的）
fn lead_url<'a>(m: &'a Meme, uses: &[&'a Use]) -> &'a str {
    uses.iter().copied().chain(&m.uses).find(|u| u.sha == m.sha).map_or(uses[0].url.as_str(), |u| u.url.as_str())
}

/// 依範圍、看板篩選並排序；每張圖只帶符合條件的使用紀錄
fn select<'a>(all: &'a [Meme], since: DateTime<Utc>, board: Option<&str>, newest: bool) -> Vec<(&'a Meme, Vec<&'a Use>)> {
    let mut v: Vec<(&Meme, Vec<&Use>)> = all
        .iter()
        .map(|m| (m, m.uses.iter().filter(|u| u.at > since && board.is_none_or(|b| u.board.eq_ignore_ascii_case(b))).collect::<Vec<_>>()))
        .filter(|(_, u)| !u.is_empty())
        .collect();
    if newest {
        v.sort_by_cached_key(|(m, u)| (std::cmp::Reverse(m.added_at), std::cmp::Reverse(u[0].at), m.sha.clone()));
    } else {
        v.sort_by_cached_key(|(m, u)| {
            (std::cmp::Reverse(people(u.iter().copied())), std::cmp::Reverse(articles(u.iter().copied())), std::cmp::Reverse(u[0].at), m.sha.clone())
        });
    }
    v
}

pub async fn list(State(state): State<AppState>, Query(q): Query<ListQuery>) -> ApiResult<Json<Value>> {
    let s = state.live.get();
    if !s.bool("memes.enabled") {
        return Err(ApiError(StatusCode::NOT_FOUND, "not_found"));
    }
    let (range, days) = match q.range.as_deref() {
        Some("today") => ("today", 1),
        Some("month") => ("month", 31),
        Some("all") => ("all", 36500),
        _ => ("week", 7),
    };
    let newest = q.sort.as_deref() == Some("new");
    let board = q.board.as_deref().filter(|b| !b.is_empty());
    if board.is_some_and(|b| !crate::valid_board(b)) {
        return Err(ApiError(StatusCode::NOT_FOUND, "not_found"));
    }
    let page = q.page.unwrap_or(1).clamp(1, 500);
    let q_text: String = q.q.as_deref().unwrap_or("").trim().chars().take(50).collect();
    let words = terms(&q_text);
    let loaded = load(&state).await?;
    let found: Vec<Meme>;
    let all: &[Meme] = if words.is_empty() { &loaded } else {
        found = loaded.iter().filter(|m| matches(m, &words)).cloned().collect();
        &found
    };
    let now = Utc::now();
    let since = now - Duration::days(days);
    // 有圖的看板（不受目前選的看板影響），圖多的在前
    let mut boards: HashMap<&str, (&str, usize)> = HashMap::new();
    for (_, uses) in select(all, since, None, false) {
        for (b, t) in uses.iter().map(|u| (u.board.as_str(), u.board_title.as_str())).collect::<HashSet<_>>() {
            boards.entry(b).or_insert((t, 0)).1 += 1;
        }
    }
    let mut boards: Vec<_> = boards.into_iter().collect();
    boards.sort_by(|a, b| b.1 .1.cmp(&a.1 .1).then(a.0.cmp(b.0)));
    let picked = select(all, since, board, newest);
    let mk = Masker::new(&s);
    let items: Vec<Value> = picked.iter().skip((page - 1) * PAGE).take(PAGE).map(|(m, u)| item(m, u, USES, &mk)).collect();
    Ok(Json(json!({
        "site": crate::site_info(&s), "range": range, "sort": if newest { "new" } else { "hot" }, "board": board, "q": q_text,
        "min_articles": s.int("memes.min_articles"), "min_users": s.int("memes.min_users"),
        "page": page, "total": picked.len(), "has_more": picked.len() > page * PAGE, "items": items,
        "boards": boards.iter().take(12).map(|(n, (t, c))| json!({ "name": n, "title": t, "n": c })).collect::<Vec<_>>(),
        "nav_boards": crate::nav_boards(&state, &s, crate::public_cutoff(&s)).await?,
    })))
}

/// 梗圖頁：GET /api/meme/{編號}。併進別組的回 {"moved": 編號}
pub async fn page(State(state): State<AppState>, Path(id): Path<i32>) -> ApiResult<Json<Value>> {
    let s = state.live.get();
    let missing = ApiError(StatusCode::NOT_FOUND, "not_found");
    if !s.bool("memes.enabled") {
        return Err(missing);
    }
    let all = load(&state).await?;
    let Some(m) = all.iter().find(|m| m.id == id) else {
        let to: Option<i32> = sqlx::query_scalar("SELECT merged_into FROM pub.meme_moved WHERE id = $1").bind(id).fetch_optional(&state.pool).await?;
        return match to.filter(|t| all.iter().any(|m| m.id == *t)) {
            Some(t) => Ok(Json(json!({ "moved": t }))),
            None => Err(missing),
        };
    };
    let mk = Masker::new(&s);
    let uses: Vec<&Use> = m.uses.iter().collect();
    // 各圖床網址：用過幾次、最近一次（m.uses 新的在前）
    let mut urls: Vec<(&str, usize, DateTime<Utc>)> = Vec::new();
    let mut at: HashMap<&str, usize> = HashMap::new();
    for u in &m.uses {
        let i = *at.entry(&u.url).or_insert_with(|| { urls.push((&u.url, 0, u.at)); urls.len() - 1 });
        urls[i].1 += 1;
    }
    urls.sort_by(|a, b| b.1.cmp(&a.1).then(b.2.cmp(&a.2)));
    let mut v = item(m, &uses, PAGE_USES, &mk);
    v["added_at"] = json!(m.added_at);
    v["first_at"] = json!(m.uses.last().map(|u| u.at));
    v["url_count"] = json!(urls.len());
    v["urls"] = json!(urls.iter().take(PAGE_URLS).map(|(u, n, at)| json!({ "url": u, "n": n, "last_at": at })).collect::<Vec<_>>());
    Ok(Json(json!({
        "site": crate::site_info(&s), "meme": v, "indexable": m.indexable,
        "similar": similar(&all, m).iter().map(|x| item(x, &x.uses.iter().collect::<Vec<_>>(), 0, &mk)).collect::<Vec<_>>(),
        "nav_boards": crate::nav_boards(&state, &s, crate::public_cutoff(&s)).await?,
    })))
}

/// 相關的梗圖：共同標籤多的在前，不夠的用常一起出現在同樣文章裡的補
fn similar<'a>(all: &'a [Meme], m: &Meme) -> Vec<&'a Meme> {
    let here: HashSet<i64> = m.uses.iter().map(|u| u.article_id).collect();
    let mut v: Vec<(usize, usize, &Meme)> = all.iter().filter(|x| x.id != m.id).filter_map(|x| {
        let tags = x.tags.iter().filter(|t| m.tags.contains(t)).count();
        let together = x.uses.iter().map(|u| u.article_id).filter(|a| here.contains(a)).collect::<HashSet<_>>().len();
        (tags * 2 + together > 0).then(|| (tags * 2 + together, people(x.uses.iter()), x))
    }).collect();
    v.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.id.cmp(&b.2.id)));
    v.into_iter().take(PAGE_SIMILAR).map(|x| x.2).collect()
}

/// 文章頁：圖片網址 → 梗圖頁編號（只列頁面存在的）
pub async fn links(state: &AppState, article: i64) -> ApiResult<serde_json::Map<String, Value>> {
    if !state.live.get().bool("memes.enabled") {
        return Ok(Default::default());
    }
    let rows: Vec<(String, i32)> = sqlx::query_as("SELECT url, group_id FROM pub.meme_links WHERE article_id = $1").bind(article).fetch_all(&state.pool).await?;
    if rows.is_empty() {
        return Ok(Default::default());
    }
    let live: HashSet<i32> = load(state).await?.iter().map(|m| m.id).collect();
    Ok(rows.into_iter().filter(|(_, g)| live.contains(g)).map(|(u, g)| (u, json!(g))).collect())
}

/// sitemap 用：可以收錄的梗圖頁
pub async fn indexable(state: &AppState) -> ApiResult<Vec<i32>> {
    if !state.live.get().bool("memes.enabled") {
        return Ok(Vec::new());
    }
    let mut v: Vec<i32> = load(state).await?.iter().filter(|m| m.indexable).map(|m| m.id).collect();
    v.sort_unstable();
    Ok(v)
}

#[derive(Deserialize)]
pub struct ReportBody {
    reason: String,
}

pub async fn report(
    State(state): State<AppState>, headers: HeaderMap,
    connect: axum::extract::ConnectInfo<std::net::SocketAddr>, Path(id): Path<String>, Json(b): Json<ReportBody>,
) -> ApiResult<Json<Value>> {
    let sha = hex::decode(&id).ok().filter(|s| s.len() == 32).ok_or(ApiError(StatusCode::NOT_FOUND, "not_found"))?;
    if !matches!(b.reason.as_str(), "sexual" | "privacy" | "copyright" | "other") {
        return Err(ApiError(StatusCode::BAD_REQUEST, "bad_reason"));
    }
    let ip = crate::client_ip(&state, &headers, Some(connect.0.ip()));
    let key = format!("meme-report:{}", ip.map(|i| i.to_string()).unwrap_or_default());
    if !state.limiter.check(&key, 20, std::time::Duration::from_secs(3600)) {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
    }
    let hash = ip.map(|ip| {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(state.ip_hash_key.as_slice());
        h.update(b"meme-report\0");
        h.update(ip.to_string().as_bytes());
        h.finalize().to_vec()
    });
    let ok: bool = sqlx::query_scalar("SELECT pub.report_meme($1, $2, $3)").bind(sha).bind(&b.reason).bind(hash).fetch_one(&state.pool).await?;
    if !ok {
        return Err(ApiError(StatusCode::NOT_FOUND, "not_found"));
    }
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(article: i64, user: &str, board: &str, days_ago: i64) -> Use {
        Use { sha: vec![article as u8; 32], url: format!("https://e.org/{article}.jpg"), article_id: article, board: board.into(), board_title: board.into(), ptt_id: String::new(),
              title: String::new(), at: Utc::now() - Duration::days(days_ago) + Duration::minutes(article), tag: "推".into(), user: user.into(), text: String::new() }
    }
    fn m(n: u8, uses: Vec<Use>) -> Meme {
        Meme { id: n.into(), sha: vec![n; 32], added_at: Utc::now() - Duration::days(i64::from(n)), uses, ..Default::default() }
    }

    #[test]
    fn ranks_by_people_not_posts() {
        // 同一個人貼 5 篇，輸給 3 個人各貼 1 篇；大小寫不同仍是同一個人
        let spam = m(1, (0..5).map(|i| u(i, if i % 2 == 0 { "Same" } else { "same" }, "Stock", 1)).collect());
        let real = m(2, vec![u(10, "a", "Stock", 1), u(11, "b", "NBA", 1), u(12, "c", "NBA", 5)]);
        let all = vec![spam, real];
        let v = select(&all, Utc::now() - Duration::days(7), None, false);
        assert_eq!(v[0].0.sha[0], 2);
        assert_eq!((people(v[1].1.iter().copied()), articles(v[1].1.iter().copied())), (1, 5));
        // 看板與時間範圍只算符合的使用次數
        let v = select(&all, Utc::now() - Duration::days(3), Some("nba"), false);
        assert_eq!((v.len(), v[0].1.len()), (1, 1));
        // 最新：先看加入時間
        assert_eq!(select(&all, Utc::now() - Duration::days(7), None, true)[0].0.sha[0], 1);
    }

    #[test]
    fn searches_text_ignoring_spaces() {
        let a = Meme { text: "我是善良的台灣人！ 沒有了 台灣徽章".into(), title: "善良的台灣人".into(), tags: vec!["動漫".into()], ..Default::default() };
        let hit = |q: &str| matches(&a, &terms(q));
        assert!(hit("沒有了台灣徽章") && hit("善良 動漫") && hit(""));
        assert!(!hit("善良 貓"));
        // 不會把上一欄的結尾和下一欄的開頭接起來
        assert!(!hit("徽章善良"));
    }

    #[test]
    fn lead_and_similar() {
        let same = |sha: u8, x: Use| Use { sha: vec![sha; 32], ..x };
        let us = vec![same(1, u(1, "a", "x", 1)), same(1, u(2, "A", "x", 1)), same(2, u(3, "b", "x", 1)), same(2, u(4, "c", "x", 1))];
        assert_eq!(lead(&us, |_| true).unwrap()[0], 2);
        assert_eq!(lead(&us, |s| s[0] == 1).unwrap()[0], 1);
        let t = |id: u8, tag: &str, art: i64| Meme { tags: vec![tag.into()], ..m(id, vec![u(art, "a", "x", 1)]) };
        let all = vec![t(1, "貓", 1), t(2, "狗", 2), t(3, "貓", 3), t(4, "鳥", 1)];
        assert_eq!(similar(&all, &all[0]).iter().map(|x| x.id).collect::<Vec<_>>(), vec![3, 4]);
    }
}
