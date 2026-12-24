//! 爬蟲的資料庫操作。連線角色 `pintt_crawler` 只能讀寫 archive 結構裡的擷取資料，
//! 碰不到已撤下／已清除的文章（由 Row-Level Security 擋下）。

use crate::crypto::Cipher;
use crate::ptt::{Article, IndexEntry};
use crate::schedule;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgPool, Row};
use std::collections::HashMap;
use std::io::Write;

/// 每隔幾個版本存一份完整快照，避免差異鏈太長。
const SNAPSHOT_EVERY: i32 = 10;

pub struct DbConfig {
    pub host: String,
    pub name: String,
    pub user: String,
    pub password_file: String,
}

pub async fn connect(cfg: &DbConfig) -> Result<PgPool> {
    let pw = std::fs::read_to_string(&cfg.password_file)
        .with_context(|| format!("無法讀取 {}", cfg.password_file))?;
    let opts = PgConnectOptions::new()
        .host(&cfg.host)
        .database(&cfg.name)
        .username(&cfg.user)
        .password(pw.trim())
        .application_name("pintt-crawler");
    Ok(PgPoolOptions::new().max_connections(4).connect_with(opts).await?)
}

pub struct Board {
    pub id: i16,
    pub name: String,
    pub started_at: DateTime<Utc>,
}

pub async fn enabled_boards(pool: &PgPool) -> Result<Vec<Board>> {
    let rows = sqlx::query("SELECT id, name, started_at FROM archive.boards WHERE enabled ORDER BY id")
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| Board { id: r.get("id"), name: r.get("name"), started_at: r.get("started_at") })
        .collect())
}

/// 熱度掃描的看板：最近幾天出過爆文的已啟用看板（爆文多的在前）
pub async fn heat_scan_boards(pool: &PgPool, days: i64, limit: i64) -> Result<Vec<Board>> {
    let rows = sqlx::query(
        r"SELECT b.id, b.name, b.started_at FROM archive.boards b
           WHERE b.enabled AND EXISTS (SELECT 1 FROM archive.articles a WHERE a.board_id = b.id AND a.hot_at > now() - make_interval(days => $1::int))
           ORDER BY (SELECT count(*) FROM archive.articles a WHERE a.board_id = b.id AND a.hot_at > now() - make_interval(days => $1::int)) DESC, b.name
           LIMIT $2",
    )
    .bind(days as i32)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| Board { id: r.get("id"), name: r.get("name"), started_at: r.get("started_at") })
        .collect())
}

/// 依看板列表提早發現刪除：列表翻過的時間範圍內（`lo`～`hi`，文章代碼的時間戳），
/// 我們還在追蹤、列表上卻沒有這篇（被刪的只剩「(本文已被刪除)」，沒有連結）→ 排到現在複查。
/// 複查抓到 404 才記成刪除（照原本的規則連兩次）。剛查過或快要查的不動。回傳提早的篇數。
pub async fn bump_missing_from_index(
    pool: &PgPool,
    board_id: i16,
    seen: &[String],
    lo: DateTime<Utc>,
    hi: DateTime<Utc>,
) -> Result<u64> {
    if seen.is_empty() || lo >= hi {
        return Ok(0);
    }
    Ok(sqlx::query(
        r"UPDATE archive.articles a SET next_check_at = now()
           WHERE a.board_id = $1
             AND a.state IN ('watching', 'public') AND a.watch_stopped_at IS NULL
             AND a.ptt_deleted_at IS NULL AND a.captured_at IS NOT NULL
             AND a.ptt_id ~ '^M\.[0-9]{9,10}\.'
             AND to_timestamp(split_part(a.ptt_id, '.', 2)::bigint) > $3
             AND to_timestamp(split_part(a.ptt_id, '.', 2)::bigint) < $4
             AND a.ptt_id <> ALL($2)
             AND a.next_check_at > now() + interval '5 minutes'
             AND coalesce(a.last_fetched_at, '-infinity') < now() - interval '10 minutes'",
    )
    .bind(board_id)
    .bind(seen)
    .bind(lo)
    .bind(hi)
    .execute(pool)
    .await?
    .rows_affected())
}

/// 公開門檻：淨推文超過這個數就公開（和 pub.articles 的條件一致，見 0060）
pub const PUBLIC_NET: i32 = 5;

/// 全面掃描的看板：已啟用、最近 hours 小時內有還在追蹤的文章（文章多的在前）
pub async fn sweep_boards(pool: &PgPool, hours: i64) -> Result<Vec<Board>> {
    let rows = sqlx::query(
        r"SELECT b.id, b.name, b.started_at
            FROM archive.boards b
            JOIN (SELECT board_id, count(*) AS n FROM archive.articles
                   WHERE state = 'watching' AND backfill_at IS NULL AND captured_at IS NOT NULL
                     AND posted_ts > now() - make_interval(hours => $1::int)
                   GROUP BY board_id) a ON a.board_id = b.id
           WHERE b.enabled
           ORDER BY a.n DESC, b.name",
    )
    .bind(hours as i32)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| Board { id: r.get("id"), name: r.get("name"), started_at: r.get("started_at") })
        .collect())
}

/// 依看板列表上的推文數提早複查，排到現在。兩種情況：
/// 1. 還沒爆的：列表顯示已達爆文門檻、比我們上次看到的多了 jump 以上，或越過公開門檻（我們存的還沒超過、列表上已經超過）。
/// 2. any_change_hours = Some(h)（全面掃描）：列表上的數字和我們存的不一樣、而且距離上次擷取超過 h 小時。
///    列表的數字不是每個都精確：「爆」只代表 100 以上，「X3」代表 -30～-39，在同一格裡的算沒變。
///
/// 2026-12-20 起冷門文章略過中間複查（cold_final_only），剛發文時每篇都是 0 推、全被當成冷門；
/// 只靠第 1 種喚醒的話，後來累積到十幾二十推的文章永遠停在 0 推、達不到公開門檻（八卦板公開文章少了一半）。
/// 剛查過（10 分鐘內）或本來就快要查（5 分鐘內）的不動。回傳提早的篇數。
pub async fn bump_from_index(
    pool: &PgPool,
    board_id: i16,
    ids: &[String],
    nrecs: &[i32],
    threshold: i32,
    jump: i32,
    any_change_hours: Option<i32>,
) -> Result<u64> {
    if ids.is_empty() {
        return Ok(0);
    }
    Ok(sqlx::query(
        r"UPDATE archive.articles a SET next_check_at = now()
            FROM unnest($2::text[], $3::int[]) AS x(pid, nrec)
           WHERE a.board_id = $1 AND a.ptt_id = x.pid
             AND a.state = 'watching' AND a.captured_at IS NOT NULL
             AND a.next_check_at > now() + interval '5 minutes'
             AND coalesce(a.last_fetched_at, '-infinity') < now() - interval '10 minutes'
             AND ((a.hot_at IS NULL AND (x.nrec >= least($4, 100) OR x.nrec - a.net_push >= $5 OR (a.net_push <= $6 AND x.nrec > $6)))
               OR ($7::int IS NOT NULL
                   AND coalesce(a.last_fetched_at, '-infinity') < now() - make_interval(hours => $7::int)
                   AND CASE WHEN x.nrec >= 100 THEN a.net_push < 100
                            WHEN x.nrec < 0 THEN a.net_push NOT BETWEEN x.nrec - 9 AND x.nrec
                            ELSE x.nrec <> a.net_push END))",
    )
    .bind(board_id)
    .bind(ids)
    .bind(nrecs)
    .bind(threshold)
    .bind(jump)
    .bind(PUBLIC_NET)
    .bind(any_change_hours)
    .execute(pool)
    .await?
    .rows_affected())
}

/// ALLPOST 裡出現的看板：沒有就新增（從現在開始備份）。回傳（id, 是否啟用, 開始時間）。
pub async fn ensure_board(pool: &PgPool, name: &str) -> Result<(i16, bool, DateTime<Utc>)> {
    let r = sqlx::query(
        "WITH ins AS (INSERT INTO archive.boards (name) VALUES ($1) ON CONFLICT (name) DO NOTHING RETURNING id, enabled, started_at)
         SELECT id, enabled, started_at FROM ins
         UNION ALL SELECT id, enabled, started_at FROM archive.boards WHERE name = $1 LIMIT 1",
    )
    .bind(name)
    .fetch_one(pool)
    .await?;
    Ok((r.get("id"), r.get("enabled"), r.get("started_at")))
}

/// 替還沒有名稱的看板填上中文名稱（對照表見 pintt_common::board_names；已有名稱的不覆蓋）
pub async fn fill_board_names(pool: &PgPool) -> Result<u64> {
    let mut n = 0;
    for (name, title) in pintt_common::board_names::BOARD_NAMES {
        // 固定對照表優先：沒有名稱，或名稱是從 PTT 目錄來的，都換成對照表的
        n += sqlx::query(
            "UPDATE archive.boards SET title = $2, title_source = 'table'
              WHERE lower(name) = lower($1) AND (title IS NULL OR title_source = 'ptt') AND title IS DISTINCT FROM $2",
        )
            .bind(name)
            .bind(title)
            .execute(pool)
            .await?
            .rows_affected();
    }
    Ok(n)
}

/// 還沒有中文名（或名稱來自 PTT 目錄）的看板，用看板目錄的標題重新取中文簡稱補上／更新。回傳更新幾個。
/// 簡稱每次從目錄的完整標題重算（board_dir::short_name），規則改了也會套到舊資料；取不到就清掉、改顯示英文板名。
pub async fn apply_board_directory(pool: &PgPool) -> Result<u64> {
    let rows: Vec<(String, Option<String>, String)> = sqlx::query_as(
        "SELECT b.name, b.title, d.description FROM archive.boards b
           JOIN archive.board_directory d ON lower(d.name) = lower(b.name)
          WHERE b.title IS NULL OR b.title_source = 'ptt'",
    )
    .fetch_all(pool)
    .await?;
    let mut n = 0;
    for (name, old, desc) in rows {
        let new = crate::board_dir::short_name(&desc);
        if new == old {
            continue;
        }
        n += sqlx::query(
            "UPDATE archive.boards SET title = $2, title_source = CASE WHEN $2::text IS NULL THEN NULL ELSE 'ptt' END
              WHERE name = $1 AND (title IS NULL OR title_source = 'ptt')",
        )
        .bind(&name)
        .bind(&new)
        .execute(pool)
        .await?
        .rows_affected();
    }
    Ok(n)
}

/// ALLPOST 掃描成功 = 所有啟用的看板都算掃過（給「爬蟲停擺」偵測用）
pub async fn touch_all_boards(pool: &PgPool) -> Result<()> {
    sqlx::query("UPDATE archive.boards SET last_scan_at = now() WHERE enabled").execute(pool).await?;
    Ok(())
}

pub async fn touch_board(pool: &PgPool, id: i16) -> Result<()> {
    sqlx::query("UPDATE archive.boards SET last_scan_at = now() WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// 新文章 → 立即排入擷取。回傳 true 代表是新發現的。
pub async fn insert_discovered(pool: &PgPool, board_id: i16, e: &IndexEntry, posted: DateTime<Utc>) -> Result<bool> {
    let r = sqlx::query(
        "INSERT INTO archive.articles (board_id, ptt_id, index_title, index_author, posted_ts, next_check_at)
         VALUES ($1, $2, $3, $4, $5, now())
         ON CONFLICT (board_id, ptt_id) DO NOTHING",
    )
    .bind(board_id)
    .bind(&e.ptt_id)
    .bind(&e.title)
    .bind(&e.author)
    .bind(posted)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

pub struct Job {
    pub id: i64,
    pub board: String,
    pub ptt_id: String,
}

/// 領取到期的工作。先把 next_check_at 往後推 15 分鐘當租約：程式中途掛掉，工作會自動重來。
pub async fn claim_due(pool: &PgPool, limit: i64) -> Result<Vec<Job>> {
    let rows = sqlx::query(
        "UPDATE archive.articles a
            SET next_check_at = now() + interval '15 minutes'
           FROM (SELECT id FROM archive.articles
                  WHERE next_check_at <= now() AND state IN ('watching', 'public')
                    AND watch_stopped_at IS NULL
                  -- 還沒擷取過的新文章優先（立即備份），再來是一天內的文章（正在熱的不能被全面掃描叫醒的一大批舊文擋住），其他依到期時間
                  ORDER BY captured_at IS NULL DESC, coalesce(posted_ts > now() - interval '1 day', false) DESC, next_check_at
                  LIMIT $1
                  FOR UPDATE SKIP LOCKED) d,
                archive.boards b
          WHERE a.id = d.id AND b.id = a.board_id
      RETURNING a.id, b.name AS board, a.ptt_id",
    )
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| Job { id: r.get("id"), board: r.get("board"), ptt_id: r.get("ptt_id") })
        .collect())
}

/// 單篇文章抓取失敗（例如 PTT 網頁版回 500）時往後延，避免 15 分鐘租約一到立刻反覆重領堵死佇列。
pub async fn defer_check(pool: &PgPool, id: i64, after: chrono::Duration) -> Result<()> {
    sqlx::query(
        "UPDATE archive.articles
            SET next_check_at = now() + $2
          WHERE id = $1 AND state IN ('watching', 'public') AND next_check_at IS NOT NULL",
    )
    .bind(id)
    .bind(after)
    .execute(pool)
    .await?;
    Ok(())
}

// ---------- 補舊文（從 pttweb 由新往舊） ----------

/// 要補的看板都建好進度列，回傳它們的 id。names 含 "*" 時 = 我們已經收錄的所有看板（最近有人發文、被 ALLPOST 加入的），
/// 再加上其他寫出來的看板。名稱不分大小寫，沒見過的看板會新增。
pub async fn backfill_boards_ensure(pool: &PgPool, names: &[String]) -> Result<Vec<i16>> {
    if names.iter().any(|n| n == "*") {
        let mut ids: Vec<i16> = sqlx::query_scalar(
            "WITH ins AS (
               INSERT INTO archive.backfill_boards (board_id)
               SELECT id FROM archive.boards WHERE name <> 'ALLPOST' ON CONFLICT DO NOTHING)
             SELECT id FROM archive.boards WHERE name <> 'ALLPOST' ORDER BY id",
        )
        .fetch_all(pool)
        .await?;
        let rest: Vec<String> = names.iter().filter(|n| *n != "*").cloned().collect();
        for id in Box::pin(backfill_boards_ensure(pool, &rest)).await? {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        return Ok(ids);
    }
    let mut ids = Vec::new();
    for n in names {
        let existing: Option<i16> = sqlx::query_scalar("SELECT id FROM archive.boards WHERE lower(name) = lower($1) ORDER BY id LIMIT 1")
            .bind(n)
            .fetch_optional(pool)
            .await?;
        let id = match existing {
            Some(id) => id,
            None => ensure_board(pool, n).await?.0,
        };
        sqlx::query("INSERT INTO archive.backfill_boards (board_id) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(id)
            .execute(pool)
            .await?;
        ids.push(id);
    }
    Ok(ids)
}

/// 讀回來的這一頁列表怎麼處理（見 0100）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardStage {
    /// 直接排入（第 1 階段小板、第 6 階段最後才補的看板、新板探測第一頁，或未開啟分階段）：翻完即 done_at
    Full,
    /// 大板：整頁存進 backfill_lists，之後依推文數分級排入（release_lists）；翻完記 list_done_at
    Store,
}

pub struct BackfillBoard {
    pub board_id: i16,
    pub name: String,
    /// 下一頁要讀的 pttweb 列表頁碼 n；None = 還沒開始（從最新一頁開始）
    pub next_page: Option<i32>,
    pub stage: BoardStage,
}

/// 連續讀不出列表這麼多次的看板當成「卡住」（退避已到最長的一天一次，約一週）：
/// 後台看得到、之後還會再試，但不再擋住後面的階段——不然一個壞掉的看板會讓整個補舊文停在原地。
pub const STUCK_FAILS: i32 = 8;

/// 下一個要往舊翻的看板。`staged = true` 時依序：
/// 0. 還沒讀過第一頁的新板（探測總篇數）
/// 1. 第 1 階段：小板（剩餘篇數 <= small_max，而且還沒開始存列表）由小到大逐板翻完
/// 2. 大板輪流翻，列表存起來
/// 3. 第 6 階段：last（買賣、徵求類）由小到大，還沒探測過的也算在這一階段（第一頁就會直接排入文章，不能提前讀）。
///    前面的看板都要先完成才輪到：列表翻完、存下來的也都排完。還在退避中的看板也算沒完成（它只是暫時讀不到）；
///    卡住的（見 STUCK_FAILS）與只剩讀不出來的存頁的不算。
///
/// last 是小寫的看板名稱。
pub async fn next_backfill_board(
    pool: &PgPool,
    ids: &[i16],
    staged: bool,
    small_max: i32,
    last: &[String],
) -> Result<Option<BackfillBoard>> {
    let r = sqlx::query(
        "SELECT * FROM (
           SELECT bb.board_id, b.name, bb.next_page, bb.updated_at,
                  CASE WHEN NOT $2 THEN 7
                       WHEN lower(b.name) = ANY($4) THEN 6
                       WHEN bb.next_page IS NULL THEN 0
                       WHEN bb.next_page <= $3 AND bb.stage2_start_page IS NULL THEN 1
                       ELSE 2 END AS step
             FROM archive.backfill_boards bb JOIN archive.boards b ON b.id = bb.board_id
            WHERE bb.board_id = ANY($1) AND bb.done_at IS NULL AND bb.list_done_at IS NULL
              AND (bb.list_retry_at IS NULL OR bb.list_retry_at <= now())) x
          WHERE step <> 6 OR NOT EXISTS (
                SELECT 1 FROM archive.backfill_boards p JOIN archive.boards pb ON pb.id = p.board_id
                 WHERE p.board_id = ANY($1) AND p.done_at IS NULL AND lower(pb.name) <> ALL($4) AND p.list_fails < $5
                   AND (p.list_done_at IS NULL
                        OR EXISTS (SELECT 1 FROM archive.backfill_lists l WHERE l.board_id = p.board_id AND l.rank < 9)))
          ORDER BY step, CASE WHEN step IN (1, 6) THEN next_page END NULLS FIRST, updated_at LIMIT 1",
    )
    .bind(ids)
    .bind(staged)
    .bind(small_max)
    .bind(last)
    .bind(STUCK_FAILS)
    .fetch_optional(pool)
    .await?;
    Ok(r.map(|r| BackfillBoard {
        board_id: r.get("board_id"),
        name: r.get("name"),
        next_page: r.get("next_page"),
        stage: if r.get::<i32, _>("step") == 2 { BoardStage::Store } else { BoardStage::Full },
    }))
}

/// 第 1 階段還沒結束嗎？還有小板（或還沒探測、不知道大小的看板）沒翻完，就不能取大板存下來的文章。
/// 退避中的小板也算（暫時讀不到不代表補完了）；卡住的（見 STUCK_FAILS）與最後一批看板不算。
pub async fn small_pending(pool: &PgPool, ids: &[i16], small_max: i32, last: &[String]) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
           SELECT 1 FROM archive.backfill_boards bb JOIN archive.boards b ON b.id = bb.board_id
            WHERE bb.board_id = ANY($1) AND bb.done_at IS NULL AND bb.list_done_at IS NULL
              AND bb.stage2_start_page IS NULL AND (bb.next_page IS NULL OR bb.next_page <= $2)
              AND lower(b.name) <> ALL($3) AND bb.list_fails < $4)",
    )
    .bind(ids)
    .bind(small_max)
    .bind(last)
    .bind(STUCK_FAILS)
    .fetch_one(pool)
    .await?)
}

/// 存下來的列表（backfill_lists）不見了、但看板的游標與「列表翻完」的記號還在：
/// 這樣的看板找到的文章比排入的多、卻沒有任何存頁——照原樣跑的話，那些文章永遠不會被排入，
/// 列表翻完的看板也不會再被挑到。把它們改回從開始存列表的那一頁重翻（已經排入過的文章不會重複）。
/// 正常運作不會出現這種狀態（最後一頁存頁取完的同一個交易就標完成），所以每次啟動檢查一次是安全的。
///
/// 這只救得回「還沒取出來的存頁」。**只用網站資料備份還原**時，待抓的文章（archive.articles）也不在備份裡，
/// 已經取出排入、還沒抓的那些不會回來，這裡也看不出來（審查 59f）：補舊文的進度只能靠完整備份還原，
/// 否則要手動歸零重補，做法見 docs/architecture.md。
/// 回傳改了幾個看板
pub async fn rewind_lost_lists(pool: &PgPool) -> Result<u64> {
    Ok(sqlx::query(
        "UPDATE archive.backfill_boards bb
            SET next_page = stage2_start_page, list_done_at = NULL, list_fails = 0, list_retry_at = NULL,
                tier_found = '{0,0,0,0}', tier_queued = '{0,0,0,0}', updated_at = now()
          WHERE done_at IS NULL AND stage2_start_page IS NOT NULL
            AND (SELECT sum(f) FROM unnest(tier_found) f) > (SELECT sum(q) FROM unnest(tier_queued) q)
            AND NOT EXISTS (SELECT 1 FROM archive.backfill_lists l WHERE l.board_id = bb.board_id)",
    )
    .execute(pool)
    .await?
    .rows_affected())
}

/// 排入補檔的一篇（來自 pttweb 的看板列表）
#[derive(Debug, Clone, PartialEq)]
pub struct Pick {
    pub ptt_id: String,
    pub title: String,
    pub author: String,
    pub posted: DateTime<Utc>,
    pub nrec: Option<i32>,
    /// 由誰抓：ptt／pttweb／any（見 0050）
    pub src: &'static str,
}

/// 推文數分級（tier_found、tier_queued 的順序）：第 2 階段 50 以上、第 3 階段 30～49、第 4 階段 10～29、第 5 階段其餘
const TIERS: [i32; 3] = [50, 30, 10];
/// 存下來的列表中內容讀不出來的（不再領取）
const RANK_BROKEN: i16 = 9;

/// 這篇屬於第幾級（0～3）；沒有推文數的算最後一級
fn tier_of(nrec: Option<i32>) -> usize {
    TIERS.iter().position(|t| nrec.is_some_and(|n| n >= *t)).unwrap_or(TIERS.len())
}

/// 第幾級 ↔ 第幾階段（backfill_lists.rank）
fn rank_of(tier: usize) -> i16 {
    tier as i16 + 2
}

fn tier_counts<'a>(picks: impl Iterator<Item = &'a Pick>) -> [i32; 4] {
    let mut n = [0; 4];
    picks.for_each(|p| n[tier_of(p.nrec)] += 1);
    n
}

fn pack_entries(picks: &[Pick]) -> Result<Vec<u8>> {
    let rows: Vec<_> = picks.iter().map(|p| serde_json::json!([p.ptt_id, p.title, p.author, p.nrec, p.src])).collect();
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    z.write_all(&serde_json::to_vec(&rows)?)?;
    Ok(z.finish()?)
}

fn unpack_entries(raw: &[u8]) -> Result<Vec<Pick>> {
    let rows: Vec<(String, String, String, Option<i32>, String)> = serde_json::from_reader(flate2::read::ZlibDecoder::new(raw))?;
    rows.into_iter()
        .map(|(ptt_id, title, author, nrec, src)| {
            let posted = crate::ptt::id_timestamp(&ptt_id).with_context(|| format!("文章代碼不對：{ptt_id}"))?;
            let src = ["ptt", "pttweb", "any"].into_iter().find(|s| *s == src).with_context(|| format!("來源不對：{src}"))?;
            Ok(Pick { ptt_id, title, author, posted, nrec, src })
        })
        .collect()
}

/// 排入待補（已經有的略過）。
/// 開站（最早開始備份的看板）之後才發的文章一律略過：平常的爬取已經抓過；超過保留天數的已搬到冷儲存、
/// 伺服器上沒有那筆了，不略過的話會被當成新文章重新抓一次。
async fn insert_picks(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, board_id: i16, picks: &[&Pick]) -> Result<u64> {
    if picks.is_empty() {
        return Ok(0);
    }
    let ids: Vec<&str> = picks.iter().map(|p| p.ptt_id.as_str()).collect();
    let titles: Vec<&str> = picks.iter().map(|p| p.title.as_str()).collect();
    let authors: Vec<&str> = picks.iter().map(|p| p.author.as_str()).collect();
    let posted: Vec<DateTime<Utc>> = picks.iter().map(|p| p.posted).collect();
    let nrecs: Vec<Option<i16>> = picks.iter().map(|p| p.nrec.and_then(|n| i16::try_from(n.clamp(-100, 1000)).ok())).collect();
    let srcs: Vec<&str> = picks.iter().map(|p| p.src).collect();
    Ok(sqlx::query(
        "INSERT INTO archive.articles (board_id, ptt_id, index_title, index_author, posted_ts, backfill_at, index_nrec, backfill_src)
         SELECT $1, x.id, x.title, x.author, x.posted, now(), x.nrec, x.src
           FROM unnest($2::text[], $3::text[], $4::text[], $5::timestamptz[], $6::smallint[], $7::text[])
                AS x(id, title, author, posted, nrec, src),
                (SELECT min(started_at) AS launch FROM archive.boards) l
          WHERE x.posted < l.launch
         ON CONFLICT (board_id, ptt_id) DO NOTHING",
    )
    .bind(board_id)
    .bind(&ids)
    .bind(&titles)
    .bind(&authors)
    .bind(&posted)
    .bind(&nrecs)
    .bind(&srcs)
    .execute(&mut **tx)
    .await?
    .rows_affected())
}

/// 讀完一頁列表：Full = 直接排入推文數 >= min_push 的；Store = 整頁存起來。同一個交易裡把游標往舊移。
/// page = 這次讀的頁碼（None = 最新一頁）；next_page = None 表示已經是最舊一頁。
/// 回傳（排入幾篇, 存了幾篇）；None = 這個回應過期了，什麼都沒寫。
///
/// 先鎖住看板，確認游標還停在這次讀的那一頁、列表也還沒翻完才寫。不然晚到的回應
/// （兩個工作者、或部署時新舊版本重疊）會把游標倒退回舊位置、把翻完的看板改回沒翻完。
pub async fn backfill_page(
    pool: &PgPool,
    board_id: i16,
    page: Option<i32>,
    picks: &[Pick],
    next_page: Option<i64>,
    stage: BoardStage,
    min_push: i32,
) -> Result<Option<(u64, usize)>> {
    let mut tx = pool.begin().await?;
    let cur: Option<(Option<i32>, bool)> = sqlx::query_as(
        "SELECT next_page, list_done_at IS NOT NULL OR done_at IS NOT NULL FROM archive.backfill_boards WHERE board_id = $1 FOR UPDATE",
    )
    .bind(board_id)
    .fetch_optional(&mut *tx)
    .await?;
    if cur != Some((page, false)) {
        return Ok(None);
    }
    let next = next_page.and_then(|n| i32::try_from(n).ok()).filter(|n| *n > 0);
    let done = match stage {
        BoardStage::Full => {
            let wanted: Vec<&Pick> = picks.iter().filter(|p| p.nrec.is_none_or(|n| n >= min_push)).collect();
            let queued = insert_picks(&mut tx, board_id, &wanted).await?;
            sqlx::query(
                "UPDATE archive.backfill_boards
                    SET next_page = $2, pages_read = pages_read + 1, queued = queued + $3, updated_at = now(),
                        list_fails = 0, list_retry_at = NULL,
                        -- 這個看板先前存過列表的話，等存下來的也排完才算完成（release_lists）
                        list_done_at = CASE WHEN $2 IS NULL THEN now() END,
                        done_at = CASE WHEN $2 IS NULL AND NOT EXISTS (SELECT 1 FROM archive.backfill_lists WHERE board_id = $1) THEN now() END
                  WHERE board_id = $1",
            )
            .bind(board_id)
            .bind(next)
            .bind(i32::try_from(queued).unwrap_or(i32::MAX))
            .execute(&mut *tx)
            .await?;
            (queued, 0)
        }
        BoardStage::Store => {
            if !picks.is_empty() {
                let rank = picks.iter().map(|p| rank_of(tier_of(p.nrec))).min().unwrap_or(rank_of(TIERS.len()));
                sqlx::query(
                    "INSERT INTO archive.backfill_lists (board_id, n, rank, entries) VALUES ($1, $2, $3, $4)",
                )
                .bind(board_id)
                .bind(page.unwrap_or(0))
                .bind(rank)
                .bind(pack_entries(picks)?)
                .execute(&mut *tx)
                .await?;
            }
            sqlx::query(
                "UPDATE archive.backfill_boards
                    SET stage2_start_page = coalesce(stage2_start_page, next_page), next_page = $2,
                        pages_read = pages_read + 1, updated_at = now(), list_fails = 0, list_retry_at = NULL,
                        tier_found = ARRAY(SELECT a + b FROM unnest(tier_found, $3::int[]) WITH ORDINALITY AS t(a, b, i) ORDER BY i),
                        list_done_at = CASE WHEN $2 IS NULL THEN now() END,
                        done_at = CASE WHEN $2 IS NULL AND NOT EXISTS (SELECT 1 FROM archive.backfill_lists WHERE board_id = $1) THEN now() END
                  WHERE board_id = $1",
            )
            .bind(board_id)
            .bind(next)
            .bind(&tier_counts(picks.iter())[..])
            .execute(&mut *tx)
            .await?;
            (0, picks.len())
        }
    };
    tx.commit().await?;
    Ok(Some(done))
}

/// 從存下來的列表取一頁，把最高一級（而且至少是 min_rank 這個階段）的文章排入待補。
/// 級數高的先，同一級依翻到的先後（各看板輪流翻，所以也是各看板輪流）。
/// 回傳 None = 沒有可以取的；Some(篇數) = 排入幾篇（這一級全部低於 min_push、或都已經有了會是 0）
pub async fn release_list(pool: &PgPool, ids: &[i16], min_rank: i16, min_push: i32) -> Result<Option<u64>> {
    let mut tx = pool.begin().await?;
    // 先看該取哪個看板（不鎖），鎖住看板那一列，再取它的一頁。
    // 同一個看板的取出因此一次只有一個在做，最後「存頁都取完了就標完成」的判斷是在拿到鎖之後才看的：
    // 兩個工作者同時取末兩頁時，後到的看得到先到的已經刪掉那一頁（審查 59d：以前兩邊都看不到對方，看板永遠標不成完成）。
    // 鎖的順序和 backfill_page 一樣（先看板、後存頁），不會互等。
    let Some(board): Option<i16> = sqlx::query_scalar(
        "SELECT board_id FROM archive.backfill_lists
          WHERE rank >= $1 AND rank < 9 AND board_id = ANY($2)
          ORDER BY rank, listed_at, board_id, n LIMIT 1",
    )
    .bind(min_rank)
    .bind(ids)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(None);
    };
    sqlx::query("SELECT 1 FROM archive.backfill_boards WHERE board_id = $1 FOR UPDATE").bind(board).execute(&mut *tx).await?;
    let Some(r) = sqlx::query(
        "SELECT board_id, n, rank, entries FROM archive.backfill_lists
          WHERE rank >= $1 AND rank < 9 AND board_id = $2
          ORDER BY rank, listed_at, n LIMIT 1 FOR UPDATE",
    )
    .bind(min_rank)
    .bind(board)
    .fetch_optional(&mut *tx)
    .await?
    else {
        // 等鎖的時候被別的工作者取走了：這次沒排到，呼叫端會再來
        return Ok(Some(0));
    };
    let (board_id, n, rank): (i16, i32, i16) = (r.get(0), r.get(1), r.get(2));
    let picks = match unpack_entries(r.get(3)) {
        Ok(p) => p,
        Err(e) => {
            // 一頁壞掉不能擋住後面全部：標起來留著，看板也不會被當成補完
            tracing::error!(board_id, n, error = %e, "補舊文：存下來的列表讀不出來，略過這一頁");
            sqlx::query("UPDATE archive.backfill_lists SET rank = $3 WHERE board_id = $1 AND n = $2")
                .bind(board_id)
                .bind(n)
                .bind(RANK_BROKEN)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            return Ok(Some(0));
        }
    };
    let now: Vec<&Pick> = picks.iter().filter(|p| rank_of(tier_of(p.nrec)) == rank).collect();
    let wanted: Vec<&Pick> = now.iter().copied().filter(|p| p.nrec.is_none_or(|v| v >= min_push)).collect();
    let queued = insert_picks(&mut tx, board_id, &wanted).await?;
    match picks.iter().map(|p| rank_of(tier_of(p.nrec))).filter(|r| *r > rank).min() {
        Some(next) => {
            sqlx::query("UPDATE archive.backfill_lists SET rank = $3 WHERE board_id = $1 AND n = $2")
                .bind(board_id)
                .bind(n)
                .bind(next)
                .execute(&mut *tx)
                .await?;
        }
        None => {
            sqlx::query("DELETE FROM archive.backfill_lists WHERE board_id = $1 AND n = $2")
                .bind(board_id)
                .bind(n)
                .execute(&mut *tx)
                .await?;
        }
    }
    sqlx::query(
        "UPDATE archive.backfill_boards
            SET queued = queued + $2,
                tier_queued = ARRAY(SELECT a + b FROM unnest(tier_queued, $3::int[]) WITH ORDINALITY AS t(a, b, i) ORDER BY i),
                done_at = CASE WHEN list_done_at IS NOT NULL
                                AND NOT EXISTS (SELECT 1 FROM archive.backfill_lists WHERE board_id = $1) THEN now() END
          WHERE board_id = $1",
    )
    .bind(board_id)
    .bind(i32::try_from(queued).unwrap_or(i32::MAX))
    .bind(&tier_counts(now.into_iter())[..])
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(queued))
}

/// 列表頁讀回來但判斷不出下一頁（見 pttweb::older）：游標不動，過一段時間再試（1 小時起、每次加倍、最長一天）。
/// page = 這次讀的頁碼：游標已經不在這一頁（晚到的失敗回報）就不算。
/// 回傳這次要等幾分鐘；None = 過期的回報，沒有記
pub async fn backfill_list_failed(pool: &PgPool, board_id: i16, page: Option<i32>) -> Result<Option<i32>> {
    Ok(sqlx::query_scalar(
        "UPDATE archive.backfill_boards
            SET list_fails = list_fails + 1, updated_at = now(),
                list_retry_at = now() + make_interval(mins => least(60 * (1 << least(list_fails, 5)), 1440))
          WHERE board_id = $1 AND next_page IS NOT DISTINCT FROM $2 AND list_done_at IS NULL AND done_at IS NULL
          RETURNING least(60 * (1 << least(list_fails - 1, 5)), 1440)",
    )
    .bind(board_id)
    .bind(page)
    .fetch_optional(pool)
    .await?)
}

/// 補檔的認領方式（多來源各自領，統一高推文優先，見 0050、0056）
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Lane {
    /// PTT（爬蟲空閒時）：優先補高推文（含 ptt 與 any）
    Ptt,
    /// pttweb：只能從 pttweb 抓的（PTT 上已經沒有），高推文優先
    PttwebOnly,
    /// pttweb：等太久（排入超過 3 天）的 ptt，高推文優先；推文會不完整
    PttwebStale,
    /// pttweb：兩邊都可以的（any），高推文優先
    PttwebShared,
    /// moptt：全年代（7 天前以上）歷史補爬主力，完整推文與推文 IP，高推文優先
    Moptt,
    /// ptt.best：2025 年以後的無損分流（原版 PTT HTML，含作者 IP 與完整推文），高推文優先
    Pttbest,
}

/// 領一篇待補的文章。先把 backfill_retry_at 往後推 15 分鐘當租約。
pub async fn claim_backfill(pool: &PgPool, lane: Lane) -> Result<Option<Job>> {
    Ok(claim_backfill_skip(pool, lane, &[]).await?.map(|(j, _)| j))
}

/// 領一篇待補的文章，並略過呼叫端本輪已查無資料的文章 ID（避免重複空轉）。
pub async fn claim_backfill_skip(pool: &PgPool, lane: Lane, skip: &[i64]) -> Result<Option<(Job, Option<i16>)>> {
    // 巨集而非字串拼接：sqlx 只接受編譯期字串常值
    macro_rules! claim {
        ($cond:literal, $order:literal) => {
            concat!(
                "UPDATE archive.articles a
                    SET backfill_retry_at = now() + interval '15 minutes'
                   FROM (SELECT id FROM archive.articles
                          WHERE backfill_at IS NOT NULL AND captured_at IS NULL AND state = 'watching'
                            AND coalesce(backfill_retry_at, '-infinity') <= now() AND ", $cond, "
                          ORDER BY ", $order, "
                          LIMIT 1
                          FOR UPDATE SKIP LOCKED) d,
                        archive.boards b
                  WHERE a.id = d.id AND b.id = a.board_id
              RETURNING a.id, b.name AS board, a.ptt_id, a.index_nrec"
            )
        };
    }
    let r = match lane {
        Lane::Ptt => {
            // 等超過兩天的先抓：一直有更高推文的補進來時，排在後面的不能等到第三天被 PttwebStale 抓成不完整的
            sqlx::query(claim!(
                "backfill_src IN ('ptt', 'any')",
                "(backfill_src = 'ptt' AND backfill_at < now() - interval '2 days') DESC, coalesce(index_nrec, 0) DESC, posted_ts DESC"
            ))
                .fetch_optional(pool)
                .await?
        }
        Lane::PttwebOnly => {
            sqlx::query(claim!("backfill_src = 'pttweb'", "coalesce(index_nrec, 0) DESC, posted_ts DESC"))
                .fetch_optional(pool)
                .await?
        }
        Lane::PttwebStale => {
            sqlx::query(claim!(
                "backfill_src = 'ptt' AND backfill_at < now() - interval '3 days'",
                "coalesce(index_nrec, 0) DESC, posted_ts DESC"
            ))
            .fetch_optional(pool)
            .await?
        }
        Lane::PttwebShared => {
            sqlx::query(claim!("backfill_src = 'any'", "coalesce(index_nrec, 0) DESC, posted_ts DESC"))
                .fetch_optional(pool)
                .await?
        }
        Lane::Moptt => {
            sqlx::query(claim!(
                "backfill_src IN ('ptt', 'any') AND posted_ts < now() - interval '7 days' AND NOT (id = ANY($1))",
                "coalesce(index_nrec, 0) DESC, posted_ts DESC"
            ))
            .bind(skip)
            .fetch_optional(pool)
            .await?
        }
        Lane::Pttbest => {
            sqlx::query(claim!(
                "backfill_src IN ('ptt', 'any') AND posted_ts >= '2025-01-01T00:00:00+08:00'::timestamptz AND NOT (id = ANY($1))",
                "coalesce(index_nrec, 0) DESC, posted_ts DESC"
            ))
            .bind(skip)
            .fetch_optional(pool)
            .await?
        }
    };
    Ok(r.map(|r| (Job { id: r.get("id"), board: r.get("board"), ptt_id: r.get("ptt_id") }, r.get("index_nrec"))))
}

/// 單一外部來源（moptt / ptt.best）查無此文時立刻釋放租約，讓其他來源接手，不必等 15 分鐘。
pub async fn backfill_release(pool: &PgPool, id: i64) -> Result<()> {
    sqlx::query("UPDATE archive.articles SET backfill_retry_at = NULL WHERE id = $1 AND captured_at IS NULL")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// 改由另一個來源抓（例如 PTT 上已經不在 → pttweb；pttweb 推文被截斷 → PTT），並立刻放回待補
pub async fn backfill_reroute(pool: &PgPool, id: i64, src: &str) -> Result<()> {
    sqlx::query("UPDATE archive.articles SET backfill_src = $2, backfill_retry_at = NULL WHERE id = $1")
        .bind(id)
        .bind(src)
        .execute(pool)
        .await?;
    Ok(())
}

/// 現在可以抓的待補文章數：（PTT 能抓的 = ptt 與 any, 只能從 pttweb 抓的）
pub async fn backfill_pending(pool: &PgPool) -> Result<(i64, i64)> {
    Ok(sqlx::query_as(
        "SELECT count(*) FILTER (WHERE backfill_src IN ('ptt', 'any')), count(*) FILTER (WHERE backfill_src = 'pttweb')
           FROM archive.articles
          WHERE backfill_at IS NOT NULL AND captured_at IS NULL AND state = 'watching'
            AND coalesce(backfill_retry_at, '-infinity') <= now()",
    )
    .fetch_one(pool)
    .await?)
}

/// 補檔抓完後：記下來源、推文是否完整；pttweb 標「已回收」= PTT 過期，「已刪文」= 作者或板主刪除（原因不明）
/// 補舊文的來源與刪除狀態。和正文在同一個交易寫入（見 record_fetch）：
/// 分兩次提交的話，中間斷掉會留下「正文已公開、卻沒有已刪除標記」的文章，而且不會再被領取。
#[derive(Debug, Clone, Copy)]
pub struct Mark<'a> {
    /// 從哪裡抓的（ptt、pttweb、moptt、pttbest）
    pub source: &'a str,
    /// 推文被截斷
    pub partial: bool,
    /// 已被 PTT 回收（過期）
    pub recycled: bool,
    /// 已被刪除
    pub deleted: bool,
}

async fn backfill_mark(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, id: i64, m: Mark<'_>) -> Result<()> {
    sqlx::query(
        "UPDATE archive.articles
            SET source = $2, pushes_partial = $3,
                ptt_deleted_at = CASE WHEN $4 OR $5 THEN coalesce(ptt_deleted_at, now()) ELSE ptt_deleted_at END,
                ptt_delete_reason = CASE WHEN $5 THEN 'vanished' WHEN $4 THEN 'expired' ELSE ptt_delete_reason END,
                state = CASE WHEN $5 THEN 'deleted'::archive.article_state ELSE state END
          WHERE id = $1",
    )
    .bind(id)
    .bind(m.source)
    .bind(m.partial)
    .bind(m.recycled)
    .bind(m.deleted)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// 補檔失敗：多久之後再試（None = 不再試，例如列表上有、但文章已經不在了）
pub async fn backfill_retry(pool: &PgPool, id: i64, after: Option<chrono::Duration>) -> Result<()> {
    sqlx::query("UPDATE archive.articles SET backfill_retry_at = coalesce(now() + $2, 'infinity') WHERE id = $1")
        .bind(id)
        .bind(after)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn db_size_bytes(pool: &PgPool) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT pg_database_size(current_database())").fetch_one(pool).await?)
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Captured,
    Checked { changed: bool, published: bool, frozen: bool },
    Skipped,
}

/// 下一小時內到期的複查數（含已逾期）
pub async fn due_next_hour(pool: &PgPool) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM archive.articles
          WHERE state IN ('watching', 'public') AND next_check_at < now() + interval '1 hour'",
    )
    .fetch_one(pool)
    .await?)
}

pub async fn record_fetch(
    pool: &PgPool,
    cipher: &Cipher,
    policy: &schedule::Policy,
    job: &Job,
    art: &Article,
    mark: Option<Mark<'_>>,
) -> Result<Outcome> {
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        "SELECT captured_at, checks_done, state::text AS state, first_seen_at, latest_seq,
                latest_body, latest_sha256, last_checked_at, last_fetched_at, posted_ts,
                watch_stopped_at IS NOT NULL AS stopped, net_push, push_rate,
                backfill_at IS NOT NULL AS backfill
           FROM archive.articles WHERE id = $1 FOR UPDATE",
    )
    .bind(job.id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else { return Ok(Outcome::Skipped) };

    let state: String = row.get("state");
    // 後台手動停止觀察：不再記錄任何東西
    if (state != "watching" && state != "public") || row.get::<bool, _>("stopped") {
        return Ok(Outcome::Skipped);
    }
    let captured: Option<DateTime<Utc>> = row.get("captured_at");
    let first_seen: DateTime<Utc> = row.get("first_seen_at");
    let last_checked: Option<DateTime<Utc>> = row.get("last_checked_at");
    let last_fetched: Option<DateTime<Utc>> = row.get("last_fetched_at");
    let posted: DateTime<Utc> = row.get("posted_ts");
    let old_body: Option<String> = row.get("latest_body");
    let old_sha: Option<Vec<u8>> = row.get("latest_sha256");
    let prev_net: Option<i32> = row.get("net_push");
    let prev_rate: Option<f32> = row.get("push_rate");
    let mut checks: i16 = row.get("checks_done");
    let mut seq: i32 = row.get("latest_seq");

    let sha = Sha256::digest(art.body.as_bytes()).to_vec();
    let ip_enc = if art.ips.is_empty() { None } else { Some(cipher.seal(art.ips.join("\n").as_bytes())?) };

    let now = Utc::now();
    let net = schedule::net_push(art.pushes.iter().map(|p| p.tag.as_str()));
    let count = |t: &str| art.pushes.iter().filter(|p| p.tag.trim() == t).count() as i32;
    let (up, down) = (count("推"), count("噓"));
    let arrow = art.pushes.len() as i32 - up - down;
    let mut changed = false;
    let mut published = false;
    let mut new_state = state.clone();

    if captured.is_none() {
        checks = 0;
    } else {
        if let (Some(old), true) = (old_body.as_deref(), old_sha.as_deref() != Some(sha.as_slice())) {
            // 舊版改存「反向差異」（從新版還原回舊版），每 SNAPSHOT_EVERY 版存一份完整快照。
            let snapshot = seq % SNAPSHOT_EVERY == 0;
            let data = if snapshot { old.to_string() } else { diffy::create_patch(&art.body, old).to_string() };
            sqlx::query(
                "INSERT INTO archive.article_versions (article_id, seq, captured_at, is_snapshot, data)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(job.id)
            .bind(seq)
            .bind(last_checked.unwrap_or_else(Utc::now))
            .bind(snapshot)
            .bind(data)
            .execute(&mut *tx)
            .await?;
            seq += 1;
            changed = true;
        }
        checks += 1;
        if state == "watching" && policy.old_enough_to_publish(first_seen, now) {
            new_state = "public".into();
            published = true;
        }
    }
    // 補回的舊文：只抓這一次，直接定案、不再複查
    let backfill: bool = row.get("backfill");
    if backfill && captured.is_none() {
        new_state = "public".into();
        published = true;
    }
    let next = if backfill { None } else { policy.next_check(first_seen, now) };

    sqlx::query(
        "UPDATE archive.articles
            SET author = $2, title = $3, posted_at_text = $4,
                captured_at = COALESCE(captured_at, now()),
                checks_done = $5, state = $6::archive.article_state,
                published_at = CASE WHEN $7 THEN now() ELSE published_at END,
                next_check_at = $8, last_checked_at = now(), miss_count = 0,
                latest_seq = $9, latest_body = $10, latest_sha256 = $11, ip_enc = $12,
                last_fetched_at = now(), net_push = $13,
                hot_at = CASE WHEN hot_at IS NULL AND $13 >= $14 THEN (CASE WHEN $18 THEN posted_ts ELSE now() END) ELSE hot_at END,
                push_up = $15, push_down = $16, push_arrow = $17
          WHERE id = $1",
    )
    .bind(job.id)
    .bind(&art.author)
    .bind(&art.title)
    .bind(&art.time_text)
    .bind(checks)
    .bind(&new_state)
    .bind(published)
    .bind(next)
    .bind(seq)
    .bind(&art.body)
    .bind(&sha)
    .bind(ip_enc)
    .bind(net)
    .bind(policy.hot_threshold)
    .bind(up)
    .bind(down)
    .bind(arrow)
    // 補回的舊文：「變爆時間」記成發文時間（不知道實際何時爆），統計與看板熱度才不會被灌水
    .bind(backfill)
    .execute(&mut *tx)
    .await?;

    let added = insert_pushes(&mut tx, cipher, job.id, art).await?;
    // 上次還在、這次沒看到的推文（這次看到的 last_seen_at 已經是 now()）
    let removed: i64 = match last_fetched {
        Some(prev) => sqlx::query_scalar(
            "SELECT count(*) FROM archive.pushes WHERE article_id = $1 AND last_seen_at >= $2 AND last_seen_at < now()",
        )
        .bind(job.id)
        .bind(prev)
        .fetch_one(&mut *tx)
        .await?,
        None => 0,
    };
    // 快照：第一次擷取，或內文／推文有變化才記
    if captured.is_none() || changed || added > 0 || removed > 0 {
        sqlx::query(
            "INSERT INTO archive.snapshots (article_id, taken_at, body_seq, body_changed, push_count, pushes_added, pushes_removed, net_push)
             VALUES ($1, now(), $2, $3, $4, $5, $6, $7) ON CONFLICT DO NOTHING",
        )
        .bind(job.id)
        .bind(seq)
        .bind(changed)
        .bind(i32::try_from(art.pushes.len()).unwrap_or(i32::MAX))
        .bind(i32::try_from(added).unwrap_or(i32::MAX))
        .bind(i32::try_from(removed).unwrap_or(i32::MAX))
        .bind(net)
        .execute(&mut *tx)
        .await?;
    }

    // 簽名檔：依作者 PTT ID 存（同一份只存一次），並記錄這篇用了哪一份
    if let (Some(sig), Some(uid)) = (art.signature.as_deref(), pintt_common::ptt_text::author_id(&art.author)) {
        let sha = Sha256::digest(sig.as_bytes()).to_vec();
        sqlx::query(
            "INSERT INTO archive.signatures (user_id, sha256, body) VALUES ($1, $2, $3)
             ON CONFLICT (user_id, sha256) DO UPDATE SET last_seen_at = now()",
        )
        .bind(uid)
        .bind(&sha)
        .bind(sig)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO archive.article_signatures (article_id, user_id, sha256) VALUES ($1, $2, $3)
             ON CONFLICT (article_id) DO UPDATE SET user_id = EXCLUDED.user_id, sha256 = EXCLUDED.sha256",
        )
        .bind(job.id)
        .bind(uid)
        .bind(&sha)
        .execute(&mut *tx)
        .await?;
    }

    // 補回的舊文也寫連結（連結預覽的文字與縮網址照做）；圖片與預覽縮圖由 imager 依 backfill_at 略過
    if !art.links.is_empty() {
        sqlx::query(
            "INSERT INTO archive.article_links (article_id, url)
             SELECT $1, u FROM unnest($2::text[]) AS u
             ON CONFLICT DO NOTHING",
        )
        .bind(job.id)
        .bind(&art.links)
        .execute(&mut *tx)
        .await?;
    }

    // 依熱度分級：用這次與上次之間的新推文速度決定觀察等級與下次複查（覆寫固定時程算出的時間）
    let mut next = next;
    if !backfill && (policy.tiered || policy.formula.enabled) {
        let since = match last_fetched {
            Some(t) => t,
            // 第一次擷取：從發文時間算（至少 10 分鐘，避免剛發文的雜訊）
            None => posted,
        };
        let hours = ((now - since).num_seconds().max(600)) as f64 / 3600.0;
        let new_pushes = if captured.is_none() { art.pushes.len() as i64 } else { added };
        let velocity = new_pushes as f64 / hours;
        let rate = schedule::smooth_rate(if captured.is_none() { None } else { prev_rate.map(f64::from) }, velocity);
        let net_rate = (net - if captured.is_none() { 0 } else { prev_net.unwrap_or(0) }) as f64 / hours;
        let level = policy.level(velocity, changed);
        let is_public = new_state == "public";
        let base = if policy.formula.enabled {
            policy.next_formula(first_seen, posted, now, rate, net, net_rate)
        } else {
            policy.next_tiered(first_seen, now, level, is_public).map(|(t, _)| t)
        };
        // 剛發文的試探複查：冷門非公開且開啟 cold_final_only 時略過（改靠 heat_scan 喚醒熱門文）
        let skip_probe = policy.cold_final_only && level <= 1 && !is_public;
        next = if skip_probe {
            base
        } else {
            base.map(|t| match policy.next_probe(posted, now) {
                Some(p) => t.min(p),
                None => t,
            })
        };
        next = policy.cap_hot_first_day(next, net, posted, now);
        sqlx::query("UPDATE archive.articles SET next_check_at = $2, watch_level = $3, push_rate = $4 WHERE id = $1")
            .bind(job.id)
            .bind(next)
            .bind(base.map(|_| i16::from(level)))
            .bind(rate as f32)
            .execute(&mut *tx)
            .await?;
    }

    // 補舊文：來源與已刪除／已回收的標記和正文一起提交
    if let Some(m) = mark {
        backfill_mark(&mut tx, job.id, m).await?;
    }
    tx.commit().await?;
    Ok(if captured.is_none() {
        Outcome::Captured
    } else {
        Outcome::Checked { changed, published, frozen: next.is_none() }
    })
}

/// 推文只新增不修改內容。以（標籤、ID、內容、時間）的雜湊加上重複次數當鍵；
/// 每次擷取更新 last_seen_at，之後就能還原任一時間點有哪些推文（被刪的推文也留著）。
/// 回傳新出現的推文數。
async fn insert_pushes(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cipher: &Cipher,
    article_id: i64,
    art: &Article,
) -> Result<i64> {
    if art.pushes.is_empty() {
        return Ok(0);
    }
    let mut seen: HashMap<Vec<u8>, i32> = HashMap::new();
    let (mut hashes, mut occ, mut ord) = (Vec::new(), Vec::new(), Vec::new());
    let (mut tags, mut users, mut contents, mut times, mut ips) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (i, p) in art.pushes.iter().enumerate() {
        let h = Sha256::digest(format!("{}\u{1f}{}\u{1f}{}\u{1f}{}", p.tag, p.user_id, p.content, p.time_text)).to_vec();
        let n = seen.entry(h.clone()).or_insert(0);
        *n += 1;
        hashes.push(h);
        occ.push(*n);
        ord.push(i32::try_from(i).unwrap_or(i32::MAX));
        tags.push(p.tag.clone());
        users.push(p.user_id.clone());
        contents.push(p.content.clone());
        times.push(p.time_text.clone());
        ips.push(match &p.ip {
            Some(ip) => Some(cipher.seal(ip.as_bytes())?),
            None => None,
        });
    }
    let added: i64 = sqlx::query_scalar(
        "WITH up AS (
           INSERT INTO archive.pushes (article_id, push_hash, occurrence, ord, tag, user_id, content, time_text, ip_enc)
           SELECT $1, * FROM unnest($2::bytea[], $3::int[], $4::int[], $5::text[], $6::text[], $7::text[], $8::text[], $9::bytea[])
           ON CONFLICT (article_id, push_hash, occurrence) DO UPDATE SET last_seen_at = now(), ord = EXCLUDED.ord
           RETURNING (xmax = 0) AS inserted)
         SELECT count(*) FILTER (WHERE inserted) FROM up",
    )
    .bind(article_id)
    .bind(&hashes)
    .bind(&occ)
    .bind(&ord)
    .bind(&tags)
    .bind(&users)
    .bind(&contents)
    .bind(&times)
    .bind(&ips)
    .fetch_one(&mut **tx)
    .await?;
    Ok(added)
}

/// 抓到 404：連續兩次才算被刪除（避免偶發錯誤），第一次先 10 分鐘後重試。
/// 觀察期內被刪 → 已刪除（私有）。公開後才被刪 → 維持公開，只記錄刪除時間。
pub async fn mark_missing(pool: &PgPool, id: i64) -> Result<Option<String>> {
    let row = sqlx::query(
        "UPDATE archive.articles
            SET miss_count = miss_count + 1,
                last_checked_at = now(),
                state = CASE WHEN miss_count + 1 >= 2 AND state = 'watching'
                             THEN 'deleted'::archive.article_state ELSE state END,
                ptt_deleted_at = CASE WHEN miss_count + 1 >= 2 THEN now() ELSE ptt_deleted_at END,
                next_check_at = CASE WHEN miss_count + 1 >= 2 THEN NULL
                                     ELSE now() + interval '10 minutes' END
          WHERE id = $1 AND state IN ('watching', 'public') AND watch_stopped_at IS NULL
      RETURNING state::text AS state, miss_count",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|r| {
        let misses: i16 = r.get("miss_count");
        (misses >= 2).then(|| r.get("state"))
    }))
}

// ---------- 刪除原因與過期 ----------

pub struct Pending {
    pub id: i64,
    pub board: String,
    pub ptt_id: String,
    pub author: String,
}

/// 下一篇已確認刪除、還沒查原因的文章
pub async fn pending_reason(pool: &PgPool) -> Result<Option<Pending>> {
    let r = sqlx::query(
        r"SELECT a.id, b.name AS board, a.ptt_id, coalesce(a.author, a.index_author) AS author
            FROM archive.articles a JOIN archive.boards b ON b.id = a.board_id
           WHERE a.ptt_deleted_at IS NOT NULL AND a.ptt_delete_reason IS NULL
           ORDER BY a.ptt_deleted_at LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    Ok(r.map(|r| Pending { id: r.get("id"), board: r.get("board"), ptt_id: r.get("ptt_id"), author: r.get("author") }))
}

pub async fn set_reason(pool: &PgPool, id: i64, code: &str, detail: Option<&str>) -> Result<()> {
    let n = sqlx::query("UPDATE archive.articles SET ptt_delete_reason = $2, ptt_delete_detail = $3 WHERE id = $1")
        .bind(id)
        .bind(code)
        .bind(detail.map(|d| d.chars().take(64).collect::<String>()))
        .execute(pool)
        .await?
        .rows_affected();
    // 寫不進去就報錯（避免同一篇一直被重查）
    anyhow::ensure!(n == 1, "無法記錄刪除原因（文章 {id}）");
    Ok(())
}

/// 該檢查過期線的看板：有我們備份的文章、且超過一天沒檢查
pub async fn boards_due_expire_check(pool: &PgPool, limit: i64) -> Result<Vec<(i16, String)>> {
    Ok(sqlx::query(
        r"SELECT b.id, b.name FROM archive.boards b
           WHERE b.enabled AND (b.expire_checked_at IS NULL OR b.expire_checked_at < now() - interval '24 hours')
             AND EXISTS (SELECT 1 FROM archive.articles a WHERE a.board_id = b.id)
           ORDER BY b.expire_checked_at NULLS FIRST LIMIT $1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|r| (r.get("id"), r.get("name")))
    .collect())
}

/// 記錄過期線，並把比它舊、還沒標記刪除的文章標成「過期」。回傳標記了幾篇。
pub async fn apply_expire_floor(pool: &PgPool, board_id: i16, floor: Option<DateTime<Utc>>) -> Result<u64> {
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE archive.boards SET expire_floor = $2, expire_checked_at = now() WHERE id = $1")
        .bind(board_id)
        .bind(floor)
        .execute(&mut *tx)
        .await?;
    let n = match floor {
        Some(f) => sqlx::query(
            r"UPDATE archive.articles
                 SET ptt_deleted_at = now(), ptt_delete_reason = 'expired', next_check_at = NULL
               WHERE board_id = $1 AND posted_ts < $2 AND ptt_deleted_at IS NULL AND state IN ('watching', 'public')",
        )
        .bind(board_id)
        .bind(f)
        .execute(&mut *tx)
        .await?
        .rows_affected(),
        None => 0,
    };
    tx.commit().await?;
    Ok(n)
}
