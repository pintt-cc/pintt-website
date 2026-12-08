//! 圖片冷備份：打包上傳到 WebDAV、刪除後重寫、按需取回。
//!
//! **打包格式**（`images/packs/<年>/<月>/<時間>-<亂碼>.pack`，分年月資料夾，免得單一資料夾檔案太多）：一筆接一筆，每筆是
//! `"PTP1"` ‖ u16 檔名長度 ‖ 異地檔名（HMAC，十六進位）‖ u32 密文長度 ‖ 密文。
//! 密文和舊的逐張上傳一樣（`seal_image`：backup_key 加密，AAD 綁定異地檔名，明文裡含原本的儲存鍵），
//! 所以一筆可以單獨用 HTTP Range 取回解密，整包下載回來也能不靠資料庫全部解開（`decrypt-images`）。
//!
//! - 打包：還沒備份的圖累積到約 48 MB（或最舊的一張已等 6 小時）就打成一包上傳，再回讀第一筆確認。
//!   依圖片所屬文章的發文時間、文章排序，同一篇（和差不多時間的文章）的圖盡量在同一包，還原時要下載的包比較少。
//! - 刪除：圖片從資料庫刪除後，異地那筆標上 gone_at；超過 7 天的就重寫那一包（下載、拿掉、重新上傳）。
//!   舊的逐張上傳（pack_id 為 NULL）直接刪檔。
//! - 舊的逐張上傳（`images/<前兩碼>/<檔名>.enc`）：圖還在本機／R2 的，會和新圖一樣打包，打包成功後刪掉那個單檔；
//!   全部轉完後把空的 `images/00`…`images/ff` 資料夾刪掉。
//! - 取回：ops.image_restores 有要求時，從異地（或 R2）讀回、解密，放進快取目錄給 member-api 讀；閒置 7 天後清掉。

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
/// 刪除的圖在異地最多留幾天（之後重寫那一包把它拿掉）；與隱私權政策「已刪除資料在備份中最長約 14 天」一致
const GONE_GRACE_DAYS: i64 = 7;
/// 取回的圖在快取裡閒置幾天後刪除
const CACHE_IDLE_DAYS: i64 = 7;
const MAGIC: &[u8; 4] = b"PTP1";

/// 一筆紀錄在包裡的位置（offset 指向密文開頭）
pub struct Rec {
    pub remote: String,
    pub offset: u64,
    pub len: u32,
}

fn append_record(buf: &mut Vec<u8>, remote: &str, sealed: &[u8]) -> Result<Rec> {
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

/// 打一包上傳。回傳（打包張數, 是否還有剩）。不到打包條件時回 (0, false)。
pub async fn pack_images(ctx: &Ctx, d: &Arc<WebDav>, skip: &mut HashSet<String>) -> Result<(u64, bool)> {
    let skip_list: Vec<String> = skip.iter().cloned().collect();
    let r = sqlx::query(
        r"SELECT coalesce(sum(i.bytes), 0)::bigint AS bytes, min(i.created_at) AS oldest
            FROM archive.images i
           WHERE i.storage IN ('local', 'r2')
             AND NOT EXISTS (SELECT 1 FROM ops.offsite_images o WHERE o.storage_key = i.storage_key AND o.pack_id IS NOT NULL)
             AND NOT (i.storage_key = ANY($1))",
    )
    .bind(&skip_list)
    .fetch_one(&ctx.pool)
    .await?;
    let pending: i64 = r.get("bytes");
    let oldest: Option<chrono::DateTime<chrono::Utc>> = r.get("oldest");
    let Some(oldest) = oldest else { return Ok((0, false)) };
    if (pending as usize) < PACK_TARGET && chrono::Utc::now() - oldest < chrono::Duration::hours(PACK_MAX_WAIT_HOURS) {
        return Ok((0, false));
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
        .bind(skip.iter().chain(seen.iter()).cloned().collect::<Vec<_>>())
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
                    // 讀不到的圖（剛好被刪掉、檔案遺失）記下來跳過，不卡住整個佇列；重新啟動後會再試
                    warn!(key, error = %e, "讀不到圖片，略過打包");
                    skip.insert(key);
                    continue;
                }
            };
            let remote = remote_name(&ctx.name_key, &key);
            let sealed = seal_image(&ctx.cipher, &remote, &key, &bytes)?;
            recs.push((key, append_record(&mut buf, &remote, &sealed)?));
            if buf.len() >= PACK_TARGET {
                break 'outer;
            }
        }
    }
    if recs.is_empty() {
        return Ok((0, false));
    }
    let rel = pack_name();
    let size = buf.len() as i64;
    let first = (recs[0].1.offset, recs[0].1.len as u64, recs[0].1.remote.clone());
    {
        let (d2, rel2) = (d.clone(), rel.clone());
        tokio::task::spawn_blocking(move || d2.put(&rel2, buf)).await??;
    }
    // 回讀第一筆確認上傳成功、伺服器的 Range 正常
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
    let more = (pending as usize) > PACK_TARGET;
    Ok((recs.len() as u64, more))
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

/// 重寫一包：拿掉刪除超過寬限期的圖。一次最多處理一包。回傳是否處理了。
pub async fn compact_one(ctx: &Ctx, d: &Arc<WebDav>) -> Result<bool> {
    let Some(r) = sqlx::query(
        r"SELECT p.id, p.remote FROM ops.image_packs p
           WHERE EXISTS (SELECT 1 FROM ops.offsite_images o
                          WHERE o.pack_id = p.id AND o.gone_at < now() - make_interval(days => $1::int))
           ORDER BY p.id LIMIT 1",
    )
    .bind(GONE_GRACE_DAYS as i32)
    .fetch_optional(&ctx.pool)
    .await?
    else {
        return Ok(false);
    };
    let (old_id, old_rel): (i64, String) = (r.get(0), r.get(1));
    let rows: HashMap<String, (String, bool)> = sqlx::query("SELECT remote, storage_key, gone_at IS NOT NULL FROM ops.offsite_images WHERE pack_id = $1")
        .bind(old_id)
        .fetch_all(&ctx.pool)
        .await?
        .into_iter()
        .map(|r| (r.get::<String, _>(0), (r.get::<String, _>(1), r.get::<bool, _>(2))))
        .collect();
    let old = {
        let (d2, rel) = (d.clone(), old_rel.clone());
        tokio::task::spawn_blocking(move || d2.get(&rel)).await??
    };
    let mut buf = Vec::with_capacity(old.len());
    let mut kept: Vec<(String, Rec)> = Vec::new();
    for rec in parse_pack(&old)? {
        match rows.get(&rec.remote) {
            Some((key, false)) => {
                let sealed = &old[rec.offset as usize..rec.offset as usize + rec.len as usize];
                kept.push((key.clone(), append_record(&mut buf, &rec.remote, sealed)?));
            }
            _ => {} // 已刪除（或資料庫裡沒有）的不留
        }
    }
    let mut tx = ctx.pool.begin().await?;
    if !kept.is_empty() {
        let rel = pack_name();
        let size = buf.len() as i64;
        {
            let (d2, rel2) = (d.clone(), rel.clone());
            tokio::task::spawn_blocking(move || d2.put(&rel2, buf)).await??;
        }
        let new_id: i64 = sqlx::query_scalar("INSERT INTO ops.image_packs (remote, bytes, records) VALUES ($1, $2, $3) RETURNING id")
            .bind(&rel)
            .bind(size)
            .bind(kept.len() as i32)
            .fetch_one(&mut *tx)
            .await?;
        for (key, r) in &kept {
            sqlx::query("UPDATE ops.offsite_images SET pack_id = $2, pack_offset = $3, pack_len = $4 WHERE storage_key = $1")
                .bind(key)
                .bind(new_id)
                .bind(r.offset as i64)
                .bind(r.len as i32)
                .execute(&mut *tx)
                .await?;
        }
    }
    sqlx::query("DELETE FROM ops.offsite_images WHERE pack_id = $1").bind(old_id).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM ops.image_packs WHERE id = $1").bind(old_id).execute(&mut *tx).await?;
    tx.commit().await?;
    // 資料庫已指向新的包，再刪舊檔（刪失敗只會留下一個沒人用的檔）
    let (d2, rel) = (d.clone(), old_rel.clone());
    if let Err(e) = tokio::task::spawn_blocking(move || d2.delete(&rel)).await? {
        warn!(pack = old_rel, error = %e, "刪除重寫前的舊包失敗");
    }
    info!(old = old_rel, kept = kept.len(), removed = rows.len() - kept.len(), "已重寫一包備份圖片");
    Ok(true)
}

// ---------- 取回 ----------

/// 從異地（打包或逐張）或 R2 取回一張圖的內容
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
    .context("異地沒有這張圖")?;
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
                return Ok(()); // 本機就有，member-api 直接讀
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
                sqlx::query("UPDATE ops.image_restores SET error = $2 WHERE storage_key = $1").bind(key).bind(&msg).execute(&ctx.pool).await?;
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
