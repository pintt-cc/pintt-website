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
}

async fn perms(state: &AppState, id: i64) -> ApiResult<Perms> {
    let r = sqlx::query(
        "SELECT perm_alive_new, perm_alive_old, perm_del_expired, perm_del_self, perm_del_mod, perm_del_unknown, perm_board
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
    "SELECT a.id, a.ptt_id, a.title, a.author, a.posted_ts, a.hot_at, a.net_push, a.push_up, a.push_down, a.push_arrow,
            a.category, a.deleted_on_ptt
       FROM mem.articles a
      WHERE a.board = $1 AND ",
    visible_sql!("$2", "$3", "$4", "$5", "$6", "$7", "$8", "$9"),
    " ORDER BY a.posted_ts DESC, a.id DESC LIMIT 31 OFFSET $10"
);

const ARTICLE_SQL: &str = concat!(
    "SELECT a.* FROM mem.articles a WHERE a.board = $1 AND a.ptt_id = $2 AND ",
    visible_sql!("$3", "$4", "$5", "$6", "$7", "$8", "$9", "$10")
);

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
    /// 「※ 引述《someone (暱稱)》之銘言」裡的 ID
    fn body(&self, b: &str) -> String {
        if !self.on {
            return b.to_string();
        }
        let mut out = String::with_capacity(b.len());
        let mut rest = b;
        while let Some(i) = rest.find("※ 引述《") {
            let start = i + "※ 引述《".len();
            let Some(j) = rest[start..].find("》之銘言") else { break };
            let inner = &rest[start..start + j];
            let id = inner.split([' ', '(']).next().unwrap_or("");
            out.push_str(&rest[..start]);
            if !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric()) {
                out.push_str(&self.id(id));
            } else {
                out.push_str(inner);
            }
            out.push_str("》之銘言");
            rest = &rest[start + j + "》之銘言".len()..];
        }
        out.push_str(rest);
        out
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
    let mk = Masker::new(&s);
    let page = q.page.unwrap_or(1).clamp(1, 1000);
    let rows = bind_visible(sqlx::query(BOARD_SQL).bind(&board), public_cutoff(&s), &p)
        .bind((page - 1) * PAGE)
        .fetch_all(&state.pool)
        .await?;
    let has_more = rows.len() as i64 > PAGE;
    let items: Vec<Value> = rows
        .iter()
        .take(PAGE as usize)
        .map(|r| {
            json!({
                "id": r.get::<i64, _>("id"),
                "ptt_id": r.get::<String, _>("ptt_id"),
                "title": r.get::<Option<String>, _>("title"),
                "author": mk.author(&r.get::<Option<String>, _>("author").unwrap_or_default()),
                "posted_ts": r.get::<DateTime<Utc>, _>("posted_ts"),
                "hot": r.get::<Option<DateTime<Utc>>, _>("hot_at").is_some(),
                "net": r.get::<i32, _>("net_push"),
                "up": r.get::<i32, _>("push_up"),
                "down": r.get::<i32, _>("push_down"),
                "arrow": r.get::<i32, _>("push_arrow"),
                "category": r.get::<String, _>("category"),
                "deleted_on_ptt": r.get::<bool, _>("deleted_on_ptt"),
            })
        })
        .collect();
    Ok(Json(json!({
        "board": board, "board_title": title, "items": items, "has_more": has_more, "page": page,
        "full_board": p.board,
    })))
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
        return locked(&state, &s, &p, &board, &pid).await;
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
        "image_count": 0,
    });
    Ok(Json(json!({
        "site": { "version": env!("CARGO_PKG_VERSION"), "source_url": s.text("site.source_url") },
        "article": article, "pushes": pushes, "images": [], "heat": [], "snapshots": 0, "related": [],
        "boards": [], "ticker": [], "member_view": true,
    }))
    .into_response())
}

/// 會員看不到這篇時，說明原因（文章存在才說；不存在、已撤下就是 404）。
/// 只回原因與何時可以看，不回標題、內文。
async fn locked(state: &AppState, s: &Settings, p: &Perms, board: &str, pid: &str) -> ApiResult<Response> {
    let Some(r) = sqlx::query("SELECT category, hot_at IS NOT NULL AS hot, posted_ts FROM mem.articles WHERE board = $1 AND ptt_id = $2")
        .bind(board)
        .bind(pid)
        .fetch_optional(&state.pool)
        .await?
    else {
        return Err(ApiError::NotFound);
    };
    let category: String = r.get("category");
    let hot: bool = r.get("hot");
    let posted: DateTime<Utc> = r.get("posted_ts");
    let allowed = match category.as_str() {
        "alive_new" => p.alive_new,
        "alive_old" => p.alive_old,
        "del_expired" => p.del_expired,
        "del_self" => p.del_self,
        "del_mod" => p.del_mod,
        _ => p.del_unknown,
    };
    let hours = s.int("crawler.publish_after_hours");
    let (reason, message, available_at) = if !hot && !p.board {
        ("board", "這篇不是爆文；你的帳號目前沒有檢視整個看板的權限。".to_string(), None)
    } else if category == "alive_new" && !allowed {
        let days = if hours % 24 == 0 { format!("{} 天", hours / 24) } else { format!("{hours} 小時") };
        ("too_new", format!("這篇文章在發文滿 {days}後才能檢視。"), Some(posted + Duration::hours(hours)))
    } else if !allowed {
        ("category", "這篇文章已在 PTT 上刪除；你的帳號目前沒有檢視這類文章的權限。".to_string(), None)
    } else {
        // 權限都有卻看不到（例如超過公開期間的條件組合）：當作找不到
        return Err(ApiError::NotFound);
    };
    Ok((
        StatusCode::FORBIDDEN,
        Json(json!({ "error": "locked", "reason": reason, "message": message, "available_at": available_at })),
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

    #[test]
    fn sql_params() {
        assert!(BOARD_SQL.contains("$2::timestamptz") && BOARD_SQL.contains("LIMIT 31 OFFSET $10"));
        assert!(ARTICLE_SQL.contains("$3::timestamptz") && ARTICLE_SQL.contains("$10)") && !ARTICLE_SQL.contains("$11"));
        assert_eq!(PAGE + 1, 31);
    }
}
