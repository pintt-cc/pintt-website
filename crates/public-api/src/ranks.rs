//! 爆文排行（最快爆文、最熱爆文）與看板數據。
//!
//! 最快爆文：發文後幾分鐘淨推文（推 − 噓）到 100。時間用推文自己的時間（PTT 記到分鐘）算，
//! 不用 hot_at：那是爬蟲「發現它爆了」的時間，2026-12 量到前一次快照平均在 30 分鐘前、發現時多半已經 106 推以上，
//! 拿來排「幾分鐘爆」會差到半小時。推文時間只到分鐘，所以結果也只到分鐘。
//! 近一個月的爆文一次算好（約 1,400 篇、幾秒）、快取 15 分鐘，範圍、看板、分頁在記憶體裡做。
//!
//! 看板數據：近 30 天的公開文章（爆文或推文超過 5 則的）統計，每個看板快取 10 分鐘。

use crate::{ApiError, ApiResult, AppState};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, TimeZone, Utc};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

pub const PAGE: usize = 30;
/// 「爆」：淨推文到這個數
const HOT_NET: i64 = 100;
/// 往回看幾天
const LOOKBACK_DAYS: i32 = 32;
/// 看板數據看幾天
const STATS_DAYS: i32 = 30;
/// 看板數據頁給搜尋引擎收錄的門檻：這段時間的公開文章數
pub const STATS_MIN_ARTICLES: i64 = 100;

#[derive(Clone)]
struct Fast {
    id: i64,
    board: String,
    board_title: String,
    ptt_id: String,
    title: String,
    at: DateTime<Utc>,
    net: i32,
    up: i32,
    down: i32,
    /// 發文後幾分鐘淨推到 100
    mins: i64,
}

fn taipei() -> FixedOffset {
    FixedOffset::east_opt(8 * 3600).expect("offset")
}

static PUSH_TIME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d{1,2})/(\d{1,2})\s+(\d{1,2}):(\d{2})").unwrap());
static ROUTINE_TITLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*((re|fw)\s*[:：]\s*)*\[\s*(live|直播|實況|閒聊區)|盤中閒聊|盤後閒聊|盤前閒聊|直播單|集中串|集中討論|閒聊區").unwrap()
});
static TITLE_NOISE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^\s*((re|fw)\s*[:：]\s*)+|[0-9０-９\s/.()（）:：-]+").unwrap());

/// 推文時間（「12/24 14:05」，台北時間、沒有年份）→ 發文後幾分鐘。年份跟著發文時間；跨年的推文算隔年。
fn minutes_after(posted: DateTime<Utc>, time_text: &str) -> Option<i64> {
    let c = PUSH_TIME.captures(time_text)?;
    let n = |i: usize| c[i].parse::<u32>().ok();
    let (mo, d, h, mi) = (n(1)?, n(2)?, n(3)?, n(4)?);
    let tz = taipei();
    let p = posted.with_timezone(&tz);
    let at = |year: i32| NaiveDate::from_ymd_opt(year, mo, d)?.and_hms_opt(h, mi, 0).and_then(|t| tz.from_local_datetime(&t).single());
    // 推文不會早於發文：同一年的日期比發文早超過一天，就是隔年的
    let t = at(p.year()).filter(|t| *t + Duration::days(1) >= p).or_else(|| at(p.year() + 1))?;
    // 發文時間有秒、推文只到分鐘：同一分鐘內的算 0
    Some((t.timestamp() / 60 - p.timestamp() / 60).max(0))
}

type FastCache = Option<(std::time::Instant, Arc<Vec<Fast>>)>;
static FAST: tokio::sync::Mutex<FastCache> = tokio::sync::Mutex::const_new(None);

async fn load(state: &AppState) -> ApiResult<Arc<Vec<Fast>>> {
    // 鎖住整個載入過程：同時失效時只有一個去查資料庫
    let mut c = FAST.lock().await;
    if let Some((t, v)) = c.as_ref() {
        if t.elapsed().as_secs() < 900 {
            return Ok(v.clone());
        }
    }
    let routine = crate::routine_ids(state).await?;
    let rows = sqlx::query(
        r"WITH h AS (SELECT id FROM pub.articles WHERE hot AND posted_ts > now() - make_interval(days => $1)),
               p AS (SELECT p.article_id, p.time_text, p.ord,
                            sum(CASE p.tag WHEN '推' THEN 1 WHEN '噓' THEN -1 ELSE 0 END) OVER (PARTITION BY p.article_id ORDER BY p.ord) AS net
                       FROM pub.pushes p JOIN h ON h.id = p.article_id),
               f AS (SELECT DISTINCT ON (article_id) article_id, time_text FROM p WHERE net >= $2 ORDER BY article_id, ord)
          SELECT a.id, a.board, a.board_title, a.ptt_id, a.title, a.posted_ts, a.net_push, a.push_up, a.push_down, f.time_text
            FROM f JOIN pub.articles a ON a.id = f.article_id",
    )
    .bind(LOOKBACK_DAYS)
    .bind(HOT_NET)
    .fetch_all(&state.pool)
    .await?;
    let mut v: Vec<Fast> = rows
        .iter()
        .filter_map(|r| {
            let at: DateTime<Utc> = r.get("posted_ts");
            let mins = minutes_after(at, &r.get::<Option<String>, _>("time_text")?)?;
            Some(Fast {
                id: r.get("id"),
                board: r.get("board"),
                board_title: r.get("board_title"),
                ptt_id: r.get("ptt_id"),
                title: r.get::<Option<String>, _>("title").unwrap_or_default(),
                at,
                net: r.get("net_push"),
                up: r.get("push_up"),
                down: r.get("push_down"),
                mins,
            })
        })
        // 推文時間對不上發文時間的（轉錄、時間格式怪）不列
        .filter(|f| f.mins <= i64::from(LOOKBACK_DAYS) * 1440)
        .collect();
    drop_routine(&mut v, &routine);
    v.sort_by(|a, b| a.mins.cmp(&b.mins).then(b.net.cmp(&a.net)).then(b.at.cmp(&a.at)).then(a.id.cmp(&b.id)));
    let v = Arc::new(v);
    *c = Some((std::time::Instant::now(), v.clone()));
    Ok(v)
}

/// 例行文不列：實況、閒聊這類標題，或同看板同標題（去掉數字日期）在 3 個不同的日子都爆過的；
/// 再加上首頁用的那份例行文名單（只涵蓋最近 3 天）
fn drop_routine(v: &mut Vec<Fast>, known: &HashSet<i64>) {
    let key = |f: &Fast| (f.board.clone(), TITLE_NOISE.replace_all(&f.title, "").into_owned());
    let mut days: HashMap<(String, String), HashSet<NaiveDate>> = HashMap::new();
    for f in v.iter() {
        days.entry(key(f)).or_default().insert(f.at.with_timezone(&taipei()).date_naive());
    }
    v.retain(|f| !known.contains(&f.id) && !ROUTINE_TITLE.is_match(&f.title) && days.get(&key(f)).is_none_or(|d| d.len() < 3));
}

fn fast_item(f: &Fast) -> Value {
    json!({
        "id": f.id, "board": f.board, "board_title": f.board_title, "ptt_id": f.ptt_id, "title": f.title,
        "posted_ts": f.at, "net": f.net, "up": f.up, "down": f.down, "mins": f.mins,
    })
}

/// 某個看板最快爆的幾篇（看板數據頁用）
async fn board_fastest(state: &AppState, board: &str, n: usize) -> ApiResult<Vec<Value>> {
    let since = Utc::now() - Duration::days(i64::from(STATS_DAYS));
    Ok(load(state).await?.iter().filter(|f| f.at > since && f.board == board).take(n).map(fast_item).collect())
}

#[derive(Deserialize)]
pub struct ListQuery {
    range: Option<String>,
    board: Option<String>,
    sort: Option<String>,
    page: Option<usize>,
}

/// 爆文排行的排序：by_net = 最熱爆文（現在的淨推文多的在前）；否則最快爆文（已經是載入時的順序）
fn rank<'a>(mut v: Vec<&'a Fast>, by_net: bool) -> Vec<&'a Fast> {
    if by_net {
        v.sort_by(|a, b| b.net.cmp(&a.net).then(a.mins.cmp(&b.mins)).then(b.at.cmp(&a.at)).then(a.id.cmp(&b.id)));
    }
    v
}

/// GET /api/fastest?range=today|week|month&sort=fast|hot&board=&page=：爆文排行。
/// 每一篇是和首頁列表一樣的卡片資料（crate::card_items），另外帶 mins = 發文後幾分鐘爆。回應快取 30 秒（和列表共用那一套）
pub async fn fastest(State(state): State<AppState>, Query(q): Query<ListQuery>) -> ApiResult<Json<Value>> {
    let board = q.board.as_deref().filter(|b| !b.is_empty());
    if board.is_some_and(|b| !crate::valid_board(b)) {
        return Err(ApiError(StatusCode::NOT_FOUND, "not_found"));
    }
    let key = format!("fastest|{:?}|{:?}|{:?}|{:?}", q.range, board, q.sort, q.page);
    let v = crate::single_flight(key, || async { fastest_load(&state, &q).await }).await?;
    Ok(Json((*v).clone()))
}

async fn fastest_load(state: &AppState, q: &ListQuery) -> ApiResult<Value> {
    let s = state.live.get();
    let (range, days) = match q.range.as_deref() {
        Some("today") => ("today", 1),
        Some("month") => ("month", 31),
        _ => ("week", 7),
    };
    let by_net = q.sort.as_deref() == Some("hot");
    let board = q.board.as_deref().filter(|b| !b.is_empty());
    let page = q.page.unwrap_or(1).clamp(1, 200);
    let all = load(state).await?;
    let since = Utc::now() - Duration::days(days);
    let in_range: Vec<&Fast> = all.iter().filter(|f| f.at > since).collect();
    // 有上榜文章的看板（不受目前選的看板影響），多的在前
    let mut boards: HashMap<&str, (&str, usize)> = HashMap::new();
    for f in &in_range {
        boards.entry(f.board.as_str()).or_insert((f.board_title.as_str(), 0)).1 += 1;
    }
    let mut boards: Vec<_> = boards.into_iter().collect();
    boards.sort_by(|a, b| b.1 .1.cmp(&a.1 .1).then(a.0.cmp(b.0)));
    let picked = rank(in_range.iter().copied().filter(|f| board.is_none_or(|b| f.board.eq_ignore_ascii_case(b))).collect(), by_net);
    let shown: Vec<&Fast> = picked.iter().copied().skip((page - 1) * PAGE).take(PAGE).collect();
    // 這一頁的卡片資料：和首頁列表同一個做法。期間內被下架的文章查不到，就不列
    let ids: Vec<i64> = shown.iter().map(|f| f.id).collect();
    let rows = sqlx::query(
        "SELECT a.id, a.board, a.board_title, a.ptt_id, a.source_url, a.title, a.author, a.posted_ts, a.hot_at,
                a.net_push, a.push_up, a.push_down, a.push_arrow, a.deleted_on_ptt, a.published, a.body
           FROM pub.articles a WHERE a.id = ANY($1)",
    )
    .bind(&ids)
    .fetch_all(&state.pool)
    .await?;
    let mk = crate::Masker::new(&s);
    let mut cards: HashMap<i64, Value> = crate::card_items(state, &s, &mk, &rows).await?.into_iter().filter_map(|v| Some((v["id"].as_i64()?, v))).collect();
    let items: Vec<Value> = shown
        .iter()
        .enumerate()
        .filter_map(|(i, f)| {
            let mut v = cards.remove(&f.id)?;
            v["mins"] = json!(f.mins);
            v["rank"] = json!((page - 1) * PAGE + i + 1);
            Some(v)
        })
        .collect();
    Ok(json!({
        "site": crate::site_info(&s), "range": range, "sort": if by_net { "hot" } else { "fast" }, "board": board, "hot_net": HOT_NET,
        "page": page, "total": picked.len(), "has_more": picked.len() > page * PAGE,
        "items": items,
        "boards": boards.iter().take(12).map(|(n, (t, c))| json!({ "name": n, "title": t, "n": c })).collect::<Vec<_>>(),
        "nav_boards": crate::nav_boards(state, &s, crate::public_cutoff(&s)).await?,
    }))
}

type StatsCache = HashMap<String, (std::time::Instant, Arc<Value>)>;
static STATS: LazyLock<std::sync::Mutex<StatsCache>> = LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// GET /api/board-stats/{看板}
pub async fn board_stats(State(state): State<AppState>, Path(board): Path<String>) -> ApiResult<Json<Value>> {
    let missing = ApiError(StatusCode::NOT_FOUND, "not_found");
    if !crate::valid_board(&board) {
        return Err(missing);
    }
    let s = state.live.get();
    let cached = STATS.lock().unwrap().get(&board).filter(|(t, _)| t.elapsed().as_secs() < 600).map(|(_, v)| v.clone());
    let data = match cached {
        Some(v) => v,
        None => {
            let Some(v) = stats_load(&state, &board).await? else { return Err(missing) };
            let v = Arc::new(v);
            let mut c = STATS.lock().unwrap();
            // 看板不多（上千個）；仍設個上限，滿了就整個清掉重來
            if c.len() >= 500 {
                c.clear();
            }
            c.insert(board.clone(), (std::time::Instant::now(), v.clone()));
            v
        }
    };
    let mut out = (*data).clone();
    out["site"] = crate::site_info(&s);
    out["nav_boards"] = json!(crate::nav_boards(&state, &s, crate::public_cutoff(&s)).await?);
    Ok(Json(out))
}

async fn stats_load(state: &AppState, board: &str) -> ApiResult<Option<Value>> {
    let Some(title): Option<String> = sqlx::query_scalar("SELECT title FROM pub.boards WHERE name = $1").bind(board).fetch_optional(&state.pool).await? else {
        return Ok(None);
    };
    let tz = taipei();
    let today = Utc::now().with_timezone(&tz).date_naive();
    let first = today - Duration::days(i64::from(STATS_DAYS) - 1);
    // 以台北時間的整天為界（含今天，共 30 天）
    let since = tz.from_local_datetime(&first.and_hms_opt(0, 0, 0).expect("midnight")).single().map(|t| t.with_timezone(&Utc)).unwrap_or_else(Utc::now);
    let rows = sqlx::query(
        r"SELECT (posted_ts AT TIME ZONE 'Asia/Taipei')::date AS d, extract(hour FROM posted_ts AT TIME ZONE 'Asia/Taipei')::int AS h,
                 hot, net_push, push_up + push_down + push_arrow AS pushes, substring(title from '^\[([^\]]{1,8})\]') AS c
            FROM pub.articles WHERE board = $1 AND posted_ts >= $2",
    )
    .bind(board)
    .bind(since)
    .fetch_all(&state.pool)
    .await?;
    let mut by_day: HashMap<NaiveDate, (i64, i64)> = HashMap::new();
    let mut hours = [0i64; 24];
    let mut nets: Vec<i32> = Vec::with_capacity(rows.len());
    let (mut pushes, mut hot) = (0i64, 0i64);
    let mut cats: HashMap<String, i64> = HashMap::new();
    for r in &rows {
        let e = by_day.entry(r.get("d")).or_default();
        e.0 += 1;
        if r.get::<bool, _>("hot") {
            e.1 += 1;
            hot += 1;
        }
        hours[r.get::<i32, _>("h").clamp(0, 23) as usize] += 1;
        nets.push(r.get("net_push"));
        pushes += i64::from(r.get::<i32, _>("pushes"));
        if let Some(c) = r.get::<Option<String>, _>("c").map(|c| c.trim().to_owned()).filter(|c| !c.is_empty()) {
            *cats.entry(c).or_default() += 1;
        }
    }
    nets.sort_unstable();
    let total = rows.len() as i64;
    let days: Vec<Value> = (0..i64::from(STATS_DAYS))
        .map(|i| {
            let d = first + Duration::days(i);
            let (n, h) = by_day.get(&d).copied().unwrap_or_default();
            json!({ "d": d.to_string(), "n": n, "hot": h })
        })
        .collect();
    let mut cats: Vec<(String, i64)> = cats.into_iter().filter(|(_, n)| *n >= 5).collect();
    cats.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    // 話題：只列有話題頁的（連結才點得進去）
    let listed: HashSet<String> = crate::topic_list(state).await?.into_iter().map(|(w, _)| w).collect();
    let topics: Vec<Value> = sqlx::query(
        "SELECT x.name, count(*) AS n FROM pub.article_topic_list x JOIN pub.articles a ON a.id = x.article_id
          WHERE a.board = $1 AND a.posted_ts >= $2 AND x.rank <= 1 GROUP BY x.name ORDER BY count(*) DESC, x.name LIMIT 60",
    )
    .bind(board)
    .bind(since)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .filter(|r| listed.contains(&r.get::<String, _>("name")))
    .take(12)
    .map(|r| json!({ "t": r.get::<String, _>("name"), "n": r.get::<i64, _>("n") }))
    .collect();
    Ok(Some(json!({
        "board": board, "board_title": title, "days_span": STATS_DAYS, "from": first.to_string(), "to": today.to_string(),
        "total": total, "hot": hot, "indexable": total >= STATS_MIN_ARTICLES,
        "avg_net": if total > 0 { nets.iter().map(|n| i64::from(*n)).sum::<i64>() as f64 / total as f64 } else { 0.0 },
        "median_net": nets.get(nets.len() / 2).copied().unwrap_or(0),
        "avg_pushes": if total > 0 { pushes as f64 / total as f64 } else { 0.0 },
        "days": days, "hours": hours.to_vec(),
        "categories": cats.iter().take(12).map(|(c, n)| json!({ "c": c, "n": n })).collect::<Vec<_>>(),
        "topics": topics,
        "fastest": board_fastest(state, board, 5).await?,
        "links": crate::links::board_top(state, board, i64::from(STATS_DAYS), 5).await?,
    })))
}

/// 夠資料、可以收錄的看板數據頁（sitemap 用）
pub async fn indexable_boards(state: &AppState) -> ApiResult<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT board FROM pub.articles WHERE posted_ts > now() - make_interval(days => $1) GROUP BY board HAVING count(*) >= $2 ORDER BY board",
    )
    .bind(STATS_DAYS)
    .bind(STATS_MIN_ARTICLES)
    .fetch_all(&state.pool)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn push_time_becomes_minutes_after_posting() {
        // 發文 12/24 14:00:40（台北）
        let posted = at("2026-12-24T14:00:40+08:00");
        assert_eq!(minutes_after(posted, "12/24 14:00"), Some(0), "同一分鐘");
        assert_eq!(minutes_after(posted, "12/24 14:07"), Some(7));
        assert_eq!(minutes_after(posted, " 12/25 02:00"), Some(720));
        assert_eq!(minutes_after(at("2026-12-31T23:50:00+08:00"), "01/01 00:05"), Some(15), "跨年");
        assert_eq!(minutes_after(posted, "沒有時間"), None);
        assert_eq!(minutes_after(posted, "13/45 99:99"), None);
    }

    fn fast(id: i64, board: &str, title: &str, day: u32, mins: i64) -> Fast {
        Fast { id, board: board.into(), board_title: board.into(), ptt_id: format!("M.{id}"), title: title.into(),
               at: at(&format!("2026-12-{day:02}T12:00:00+08:00")), net: 120, up: 130, down: 10, mins }
    }

    #[test]
    fn hottest_sorts_by_net_pushes_and_fastest_keeps_its_order() {
        let n = |id, mins, net| Fast { net, ..fast(id, "Gossiping", "t", 22, mins) };
        // 載入時已經照「幾分鐘爆」排好
        let all = [n(1, 5, 150), n(2, 9, 900), n(3, 30, 900), n(4, 60, 101)];
        let ids = |v: Vec<&Fast>| v.iter().map(|f| f.id).collect::<Vec<_>>();
        assert_eq!(ids(rank(all.iter().collect(), false)), vec![1, 2, 3, 4]);
        assert_eq!(ids(rank(all.iter().collect(), true)), vec![2, 3, 1, 4], "推文一樣多時，爆得快的在前");
    }

    #[test]
    fn routine_posts_are_left_out() {
        let mut v = vec![
            fast(1, "Stock", "[閒聊] 2026/12/20 盤後閒聊", 20, 5),
            fast(2, "NBA", "[Live] 湖人 @ 金塊", 21, 9),
            fast(3, "Stock", "[情報] 1220 三大法人買賣金額", 20, 30),
            fast(4, "Stock", "[情報] 1221 三大法人買賣金額", 21, 31),
            fast(5, "Stock", "[情報] 1222 三大法人買賣金額", 22, 32),
            fast(6, "Gossiping", "[新聞] 大事件", 22, 12),
            fast(7, "Gossiping", "Re: [新聞] 大事件", 22, 40),
            fast(8, "C_Chat", "[閒聊] 首頁名單裡的例行文", 22, 3),
        ];
        drop_routine(&mut v, &HashSet::from([8]));
        assert_eq!(v.iter().map(|f| f.id).collect::<Vec<_>>(), vec![6, 7]);
    }
}
