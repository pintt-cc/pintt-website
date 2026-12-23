//! 會員閱讀：所有看板列表（不需登入）、看板文章列表與單篇文章（需登入，依會員權限）。
//!
//! 能看的文章：
//! - 公開站本來就看得到的爆文（發文 site.public_days 天內）：任何會員都能看
//! - 其他文章：分類（未滿 3 天、已定案、各種刪除原因）的權限要開；不是爆文的還要有「整個看板」權限
//! 應要求撤下／清除的文章、遮蔽的作者與推文，資料庫檢視（mem.*）已經排除。

use crate::auth::Member;
use crate::error::{ApiError, ApiResult};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Duration, Utc};
use pintt_common::settings::Settings;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;

const PAGE: i64 = 30;
/// 每位會員每分鐘最多幾次閱讀請求（防止用程式大量擷取）
const READS_PER_MIN: u32 = 120;
/// 「所有看板」快取秒數（不需登入的 API，避免被大量呼叫時每次都查資料庫）
const BOARDS_CACHE_SECS: u64 = 60;

static BOARDS_CACHE: std::sync::Mutex<Option<(std::time::Instant, Value)>> = std::sync::Mutex::new(None);

fn throttle(state: &AppState, m: &Member) -> ApiResult<()> {
    if state.limiter.check(&format!("read:{}", m.id), READS_PER_MIN, std::time::Duration::from_secs(60)) {
        Ok(())
    } else {
        Err(ApiError::TooMany)
    }
}

struct Perms {
    alive_new: bool,
    alive_old: bool,
    del_expired: bool,
    del_self: bool,
    del_mod: bool,
    del_unknown: bool,
    board: bool,
    images: bool,
}

async fn perms(state: &AppState, id: i64) -> ApiResult<Perms> {
    let r = sqlx::query(
        "SELECT perm_alive_new, perm_alive_old, perm_del_expired, perm_del_self, perm_del_mod, perm_del_unknown, perm_board, perm_images
           FROM members.accounts WHERE id = $1 AND status = 'active'",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(ApiError::Unauthorized("請先登入"))?;
    Ok(Perms {
        alive_new: r.get("perm_alive_new"),
        alive_old: r.get("perm_alive_old"),
        del_expired: r.get("perm_del_expired"),
        del_self: r.get("perm_del_self"),
        del_mod: r.get("perm_del_mod"),
        del_unknown: r.get("perm_del_unknown"),
        board: r.get("perm_board"),
        images: r.get("perm_images"),
    })
}

/// 權限條件（SQL 片段，編譯時組成固定字串）。參數依序：cutoff、alive_new、alive_old、del_expired、del_self、del_mod、del_unknown、board
macro_rules! visible_sql {
    ($c:literal, $an:literal, $ao:literal, $de:literal, $ds:literal, $dm:literal, $du:literal, $board:literal) => {
        concat!(
            "((a.is_public_hot AND (", $c, "::timestamptz IS NULL OR a.posted_ts >= ", $c, "))",
            " OR ((a.hot_at IS NOT NULL OR ", $board, ")",
            " AND ((a.category = 'alive_new' AND ", $an, ") OR (a.category = 'alive_old' AND ", $ao, ")",
            " OR (a.category = 'del_expired' AND ", $de, ") OR (a.category = 'del_self' AND ", $ds, ")",
            " OR (a.category = 'del_mod' AND ", $dm, ") OR (a.category = 'del_unknown' AND ", $du, "))))"
        )
    };
}

const BOARD_SQL: &str = concat!(
    "SELECT x.*,
            (SELECT coalesce(i.direct_url, i.url) FROM mem.image_urls i WHERE i.article_id = x.id ORDER BY i.first_seen_at, i.url LIMIT 1) AS img_url,
            (SELECT encode(ai.sha256, 'hex') FROM mem.article_images ai WHERE ai.article_id = x.id LIMIT 1) AS img_sha,
            (SELECT '/api/m/lp/' || lp.id || '?v=' || coalesce(extract(epoch FROM lp.fetched_at)::bigint, 0)
               FROM mem.link_previews lp WHERE $13 AND lp.article_id = x.id AND lp.has_image ORDER BY lp.id LIMIT 1) AS lp_thumb
       FROM (SELECT a.id, a.ptt_id, a.title, a.author, a.posted_ts, a.hot_at, a.net_push, a.push_up, a.push_down, a.push_arrow,
                    a.category, a.deleted_on_ptt, a.is_public_hot, a.body, count(*) OVER () AS total
               FROM mem.articles a
              WHERE a.board = $1 AND ",
    visible_sql!("$2", "$3", "$4", "$5", "$6", "$7", "$8", "$9"),
    " AND ($11::timestamptz IS NULL OR a.posted_ts >= $11)
              ORDER BY CASE WHEN $12 THEN a.net_push END DESC NULLS LAST, a.posted_ts DESC, a.id DESC LIMIT 31 OFFSET $10) x
      ORDER BY CASE WHEN $12 THEN x.net_push END DESC NULLS LAST, x.posted_ts DESC, x.id DESC"
);

/// 搜尋標題（$12 = true 時也搜推文）：會員看得到的文章（$1 看板，可空；$11 關鍵字樣式）。
/// 內層篩選、排序、分頁（total 是符合的總數）；外層只替這一頁找出符合的那則推文與一張縮圖。
const SEARCH_SQL: &str = concat!(
    "SELECT x.*,
            CASE WHEN x.body_hit AND NOT x.title_hit THEN x.body END AS body_text,
            CASE WHEN $12 AND NOT x.title_hit AND NOT x.body_hit THEN
              (SELECT json_build_object('tag', p.tag, 'user', p.user_id, 'content', p.content) FROM mem.pushes p
                WHERE p.article_id = x.id AND NOT p.masked
                  AND (p.content ILIKE ALL($11::text[]))
                ORDER BY p.ord LIMIT 1) END AS hit,
            (SELECT coalesce(i.direct_url, i.url) FROM mem.image_urls i WHERE i.article_id = x.id ORDER BY i.first_seen_at, i.url LIMIT 1) AS img_url,
            (SELECT encode(ai.sha256, 'hex') FROM mem.article_images ai WHERE ai.article_id = x.id LIMIT 1) AS img_sha,
            (SELECT '/api/m/lp/' || lp.id || '?v=' || coalesce(extract(epoch FROM lp.fetched_at)::bigint, 0)
               FROM mem.link_previews lp WHERE $14 AND lp.article_id = x.id AND lp.has_image ORDER BY lp.id LIMIT 1) AS lp_thumb
       FROM (SELECT a.id, a.board, a.board_title, a.ptt_id, a.title, a.author, a.posted_ts, a.hot_at, a.net_push, a.push_up,
                    a.push_down, a.push_arrow, a.category, a.deleted_on_ptt, a.is_public_hot,
                    coalesce((a.title ILIKE ALL($11::text[])), false) AS title_hit,
                    $13 AND coalesce((a.body ILIKE ALL($11::text[])) AND (regexp_replace(split_part(a.body, E'\\n--\\n', 1), '※ 引述《[^》]*》', '', 'g') ILIKE ALL($11::text[])), false) AS body_hit,
                    a.body, count(*) OVER () AS total
               FROM mem.articles a
              WHERE ($1::text IS NULL OR a.board = $1) AND ",
    visible_sql!("$2", "$3", "$4", "$5", "$6", "$7", "$8", "$9"),
    " AND ((a.title ILIKE ALL($11::text[]))
                   OR ($13 AND (a.body ILIKE ALL($11::text[])) AND (regexp_replace(split_part(a.body, E'\\n--\\n', 1), '※ 引述《[^》]*》', '', 'g') ILIKE ALL($11::text[])))
                   OR ($12 AND (
                               ($1::text IS NULL AND NOT (cardinality($11::text[]) = 1 AND ($11::text[])[1] ~ '^%[A-Za-z0-9]%$') AND a.id IN (SELECT DISTINCT p.article_id FROM mem.pushes p WHERE NOT p.masked AND p.content ILIKE ALL($11::text[])))
                               OR (($1::text IS NOT NULL OR (cardinality($11::text[]) = 1 AND ($11::text[])[1] ~ '^%[A-Za-z0-9]%$')) AND EXISTS (SELECT 1 FROM mem.pushes p WHERE p.article_id = a.id AND NOT p.masked
                                        AND (p.content ILIKE ALL($11::text[])))))))
              ORDER BY a.posted_ts DESC, a.id DESC LIMIT 30 OFFSET $10) x
      ORDER BY x.posted_ts DESC, x.id DESC"
);

const ARTICLE_SQL: &str = concat!(
    "SELECT a.* FROM mem.articles a WHERE a.board = $1 AND a.ptt_id = $2 AND ",
    visible_sql!("$3", "$4", "$5", "$6", "$7", "$8", "$9", "$10")
);

const IMAGE_SQL: &str = concat!(
    "SELECT i.mime, i.storage, i.storage_key FROM mem.images i WHERE i.sha256 = $1
     AND EXISTS (SELECT 1 FROM mem.image_articles x JOIN mem.articles a ON a.id = x.article_id WHERE x.sha256 = i.sha256 AND ",
    visible_sql!("$2", "$3", "$4", "$5", "$6", "$7", "$8", "$9"), ")"
);

const PREVIEW_SQL: &str = concat!(
    "SELECT i.image FROM mem.link_preview_images i WHERE i.id = $1
     AND EXISTS (SELECT 1 FROM mem.link_previews x JOIN mem.articles a ON a.id = x.article_id WHERE x.id = i.id AND ",
    visible_sql!("$2", "$3", "$4", "$5", "$6", "$7", "$8", "$9"), ")"
);

pub(crate) async fn readable_image(state: &AppState, member: i64, sha: &[u8]) -> ApiResult<sqlx::postgres::PgRow> {
    let p = perms(state, member).await?;
    if !p.images { return Err(ApiError::Forbidden("你的帳號目前沒有看備份圖片的權限")); }
    bind_visible(sqlx::query(IMAGE_SQL).bind(sha), public_cutoff(&state.live.get()), &p)
        .fetch_optional(&state.pool).await?.ok_or(ApiError::NotFound)
}

pub(crate) async fn readable_article_id(state: &AppState, member: i64, board: &str, pid: &str) -> ApiResult<i64> {
    if !valid_board(board) || !valid_ptt_id(pid) { return Err(ApiError::NotFound); }
    let p = perms(state, member).await?;
    if !p.images { return Err(ApiError::Forbidden("你的帳號目前沒有看備份圖片的權限")); }
    if let Some(row) = bind_visible(sqlx::query(ARTICLE_SQL).bind(board).bind(pid), public_cutoff(&state.live.get()), &p)
        .fetch_optional(&state.pool).await? {
        return Ok(row.get("id"));
    }
    locked(state, &p, board, pid).await?;
    Err(ApiError::Forbidden("沒有閱讀此文章的權限"))
}

fn bind_visible<'q>(
    q: sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
    cutoff: Option<DateTime<Utc>>,
    p: &Perms,
) -> sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments> {
    q.bind(cutoff)
        .bind(p.alive_new)
        .bind(p.alive_old)
        .bind(p.del_expired)
        .bind(p.del_self)
        .bind(p.del_mod)
        .bind(p.del_unknown)
        .bind(p.board)
}

fn public_cutoff(s: &Settings) -> Option<DateTime<Utc>> {
    match s.int("site.public_days") {
        d if d > 0 => Some(Utc::now() - Duration::days(d)),
        _ => None,
    }
}

fn valid_board(b: &str) -> bool {
    (1..=32).contains(&b.len()) && b.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

fn valid_ptt_id(p: &str) -> bool {
    p.len() <= 40 && p.starts_with("M.") && p.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.')
}

// ---------- PTT ID 遮蔽（與公開站相同的規則） ----------

struct Masker {
    on: bool,
    keep: usize,
}

impl Masker {
    fn new(s: &Settings) -> Masker {
        Masker { on: s.bool("site.mask_ids"), keep: s.int("site.mask_keep").clamp(1, 8) as usize }
    }
    fn id(&self, id: &str) -> String {
        if !self.on {
            return id.to_string();
        }
        let n = id.chars().count();
        let keep = self.keep.min(n / 2).max(1).min(n);
        id.chars().take(keep).collect::<String>() + &"X".repeat(n - keep)
    }
    fn author(&self, a: &str) -> String {
        if self.on { self.id(a.split_whitespace().next().unwrap_or("")) } else { a.to_string() }
    }
    /// 引述、編輯紀錄、轉錄信頭等固定格式裡的 ID，以及文字形式的推文行（作者編輯後的推文、內文引用的推文）：
    /// 帳號照遮蔽設定、IP 一律拿掉（這種行的 IP 沒有加密存放，不給任何人看）
    fn body(&self, b: &str) -> String {
        let b = pintt_common::ptt_text::redact_line_ips(&pintt_common::ptt_text::redact_push_lines(b, |u| self.id(u)));
        if self.on { pintt_common::ptt_text::mask_body_ids(&b, |u| self.id(u)) } else { b }
    }
}

/// 內文裡的 `⟦push:N⟧`（作者在第 N 則推文之後補的文字）→（本文, [(N, 文字)]）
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

// ---------- 所有看板 ----------

/// 所有看板（含沒有爆文的）：不需登入
pub async fn boards(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    if let Some((t, v)) = BOARDS_CACHE.lock().unwrap().as_ref() {
        if t.elapsed().as_secs() < BOARDS_CACHE_SECS {
            return Ok(Json(v.clone()));
        }
    }
    let items: Vec<Value> = sqlx::query("SELECT name, title, hot_30d FROM mem.boards ORDER BY hot_30d DESC, lower(name)")
        .fetch_all(&state.pool)
        .await?
        .iter()
        .map(|r| json!({ "name": r.get::<String, _>("name"), "title": r.get::<String, _>("title"), "hot": r.get::<i64, _>("hot_30d") }))
        .collect();
    let v = json!({ "items": items });
    *BOARDS_CACHE.lock().unwrap() = Some((std::time::Instant::now(), v.clone()));
    Ok(Json(v))
}

// ---------- 看板文章列表 ----------

#[derive(Deserialize)]
pub struct BoardQuery {
    page: Option<i64>,
    /// today／week／month／all（預設 all）
    range: Option<String>,
    /// new（預設）／hot（推噓淨值高到低）
    sort: Option<String>,
}

fn range_since(r: Option<&str>) -> ApiResult<Option<DateTime<Utc>>> {
    Ok(match r.unwrap_or("all") {
        "today" => Some(Utc::now() - Duration::days(1)),
        "week" => Some(Utc::now() - Duration::days(7)),
        "month" => Some(Utc::now() - Duration::days(30)),
        "all" => None,
        _ => return Err(ApiError::BadRequest("時間範圍不正確")),
    })
}

fn row_thumbs(
    r: &sqlx::postgres::PgRow,
    cutoff: Option<DateTime<Utc>>,
    can_backup_img: bool,
) -> (Option<String>, Option<String>) {
    let posted: DateTime<Utc> = r.get("posted_ts");
    let pub_hot = r.get::<bool, _>("is_public_hot") && cutoff.is_none_or(|c| posted >= c);
    let img_url: Option<String> = r.get("img_url");
    let img_sha: Option<String> = r.get("img_sha");
    let lp_thumb: Option<String> = r.get("lp_thumb");
    let mut cands: Vec<String> = Vec::with_capacity(4);
    if pub_hot {
        if let Some(h) = &img_sha {
            cands.push(format!("/api/th/{h}.webp"));
        }
    }
    if let Some(u) = img_url {
        cands.push(u);
    }
    if can_backup_img {
        if let Some(h) = &img_sha {
            cands.push(format!("/api/m/img/{h}"));
        }
    }
    if let Some(lp) = lp_thumb {
        cands.push(lp);
    }
    (cands.first().cloned(), cands.get(1).cloned())
}

pub async fn board(
    State(state): State<AppState>,
    m: Member,
    Path(board): Path<String>,
    Query(q): Query<BoardQuery>,
) -> ApiResult<Json<Value>> {
    if !valid_board(&board) {
        return Err(ApiError::NotFound);
    }
    throttle(&state, &m)?;
    let title: Option<String> = sqlx::query_scalar("SELECT title FROM mem.boards WHERE name = $1")
        .bind(&board)
        .fetch_optional(&state.pool)
        .await?;
    let Some(title) = title else { return Err(ApiError::NotFound) };
    let p = perms(&state, m.id).await?;
    let s = state.live.get();
    let cutoff = public_cutoff(&s);
    let mk = Masker::new(&s);
    let page = q.page.unwrap_or(1).clamp(1, 1000);
    let since = range_since(q.range.as_deref())?;
    let hot = match q.sort.as_deref().unwrap_or("new") {
        "new" => false,
        "hot" => true,
        _ => return Err(ApiError::BadRequest("排序方式不正確")),
    };
    let rows = bind_visible(sqlx::query(BOARD_SQL).bind(&board), cutoff, &p)
        .bind((page - 1) * PAGE)
        .bind(since)
        .bind(hot)
        .bind(s.bool("links.preview_enabled"))
        .fetch_all(&state.pool)
        .await?;
    let has_more = rows.len() as i64 > PAGE;
    let total: i64 = rows.first().map(|r| r.get("total")).unwrap_or(0);
    let pages = ((total + PAGE - 1) / PAGE).clamp(1, 1000);
    let items: Vec<Value> = rows
        .iter()
        .take(PAGE as usize)
        .map(|r| {
            let t_opt: Option<String> = r.get("title");
            let excerpt = r.get::<Option<String>, _>("body").and_then(|b| pintt_common::ptt_text::excerpt(t_opt.as_deref(), &mk.body(&b), 140));
            let (thumb, thumb_fb) = row_thumbs(r, cutoff, p.images);
            json!({
                "id": r.get::<i64, _>("id"),
                "ptt_id": r.get::<String, _>("ptt_id"),
                "title": t_opt,
                "author": mk.author(&r.get::<Option<String>, _>("author").unwrap_or_default()),
                "posted_ts": r.get::<DateTime<Utc>, _>("posted_ts"),
                "hot": r.get::<Option<DateTime<Utc>>, _>("hot_at").is_some(),
                "net": r.get::<i32, _>("net_push"),
                "up": r.get::<i32, _>("push_up"),
                "down": r.get::<i32, _>("push_down"),
                "arrow": r.get::<i32, _>("push_arrow"),
                "category": r.get::<String, _>("category"),
                "deleted_on_ptt": r.get::<bool, _>("deleted_on_ptt"),
                "excerpt": excerpt,
                "thumb": thumb,
                "thumb_fb": thumb_fb,
            })
        })
        .collect();
    Ok(Json(json!({
        "board": board, "board_title": title, "items": items, "has_more": has_more, "page": page, "pages": pages,
        "full_board": p.board,
    })))
}

// ---------- 搜尋 ----------

#[derive(Deserialize)]
pub struct SearchQuery {
    q: Option<String>,
    board: Option<String>,
    page: Option<i64>,
    /// 1：推文內容也搜
    pushes: Option<u8>,
    /// 1：文章內文也搜
    body: Option<u8>,
}

pub async fn search(State(state): State<AppState>, m: Member, Query(q): Query<SearchQuery>) -> ApiResult<Json<Value>> {
    let Some(pats) = pintt_common::search::patterns(q.q.as_deref().unwrap_or("")) else {
        return Err(ApiError::BadRequest("請輸入 1～50 個字的關鍵字"));
    };
    let board = q.board.as_deref().filter(|b| !b.is_empty());
    if board.is_some_and(|b| !valid_board(b)) {
        return Err(ApiError::NotFound);
    }
    throttle(&state, &m)?;
    let _permit = pintt_common::search::try_search(Some(m.id)).ok_or(ApiError::SearchBusy)?;
    let p = perms(&state, m.id).await?;
    let s = state.live.get();
    let cutoff = public_cutoff(&s);
    let mk = Masker::new(&s);
    let page = q.page.unwrap_or(1).clamp(1, 50);
    let mut tx = pintt_common::search::transaction(&state.pool).await?;
    let rows = bind_visible(sqlx::query(SEARCH_SQL).bind(board), cutoff, &p)
        .bind((page - 1) * PAGE)
        .bind(&pats)
        .bind(q.pushes == Some(1))
        .bind(q.body == Some(1))
        .bind(s.bool("links.preview_enabled"))
        .fetch_all(&mut *tx)
        .await.map_err(|e| if pintt_common::search::timed_out(&e) { ApiError::SearchTimeout } else { e.into() })?;
    tx.commit().await?;
    let total: i64 = rows.first().map(|r| r.get("total")).unwrap_or(0);
    let pages = ((total + PAGE - 1) / PAGE).min(50);
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            let t_opt: Option<String> = r.get("title");
            let excerpt = r.get::<Option<String>, _>("body").and_then(|b| pintt_common::ptt_text::excerpt(t_opt.as_deref(), &mk.body(&b), 140));
            let (thumb, thumb_fb) = row_thumbs(r, cutoff, p.images);
            let mut v = json!({
                "id": r.get::<i64, _>("id"),
                "board": r.get::<String, _>("board"),
                "board_title": r.get::<String, _>("board_title"),
                "ptt_id": r.get::<String, _>("ptt_id"),
                "title": t_opt,
                "author": mk.author(&r.get::<Option<String>, _>("author").unwrap_or_default()),
                "posted_ts": r.get::<DateTime<Utc>, _>("posted_ts"),
                "hot": r.get::<Option<DateTime<Utc>>, _>("hot_at").is_some(),
                "net": r.get::<i32, _>("net_push"),
                "up": r.get::<i32, _>("push_up"),
                "down": r.get::<i32, _>("push_down"),
                "arrow": r.get::<i32, _>("push_arrow"),
                "category": r.get::<String, _>("category"),
                "deleted_on_ptt": r.get::<bool, _>("deleted_on_ptt"),
                "excerpt": excerpt,
                "thumb": thumb,
                "thumb_fb": thumb_fb,
            });
            let body_snip = r.get::<Option<String>, _>("body_text").and_then(|b| pintt_common::search::snippet(&mk.body(&pintt_common::ptt_text::main_text(&b)), q.q.as_deref().unwrap_or(""), 80));
            if let Some(t) = body_snip {
                v["hit"] = json!({ "kind": "body", "content": t });
            } else if let Some(sqlx::types::Json(mut h)) = r.get::<Option<sqlx::types::Json<Value>>, _>("hit") {
                if let Some(u) = h["user"].as_str().map(|u| mk.id(u)) {
                    h["user"] = json!(u);
                }
                v["hit"] = h;
            }
            v
        })
        .collect();
    Ok(Json(json!({ "items": items, "page": page, "has_more": page < pages, "pages": pages, "total": total })))
}

// ---------- 單篇文章 ----------

pub async fn article(
    State(state): State<AppState>,
    m: Member,
    Path((board, pid)): Path<(String, String)>,
) -> ApiResult<Response> {
    if !valid_board(&board) || !valid_ptt_id(&pid) {
        return Err(ApiError::NotFound);
    }
    throttle(&state, &m)?;
    let p = perms(&state, m.id).await?;
    let s = state.live.get();
    let mk = Masker::new(&s);
    let Some(r) = bind_visible(sqlx::query(ARTICLE_SQL).bind(&board).bind(&pid), public_cutoff(&s), &p)
        .fetch_optional(&state.pool)
        .await?
    else {
        // 不在資料庫裡：可能已搬到冷儲存
        return match locked(&state, &p, &board, &pid).await {
            Err(ApiError::NotFound) => cold_article(&state, &s, &p, &mk, &board, &pid).await,
            other => other,
        };
    };
    let id: i64 = r.get("id");
    let raw_author = r.get::<Option<String>, _>("author").unwrap_or_default();
    let author_id = raw_author.split_whitespace().next().unwrap_or("").to_string();
    let (body, replies) = match r.get::<Option<String>, _>("body") {
        Some(b) => {
            let (main, replies) = split_replies(&mk.body(&pintt_common::ptt_text::without_signature(&b)));
            (Some(main), replies)
        }
        None => (None, Vec::new()),
    };
    let pushes: Vec<Value> = sqlx::query(
        "SELECT tag, user_id, content, time_text, masked FROM mem.pushes WHERE article_id = $1 ORDER BY ord LIMIT 5000",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|x| {
        let user = x.get::<Option<String>, _>("user_id");
        let op = user.as_deref().is_some_and(|u| u.eq_ignore_ascii_case(&author_id));
        json!({ "tag": x.get::<String, _>("tag"), "user": user.map(|u| mk.id(&u)), "op": op,
                "content": x.get::<Option<String>, _>("content"), "time": x.get::<String, _>("time_text"),
                "masked": x.get::<bool, _>("masked") })
    })
    .collect();
    // 熱度曲線與圖片（這篇已確認看得到，不再檢查權限）
    // 縮網址還原後的實際網址
    let shortlinks: Vec<Value> = if state.live.get().bool("links.shortlinks_enabled") {
        sqlx::query("SELECT DISTINCT url, final_url FROM mem.short_links WHERE article_id = $1 ORDER BY url LIMIT 200")
            .bind(id)
            .fetch_all(&state.pool)
            .await?
            .iter()
            .map(|r| json!({ "url": r.get::<String, _>("url"), "final": r.get::<String, _>("final_url") }))
            .collect()
    } else {
        Vec::new()
    };
    let heat: Vec<Value> = sqlx::query("SELECT taken_at, net_push FROM mem.heat WHERE article_id = $1 ORDER BY taken_at")
        .bind(id)
        .fetch_all(&state.pool)
        .await?
        .iter()
        .map(|h| json!([h.get::<DateTime<Utc>, _>("taken_at"), h.get::<i32, _>("net_push")]))
        .collect();
    let snapshots = heat.len();
    // 文章裡常見網站連結的預覽卡片（Open Graph）
    let previews: Vec<Value> = if state.live.get().bool("links.preview_enabled") {
        sqlx::query(
            "SELECT DISTINCT ON (url) id, url, title, description, site_name, has_image, image_w, image_h, fetched_at, image_url
               FROM mem.link_previews WHERE article_id = $1 ORDER BY url LIMIT 50",
        )
        .bind(id)
        .fetch_all(&state.pool)
        .await?
        .iter()
        .map(|p| {
            let pid: i64 = p.get("id");
            let v = p.get::<Option<DateTime<Utc>>, _>("fetched_at").map(|t| t.timestamp()).unwrap_or(0);
            json!({
                "url": p.get::<String, _>("url"), "title": p.get::<Option<String>, _>("title"),
                "description": p.get::<Option<String>, _>("description"), "site": p.get::<Option<String>, _>("site_name"),
                // 縮圖：本站存的（清單內網站）；沒有就用分享圖原網址（ext = 讀者的瀏覽器直接載入）
                "img": p.get::<bool, _>("has_image").then(|| format!("/api/m/lp/{pid}?v={v}")).or_else(|| p.get::<Option<String>, _>("image_url")),
                "ext": !p.get::<bool, _>("has_image") && p.get::<Option<String>, _>("image_url").is_some(),
                "w": p.get::<Option<i32>, _>("image_w"), "h": p.get::<Option<i32>, _>("image_h"),
            })
        })
        .collect()
    } else {
        Vec::new()
    };
    let image_rows = sqlx::query("SELECT url, direct_url FROM mem.image_urls WHERE article_id = $1 ORDER BY first_seen_at, url LIMIT 200")
        .bind(id)
        .fetch_all(&state.pool)
        .await?;
    let images: Vec<String> = image_rows.iter().map(|r| r.get::<String, _>("url")).collect();
    // ibb.co 分享頁 → 真正的圖片網址
    let image_direct: serde_json::Map<String, Value> = image_rows
        .iter()
        .filter_map(|r| r.get::<Option<String>, _>("direct_url").map(|d| (r.get::<String, _>("url"), Value::String(d))))
        .collect();
    let article = json!({
        "id": id,
        "board": r.get::<String, _>("board"),
        "board_title": r.get::<String, _>("board_title"),
        "ptt_id": r.get::<String, _>("ptt_id"),
        "source_url": r.get::<String, _>("source_url"),
        "title": r.get::<Option<String>, _>("title").unwrap_or_default(),
        "author": mk.author(&raw_author),
        "posted_ts": r.get::<DateTime<Utc>, _>("posted_ts"),
        "hot_at": r.get::<Option<DateTime<Utc>>, _>("hot_at"),
        "net": r.get::<i32, _>("net_push"),
        "up": r.get::<i32, _>("push_up"),
        "down": r.get::<i32, _>("push_down"),
        "arrow": r.get::<i32, _>("push_arrow"),
        "deleted_on_ptt": r.get::<bool, _>("deleted_on_ptt"),
        "published": r.get::<bool, _>("published"),
        "category": r.get::<String, _>("category"),
        "body": body,
        "replies": replies.iter().map(|(after, text)| json!({ "after": after, "text": text })).collect::<Vec<_>>(),
        "last_fetched_at": r.get::<Option<DateTime<Utc>>, _>("last_fetched_at"),
        "image_count": images.len(),
    });
    Ok(Json(json!({
        "site": { "version": env!("CARGO_PKG_VERSION"), "source_url": s.text("site.source_url") },
        "article": article, "pushes": pushes, "images": images, "image_direct": image_direct, "heat": heat, "snapshots": snapshots, "related": [], "previews": previews, "shortlinks": shortlinks,
        "boards": [], "ticker": [], "member_view": true,
    }))
    .into_response())
}

/// 會員看不到這篇時，說明原因（文章存在才說；不存在、已撤下就是 404）。
/// 只回原因，不回標題、內文。
async fn locked(state: &AppState, p: &Perms, board: &str, pid: &str) -> ApiResult<Response> {
    let Some(r) = sqlx::query("SELECT category, hot_at IS NOT NULL AS hot FROM mem.articles WHERE board = $1 AND ptt_id = $2")
        .bind(board)
        .bind(pid)
        .fetch_optional(&state.pool)
        .await?
    else {
        return Err(ApiError::NotFound);
    };
    let category: String = r.get("category");
    let hot: bool = r.get("hot");
    let allowed = perm_for(p, &category);
    let (reason, message) = if !hot && !p.board {
        ("board", "這篇不是爆文；你的帳號目前沒有檢視整個看板的權限。")
    } else if category == "alive_new" && !allowed {
        // 不說何時可以看：期間在 PTT 被刪除的話，屆時改看刪除文章的權限，不一定看得到
        ("too_new", "")
    } else if !allowed && category.starts_with("del_") {
        ("removed", "")
    } else if !allowed {
        ("category", "你的帳號目前沒有檢視這類文章的權限。")
    } else {
        // 權限都有卻看不到（例如超過公開期間的條件組合）：當作找不到
        return Err(ApiError::NotFound);
    };
    Ok((
        StatusCode::FORBIDDEN,
        Json(json!({ "error": "locked", "reason": reason, "message": message })),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_quote_head() {
        let mk = Masker { on: true, keep: 3 };
        assert_eq!(mk.body("※ 引述《octobird (章魚)》之銘言：\n內文"), "※ 引述《octXXXXX》之銘言：\n內文");
        assert_eq!(mk.body("沒有引述"), "沒有引述");
        assert_eq!(mk.author("comp2468 (ilikemiku)"), "comXXXXX");
    }

    #[tokio::test]
    async fn member_visibility_includes_images_and_cold_requests() -> anyhow::Result<()> {
        let Ok(url) = std::env::var("PINTT_TEST_DB") else { return Ok(()) };
        assert!(url.contains("@127.0.0.1:") || url.contains("@localhost:"));
        let pool = sqlx::PgPool::connect(&url).await?;
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT 1 FROM meta.test_database").execute(&mut *tx).await?;
        sqlx::raw_sql("
          INSERT INTO archive.boards(name) VALUES ('TestVis');
          INSERT INTO archive.articles (board_id,ptt_id,index_author,index_title,posted_ts,captured_at,state,latest_body)
          SELECT id,'M.1700000000.A.123','tester','visibility',now()-interval '5 days',now(),'public','body'
          FROM archive.boards WHERE name='TestVis';
          INSERT INTO archive.article_links(article_id,url) SELECT id,'https://example.org/v' FROM archive.articles WHERE index_title='visibility';
          INSERT INTO archive.images(sha256,mime,width,height,bytes,original_bytes,compressed,storage,storage_key)
          VALUES(decode(repeat('37',32),'hex'),'image/webp',1,1,4,4,false,'local','test.webp');
          INSERT INTO archive.image_sources(url,host,status,image_sha256) VALUES('https://example.org/v','example.org','stored',decode(repeat('37',32),'hex'));
          INSERT INTO archive.link_previews(url,host,status,image) VALUES('https://example.org/v','example.org','ok',decode('12','hex'));
        ").execute(&mut *tx).await?;
        let id: i64 = sqlx::query_scalar("SELECT id FROM archive.articles WHERE index_title='visibility'").fetch_one(&mut *tx).await?;
        let lp: i64 = sqlx::query_scalar("SELECT id FROM archive.link_previews WHERE url='https://example.org/v'").fetch_one(&mut *tx).await?;
        let p = Perms { alive_new: true, alive_old: true, del_expired: true, del_self: false, del_mod: false, del_unknown: false, board: true, images: true };
        for (change, visible) in [
            ("UPDATE archive.articles SET public_hidden=true WHERE id=$1", false), ("UPDATE archive.articles SET public_hidden=false WHERE id=$1", true),
            ("UPDATE archive.articles SET state='deleted', ptt_deleted_at=now(), ptt_delete_reason='moderator' WHERE id=$1", false),
        ] {
            sqlx::query(change).bind(id).execute(&mut *tx).await?;
            sqlx::query("SET LOCAL ROLE pintt_member").execute(&mut *tx).await?;
            for q in [
                sqlx::query(ARTICLE_SQL).bind("TestVis").bind("M.1700000000.A.123"),
                sqlx::query(IMAGE_SQL).bind(vec![55u8;32]),
                sqlx::query(PREVIEW_SQL).bind(lp),
            ] {
                assert_eq!(bind_visible(q,None,&p).fetch_optional(&mut *tx).await?.is_some(),visible);
            }
            let rows = bind_visible(sqlx::query(SEARCH_SQL).bind("TestVis"),None,&p)
                .bind(0i64).bind(vec!["%visibility%"]).bind(false).bind(false).bind(true).fetch_all(&mut *tx).await?;
            assert_eq!(!rows.is_empty(),visible);
            sqlx::query("RESET ROLE").execute(&mut *tx).await?;
        }
        sqlx::query("SELECT archive.evict(ARRAY[$1]::bigint[])").bind(id).execute(&mut *tx).await?;
        let case: i64 = sqlx::query_scalar("INSERT INTO requests.cases(kind,mode,status,article_id,relation,reason_code,reason)
            VALUES('article','review','approved',$1,'author','self','test') RETURNING id").bind(id).fetch_one(&mut *tx).await?;
        sqlx::query("SELECT requests.apply($1,NULL)").bind(case).execute(&mut *tx).await?;
        sqlx::query("SET LOCAL ROLE pintt_member").execute(&mut *tx).await?;
        assert!(sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM mem.hidden_articles WHERE article_id=$1)").bind(id).fetch_one(&mut *tx).await?);
        tx.rollback().await?;
        Ok(())
    }

    #[test]
    fn sql_params() {
        assert!(BOARD_SQL.contains("$2::timestamptz") && BOARD_SQL.contains("LIMIT 31 OFFSET $10"));
        assert!(ARTICLE_SQL.contains("$3::timestamptz") && ARTICLE_SQL.contains("$10)") && !ARTICLE_SQL.contains("$11"));
        assert_eq!(PAGE + 1, 31);
    }
}

/// 會員看的非公開文章裡，連結預覽的縮圖（WebP）
pub async fn preview_image(State(state): State<AppState>, m: Member, Path(id): Path<i64>) -> ApiResult<Response> {
    let p = perms(&state, m.id).await?;
    let img: Option<Vec<u8>> = bind_visible(sqlx::query(PREVIEW_SQL).bind(id), public_cutoff(&state.live.get()), &p)
        .fetch_optional(&state.pool).await?.map(|row| row.get("image"));
    let Some(b) = img else { return Ok(StatusCode::NOT_FOUND.into_response()) };
    let mut res = b.into_response();
    let h = res.headers_mut();
    h.insert(axum::http::header::CONTENT_TYPE, axum::http::HeaderValue::from_static("image/webp"));
    h.insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("private, no-store"));
    h.insert("x-content-type-options", axum::http::HeaderValue::from_static("nosniff"));
    Ok(res)
}

// ---------- 已搬至冷儲存的舊文（排隊取回） ----------

fn cold_category(d: &Value) -> &'static str {
    let deleted = !d["ptt_deleted_at"].is_null();
    match (deleted, d["state"].as_str(), d["ptt_delete_reason"].as_str()) {
        (false, Some("watching"), _) => "alive_new",
        (false, _, _) => "alive_old",
        (true, _, Some("expired")) => "del_expired",
        (true, _, Some("self")) => "del_self",
        (true, _, Some("moderator")) => "del_mod",
        _ => "del_unknown",
    }
}

fn perm_for(p: &Perms, category: &str) -> bool {
    match category {
        "alive_new" => p.alive_new,
        "alive_old" => p.alive_old,
        "del_expired" => p.del_expired,
        "del_self" => p.del_self,
        "del_mod" => p.del_mod,
        _ => p.del_unknown,
    }
}

/// 冷儲存裡實際的看板名稱（大小寫）；沒有任何舊文的看板 = None
pub(crate) async fn cold_board(state: &AppState, board: &str) -> ApiResult<Option<String>> {
    Ok(sqlx::query_scalar("SELECT board FROM ops.archive_months WHERE lower(board) = lower($1) LIMIT 1")
        .bind(board)
        .fetch_optional(&state.pool)
        .await?)
}

/// 排入取回要求（還沒有、或上次失敗、或快取已被清掉時重新排）；回傳前面還有幾個
pub(crate) async fn cold_request(state: &AppState, kind: &str, board: &str, key: &str) -> ApiResult<Result<i64, ()>> {
    let prev = sqlx::query("SELECT done_at IS NOT NULL AS done, error,
             coalesce(done_at > now() - interval '2 minutes', false) AS cooling,
             requested_at < now() - interval '10 minutes' AS overdue
             FROM ops.archive_requests WHERE kind = $1 AND board = $2 AND key = $3")
        .bind(kind)
        .bind(board)
        .bind(key)
        .fetch_optional(&state.pool)
        .await?;
    match prev {
        // 確定取不到的（不存在、整年索引比快取上限大）：不重排，做完的要求留一天後才會再試
        Some(r) if r.get::<bool, _>("done")
            && r.get::<Option<String>, _>("error").is_some_and(|e| e.starts_with("not_found") || e.starts_with("too_large")) =>
        {
            return Ok(Err(()));
        }
        Some(r) if !r.get::<bool, _>("done") && r.get::<bool, _>("overdue") => {
            return Err(ApiError::ArchiveUnavailable);
        }
        Some(r) if !r.get::<bool, _>("done") => {}
        Some(r) if r.get::<Option<String>, _>("error").is_some() && r.get::<bool, _>("cooling") => {
            return Err(ApiError::ArchiveUnavailable);
        }
        Some(_) => {
            sqlx::query("UPDATE ops.archive_requests SET requested_at = now(), done_at = NULL, error = NULL WHERE kind = $1 AND board = $2 AND key = $3 AND done_at IS NOT NULL")
                .bind(kind)
                .bind(board)
                .bind(key)
                .execute(&state.pool)
                .await?;
        }
        None => {
            sqlx::query("INSERT INTO ops.archive_requests (kind, board, key) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
                .bind(kind)
                .bind(board)
                .bind(key)
                .execute(&state.pool)
                .await?;
        }
    }
    let ahead: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ops.archive_requests WHERE done_at IS NULL
           AND requested_at < (SELECT requested_at FROM ops.archive_requests WHERE kind = $1 AND board = $2 AND key = $3)",
    )
    .bind(kind)
    .bind(board)
    .bind(key)
    .fetch_one(&state.pool)
    .await?;
    Ok(Ok(ahead))
}

fn restoring(message: &str, ahead: i64) -> Response {
    (StatusCode::ACCEPTED, Json(json!({ "status": "restoring", "message": message, "ahead": ahead }))).into_response()
}

pub(crate) async fn cold_image_urls(state: &AppState, member: i64, board: &str, pid: &str) -> ApiResult<Vec<String>> {
    if !valid_board(board) || !valid_ptt_id(pid) { return Err(ApiError::NotFound); }
    let p = perms(state, member).await?;
    if !p.images { return Err(ApiError::Forbidden("你的帳號目前沒有看備份圖片的權限")); }
    let Some(board) = cold_board(state, board).await? else { return Err(ApiError::NotFound) };
    let d: Value = sqlx::query_scalar(
        r"SELECT c.data FROM ops.archive_cache c WHERE c.kind = 'article' AND c.board = $1 AND c.key = $2
              AND NOT EXISTS (SELECT 1 FROM ops.archive_gone g WHERE g.board = c.board AND g.ptt_id = c.key)
              AND NOT EXISTS (SELECT 1 FROM mem.hot_article_keys h WHERE h.board = c.board AND h.ptt_id = c.key)",
    ).bind(board).bind(pid).fetch_optional(&state.pool).await?.ok_or(ApiError::NotFound)?;
    let id = d["id"].as_i64().ok_or(ApiError::NotFound)?;
    let raw_author = d["author"].as_str().or(d["index_author"].as_str()).unwrap_or("");
    let author = raw_author.split_whitespace().next().unwrap_or("");
    let hidden: bool = sqlx::query_scalar(
        r"SELECT EXISTS (SELECT 1 FROM mem.hidden_articles WHERE article_id = $1)
             OR EXISTS (SELECT 1 FROM archive.mask_rules
                         WHERE article_id IS NULL AND hide_articles AND lower(user_id) = lower($2))",
    ).bind(id).bind(author).fetch_one(&state.pool).await?;
    if hidden || !(p.board || !d["hot_at"].is_null()) || !perm_for(&p, cold_category(&d)) {
        return Err(ApiError::NotFound);
    }
    let mut urls = Vec::new();
    for key in ["images", "links"] {
        urls.extend(d[key].as_array().into_iter().flatten().filter_map(Value::as_str).take(500).map(str::to_owned));
    }
    Ok(urls)
}

async fn cold_article(state: &AppState, s: &Settings, p: &Perms, mk: &Masker, board: &str, pid: &str) -> ApiResult<Response> {
    // 只擋掉明顯不存在的（格式不對或發文時間在未來）。不能用保留天數判斷：
    // 補檔抓回的舊文不論日期都直接搬到冷儲存，可能是最近幾天發的。
    let posted = pid.strip_prefix("M.").and_then(|r| r.split('.').next()).and_then(|t| t.parse::<i64>().ok()).and_then(|t| DateTime::from_timestamp(t, 0));
    let Some(posted) = posted else { return Err(ApiError::NotFound) };
    if posted > Utc::now() + Duration::hours(1) {
        return Err(ApiError::NotFound);
    }
    let Some(board) = cold_board(state, board).await? else { return Err(ApiError::NotFound) };
    let gone: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM ops.archive_gone WHERE board = $1 AND ptt_id = $2)")
        .bind(&board)
        .bind(pid)
        .fetch_one(&state.pool)
        .await?;
    if gone {
        return Err(ApiError::NotFound);
    }
    let cached: Option<Value> = sqlx::query_scalar("SELECT data FROM ops.archive_cache WHERE kind = 'article' AND board = $1 AND key = $2")
        .bind(&board)
        .bind(pid)
        .fetch_optional(&state.pool)
        .await?;
    let Some(d) = cached else {
        return match cold_request(state, "article", &board, pid).await? {
            Ok(ahead) => Ok(restoring("這篇是舊文，正在從冷儲存還原…", ahead)),
            Err(()) => Err(ApiError::NotFound),
        };
    };
    sqlx::query("UPDATE ops.archive_cache SET last_access = now() WHERE kind = 'article' AND board = $1 AND key = $2")
        .bind(&board)
        .bind(pid)
        .execute(&state.pool)
        .await?;

    let id = d["id"].as_i64().ok_or(ApiError::NotFound)?;
    if sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM mem.hidden_articles WHERE article_id = $1)")
        .bind(id).fetch_one(&state.pool).await? {
        return Err(ApiError::NotFound);
    }
    let raw_author = d["author"].as_str().or(d["index_author"].as_str()).unwrap_or("").to_string();
    let author_id = raw_author.split_whitespace().next().unwrap_or("").to_string();
    // 遮蔽規則：作者被全站隱藏的文章、被遮蔽的推文（讀取時套用）
    let rules: Vec<(String, Option<i64>, bool)> = sqlx::query(
        "SELECT user_id, article_id, hide_articles FROM archive.mask_rules WHERE article_id IS NULL OR article_id = $1",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .map(|r| (r.get("user_id"), r.get("article_id"), r.get("hide_articles")))
    .collect();
    if rules.iter().any(|(u, a, h)| a.is_none() && *h && u.eq_ignore_ascii_case(&author_id)) {
        return Err(ApiError::NotFound);
    }
    let category = cold_category(&d);
    let hot = !d["hot_at"].is_null();
    if !(hot || p.board) || !perm_for(p, category) {
        let (reason, message) = if !hot && !p.board {
            ("board", "這篇不是爆文；你的帳號目前沒有檢視整個看板的權限。")
        } else if category.starts_with("del_") {
            ("removed", "")
        } else {
            ("category", "你的帳號目前沒有檢視這類文章的權限。")
        };
        return Ok((StatusCode::FORBIDDEN, Json(json!({ "error": "locked", "reason": reason, "message": message })))
            .into_response());
    }

    let (body, replies) = match d["body"].as_str() {
        Some(b) => {
            let (main, replies) = split_replies(&mk.body(&pintt_common::ptt_text::without_signature(b)));
            (Some(main), replies)
        }
        None => (None, Vec::new()),
    };
    let last_fetched = d["last_fetched_at"].as_str().unwrap_or("");
    let pushes: Vec<Value> = d["pushes"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or(&[])
        .iter()
        .filter(|x| x["fw"].as_bool() != Some(true) && x["last"].as_str().unwrap_or("") >= last_fetched)
        .take(5000)
        .map(|x| {
            let user = x["user"].as_str().unwrap_or("").to_string();
            let masked = !x["masked_at"].is_null() || rules.iter().any(|(u, a, _)| u.eq_ignore_ascii_case(&user) && (a.is_none() || *a == Some(id)));
            let op = !masked && user.eq_ignore_ascii_case(&author_id);
            json!({ "tag": x["tag"].as_str().unwrap_or("").trim(), "user": (!masked).then(|| mk.id(&user)), "op": op,
                    "content": (!masked).then(|| x["content"].clone()), "time": x["time"], "masked": masked })
        })
        .collect();
    let heat = d["heat"].as_array().cloned().unwrap_or_default();
    let previews: Vec<Value> = d["previews"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or(&[])
        .iter()
        .map(|p| {
            let v = p["fetched_at"].as_str().and_then(|t| DateTime::parse_from_rfc3339(t).ok()).map(|t| t.timestamp()).unwrap_or(0);
            json!({ "url": p["url"], "title": p["title"], "description": p["description"], "site": p["site"],
                    "img": (p["has_image"].as_bool() == Some(true)).then(|| format!("/api/m/lp/{}?v={v}", p["id"].as_i64().unwrap_or(0))),
                    "w": p["w"], "h": p["h"] })
        })
        .collect();
    // 封存時有備份的圖，加上連結裡在圖床白名單的（沒有備份也直接顯示原圖，同 mem.image_urls）
    let links: Vec<String> = d["links"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default();
    let listed: Vec<String> = sqlx::query_scalar(
        r"SELECT u FROM unnest($1::text[]) WITH ORDINALITY AS x(u, i)
           WHERE lower(substring(u FROM '^https?://([^/:?#@\\]+)(?::\d+)?(?:[/?#]|$)')) IN (SELECT host FROM mem.image_hosts)
           ORDER BY i LIMIT 200",
    )
    .bind(&links)
    .fetch_all(&state.pool)
    .await?;
    let mut seen = std::collections::HashSet::new();
    let images: Vec<String> = d["images"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .chain(listed)
        .filter(|u| seen.insert(u.clone()))
        .take(200)
        .collect();
    let article = json!({
        "id": id, "board": d["board"], "board_title": d["board_title"], "ptt_id": pid,
        "source_url": format!("https://www.ptt.cc/bbs/{board}/{pid}.html"),
        "title": d["title"].as_str().or(d["index_title"].as_str()).unwrap_or(""),
        "author": mk.author(&raw_author), "posted_ts": d["posted_ts"], "hot_at": d["hot_at"],
        "net": d["net_push"], "up": d["push_up"], "down": d["push_down"], "arrow": d["push_arrow"],
        "deleted_on_ptt": !d["ptt_deleted_at"].is_null(), "published": d["state"].as_str() == Some("public"),
        "category": category, "body": body,
        "replies": replies.iter().map(|(after, text)| json!({ "after": after, "text": text })).collect::<Vec<_>>(),
        "last_fetched_at": d["last_fetched_at"], "image_count": images.len(), "cold": true,
    });
    Ok(Json(json!({
        "site": { "version": env!("CARGO_PKG_VERSION"), "source_url": s.text("site.source_url") },
        "article": article, "pushes": pushes, "images": images, "heat": heat, "snapshots": heat.len(), "related": [],
        "previews": previews, "shortlinks": d["shortlinks"].as_array().cloned().unwrap_or_default(),
        "boards": [], "ticker": [], "member_view": true,
    }))
    .into_response())
}

#[derive(Deserialize)]
pub struct ArchiveSearchQuery {
    board: String,
    year: i32,
    q: Option<String>,
}

/// 舊文搜尋：在指定看板、指定年份的冷儲存索引裡找標題與作者（第一次要排隊取回索引）
pub async fn archive_search(State(state): State<AppState>, m: Member, Query(q): Query<ArchiveSearchQuery>) -> ApiResult<Response> {
    throttle(&state, &m)?;
    if !valid_board(&q.board) || !(2000..=2100).contains(&q.year) {
        return Err(ApiError::BadRequest("看板或年份不正確"));
    }
    let _permit = pintt_common::search::try_search(Some(m.id)).ok_or(ApiError::SearchBusy)?;
    let p = perms(&state, m.id).await?;
    let s = state.live.get();
    let mk = Masker::new(&s);
    let Some(board) = cold_board(&state, &q.board).await? else {
        return Ok(Json(json!({ "items": [], "months": 0 })).into_response());
    };
    let months: Vec<String> = sqlx::query_scalar(
        "SELECT to_char(month, 'YYYY-MM') FROM ops.archive_months
          WHERE board = $1 AND month >= make_date($2, 1, 1) AND month < make_date($2 + 1, 1, 1) ORDER BY 1",
    )
    .bind(&board)
    .bind(q.year)
    .fetch_all(&state.pool)
    .await?;
    if months.is_empty() {
        return Ok(Json(json!({ "items": [], "months": 0 })).into_response());
    }
    let cached: Vec<(String, Value)> = sqlx::query("SELECT key, data FROM ops.archive_cache WHERE kind = 'month' AND board = $1 AND key = ANY($2)")
        .bind(&board)
        .bind(&months)
        .fetch_all(&state.pool)
        .await?
        .into_iter()
        .map(|r| (r.get("key"), r.get("data")))
        .collect();
    if cached.len() < months.len() {
        // 整年的清單比快取上限大：明講，不要讓前端一直等
        let too_large: Option<String> = sqlx::query_scalar(
            "SELECT error FROM ops.archive_requests WHERE kind = 'index' AND board = $1 AND key = $2 AND done_at IS NOT NULL AND error LIKE 'too_large%'",
        )
        .bind(&board)
        .bind(q.year.to_string())
        .fetch_optional(&state.pool)
        .await?
        .flatten();
        if too_large.is_some() {
            return Ok(Json(json!({
                "items": [], "months": months.len(), "too_large": true,
                "message": "這個看板這一年的文章太多，超過伺服器的快取容量，暫時無法搜尋。",
            }))
            .into_response());
        }
        return match cold_request(&state, "index", &board, &q.year.to_string()).await? {
            Ok(ahead) => Ok(restoring("正在從冷儲存取回這個看板這一年的文章清單…", ahead)),
            Err(()) => Ok(Json(json!({ "items": [], "months": 0 })).into_response()),
        };
    }
    sqlx::query("UPDATE ops.archive_cache SET last_access = now() WHERE kind = 'month' AND board = $1 AND key = ANY($2)")
        .bind(&board)
        .bind(&months)
        .execute(&state.pool)
        .await?;
    let hidden: Vec<String> = sqlx::query_scalar("SELECT lower(user_id) FROM archive.mask_rules WHERE article_id IS NULL AND hide_articles")
        .fetch_all(&state.pool)
        .await?;
    let hidden_ids: std::collections::HashSet<i64> = sqlx::query_scalar("SELECT article_id FROM mem.hidden_articles")
        .fetch_all(&state.pool).await?.into_iter().collect();
    let gone: std::collections::HashSet<String> = sqlx::query_scalar("SELECT ptt_id FROM ops.archive_gone WHERE board = $1")
        .bind(&board)
        .fetch_all(&state.pool)
        .await?
        .into_iter()
        .collect();
    let words: Vec<String> = q.q.as_deref().unwrap_or("").split_whitespace().take(8).map(str::to_lowercase).collect();
    let mut items: Vec<Value> = Vec::new();
    for (_, data) in &cached {
        for e in data.as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
            let title = e["t"].as_str().unwrap_or("");
            let author = e["a"].as_str().unwrap_or("");
            let author_id = author.split_whitespace().next().unwrap_or("").to_lowercase();
            if e["id"].as_i64().is_none_or(|id| hidden_ids.contains(&id)) { continue; }
            let shown_author = mk.author(author);
            let hay = format!("{} {}", title.to_lowercase(), shown_author.to_lowercase());
            let category = e["c"].as_str().unwrap_or("del_unknown");
            let hot = e["h"].as_bool() == Some(true);
            if !words.iter().all(|w| hay.contains(w.as_str()))
                || hidden.contains(&author_id)
                || e["p"].as_str().is_some_and(|pid| gone.contains(pid))
                || !(hot || p.board)
                || !perm_for(&p, category)
            {
                continue;
            }
            items.push(json!({
                "board": board, "ptt_id": e["p"], "title": title, "author": shown_author,
                "posted_ts": e["ts"].as_i64().and_then(|t| DateTime::from_timestamp(t, 0)), "net": e["n"], "hot": hot, "category": category,
            }));
        }
    }
    items.sort_by(|a, b| b["posted_ts"].as_str().cmp(&a["posted_ts"].as_str()));
    let total = items.len();
    items.truncate(300);
    Ok(Json(json!({ "items": items, "total": total, "months": months.len() })).into_response())
}

