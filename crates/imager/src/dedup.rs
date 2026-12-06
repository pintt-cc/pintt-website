//! 近似重複圖片合併。
//!
//! 內容完全相同的檔案本來就以 SHA-256 共用。這裡處理「畫面相同、位元組不同」：
//! 同一張圖從不同圖床、重新上傳、重新編碼而來。三關都過才合併：
//!   1. dHash 相差 ≤ N 位元（資料庫篩候選）
//!   2. 32×32 縮圖平均差 ≤ 門檻、長寬比相同
//!   3. 全圖逐區塊比對：任一 8×8 區塊的平均差 ≤ 門檻（擋下同模板、只換幾個字的圖）
//! 只在同一類（一般版／高畫質版）之間合併，動圖不合併；留下像素較多的那張。

use crate::process::{self, Kind};
use crate::{db, Ctx};
use anyhow::Result;
use tracing::{debug, info, warn};

pub struct Img {
    pub sha: Vec<u8>,
    pub mime: String,
    pub width: i32,
    pub height: i32,
    pub bytes: i32,
    pub storage: String,
    pub key: String,
    pub hq: bool,
    pub dhash: Option<i64>,
    pub thumb: Option<Vec<u8>>,
    pub animated: Option<bool>,
}

/// 讀檔並計算指紋，寫回資料庫。回傳更新後的資料。
async fn ensure_fp(ctx: &Ctx, mut img: Img) -> Result<Option<Img>> {
    if img.dhash.is_some() {
        return Ok(Some(img));
    }
    let Some(store) = ctx.stores.by_name(&img.storage) else { return Ok(None) };
    let Some(kind) = Kind::from_mime(&img.mime) else { return Ok(None) };
    let key = img.key.clone();
    let fp = tokio::task::spawn_blocking(move || -> Result<process::Fingerprint> {
        process::fingerprint(&store.get(&key)?, kind)
    })
    .await?;
    let fp = match fp {
        Ok(fp) => fp,
        Err(e) => {
            // 解不開就標成動圖（不參與合併），避免一直重算
            warn!(key = %img.key, error = %e, "無法計算指紋");
            db::save_fp(&ctx.pool, &img.sha, 0, &[], true).await?;
            return Ok(None);
        }
    };
    db::save_fp(&ctx.pool, &img.sha, fp.dhash as i64, &fp.thumb, fp.animated).await?;
    img.dhash = Some(fp.dhash as i64);
    img.thumb = Some(fp.thumb);
    img.animated = Some(fp.animated);
    Ok(Some(img))
}

/// 檢查一張圖有沒有近似重複；有就合併。回傳省下的位元組數。
pub async fn check(ctx: &Ctx, sha: &[u8]) -> Result<i64> {
    let s = ctx.live.get();
    let Some(img) = db::image_for_dedup(&ctx.pool, sha).await? else { return Ok(0) };
    let Some(img) = ensure_fp(ctx, img).await? else { return Ok(0) };
    if !s.bool("imager.dedup.enabled") || img.animated == Some(true) || ctx.stores.by_name(&img.storage).is_none() {
        return Ok(0);
    }
    let max_ham = s.int("imager.dedup.max_hamming") as i32;
    let max_thumb = s.int("imager.dedup.max_thumb_diff") as f64 / 10.0;
    let max_block = s.int("imager.dedup.max_block_diff") as f64;
    let (Some(dhash), Some(thumb)) = (img.dhash, img.thumb.as_deref()) else { return Ok(0) };

    let mut cands: Vec<(f64, i32, Img)> = db::dedup_candidates(&ctx.pool, &img, dhash, max_ham)
        .await?
        .into_iter()
        .filter_map(|(ham, c)| {
            let d = process::thumb_diff(thumb, c.thumb.as_deref()?);
            (d <= max_thumb).then_some((d, ham, c))
        })
        .collect();
    cands.sort_by(|a, b| a.0.total_cmp(&b.0));

    for (tdiff, ham, other) in cands {
        let (Some(sa), Some(sb)) = (ctx.stores.by_name(&img.storage), ctx.stores.by_name(&other.storage)) else { continue };
        let (Some(ka), Some(kb)) = (Kind::from_mime(&img.mime), Kind::from_mime(&other.mime)) else { continue };
        let (a_key, b_key) = (img.key.clone(), other.key.clone());
        let block = tokio::task::spawn_blocking(move || -> Result<f64> {
            process::block_diff(&sa.get(&a_key)?, ka, &sb.get(&b_key)?, kb)
        })
        .await?;
        let block = match block {
            Ok(b) => b,
            Err(e) => {
                debug!(error = %e, "區塊比對失敗，略過");
                continue;
            }
        };
        if block > max_block {
            debug!(block, tdiff, ham, "畫面相近但局部不同，不合併");
            continue;
        }
        // 留下像素較多的；一樣多就留下原本就在的（另一張）
        let (keep, lose) = if i64::from(img.width) * i64::from(img.height) > i64::from(other.width) * i64::from(other.height) {
            (&img, &other)
        } else {
            (&other, &img)
        };
        let merge = db::Merge { from: &lose.sha, into: &keep.sha, hamming: ham, thumb_diff: tdiff, block_diff: block };
        let moved = db::merge_images(&ctx.pool, &merge, lose.bytes).await?;
        if let Some(moved) = moved {
            let k = lose.key.clone();
            let trashed = match ctx.stores.by_name(&lose.storage) {
                Some(st) => crate::store::run(st, move |s| s.trash(&k)).await,
                None => Err(anyhow::anyhow!("找不到儲存後端 {}", lose.storage)),
            };
            if let Err(e) = trashed {
                warn!(key = %lose.key, error = %e, "被合併的檔案移到回收區失敗");
            }
            info!(from = %hex::encode(&lose.sha[..6]), into = %hex::encode(&keep.sha[..6]), moved, freed = lose.bytes, block, tdiff, ham, "合併近似重複圖片");
            return Ok(i64::from(lose.bytes));
        }
        return Ok(0);
    }
    Ok(0)
}

/// 空檔時：替還沒有指紋的舊圖補算並檢查。回傳 true 代表都處理完了。
pub async fn backfill_batch(ctx: &Ctx) -> Result<bool> {
    let shas = db::images_without_fp(&ctx.pool, 20).await?;
    if shas.is_empty() {
        return Ok(true);
    }
    let mut freed = 0;
    for sha in shas {
        freed += check(ctx, &sha).await?;
    }
    if freed > 0 {
        info!(freed_kb = freed / 1024, "近似重複補掃一批");
    }
    Ok(false)
}
