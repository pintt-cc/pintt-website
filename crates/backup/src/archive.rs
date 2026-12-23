//! 舊文冷儲存：補回的舊文搬到冷儲存（WebDAV）；archive.keep_days 為正數時，一般文章也按發文日搬移。
//!
//! **冷儲存上的格式**
//! - 文章包 `archive/packs/<年>/<月>/<時間>-<亂碼>.pack`：格式同圖片包（"PTP1" ‖ 名稱 ‖ 長度 ‖ 密文，見 packs.rs）。
//!   每篇一筆：JSON（v、原本的文章 id、看板、文章代碼、內文、推文、熱度、版本、連結…）→ deflate → backup_key 加密，
//!   AAD 綁定名稱（HMAC(看板/文章代碼)）。每筆自帶身分：包下載回來不靠索引也能全部解開（`decrypt-archive`）。
//! - 索引段：同一看板同一月份（依發文時間，UTC）的文章清單
//!   （id、代碼、標題、作者、時間、推文數、分類、是否爆文、在哪一包的哪個位置）→ deflate → 加密，AAD 綁定 HMAC(看板/月份)。
//!   搬移時索引項目先暫存在伺服器（ops.archive_pending），累積夠了（或放了 7 天）才寫出去；
//!   每次寫出的所有段合成一個索引包 `archive/idx/<年>/<月>/<時間>-<亂碼>.pack`（格式同文章包，約 32 MB 換一包），
//!   ops.archive_segments 記每段在哪一包的哪個位置，讀的時候用 HTTP Range 只抓那一段（0051；之前每段一個檔案、
//!   每個看板月份一個資料夾，會變成幾十萬個小檔，舊格式由 `migrate_legacy` 自動重新打包）。
//!   讀的時候合併同一看板同一月份的所有段，同一篇留 id 最大的（重新搬過的一筆較新）。
//!   同一看板月份的小段（不到 2,500 篇）累積到 8 段就合併成一段，讀一篇舊文最多抓幾小段。
//!   沒有任何一段指到的索引包會刪掉（`gc_idx_packs`）。
//!
//! **流程**
//! - 搬移（`evict_loop`）：已擷取、停止觀察、發文超過保留天數（或補回的舊文）的文章，一批最多 2,000 篇：
//!   組 JSON → 打包上傳 → 回讀第一筆確認 → 寫索引段 → 記錄包與索引段、呼叫 archive.evict() 整筆刪除（同一個交易）。
//! - 取回（`request_loop`）：ops.archive_requests 排隊，一次處理一個：一篇文章，或某看板某年的索引（舊文搜尋用）。
//!   放進 ops.archive_cache（總量 archive.cache_mb，最久沒用的先清）。
//! - 刪除（`purge_gone`）：ops.archive_gone 的文章，重寫它所在的包與指到這包的索引段，舊的刪掉。
//! - 抽查（`scrub`）：每週隨機抽幾段索引、各抽幾篇，取回解密確認身分相符；有問題就通知。

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use pintt_common::crypto::Cipher;
use pintt_common::notify::enqueue;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::Row;
use tracing::{info, warn};

use crate::packs::{append_record, parse_pack};
use crate::webdav::WebDav;
use crate::{offsite, remote_name, Ctx};

const PACK_TARGET: usize = 48 * 1024 * 1024;
const BATCH: i64 = 2000;

// ---------- 名稱與加解密 ----------

fn record_key(name_key: &[u8; 32], board: &str, pid: &str) -> String {
    remote_name(name_key, &format!("article:{board}/{pid}"))
}

fn record_aad(key: &str) -> Vec<u8> {
    format!("pintt-archive:{key}").into_bytes()
}

fn seg_aad(rel: &str) -> Vec<u8> {
    format!("pintt-archive-seg:{rel}").into_bytes()
}

fn salt() -> String {
    let now = Utc::now();
    hex::encode(&Sha256::digest(format!("{}{}{}", now.timestamp_nanos_opt().unwrap_or(0), std::process::id(), fastrand_u64()))[..6])
}

#[cfg(test)]
pub(crate) fn test_salt() -> String {
    salt()
}

fn fastrand_u64() -> u64 {
    // 只用來讓檔名不重複，不需要密碼學等級
    let mut x = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1);
    x ^= x << 13;
    x ^= x >> 7;
    x ^ (x << 17)
}

fn deflate(data: &[u8]) -> Result<Vec<u8>> {
    let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(data)?;
    Ok(e.finish()?)
}

fn inflate(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    flate2::read::DeflateDecoder::new(data).take(256 * 1024 * 1024).read_to_end(&mut out)?;
    Ok(out)
}

fn seal_json(cipher: &Cipher, aad: &[u8], v: &[u8]) -> Result<Vec<u8>> {
    cipher.seal_aad(&deflate(v)?, aad)
}

fn open_json(cipher: &Cipher, aad: &[u8], sealed: &[u8]) -> Result<Value> {
    let plain = cipher.open_aad(sealed, aad).context("解密失敗（金鑰不對或檔案損毀）")?;
    Ok(serde_json::from_slice(&inflate(&plain)?)?)
}

/// 文章代碼 M.<秒>.A.xxx → 發文時間
fn pid_time(pid: &str) -> Option<DateTime<Utc>> {
    let secs: i64 = pid.strip_prefix("M.")?.split('.').next()?.parse().ok()?;
    DateTime::from_timestamp(secs, 0)
}

fn month_of(t: DateTime<Utc>) -> NaiveDate {
    NaiveDate::from_ymd_opt(t.year(), t.month(), 1).expect("每個月都有 1 號")
}

fn valid_board(b: &str) -> bool {
    !b.is_empty() && b.len() <= 20 && b.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

fn valid_pid(p: &str) -> bool {
    p.len() <= 24 && pid_time(p).is_some() && p.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.')
}

// ---------- 跨程序協調 ----------

/// 「重建索引」和平常寫索引的工作（搬移、寫索引段、刪除重寫）用的資料庫 advisory lock。
/// 重建是另外執行的指令（另一個程序），程序內的鎖管不到它：重建期間整段持有獨占鎖；
/// 其他工作在提交的交易裡拿共用鎖，拿不到（重建進行中）就整筆放棄、之後再試。
const INDEX_LOCK: i64 = 0x7069_6e74_7469_6478;

async fn index_lock_shared(conn: &mut sqlx::PgConnection) -> Result<()> {
    let ok: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock_shared($1)").bind(INDEX_LOCK).fetch_one(conn).await?;
    anyhow::ensure!(ok, "索引重建進行中，這一輪先不寫入");
    Ok(())
}

/// 現在是不是有人在重建索引
pub async fn rebuild_running(ctx: &Ctx) -> Result<bool> {
    let mut tx = ctx.pool.begin().await?;
    let ok: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock_shared($1)").bind(INDEX_LOCK).fetch_one(&mut *tx).await?;
    Ok(!ok)
}

/// 同一個看板的「寫入新的索引項目」和「把月份索引放進快取」要排隊（見 fetch_index_year）
async fn board_lock(conn: &mut sqlx::PgConnection, board: &str) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('pintt-archive-board:' || $1, 0))").bind(board).execute(conn).await?;
    Ok(())
}

/// 某看板月份的索引內容版本：暫存項目或索引段有任何增減就會變
async fn month_rev(conn: &mut sqlx::PgConnection, board: &str, month: NaiveDate) -> Result<String> {
    Ok(sqlx::query_scalar(
        r"SELECT (SELECT count(*)::text || ':' || coalesce(max(created_at)::text, '') FROM ops.archive_pending WHERE board = $1 AND month = $2)
              || '|' || (SELECT coalesce(string_agg(id::text, ',' ORDER BY id), '') FROM ops.archive_segments WHERE board = $1 AND month = $2)",
    )
    .bind(board)
    .bind(month)
    .fetch_one(conn)
    .await?)
}

// ---------- 索引段 ----------

/// 一段索引超過幾篇就分成兩段
const SEG_MAX: usize = 5000;
/// 索引包大約多大就換下一包
const IDX_TARGET: usize = 32 * 1024 * 1024;
/// 同一看板月份的小段（不到 SEG_MAX / 2 篇）累積到幾段就合併
const COMPACT_AT: usize = 8;

/// 一段索引的紀錄。at = 在索引包裡的（位置, 長度）；None = 舊格式（單獨一個檔案）
struct Seg {
    id: i64,
    board: String,
    month: NaiveDate,
    remote: String,
    at: Option<(u64, u64)>,
}

macro_rules! seg_sql {
    ($rest:literal) => {
        concat!("SELECT id, board, month, remote, seg_offset, seg_len FROM ops.archive_segments ", $rest)
    };
}

fn seg_row(r: &sqlx::postgres::PgRow) -> Seg {
    let (off, len): (Option<i64>, Option<i32>) = (r.get("seg_offset"), r.get("seg_len"));
    Seg {
        id: r.get("id"),
        board: r.get("board"),
        month: r.get("month"),
        remote: r.get("remote"),
        at: off.zip(len).map(|(o, l)| (o as u64, l as u64)),
    }
}

/// 索引段在包裡的名稱（也是 AAD 綁定的身分）
fn seg_name(name_key: &[u8; 32], board: &str, month: NaiveDate) -> String {
    remote_name(name_key, &format!("archive-index:{board}/{month}"))
}

fn seg_aad2(name: &str) -> Vec<u8> {
    format!("pintt-archive-seg2:{name}").into_bytes()
}

/// 讀一段索引（下載、解密、解壓）
async fn load_segment(ctx: &Ctx, dav: &Arc<WebDav>, seg: &Seg) -> Result<Vec<Value>> {
    let (d, r, at) = (dav.clone(), seg.remote.clone(), seg.at);
    let sealed = tokio::task::spawn_blocking(move || match at {
        Some((o, l)) => d.get_range(&r, o, l),
        None => d.get(&r),
    })
    .await??;
    let aad = match seg.at {
        Some(_) => seg_aad2(&seg_name(&ctx.name_key, &seg.board, seg.month)),
        None => seg_aad(&seg.remote),
    };
    let v = open_json(&ctx.cipher, &aad, &sealed)?;
    Ok(v.as_array().cloned().unwrap_or_default())
}

/// 合併索引項目：同一篇（代碼）留 id 最大的（重新搬過的是新的一筆，id 較大）；一樣大的留先出現的。gone 裡的排除
fn merge_entries(lists: Vec<Vec<Value>>, gone: &HashSet<String>) -> Vec<Value> {
    let mut best: HashMap<String, Value> = HashMap::new();
    let mut order = Vec::new();
    for e in lists.into_iter().flatten() {
        let Some(pid) = e["p"].as_str().map(str::to_string) else { continue };
        if gone.contains(&pid) {
            continue;
        }
        match best.get(&pid) {
            Some(old) if old["id"].as_i64() >= e["id"].as_i64() => {}
            Some(_) => {
                best.insert(pid, e);
            }
            None => {
                order.push(pid.clone());
                best.insert(pid, e);
            }
        }
    }
    order.into_iter().filter_map(|p| best.remove(&p)).collect()
}

/// 某看板某月份的所有索引項目（暫存的＋所有段，見 merge_entries；冷儲存已刪除的排除）
async fn month_entries(ctx: &Ctx, dav: &Arc<WebDav>, board: &str, month: NaiveDate) -> Result<Vec<Value>> {
    let segs: Vec<Seg> = sqlx::query(seg_sql!("WHERE board = $1 AND month = $2 ORDER BY created_at DESC, id DESC"))
        .bind(board)
        .bind(month)
        .fetch_all(&ctx.pool)
        .await?
        .iter()
        .map(seg_row)
        .collect();
    let gone: HashSet<String> = sqlx::query_scalar("SELECT ptt_id FROM ops.archive_gone WHERE board = $1")
        .bind(board)
        .fetch_all(&ctx.pool)
        .await?
        .into_iter()
        .collect();
    // 還在伺服器上暫存的（最新）
    let pending: Vec<Value> = sqlx::query_scalar("SELECT entry FROM ops.archive_pending WHERE board = $1 AND month = $2")
        .bind(board)
        .bind(month)
        .fetch_all(&ctx.pool)
        .await?;
    let mut lists = vec![pending];
    for s in &segs {
        lists.push(load_segment(ctx, dav, s).await?);
    }
    Ok(merge_entries(lists, &gone))
}

/// 新寫的一段
struct NewSeg {
    board: String,
    month: NaiveDate,
    remote: String,
    off: u64,
    len: u32,
    entries: i32,
    packs: Vec<String>,
}

fn idx_pack_rel() -> String {
    let now = Utc::now();
    format!("archive/idx/{}/{}-{}.pack", now.format("%Y/%m"), now.format("%Y%m%d-%H%M%S"), salt())
}

/// 把索引段寫成索引包：add 加段（包滿了就先上傳），upload 上傳最後一包，insert 在交易裡記錄
struct IdxWriter {
    rel: String,
    buf: Vec<u8>,
    first: Option<(String, u64, u32)>,
    files: Vec<(String, i64)>,
    segs: Vec<NewSeg>,
}

impl IdxWriter {
    fn new() -> Self {
        IdxWriter { rel: idx_pack_rel(), buf: Vec::new(), first: None, files: Vec::new(), segs: Vec::new() }
    }

    /// 加一個看板月份的索引（超過 SEG_MAX 篇分成幾段）
    async fn add(&mut self, ctx: &Ctx, dav: &Arc<WebDav>, board: &str, month: NaiveDate, entries: &[Value]) -> Result<()> {
        let name = seg_name(&ctx.name_key, board, month);
        for chunk in entries.chunks(SEG_MAX) {
            let sealed = seal_json(&ctx.cipher, &seg_aad2(&name), &serde_json::to_vec(chunk)?)?;
            let at = append_record(&mut self.buf, &name, &sealed)?;
            if self.first.is_none() {
                self.first = Some((name.clone(), at.offset, at.len));
            }
            let mut packs: Vec<String> = chunk.iter().filter_map(|e| e["k"].as_str().map(str::to_string)).collect();
            packs.sort();
            packs.dedup();
            self.segs.push(NewSeg {
                board: board.to_string(),
                month,
                remote: self.rel.clone(),
                off: at.offset,
                len: at.len,
                entries: chunk.len() as i32,
                packs,
            });
            if self.buf.len() >= IDX_TARGET {
                self.upload(ctx, dav).await?;
            }
        }
        Ok(())
    }

    /// 上傳目前這一包，整包回讀比對，再解開第一段確認
    async fn upload(&mut self, ctx: &Ctx, dav: &Arc<WebDav>) -> Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let buf = std::mem::take(&mut self.buf);
        let bytes = buf.len() as i64;
        crate::packs::put_verified(dav, &self.rel, buf).await?;
        if let Some((name, off, len)) = self.first.take() {
            let (d, rel) = (dav.clone(), self.rel.clone());
            let back = tokio::task::spawn_blocking(move || d.get_range(&rel, off, len as u64)).await??;
            open_json(&ctx.cipher, &seg_aad2(&name), &back).context("索引包回讀驗證失敗")?;
        }
        self.files.push((std::mem::replace(&mut self.rel, idx_pack_rel()), bytes));
        Ok(())
    }

    /// 記錄上傳好的索引包與段（呼叫前要先 upload）
    async fn insert(&self, conn: &mut sqlx::PgConnection) -> Result<()> {
        anyhow::ensure!(self.buf.is_empty(), "索引包還沒上傳");
        for (rel, bytes) in &self.files {
            sqlx::query("INSERT INTO ops.archive_idx_packs (remote, bytes) VALUES ($1, $2)")
                .bind(rel)
                .bind(bytes)
                .execute(&mut *conn)
                .await?;
        }
        for s in &self.segs {
            sqlx::query(
                "INSERT INTO ops.archive_segments (board, month, remote, seg_offset, seg_len, entries, bytes, packs)
                 VALUES ($1, $2, $3, $4, $5, $6, $5, $7)",
            )
            .bind(&s.board)
            .bind(s.month)
            .bind(&s.remote)
            .bind(s.off as i64)
            .bind(s.len as i32)
            .bind(s.entries)
            .bind(&s.packs)
            .execute(&mut *conn)
            .await?;
        }
        Ok(())
    }
}

/// 刪掉被取代的段的紀錄（交易內）。回傳其中舊格式的檔案，交易完成後交給 drop_legacy 刪檔
async fn delete_segs(conn: &mut sqlx::PgConnection, ids: &[i64]) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar::<_, Option<String>>("DELETE FROM ops.archive_segments WHERE id = ANY($1) RETURNING CASE WHEN seg_offset IS NULL THEN remote END")
        .bind(ids)
        .fetch_all(&mut *conn)
        .await?
        .into_iter()
        .flatten()
        .collect())
}

/// 刪掉舊格式的索引檔；那個看板月份的資料夾裡沒有其他舊格式的段，就整個資料夾刪掉
async fn drop_legacy(ctx: &Ctx, dav: &Arc<WebDav>, rels: Vec<String>) {
    let mut done = HashSet::new();
    for rel in rels {
        let res = async {
            let dir = rel.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();
            let hmac_dir = dir.strip_prefix("archive/idx/").is_some_and(|h| h.len() == 64 && h.bytes().all(|c| c.is_ascii_hexdigit()));
            let others: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM ops.archive_segments WHERE seg_offset IS NULL AND starts_with(remote, $1 || '/'))",
            )
            .bind(&dir)
            .fetch_one(&ctx.pool)
            .await?;
            let target = if hmac_dir && !others { dir } else { rel.clone() };
            if done.insert(target.clone()) {
                let d = dav.clone();
                tokio::task::spawn_blocking(move || d.delete(&target)).await??;
            }
            anyhow::Ok(())
        }
        .await;
        if let Err(e) = res {
            warn!(error = %e, rel, "刪除舊格式索引檔失敗");
        }
    }
}

/// 沒有任何一段再指到的索引包：從冷儲存刪掉。回傳刪了幾包
async fn gc_idx_packs(ctx: &Ctx, dav: &Arc<WebDav>) -> Result<usize> {
    let dead: Vec<String> = sqlx::query_scalar(
        "SELECT remote FROM ops.archive_idx_packs p WHERE NOT EXISTS (SELECT 1 FROM ops.archive_segments s WHERE s.remote = p.remote)",
    )
    .fetch_all(&ctx.pool)
    .await?;
    for rel in &dead {
        let (d, r) = (dav.clone(), rel.clone());
        tokio::task::spawn_blocking(move || d.delete(&r)).await??;
        sqlx::query("DELETE FROM ops.archive_idx_packs WHERE remote = $1").bind(rel).execute(&ctx.pool).await?;
    }
    Ok(dead.len())
}

/// 舊格式（每段一個檔案）的索引段重新打包成索引包，舊檔與資料夾刪掉。一次最多 2,000 段，回傳處理幾段
pub async fn migrate_legacy(ctx: &Ctx, dav: &Arc<WebDav>) -> Result<usize> {
    let segs: Vec<Seg> = sqlx::query(seg_sql!("WHERE seg_offset IS NULL ORDER BY id LIMIT 2000"))
        .fetch_all(&ctx.pool)
        .await?
        .iter()
        .map(seg_row)
        .collect();
    if segs.is_empty() {
        return Ok(0);
    }
    let mut w = IdxWriter::new();
    for s in &segs {
        let entries = load_segment(ctx, dav, s).await?;
        w.add(ctx, dav, &s.board, s.month, &entries).await?;
    }
    w.upload(ctx, dav).await?;
    let ids: Vec<i64> = segs.iter().map(|s| s.id).collect();
    let mut tx = ctx.pool.begin().await?;
    index_lock_shared(&mut tx).await?;
    let old = delete_segs(&mut tx, &ids).await?;
    w.insert(&mut tx).await?;
    tx.commit().await?;
    drop_legacy(ctx, dav, old).await;
    info!(n = segs.len(), "冷儲存：舊格式索引段已重新打包");
    Ok(segs.len())
}

// ---------- 搬移 ----------

const RECORD_SQL: &str = r"
SELECT a.id, b.name AS board, a.ptt_id, a.posted_ts,
       coalesce(a.title, a.index_title) AS title, coalesce(a.author, a.index_author) AS author,
       a.net_push, a.hot_at IS NOT NULL AS hot,
       CASE
           WHEN a.ptt_deleted_at IS NULL AND a.state = 'watching' THEN 'alive_new'
           WHEN a.ptt_deleted_at IS NULL THEN 'alive_old'
           WHEN a.ptt_delete_reason = 'expired' THEN 'del_expired'
           WHEN a.ptt_delete_reason = 'self' THEN 'del_self'
           WHEN a.ptt_delete_reason = 'moderator' THEN 'del_mod'
           ELSE 'del_unknown'
       END AS category,
       json_build_object(
         'v', 1, 'id', a.id, 'board', b.name, 'board_title', coalesce(b.title, b.name), 'ptt_id', a.ptt_id,
         'author', a.author, 'index_author', a.index_author, 'title', a.title, 'index_title', a.index_title,
         'posted_ts', a.posted_ts, 'posted_at_text', a.posted_at_text, 'first_seen_at', a.first_seen_at,
         'captured_at', a.captured_at, 'last_fetched_at', a.last_fetched_at, 'hot_at', a.hot_at,
         'net_push', a.net_push, 'push_up', a.push_up, 'push_down', a.push_down, 'push_arrow', a.push_arrow,
         'state', a.state, 'ptt_deleted_at', a.ptt_deleted_at, 'ptt_delete_reason', a.ptt_delete_reason,
         'ptt_delete_detail', a.ptt_delete_detail, 'public_hidden', a.public_hidden,
         'backfill', a.backfill_at IS NOT NULL, 'source', a.source, 'pushes_partial', a.pushes_partial,
         'index_nrec', a.index_nrec, 'latest_seq', a.latest_seq,
         'body', a.latest_body,
         'ip_enc', encode(a.ip_enc, 'base64'),
         'pushes', (SELECT json_agg(json_build_object(
                        'ord', p.ord, 'occ', p.occurrence, 'tag', p.tag, 'user', p.user_id, 'content', p.content,
                        'time', p.time_text, 'ip_enc', encode(p.ip_enc, 'base64'), 'first', p.first_seen_at,
                        'last', p.last_seen_at, 'masked_at', p.masked_at, 'mask_note', p.mask_note,
                        'masked_by', p.masked_by, 'mask_rule_id', p.mask_rule_id, 'fw', p.forwarded)
                        ORDER BY p.ord, p.occurrence)
                      FROM archive.pushes p WHERE p.article_id = a.id),
         'heat', (SELECT json_agg(json_build_array(s.taken_at, s.net_push) ORDER BY s.taken_at)
                    FROM archive.snapshots s WHERE s.article_id = a.id),
         'versions', (SELECT json_agg(json_build_object('seq', v.seq, 'at', v.captured_at, 'snapshot', v.is_snapshot, 'data', v.data) ORDER BY v.seq)
                        FROM archive.article_versions v WHERE v.article_id = a.id),
         'links', (SELECT json_agg(l.url ORDER BY l.url) FROM archive.article_links l WHERE l.article_id = a.id),
         'images', (SELECT json_agg(i.url ORDER BY i.first_seen_at, i.url) FROM mem.image_urls i WHERE i.article_id = a.id),
         'previews', (SELECT json_agg(json_build_object('id', p.id, 'url', p.url, 'title', p.title, 'description', p.description,
                          'site', p.site_name, 'has_image', p.has_image, 'w', p.image_w, 'h', p.image_h, 'fetched_at', p.fetched_at))
                        FROM (SELECT DISTINCT ON (url) * FROM mem.link_previews WHERE article_id = a.id ORDER BY url) p),
         'shortlinks', (SELECT json_agg(json_build_object('url', s.url, 'final', s.final_url))
                          FROM (SELECT DISTINCT url, final_url FROM mem.short_links WHERE article_id = a.id) s)
       )::text AS rec
  FROM archive.articles a JOIN archive.boards b ON b.id = a.board_id
 WHERE a.id = ANY($1)";

/// 要搬的文章：已擷取、停止觀察、一小時內沒動過、發文超過保留天數（或補回的舊文）
async fn candidates(ctx: &Ctx, keep_days: i64, skip: &[i64]) -> Result<Vec<i64>> {
    Ok(sqlx::query_scalar(
        r"SELECT a.id FROM archive.articles a
           WHERE a.captured_at IS NOT NULL AND a.state IN ('watching', 'public', 'deleted')
             AND a.next_check_at IS NULL
             AND coalesce(a.last_fetched_at, a.captured_at) < now() - interval '1 hour'
             AND (a.backfill_at IS NOT NULL OR ($1::int > 0 AND a.posted_ts < now() - make_interval(days => $1::int)))
             AND NOT (a.id = ANY($3))
           ORDER BY a.id LIMIT $2",
    )
    .bind(keep_days as i32)
    .bind(BATCH)
    .bind(skip)
    .fetch_all(&ctx.pool)
    .await?)
}

/// ids 裡現在仍然符合搬移條件的（提交前在鎖住之後再確認一次，條件同 candidates）
async fn still_eligible(conn: &mut sqlx::PgConnection, keep_days: i64, ids: &[i64]) -> Result<HashSet<i64>> {
    Ok(sqlx::query_scalar::<_, i64>(
        r"SELECT a.id FROM archive.articles a
           WHERE a.id = ANY($2)
             AND a.captured_at IS NOT NULL AND a.state IN ('watching', 'public', 'deleted')
             AND a.next_check_at IS NULL
             AND coalesce(a.last_fetched_at, a.captured_at) < now() - interval '1 hour'
             AND (a.backfill_at IS NOT NULL OR ($1::int > 0 AND a.posted_ts < now() - make_interval(days => $1::int)))",
    )
    .bind(keep_days as i32)
    .bind(ids)
    .fetch_all(conn)
    .await?
    .into_iter()
    .collect())
}

/// 可以搬的篇數與其中最早可以搬的時間（擷取或最後一次抓取後 1 小時）
async fn ready_count(ctx: &Ctx, keep_days: i64) -> Result<(i64, Option<DateTime<Utc>>)> {
    let r = sqlx::query(
        r"SELECT count(*) AS n, min(coalesce(a.last_fetched_at, a.captured_at)) + interval '1 hour' AS oldest
            FROM archive.articles a
           WHERE a.captured_at IS NOT NULL AND a.state IN ('watching', 'public', 'deleted')
             AND a.next_check_at IS NULL
             AND coalesce(a.last_fetched_at, a.captured_at) < now() - interval '1 hour'
             AND (a.backfill_at IS NOT NULL OR ($1::int > 0 AND a.posted_ts < now() - make_interval(days => $1::int)))",
    )
    .bind(keep_days as i32)
    .fetch_one(&ctx.pool)
    .await?;
    Ok((r.get("n"), r.get("oldest")))
}

struct Built {
    rel: String,
    buf: Vec<u8>,
    first: Option<(String, u64, u32)>,
}

fn new_pack() -> Built {
    let now = Utc::now();
    Built { rel: format!("archive/packs/{}/{}-{}.pack", now.format("%Y/%m"), now.format("%Y%m%d-%H%M%S"), salt()), buf: Vec::new(), first: None }
}

/// 已經打包上傳、還沒提交的一批
struct Evicting {
    ids: Vec<i64>,
    /// 每篇打包當時內容的雜湊（提交前再讀一次比對）
    sums: HashMap<i64, [u8; 32]>,
    pack_rows: Vec<(String, i64, i32)>,
    by_month: HashMap<(String, NaiveDate), Vec<Value>>,
}

fn sum_of(rec: &str) -> [u8; 32] {
    Sha256::digest(rec.as_bytes()).into()
}

/// 搬一批。回傳搬走的篇數（0 = 沒有可搬的）。
///
/// 讀內容、打包、上傳都在交易外（上傳要幾十秒到幾分鐘，不能一直鎖著文章）；這段時間文章可能被重新抓取、
/// 改了內文或狀態。所以提交時先鎖住這批文章、重讀一次：內容和打包時不一樣、或已經不符合搬移條件的算衝突。
/// 有衝突就整批不提交（伺服器上的資料原封不動）、刪掉剛上傳的包，排除衝突的那幾篇重做，最多三次。
pub async fn evict_batch(ctx: &Ctx, dav: &Arc<WebDav>, keep_days: i64) -> Result<usize> {
    // 補檔時列表上有、抓的時候已經不在的文章：沒有內容，直接刪掉那筆
    sqlx::query(
        "SELECT archive.evict(array(SELECT id FROM archive.articles
            WHERE backfill_at IS NOT NULL AND captured_at IS NULL AND backfill_retry_at = 'infinity' LIMIT 5000))",
    )
    .execute(&ctx.pool)
    .await?;
    let mut skip: Vec<i64> = Vec::new();
    for _ in 0..3 {
        let Some(ev) = evict_prepare(ctx, dav, keep_days, &skip).await? else { return Ok(0) };
        match evict_commit(ctx, dav, keep_days, ev).await? {
            Ok(n) => return Ok(n),
            Err(conflicts) => {
                warn!(n = conflicts.len(), "冷儲存：上傳期間有文章被更新，這一批不提交，排除後重做");
                skip.extend(conflicts);
            }
        }
    }
    bail!("冷儲存：連續三次都有文章在上傳期間被更新，這一輪先不搬")
}

/// 挑一批、讀內容、打包上傳（還沒動資料庫裡的文章）。沒有可搬的回 None
async fn evict_prepare(ctx: &Ctx, dav: &Arc<WebDav>, keep_days: i64, skip: &[i64]) -> Result<Option<Evicting>> {
    let ids = candidates(ctx, keep_days, skip).await?;
    if ids.is_empty() {
        return Ok(None);
    }
    let rows = sqlx::query(RECORD_SQL).bind(&ids).fetch_all(&ctx.pool).await?;
    let mut sums = HashMap::with_capacity(rows.len());
    let mut recs: Vec<(String, String, DateTime<Utc>, Value, String)> = Vec::with_capacity(rows.len());
    for r in &rows {
        let entry = json!({
            "id": r.get::<i64, _>("id"), "p": r.get::<String, _>("ptt_id"), "t": r.get::<Option<String>, _>("title"),
            "a": r.get::<Option<String>, _>("author"), "ts": r.get::<DateTime<Utc>, _>("posted_ts").timestamp(),
            "n": r.get::<i32, _>("net_push"), "c": r.get::<String, _>("category"), "h": r.get::<bool, _>("hot"),
        });
        let rec: String = r.get("rec");
        sums.insert(r.get::<i64, _>("id"), sum_of(&rec));
        recs.push((r.get("board"), r.get("ptt_id"), r.get("posted_ts"), entry, rec));
    }
    recs.sort_by(|a, b| (&a.0, a.2, &a.1).cmp(&(&b.0, b.2, &b.1)));

    // 打包
    let mut packs: Vec<Built> = vec![new_pack()];
    let mut by_month: HashMap<(String, NaiveDate), Vec<Value>> = HashMap::new();
    for (board, pid, posted, mut entry, rec) in recs {
        if packs.last().is_some_and(|p| p.buf.len() >= PACK_TARGET) {
            packs.push(new_pack());
        }
        let p = packs.last_mut().expect("至少一包");
        let key = record_key(&ctx.name_key, &board, &pid);
        let sealed = seal_json(&ctx.cipher, &record_aad(&key), rec.as_bytes())?;
        let at = append_record(&mut p.buf, &key, &sealed)?;
        if p.first.is_none() {
            p.first = Some((key.clone(), at.offset, at.len));
        }
        entry["k"] = json!(p.rel.clone());
        entry["o"] = json!(at.offset);
        entry["l"] = json!(at.len);
        by_month.entry((board, month_of(posted))).or_default().push(entry);
    }

    // 上傳文章包，整包回讀比對（之後伺服器上的那一份會整筆刪除），再解開第一筆確認。
    // 上傳前先把路徑記進待刪清單，提交時才拿掉：上傳後沒提交（衝突、失敗、程序中斷）的包之後會被清掉，不會留著沒人管。
    // 兩小時只是「多久沒提交就當成沒人要」；安全不靠這個時間——清理和提交誰能動這個檔由待刪清單那一筆的列鎖決定
    let mut pack_rows = Vec::new();
    for p in packs.into_iter().filter(|p| !p.buf.is_empty()) {
        let records = parse_pack(&p.buf)?.len();
        let bytes = p.buf.len();
        sqlx::query("INSERT INTO ops.offsite_trash (remote, next_try) VALUES ($1, now() + interval '2 hours') ON CONFLICT (remote) DO NOTHING")
            .bind(&p.rel)
            .execute(&ctx.pool)
            .await?;
        crate::packs::put_verified(dav, &p.rel, p.buf).await?;
        if let Some((key, off, len)) = &p.first {
            let (d, rel, off, len) = (dav.clone(), p.rel.clone(), *off, *len as u64);
            let back = tokio::task::spawn_blocking(move || d.get_range(&rel, off, len)).await??;
            open_json(&ctx.cipher, &record_aad(key), &back).context("回讀驗證失敗")?;
        }
        pack_rows.push((p.rel, bytes as i64, records as i32));
    }
    Ok(Some(Evicting { ids, sums, pack_rows, by_month }))
}

/// 提交一批：鎖住文章、確認和打包時一樣，才記錄包與索引項目並整筆刪除（同一個交易）。
/// Ok(篇數) = 已搬走；Err(衝突的文章 id) = 什麼都沒提交，剛上傳的包已交給待刪清單處理。
async fn evict_commit(ctx: &Ctx, dav: &Arc<WebDav>, keep_days: i64, ev: Evicting) -> Result<std::result::Result<usize, Vec<i64>>> {
    let mut tx = ctx.pool.begin().await?;
    // 先取走剛上傳的暫存包在待刪清單裡的那一筆，而且只收「從來沒被清理認領過」的（claimed_at IS NULL，見 packs::drop_trashed）。
    // 取不到 = 清理程序已經認領（檔案可能已經刪了、正在刪、或刪除要求晚一點才生效），這一批不能提交——
    // 不然會刪掉伺服器上的文章、索引卻指到不存在的包。認領是先提交到資料庫才動檔案的，所以這裡看得到。
    // 取到之後到這個交易結束前，清理程序鎖不到這一筆、認領不了。
    for (rel, _, _) in &ev.pack_rows {
        let mine: Option<String> =
            sqlx::query_scalar("DELETE FROM ops.offsite_trash WHERE remote = $1 AND claimed_at IS NULL RETURNING remote").bind(rel).fetch_optional(&mut *tx).await?;
        anyhow::ensure!(mine.is_some(), "剛上傳的包 {rel} 已經被清理程序收走，這一批不提交（文章還在伺服器上，下一輪重新搬）");
    }
    index_lock_shared(&mut tx).await?;
    // 同一看板的月份快取寫入要等這筆提交（見 fetch_index_year）；依名稱順序鎖，避免互等
    let mut boards: Vec<&String> = ev.by_month.keys().map(|(b, _)| b).collect();
    boards.sort();
    boards.dedup();
    for b in boards {
        board_lock(&mut tx, b).await?;
    }
    // 鎖住這批文章（之後別人改不了文章本身，也加不了推文、版本等子資料列），再確認資格與內容
    let locked: HashSet<i64> =
        sqlx::query_scalar::<_, i64>("SELECT archive.evict_lock($1)").bind(&ev.ids).fetch_all(&mut *tx).await?.into_iter().collect();
    let eligible = still_eligible(&mut tx, keep_days, &ev.ids).await?;
    let mut same: HashSet<i64> = HashSet::new();
    for r in sqlx::query(RECORD_SQL).bind(&ev.ids).fetch_all(&mut *tx).await? {
        let id: i64 = r.get("id");
        if ev.sums.get(&id) == Some(&sum_of(&r.get::<String, _>("rec"))) {
            same.insert(id);
        }
    }
    let conflicts: Vec<i64> = ev.ids.iter().copied().filter(|id| !(locked.contains(id) && eligible.contains(id) && same.contains(id))).collect();
    if !conflicts.is_empty() {
        // 取消交易：待刪清單的那幾筆回來了，馬上把剛上傳的包刪掉（刪不掉會留在清單裡之後再清）
        tx.rollback().await?;
        for (rel, _, _) in &ev.pack_rows {
            crate::packs::drop_trashed(ctx, dav, rel, false).await?;
        }
        return Ok(Err(conflicts));
    }
    for (rel, bytes, records) in &ev.pack_rows {
        sqlx::query("INSERT INTO ops.archive_packs (remote, bytes, records) VALUES ($1, $2, $3)")
            .bind(rel)
            .bind(bytes)
            .bind(records)
            .execute(&mut *tx)
            .await?;
    }
    for ((board, month), entries) in &ev.by_month {
        let pids: Vec<String> = entries.iter().map(|e| e["p"].as_str().unwrap_or("").to_string()).collect();
        let vals: Vec<Value> = entries.clone();
        sqlx::query(
            "INSERT INTO ops.archive_pending (board, month, ptt_id, entry)
             SELECT $1, $2, x.p, x.e FROM unnest($3::text[], $4::jsonb[]) AS x(p, e)
             ON CONFLICT (board, ptt_id) DO UPDATE SET month = EXCLUDED.month, entry = EXCLUDED.entry, created_at = now()",
        )
        .bind(board)
        .bind(month)
        .bind(&pids)
        .bind(&vals)
        .execute(&mut *tx)
        .await?;
        // 這個月份多了文章：之前取回放在快取的月份索引作廢（會員下次搜尋會重新取回，才看得到新搬進來的）
        sqlx::query("DELETE FROM ops.archive_cache WHERE kind = 'month' AND board = $1 AND key = $2")
            .bind(board)
            .bind(month.format("%Y-%m").to_string())
            .execute(&mut *tx)
            .await?;
    }
    let n: i32 = sqlx::query_scalar("SELECT archive.evict($1)").bind(&ev.ids).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(Ok(n as usize))
}

/// 暫存的索引項目：同一看板月份累積 SEG_MAX 篇、或最舊的一筆放了 7 天，就寫成索引段；
/// 這一輪所有看板月份的段合成索引包上傳（見 IdxWriter）。同一看板月份的小段累積到 COMPACT_AT 段時一起合併。回傳寫了幾段
pub async fn flush_pending(ctx: &Ctx, dav: &Arc<WebDav>, all: bool) -> Result<usize> {
    let groups: Vec<(String, NaiveDate)> = sqlx::query(
        "SELECT board, month FROM ops.archive_pending GROUP BY board, month
          HAVING $1 OR count(*) >= $2 OR min(created_at) < now() - interval '7 days' LIMIT 5000",
    )
    .bind(all)
    .bind(SEG_MAX as i64)
    .fetch_all(&ctx.pool)
    .await?
    .into_iter()
    .map(|r| (r.get("board"), r.get("month")))
    .collect();
    if groups.is_empty() {
        return Ok(0);
    }
    let mut w = IdxWriter::new();
    let mut done: Vec<(String, Vec<String>)> = Vec::new();
    let mut replaced: Vec<i64> = Vec::new();
    for (board, month) in groups {
        let (pids, pending): (Vec<String>, Vec<Value>) =
            sqlx::query("SELECT ptt_id, entry FROM ops.archive_pending WHERE board = $1 AND month = $2 ORDER BY ptt_id")
                .bind(&board)
                .bind(month)
                .fetch_all(&ctx.pool)
                .await?
                .into_iter()
                .map(|r| (r.get::<String, _>("ptt_id"), r.get::<Value, _>("entry")))
                .unzip();
        let small: Vec<Seg> = sqlx::query(seg_sql!("WHERE board = $1 AND month = $2 AND entries < $3 ORDER BY created_at DESC, id DESC"))
            .bind(&board)
            .bind(month)
            .bind((SEG_MAX / 2) as i32)
            .fetch_all(&ctx.pool)
            .await?
            .iter()
            .map(seg_row)
            .collect();
        let entries = if small.len() + 1 >= COMPACT_AT {
            // 合併時不排除待刪的文章：purge_gone 要靠索引找到它在哪一包；讀的時候本來就會排除
            let mut lists = vec![pending];
            for s in &small {
                lists.push(load_segment(ctx, dav, s).await?);
            }
            replaced.extend(small.iter().map(|s| s.id));
            merge_entries(lists, &HashSet::new())
        } else {
            pending
        };
        w.add(ctx, dav, &board, month, &entries).await?;
        done.push((board, pids));
    }
    w.upload(ctx, dav).await?;
    let mut tx = ctx.pool.begin().await?;
    index_lock_shared(&mut tx).await?;
    w.insert(&mut tx).await?;
    for (board, pids) in &done {
        sqlx::query("DELETE FROM ops.archive_pending WHERE board = $1 AND ptt_id = ANY($2)")
            .bind(board)
            .bind(pids)
            .execute(&mut *tx)
            .await?;
    }
    let old = delete_segs(&mut tx, &replaced).await?;
    tx.commit().await?;
    drop_legacy(ctx, dav, old).await;
    Ok(w.segs.len())
}

// ---------- 取回 ----------

/// 處理一個讀取要求。回傳 false = 沒有要求
pub async fn serve_one(ctx: &Ctx, dav: &Arc<WebDav>) -> Result<bool> {
    let Some(r) = sqlx::query(
        "SELECT kind, board, key FROM ops.archive_requests WHERE done_at IS NULL ORDER BY requested_at LIMIT 1",
    )
    .fetch_optional(&ctx.pool)
    .await?
    else {
        return Ok(false);
    };
    let (kind, board, key): (String, String, String) = (r.get("kind"), r.get("board"), r.get("key"));
    let res = match kind.as_str() {
        "article" => fetch_article(ctx, dav, &board, &key).await,
        "index" => match fetch_index_year(ctx, dav, &board, &key).await {
            Ok(()) => index_fits(ctx, &board, &key).await,
            Err(e) => Err(e),
        },
        other => Err(anyhow::anyhow!("不認得的要求 {other}")),
    };
    let err = match res {
        Ok(()) => None,
        Err(e) => {
            let msg: String = format!("{e:#}").chars().take(300).collect();
            if !msg.starts_with("not_found") && !msg.starts_with("too_large") {
                warn!(kind, board, key, error = %msg, "冷儲存取回失敗");
            }
            Some(msg)
        }
    };
    sqlx::query("UPDATE ops.archive_requests SET done_at = now(), error = $4 WHERE kind = $1 AND board = $2 AND key = $3")
        .bind(&kind)
        .bind(&board)
        .bind(&key)
        .bind(err)
        .execute(&ctx.pool)
        .await?;
    trim_cache(ctx).await?;
    Ok(true)
}

async fn fetch_article(ctx: &Ctx, dav: &Arc<WebDav>, board: &str, pid: &str) -> Result<()> {
    if !valid_board(board) || !valid_pid(pid) {
        bail!("not_found：代碼格式錯誤");
    }
    let month = month_of(pid_time(pid).context("代碼格式錯誤")?);
    let entries = month_entries(ctx, dav, board, month).await?;
    let Some(e) = entries.iter().find(|e| e["p"].as_str() == Some(pid)) else { bail!("not_found") };
    let (rel, off, len) = (
        e["k"].as_str().context("索引缺少包名")?.to_string(),
        e["o"].as_u64().context("索引缺少位置")?,
        e["l"].as_u64().context("索引缺少長度")?,
    );
    let d = dav.clone();
    let sealed = tokio::task::spawn_blocking(move || d.get_range(&rel, off, len)).await??;
    let key = record_key(&ctx.name_key, board, pid);
    let rec = open_json(&ctx.cipher, &record_aad(&key), &sealed)?;
    anyhow::ensure!(rec["ptt_id"].as_str() == Some(pid) && rec["board"].as_str() == Some(board), "內容與索引不符");
    let bytes = serde_json::to_vec(&rec)?.len() as i32;
    sqlx::query(
        "INSERT INTO ops.archive_cache (kind, board, key, data, bytes) VALUES ('article', $1, $2, $3, $4)
         ON CONFLICT (kind, board, key) DO UPDATE SET data = EXCLUDED.data, bytes = EXCLUDED.bytes, fetched_at = now(), last_access = now()",
    )
    .bind(board)
    .bind(pid)
    .bind(sqlx::types::Json(&rec))
    .bind(bytes)
    .execute(&ctx.pool)
    .await?;
    Ok(())
}

/// 某看板某年的索引（舊文搜尋用）：每個月份一筆快取，只留搜尋需要的欄位
async fn fetch_index_year(ctx: &Ctx, dav: &Arc<WebDav>, board: &str, year: &str) -> Result<()> {
    let y: i32 = year.parse().context("年份格式錯誤")?;
    let (from, to) = (NaiveDate::from_ymd_opt(y, 1, 1).context("年份")?, NaiveDate::from_ymd_opt(y + 1, 1, 1).context("年份")?);
    let months: Vec<NaiveDate> = sqlx::query_scalar(
        "SELECT month FROM ops.archive_months WHERE board = $1 AND month >= $2 AND month < $3 ORDER BY month",
    )
    .bind(board)
    .bind(from)
    .bind(to)
    .fetch_all(&ctx.pool)
    .await?;
    for m in months {
        cache_month(ctx, dav, board, m).await?;
    }
    Ok(())
}

/// 把某看板月份的索引放進快取。讀索引（要連冷儲存）的這段時間可能剛好有文章搬進這個月份：
/// 寫入前在看板鎖底下確認索引版本和開始讀的時候一樣，不一樣就重讀——不然會把少了新文章的舊內容寫回去蓋掉。
async fn cache_month(ctx: &Ctx, dav: &Arc<WebDav>, board: &str, m: NaiveDate) -> Result<()> {
    for _ in 0..4 {
        let rev = {
            let mut c = ctx.pool.acquire().await?;
            month_rev(&mut c, board, m).await?
        };
        let entries: Vec<Value> = month_entries(ctx, dav, board, m)
            .await?
            .into_iter()
            .map(|e| json!({ "id": e["id"], "p": e["p"], "t": e["t"], "a": e["a"], "ts": e["ts"], "n": e["n"], "c": e["c"], "h": e["h"] }))
            .collect();
        if cache_month_put(ctx, board, m, &rev, &Value::Array(entries)).await? {
            return Ok(());
        }
    }
    bail!("{board} {m} 的索引一直在變動，稍後再試")
}

/// 索引版本還是 rev 才寫進快取（在看板鎖底下確認）；已經變了回 false，什麼都不寫
async fn cache_month_put(ctx: &Ctx, board: &str, m: NaiveDate, rev: &str, data: &Value) -> Result<bool> {
    let bytes = serde_json::to_vec(data)?.len() as i32;
    let mut tx = ctx.pool.begin().await?;
    board_lock(&mut tx, board).await?;
    if month_rev(&mut tx, board, m).await? != rev {
        return Ok(false);
    }
    sqlx::query(
        "INSERT INTO ops.archive_cache (kind, board, key, data, bytes) VALUES ('month', $1, $2, $3, $4)
         ON CONFLICT (kind, board, key) DO UPDATE SET data = EXCLUDED.data, bytes = EXCLUDED.bytes, fetched_at = now(), last_access = now()",
    )
    .bind(board)
    .bind(m.format("%Y-%m").to_string())
    .bind(sqlx::types::Json(data))
    .bind(bytes)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// 剛取回的某年索引放不放得進快取。放不下（整年比 archive.cache_mb 還大）就把它清掉、回報 too_large：
/// 不然 trim_cache 會馬上清掉其中幾個月，搜尋要整年都在才有結果，下一次又重排整年，永遠等不到。
async fn index_fits(ctx: &Ctx, board: &str, year: &str) -> Result<()> {
    let cap = ctx.live.get().int("archive.cache_mb") * 1024 * 1024;
    let like = format!("{year}-%");
    let total: i64 = sqlx::query_scalar("SELECT coalesce(sum(bytes), 0)::bigint FROM ops.archive_cache WHERE kind = 'month' AND board = $1 AND key LIKE $2")
        .bind(board)
        .bind(&like)
        .fetch_one(&ctx.pool)
        .await?;
    if total <= cap {
        return Ok(());
    }
    sqlx::query("DELETE FROM ops.archive_cache WHERE kind = 'month' AND board = $1 AND key LIKE $2")
        .bind(board)
        .bind(&like)
        .execute(&ctx.pool)
        .await?;
    bail!("too_large：這一年的文章清單有 {} MB，超過快取上限 {} MB（網站設定 archive.cache_mb）", total / 1048576 + 1, cap / 1048576)
}

/// 快取超過上限：最久沒用的先清；做完的要求留一天
async fn trim_cache(ctx: &Ctx) -> Result<()> {
    let cap = ctx.live.get().int("archive.cache_mb") * 1024 * 1024;
    sqlx::query(
        r"DELETE FROM ops.archive_cache c USING (
             SELECT kind, board, key FROM (
               SELECT kind, board, key, sum(bytes) OVER (ORDER BY last_access DESC) AS running FROM ops.archive_cache) x
              WHERE running > $1) d
           WHERE c.kind = d.kind AND c.board = d.board AND c.key = d.key",
    )
    .bind(cap)
    .execute(&ctx.pool)
    .await?;
    sqlx::query("DELETE FROM ops.archive_requests WHERE done_at < now() - interval '1 day'").execute(&ctx.pool).await?;
    Ok(())
}

// ---------- 從冷儲存刪除 ----------

/// 處理 ops.archive_gone：重寫所在的包與指到它的索引段。回傳（處理完的篇數, 沒辦法重寫的包與原因）。
/// 某一包重寫失敗時，那一包裡待刪的文章不標成完成（下次再試），其他包照常處理。
pub async fn purge_gone(ctx: &Ctx, dav: &Arc<WebDav>) -> Result<(usize, Vec<String>)> {
    let gone: Vec<(String, String)> = sqlx::query("SELECT board, ptt_id FROM ops.archive_gone WHERE done_at IS NULL LIMIT 200")
        .fetch_all(&ctx.pool)
        .await?
        .into_iter()
        .map(|r| (r.get("board"), r.get("ptt_id")))
        .collect();
    if gone.is_empty() {
        return Ok((0, Vec::new()));
    }
    // 找出每篇在哪些包（所有段都要看：同一篇可能被搬過不只一次）
    let gone_keys: HashSet<String> = gone.iter().map(|(b, p)| record_key(&ctx.name_key, b, p)).collect();
    let mut packs: Vec<String> = Vec::new();
    let mut packs_of: Vec<HashSet<String>> = Vec::with_capacity(gone.len());
    for (board, pid) in &gone {
        let mut mine = HashSet::new();
        if let Some(t) = pid_time(pid) {
            if let Some(e) = sqlx::query_scalar::<_, Value>("SELECT entry FROM ops.archive_pending WHERE board = $1 AND ptt_id = $2")
                .bind(board)
                .bind(pid)
                .fetch_optional(&ctx.pool)
                .await?
            {
                if let Some(k) = e["k"].as_str() {
                    mine.insert(k.to_string());
                }
            }
            let segs: Vec<Seg> = sqlx::query(seg_sql!("WHERE board = $1 AND month = $2"))
                .bind(board)
                .bind(month_of(t))
                .fetch_all(&ctx.pool)
                .await?
                .iter()
                .map(seg_row)
                .collect();
            for s in &segs {
                for e in load_segment(ctx, dav, s).await? {
                    if e["p"].as_str() == Some(pid.as_str()) {
                        if let Some(k) = e["k"].as_str() {
                            mine.insert(k.to_string());
                        }
                    }
                }
            }
        }
        for k in &mine {
            if !packs.contains(k) {
                packs.push(k.clone());
            }
        }
        packs_of.push(mine);
    }
    // 一包一包重寫。每一包只動「指到這一包」的索引項目：別包的待刪項目留在索引裡，
    // 中途中斷的話下一輪還能靠索引找到它們在哪一包。
    let mut failed: HashSet<String> = HashSet::new();
    let mut problems = Vec::new();
    for old in &packs {
        if let Err(e) = rewrite_pack(ctx, dav, old, &gone_keys).await {
            let msg: String = format!("{old}：{e:#}").chars().take(300).collect();
            warn!(error = %msg, "冷儲存：重寫文章包失敗（原包與索引都沒動），稍後再試");
            problems.push(msg);
            failed.insert(old.clone());
        }
    }
    let (boards, pids): (Vec<String>, Vec<String>) =
        gone.into_iter().zip(&packs_of).filter(|(_, mine)| mine.is_disjoint(&failed)).map(|(g, _)| g).unzip();
    if !pids.is_empty() {
        sqlx::query(
            "UPDATE ops.archive_gone g SET done_at = now() FROM unnest($1::text[], $2::text[]) AS x(b, p) WHERE g.board = x.b AND g.ptt_id = x.p",
        )
        .bind(&boards)
        .bind(&pids)
        .execute(&ctx.pool)
        .await?;
        sqlx::query(
            "DELETE FROM ops.archive_cache c USING unnest($1::text[], $2::text[]) AS x(b, p) WHERE c.kind = 'article' AND c.board = x.b AND c.key = x.p",
        )
        .bind(&boards)
        .bind(&pids)
        .execute(&ctx.pool)
        .await?;
        info!(n = pids.len(), "冷儲存：已刪除文章");
    }
    Ok((pids.len(), problems))
}

/// 重寫一包：拿掉 gone_keys 裡的紀錄；指到這包的索引項目一起改（留下的換新位置、刪除的拿掉）。
/// 指到別包的索引項目原樣保留。任何檢查不過就回錯誤，這時原包、索引、資料庫都沒動：
/// - 下載回來的原包長度或筆數和搬移時記錄的不符（空回應、尾端少一筆）；
/// - 索引指到這一包的某一篇（不在刪除名單裡）在包裡找不到，或位置對不上；
/// - 新包上傳後整包回讀比對不符。
async fn rewrite_pack(ctx: &Ctx, dav: &Arc<WebDav>, old: &str, gone_keys: &HashSet<String>) -> Result<()> {
    let expect: Option<(i64, i32)> = sqlx::query("SELECT bytes, records FROM ops.archive_packs WHERE remote = $1")
        .bind(old)
        .fetch_optional(&ctx.pool)
        .await?
        .map(|r| (r.get(0), r.get(1)));
    let (d, r) = (dav.clone(), old.to_string());
    let buf = tokio::task::spawn_blocking(move || d.get(&r)).await??;
    let built = crate::packs::rebuild_pack(&buf, expect.map(|(b, n)| (b as u64, n as usize)), |key| !gone_keys.contains(key))?;
    drop(buf);
    let was: HashMap<&str, (u64, u32)> = built.old.iter().map(|r| (r.remote.as_str(), (r.offset, r.len))).collect();
    let moved: HashMap<&str, (u64, u32)> = built.kept.iter().map(|r| (r.remote.as_str(), (r.offset, r.len))).collect();
    // 一筆指到舊包的索引項目要怎麼處理：Ok(None) = 拿掉（已刪除）；Ok(Some) = 新位置；Err = 該留的卻找不到
    let place = |key: &str, e: &Value| -> Result<Option<(u64, u32)>> {
        if gone_keys.contains(key) {
            return Ok(None);
        }
        let pid = e["p"].as_str().unwrap_or("?");
        let at = was.get(key).with_context(|| format!("索引裡的 {pid} 在包裡找不到"))?;
        anyhow::ensure!(e["o"].as_u64() == Some(at.0) && e["l"].as_u64() == Some(at.1 as u64), "索引裡 {pid} 的位置和包裡的不一樣");
        Ok(Some(*moved.get(key).context("重組後少了一筆")?))
    };
    // 先把指到舊包的索引段和暫存項目全部算好，確認每一筆該留的都在，才開始上傳
    let segs: Vec<Seg> = sqlx::query(seg_sql!("WHERE packs @> ARRAY[$1]"))
        .bind(old)
        .fetch_all(&ctx.pool)
        .await?
        .iter()
        .map(seg_row)
        .collect();
    let mut seg_entries: Vec<Vec<Value>> = Vec::with_capacity(segs.len());
    let mut live = 0usize;
    for s in &segs {
        let mut entries = Vec::new();
        for mut e in load_segment(ctx, dav, s).await? {
            if e["k"].as_str() == Some(old) {
                let key = record_key(&ctx.name_key, &s.board, e["p"].as_str().unwrap_or(""));
                match place(&key, &e)? {
                    Some((o, l)) => {
                        e["o"] = json!(o);
                        e["l"] = json!(l);
                        live += 1;
                    }
                    None => continue,
                }
            }
            entries.push(e);
        }
        seg_entries.push(entries);
    }
    let pend: Vec<(String, String, Value)> = sqlx::query("SELECT board, ptt_id, entry FROM ops.archive_pending WHERE entry->>'k' = $1")
        .bind(old)
        .fetch_all(&ctx.pool)
        .await?
        .into_iter()
        .map(|r| (r.get("board"), r.get("ptt_id"), r.get("entry")))
        .collect();
    let mut pend_new: Vec<(String, String, Option<Value>)> = Vec::with_capacity(pend.len());
    for (board, pid, mut e) in pend {
        let key = record_key(&ctx.name_key, &board, &pid);
        let at = place(&key, &e)?;
        if let Some((o, l)) = at {
            e["o"] = json!(o);
            e["l"] = json!(l);
            live += 1;
        }
        pend_new.push((board, pid, at.map(|_| e)));
    }
    // 包裡還有東西要留、索引卻一筆都沒指到它：不對勁（索引不完整），不要動
    anyhow::ensure!(built.kept.is_empty() || live > 0 || expect.is_some(), "沒有索引指到這一包，也沒有這一包的紀錄，不重寫");

    let new_rel = (!built.kept.is_empty()).then(|| new_pack().rel);
    if let Some(nr) = &new_rel {
        crate::packs::put_verified(dav, nr, built.buf.clone()).await?;
    }
    let mut w = IdxWriter::new();
    for (s, entries) in segs.iter().zip(&mut seg_entries) {
        for e in entries.iter_mut() {
            if e["k"].as_str() == Some(old) {
                e["k"] = json!(new_rel.as_deref().context("留下的項目沒有新包")?);
            }
        }
        w.add(ctx, dav, &s.board, s.month, entries).await?;
    }
    w.upload(ctx, dav).await?;
    let ids: Vec<i64> = segs.iter().map(|s| s.id).collect();
    let mut tx = ctx.pool.begin().await?;
    index_lock_shared(&mut tx).await?;
    let old_segs = delete_segs(&mut tx, &ids).await?;
    w.insert(&mut tx).await?;
    // 還在暫存的索引項目也要改指新包（刪除的拿掉）
    for (board, pid, e) in pend_new {
        match e {
            Some(mut e) => {
                e["k"] = json!(new_rel.as_deref().context("留下的項目沒有新包")?);
                sqlx::query("UPDATE ops.archive_pending SET entry = $3 WHERE board = $1 AND ptt_id = $2")
                    .bind(&board)
                    .bind(&pid)
                    .bind(&e)
                    .execute(&mut *tx)
                    .await?;
            }
            None => {
                sqlx::query("DELETE FROM ops.archive_pending WHERE board = $1 AND ptt_id = $2")
                    .bind(&board)
                    .bind(&pid)
                    .execute(&mut *tx)
                    .await?;
            }
        }
    }
    sqlx::query("DELETE FROM ops.archive_packs WHERE remote = $1").bind(old).execute(&mut *tx).await?;
    if let Some(nr) = &new_rel {
        sqlx::query("INSERT INTO ops.archive_packs (remote, bytes, records) VALUES ($1, $2, $3)")
            .bind(nr)
            .bind(built.buf.len() as i64)
            .bind(built.kept.len() as i32)
            .execute(&mut *tx)
            .await?;
    }
    // 舊檔記進待刪清單，和上面同一個交易：提交後就算馬上中斷、或刪除失敗，之後也會重試到刪掉為止
    crate::packs::trash_in_tx(&mut tx, old).await?;
    tx.commit().await?;
    // 舊檔最後才刪（中途失敗時資料庫還指著舊檔，仍讀得到）；舊的索引包由 gc_idx_packs 在沒有段指到時刪掉
    drop_legacy(ctx, dav, old_segs).await;
    crate::packs::drop_trashed(ctx, dav, old, false).await?;
    Ok(())
}

// ---------- 抽查 ----------

/// 隨機抽幾段索引、各抽幾篇，取回解密確認身分相符。回傳（抽查篇數, 問題）
pub async fn scrub(ctx: &Ctx, dav: &Arc<WebDav>) -> Result<(usize, Vec<String>)> {
    let segs: Vec<Seg> = sqlx::query(seg_sql!("ORDER BY random() LIMIT 5")).fetch_all(&ctx.pool).await?.iter().map(seg_row).collect();
    let (mut checked, mut problems) = (0usize, Vec::new());
    for s in &segs {
        let (rel, board) = (format!("{}#{:?}", s.remote, s.at), &s.board);
        let entries = match load_segment(ctx, dav, s).await {
            Ok(e) => e,
            Err(e) => {
                problems.push(format!("索引段 {rel}：{e:#}"));
                continue;
            }
        };
        let n = entries.len();
        for i in 0..n.min(10) {
            let e = &entries[(i * 7919) % n];
            let (Some(k), Some(o), Some(l), Some(pid)) = (e["k"].as_str(), e["o"].as_u64(), e["l"].as_u64(), e["p"].as_str()) else {
                problems.push(format!("索引段 {rel} 有不完整的項目"));
                continue;
            };
            let (d, k2) = (dav.clone(), k.to_string());
            let res = async {
                let sealed = tokio::task::spawn_blocking(move || d.get_range(&k2, o, l)).await??;
                let rec = open_json(&ctx.cipher, &record_aad(&record_key(&ctx.name_key, board, pid)), &sealed)?;
                anyhow::ensure!(rec["ptt_id"].as_str() == Some(pid) && rec["id"] == e["id"], "內容與索引不符");
                anyhow::Ok(())
            }
            .await;
            checked += 1;
            if let Err(err) = res {
                problems.push(format!("{board}/{pid}：{err:#}"));
            }
        }
    }
    Ok((checked, problems))
}

// ---------- 背景工作 ----------

async fn status(ctx: &Ctx, ok: bool, detail: Value) {
    let _ = sqlx::query("UPDATE ops.status SET ok = $1, detail = $2, checked_at = now() WHERE component = 'archive'")
        .bind(ok)
        .bind(sqlx::types::Json(detail))
        .execute(&ctx.pool)
        .await;
}

/// 取回：一直處理排隊的要求（一次一個）
pub async fn request_loop(ctx: Arc<Ctx>) {
    loop {
        let did = if ctx.live.get().bool("offsite.enabled") {
            match offsite(&ctx).await {
                Ok(d) => serve_one(&ctx, &d).await.unwrap_or_else(|e| {
                    warn!(error = %e, "冷儲存取回失敗");
                    false
                }),
                Err(_) => false,
            }
        } else {
            false
        };
        tokio::time::sleep(std::time::Duration::from_secs(if did { 1 } else { 3 })).await;
    }
}

/// 搬移、刪除、抽查
pub async fn evict_loop(ctx: Arc<Ctx>) {
    tokio::time::sleep(std::time::Duration::from_secs(90)).await;
    let mut last_scrub: Option<std::time::Instant> = None;
    let mut consec_fails = 0u32;
    let mut alerted = false;
    let mut synced_ok = false;
    // 有文章包沒辦法安全重寫時：過幾小時再試（每次都要整包下載），只通知一次
    let mut purge_after = std::time::Instant::now();
    let mut purge_alerted = false;
    loop {
        let s = ctx.live.get();
        if !(s.bool("archive.enabled") && s.bool("offsite.enabled")) {
            tokio::time::sleep(std::time::Duration::from_secs(300)).await;
            continue;
        }
        if rebuild_running(&ctx).await.unwrap_or(false) {
            status(&ctx, true, json!({ "message": "索引重建進行中，搬移與刪除暫停" })).await;
            synced_ok = false;
            tokio::time::sleep(std::time::Duration::from_secs(300)).await;
            continue;
        }
        let res = async {
            let d = offsite(&ctx).await?;
            {
                let _write_guard = ctx.offsite_write.lock().await;
                crate::packs::sweep_trash(&ctx, &d).await?;
                if std::time::Instant::now() >= purge_after {
                    let (_, problems) = purge_gone(&ctx, &d).await?;
                    if problems.is_empty() {
                        purge_alerted = false;
                    } else {
                        purge_after = std::time::Instant::now() + std::time::Duration::from_secs(6 * 3600);
                        let msg = problems.join("；").chars().take(800).collect::<String>();
                        status(&ctx, false, json!({ "message": format!("有文章包無法重寫（待刪的文章還在冷儲存，6 小時後再試）：{msg}") })).await;
                        if !purge_alerted {
                            let _ = enqueue(&ctx.pool, "alert", "alert.archive_purge", "💾 冷儲存刪除文章失敗", &msg, 4, &["floppy_disk", "warning"]).await;
                            purge_alerted = true;
                        }
                    }
                }
                while migrate_legacy(&ctx, &d).await? > 0 {}
            }
            let mut moved = 0usize;
            let t0 = std::time::Instant::now();
            // 湊滿一批才搬（或最舊的一篇已等 6 小時），免得冷儲存上一堆小包；一輪最多 30 分鐘
            let (ready, oldest) = ready_count(&ctx, s.int("archive.keep_days")).await?;
            if ready >= BATCH || oldest.is_some_and(|t| Utc::now() - t > chrono::Duration::hours(6)) {
                while t0.elapsed() < std::time::Duration::from_secs(1800) {
                    // 每一批釋放一次排隊鎖，讓整點的網站資料備份不用等滿 30 分鐘就能插隊完成
                    let n = {
                        let _write_guard = ctx.offsite_write.lock().await;
                        evict_batch(&ctx, &d, s.int("archive.keep_days")).await?
                    };
                    moved += n;
                    if n < BATCH as usize {
                        break;
                    }
                }
            }
            let (segs, dropped) = {
                let _write_guard = ctx.offsite_write.lock().await;
                let segs = flush_pending(&ctx, &d, false).await?;
                let dropped = gc_idx_packs(&ctx, &d).await?;
                (segs, dropped)
            };
            if moved > 0 || segs > 0 || dropped > 0 {
                info!(moved, segs, dropped, secs = t0.elapsed().as_secs(), "冷儲存：搬走文章");
            }
            if last_scrub.is_none_or(|t| t.elapsed() > std::time::Duration::from_secs(7 * 86400)) {
                last_scrub = Some(std::time::Instant::now());
                let (checked, problems) = scrub(&ctx, &d).await?;
                if problems.is_empty() {
                    status(&ctx, true, json!({ "message": format!("抽查 {checked} 篇，全部正常"), "moved": moved })).await;
                } else {
                    let msg = problems.join("；").chars().take(800).collect::<String>();
                    status(&ctx, false, json!({ "message": format!("抽查發現問題：{msg}") })).await;
                    let _ = enqueue(&ctx.pool, "alert", "alert.archive_scrub", "💾 舊文冷儲存抽查有問題", &msg, 4, &["floppy_disk", "warning"]).await;
                }
            }
            anyhow::Ok(moved)
        }
        .await;
        match res {
            Ok(moved) => {
                // 有文章包沒辦法重寫時，狀態留著那個問題，不蓋成「正常」
                if std::time::Instant::now() < purge_after {
                } else if consec_fails > 0 && alerted {
                    status(&ctx, true, json!({ "message": "冷儲存已恢復正常", "moved": moved })).await;
                } else if !synced_ok || moved > 0 {
                    status(&ctx, true, json!({ "message": format!("運作正常（本輪搬移 {moved} 篇）"), "moved": moved })).await;
                }
                consec_fails = 0;
                alerted = false;
                synced_ok = true;
            }
            Err(e) => {
                consec_fails = consec_fails.saturating_add(1);
                let msg: String = format!("{e:#}").chars().take(500).collect();
                warn!(error = %msg, consec_fails, "冷儲存搬移失敗");
                if consec_fails >= crate::ALERT_AFTER_FAILS {
                    if !alerted {
                        let _ = enqueue(&ctx.pool, "alert", "alert.archive_failed", "💾 舊文冷儲存搬移失敗", &msg, 4, &["floppy_disk", "warning"]).await;
                        alerted = true;
                    }
                    status(&ctx, false, json!({ "message": format!("搬移失敗：{msg}") })).await;
                }
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(600)).await;
    }
}

// ---------- 重建索引 ----------

fn record_category(d: &Value) -> &'static str {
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

/// 重建掃描的結果：掃描當時的文章包清單，和寫好、已上傳、還沒記錄的新索引
struct Rebuilt {
    packs: Vec<(i64, String, i32)>,
    w: IdxWriter,
    unreadable: Vec<String>,
}

/// 索引段遺失或損毀時：重新讀每一包（每筆自帶看板、代碼、id），重寫全部索引段，取代舊的。
///
/// 這是另外執行的指令，和背景的搬移工作不在同一個程序：整段期間持有 INDEX_LOCK 的獨占鎖，背景工作
/// 拿不到共用鎖就不會寫入新的包與索引項目。提交前再核對一次文章包清單，和開始掃描時不一樣（例如有沒拿鎖的
/// 舊版程式在跑）就整個放棄、什麼都不改，可以直接重跑。
pub async fn rebuild_index(ctx: &Ctx, allow_missing: bool) -> Result<()> {
    let dav = offsite(ctx).await?;
    let mut lock = ctx.pool.acquire().await?;
    eprintln!("等待進行中的搬移工作提交…");
    sqlx::query("SELECT pg_advisory_lock($1)").bind(INDEX_LOCK).execute(&mut *lock).await?;
    let res = async {
        let scan = rebuild_scan(ctx, &dav, allow_missing).await?;
        let missing = scan.unreadable.clone();
        Ok::<_, anyhow::Error>((rebuild_commit(ctx, &dav, scan).await?, missing))
    }
    .await;
    sqlx::query("SELECT pg_advisory_unlock($1)").bind(INDEX_LOCK).execute(&mut *lock).await?;
    let ((packs, segs, files, dropped), missing) = res?;
    if !missing.is_empty() {
        bail!("索引只重建了可讀的 {} 包，以下 {} 包保留原資料、仍需修復：\n{}",
            packs - missing.len(), missing.len(), missing.join("\n"));
    }
    eprintln!("重建完成：{packs} 包文章，{segs} 段索引（{files} 個索引包，刪掉 {dropped} 個舊索引包）");
    Ok(())
}

async fn rebuild_scan(ctx: &Ctx, dav: &Arc<WebDav>, allow_missing: bool) -> Result<Rebuilt> {
    let packs: Vec<(i64, String, i32)> = sqlx::query_as("SELECT id, remote, records FROM ops.archive_packs ORDER BY created_at, id")
        .fetch_all(&ctx.pool)
        .await?;
    // 大量索引列放在資料庫的暫存表；程式記憶體只留一個文章包與一段索引。
    let mut tx = ctx.pool.begin().await?;
    sqlx::query(
        r"CREATE TEMP TABLE rebuild_entries (
            board text NOT NULL, ptt_id text NOT NULL, month date NOT NULL, entry jsonb NOT NULL,
            PRIMARY KEY (board, month, ptt_id)
          ) ON COMMIT DROP",
    ).execute(&mut *tx).await?;
    let mut unreadable = Vec::new();
    for (_, rel, records) in &packs {
        let batch = read_rebuild_entries(ctx, dav, rel, *records).await;
        let batch = match batch {
            Ok(batch) => batch,
            Err(error) => {
                unreadable.push(rel.clone());
                warn!(%rel, error = %error, "文章包無法讀取，繼續檢查其餘包");
                continue;
            }
        };
        // 包依建立時間排序，同一篇以後面（較新）的為準。
        let (mut boards, mut pids, mut dates, mut values) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for ((board, pid), (month, value)) in batch {
            boards.push(board);
            pids.push(pid);
            dates.push(month);
            values.push(sqlx::types::Json(value));
        }
        sqlx::query(
            r"INSERT INTO pg_temp.rebuild_entries (board, ptt_id, month, entry)
              SELECT * FROM unnest($1::text[], $2::text[], $3::date[], $4::jsonb[])
              ON CONFLICT (board, month, ptt_id) DO UPDATE SET entry = EXCLUDED.entry",
        ).bind(boards).bind(pids).bind(dates).bind(values).execute(&mut *tx).await?;
    }
    anyhow::ensure!(unreadable.is_empty() || (allow_missing && unreadable.len() < packs.len()),
        "有 {} 個文章包無法讀取，索引未變更", unreadable.len());
    let groups: Vec<(String, NaiveDate)> = sqlx::query_as(
        "SELECT DISTINCT board, month FROM pg_temp.rebuild_entries ORDER BY board, month",
    ).fetch_all(&mut *tx).await?;
    let mut w = IdxWriter::new();
    for (board, month) in groups {
        let mut cursor = String::new();
        loop {
            let batch: Vec<(String, Value)> = sqlx::query_as(
                r"SELECT ptt_id, entry FROM pg_temp.rebuild_entries WHERE board = $1 AND month = $2 AND ptt_id > $3
                   ORDER BY ptt_id LIMIT $4",
            ).bind(&board).bind(month).bind(&cursor).bind(SEG_MAX as i64).fetch_all(&mut *tx).await?;
            let Some((last, _)) = batch.last() else { break };
            cursor.clone_from(last);
            let entries = batch.into_iter().map(|(_, entry)| entry).collect::<Vec<_>>();
            w.add(ctx, dav, &board, month, &entries).await?;
        }
    }
    w.upload(ctx, dav).await?;
    tx.commit().await?;
    Ok(Rebuilt { packs, w, unreadable })
}

type RebuildEntries = HashMap<(String, String), (NaiveDate, Value)>;

async fn read_rebuild_entries(ctx: &Ctx, dav: &Arc<WebDav>, rel: &str, expected: i32) -> Result<RebuildEntries> {
    let (dav, remote) = (dav.clone(), rel.to_string());
    let buf = tokio::task::spawn_blocking(move || dav.get(&remote)).await??;
    let records = parse_pack(&buf)?;
    anyhow::ensure!(i32::try_from(records.len())? == expected,
        "文章包篇數不符（預期 {expected}，實際 {}）", records.len());
    let mut entries = HashMap::new();
    for rec in records {
        let sealed = &buf[rec.offset as usize..rec.offset as usize + rec.len as usize];
        let v = open_json(&ctx.cipher, &record_aad(&rec.remote), sealed).context("索引項目的文章無法讀取")?;
        let (Some(board), Some(pid)) = (v["board"].as_str(), v["ptt_id"].as_str()) else {
            bail!("文章包的紀錄缺少看板或文章代碼");
        };
        let Some(t) = pid_time(pid) else { bail!("文章包的文章代碼無效") };
        let entry = json!({
            "id": v["id"], "p": pid, "t": v["title"].as_str().or(v["index_title"].as_str()),
            "a": v["author"].as_str().or(v["index_author"].as_str()), "ts": t.timestamp(), "n": v["net_push"],
            "c": record_category(&v), "h": !v["hot_at"].is_null(), "k": rel, "o": rec.offset, "l": rec.len,
        });
        entries.insert((board.to_owned(), pid.to_owned()), (month_of(t), entry));
    }
    Ok(entries)
}

/// 回傳（文章包數, 索引段數, 索引包數, 刪掉的舊索引包數）
async fn rebuild_commit(ctx: &Ctx, dav: &Arc<WebDav>, scan: Rebuilt) -> Result<(usize, usize, usize, usize)> {
    let Rebuilt { packs, w, unreadable } = scan;
    let mut tx = ctx.pool.begin().await?;
    // 掃描之後文章包清單有變（多了新包、或有包被重寫）：新索引不完整，不能拿來取代，也不能清掉暫存項目
    sqlx::query("LOCK TABLE ops.archive_packs, ops.archive_pending IN SHARE ROW EXCLUSIVE MODE").execute(&mut *tx).await?;
    let now: Vec<(i64, String, i32)> = sqlx::query_as("SELECT id, remote, records FROM ops.archive_packs ORDER BY created_at, id")
        .fetch_all(&mut *tx)
        .await?;
    let rels: Vec<String> = packs.iter().map(|(_, r, _)| r.clone()).collect();
    let stray: i64 = sqlx::query_scalar("SELECT count(*) FROM ops.archive_pending WHERE NOT (entry->>'k' = ANY($1))").bind(&rels).fetch_one(&mut *tx).await?;
    if now != packs || stray > 0 {
        drop(tx);
        // 剛上傳的新索引包沒有被記錄：刪掉（刪不掉也只是多幾個沒人指到的檔）
        for (rel, _) in &w.files {
            let (d, r) = (dav.clone(), rel.clone());
            let _ = tokio::task::spawn_blocking(move || d.delete(&r)).await;
        }
        bail!("重建期間文章包有變動（開始時 {} 包，現在 {} 包，{stray} 筆暫存項目指到新的包）：索引沒有更動，請確認背景服務是新版後重跑", packs.len(), now.len());
    }
    let old = sqlx::query_scalar::<_, Option<String>>(
        "DELETE FROM ops.archive_segments WHERE NOT (packs && $1) RETURNING CASE WHEN seg_offset IS NULL THEN remote END",
    ).bind(&unreadable)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .flatten()
        .collect();
    sqlx::query("DELETE FROM ops.archive_pending WHERE NOT (entry->>'k' = ANY($1))")
        .bind(&unreadable).execute(&mut *tx).await?;
    // 月份索引的快取可能是用壞掉的索引做的：一起作廢
    sqlx::query("DELETE FROM ops.archive_cache WHERE kind = 'month'").execute(&mut *tx).await?;
    w.insert(&mut tx).await?;
    tx.commit().await?;
    drop_legacy(ctx, dav, old).await;
    let dropped = gc_idx_packs(ctx, dav).await?;
    Ok((packs.len(), w.segs.len(), w.files.len(), dropped))
}

// ---------- 離線解開（主機整台不見時） ----------

/// 把下載回來的文章包全部解開，每篇一行 JSON 輸出到 stdout（不需要資料庫，也不需要索引）。
/// dir 可以是整個 archive 資料夾（裡面有 packs 和 idx），也可以直接是 archive/packs。
pub fn decrypt_archive(cipher: &Cipher, dir: &Path) -> Result<()> {
    let (packs, n) = decrypt_archive_to(cipher, dir, &mut std::io::stdout().lock())?;
    eprintln!("解開 {packs} 包，共 {n} 篇");
    Ok(())
}

/// 回傳（包數, 篇數）。idx 底下的是索引包（格式與金鑰用途都不同），不是文章，不處理。
fn decrypt_archive_to(cipher: &Cipher, dir: &Path, out: &mut impl Write) -> Result<(usize, usize)> {
    anyhow::ensure!(dir.is_dir(), "{} 不是資料夾", dir.display());
    let root = if dir.join("packs").is_dir() { dir.join("packs") } else { dir.to_path_buf() };
    let mut files = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d)? {
            let p = e?.path();
            if p.is_dir() {
                // 傳進來的資料夾底下第一層的 idx：索引包，跳過
                if !(d == root && p.file_name().is_some_and(|n| n == "idx")) {
                    stack.push(p);
                }
            } else if p.extension().is_some_and(|x| x == "pack") {
                files.push(p);
            }
        }
    }
    anyhow::ensure!(!files.is_empty(), "{} 底下找不到文章包（.pack）。請給下載回來的 archive 資料夾，或它底下的 packs 資料夾", dir.display());
    files.sort();
    let mut n = 0usize;
    for p in &files {
        let buf = std::fs::read(p)?;
        for rec in parse_pack(&buf).with_context(|| format!("{} 的格式不對", p.display()))? {
            let sealed = &buf[rec.offset as usize..rec.offset as usize + rec.len as usize];
            let v = open_json(cipher, &record_aad(&rec.remote), sealed).with_context(|| format!("{} 的一筆解不開", p.display()))?;
            serde_json::to_writer(&mut *out, &v)?;
            out.write_all(b"\n")?;
            n += 1;
        }
    }
    Ok((files.len(), n))
}

#[cfg(test)]
#[path = "archive_safety_tests.rs"]
mod safety;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_names() {
        let cipher = Cipher::from_key(&[7u8; 32]).unwrap();
        let key = record_key(&[1u8; 32], "Gossiping", "M.1626714862.A.347");
        assert_eq!(key.len(), 64);
        assert_ne!(key, record_key(&[1u8; 32], "Gossiping", "M.1626714862.A.348"));
        let v = json!({ "id": 5, "ptt_id": "M.1626714862.A.347", "body": "內文".repeat(100) });
        let sealed = seal_json(&cipher, &record_aad(&key), &serde_json::to_vec(&v).unwrap()).unwrap();
        assert_eq!(open_json(&cipher, &record_aad(&key), &sealed).unwrap(), v);
        // AAD 綁定名稱：換一個名稱就解不開
        assert!(open_json(&cipher, &record_aad("other"), &sealed).is_err());
        let mut buf = Vec::new();
        let at = append_record(&mut buf, &key, &sealed).unwrap();
        let recs = parse_pack(&buf).unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!((recs[0].offset, recs[0].len), (at.offset, at.len));
        assert_eq!(month_of(pid_time("M.1626714862.A.347").unwrap()), NaiveDate::from_ymd_opt(2021, 7, 1).unwrap());
        assert!(valid_pid("M.1626714862.A.347") && !valid_pid("M.x.A.1") && !valid_pid("../x"));
        assert!(valid_board("C_Chat") && !valid_board("a/b"));
    }

    #[test]
    fn merge_keeps_highest_id() {
        let newer = vec![json!({ "p": "M.1.A.1", "id": 5, "k": "a" }), json!({ "p": "M.2.A.2", "id": 7, "k": "b" })];
        let older = vec![json!({ "p": "M.1.A.1", "id": 9, "k": "c" }), json!({ "p": "M.2.A.2", "id": 7, "k": "d" }), json!({ "p": "M.3.A.3", "id": 1 })];
        let gone: HashSet<String> = ["M.3.A.3".to_string()].into();
        let out = merge_entries(vec![newer, older], &gone);
        assert_eq!(out.len(), 2);
        // id 大的勝出（就算在較舊的段）；一樣大的留先出現的
        assert_eq!(out[0]["k"], "c");
        assert_eq!(out[1]["k"], "b");
    }
}
