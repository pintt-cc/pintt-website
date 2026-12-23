//! 公開首頁卡片的縮圖（0054）。
//!
//! 每 5 分鐘一輪：
//! 1. 清掉不再需要的縮圖：依發文時間超過 `imager.thumb.keep_days` 天，或不再是公開文章卡片上的圖（文章下架、被遮蔽）
//! 2. 替還沒有縮圖的卡片圖片做一張（`archive.thumb_candidates`；原圖已只在冷儲存的略過）
//!
//! 3. 重算梗圖牆（archive.refresh_memes，0101），替牆上的圖做縮圖。原圖只在冷儲存的排進取回佇列，
//!    備份服務取回後從快取（IMAGE_CACHE_DIR，唯讀）讀。上過牆的圖有自己的梗圖頁，縮圖一直留著
//!
//! 縮圖從已備份的圖做，不另外連圖床。檔案放在 `THUMB_DIR`（thumbs volume），檔名是原圖的雜湊；
//! public-api 唯讀掛載、只給 `pub.image_thumbs` 查得到的。設成 0 天就不做，已做的也刪掉。

use crate::{process, store, Ctx};
use anyhow::{Context, Result};
use sqlx::Row;
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing::{info, warn};

const EVERY: Duration = Duration::from_secs(300);
/// 一輪最多做幾張（一張大約幾十毫秒到半秒的 CPU）
const BATCH: i64 = 200;

/// `<前2碼>/<雜湊>.webp`
pub fn rel_path(sha: &[u8]) -> String {
    let h = hex::encode(sha);
    format!("{}/{h}.webp", &h[0..2])
}

fn write_atomic(root: &Path, rel: &str, bytes: &[u8]) -> Result<()> {
    let path = root.join(rel);
    let dir = path.parent().context("縮圖路徑沒有上層目錄")?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{}.tmp", std::process::id()));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    // public-api 用別的使用者唯讀掛載，要讀得到
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644))?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

pub async fn run(ctx: &Ctx) {
    let root = PathBuf::from(std::env::var("THUMB_DIR").unwrap_or_else(|_| "/data/thumbs".into()));
    if let Err(e) = fs::create_dir_all(&root) {
        warn!(error = %e, dir = %root.display(), "縮圖目錄無法使用，不做卡片縮圖");
        std::future::pending::<()>().await;
    }
    // 先等主程式跑起來
    tokio::time::sleep(Duration::from_secs(20)).await;
    // 讀不到或做不出來的原圖：這次執行期間不再試（重啟後再試一次）
    let mut failed: HashSet<Vec<u8>> = HashSet::new();
    loop {
        if let Err(e) = round(ctx, &root, &mut failed).await {
            warn!(error = %e, "卡片縮圖失敗，稍後再試");
        }
        tokio::time::sleep(EVERY).await;
    }
}

async fn round(ctx: &Ctx, root: &Path, failed: &mut HashSet<Vec<u8>>) -> Result<()> {
    // 梗圖牆失敗不影響卡片縮圖
    if let Err(e) = memes(ctx, root, failed).await {
        warn!(error = %e, "梗圖牆整理失敗，稍後再試");
    }
    let days = ctx.live.get().int("imager.thumb.keep_days");
    // 1. 清掉不再需要的
    let gone: Vec<Vec<u8>> = sqlx::query_scalar(
        r"WITH candidates AS MATERIALIZED (
                SELECT sha256 FROM archive.thumb_candidates_since(
                    CASE WHEN $1::int > 0 THEN now() - make_interval(days => $1::int) END)
             )
             DELETE FROM archive.image_thumbs t
              WHERE NOT EXISTS (SELECT 1 FROM archive.memes m WHERE m.sha256 = t.sha256)
                AND (t.created_at < now() - make_interval(days => $1::int)
                     OR NOT EXISTS (SELECT 1 FROM candidates c WHERE c.sha256 = t.sha256))
              RETURNING t.sha256",
    )
    .bind(days)
    .fetch_all(&ctx.pool)
    .await?;
    for sha in &gone {
        let p = root.join(rel_path(sha));
        if let Err(e) = fs::remove_file(&p) {
            if e.kind() != std::io::ErrorKind::NotFound {
                warn!(path = %p.display(), error = %e, "刪除縮圖檔失敗");
            }
        }
    }
    if !gone.is_empty() {
        info!(n = gone.len(), days, "刪除過期或不再需要的卡片縮圖");
    }
    if days <= 0 {
        return Ok(());
    }

    // 2. 做新的
    let rows = sqlx::query(
        r"SELECT c.sha256, c.mime, c.storage, c.storage_key
             FROM archive.thumb_candidates_since(now() - make_interval(days => $1::int)) c
           WHERE c.storage <> 'offsite'
             AND NOT EXISTS (SELECT 1 FROM archive.image_thumbs t WHERE t.sha256 = c.sha256)
             AND NOT (c.sha256 = ANY($3))
           ORDER BY c.posted_ts DESC LIMIT $2",
    )
    .bind(days)
    .bind(BATCH)
    .bind(failed.iter().cloned().collect::<Vec<_>>())
    .fetch_all(&ctx.pool)
    .await?;
    let (mut made, mut bytes_in, mut bytes_out) = (0u32, 0u64, 0u64);
    for r in rows {
        let sha: Vec<u8> = r.get("sha256");
        let mime: String = r.get("mime");
        let storage: String = r.get("storage");
        let key: Option<String> = r.get("storage_key");
        let (Some(kind), Some(st), Some(key)) = (process::Kind::from_mime(&mime), ctx.stores.by_name(&storage), key) else {
            continue;
        };
        let k = key.clone();
        let data = match store::run(st, move |s| s.get(&k)).await {
            Ok(d) => d,
            Err(e) => {
                warn!(key = %key, error = %e, "讀不到原圖，略過縮圖");
                failed.insert(sha);
                continue;
            }
        };
        let n_in = data.len() as u64;
        let Some(n_out) = make(ctx, root, &sha, &key, kind, data, failed).await? else { continue };
        made += 1;
        bytes_in += n_in;
        bytes_out += n_out;
    }
    if made > 0 {
        info!(made, kb_in = bytes_in >> 10, kb_out = bytes_out >> 10, "做好卡片縮圖");
    }
    Ok(())
}

/// 做一張縮圖並記錄。做不出來回 None，這次執行期間不再試
async fn make(ctx: &Ctx, root: &Path, sha: &[u8], key: &str, kind: process::Kind, data: Vec<u8>, failed: &mut HashSet<Vec<u8>>) -> Result<Option<u64>> {
    let out = match tokio::task::spawn_blocking(move || process::thumb(&data, kind)).await? {
        Ok(o) => o,
        Err(e) => {
            warn!(key = %key, error = %e, "做縮圖失敗，略過");
            failed.insert(sha.to_vec());
            return Ok(None);
        }
    };
    let rel = rel_path(sha);
    let (root2, bytes) = (root.to_path_buf(), out.bytes);
    let n_out = bytes.len() as u64;
    tokio::task::spawn_blocking(move || write_atomic(&root2, &rel, &bytes)).await??;
    sqlx::query("INSERT INTO archive.image_thumbs (sha256, width, height, bytes) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING")
        .bind(sha)
        .bind(out.width as i32)
        .bind(out.height as i32)
        .bind(n_out as i32)
        .execute(&ctx.pool)
        .await?;
    Ok(Some(n_out))
}

/// 動圖抽格拼成一張，放在縮圖旁邊（<雜湊>.f.webp），給 pintt-seo 讀字幕
async fn frames(ctx: &Ctx, root: &Path, sha: &[u8], key: &str, kind: process::Kind, data: Vec<u8>, failed: &mut HashSet<Vec<u8>>) -> Result<()> {
    let n = match tokio::task::spawn_blocking(move || process::sheet(&data, kind)).await? {
        Ok(Some((out, n))) => {
            let (root, rel) = (root.to_path_buf(), rel_path(sha).replace(".webp", ".f.webp"));
            tokio::task::spawn_blocking(move || write_atomic(&root, &rel, &out.bytes)).await??;
            n
        }
        Ok(None) => { failed.insert(sha.to_vec()); return Ok(()) }
        Err(e) => {
            warn!(key = %key, error = %e, "動圖抽格失敗，略過");
            failed.insert(sha.to_vec());
            return Ok(());
        }
    };
    sqlx::query("INSERT INTO archive.meme_frames (sha256, frames) VALUES ($1, $2) ON CONFLICT DO NOTHING").bind(sha).bind(n as i32).execute(&ctx.pool).await?;
    Ok(())
}

/// 牆上留多久內的文章（和公開站「一個月內」一致）
const MEME_DAYS: i32 = 31;
/// 一輪最多排幾張從冷儲存取回（備份服務一次處理 5 張，不要塞滿會員在用的佇列）
const MEME_RESTORES: usize = 10;

async fn memes(ctx: &Ctx, root: &Path, failed: &mut HashSet<Vec<u8>>) -> Result<()> {
    let s = ctx.live.get();
    if !s.bool("memes.enabled") {
        return Ok(());
    }
    let exclude: Vec<String> = s.text("memes.exclude_boards").split([',', '\n']).map(|b| b.trim().to_ascii_lowercase()).filter(|b| !b.is_empty()).collect();
    let (shas, sets) = lookalikes(ctx, &exclude).await?;
    let n: i32 = sqlx::query_scalar("SELECT archive.refresh_memes(now() - make_interval(days => $1), $2, $3, $4, $5, $6)")
        .bind(MEME_DAYS)
        .bind(&exclude)
        .bind(s.int("memes.min_articles") as i32)
        .bind(s.int("memes.min_users") as i32)
        .bind(&shas)
        .bind(&sets)
        .fetch_one(&ctx.pool)
        .await?;
    let rows = sqlx::query(
        r"SELECT im.sha256, im.mime, im.storage, im.storage_key, r.storage_key IS NOT NULL AS queued,
                 r.done_at IS NOT NULL AS restored, t.sha256 IS NOT NULL AS has_thumb
            FROM archive.memes m JOIN archive.images im ON im.sha256 = m.sha256
            LEFT JOIN ops.image_restores r ON r.storage_key = im.storage_key
            LEFT JOIN archive.image_thumbs t ON t.sha256 = m.sha256
           WHERE (t.sha256 IS NULL OR (im.fp_animated AND im.mime IN ('image/gif', 'image/webp')
                                       AND NOT EXISTS (SELECT 1 FROM archive.meme_frames f WHERE f.sha256 = m.sha256)))
             AND NOT (m.sha256 = ANY($1))
           ORDER BY t.sha256 IS NOT NULL, m.added_at DESC, m.sha256 LIMIT 1000",
    )
    .bind(failed.iter().cloned().collect::<Vec<_>>())
    .fetch_all(&ctx.pool)
    .await?;
    let cache = PathBuf::from(std::env::var("IMAGE_CACHE_DIR").unwrap_or_else(|_| "/data/image-cache".into()));
    // 排隊中的也算進上限：備份服務停擺時不會一直往佇列加
    let mut waiting = rows.iter().filter(|r| r.get::<bool, _>("queued") && !r.get::<bool, _>("restored")).count();
    let (mut made, mut asked) = (0u32, 0u32);
    for r in rows {
        let (sha, mime, storage, key): (Vec<u8>, String, String, String) = (r.get("sha256"), r.get("mime"), r.get("storage"), r.get("storage_key"));
        let Some(kind) = process::Kind::from_mime(&mime) else { continue };
        let data = if let Some(st) = ctx.stores.by_name(&storage) {
            let k = key.clone();
            store::run(st, move |s| s.get(&k)).await
        } else if r.get("restored") {
            let p = store::safe_join(&cache, &key)?;
            tokio::fs::read(&p).await.map_err(Into::into)
        } else {
            if !r.get::<bool, _>("queued") && waiting < MEME_RESTORES {
                sqlx::query("INSERT INTO ops.image_restores (storage_key) VALUES ($1) ON CONFLICT (storage_key) DO NOTHING").bind(&key).execute(&ctx.pool).await?;
                waiting += 1;
                asked += 1;
            }
            continue;
        };
        match data {
            Ok(d) => {
                if r.get("has_thumb") {
                    frames(ctx, root, &sha, &key, kind, d, failed).await?;
                } else if make(ctx, root, &sha, &key, kind, d, failed).await?.is_some() {
                    made += 1;
                }
            }
            Err(e) => {
                warn!(key = %key, error = %e, "讀不到梗圖原圖，略過縮圖");
                failed.insert(sha);
            }
        }
    }
    if made > 0 || asked > 0 {
        info!(memes = n, made, asked, "梗圖牆縮圖");
    }
    Ok(())
}

/// 畫面幾乎一樣（不同圖床、重新壓縮、不同大小）：感知雜湊差 2 位元以內、32×32 縮圖平均差 6 以內、長寬比差 5% 以內。
/// 同一個底圖換了字幕的差得比這多；差一點的交給 AI 看（pintt-seo 的 memes.rs）
const LOOK_BITS: u32 = 2;
const LOOK_DIFF: f64 = 6.0;

fn root_of(p: &mut [usize], mut i: usize) -> usize {
    while p[i] != i {
        p[i] = p[p[i]];
        i = p[i];
    }
    i
}

/// 把畫面幾乎一樣的圖分成堆；只回傳有同伴的（圖, 第幾堆）
async fn lookalikes(ctx: &Ctx, exclude: &[String]) -> Result<(Vec<Vec<u8>>, Vec<i32>)> {
    let all: Vec<(Vec<u8>, i64, i32, i32)> = sqlx::query_as("SELECT sha256, dhash, width, height FROM archive.meme_candidates(now() - make_interval(days => $1), $2) ORDER BY sha256")
        .bind(MEME_DAYS)
        .bind(exclude)
        .fetch_all(&ctx.pool)
        .await?;
    // 約 1.7 萬張、1.4 億次比較，不到一秒
    let (all, pairs) = tokio::task::spawn_blocking(move || {
        let mut pairs = Vec::new();
        for (i, a) in all.iter().enumerate() {
            let ra = f64::from(a.2) / f64::from(a.3.max(1));
            for (j, b) in all.iter().enumerate().skip(i + 1) {
                if (a.1 ^ b.1).count_ones() <= LOOK_BITS && (ra * f64::from(b.3) / f64::from(b.2.max(1)) - 1.0).abs() <= 0.05 {
                    pairs.push((i, j));
                }
            }
        }
        (all, pairs)
    })
    .await?;
    let need: Vec<Vec<u8>> = pairs.iter().flat_map(|&(i, j)| [i, j]).collect::<HashSet<_>>().into_iter().map(|i| all[i].0.clone()).collect();
    let fp: std::collections::HashMap<Vec<u8>, Vec<u8>> = sqlx::query_as::<_, (Vec<u8>, Vec<u8>)>("SELECT sha256, fp_thumb FROM archive.images WHERE sha256 = ANY($1) AND fp_thumb IS NOT NULL")
        .bind(&need)
        .fetch_all(&ctx.pool)
        .await?
        .into_iter()
        .collect();
    let mut parent: Vec<usize> = (0..all.len()).collect();
    let mut used = HashSet::new();
    for (i, j) in pairs {
        let (Some(a), Some(b)) = (fp.get(&all[i].0), fp.get(&all[j].0)) else { continue };
        if process::thumb_diff(a, b) <= LOOK_DIFF {
            let (x, y) = (root_of(&mut parent, i), root_of(&mut parent, j));
            parent[x.max(y)] = x.min(y);
            used.extend([i, j]);
        }
    }
    let mut used: Vec<usize> = used.into_iter().collect();
    used.sort_unstable();
    Ok(used.into_iter().map(|i| (all[i].0.clone(), root_of(&mut parent, i) as i32)).unzip())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unions() {
        let mut p: Vec<usize> = (0..5).collect();
        p[3] = 1;
        p[1] = 0;
        assert_eq!((root_of(&mut p, 3), root_of(&mut p, 4)), (0, 4));
    }

    #[test]
    fn paths() {
        let sha = [0xabu8; 32];
        let rel = rel_path(&sha);
        assert!(rel.starts_with("ab/abab") && rel.ends_with(".webp") && rel.len() == 3 + 64 + 5);
        let dir = std::env::temp_dir().join(format!("pintt-thumb-test-{}", std::process::id()));
        write_atomic(&dir, &rel, b"x").unwrap();
        assert_eq!(fs::read(dir.join(&rel)).unwrap(), b"x");
        fs::remove_dir_all(&dir).unwrap();
    }
}
