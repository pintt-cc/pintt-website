//! 圖片冷儲存：打包上傳到 WebDAV、刪除後重寫、按需取回。
//!
//! **打包格式**（`images/packs/<年>/<月>/<時間>-<亂碼>.pack`，分年月資料夾，免得單一資料夾檔案太多）：一筆接一筆，每筆是
//! `"PTP1"` ‖ u16 檔名長度 ‖ 冷儲存檔名（HMAC，十六進位）‖ u32 密文長度 ‖ 密文。
//! 密文和舊的逐張上傳一樣（`seal_image`：backup_key 加密，AAD 綁定冷儲存檔名，明文裡含原本的儲存鍵），
//! 所以一筆可以單獨用 HTTP Range 取回解密，整包下載回來也能不靠資料庫全部解開（`decrypt-images`）。
//!
//! - 打包：還沒備份的圖累積到約 48 MB（或最舊的一張已等 6 小時）就打成一包上傳，再整包回讀比對。
//!   讀不到的圖（來源暫時離線、檔案還沒寫完）記在 Retry 裡，過一段時間自動再試，不用重新啟動。
//!   依圖片所屬文章的發文時間、文章排序，同一篇（和差不多時間的文章）的圖盡量在同一包，還原時要下載的包比較少。
//! - 刪除：圖片從資料庫刪除後，冷儲存那筆標上 gone_at；超過 7 天的就重寫那一包（下載、拿掉、重新上傳）。
//!   重寫時每一筆用同一個截止時間判斷：同一包裡剛標記、還沒滿寬限期的照樣留著（標記也留著）。
//!   下載回來的原包長度或筆數和紀錄不符、或少了任何一筆該留的，就中止（原包與資料庫都不動），記在
//!   ops.image_packs.compact_failed_at，隔一段時間再試。
//!   重寫完換掉的舊檔記在 ops.offsite_trash，刪除失敗會一直重試到刪掉為止。
//!   舊的逐張上傳（pack_id 為 NULL）直接刪檔。
//! - 舊的逐張上傳（`images/<前兩碼>/<檔名>.enc`）：圖還在本機／R2 的，會和新圖一樣打包，打包成功後刪掉那個單檔；
//!   全部轉完後把空的 `images/00`…`images/ff` 資料夾刪掉。
//! - 取回：ops.image_restores 有要求時，從冷儲存（或 R2）讀回、解密，放進快取目錄給 member-api 讀；閒置 7 天後清掉。

use crate::store::BlobStore;
use crate::webdav::WebDav;
use crate::{image_rel, offsite, open_image, r2, remote_name, safe_rel, seal_image, Ctx};
use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use tracing::{info, warn};

/// 一包的目標大小（要小於 WebDAV 單次下載上限 64 MB，重寫時整包下載）
const PACK_TARGET: usize = 48 * 1024 * 1024;
/// 不滿一包時，最舊的一張等多久就先打包
const PACK_MAX_WAIT_HOURS: i64 = 6;
/// 刪除的圖在冷儲存最多留幾天（之後重寫那一包把它拿掉）；與隱私權政策「已刪除資料在備份中最長約 14 天」一致
const GONE_GRACE_DAYS: i64 = 7;
/// 取回的圖在快取裡閒置幾天後刪除
const CACHE_IDLE_DAYS: i64 = 7;
/// 重寫失敗的包隔幾小時再試
const COMPACT_RETRY_HOURS: i32 = 6;
const MAGIC: &[u8; 4] = b"PTP1";

/// 一筆紀錄在包裡的位置（offset 指向密文開頭）
pub struct Rec {
    pub remote: String,
    pub offset: u64,
    pub len: u32,
}

pub(crate) fn append_record(buf: &mut Vec<u8>, remote: &str, sealed: &[u8]) -> Result<Rec> {
    buf.extend_from_slice(MAGIC);
    buf.extend_from_slice(&u16::try_from(remote.len())?.to_be_bytes());
    buf.extend_from_slice(remote.as_bytes());
    buf.extend_from_slice(&u32::try_from(sealed.len())?.to_be_bytes());
    let offset = buf.len() as u64;
    buf.extend_from_slice(sealed);
    Ok(Rec { remote: remote.to_string(), offset, len: sealed.len() as u32 })
}

/// 解析整包：回傳每筆的位置
pub fn parse_pack(buf: &[u8]) -> Result<Vec<Rec>> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < buf.len() {
        anyhow::ensure!(buf.len() >= i + 6 && &buf[i..i + 4] == MAGIC, "包的格式錯誤（位置 {i}）");
        let n = u16::from_be_bytes([buf[i + 4], buf[i + 5]]) as usize;
        let p = i + 6;
        anyhow::ensure!(buf.len() >= p + n + 4, "包被截斷");
        let remote = std::str::from_utf8(&buf[p..p + n])?.to_string();
        let q = p + n;
        let len = u32::from_be_bytes([buf[q], buf[q + 1], buf[q + 2], buf[q + 3]]);
        let offset = (q + 4) as u64;
        anyhow::ensure!(buf.len() as u64 >= offset + len as u64, "包被截斷");
        out.push(Rec { remote, offset, len });
        i = offset as usize + len as usize;
    }
    Ok(out)
}

/// 重寫一包的結果：新包內容、留下的紀錄（新位置）、原包的全部紀錄
pub(crate) struct Rebuilt {
    pub buf: Vec<u8>,
    pub kept: Vec<Rec>,
    pub old: Vec<Rec>,
}

/// 重寫前檢查下載回來的原包，再重組出要留下的紀錄（keep 回 true 的留）。
/// expect =（上傳時記錄的位元組數, 筆數）：長度或筆數不符就中止——空回應、或剛好在紀錄邊界少了尾端幾筆時
/// parse_pack 本身不會報錯，不檢查的話少掉的會被當成「不用留」。
pub(crate) fn rebuild_pack(old: &[u8], expect: Option<(u64, usize)>, keep: impl Fn(&str) -> bool) -> Result<Rebuilt> {
    if let Some((bytes, _)) = expect {
        anyhow::ensure!(old.len() as u64 == bytes, "下載回來的包長度不對（{}，紀錄是 {bytes}）", old.len());
    }
    let recs = parse_pack(old)?;
    if let Some((_, records)) = expect {
        anyhow::ensure!(recs.len() == records, "下載回來的包筆數不對（{}，紀錄是 {records}）", recs.len());
    }
    let mut buf = Vec::with_capacity(old.len());
    let mut kept = Vec::new();
    for rec in &recs {
        if keep(&rec.remote) {
            let sealed = &old[rec.offset as usize..rec.offset as usize + rec.len as usize];
            kept.push(append_record(&mut buf, &rec.remote, sealed)?);
        }
    }
    Ok(Rebuilt { buf, kept, old: recs })
}

/// 上傳後整包回讀比對（長度與雜湊，不是只看第一筆）；不符就刪掉剛上傳的檔並回錯誤
pub(crate) async fn put_verified(d: &Arc<WebDav>, rel: &str, buf: Vec<u8>) -> Result<()> {
    let (len, sum) = (buf.len(), Sha256::digest(&buf));
    let (d2, rel2) = (d.clone(), rel.to_string());
    tokio::task::spawn_blocking(move || d2.put(&rel2, buf)).await??;
    let (d2, rel2) = (d.clone(), rel.to_string());
    let back = tokio::task::spawn_blocking(move || d2.get(&rel2)).await?;
    let problem = match back {
        Ok(b) if b.len() == len && Sha256::digest(&b) == sum => return Ok(()),
        Ok(b) => format!("回讀的內容與上傳的不同（{} 位元組，上傳 {len}）", b.len()),
        Err(e) => format!("回讀失敗：{e:#}"),
    };
    let (d2, rel2) = (d.clone(), rel.to_string());
    if let Ok(Err(e)) = tokio::task::spawn_blocking(move || d2.delete(&rel2)).await {
        warn!(rel, error = %e, "刪除驗證失敗的檔案失敗");
    }
    bail!("上傳後回讀驗證失敗（{rel}）：{problem}")
}

// ---------- 換掉的舊檔 ----------

/// 交易內：把資料庫即將不再指到的舊檔記下來（提交後才真的去刪，見 drop_trashed）
pub(crate) async fn trash_in_tx(conn: &mut sqlx::PgConnection, rel: &str) -> Result<()> {
    sqlx::query("INSERT INTO ops.offsite_trash (remote) VALUES ($1) ON CONFLICT (remote) DO NOTHING").bind(rel).execute(conn).await?;
    Ok(())
}

/// 刪一個記在 ops.offsite_trash 的檔案。回傳 true = 這次刪掉了。
///
/// 上傳後還沒提交的暫存包也記在這張表裡，所以「清理」和「搬移的提交（archive::evict_commit）」可能看上同一個檔。
/// 規則是：**清理一旦認領，這個路徑就永遠不能再拿來提交。** 分三步，每一步各自提交：
///
/// 1. 認領：鎖住那一筆（FOR UPDATE SKIP LOCKED）、重新確認它還在（only_due 時還要已經到期），寫入 claimed_at 並**提交**。
///    提交那邊正拿著同一筆（它的交易裡已經刪掉、還沒提交）時鎖不到，這次就不動。
/// 2. 對冷儲存送出刪除。這時候才動檔案。
/// 3. 刪掉了就銷紀錄；刪除失敗、或刪了但這一步的資料庫操作失敗，紀錄都留著（仍是已認領），之後再試。
///
/// evict_commit 只收 claimed_at IS NULL 的暫存包，所以第 1 步提交之後不管後面怎麼失敗——遠端刪了但回應逾時、
/// 刪除要求晚一點才生效、第 3 步寫不進去——那個包都不可能再被提交拿去用，不會發生「檔案沒了、文章也被刪了」。
pub(crate) async fn drop_trashed(ctx: &Ctx, d: &Arc<WebDav>, rel: &str, only_due: bool) -> Result<bool> {
    // 1. 認領並提交
    {
        let mut tx = ctx.pool.begin().await?;
        let mine: Option<String> = sqlx::query_scalar(
            "SELECT remote FROM ops.offsite_trash WHERE remote = $1 AND (NOT $2 OR next_try <= now()) FOR UPDATE SKIP LOCKED",
        )
        .bind(rel)
        .bind(only_due)
        .fetch_optional(&mut *tx)
        .await?;
        if mine.is_none() {
            // 提交正拿著、已經處理掉、或還沒到期
            return Ok(false);
        }
        sqlx::query("UPDATE ops.offsite_trash SET claimed_at = coalesce(claimed_at, now()) WHERE remote = $1").bind(rel).execute(&mut *tx).await?;
        tx.commit().await?;
    }
    // 2. 刪檔（本來就不存在也算成功，所以重試沒有問題）
    let (d2, rel2) = (d.clone(), rel.to_string());
    match tokio::task::spawn_blocking(move || d2.delete(&rel2)).await? {
        // 3. 銷紀錄
        Ok(()) => {
            sqlx::query("DELETE FROM ops.offsite_trash WHERE remote = $1").bind(rel).execute(&ctx.pool).await?;
            Ok(true)
        }
        Err(e) => {
            let msg: String = format!("{e:#}").chars().take(300).collect();
            warn!(rel, error = %msg, "刪除冷儲存舊檔失敗，稍後重試");
            // 10 分鐘起、每次加倍、最長一天
            sqlx::query(
                "UPDATE ops.offsite_trash SET attempts = attempts + 1, last_error = $2,
                        next_try = now() + least(interval '10 minutes' * power(2, least(attempts, 10)), interval '1 day')
                  WHERE remote = $1",
            )
            .bind(rel)
            .bind(&msg)
            .execute(&ctx.pool)
            .await?;
            Ok(false)
        }
    }
}

/// 重試先前沒刪掉的舊檔、清掉上傳後沒提交的暫存包。回傳刪掉幾個
pub async fn sweep_trash(ctx: &Ctx, d: &Arc<WebDav>) -> Result<usize> {
    let due: Vec<String> = sqlx::query_scalar("SELECT remote FROM ops.offsite_trash WHERE next_try <= now() ORDER BY next_try LIMIT 50")
        .fetch_all(&ctx.pool)
        .await?;
    let mut n = 0;
    let mut failed = None;
    for rel in due {
        // 上面只是挑出候選；真正動手前 drop_trashed 會鎖住那一筆再確認一次。
        // 其中一個失敗不擋其他的（它已經認領，下一輪會再試）
        match drop_trashed(ctx, d, &rel, true).await {
            Ok(true) => n += 1,
            Ok(false) => {}
            Err(e) => {
                warn!(rel, "清理冷儲存舊檔時資料庫操作失敗，稍後重試：{e:#}");
                failed = Some(e);
            }
        }
    }
    match failed {
        Some(e) => Err(e),
        None => Ok(n),
    }
}

// ---------- 讀不到的圖 ----------

/// 打包時讀不到的圖：隔一段時間再試（10 分鐘起、每次加倍、最長 6 小時），不用等重新啟動
#[derive(Default)]
pub struct Retry {
    map: HashMap<String, (u32, chrono::DateTime<chrono::Utc>)>,
}

impl Retry {
    fn wait(fails: u32) -> chrono::Duration {
        chrono::Duration::minutes((10i64 << fails.saturating_sub(1).min(6)).min(360))
    }
    pub fn failed(&mut self, key: &str, now: chrono::DateTime<chrono::Utc>) {
        let e = self.map.entry(key.to_string()).or_insert((0, now));
        e.0 = e.0.saturating_add(1);
        e.1 = now + Self::wait(e.0);
    }
    pub fn succeeded(&mut self, key: &str) {
        self.map.remove(key);
    }
    /// 現在還不到重試時間的
    pub fn waiting(&self, now: chrono::DateTime<chrono::Utc>) -> Vec<String> {
        self.map.iter().filter(|(_, (_, until))| *until > now).map(|(k, _)| k.clone()).collect()
    }
    /// 到期很久都沒再失敗的（圖片已刪除、或已經備份好了）：忘掉
    pub fn prune(&mut self, now: chrono::DateTime<chrono::Utc>) {
        self.map.retain(|_, (_, until)| *until > now - chrono::Duration::days(2));
    }
}

/// 一輪打包的結果
#[derive(Debug, Default, PartialEq)]
pub struct Packed {
    /// 這一輪打包上傳了幾張
    pub images: u64,
    /// 還有可以馬上再打一包的量
    pub more: bool,
    /// 還沒備份、目前讀不到而在等重試的張數
    pub unreadable: i64,
}

fn pack_name() -> String {
    let now = chrono::Utc::now();
    let salt = hex::encode(&Sha256::digest(format!("{}{}", now.timestamp_nanos_opt().unwrap_or(0), std::process::id()))[..6]);
    format!("images/packs/{}/{}-{salt}.pack", now.format("%Y/%m"), now.format("%Y%m%d-%H%M%S"))
}

/// 讀一張圖的內容（本機或 R2）
async fn read_image(ctx: &Ctx, storage: &str, key: &str, r2c: &mut Option<Arc<crate::S3Store>>) -> Result<Vec<u8>> {
    match storage {
        "local" => Ok(tokio::fs::read(ctx.images_dir.join(safe_rel(key)?)).await?),
        "r2" => {
            if r2c.is_none() {
                *r2c = Some(r2(ctx).await?);
            }
            let (s, k) = (r2c.clone().expect("剛建立"), key.to_string());
            tokio::task::spawn_blocking(move || s.get(&k)).await?
        }
        other => bail!("不認得的儲存位置 {other}"),
    }
}

/// 打一包上傳。不到打包條件時 images = 0。now 由呼叫端傳入（重試時間用，測試可以指定）。
pub async fn pack_images(ctx: &Ctx, d: &Arc<WebDav>, retry: &mut Retry, now: chrono::DateTime<chrono::Utc>) -> Result<Packed> {
    retry.prune(now);
    let skip_list = retry.waiting(now);
    // 可以打包的量（等重試的不算）與等重試中、還沒備份的張數分開算：後者要顯示在狀態上，不能當成已經備份好了
    let r = sqlx::query(
        r"SELECT coalesce(sum(i.bytes) FILTER (WHERE NOT (i.storage_key = ANY($1))), 0)::bigint AS bytes,
                 min(i.created_at) FILTER (WHERE NOT (i.storage_key = ANY($1))) AS oldest,
                 count(*) FILTER (WHERE i.storage_key = ANY($1)) AS unreadable
            FROM archive.images i
           WHERE i.storage IN ('local', 'r2')
             AND NOT EXISTS (SELECT 1 FROM ops.offsite_images o WHERE o.storage_key = i.storage_key AND o.pack_id IS NOT NULL)",
    )
    .bind(&skip_list)
    .fetch_one(&ctx.pool)
    .await?;
    let pending: i64 = r.get("bytes");
    let oldest: Option<chrono::DateTime<chrono::Utc>> = r.get("oldest");
    let mut out = Packed { images: 0, more: false, unreadable: r.get("unreadable") };
    let Some(oldest) = oldest else { return Ok(out) };
    if (pending as usize) < PACK_TARGET && now - oldest < chrono::Duration::hours(PACK_MAX_WAIT_HOURS) {
        return Ok(out);
    }

    let mut buf: Vec<u8> = Vec::with_capacity(PACK_TARGET + 4 * 1024 * 1024);
    let mut recs: Vec<(String, Rec)> = Vec::new();
    let mut r2c = None;
    let mut seen: HashSet<String> = HashSet::new();
    'outer: loop {
        let batch: Vec<(String, String)> = sqlx::query(
            // 第一次出現這張圖的文章（發文時間最早的）；找不到文章就用圖片建立時間
            r"SELECT i.storage, i.storage_key FROM archive.images i
                LEFT JOIN LATERAL (
                     SELECT a.id, a.posted_ts FROM archive.image_sources s
                       JOIN archive.article_links l ON l.url = s.url
                       JOIN archive.articles a ON a.id = l.article_id
                      WHERE s.image_sha256 = i.sha256
                      ORDER BY a.posted_ts NULLS LAST, a.id LIMIT 1) f ON true
               WHERE i.storage IN ('local', 'r2')
                 AND NOT EXISTS (SELECT 1 FROM ops.offsite_images o WHERE o.storage_key = i.storage_key AND o.pack_id IS NOT NULL)
                 AND NOT (i.storage_key = ANY($1))
               ORDER BY coalesce(f.posted_ts, i.created_at), f.id NULLS LAST, i.created_at, i.storage_key LIMIT 200",
        )
        .bind(skip_list.iter().chain(seen.iter()).cloned().collect::<Vec<_>>())
        .fetch_all(&ctx.pool)
        .await?
        .into_iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
        if batch.is_empty() {
            break;
        }
        for (storage, key) in batch {
            seen.insert(key.clone());
            let bytes = match read_image(ctx, &storage, &key, &mut r2c).await {
                Ok(b) => b,
                Err(e) => {
                    // 讀不到的圖（來源暫時離線、剛好被刪掉、檔案遺失）先跳過，不卡住整個佇列；過一段時間自動再試
                    warn!(key, error = %e, "讀不到圖片，這一輪先略過");
                    retry.failed(&key, now);
                    out.unreadable += 1;
                    continue;
                }
            };
            retry.succeeded(&key);
            let remote = remote_name(&ctx.name_key, &key);
            let sealed = seal_image(&ctx.cipher, &remote, &key, &bytes)?;
            recs.push((key, append_record(&mut buf, &remote, &sealed)?));
            if buf.len() >= PACK_TARGET {
                break 'outer;
            }
        }
    }
    if recs.is_empty() {
        return Ok(out);
    }
    let rel = pack_name();
    let size = buf.len() as i64;
    // 整包回讀比對，再解開第一筆確認伺服器的 Range 正常
    let first = (recs[0].1.offset, recs[0].1.len as u64, recs[0].1.remote.clone());
    put_verified(d, &rel, buf).await?;
    {
        let (d2, rel2) = (d.clone(), rel.clone());
        let got = tokio::task::spawn_blocking(move || d2.get_range(&rel2, first.0, first.1)).await??;
        open_image(&ctx.cipher, &first.2, &got).context("上傳後回讀驗證失敗")?;
    }
    // 這一包裡有哪些原本是逐張上傳的（打包成功後刪掉單檔）
    let keys: Vec<String> = recs.iter().map(|(k, _)| k.clone()).collect();
    let legacy: Vec<String> = sqlx::query_scalar("SELECT remote FROM ops.offsite_images WHERE storage_key = ANY($1) AND pack_id IS NULL")
        .bind(&keys)
        .fetch_all(&ctx.pool)
        .await?;
    let mut tx = ctx.pool.begin().await?;
    let pack_id: i64 = sqlx::query_scalar("INSERT INTO ops.image_packs (remote, bytes, records) VALUES ($1, $2, $3) RETURNING id")
        .bind(&rel)
        .bind(size)
        .bind(recs.len() as i32)
        .fetch_one(&mut *tx)
        .await?;
    for (key, r) in &recs {
        sqlx::query(
            "INSERT INTO ops.offsite_images (storage_key, remote, bytes, pack_id, pack_offset, pack_len) VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (storage_key) DO UPDATE SET pack_id = EXCLUDED.pack_id, pack_offset = EXCLUDED.pack_offset,
                                                     pack_len = EXCLUDED.pack_len, gone_at = NULL
               WHERE ops.offsite_images.pack_id IS NULL",
        )
        .bind(key)
        .bind(&r.remote)
        .bind(r.len as i32)
        .bind(pack_id)
        .bind(r.offset as i64)
        .bind(r.len as i32)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    info!(pack = rel, images = recs.len(), mb = size >> 20, legacy = legacy.len(), "已上傳一包備份圖片");
    if !legacy.is_empty() {
        remove_legacy_files(ctx, d, legacy).await?;
    }
    out.images = recs.len() as u64;
    out.more = (pending as usize) > PACK_TARGET;
    Ok(out)
}

/// 早期的包直接放在 images/packs/ 底下：搬到 images/packs/<年>/<月>/。回傳搬了幾包。
pub async fn relocate_flat_packs(ctx: &Ctx, d: &Arc<WebDav>) -> Result<usize> {
    let flat: Vec<(i64, String)> = sqlx::query(r"SELECT id, remote FROM ops.image_packs WHERE remote ~ '^images/packs/[0-9]{8}-[^/]+\.pack$' ORDER BY id LIMIT 20")
        .fetch_all(&ctx.pool)
        .await?
        .into_iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let mut n = 0;
    for (id, old) in flat {
        let name = old.trim_start_matches("images/packs/").to_string();
        let new = format!("images/packs/{}/{}/{name}", &name[..4], &name[4..6]);
        let (d2, o2, n2) = (d.clone(), old.clone(), new.clone());
        tokio::task::spawn_blocking(move || d2.move_to(&o2, &n2)).await??;
        sqlx::query("UPDATE ops.image_packs SET remote = $2 WHERE id = $1").bind(id).bind(&new).execute(&ctx.pool).await?;
        info!(from = old, to = new, "已搬移舊的包");
        n += 1;
    }
    Ok(n)
}

/// 逐張上傳的單檔已經打包過了：刪掉單檔；全部轉完就把空的 images/00…ff 資料夾也刪掉
async fn remove_legacy_files(ctx: &Ctx, d: &Arc<WebDav>, remotes: Vec<String>) -> Result<()> {
    let d2 = d.clone();
    tokio::task::spawn_blocking(move || {
        for r in &remotes {
            if let Err(e) = d2.delete(&image_rel(r)) {
                warn!(remote = r, error = %e, "刪除逐張上傳的舊檔失敗（已在包裡，稍後整個資料夾刪除）");
            }
        }
    })
    .await?;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM ops.offsite_images WHERE pack_id IS NULL").fetch_one(&ctx.pool).await?;
    if left == 0 {
        let d2 = d.clone();
        tokio::task::spawn_blocking(move || {
            for i in 0..=255u8 {
                if let Err(e) = d2.delete(&format!("images/{i:02x}")) {
                    warn!(dir = i, error = %e, "刪除舊的逐張上傳資料夾失敗");
                }
            }
        })
        .await?;
        info!("舊的逐張上傳已全部轉成打包，已刪除 images/00…ff 資料夾");
    }
    Ok(())
}

/// 已從資料庫刪除的圖：舊的逐張上傳直接刪檔；打包的標上 gone_at。回傳處理幾筆。
pub async fn mark_gone(ctx: &Ctx, d: &Arc<WebDav>) -> Result<u64> {
    let gone: Vec<(String, String, bool)> = sqlx::query(
        r"SELECT o.storage_key, o.remote, o.pack_id IS NOT NULL AS packed FROM ops.offsite_images o
           WHERE o.gone_at IS NULL
             AND NOT EXISTS (SELECT 1 FROM archive.images i WHERE i.storage_key = o.storage_key) LIMIT 500",
    )
    .fetch_all(&ctx.pool)
    .await?
    .into_iter()
    .map(|r| (r.get(0), r.get(1), r.get(2)))
    .collect();
    let mut n = 0;
    for (key, remote, packed) in gone {
        if packed {
            sqlx::query("UPDATE ops.offsite_images SET gone_at = now() WHERE storage_key = $1").bind(&key).execute(&ctx.pool).await?;
        } else {
            let (d2, rel) = (d.clone(), image_rel(&remote));
            tokio::task::spawn_blocking(move || d2.delete(&rel)).await??;
            sqlx::query("DELETE FROM ops.offsite_images WHERE storage_key = $1").bind(&key).execute(&ctx.pool).await?;
        }
        n += 1;
    }
    Ok(n)
}

/// compact_one 的結果
#[derive(Debug, PartialEq)]
pub enum Compact {
    /// 沒有需要重寫的包
    Idle,
    /// 重寫了一包
    Done,
    /// 這一包沒辦法安全地重寫（原包與資料庫都沒動），已記下來、過幾小時再試
    Failed(String),
}

/// 這一筆是否已過寬限期。選包和逐筆判斷都用同一個截止時間；剛好等於截止時間的還不算過期。
pub(crate) fn expired(gone_at: Option<chrono::DateTime<chrono::Utc>>, cutoff: chrono::DateTime<chrono::Utc>) -> bool {
    gone_at.is_some_and(|g| g < cutoff)
}

/// 重寫一包：拿掉刪除超過寬限期的圖。一次最多處理一包。
pub async fn compact_one(ctx: &Ctx, d: &Arc<WebDav>) -> Result<Compact> {
    let cutoff: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT now() - make_interval(days => $1::int)").bind(GONE_GRACE_DAYS as i32).fetch_one(&ctx.pool).await?;
    let Some(r) = sqlx::query(
        r"SELECT p.id, p.remote, p.bytes, p.records FROM ops.image_packs p
           WHERE EXISTS (SELECT 1 FROM ops.offsite_images o WHERE o.pack_id = p.id AND o.gone_at < $1)
             AND (p.compact_failed_at IS NULL OR p.compact_failed_at < now() - make_interval(hours => $2::int))
           ORDER BY p.id LIMIT 1",
    )
    .bind(cutoff)
    .bind(COMPACT_RETRY_HOURS)
    .fetch_optional(&ctx.pool)
    .await?
    else {
        return Ok(Compact::Idle);
    };
    let (old_id, old_rel, bytes, records): (i64, String, i64, i32) = (r.get(0), r.get(1), r.get(2), r.get(3));
    match compact_pack(ctx, d, old_id, &old_rel, (bytes as u64, records as usize), cutoff).await {
        Ok((kept, removed)) => {
            info!(old = old_rel, kept, removed, "已重寫一包備份圖片");
            Ok(Compact::Done)
        }
        Err(e) => {
            let msg: String = format!("{old_rel}：{e:#}").chars().take(300).collect();
            warn!(error = %msg, "重寫備份圖片包失敗（原包與紀錄都沒動），稍後再試");
            sqlx::query("UPDATE ops.image_packs SET compact_failed_at = now(), compact_error = $2 WHERE id = $1")
                .bind(old_id)
                .bind(&msg)
                .execute(&ctx.pool)
                .await?;
            Ok(Compact::Failed(msg))
        }
    }
}

/// 重寫 old_id 這一包。回傳（留下幾筆, 拿掉幾筆）。任何檢查不過就回錯誤，資料庫與原包都不動。
async fn compact_pack(ctx: &Ctx, d: &Arc<WebDav>, old_id: i64, old_rel: &str, expect: (u64, usize), cutoff: chrono::DateTime<chrono::Utc>) -> Result<(usize, usize)> {
    // remote → (storage_key, 是否已過寬限期)。沒過期的（包含剛標記的）都要留
    let rows: HashMap<String, (String, bool)> = sqlx::query("SELECT remote, storage_key, gone_at FROM ops.offsite_images WHERE pack_id = $1")
        .bind(old_id)
        .fetch_all(&ctx.pool)
        .await?
        .into_iter()
        .map(|r| (r.get::<String, _>(0), (r.get::<String, _>(1), expired(r.get(2), cutoff))))
        .collect();
    let old = {
        let (d2, rel) = (d.clone(), old_rel.to_string());
        tokio::task::spawn_blocking(move || d2.get(&rel)).await??
    };
    // 資料庫裡沒有的紀錄（早就清掉的）不留
    let built = rebuild_pack(&old, Some(expect), |remote| rows.get(remote).is_some_and(|(_, gone)| !gone))?;
    drop(old);
    let have: HashSet<&str> = built.kept.iter().map(|r| r.remote.as_str()).collect();
    let missing = rows.iter().filter(|(remote, (_, gone))| !gone && !have.contains(remote.as_str())).count();
    anyhow::ensure!(missing == 0, "包裡找不到 {missing} 張應該保留的圖");
    let kept: Vec<(String, Rec)> = built.kept.into_iter().map(|r| (rows[&r.remote].0.clone(), r)).collect();
    let removed = rows.len() - kept.len();

    let new_rel = (!kept.is_empty()).then(pack_name);
    if let Some(rel) = &new_rel {
        put_verified(d, rel, built.buf.clone()).await?;
    }
    // 提交本身失敗時不知道資料庫到底換過去了沒有，這時新包不能刪
    let mut committing = false;
    let res = async {
        let mut tx = ctx.pool.begin().await?;
        if let Some(rel) = &new_rel {
            let new_id: i64 = sqlx::query_scalar("INSERT INTO ops.image_packs (remote, bytes, records) VALUES ($1, $2, $3) RETURNING id")
                .bind(rel)
                .bind(built.buf.len() as i64)
                .bind(kept.len() as i32)
                .fetch_one(&mut *tx)
                .await?;
            for (key, r) in &kept {
                // 只換位置；gone_at 不動（還沒滿寬限期的標記要留著，下次到期再拿掉）
                sqlx::query("UPDATE ops.offsite_images SET pack_id = $2, pack_offset = $3, pack_len = $4 WHERE storage_key = $1 AND pack_id = $5")
                    .bind(key)
                    .bind(new_id)
                    .bind(r.offset as i64)
                    .bind(r.len as i32)
                    .bind(old_id)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        // 只刪已過寬限期的；之後舊包底下不該還有任何一筆，有的話就是哪裡不對，整個交易取消
        sqlx::query("DELETE FROM ops.offsite_images WHERE pack_id = $1 AND gone_at < $2").bind(old_id).bind(cutoff).execute(&mut *tx).await?;
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM ops.offsite_images WHERE pack_id = $1").bind(old_id).fetch_one(&mut *tx).await?;
        anyhow::ensure!(left == 0, "舊包還有 {left} 筆沒有搬到新包");
        sqlx::query("DELETE FROM ops.image_packs WHERE id = $1").bind(old_id).execute(&mut *tx).await?;
        trash_in_tx(&mut tx, old_rel).await?;
        committing = true;
        tx.commit().await?;
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = res {
        // 確定資料庫沒有換過去：剛上傳的新包沒人用，刪掉（刪失敗只是多一個沒人指到的檔）
        if let (Some(rel), false) = (new_rel, committing) {
            let d2 = d.clone();
            let _ = tokio::task::spawn_blocking(move || d2.delete(&rel)).await;
        }
        return Err(e);
    }
    // 資料庫已指向新的包，再刪舊檔（刪失敗會留在 ops.offsite_trash 重試：舊檔裡還有該刪的圖）
    drop_trashed(ctx, d, old_rel, false).await?;
    Ok((kept.len(), removed))
}

// ---------- 取回 ----------

/// 從冷儲存（打包或逐張）或 R2 取回一張圖的內容
async fn fetch_cold(ctx: &Ctx, storage: &str, key: &str) -> Result<Vec<u8>> {
    if storage == "r2" {
        let mut r2c = None;
        return read_image(ctx, "r2", key, &mut r2c).await;
    }
    let r = sqlx::query(
        r"SELECT o.remote, p.remote AS pack, o.pack_offset, o.pack_len FROM ops.offsite_images o
            LEFT JOIN ops.image_packs p ON p.id = o.pack_id
           WHERE o.storage_key = $1",
    )
    .bind(key)
    .fetch_optional(&ctx.pool)
    .await?
    .context("冷儲存沒有這張圖")?;
    let remote: String = r.get("remote");
    let d = offsite(ctx).await?;
    let sealed = match r.get::<Option<String>, _>("pack") {
        Some(pack) => {
            let (off, len): (i64, i32) = (r.get("pack_offset"), r.get("pack_len"));
            tokio::task::spawn_blocking(move || d.get_range(&pack, off as u64, len as u64)).await??
        }
        None => {
            let rel = image_rel(&remote);
            tokio::task::spawn_blocking(move || d.get(&rel)).await??
        }
    };
    let (k, bytes) = open_image(&ctx.cipher, &remote, &sealed)?;
    anyhow::ensure!(k == key, "取回的圖對不上（{k}）");
    Ok(bytes)
}

/// 處理一批取回要求。回傳處理幾張。
pub async fn restore_batch(ctx: &Ctx) -> Result<usize> {
    let todo: Vec<(String, Option<String>)> = sqlx::query(
        r"SELECT r.storage_key, i.storage FROM ops.image_restores r
            LEFT JOIN archive.images i ON i.storage_key = r.storage_key
           WHERE r.done_at IS NULL AND r.error IS NULL ORDER BY r.requested_at LIMIT 5",
    )
    .fetch_all(&ctx.pool)
    .await?
    .into_iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect();
    for (key, storage) in &todo {
        let res = async {
            let storage = storage.as_deref().context("圖片已刪除")?;
            if storage == "local" {
                // 排隊之後圖片搬回本機了：member-api 會直接讀本機（讀不到時由它回報錯誤，不會再排進來），這裡沒有東西要取
                return Ok(());
            }
            let bytes = fetch_cold(ctx, storage, key).await?;
            let out = ctx.cache_dir.join(safe_rel(key)?);
            tokio::fs::create_dir_all(out.parent().context("路徑錯誤")?).await?;
            let tmp = out.with_extension("tmp");
            tokio::fs::write(&tmp, &bytes).await?;
            tokio::fs::rename(&tmp, &out).await?;
            anyhow::Ok(())
        }
        .await;
        match res {
            Ok(()) => {
                sqlx::query("UPDATE ops.image_restores SET done_at = now() WHERE storage_key = $1").bind(key).execute(&ctx.pool).await?;
            }
            Err(e) => {
                let msg: String = format!("{e:#}").chars().take(300).collect();
                warn!(key, error = %msg, "取回備份圖片失敗");
                sqlx::query("UPDATE ops.image_restores SET error = $2, failed_at = now() WHERE storage_key = $1")
                    .bind(key)
                    .bind(&msg)
                    .execute(&ctx.pool)
                    .await?;
            }
        }
    }
    Ok(todo.len())
}

/// 清掉閒置太久的快取。回傳清掉幾張。
pub async fn clean_cache(ctx: &Ctx) -> Result<u64> {
    let old: Vec<String> = sqlx::query_scalar(
        "SELECT storage_key FROM ops.image_restores WHERE last_access < now() - make_interval(days => $1::int) LIMIT 1000",
    )
    .bind(CACHE_IDLE_DAYS as i32)
    .fetch_all(&ctx.pool)
    .await?;
    let mut n = 0;
    for key in old {
        if let Ok(rel) = safe_rel(&key) {
            match tokio::fs::remove_file(ctx.cache_dir.join(rel)).await {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    warn!(key, error = %e, "刪除快取失敗");
                    continue;
                }
                _ => {}
            }
        }
        sqlx::query("DELETE FROM ops.image_restores WHERE storage_key = $1").bind(&key).execute(&ctx.pool).await?;
        n += 1;
    }
    Ok(n)
}

/// 還原用：解開一整包，依原本的儲存鍵寫到 dst。回傳（成功, 失敗）
pub fn decrypt_pack_file(cipher: &pintt_common::crypto::Cipher, buf: &[u8], dst: &Path) -> Result<(u64, u64)> {
    let (mut ok, mut bad) = (0, 0);
    for rec in parse_pack(buf)? {
        let sealed = &buf[rec.offset as usize..rec.offset as usize + rec.len as usize];
        let res = open_image(cipher, &rec.remote, sealed).and_then(|(key, bytes)| {
            let out = dst.join(safe_rel(&key)?);
            std::fs::create_dir_all(out.parent().expect("有上層"))?;
            std::fs::write(&out, bytes)?;
            Ok(())
        });
        match res {
            Ok(()) => ok += 1,
            Err(e) => {
                eprintln!("{}：{e:#}", rec.remote);
                bad += 1;
            }
        }
    }
    Ok((ok, bad))
}

#[cfg(test)]
#[path = "packs_safety_tests.rs"]
mod safety;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_roundtrip() {
        let mut buf = Vec::new();
        let a = append_record(&mut buf, "aa11", b"first").unwrap();
        let b = append_record(&mut buf, "bb22", b"second-record").unwrap();
        let recs = parse_pack(&buf).unwrap();
        assert_eq!(recs.len(), 2);
        assert_eq!((recs[0].offset, recs[0].len), (a.offset, a.len));
        assert_eq!(&buf[b.offset as usize..b.offset as usize + b.len as usize], b"second-record");
        assert_eq!(recs[1].remote, "bb22");
        assert!(parse_pack(&buf[..buf.len() - 1]).is_err(), "截斷要能發現");
    }
}
