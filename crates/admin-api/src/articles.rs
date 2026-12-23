//! 後台的文章操作：搜尋（含已刪除）、檢視（含 IP、所有快照、所有推文）、
//! 撤下／恢復、公開層開關、永久清除、推文遮蔽。所有操作都寫稽核紀錄。

use crate::audit;
use pintt_common::notify::enqueue;
use crate::auth::{Admin, Role};
use crate::error::{ApiError, ApiResult};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::Json;
use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::Row;
use std::sync::LazyLock;

static IP_PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"⟦ip:(\d+)⟧").unwrap());
/// 爬蟲標記「作者在第 N 則推文之後補的文字」，後台顯示成看得懂的一行
static PUSH_MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^⟦push:(\d+)⟧$").unwrap());

// 巨集而非 const：sqlx 只接受編譯期字串常值（concat! 可以）
macro_rules! push_select { () => { r"SELECT p.push_hash, p.occurrence, p.ord, p.tag, p.user_id, p.content, p.time_text, p.ip_enc,
        p.first_seen_at, p.last_seen_at, p.masked_at, p.mask_note, p.mask_rule_id, u.username AS masked_by
   FROM archive.pushes p LEFT JOIN admin.users u ON u.id = p.masked_by" } }

fn like_pattern(q: &str) -> String {
    let esc = q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
    format!("%{esc}%")
}

fn note_ok(note: &Option<String>) -> ApiResult<()> {
    if note.as_deref().is_some_and(|n| n.chars().count() > 1000) {
        return Err(ApiError::BadRequest("附註最多 1000 字"));
    }
    Ok(())
}

// ---------- 搜尋 ----------

#[derive(Deserialize)]
pub struct SearchQuery {
    q: Option<String>,
    board: Option<String>,
    state: Option<String>,
    hot: Option<bool>,
    deleted_on_ptt: Option<bool>,
    offset: Option<i64>,
    limit: Option<i64>,
}

#[derive(Serialize)]
struct ArticleRow {
    id: i64,
    board: String,
    ptt_id: String,
    title: String,
    author: String,
    posted_ts: DateTime<Utc>,
    state: String,
    net_push: i32,
    hot_at: Option<DateTime<Utc>>,
    public_hidden: bool,
    ptt_deleted_at: Option<DateTime<Utc>>,
    checks_done: i16,
    watch_stopped_at: Option<DateTime<Utc>>,
}

pub async fn search(State(state): State<AppState>, me: Admin, Query(q): Query<SearchQuery>) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let limit = q.limit.unwrap_or(50).clamp(1, 100);
    let offset = q.offset.unwrap_or(0).clamp(0, 10_000);
    let text = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if text.is_some_and(|t| t.chars().count() > 100) {
        return Err(ApiError::BadRequest("關鍵字太長"));
    }
    let rows = sqlx::query(
        r"SELECT a.id, b.name AS board, a.ptt_id, coalesce(a.title, a.index_title) AS title,
                 coalesce(a.author, a.index_author) AS author, a.posted_ts, a.state::text AS state,
                 a.net_push, a.hot_at, a.public_hidden, a.ptt_deleted_at, a.checks_done, a.watch_stopped_at
            FROM archive.articles a JOIN archive.boards b ON b.id = a.board_id
           WHERE ($1::text IS NULL OR a.title ILIKE $1 OR a.index_title ILIKE $1
                  OR a.author ILIKE $1 OR a.index_author ILIKE $1)
             AND ($2::text IS NULL OR b.name = $2)
             AND ($3::text IS NULL OR a.state::text = $3)
             AND ($4::boolean IS NULL OR (a.hot_at IS NOT NULL) = $4)
             AND ($5::boolean IS NULL OR (a.ptt_deleted_at IS NOT NULL) = $5)
           ORDER BY a.posted_ts DESC
           LIMIT $6 OFFSET $7",
    )
    .bind(text.map(like_pattern))
    .bind(q.board.as_deref())
    .bind(q.state.as_deref())
    .bind(q.hot)
    .bind(q.deleted_on_ptt)
    .bind(limit)
    .bind(offset)
    .fetch_all(&state.pool)
    .await?;
    let items: Vec<ArticleRow> = rows
        .into_iter()
        .map(|r| ArticleRow {
            id: r.get("id"),
            board: r.get("board"),
            ptt_id: r.get("ptt_id"),
            title: r.get("title"),
            author: r.get("author"),
            posted_ts: r.get("posted_ts"),
            state: r.get("state"),
            net_push: r.get("net_push"),
            hot_at: r.get("hot_at"),
            public_hidden: r.get("public_hidden"),
            ptt_deleted_at: r.get("ptt_deleted_at"),
            checks_done: r.get("checks_done"),
            watch_stopped_at: r.get("watch_stopped_at"),
        })
        .collect();
    Ok(Json(json!({ "items": items, "offset": offset, "limit": limit })))
}

// ---------- 檢視 ----------

fn open_ips(state: &AppState, enc: Option<Vec<u8>>) -> Vec<String> {
    enc.and_then(|e| state.ip_cipher.open(&e).ok())
        .and_then(|b| String::from_utf8(b).ok())
        .map(|s| s.split('\n').map(str::to_string).collect())
        .unwrap_or_default()
}

pub async fn get(State(state): State<AppState>, me: Admin, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let Some(a) = sqlx::query(
        r"SELECT a.*, a.state::text AS state_text, a.state_before_takedown::text AS before_text, b.name AS board,
                 su.username AS stopped_by,
                 a.latest_body AS body_any
            FROM archive.articles a JOIN archive.boards b ON b.id = a.board_id
            LEFT JOIN admin.users su ON su.id = a.watch_stopped_by
           WHERE a.id = $1",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?
    else {
        return Err(ApiError::NotFound);
    };

    let ips = open_ips(&state, a.get("ip_enc"));
    let body: Option<String> = a.get("body_any");
    let body_with_ips = body.as_deref().map(|b| {
        IP_PLACEHOLDER
            .replace_all(b, |c: &regex::Captures| {
                c[1].parse::<usize>().ok().and_then(|i| ips.get(i).cloned()).unwrap_or_else(|| c[0].to_string())
            })
            .into_owned()
    })
    .map(|b| PUSH_MARK.replace_all(&b, "（以下出現在第 $1 則推文之後）").into_owned());

    let versions = sqlx::query(
        "SELECT seq, captured_at, is_snapshot FROM archive.article_versions WHERE article_id = $1 ORDER BY seq",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .map(|r| json!({ "seq": r.get::<i32, _>("seq"), "captured_at": r.get::<DateTime<Utc>, _>("captured_at"),
                     "is_snapshot": r.get::<bool, _>("is_snapshot") }))
    .collect::<Vec<_>>();

    let last_fetched: Option<DateTime<Utc>> = a.get("last_fetched_at");
    let pushes = sqlx::query(concat!(push_select!(), " WHERE p.article_id = $1 ORDER BY p.first_seen_at, p.ord"))
        .bind(id)
        .fetch_all(&state.pool)
        .await?
        .iter()
        .map(|r| push_json(&state, r, last_fetched))
        .collect::<Vec<_>>();

    let snapshots = sqlx::query(
        r"SELECT taken_at, body_seq, body_changed, push_count, pushes_added, pushes_removed, estimated
            FROM archive.snapshots WHERE article_id = $1 ORDER BY taken_at",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .map(|r| json!({
        "taken_at": r.get::<DateTime<Utc>, _>("taken_at"), "body_seq": r.get::<i32, _>("body_seq"),
        "body_changed": r.get::<bool, _>("body_changed"), "push_count": r.get::<i32, _>("push_count"),
        "pushes_added": r.get::<i32, _>("pushes_added"), "pushes_removed": r.get::<i32, _>("pushes_removed"),
        "estimated": r.get::<bool, _>("estimated"),
    }))
    .collect::<Vec<_>>();

    let mask_rules = list_rules(&state, Some(id), None).await?;

    let images = sqlx::query(
        r"SELECT l.url, s.variant::text AS variant, s.status::text AS status, encode(s.image_sha256, 'hex') AS sha256,
                 i.mime, i.width, i.height, i.bytes
            FROM archive.article_links l
            JOIN archive.image_sources s ON s.url = l.url
            LEFT JOIN archive.images i ON i.sha256 = s.image_sha256
           WHERE l.article_id = $1 ORDER BY l.url, s.variant",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .map(|r| json!({
        "url": r.get::<String, _>("url"), "variant": r.get::<String, _>("variant"),
        "status": r.get::<String, _>("status"), "sha256": r.get::<Option<String>, _>("sha256"),
        "mime": r.get::<Option<String>, _>("mime"), "width": r.get::<Option<i32>, _>("width"),
        "height": r.get::<Option<i32>, _>("height"), "bytes": r.get::<Option<i32>, _>("bytes"),
    }))
    .collect::<Vec<_>>();

    // 連結預覽卡片（直接的連結，與縮網址還原後的連結）
    let previews = sqlx::query(
        r"SELECT x.via, p.url, p.status, p.title, p.site_name, p.description, p.image IS NOT NULL AS has_image,
                 p.image_w, p.image_h, p.attempts, p.last_error, p.fetched_at
            FROM (SELECT l.url, NULL::text AS via FROM archive.article_links l WHERE l.article_id = $1
                  UNION
                  SELECT s.final_url, s.url FROM archive.article_links l
                    JOIN archive.short_links s ON s.url = l.url AND s.status = 'ok'
                   WHERE l.article_id = $1) x
            JOIN archive.link_previews p ON p.url = x.url
           ORDER BY p.url",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .map(|r| json!({
        "via": r.get::<Option<String>, _>("via"), "url": r.get::<String, _>("url"), "status": r.get::<String, _>("status"),
        "title": r.get::<Option<String>, _>("title"), "site": r.get::<Option<String>, _>("site_name"),
        "description": r.get::<Option<String>, _>("description"), "has_image": r.get::<bool, _>("has_image"),
        "image_w": r.get::<Option<i32>, _>("image_w"), "image_h": r.get::<Option<i32>, _>("image_h"),
        "attempts": r.get::<i16, _>("attempts"), "last_error": r.get::<Option<String>, _>("last_error"),
        "fetched_at": r.get::<Option<DateTime<Utc>>, _>("fetched_at"),
    }))
    .collect::<Vec<_>>();

    // 縮網址還原結果
    let shortlinks = sqlx::query(
        r"SELECT s.url, s.status, s.final_url, s.attempts, s.last_error, s.resolved_at
            FROM archive.article_links l JOIN archive.short_links s ON s.url = l.url
           WHERE l.article_id = $1 ORDER BY s.url",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .map(|r| json!({
        "url": r.get::<String, _>("url"), "status": r.get::<String, _>("status"),
        "final_url": r.get::<Option<String>, _>("final_url"), "attempts": r.get::<i16, _>("attempts"),
        "last_error": r.get::<Option<String>, _>("last_error"), "resolved_at": r.get::<Option<DateTime<Utc>>, _>("resolved_at"),
    }))
    .collect::<Vec<_>>();

    // 檢視私有資料（含 IP）也要留紀錄
    audit::log(&state.pool, &me.actor(), "article_viewed", Some("article"), Some(id.to_string()), json!({})).await?;

    let board: String = a.get("board");
    let ptt_id: String = a.get("ptt_id");
    Ok(Json(json!({
        "id": id,
        "board": board,
        "ptt_id": ptt_id,
        "source_url": format!("https://www.ptt.cc/bbs/{board}/{ptt_id}.html"),
        "title": a.get::<Option<String>, _>("title"),
        "index_title": a.get::<String, _>("index_title"),
        "author": a.get::<Option<String>, _>("author"),
        "index_author": a.get::<String, _>("index_author"),
        "posted_ts": a.get::<DateTime<Utc>, _>("posted_ts"),
        "first_seen_at": a.get::<DateTime<Utc>, _>("first_seen_at"),
        "state": a.get::<String, _>("state_text"),
        "state_before_takedown": a.get::<Option<String>, _>("before_text"),
        "checks_done": a.get::<i16, _>("checks_done"),
        "next_check_at": a.get::<Option<DateTime<Utc>>, _>("next_check_at"),
        "last_fetched_at": last_fetched,
        "published_at": a.get::<Option<DateTime<Utc>>, _>("published_at"),
        "ptt_deleted_at": a.get::<Option<DateTime<Utc>>, _>("ptt_deleted_at"),
        "purged_at": a.get::<Option<DateTime<Utc>>, _>("purged_at"),
        "net_push": a.get::<i32, _>("net_push"),
        "hot_at": a.get::<Option<DateTime<Utc>>, _>("hot_at"),
        "public_hidden": a.get::<bool, _>("public_hidden"),
        "latest_seq": a.get::<i32, _>("latest_seq"),
        "watch_stopped_at": a.get::<Option<DateTime<Utc>>, _>("watch_stopped_at"),
        "watch_level": a.get::<Option<i16>, _>("watch_level"),
        "ptt_delete_reason": a.get::<Option<String>, _>("ptt_delete_reason"),
        "ptt_delete_detail": a.get::<Option<String>, _>("ptt_delete_detail"),
        "watch_stopped_by": a.get::<Option<String>, _>("stopped_by"),
        "body": body_with_ips,
        "versions": versions,
        "snapshots": snapshots,
        "previews": previews,
        "shortlinks": shortlinks,
        "pushes": pushes,
        "mask_rules": mask_rules,
        "images": images,
    })))
}


fn push_json(state: &AppState, r: &sqlx::postgres::PgRow, last_fetched: Option<DateTime<Utc>>) -> Value {
    let ip = r
        .get::<Option<Vec<u8>>, _>("ip_enc")
        .and_then(|e| state.ip_cipher.open(&e).ok())
        .and_then(|b| String::from_utf8(b).ok());
    let last_seen: DateTime<Utc> = r.get("last_seen_at");
    json!({
        "push_hash": hex::encode(r.get::<Vec<u8>, _>("push_hash")),
        "occurrence": r.get::<i32, _>("occurrence"),
        "ord": r.get::<i32, _>("ord"),
        "tag": r.get::<String, _>("tag"),
        "user_id": r.get::<String, _>("user_id"),
        "content": r.get::<String, _>("content"),
        "time_text": r.get::<String, _>("time_text"),
        "ip": ip,
        "first_seen_at": r.get::<DateTime<Utc>, _>("first_seen_at"),
        "last_seen_at": last_seen,
        "still_present": last_fetched.is_some_and(|f| last_seen >= f),
        "masked_at": r.get::<Option<DateTime<Utc>>, _>("masked_at"),
        "mask_note": r.get::<Option<String>, _>("mask_note"),
        "masked_by": r.get::<Option<String>, _>("masked_by"),
        "mask_rule_id": r.get::<Option<i64>, _>("mask_rule_id"),
    })
}

/// 還原第 `seq` 版內文：從最新版往回套用反向差異（遇到完整快照就直接用）。
/// 回傳內文與「這一版最後一次被看到」的時間（最新版為 None）。
async fn body_at(state: &AppState, id: i64, seq: i32) -> ApiResult<(String, Option<DateTime<Utc>>)> {
    let row = sqlx::query(
        "SELECT a.latest_body, a.latest_seq
           FROM archive.articles a WHERE a.id = $1",
    )
        .bind(id)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(ApiError::NotFound)?;
    let latest_seq: i32 = row.get("latest_seq");
    let Some(mut body) = row.get::<Option<String>, _>("latest_body") else { return Err(ApiError::NotFound) };
    if seq < 0 || seq > latest_seq {
        return Err(ApiError::NotFound);
    }
    let rows = sqlx::query(
        r"SELECT seq, captured_at, is_snapshot, data FROM archive.article_versions
           WHERE article_id = $1 AND seq >= $2 ORDER BY seq DESC",
    )
    .bind(id)
    .bind(seq)
    .fetch_all(&state.pool)
    .await?;
    let mut captured_at: Option<DateTime<Utc>> = None;
    for r in rows {
        let data: String = r.get("data");
        body = if r.get::<bool, _>("is_snapshot") {
            data
        } else {
            let patch = diffy::Patch::from_str(&data).map_err(|e| anyhow::anyhow!("差異格式錯誤：{e}"))?;
            diffy::apply(&body, &patch).map_err(|e| anyhow::anyhow!("套用差異失敗：{e}"))?
        };
        captured_at = Some(r.get("captured_at"));
    }
    Ok((body, captured_at))
}

pub async fn version(
    State(state): State<AppState>,
    me: Admin,
    Path((id, seq)): Path<(i64, i32)>,
) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let (body, captured_at) = body_at(&state, id, seq).await?;
    audit::log(&state.pool, &me.actor(), "version_viewed", Some("article"), Some(id.to_string()), json!({ "seq": seq }))
        .await?;
    Ok(Json(json!({ "seq": seq, "captured_at": captured_at, "body": body })))
}

#[derive(Deserialize)]
pub struct SnapshotQuery {
    at: DateTime<Utc>,
}

/// 某個快照時間點的完整樣子：當時的內文版本 + 當時還在的推文（遮蔽狀態一律用現在的）。
pub async fn snapshot(
    State(state): State<AppState>,
    me: Admin,
    Path(id): Path<i64>,
    Query(q): Query<SnapshotQuery>,
) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let snap = sqlx::query(
        r"SELECT taken_at, body_seq, body_changed, push_count, pushes_added, pushes_removed, estimated
            FROM archive.snapshots WHERE article_id = $1 AND taken_at = $2",
    )
    .bind(id)
    .bind(q.at)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(ApiError::NotFound)?;
    let taken_at: DateTime<Utc> = snap.get("taken_at");
    let (body, _) = body_at(&state, id, snap.get("body_seq")).await?;
    let pushes = sqlx::query(concat!(
        push_select!(),
        " WHERE p.article_id = $1 AND p.first_seen_at <= $2 AND p.last_seen_at >= $2 ORDER BY p.first_seen_at, p.ord"
    ))
    .bind(id)
    .bind(taken_at)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| {
        let mut v = push_json(&state, r, None);
        v["new_in_snapshot"] = json!(r.get::<DateTime<Utc>, _>("first_seen_at") == taken_at);
        v
    })
    .collect::<Vec<_>>();
    audit::log(&state.pool, &me.actor(), "snapshot_viewed", Some("article"), Some(id.to_string()),
        json!({ "at": taken_at })).await?;
    Ok(Json(json!({
        "taken_at": taken_at,
        "body_seq": snap.get::<i32, _>("body_seq"),
        "body_changed": snap.get::<bool, _>("body_changed"),
        "pushes_added": snap.get::<i32, _>("pushes_added"),
        "pushes_removed": snap.get::<i32, _>("pushes_removed"),
        "estimated": snap.get::<bool, _>("estimated"),
        "body": body,
        "pushes": pushes,
    })))
}

// ---------- 操作 ----------

#[derive(Deserialize)]
pub struct NoteReq {
    note: Option<String>,
}

pub async fn takedown(
    State(state): State<AppState>,
    me: Admin,
    Path(id): Path<i64>,
    Json(req): Json<NoteReq>,
) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    note_ok(&req.note)?;
    let mut tx = state.pool.begin().await?;
    let prev: Option<String> = sqlx::query_scalar(
        r"UPDATE archive.articles a
             SET state_before_takedown = a.state, state = 'taken_down', next_check_at = NULL
            FROM archive.articles old
           WHERE a.id = $1 AND old.id = a.id AND a.state IN ('watching', 'public', 'deleted')
       RETURNING old.state::text",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(prev) = prev else { return Err(ApiError::Conflict("這篇文章目前不能撤下")) };
    audit::log(&mut *tx, &me.actor(), "article_takedown", Some("article"), Some(id.to_string()),
        json!({ "previous_state": prev, "note": req.note })).await?;
    if state.live.get().bool("notify.event.takedown") {
        enqueue(&mut *tx, "event", "event.takedown", "📕 文章已撤下",
            &format!("{} 撤下了文章 #{id}{}", me.username, req.note.as_deref().map(|n| format!("：{n}")).unwrap_or_default()),
            3, &["closed_book"]).await?;
    }
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn restore(
    State(state): State<AppState>,
    me: Admin,
    Path(id): Path<i64>,
    Json(req): Json<NoteReq>,
) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    note_ok(&req.note)?;
    let mut tx = state.pool.begin().await?;
    // 恢復成撤下前的狀態；還在追蹤期內的文章讓爬蟲立刻接手（之後依時間表繼續）
    let restored: Option<String> = sqlx::query_scalar(
        r"UPDATE archive.articles
             SET state = state_before_takedown, state_before_takedown = NULL,
                 next_check_at = CASE WHEN state_before_takedown IN ('watching', 'public')
                                       AND ptt_deleted_at IS NULL
                                       AND first_seen_at > now() - interval '28 days'
                                      THEN now() END
           WHERE id = $1 AND state = 'taken_down' AND state_before_takedown IS NOT NULL
       RETURNING state::text",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(restored) = restored else { return Err(ApiError::Conflict("這篇文章沒有被撤下")) };
    audit::log(&mut *tx, &me.actor(), "article_restore", Some("article"), Some(id.to_string()),
        json!({ "restored_state": restored, "note": req.note })).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true, "state": restored })))
}

#[derive(Deserialize)]
pub struct HiddenReq {
    hidden: bool,
    note: Option<String>,
}

/// 爆文是否留在公開層（Google 可收錄）。不影響會員搜尋。
pub async fn set_public_hidden(
    State(state): State<AppState>,
    me: Admin,
    Path(id): Path<i64>,
    Json(req): Json<HiddenReq>,
) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    note_ok(&req.note)?;
    let mut tx = state.pool.begin().await?;
    let changed: bool = sqlx::query_scalar("SELECT requests.set_manual_hidden($1, $2)")
        .bind(id)
        .bind(req.hidden)
        .fetch_one(&mut *tx)
        .await?;
    if !changed {
        return Err(ApiError::NotFound);
    }
    audit::log(&mut *tx, &me.actor(), "article_public_hidden", Some("article"), Some(id.to_string()),
        json!({ "hidden": req.hidden, "note": req.note })).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct PurgeReq {
    /// 防誤按：必須輸入這篇文章的 PTT 文章代碼
    confirm_ptt_id: String,
    note: Option<String>,
}

/// 永久清除：刪掉內容、所有版本、推文、連結；只留「哪個看板的哪篇、誰、何時清除」。
/// 只有超級管理員可以執行，而且要在 5 分鐘內重新輸入過 TOTP。
pub async fn purge(
    State(state): State<AppState>,
    me: Admin,
    Path(id): Path<i64>,
    Json(req): Json<PurgeReq>,
) -> ApiResult<Json<Value>> {
    me.require(Role::Super)?;
    me.require_reauth()?;
    note_ok(&req.note)?;
    let mut tx = state.pool.begin().await?;
    let row = sqlx::query(
        r"SELECT a.ptt_id, b.name AS board, a.state::text AS state
            FROM archive.articles a JOIN archive.boards b ON b.id = a.board_id
           WHERE a.id = $1 FOR UPDATE OF a",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ApiError::NotFound)?;
    let ptt_id: String = row.get("ptt_id");
    let board: String = row.get("board");
    if row.get::<String, _>("state") == "purged" {
        return Err(ApiError::Conflict("已經清除過了"));
    }
    if req.confirm_ptt_id.trim() != ptt_id {
        return Err(ApiError::BadRequest("確認用的文章代碼不符"));
    }
    sqlx::query("DELETE FROM archive.article_versions WHERE article_id = $1").bind(id).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM archive.snapshots WHERE article_id = $1").bind(id).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM archive.article_signatures WHERE article_id = $1").bind(id).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM archive.pushes WHERE article_id = $1").bind(id).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM archive.article_links WHERE article_id = $1").bind(id).execute(&mut *tx).await?;
    sqlx::query(
        r"UPDATE archive.articles
             SET state = 'purged', state_before_takedown = NULL, purged_at = now(), next_check_at = NULL,
                 latest_body = NULL, latest_sha256 = NULL, ip_enc = NULL, title = NULL, author = NULL,
                 index_title = ''
           WHERE id = $1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    audit::log(&mut *tx, &me.actor(), "article_purged", Some("article"), Some(id.to_string()),
        json!({ "board": board, "ptt_id": ptt_id, "note": req.note })).await?;
    if state.live.get().bool("notify.event.takedown") {
        enqueue(&mut *tx, "event", "event.purge", "🗑️ 文章已永久清除",
            &format!("{} 永久清除了 {board} {ptt_id}", me.username), 4, &["wastebasket"]).await?;
    }
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct MaskReq {
    push_hash: String,
    occurrence: i32,
    masked: bool,
    note: Option<String>,
}

/// 推文遮蔽：保留位置，ID 與內容不對外顯示；套用到所有快照（推文只存一份）。
pub async fn mask_push(
    State(state): State<AppState>,
    me: Admin,
    Path(id): Path<i64>,
    Json(req): Json<MaskReq>,
) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    note_ok(&req.note)?;
    let hash = hex::decode(&req.push_hash).ok().filter(|h| h.len() == 32).ok_or(ApiError::BadRequest("推文代碼錯誤"))?;
    let mut tx = state.pool.begin().await?;
    let n = sqlx::query(
        r"UPDATE archive.pushes
             SET masked_at = CASE WHEN $4 THEN now() END,
                 mask_note = CASE WHEN $4 THEN $5 END,
                 masked_by = CASE WHEN $4 THEN $6 END,
                 mask_rule_id = NULL
           WHERE article_id = $1 AND push_hash = $2 AND occurrence = $3",
    )
    .bind(id)
    .bind(&hash)
    .bind(req.occurrence)
    .bind(req.masked)
    .bind(&req.note)
    .bind(me.id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(ApiError::NotFound);
    }
    audit::log(&mut *tx, &me.actor(), if req.masked { "push_masked" } else { "push_unmasked" },
        Some("push"), Some(format!("{id}:{}:{}", req.push_hash, req.occurrence)), json!({ "note": req.note })).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}

/// 遮蔽清單
pub async fn masked_pushes(State(state): State<AppState>, me: Admin, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let rows = sqlx::query(
        r"SELECT encode(p.push_hash, 'hex') AS push_hash, p.occurrence, p.ord, p.tag, p.user_id, p.content,
                 p.masked_at, p.mask_note, u.username AS masked_by
            FROM archive.pushes p LEFT JOIN admin.users u ON u.id = p.masked_by
           WHERE p.article_id = $1 AND p.masked_at IS NOT NULL ORDER BY p.ord",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| json!({
            "push_hash": r.get::<String, _>("push_hash"), "occurrence": r.get::<i32, _>("occurrence"),
            "ord": r.get::<i32, _>("ord"), "tag": r.get::<String, _>("tag"),
            "user_id": r.get::<String, _>("user_id"), "content": r.get::<String, _>("content"),
            "masked_at": r.get::<DateTime<Utc>, _>("masked_at"), "mask_note": r.get::<Option<String>, _>("mask_note"),
            "masked_by": r.get::<Option<String>, _>("masked_by"),
        }))
        .collect();
    Ok(Json(json!({ "items": items })))
}

// ---------- 停止／恢復觀察 ----------

#[derive(Deserialize)]
pub struct WatchReq {
    stopped: bool,
    note: Option<String>,
}

/// 手動停止觀察：爬蟲不再複查這篇（狀態不變）。恢復後立刻複查一次，之後照時間表。
pub async fn set_watch(
    State(state): State<AppState>,
    me: Admin,
    Path(id): Path<i64>,
    Json(req): Json<WatchReq>,
) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    note_ok(&req.note)?;
    let mut tx = state.pool.begin().await?;
    let n = if req.stopped {
        sqlx::query(
            r"UPDATE archive.articles SET watch_stopped_at = now(), watch_stopped_by = $2, next_check_at = NULL
               WHERE id = $1 AND watch_stopped_at IS NULL AND state IN ('watching', 'public')",
        )
        .bind(id)
        .bind(me.id)
        .execute(&mut *tx)
        .await?
    } else {
        sqlx::query(
            r"UPDATE archive.articles SET watch_stopped_at = NULL, watch_stopped_by = NULL,
                     next_check_at = CASE WHEN ptt_deleted_at IS NULL THEN now() END
               WHERE id = $1 AND watch_stopped_at IS NOT NULL AND state IN ('watching', 'public')",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?
    }
    .rows_affected();
    if n == 0 {
        return Err(ApiError::Conflict(if req.stopped { "這篇文章目前沒有在觀察" } else { "這篇文章沒有被停止觀察" }));
    }
    audit::log(&mut *tx, &me.actor(), if req.stopped { "watch_stopped" } else { "watch_resumed" },
        Some("article"), Some(id.to_string()), json!({ "note": req.note })).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}

// ---------- 以使用者為單位遮蔽 ----------

async fn list_rules(state: &AppState, article: Option<i64>, user: Option<&str>) -> ApiResult<Vec<Value>> {
    // 指定文章時：這篇的規則 + 在這篇有推文的人的全站規則
    let rows = sqlx::query(
        r"SELECT r.id, r.user_id, r.article_id, r.note, r.created_at, u.username AS created_by, r.hide_articles,
                 b.name AS board, coalesce(a.title, a.index_title) AS title,
                 (SELECT count(*) FROM archive.pushes p WHERE p.mask_rule_id = r.id) AS masked_count
            FROM archive.mask_rules r
            LEFT JOIN admin.users u ON u.id = r.created_by
            LEFT JOIN archive.articles a ON a.id = r.article_id
            LEFT JOIN archive.boards b ON b.id = a.board_id
           WHERE ($1::bigint IS NULL
                  OR r.article_id = $1
                  OR (r.article_id IS NULL AND EXISTS (
                        SELECT 1 FROM archive.pushes p WHERE p.article_id = $1 AND p.user_id = r.user_id)))
             AND ($2::text IS NULL OR r.user_id ILIKE $2)
           ORDER BY r.created_at DESC
           LIMIT 500",
    )
    .bind(article)
    .bind(user.map(like_pattern))
    .fetch_all(&state.pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| json!({
            "id": r.get::<i64, _>("id"), "user_id": r.get::<String, _>("user_id"),
            "article_id": r.get::<Option<i64>, _>("article_id"), "note": r.get::<Option<String>, _>("note"),
            "created_at": r.get::<DateTime<Utc>, _>("created_at"), "created_by": r.get::<Option<String>, _>("created_by"),
            "board": r.get::<Option<String>, _>("board"), "title": r.get::<Option<String>, _>("title"),
            "masked_count": r.get::<i64, _>("masked_count"),
            "hide_articles": r.get::<bool, _>("hide_articles"),
        }))
        .collect())
}

#[derive(Deserialize)]
pub struct RuleQuery {
    user: Option<String>,
}

pub async fn rules(State(state): State<AppState>, me: Admin, Query(q): Query<RuleQuery>) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let user = q.user.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if user.is_some_and(|u| u.len() > 16) {
        return Err(ApiError::BadRequest("ID 太長"));
    }
    Ok(Json(json!({ "items": list_rules(&state, None, user).await? })))
}

#[derive(Deserialize)]
pub struct RuleReq {
    user_id: String,
    /// 不填 = 全站
    article_id: Option<i64>,
    note: Option<String>,
}

fn valid_ptt_id(u: &str) -> bool {
    (1..=16).contains(&u.len()) && u.chars().all(|c| c.is_ascii_alphanumeric())
}

/// 新增規則：立刻遮蔽符合的既有推文，之後新抓到的也會自動遮蔽。
pub async fn create_rule(State(state): State<AppState>, me: Admin, Json(req): Json<RuleReq>) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    note_ok(&req.note)?;
    let user_id = req.user_id.trim();
    if !valid_ptt_id(user_id) {
        return Err(ApiError::BadRequest("PTT ID 格式錯誤"));
    }
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT requests.lock_effects()").execute(&mut *tx).await?;
    if let Some(a) = req.article_id {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM archive.articles WHERE id = $1)")
            .bind(a)
            .fetch_one(&mut *tx)
            .await?;
        if !exists {
            return Err(ApiError::NotFound);
        }
    }
    let rule_id: Option<i64> = sqlx::query_scalar(
        r"INSERT INTO archive.mask_rules (user_id, article_id, note, created_by) VALUES ($1, $2, $3, $4)
          ON CONFLICT DO NOTHING RETURNING id",
    )
    .bind(user_id)
    .bind(req.article_id)
    .bind(&req.note)
    .bind(me.id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(rule_id) = rule_id else { return Err(ApiError::Conflict("已經有相同範圍的規則")) };
    let masked = sqlx::query(
        r"UPDATE archive.pushes SET masked_at = now(), mask_note = $3, masked_by = $4, mask_rule_id = $5
           WHERE lower(user_id) = lower($1) AND ($2::bigint IS NULL OR article_id = $2) AND masked_at IS NULL",
    )
    .bind(user_id)
    .bind(req.article_id)
    .bind(&req.note)
    .bind(me.id)
    .bind(rule_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    audit::log(&mut *tx, &me.actor(), "mask_rule_created", Some("mask_rule"), Some(rule_id.to_string()),
        json!({ "user_id": user_id, "article_id": req.article_id, "note": req.note, "masked": masked })).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true, "id": rule_id, "masked": masked })))
}

/// 刪除規則：只解除這條規則遮的推文；若還有其他規則涵蓋，改由那條規則遮蔽。
pub async fn delete_rule(State(state): State<AppState>, me: Admin, Path(rule): Path<i64>) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT requests.lock_effects()").execute(&mut *tx).await?;
    let row = sqlx::query("SELECT user_id, article_id FROM archive.mask_rules WHERE id = $1")
        .bind(rule)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(ApiError::NotFound)?;
    let user_id: String = row.get("user_id");
    let article_id: Option<i64> = row.get("article_id");
    let active_case: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM requests.cases WHERE applied_rule_id=$1 AND applied_at IS NOT NULL)")
        .bind(rule).fetch_one(&mut *tx).await?;
    if active_case { return Err(ApiError::Conflict("仍有生效中的申請依賴這條規則，請先處理申請。")); }
    let unmasked = sqlx::query(
        "UPDATE archive.pushes SET masked_at = NULL, mask_note = NULL, masked_by = NULL, mask_rule_id = NULL WHERE mask_rule_id = $1",
    )
    .bind(rule)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    // 同時被別人刪掉就整筆作廢（交易回滾）
    if sqlx::query("DELETE FROM archive.mask_rules WHERE id = $1").bind(rule).execute(&mut *tx).await?.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    // 其他仍有效的規則（例如同一人的全站規則）重新套用
    let remasked = sqlx::query(
        r"UPDATE archive.pushes p
             SET masked_at = now(), mask_note = r.note, masked_by = r.created_by, mask_rule_id = r.id
            FROM archive.mask_rules r
           WHERE p.masked_at IS NULL AND lower(p.user_id) = lower($1) AND lower(r.user_id) = lower($1)
             AND (r.article_id IS NULL OR r.article_id = p.article_id)",
    )
    .bind(&user_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    audit::log(&mut *tx, &me.actor(), "mask_rule_deleted", Some("mask_rule"), Some(rule.to_string()),
        json!({ "user_id": user_id, "article_id": article_id, "unmasked": unmasked, "still_masked_by_other_rule": remasked })).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true, "unmasked": unmasked.saturating_sub(remasked) })))
}

#[derive(Deserialize)]
pub struct PageviewQuery {
    /// 1 = 解密顯示 IP（只有超級管理員，寫稽核紀錄）
    ips: Option<u8>,
}

/// 文章的瀏覽紀錄（公開站文章頁；保留天數見 privacy.pageview_retention_days）
pub async fn pageviews(
    State(state): State<AppState>,
    me: Admin,
    Path(id): Path<i64>,
    Query(q): Query<PageviewQuery>,
) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    let show_ips = q.ips == Some(1);
    if show_ips {
        me.require(Role::Super)?;
        audit::log(&state.pool, &me.actor(), "pageview_ips_viewed", Some("article"), Some(id.to_string()), json!({})).await?;
    }
    let s = sqlx::query(
        "SELECT count(*) AS total, count(DISTINCT ip_hash) AS visitors, min(at) AS first_at, max(at) AS last_at
           FROM ops.pageviews WHERE article_id = $1",
    )
    .bind(id)
    .fetch_one(&state.pool)
    .await?;
    let days: Vec<Value> = sqlx::query(
        "SELECT (at AT TIME ZONE 'Asia/Taipei')::date::text AS day, count(*) AS n, count(DISTINCT ip_hash) AS u
           FROM ops.pageviews WHERE article_id = $1 GROUP BY 1 ORDER BY 1",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| json!({ "day": r.get::<String, _>("day"), "views": r.get::<i64, _>("n"), "visitors": r.get::<i64, _>("u") }))
    .collect();
    let recent: Vec<Value> = sqlx::query(
        "SELECT at, ip_hash, ip_enc, user_agent FROM ops.pageviews WHERE article_id = $1 ORDER BY at DESC LIMIT 200",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| {
        let hash = r.get::<Option<Vec<u8>>, _>("ip_hash").map(|h| hex::encode(&h[..h.len().min(6)]));
        let ip = if show_ips {
            r.get::<Option<Vec<u8>>, _>("ip_enc")
                .and_then(|e| state.ip_cipher.open(&e).ok())
                .and_then(|b| String::from_utf8(b).ok())
        } else {
            None
        };
        json!({ "at": r.get::<DateTime<Utc>, _>("at"), "visitor": hash, "ip": ip, "user_agent": r.get::<Option<String>, _>("user_agent") })
    })
    .collect();
    Ok(Json(json!({
        "total": s.get::<i64, _>("total"), "visitors": s.get::<i64, _>("visitors"),
        "first_at": s.get::<Option<DateTime<Utc>>, _>("first_at"), "last_at": s.get::<Option<DateTime<Utc>>, _>("last_at"),
        "days": days, "recent": recent, "ips_shown": show_ips,
    })))
}
