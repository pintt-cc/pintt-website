//! 抓圖服務的資料庫操作（角色 pintt_imager）。

use crate::process::{Output, Profile};
use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgPool, Row};
use std::collections::HashSet;

/// 重試間隔（第 n 次失敗後）；用完就標記為 failed
const BACKOFF_MIN: [i64; 4] = [10, 60, 360, 1440];

pub async fn connect(host: &str, name: &str, user: &str, password_file: &str) -> Result<PgPool> {
    let pw = std::fs::read_to_string(password_file).with_context(|| format!("無法讀取 {password_file}"))?;
    let opts = PgConnectOptions::new()
        .host(host)
        .database(name)
        .username(user)
        .password(pw.trim())
        .application_name("pintt-imager");
    Ok(PgPoolOptions::new().max_connections(2).connect_with(opts).await?)
}

pub async fn allowed_hosts(pool: &PgPool) -> Result<HashSet<String>> {
    let rows = sqlx::query("SELECT host FROM archive.image_hosts WHERE enabled").fetch_all(pool).await?;
    Ok(rows.into_iter().map(|r| r.get::<String, _>("host")).collect())
}

/// 網站設定 imager.skip_boards → 小寫看板名稱清單
pub fn skip_boards(raw: &str) -> Vec<String> {
    raw.split([',', ' ', '\n', '\t', '，', '、'])
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

/// 排入抓取。回傳（一般版新增數, 爆文高畫質版新增數, 下次掃描起點）。
/// 起點往前重疊 10 分鐘，避免漏掉較晚提交的交易；重複的由 ON CONFLICT 忽略。
/// skip：不備份圖片的看板（小寫）。
pub async fn enqueue(pool: &PgPool, since: DateTime<Utc>, skip: &[String]) -> Result<(u64, u64, DateTime<Utc>)> {
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()").fetch_one(pool).await?;
    let std = sqlx::query(
        r"INSERT INTO archive.image_sources (url, host)
          SELECT DISTINCT l.url, h.host
            FROM archive.article_links l
            JOIN archive.articles a ON a.id = l.article_id
            JOIN archive.boards b ON b.id = a.board_id
            JOIN archive.image_hosts h
              ON h.enabled
             AND h.host = lower(substring(l.url FROM '^https?://([^/:?#@\\]+)(?::\d+)?(?:[/?#]|$)'))
           WHERE l.first_seen_at >= $1
             AND a.backfill_at IS NULL
             AND NOT (lower(b.name) = ANY($2))
          ON CONFLICT (url, variant) DO NOTHING",
    )
    .bind(since)
    .bind(skip)
    .execute(pool)
    .await?
    .rows_affected();

    // 爆文：剛爆的文章、或爆文裡新出現的連結 → 排入高畫質版。
    // 一般版沒有被壓縮過（原檔就夠小）的，直接沿用同一張圖，不必重抓。
    let hq = sqlx::query(
        r"INSERT INTO archive.image_sources (url, host, variant, status, image_sha256, fetched_at)
          SELECT DISTINCT ON (s.url) s.url, s.host, 'hq',
                 CASE WHEN s.status = 'stored' AND NOT i.compressed THEN 'stored' ELSE 'pending' END::archive.image_status,
                 CASE WHEN s.status = 'stored' AND NOT i.compressed THEN s.image_sha256 END,
                 CASE WHEN s.status = 'stored' AND NOT i.compressed THEN now() END
            FROM archive.articles a
            JOIN archive.boards b ON b.id = a.board_id
            JOIN archive.article_links l ON l.article_id = a.id
            JOIN archive.image_sources s ON s.url = l.url AND s.variant = 'std'
            LEFT JOIN archive.images i ON i.sha256 = s.image_sha256
           WHERE a.hot_at IS NOT NULL AND a.backfill_at IS NULL
             AND (a.hot_at >= $1 OR l.first_seen_at >= $1)
             AND s.status IN ('stored', 'pending', 'failed')
             AND NOT (lower(b.name) = ANY($2))
          ON CONFLICT (url, variant) DO NOTHING",
    )
    .bind(since)
    .bind(skip)
    .execute(pool)
    .await?
    .rows_affected();
    Ok((std, hq, now - Duration::minutes(10)))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Variant {
    Std,
    Hq,
}

pub struct Job {
    pub url: String,
    pub host: String,
    pub variant: Variant,
    pub attempts: i16,
}

impl Job {
    fn variant_str(&self) -> &'static str {
        match self.variant {
            Variant::Std => "std",
            Variant::Hq => "hq",
        }
    }
}

/// 領取到期的工作，租約 15 分鐘（程式中途掛掉時會自動重來）。高畫質版優先。
pub async fn claim(pool: &PgPool, limit: i64) -> Result<Vec<Job>> {
    let rows = sqlx::query(
        r"UPDATE archive.image_sources s
             SET next_attempt_at = now() + interval '15 minutes'
            FROM (SELECT url, variant FROM archive.image_sources
                   WHERE status = 'pending' AND next_attempt_at <= now()
                   ORDER BY variant DESC, next_attempt_at
                   LIMIT $1
                   FOR UPDATE SKIP LOCKED) due
           WHERE s.url = due.url AND s.variant = due.variant
       RETURNING s.url, s.host, s.variant::text AS variant, s.attempts",
    )
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| Job {
            url: r.get("url"),
            host: r.get("host"),
            variant: if r.get::<String, _>("variant") == "hq" { Variant::Hq } else { Variant::Std },
            attempts: r.get("attempts"),
        })
        .collect())
}

pub struct NewImage<'a> {
    pub sha: &'a [u8; 32],
    pub out: &'a Output,
    pub original_bytes: usize,
    pub storage: &'a str,
    pub key: &'a str,
    pub profile: &'a Profile,
}

async fn insert_image(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, img: &NewImage<'_>) -> Result<()> {
    sqlx::query(
        r"INSERT INTO archive.images
              (sha256, mime, width, height, bytes, original_bytes, compressed, storage, storage_key, profile)
          VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
          ON CONFLICT (sha256) DO NOTHING",
    )
    .bind(&img.sha[..])
    .bind(img.out.kind.mime())
    .bind(img.out.width as i32)
    .bind(img.out.height as i32)
    .bind(img.out.bytes.len() as i32)
    .bind(img.original_bytes as i32)
    .bind(img.out.compressed)
    .bind(img.storage)
    .bind(img.key)
    .bind(img.profile.name)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn stored(pool: &PgPool, job: &Job, img: &NewImage<'_>) -> Result<()> {
    let mut tx = pool.begin().await?;
    insert_image(&mut tx, img).await?;
    sqlx::query(
        r"UPDATE archive.image_sources
             SET status = 'stored', image_sha256 = $3, fetched_at = now(), last_error = NULL
           WHERE url = $1 AND variant = $2::archive.image_variant",
    )
    .bind(&job.url)
    .bind(job.variant_str())
    .bind(&img.sha[..])
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// 終結狀態（gone／not_image／video／too_large／unsupported／failed）
/// 分享頁（ibb.co）裡讀到的真正圖片網址；網站用它直接顯示原圖
pub async fn set_direct_url(pool: &PgPool, job: &Job, direct: &str) -> Result<()> {
    sqlx::query("UPDATE archive.image_sources SET direct_url = $3 WHERE url = $1 AND variant = $2::archive.image_variant")
        .bind(&job.url)
        .bind(job.variant_str())
        .bind(direct)
        .execute(pool)
        .await?;
    Ok(())
}

/// 只對真正開始處理的工作計次。前一張圖造成中斷時，同批後面的工作不會被算成失敗。
pub async fn begin_attempt(pool: &PgPool, job: &mut Job) -> Result<bool> {
    if i32::from(job.attempts) > BACKOFF_MIN.len() as i32 {
        finish(pool, job, "failed", Some("處理多次中斷，已達重試上限")).await?;
        return Ok(false);
    }
    let n: Option<i16> = sqlx::query_scalar(
        "UPDATE archive.image_sources SET attempts = attempts + 1, next_attempt_at = now() + interval '15 minutes'
         WHERE url = $1 AND variant = $2::archive.image_variant AND status = 'pending' AND attempts = $3 RETURNING attempts")
        .bind(&job.url).bind(job.variant_str()).bind(job.attempts).fetch_optional(pool).await?;
    if let Some(n) = n { job.attempts = n; }
    Ok(n.is_some())
}

pub async fn finish(pool: &PgPool, job: &Job, status: &str, note: Option<&str>) -> Result<()> {
    sqlx::query(
        r"UPDATE archive.image_sources
             SET status = $3::archive.image_status, fetched_at = now(), last_error = $4
           WHERE url = $1 AND variant = $2::archive.image_variant",
    )
    .bind(&job.url)
    .bind(job.variant_str())
    .bind(status)
    .bind(note.map(|s| s.chars().take(500).collect::<String>()))
    .execute(pool)
    .await?;
    Ok(())
}

/// 暫時失敗：依次數延後重試，超過上限就標記為 failed。
pub async fn retry(pool: &PgPool, job: &Job, err: &str) -> Result<()> {
    let idx = (job.attempts.max(1) - 1) as usize;
    let Some(&mins) = BACKOFF_MIN.get(idx) else {
        return finish(pool, job, "failed", Some(err)).await;
    };
    let jitter = fastrand::i64(0..=mins / 5);
    sqlx::query(
        r"UPDATE archive.image_sources
             SET next_attempt_at = now() + make_interval(mins => $3), last_error = $4
           WHERE url = $1 AND variant = $2::archive.image_variant",
    )
    .bind(&job.url)
    .bind(job.variant_str())
    .bind((mins + jitter) as i32)
    .bind(err.chars().take(500).collect::<String>())
    .execute(pool)
    .await?;
    Ok(())
}

// ---------- 舊規格圖片重新壓縮 ----------

pub struct OldImage {
    pub sha: Vec<u8>,
    pub mime: String,
    pub storage: String,
    pub key: String,
}

/// 舊規格、當時保留原檔（沒轉 WebP）、且沒有被爆文高畫質版引用的一般版圖。
/// 已經轉過 WebP 的不再重壓（避免二次失真）。
/// 只拿目前讀得到的儲存（stores）裡的：只剩冷儲存、或在還沒設定好的物件儲存裡的圖現在處理不了，
/// 拿出來只會整批空轉、擋住後面的工作。
pub async fn old_images(pool: &PgPool, current: &str, stores: &[String], limit: i64) -> Result<Vec<OldImage>> {
    let rows = sqlx::query(
        r"SELECT i.sha256, i.mime, i.storage, i.storage_key
            FROM archive.images i
           WHERE i.profile LIKE 'std%' AND i.profile <> $1 AND i.profile NOT LIKE '%missing' AND NOT i.compressed
             AND i.storage = ANY($3)
             AND NOT EXISTS (SELECT 1 FROM archive.image_sources s
                              WHERE s.image_sha256 = i.sha256 AND s.variant = 'hq')
           LIMIT $2",
    )
    .bind(current)
    .bind(limit)
    .bind(stores)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| OldImage { sha: r.get("sha256"), mime: r.get("mime"), storage: r.get("storage"), key: r.get("storage_key") })
        .collect())
}

pub async fn image_exists(pool: &PgPool, sha: &[u8]) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM archive.images WHERE sha256 = $1)")
        .bind(sha)
        .fetch_one(pool)
        .await?)
}

/// 標記舊圖已用新規格處理過（或無法處理）
pub async fn mark_profile(pool: &PgPool, sha: &[u8], profile: &str) -> Result<()> {
    sqlx::query("UPDATE archive.images SET profile = $2 WHERE sha256 = $1")
        .bind(sha)
        .bind(profile)
        .execute(pool)
        .await?;
    Ok(())
}

/// 換成新壓的圖：一般版的引用改指新圖，舊圖紀錄若已無人引用就刪掉。
/// 回傳 true 代表舊檔可以從儲存刪除。
pub async fn replace_image(pool: &PgPool, old_sha: &[u8], img: &NewImage<'_>) -> Result<bool> {
    let mut tx = pool.begin().await?;
    insert_image(&mut tx, img).await?;
    sqlx::query(
        r"UPDATE archive.image_sources SET image_sha256 = $2
           WHERE image_sha256 = $1 AND variant = 'std'",
    )
    .bind(old_sha)
    .bind(&img.sha[..])
    .execute(&mut *tx)
    .await?;
    let deleted = sqlx::query(
        r"DELETE FROM archive.images i
           WHERE i.sha256 = $1
             AND NOT EXISTS (SELECT 1 FROM archive.image_sources s WHERE s.image_sha256 = i.sha256)",
    )
    .bind(old_sha)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(deleted == 1)
}

// ---------- 近似重複合併 ----------

fn row_to_img(r: &sqlx::postgres::PgRow) -> crate::dedup::Img {
    crate::dedup::Img {
        sha: r.get("sha256"),
        mime: r.get("mime"),
        width: r.get("width"),
        height: r.get("height"),
        bytes: r.get("bytes"),
        storage: r.get("storage"),
        key: r.get("storage_key"),
        hq: r.get("hq"),
        dhash: r.get("fp_dhash"),
        thumb: r.get("fp_thumb"),
        animated: r.get("fp_animated"),
    }
}

pub async fn image_for_dedup(pool: &PgPool, sha: &[u8]) -> Result<Option<crate::dedup::Img>> {
    let r = sqlx::query(
        r"SELECT sha256, mime, width, height, bytes, storage, storage_key, profile LIKE 'hq%' AS hq,
                 fp_dhash, fp_thumb, fp_animated
            FROM archive.images WHERE sha256 = $1",
    )
    .bind(sha)
    .fetch_optional(pool)
    .await?;
    Ok(r.as_ref().map(row_to_img))
}

pub async fn save_fp(pool: &PgPool, sha: &[u8], dhash: i64, thumb: &[u8], animated: bool) -> Result<()> {
    sqlx::query("UPDATE archive.images SET fp_dhash = $2, fp_thumb = $3, fp_animated = $4 WHERE sha256 = $1")
        .bind(sha)
        .bind(dhash)
        .bind(thumb)
        .bind(animated)
        .execute(pool)
        .await?;
    Ok(())
}

/// 同類、非動圖、長寬比相同（0.5% 內）、dHash 相差不超過 max_ham 的候選
pub async fn dedup_candidates(
    pool: &PgPool,
    img: &crate::dedup::Img,
    dhash: i64,
    max_ham: i32,
) -> Result<Vec<(i32, crate::dedup::Img)>> {
    let rows = sqlx::query(
        r"SELECT sha256, mime, width, height, bytes, storage, storage_key, profile LIKE 'hq%' AS hq,
                 fp_dhash, fp_thumb, fp_animated,
                 bit_count((fp_dhash # $2)::bit(64))::int AS ham
            FROM archive.images
           WHERE sha256 <> $1 AND fp_dhash IS NOT NULL AND NOT fp_animated
             AND (profile LIKE 'hq%') = $3
             AND bit_count((fp_dhash # $2)::bit(64)) <= $4
             AND abs(width::float8 / height - $5) <= $5 * 0.005
           LIMIT 20",
    )
    .bind(&img.sha)
    .bind(dhash)
    .bind(img.hq)
    .bind(max_ham)
    .bind(f64::from(img.width) / f64::from(img.height.max(1)))
    .fetch_all(pool)
    .await?;
    Ok(rows.iter().map(|r| (r.get::<i32, _>("ham"), row_to_img(r))).collect())
}

pub struct Merge<'a> {
    pub from: &'a [u8],
    pub into: &'a [u8],
    pub hamming: i32,
    pub thumb_diff: f64,
    pub block_diff: f64,
}

/// 把引用 from 的來源全部改指 into，記錄後刪掉 from。回傳搬了幾個引用；from 已不存在則 None。
pub async fn merge_images(pool: &PgPool, m: &Merge<'_>, from_bytes: i32) -> Result<Option<i64>> {
    let mut tx = pool.begin().await?;
    let moved = sqlx::query("UPDATE archive.image_sources SET image_sha256 = $2 WHERE image_sha256 = $1")
        .bind(m.from)
        .bind(m.into)
        .execute(&mut *tx)
        .await?
        .rows_affected() as i64;
    // 梗圖頁的分組與使用紀錄跟著搬
    sqlx::query("SELECT archive.move_meme($1, $2)").bind(m.from).bind(m.into).execute(&mut *tx).await?;
    let deleted = sqlx::query("DELETE FROM archive.images WHERE sha256 = $1")
        .bind(m.from)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if deleted == 0 {
        tx.rollback().await?;
        return Ok(None);
    }
    sqlx::query(
        r"INSERT INTO archive.image_merges (from_sha256, into_sha256, sources_moved, bytes_freed, hamming, thumb_diff, block_diff)
          VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(m.from)
    .bind(m.into)
    .bind(moved as i32)
    .bind(from_bytes)
    .bind(m.hamming as i16)
    .bind(m.thumb_diff as f32)
    .bind(m.block_diff as f32)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(moved))
}

pub async fn images_without_fp(pool: &PgPool, limit: i64) -> Result<Vec<Vec<u8>>> {
    Ok(sqlx::query_scalar("SELECT sha256 FROM archive.images WHERE fp_dhash IS NULL ORDER BY created_at LIMIT $1")
        .bind(limit)
        .fetch_all(pool)
        .await?)
}

// ---------- 物件儲存 ----------

/// 物件儲存的金鑰（加密）。資料庫用 Row-Level Security 限制 imager 只讀得到 r2.* 這幾列。
pub async fn r2_secrets(pool: &PgPool) -> Result<std::collections::HashMap<String, Vec<u8>>> {
    Ok(sqlx::query("SELECT key, value_enc FROM config.secrets WHERE key LIKE 'r2.%'")
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|r| (r.get("key"), r.get("value_enc")))
        .collect())
}

pub async fn images_in_storage(pool: &PgPool, storage: &str, limit: i64) -> Result<Vec<(Vec<u8>, String)>> {
    // 來源暫時讀不到、還沒到重試時間的先不拿（不然同一批一直排在最前面，後面的永遠輪不到）
    Ok(sqlx::query(
        r"SELECT i.sha256, i.storage_key FROM archive.images i
           WHERE i.storage = $1 AND i.profile NOT LIKE '%missing'
             AND NOT EXISTS (SELECT 1 FROM ops.image_move_fails f WHERE f.sha256 = i.sha256 AND f.next_try > now())
           ORDER BY i.created_at LIMIT $2",
    )
        .bind(storage)
        .bind(limit)
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|r| (r.get("sha256"), r.get("storage_key")))
        .collect())
}

/// 可以只留冷儲存的圖：已打包上傳到冷儲存（沒有被標成刪除）、建立超過 days 天、目前在 stores 其中之一
pub async fn evictable(pool: &PgPool, days: i64, stores: &[String], limit: i64) -> Result<Vec<(Vec<u8>, String, String)>> {
    Ok(sqlx::query(
        r"SELECT i.sha256, i.storage, i.storage_key FROM archive.images i
            JOIN ops.offsite_images o ON o.storage_key = i.storage_key AND o.pack_id IS NOT NULL AND o.gone_at IS NULL
           WHERE i.storage = ANY($2) AND i.created_at < now() - make_interval(days => $1::int)
           LIMIT $3",
    )
    .bind(days as i32)
    .bind(stores)
    .bind(limit)
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|r| (r.get("sha256"), r.get("storage"), r.get("storage_key")))
    .collect())
}

/// 只有目前還在 from 時才改（避免和搬移同時進行時互相蓋掉）
pub async fn set_storage_from(pool: &PgPool, sha: &[u8], from: &str, to: &str) -> Result<bool> {
    Ok(sqlx::query("UPDATE archive.images SET storage = $3 WHERE sha256 = $1 AND storage = $2")
        .bind(sha)
        .bind(from)
        .bind(to)
        .execute(pool)
        .await?
        .rows_affected()
        == 1)
}

pub async fn set_storage(pool: &PgPool, sha: &[u8], storage: &str) -> Result<bool> {
    Ok(sqlx::query("UPDATE archive.images SET storage = $2 WHERE sha256 = $1")
        .bind(sha)
        .bind(storage)
        .execute(pool)
        .await?
        .rows_affected()
        == 1)
}

/// 搬移時來源讀不到的三種情況
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MoveMiss {
    /// 逾時、連線失敗等暫時錯誤
    Transient,
    /// 確定沒有這個檔，而且有證據顯示來源儲存本身正常
    NotFound,
    /// 找不到檔，但來源儲存本身可能有問題（例如沒掛上）：不算數
    Unverified,
}

/// 搬移時來源讀不到：記下來，wait_minutes 分鐘後才再試。回傳（退避用的累計失敗次數, 連續確定不存在的次數）。
/// 兩個計數分開：fails 是任何「算數」的失敗都加（決定等多久）；not_found 只在 NotFound 時加一，
/// 中間只要有一次逾時或來源儲存異常就歸零——要連續看到才能當成真的不見了。
pub async fn move_failed(pool: &PgPool, sha: &[u8], error: &str, wait_minutes: i64, miss: MoveMiss) -> Result<(i32, i32)> {
    let msg: String = error.chars().take(300).collect();
    let (count, nf): (i32, i32) = match miss {
        MoveMiss::Transient => (1, 0),
        MoveMiss::NotFound => (1, 1),
        MoveMiss::Unverified => (0, 0),
    };
    let r = sqlx::query(
        r"INSERT INTO ops.image_move_fails AS f (sha256, fails, not_found, last_error, next_try)
          VALUES ($1, $4, $5, $2, now() + make_interval(mins => $3::int))
          ON CONFLICT (sha256) DO UPDATE SET fails = f.fails + $4, not_found = CASE WHEN $5 = 1 THEN f.not_found + 1 ELSE 0 END,
                                             last_error = EXCLUDED.last_error, failed_at = now(), next_try = EXCLUDED.next_try
          RETURNING fails, not_found",
    )
    .bind(sha)
    .bind(&msg)
    .bind(wait_minutes as i32)
    .bind(count)
    .bind(nf)
    .fetch_one(pool)
    .await?;
    Ok((r.get(0), r.get(1)))
}

/// 目前累計失敗幾次（沒有紀錄 = 0）
pub async fn move_fails(pool: &PgPool, sha: &[u8]) -> Result<i32> {
    Ok(sqlx::query_scalar("SELECT fails FROM ops.image_move_fails WHERE sha256 = $1").bind(sha).fetch_optional(pool).await?.unwrap_or(0))
}

/// 搬好了、或確定遺失了：銷掉失敗紀錄
pub async fn move_settled(pool: &PgPool, sha: &[u8]) -> Result<()> {
    sqlx::query("DELETE FROM ops.image_move_fails WHERE sha256 = $1").bind(sha).execute(pool).await?;
    Ok(())
}

/// 還在 storage、來源暫時讀不到而在等重試的張數
pub async fn move_waiting(pool: &PgPool, storage: &str) -> Result<i64> {
    Ok(sqlx::query_scalar(
        r"SELECT count(*) FROM archive.images i JOIN ops.image_move_fails f ON f.sha256 = i.sha256
           WHERE i.storage = $1 AND i.profile NOT LIKE '%missing'",
    )
    .bind(storage)
    .fetch_one(pool)
    .await?)
}

/// 確認來源儲存正常用：storage 裡最新的幾張圖（排除這一批）
pub async fn probe_keys(pool: &PgPool, storage: &str, except: &[Vec<u8>], limit: i64) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        r"SELECT storage_key FROM archive.images
           WHERE storage = $1 AND profile NOT LIKE '%missing' AND NOT (sha256 = ANY($2))
           ORDER BY created_at DESC LIMIT $3",
    )
    .bind(storage)
    .bind(except)
    .bind(limit)
    .fetch_all(pool)
    .await?)
}

/// 檔案不見了：在規格名稱後加上 _missing（保留一般版／高畫質版的區別），之後不再處理
pub async fn mark_missing(pool: &PgPool, sha: &[u8]) -> Result<()> {
    sqlx::query("UPDATE archive.images SET profile = profile || '_missing' WHERE sha256 = $1 AND profile NOT LIKE '%missing'")
        .bind(sha)
        .execute(pool)
        .await?;
    Ok(())
}

pub struct R2Status {
    pub checked_at: Option<chrono::DateTime<chrono::Utc>>,
    pub requested_at: Option<chrono::DateTime<chrono::Utc>>,
}

pub async fn r2_status(pool: &PgPool) -> Result<R2Status> {
    let r = sqlx::query("SELECT checked_at, requested_at FROM ops.status WHERE component = 'r2'").fetch_optional(pool).await?;
    Ok(match r {
        Some(r) => R2Status { checked_at: r.get("checked_at"), requested_at: r.get("requested_at") },
        None => R2Status { checked_at: None, requested_at: None },
    })
}

pub async fn set_r2_status(pool: &PgPool, ok: Option<bool>, detail: serde_json::Value) -> Result<()> {
    sqlx::query("UPDATE ops.status SET ok = $1, detail = $2, checked_at = now() WHERE component = 'r2'")
        .bind(ok)
        .bind(sqlx::types::Json(detail))
        .execute(pool)
        .await?;
    Ok(())
}

/// 清除不備份看板的圖片：只出現在這些看板的圖片網址 → 刪掉來源紀錄（含還沒抓的），
/// 不再被任何來源引用的圖 → 刪掉圖片紀錄。另外清掉超過 1 天沒有任何來源引用的孤兒圖
/// （例如清除當下正好在抓的圖）。回傳要從儲存刪除的（storage, storage_key）與刪除的來源數。
pub async fn purge_skipped(pool: &PgPool, skip: &[String]) -> Result<(Vec<(String, String)>, u64)> {
    let mut tx = pool.begin().await?;
    let mut sources = 0u64;
    let mut shas: Vec<Vec<u8>> = Vec::new();
    if !skip.is_empty() {
        let rows = sqlx::query(
            r"WITH cand AS (
                SELECT DISTINCT l.url
                  FROM archive.article_links l
                  JOIN archive.articles a ON a.id = l.article_id
                  JOIN archive.boards b ON b.id = a.board_id
                 WHERE lower(b.name) = ANY($1)
              ), only_skipped AS (
                SELECT c.url FROM cand c
                 WHERE NOT EXISTS (
                   SELECT 1 FROM archive.article_links l
                     JOIN archive.articles a ON a.id = l.article_id
                     JOIN archive.boards b ON b.id = a.board_id
                    WHERE l.url = c.url AND NOT (lower(b.name) = ANY($1)))
              )
              DELETE FROM archive.image_sources s USING only_skipped o
               WHERE s.url = o.url
              RETURNING s.image_sha256",
        )
        .bind(skip)
        .fetch_all(&mut *tx)
        .await?;
        sources = rows.len() as u64;
        shas = rows.iter().filter_map(|r| r.get::<Option<Vec<u8>>, _>("image_sha256")).collect();
    }
    let gone = sqlx::query(
        r"DELETE FROM archive.images i
           WHERE (i.sha256 = ANY($1) OR i.created_at BETWEEN now() - interval '3 days' AND now() - interval '1 day')
             AND NOT EXISTS (SELECT 1 FROM archive.image_sources s WHERE s.image_sha256 = i.sha256)
          RETURNING storage, storage_key",
    )
    .bind(&shas)
    .fetch_all(&mut *tx)
    .await?
    .iter()
    .map(|r| (r.get::<String, _>("storage"), r.get::<String, _>("storage_key")))
    .collect();
    tx.commit().await?;
    Ok((gone, sources))
}

#[cfg(test)]
mod skip_tests {
    #[test]
    fn parse_skip_boards() {
        assert_eq!(super::skip_boards("japanavgirls, sex, H-GAME"), vec!["japanavgirls", "sex", "h-game"]);
        assert_eq!(super::skip_boards(" a，b、c\nd  "), vec!["a", "b", "c", "d"]);
        assert!(super::skip_boards("").is_empty());
    }
}

/// 圖床限流（429）時延後：這個來源圖床所有待抓的圖都延到 minutes 分鐘後，
/// 觸發的這張不算一次重試（領取時已加 1，這裡減回去）。
pub async fn defer_host(pool: &PgPool, job: &Job, minutes: i64) -> Result<u64> {
    Ok(sqlx::query(
        r"UPDATE archive.image_sources
             SET next_attempt_at = greatest(next_attempt_at, now() + make_interval(mins => $2::int)),
                 attempts = CASE WHEN url = $3 AND variant = $4::archive.image_variant THEN greatest(attempts - 1, 0) ELSE attempts END
           WHERE host = $1 AND status = 'pending'",
    )
    .bind(&job.host)
    .bind(minutes as i32)
    .bind(&job.url)
    .bind(job.variant_str())
    .execute(pool)
    .await?
    .rows_affected())
}

/// 讓這些圖床延後中的待抓圖片立刻可以再試（代抓設定改變、換了抓取路徑時用）。不改重試次數。
pub async fn release_hosts(pool: &PgPool, hosts: &[String]) -> Result<u64> {
    if hosts.is_empty() {
        return Ok(0);
    }
    Ok(sqlx::query(
        "UPDATE archive.image_sources SET next_attempt_at = now()
          WHERE status = 'pending' AND next_attempt_at > now() AND host = ANY($1)",
    )
    .bind(hosts)
    .execute(pool)
    .await?
    .rows_affected())
}

#[tokio::test]
async fn interrupted_attempts_stop_before_another_download() -> Result<()> {
    let Ok(url) = std::env::var("PINTT_TEST_DB") else { return Ok(()) };
    assert!(url.contains("@127.0.0.1:") || url.contains("@localhost:"));
    let pool = PgPoolOptions::new().max_connections(1).connect(&url).await?;
    sqlx::query("SELECT 1 FROM meta.test_database").execute(&pool).await?;
    let mut j = Job { host: "example.org".into(), url: "https://example.org/interrupted.gif".into(), variant: Variant::Std, attempts: 0 };
    sqlx::query("INSERT INTO archive.image_sources (url,host) VALUES ($1,$2) ON CONFLICT (url,variant) DO UPDATE SET attempts=0,status='pending'")
        .bind(&j.url).bind(&j.host).execute(&pool).await?;
    for _ in 0..=BACKOFF_MIN.len() {
        assert!(begin_attempt(&pool, &mut j).await?);
    }
    assert!(!begin_attempt(&pool, &mut j).await?);
    let status: String = sqlx::query_scalar("DELETE FROM archive.image_sources WHERE url=$1 RETURNING status::text")
        .bind(&j.url).fetch_one(&pool).await?;
    assert_eq!(status,"failed");
    Ok(())
}
