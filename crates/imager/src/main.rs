//! pintt-imager：依白名單抓取文章裡的圖片，移除中繼資料並依規格壓縮，以內容雜湊存放。
//!
//! - 一般版（std）：200KB 以上轉 WebP、長邊 2048
//! - 爆文高畫質版（hq）：文章爆了之後重新抓，原始畫質、上限 5MB
//! - 空檔時把舊規格的圖重新壓縮
//! - 公開首頁卡片的縮圖（`thumbs.rs`）

mod db;
mod dedup;
mod net;
mod preview;
mod preview_media;
mod shortlink;
mod process;
mod s3;
mod store;
mod target;
mod thumbs;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use pintt_common::settings;
use store::BlobStore;
use tokio::signal::unix::{signal, SignalKind};
use tracing::{debug, info, warn};

const ENQUEUE_EVERY: Duration = Duration::from_secs(30);
/// 代抓服務連不上時，該圖床暫停幾分鐘
const CATCH_DOWN_MINUTES: i64 = 10;

fn env(key: &str, default: Option<&str>) -> Result<String> {
    match (std::env::var(key), default) {
        (Ok(v), _) => Ok(v),
        (Err(_), Some(d)) => Ok(d.to_string()),
        (Err(_), None) => bail!("缺少環境變數 {key}"),
    }
}

pub(crate) struct Ctx {
    pool: sqlx::PgPool,
    http: reqwest::Client,
    /// 連代抓服務（pintt-catch）用
    catch_http: reqwest::Client,
    allow: net::Allowlist,
    stores: store::Stores,
    /// 解開資料庫裡加密的物件儲存金鑰（沒有設定就只用本機）
    secrets: Option<pintt_common::crypto::Cipher>,
    live: settings::Live,
    /// 回 429 的圖床 → （暫停到這個時間, 連續被擋幾次）
    cooldown: std::sync::Mutex<HashMap<String, (Instant, u32)>>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let pool = db::connect(
        &env("DB_HOST", Some("db"))?,
        &env("DB_NAME", Some("pintt"))?,
        &env("DB_USER", Some("pintt_imager"))?,
        &env("DB_PASSWORD_FILE", None)?,
    )
    .await?;
    let allow: net::Allowlist = Arc::new(RwLock::new(db::allowed_hosts(&pool).await?));
    let local: Arc<dyn BlobStore> = match env("IMAGE_STORE", Some("local"))?.as_str() {
        "local" => Arc::new(store::LocalStore { root: PathBuf::from(env("IMAGE_DIR", Some("/data/images"))?) }),
        other => bail!("不支援的 IMAGE_STORE：{other}"),
    };
    local.free_bytes().context("圖片儲存無法存取")?;
    let secrets = match std::env::var("SECRETS_KEY_FILE") {
        Ok(f) => Some(pintt_common::crypto::Cipher::from_file(&f)?),
        Err(_) => None,
    };
    let live = settings::Live::start(pool.clone()).await?;
    let ctx = Ctx { http: net::client(allow.clone(), live.clone())?, catch_http: net::catch_client()?, pool, allow, stores: store::Stores::new(local), secrets, live, cooldown: Default::default() };
    if let Err(e) = refresh_remote(&ctx).await {
        warn!(error = %e, "物件儲存設定錯誤，先只用本機");
    }
    info!(
        version = env!("CARGO_PKG_VERSION"),
        commit = option_env!("GIT_COMMIT").unwrap_or("dev"),
        hosts = ctx.allow.read().unwrap().len(),
        store = ctx.stores.primary().name(),
        "pintt-imager 啟動"
    );

    let mut term = signal(SignalKind::terminate())?;
    tokio::select! {
        r = run(&ctx) => r,
        _ = preview::run(&ctx) => Ok(()),
        _ = shortlink::run(&ctx) => Ok(()),
        _ = thumbs::run(&ctx) => Ok(()),
        _ = term.recv() => { info!("收到 SIGTERM，結束"); Ok(()) }
        _ = tokio::signal::ctrl_c() => { info!("收到 SIGINT，結束"); Ok(()) }
    }
}

async fn run(ctx: &Ctx) -> Result<()> {
    let mut since: DateTime<Utc> = DateTime::<Utc>::UNIX_EPOCH; // 啟動時掃一次全部
    let mut last_enqueue: Option<Instant> = None;
    let mut last_hit: HashMap<String, Instant> = HashMap::new();
    let mut low_disk_warned = false;
    let mut recompress_done = false;
    let mut dedup_done = false;
    let mut migrate_done = false;
    // 冷儲存：上次檢查「可以從本機／R2 刪掉」的圖是什麼時候；還有剩就不等
    let mut last_evict: Option<Instant> = None;
    let mut evict_more = false;
    let mut last_purge: Option<Instant> = None;
    let mut last_skip: Vec<String> = Vec::new();
    // 代抓設定（位址, 網域清單）；None = 剛啟動，還沒有比較基準
    let mut last_catch: Option<(String, String)> = None;

    loop {
        if last_enqueue.is_none_or(|t| t.elapsed() >= ENQUEUE_EVERY) {
            last_enqueue = Some(Instant::now());
            match refresh_remote(ctx).await {
                Ok(true) => migrate_done = false,
                Ok(false) => {}
                Err(e) => warn!(error = %e, "物件儲存設定錯誤"),
            }
            match db::allowed_hosts(&ctx.pool).await {
                Ok(h) => *ctx.allow.write().unwrap() = h,
                Err(e) => warn!(error = %e, "讀取圖床白名單失敗"),
            }
            let catch_now = {
                let s = ctx.live.get();
                let addr = s.text("imager.catch.addr").trim().to_string();
                // 位址空白＝不使用，此時網域清單視同空白
                let hosts = if addr.is_empty() { String::new() } else { s.text("imager.catch.hosts").to_string() };
                (addr, hosts)
            };
            if let Some(prev) = last_catch.as_ref().filter(|p| **p != catch_now) {
                catch_changed(ctx, &prev.1, &catch_now.1).await;
            }
            last_catch = Some(catch_now);
            let skip = db::skip_boards(ctx.live.get().text("imager.skip_boards"));
            if skip != last_skip {
                // 清單有變：馬上清一次
                last_purge = None;
                last_skip = skip.clone();
            }
            match db::enqueue(&ctx.pool, since, &skip).await {
                Ok((std, hq, next)) => {
                    since = next;
                    if std + hq > 0 {
                        info!(std, hq, "新圖片排入抓取");
                    }
                }
                Err(e) => warn!(error = %e, "排入抓取失敗"),
            }
        }

        // 每小時清一次回收區（被合併的近似重複檔案）
        if last_purge.is_none_or(|t| t.elapsed() >= Duration::from_secs(3600)) {
            last_purge = Some(Instant::now());
            // 也重新檢查是否有要搬的圖（例如搬回本機時因空間不足暫停過）
            migrate_done = false;
            // 重新壓縮：上次整批讀不到而暫停的再試一次（沒有要處理的只是一次空查詢）
            recompress_done = false;
            purge_skipped(ctx, &last_skip).await;
            let days = ctx.live.get().int("imager.dedup.trash_days") as u32;
            for st in ctx.stores.all() {
                let name = st.name();
                match store::run(st, move |s| s.purge_trash(days)).await {
                    Ok(0) => {}
                    Ok(n) => info!(files = n, store = name, "清除回收區"),
                    Err(e) => warn!(error = %e, store = name, "清除回收區失敗"),
                }
            }
        }

        // 磁碟保護：新圖寫在本機時，剩餘空間不足就暫停抓圖（爬文不受影響）
        let disk = if ctx.stores.primary().name() == ctx.stores.local.name() { ctx.stores.local.free_bytes() } else { Ok(None) };
        match disk {
            Ok(Some(free)) if free < (ctx.live.get().int("imager.min_free_gb") as u64) << 30 => {
                if !low_disk_warned {
                    warn!(free_mb = free >> 20, "儲存空間不足，暫停抓圖");
                    low_disk_warned = true;
                }
                // 空間不足時仍可做重新壓縮（會釋放空間）
                if !recompress_done {
                    recompress_done = recompress_batch(ctx).await.unwrap_or_else(|e| {
                        warn!(error = %e, "重新壓縮失敗");
                        false
                    });
                }
                tokio::time::sleep(Duration::from_secs(60)).await;
                continue;
            }
            Ok(_) => low_disk_warned = false,
            Err(e) => {
                warn!(error = %e, "無法讀取儲存空間");
                tokio::time::sleep(Duration::from_secs(60)).await;
                continue;
            }
        }

        let jobs = match db::claim(&ctx.pool, 20).await {
            Ok(j) => j,
            Err(e) => {
                warn!(error = %e, "領取工作失敗");
                tokio::time::sleep(Duration::from_secs(10)).await;
                continue;
            }
        };
        if jobs.is_empty() {
            // 空檔：重新壓縮舊規格的圖
            if !recompress_done {
                match recompress_batch(ctx).await {
                    Ok(done) => recompress_done = done,
                    Err(e) => warn!(error = %e, "重新壓縮失敗"),
                }
                if !recompress_done {
                    continue;
                }
            }
            // 空檔：替舊圖補算指紋、合併近似重複
            if !dedup_done && ctx.live.get().bool("imager.dedup.enabled") {
                match dedup::backfill_batch(ctx).await {
                    Ok(done) => {
                        if done {
                            info!("近似重複補掃完成");
                        }
                        dedup_done = done;
                    }
                    Err(e) => warn!(error = %e, "近似重複補掃失敗"),
                }
                if !dedup_done {
                    continue;
                }
            }
            // 空檔：已打包到冷儲存、超過保留天數的圖，從本機／R2 刪掉（只留冷儲存）
            if evict_more || last_evict.is_none_or(|t| t.elapsed() >= Duration::from_secs(600)) {
                last_evict = Some(Instant::now());
                match evict_batch(ctx).await {
                    Ok(more) => evict_more = more,
                    Err(e) => {
                        evict_more = false;
                        warn!(error = %e, "移到冷儲存失敗");
                    }
                }
                if evict_more {
                    continue;
                }
            }
            // 空檔：把本機的舊圖搬到物件儲存
            if !migrate_done {
                match migrate_batch(ctx).await {
                    Ok(done) => migrate_done = done,
                    Err(e) => {
                        warn!(error = %e, "搬移圖片失敗，稍後再試");
                        tokio::time::sleep(Duration::from_secs(60)).await;
                    }
                }
                if !migrate_done {
                    continue;
                }
            }
            tokio::time::sleep(Duration::from_secs(10)).await;
            continue;
        }
        let mut stats: HashMap<String, u32> = HashMap::new();
        for mut job in jobs {
            match db::begin_attempt(&ctx.pool, &mut job).await {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => { warn!(error = %e, "記錄處理次數失敗"); continue; }
            }
            let label = match handle(ctx, &job, &mut last_hit).await {
                Ok(l) => l,
                Err(e) => {
                    // 資料庫或儲存錯誤：不改狀態，租約到期後重來
                    warn!(url = %job.url, error = %e, "處理失敗");
                    "error"
                }
            };
            let v = if job.variant == db::Variant::Hq { "hq_" } else { "" };
            *stats.entry(format!("{v}{label}")).or_default() += 1;
        }
        info!(?stats, "一批完成");
    }
}

/// 連續第 streak 次被 429：base × 2^(streak−1) 分鐘，最多 1 天
fn backoff_minutes(base: i64, streak: u32) -> i64 {
    base.saturating_mul(1i64 << streak.saturating_sub(1).min(16)).min(1440)
}

#[cfg(test)]
mod move_tests;

#[cfg(test)]
mod backoff_tests {
    #[test]
    fn cooldown_routes_are_separate() {
        assert_ne!(super::cooldown_key("i.imgur.com", false), super::cooldown_key("i.imgur.com", true));
        assert_eq!(super::cooldown_key("i.imgur.com", false), "i.imgur.com");
    }

    #[test]
    fn doubles_up_to_a_day() {
        use super::backoff_minutes as b;
        assert_eq!([b(60, 1), b(60, 2), b(60, 3), b(60, 5), b(60, 6), b(60, 99)], [60, 120, 240, 960, 1440, 1440]);
        assert_eq!(b(1440, 1), 1440);
    }
}

/// 暫停記錄的鍵：同一個圖床，直接抓與透過代抓服務抓分開記
fn cooldown_key(host: &str, via_catch: bool) -> String {
    if via_catch { format!("{host} via catch") } else { host.to_string() }
}

/// 代抓設定改變：新舊清單涵蓋的圖床換了抓取路徑，舊路徑留下的暫停與延後都不再適用，
/// 清掉讓它們立刻用新路徑再試。
async fn catch_changed(ctx: &Ctx, old: &str, new: &str) {
    let hosts: Vec<String> = ctx
        .allow
        .read()
        .unwrap()
        .iter()
        .filter(|h| settings::catch_host_matches(old, h) || settings::catch_host_matches(new, h))
        .cloned()
        .collect();
    ctx.cooldown.lock().unwrap().retain(|k, _| !hosts.iter().any(|h| k == h || *k == cooldown_key(h, true)));
    match db::release_hosts(&ctx.pool, &hosts).await {
        Ok(n) => info!(?hosts, released = n, "代抓設定改變，這些圖床的暫停已解除"),
        Err(e) => warn!(error = %e, "解除圖床暫停失敗"),
    }
}

async fn pace(host: &str, gap: Duration, last_hit: &mut HashMap<String, Instant>) {
    if let Some(t) = last_hit.get(host) {
        let wait = gap.saturating_sub(t.elapsed()) + Duration::from_millis(fastrand::u64(0..300));
        tokio::time::sleep(wait).await;
    }
    last_hit.insert(host.to_string(), Instant::now());
}

enum Done {
    Stored([u8; 32], process::Output, String),
    /// 壓縮後仍超過上限
    TooLarge(String),
    Undecodable(String),
}

/// 處理 + 寫入儲存（CPU／IO 密集，在 blocking 執行緒跑）。
/// 壓縮後仍超過上限 → TooLarge、無法解碼 → Undecodable（都是終結）；寫入失敗 → Err（租約到期後重試）。
async fn process_and_store(
    store: Arc<dyn BlobStore>,
    bytes: Vec<u8>,
    kind: process::Kind,
    profile: process::Profile,
) -> Result<Done> {
    tokio::task::spawn_blocking(move || -> Result<Done> {
        let out = match process::process(&bytes, kind, &profile) {
            Ok(o) => o,
            Err(e) if e.downcast_ref::<process::OverCap>().is_some() => return Ok(Done::TooLarge(e.to_string())),
            Err(e) => return Ok(Done::Undecodable(format!("無法處理：{e}"))),
        };
        let sha: [u8; 32] = Sha256::digest(&out.bytes).into();
        let key = store::key_for(&sha, out.kind);
        store.put(&key, &out.bytes)?;
        Ok(Done::Stored(sha, out, key))
    })
    .await?
}

async fn handle(ctx: &Ctx, job: &db::Job, last_hit: &mut HashMap<String, Instant>) -> Result<&'static str> {
    let candidates = match target::resolve(&job.url, &job.host) {
        target::Target::Fetch(u) => vec![u],
        target::Target::FetchAny(v) => v,
        // ibb.co 這種「一張圖一個網頁」：抓網頁讀 og:image，記下真正的圖片網址（網站用它顯示原圖），再照一般圖片抓
        target::Target::OgImage(page) => match preview::og_image(&ctx.http, page).await {
            Ok(Some(img)) => {
                db::set_direct_url(&ctx.pool, job, img.as_str()).await?;
                vec![img]
            }
            Ok(None) => {
                db::finish(&ctx.pool, job, "unsupported", Some("網頁裡沒有圖片")).await?;
                return Ok("unsupported");
            }
            Err(e) => anyhow::bail!("讀圖片網頁失敗：{e}"),
        },
        target::Target::Video => {
            db::finish(&ctx.pool, job, "video", None).await?;
            return Ok("video");
        }
        target::Target::Unsupported(why) => {
            db::finish(&ctx.pool, job, "unsupported", Some(why)).await?;
            return Ok("unsupported");
        }
    };
    let Some(fetch_url) = candidates.first().cloned() else {
        db::finish(&ctx.pool, job, "unsupported", Some("沒有可抓的網址")).await?;
        return Ok("unsupported");
    };
    let host = fetch_url.host_str().unwrap_or_default().to_string();
    if candidates.iter().any(|u| u.host_str() != Some(host.as_str())) {
        db::finish(&ctx.pool, job, "unsupported", Some("候選網址主機不一致")).await?;
        return Ok("unsupported");
    }
    if !ctx.allow.read().unwrap().contains(&host) {
        db::finish(&ctx.pool, job, "unsupported", Some("目標主機不在白名單")).await?;
        return Ok("unsupported");
    }

    let s = ctx.live.get();
    let pause = s.int("imager.rate_limit_pause_minutes");
    // 必須代抓的網域不能因為位址漏填或格式錯誤而改成直連。
    let via = if !net::direct_host(&fetch_url) || settings::catch_host_matches(s.text("imager.catch.hosts"), &host) {
        if !matches!(fetch_url.host(), Some(url::Host::Domain(_))) {
            db::finish(&ctx.pool, job, "unsupported", Some("圖片主機必須是網域名稱")).await?;
            return Ok("unsupported");
        }
        let Ok(Some(addr)) = settings::catch_addr(s.text("imager.catch.addr")) else {
            db::defer_host(&ctx.pool, job, 15).await?;
            return Ok("deferred");
        };
        Some(addr)
    } else { None };
    // 暫停記錄分路徑：直接抓被擋不影響透過代抓服務抓，反之亦然
    let key = cooldown_key(&host, via.is_some());
    let cooling = ctx.cooldown.lock().unwrap().get(&key).filter(|(t, _)| *t > Instant::now()).map(|(t, _)| *t);
    if let Some(until) = cooling {
        let left = until.saturating_duration_since(Instant::now()).as_secs().div_ceil(60).max(1) as i64;
        db::defer_host(&ctx.pool, job, left).await?;
        return Ok("deferred");
    }
    pace(&host, Duration::from_millis(s.int("imager.per_host_gap_ms") as u64), last_hit).await;
    let max_bytes = s.int("imager.max_download_mb") as usize * 1024 * 1024;
    // 有多個候選網址時依序試，回 404（Gone）才換下一個；其他結果（成功、429、錯誤）就照原本處理
    let mut fetched = net::Fetched::Gone;
    for (i, u) in candidates.iter().enumerate() {
        if i > 0 {
            pace(&host, Duration::from_millis(s.int("imager.per_host_gap_ms") as u64), last_hit).await;
        }
        fetched = match via {
            Some(addr) => net::fetch_via_catch(&ctx.catch_http, addr, u, &ctx.allow, max_bytes).await,
            None => net::fetch(&ctx.http, u, max_bytes).await,
        };
        if !matches!(fetched, net::Fetched::Gone) {
            break;
        }
    }
    let (bytes, content_type) = match fetched {
        net::Fetched::Ok { bytes, content_type } => {
            ctx.cooldown.lock().unwrap().remove(&key);
            (bytes, content_type)
        }
        net::Fetched::Gone => {
            db::finish(&ctx.pool, job, "gone", None).await?;
            return Ok("gone");
        }
        net::Fetched::TooLarge => {
            db::finish(&ctx.pool, job, "too_large", None).await?;
            return Ok("too_large");
        }
        net::Fetched::Video => {
            db::finish(&ctx.pool, job, "video", None).await?;
            return Ok("video");
        }
        net::Fetched::Unsupported(why) => {
            db::finish(&ctx.pool, job, "unsupported", Some(&why)).await?;
            return Ok("unsupported");
        }
        net::Fetched::Retry(why) if why.starts_with("HTTP 429") => {
            // 連續被擋就加倍等待（60 → 120 → 240 … 最多 1 天），被長期封鎖時不會每小時去敲一次
            let streak = {
                let mut m = ctx.cooldown.lock().unwrap();
                let streak = m.get(&key).map_or(0, |(_, n)| *n) + 1;
                let minutes = backoff_minutes(pause, streak);
                m.insert(key.clone(), (Instant::now() + Duration::from_secs(minutes as u64 * 60), streak));
                streak
            };
            let minutes = backoff_minutes(pause, streak);
            let n = db::defer_host(&ctx.pool, job, minutes).await?;
            warn!(%host, via_catch = via.is_some(), minutes, streak, deferred = n, "圖床回 429（請求太多），整個圖床暫停");
            return Ok("deferred");
        }
        net::Fetched::CatchDown(why) => {
            // 代抓服務本身有問題：整個圖床暫停 10 分鐘，不算重試次數（不會因為服務掛掉而把圖標成失敗）
            ctx.cooldown.lock().unwrap().insert(key.clone(), (Instant::now() + Duration::from_secs(CATCH_DOWN_MINUTES as u64 * 60), 0));
            let n = db::defer_host(&ctx.pool, job, CATCH_DOWN_MINUTES).await?;
            warn!(%host, %why, deferred = n, "代抓服務無法使用，圖床暫停 {CATCH_DOWN_MINUTES} 分鐘");
            return Ok("deferred");
        }
        net::Fetched::Retry(why) => {
            debug!(url = %job.url, %why, "稍後重試");
            db::retry(&ctx.pool, job, &why).await?;
            return Ok("retry");
        }
    };

    let kind = match process::sniff(&bytes) {
        process::Sniffed::Image(k) => k,
        process::Sniffed::Video => {
            db::finish(&ctx.pool, job, "video", None).await?;
            return Ok("video");
        }
        process::Sniffed::Other => {
            let note = format!("Content-Type: {}", content_type.as_deref().unwrap_or("-"));
            db::finish(&ctx.pool, job, "not_image", Some(&note)).await?;
            return Ok("not_image");
        }
    };

    let profile = match job.variant {
        db::Variant::Std => process::Profile::standard(&s),
        db::Variant::Hq => process::Profile::high(&s),
    };
    let original = bytes.len();
    let target = ctx.stores.primary();
    let (sha, out, key) = match process_and_store(target.clone(), bytes, kind, profile).await? {
        Done::Stored(sha, out, key) => (sha, out, key),
        Done::TooLarge(err) => {
            // 壓縮後仍超過上限（高畫質版：保留一般版即可）
            db::finish(&ctx.pool, job, "too_large", Some(&err)).await?;
            return Ok("too_large");
        }
        Done::Undecodable(err) => {
            // 高畫質版處理失敗：保留一般版即可
            let status = if job.variant == db::Variant::Hq { "too_large" } else { "not_image" };
            db::finish(&ctx.pool, job, status, Some(&err)).await?;
            return Ok(if job.variant == db::Variant::Hq { "too_large" } else { "not_image" });
        }
    };
    debug!(url = %job.url, sha = %hex::encode(sha), bytes = out.bytes.len(), compressed = out.compressed, "已存檔");
    let img = db::NewImage {
        sha: &sha,
        out: &out,
        original_bytes: original,
        storage: target.name(),
        key: &key,
        profile: &profile,
    };
    db::stored(&ctx.pool, job, &img).await?;
    if let Err(e) = dedup::check(ctx, &sha).await {
        warn!(error = %e, "近似重複檢查失敗");
    }
    Ok(if out.compressed { "stored_webp" } else { "stored" })
}

/// 重新壓縮一批舊規格的圖。回傳 true 代表已經全部處理完。
async fn recompress_batch(ctx: &Ctx) -> Result<bool> {
    let p = process::Profile::standard(&ctx.live.get());
    let readable: Vec<String> = ctx.stores.all().iter().map(|s| s.name().to_string()).collect();
    let olds = db::old_images(&ctx.pool, p.name, &readable, 20).await?;
    if olds.is_empty() {
        info!("舊規格圖片已全部重新壓縮");
        return Ok(true);
    }
    let st = recompress_images(&ctx.pool, &ctx.stores, p, olds).await?;
    info!(replaced = st.replaced, freed_kb = st.freed / 1024, unreadable = st.unreadable, "重新壓縮一批");
    if st.settled == 0 {
        // 這一批一張都沒處理掉（來源都暫時讀不到）：馬上重跑只會拿到同一批、一直空轉，
        // 去重、移到冷儲存、搬移都輪不到。先當成做完，每小時的例行檢查會再試
        warn!(unreadable = st.unreadable, "重新壓縮這一批都讀不到，先讓其他工作進行，一小時後再試");
        return Ok(true);
    }
    Ok(false)
}

#[derive(Debug, Default, PartialEq)]
struct Recompressed {
    /// 處理掉（之後不會再被挑出來）的張數：重壓了、不用壓、或確定遺失
    settled: u32,
    replaced: u32,
    freed: i64,
    /// 來源讀不到、這次沒動的張數
    unreadable: u32,
}

/// 重新壓縮一批舊規格的圖。讀不到來源時不馬上標成遺失：
/// 逾時等暫時失敗直接跳過（下次再試）；確定不存在的，也要這一批有別張讀得到（來源儲存正常）才標。
async fn recompress_images(pool: &sqlx::PgPool, stores: &store::Stores, p: process::Profile, olds: Vec<db::OldImage>) -> Result<Recompressed> {
    let mut st = Recompressed::default();
    let mut read_ok = false;
    let mut not_found: Vec<db::OldImage> = Vec::new();
    for old in olds {
        let Some(src) = stores.by_name(&old.storage) else {
            st.unreadable += 1;
            continue;
        };
        let Some(kind) = process::Kind::from_mime(&old.mime) else {
            // 不認得的格式：不會重壓，標成目前規格免得一直被挑出來
            db::mark_profile(pool, &old.sha, p.name).await?;
            st.settled += 1;
            continue;
        };
        let k = old.key.clone();
        let bytes = match store::run(src.clone(), move |s| s.get(&k)).await {
            Ok(b) => b,
            Err(e) if store::is_not_found(&e) => {
                not_found.push(old);
                continue;
            }
            Err(e) => {
                warn!(key = %old.key, error = %e, "暫時讀不到舊圖，這次先略過");
                st.unreadable += 1;
                continue;
            }
        };
        read_ok = true;
        let before = bytes.len() as i64;
        let target = stores.primary();
        match process_and_store(target.clone(), bytes, kind, p).await? {
            Done::Stored(sha, out, key) if sha.as_slice() != old.sha.as_slice() => {
                if (out.bytes.len() as i64) < before {
                    let img = db::NewImage {
                        sha: &sha,
                        out: &out,
                        original_bytes: before as usize,
                        storage: target.name(),
                        key: &key,
                        profile: &p,
                    };
                    if db::replace_image(pool, &old.sha, &img).await? {
                        let k = old.key.clone();
                        store::run(src.clone(), move |s| s.delete(&k)).await?;
                        st.freed += before - out.bytes.len() as i64;
                    }
                    st.replaced += 1;
                } else if !db::image_exists(pool, &sha).await? {
                    // 沒變小：剛寫的新檔沒人用，刪掉
                    let k = key.clone();
                    store::run(target.clone(), move |s| s.delete(&k)).await?;
                }
                db::mark_profile(pool, &old.sha, p.name).await?;
            }
            _ => db::mark_profile(pool, &old.sha, p.name).await?,
        }
        st.settled += 1;
    }
    for old in not_found {
        if read_ok {
            warn!(key = %old.key, "舊圖的檔案不見了，標成遺失");
            db::mark_profile(pool, &old.sha, &format!("{}_missing", p.name)).await?;
            st.settled += 1;
        } else {
            warn!(key = %old.key, "找不到舊圖的檔案（這一批沒有任何一張讀得到，可能是儲存沒掛上），這次先略過");
            st.unreadable += 1;
        }
    }
    Ok(st)
}

/// 讀網站設定與加密的金鑰，更新物件儲存（R2）。回傳 true 代表設定變了。
/// 刪除不備份看板的圖片（資料庫紀錄先刪，再刪儲存裡的檔案；檔案刪失敗只記錄，不影響其他工作）
async fn purge_skipped(ctx: &Ctx, skip: &[String]) {
    let (files, sources) = match db::purge_skipped(&ctx.pool, skip).await {
        Ok(x) => x,
        Err(e) => {
            warn!(error = %e, "清除不備份看板的圖片失敗");
            return;
        }
    };
    let n = files.len();
    let mut failed = 0;
    for (storage, key) in files {
        let Some(st) = ctx.stores.by_name(&storage) else {
            failed += 1;
            continue;
        };
        if let Err(e) = store::run(st, move |s| s.delete(&key)).await {
            warn!(error = %e, storage, "刪除圖片檔失敗");
            failed += 1;
        }
    }
    if sources > 0 || n > 0 {
        info!(sources, images = n, failed, boards = ?skip, "已清除不備份看板的圖片");
    }
}

async fn refresh_remote(ctx: &Ctx) -> Result<bool> {
    let s = ctx.live.get();
    let (account, bucket) = (s.text("imager.r2.account_id").trim().to_string(), s.text("imager.r2.bucket").trim().to_string());
    let cfg = match (&ctx.secrets, account.is_empty() || bucket.is_empty()) {
        (Some(c), false) => {
            let mut keys = db::r2_secrets(&ctx.pool).await?;
            let mut take = |k: &str| -> Result<Option<String>> {
                match keys.remove(k) {
                    Some(enc) => Ok(Some(String::from_utf8(c.open_aad(&enc, &pintt_common::notify::secret_aad(k))?)?)),
                    None => Ok(None),
                }
            };
            match (take("r2.access_key_id")?, take("r2.secret_access_key")?) {
                (Some(a), Some(b)) => Some(s3::S3Config::r2(&account, &bucket, &a, &b)?),
                _ => None,
            }
        }
        _ => None,
    };
    let configured = cfg.is_some();
    let before = ctx.stores.primary().name();
    let conn_changed = ctx.stores.set_remote(cfg, s.bool("imager.r2.enabled"))?;
    let changed = conn_changed || before != ctx.stores.primary().name();
    if changed {
        info!(configured, primary = ctx.stores.primary().name(), "物件儲存設定更新");
    }
    check_remote(ctx, conn_changed, configured, &account, &bucket).await?;
    Ok(changed)
}

/// R2 連線測試（寫入、讀回、刪除一個小檔），結果寫進 ops.status 給後台顯示。
/// 連線設定變更、後台按「重新測試」、或距上次超過 30 分鐘時執行。
async fn check_remote(ctx: &Ctx, conn_changed: bool, configured: bool, account: &str, bucket: &str) -> Result<()> {
    let st = db::r2_status(&ctx.pool).await?;
    let due = conn_changed
        || st.checked_at.is_none_or(|t| chrono::Utc::now() - t > chrono::Duration::minutes(30))
        || st.requested_at.is_some_and(|r| st.checked_at.is_none_or(|c| r > c));
    if !due {
        return Ok(());
    }
    let (ok, detail) = match ctx.stores.remote() {
        None => (
            None,
            serde_json::json!({ "message": if configured { "設定錯誤" } else if account.is_empty() || bucket.is_empty() { "尚未填寫帳號 ID 或 bucket" } else { "尚未設定金鑰" } }),
        ),
        Some(r) => {
            let t0 = Instant::now();
            let res = store::run(r, |s| {
                let key = "pintt-healthcheck/ping.txt";
                let body = chrono::Utc::now().to_rfc3339().into_bytes();
                s.put(key, &body)?;
                anyhow::ensure!(s.get(key)? == body, "讀回的內容不一致");
                s.delete(key)
            })
            .await;
            match res {
                Ok(()) => (Some(true), serde_json::json!({ "message": "連線正常（寫入、讀取、刪除都成功）", "ms": t0.elapsed().as_millis() as u64 })),
                Err(e) => {
                    warn!(error = %e, "R2 連線測試失敗");
                    (Some(false), serde_json::json!({ "message": format!("{e:#}").chars().take(400).collect::<String>() }))
                }
            }
        }
    };
    db::set_r2_status(&ctx.pool, ok, detail).await
}

/// 把既有圖片搬到目前的存放位置（本機 → R2，或 R2 → 本機）：
/// 寫入 → 確認大小 → 改資料庫 → 刪原處的檔。回傳 true 代表搬完（或不需要搬）。
/// 已打包上傳到冷儲存（備份服務回讀驗證過）、而且建立超過 imager.local_keep_days 天的圖：
/// 先把資料庫標成 storage = 'offsite'，再從本機／R2 刪檔。之後要看時由備份服務從冷儲存取回。
/// 回傳是否還有剩。0 天 = 不啟用（圖片一直留在本機／R2）。
async fn evict_batch(ctx: &Ctx) -> Result<bool> {
    let days = ctx.live.get().int("imager.local_keep_days");
    if days <= 0 {
        return Ok(false);
    }
    let names: Vec<String> = ctx.stores.all().iter().map(|s| s.name().to_string()).collect();
    let batch = db::evictable(&ctx.pool, days, &names, 100).await?;
    if batch.is_empty() {
        return Ok(false);
    }
    let mut n = 0u32;
    for (sha, storage, key) in &batch {
        let Some(st) = ctx.stores.by_name(storage) else { continue };
        if db::set_storage_from(&ctx.pool, sha, storage, "offsite").await? {
            let k = key.clone();
            // 刪檔失敗只會留下一個沒人用的檔，不影響資料
            if let Err(e) = store::run(st, move |s| s.delete(&k)).await {
                warn!(key = %key, error = %e, "刪除已移到冷儲存的圖片檔失敗");
            }
            n += 1;
        }
    }
    info!(n, days, "已把舊圖片從本機刪除（只留在冷儲存）");
    Ok(batch.len() == 100)
}

async fn migrate_batch(ctx: &Ctx) -> Result<bool> {
    let s = ctx.live.get();
    let Some(remote) = ctx.stores.remote() else { return Ok(true) };
    if !s.bool("imager.r2.migrate_local") {
        return Ok(true);
    }
    let (from, to) = if ctx.stores.primary().name() == remote.name() {
        (ctx.stores.local.clone(), remote)
    } else {
        // 搬回本機：保留足夠的剩餘空間
        let min_free = (s.int("imager.migrate_min_free_gb") as u64) << 30;
        if ctx.stores.local.free_bytes()?.is_some_and(|f| f < min_free) {
            warn!("本機剩餘空間不足，暫停把圖片搬回本機");
            return Ok(true);
        }
        (remote, ctx.stores.local.clone())
    };
    let batch = db::images_in_storage(&ctx.pool, from.name(), 20).await?;
    if batch.is_empty() {
        match db::move_waiting(&ctx.pool, from.name()).await? {
            0 => info!(to = to.name(), "既有圖片已全部搬到目前的存放位置"),
            n => info!(to = to.name(), waiting = n, "能搬的圖片都搬了；還有來源暫時讀不到的，稍後重試"),
        }
        return Ok(true);
    }
    let st = move_images(&ctx.pool, from.clone(), to.clone(), batch).await?;
    info!(moved = st.moved, mb = st.bytes >> 20, deferred = st.deferred, missing = st.missing, from = from.name(), to = to.name(), "搬移一批圖片");
    Ok(false)
}

/// 搬移時來源讀不到，第 fails 次失敗後等幾分鐘再試：10 分鐘起、每次加倍、最長 6 小時
fn move_wait_minutes(fails: i32) -> i64 {
    (10i64 << (fails.clamp(1, 7) - 1)).min(360)
}

/// 確定不存在要「連續」看到幾次才標成遺失（中間有逾時或來源儲存異常就重算）
const MISSING_AFTER: i32 = 3;

#[derive(Debug, Default, PartialEq)]
struct MoveStat {
    moved: u32,
    bytes: u64,
    /// 來源讀不到、過一段時間再試的
    deferred: u32,
    /// 確定遺失、標記後不再處理的
    missing: u32,
}

/// 把一批圖從 from 搬到 to。來源讀不到時：
/// - 逾時、連線失敗、5xx 等：記一次失敗，過一段時間再試（10 分鐘起、最長 6 小時），不會標成遺失，也不擋後面的圖；
/// - 確定不存在（本機沒有檔、物件儲存回 404）：要有證據顯示來源儲存本身正常（同一批有讀到別張，
///   或另外抽幾張最新的讀得到），而且連續看到 MISSING_AFTER 次，才標成遺失。
///   整個儲存沒掛上或指錯地方時每一張都「不存在」，那種情況一律當成暫時失敗。
async fn move_images(pool: &sqlx::PgPool, from: Arc<dyn BlobStore>, to: Arc<dyn BlobStore>, batch: Vec<(Vec<u8>, String)>) -> Result<MoveStat> {
    let mut st = MoveStat::default();
    let mut not_found: Vec<(Vec<u8>, String)> = Vec::new();
    let mut read_ok = false;
    let shas: Vec<Vec<u8>> = batch.iter().map(|(s, _)| s.clone()).collect();
    for (sha, key) in batch {
        let k = key.clone();
        let data = match store::run(from.clone(), move |s| s.get(&k)).await {
            Ok(d) => d,
            Err(e) if store::is_not_found(&e) => {
                not_found.push((sha, key));
                continue;
            }
            Err(e) => {
                let fails = db::move_fails(pool, &sha).await? + 1;
                let wait = move_wait_minutes(fails);
                warn!(key = %key, error = %e, fails, wait_minutes = wait, "原處暫時讀不到，稍後再試");
                // 暫時失敗會打斷「連續確定不存在」的計數
                db::move_failed(pool, &sha, &format!("{e:#}"), wait, db::MoveMiss::Transient).await?;
                st.deferred += 1;
                continue;
            }
        };
        read_ok = true;
        let len = data.len() as u64;
        let k = key.clone();
        let size = store::run(to.clone(), move |s| {
            s.put(&k, &data)?;
            Ok(s.get(&k)?.len() as u64)
        })
        .await?;
        if size != len {
            anyhow::bail!("寫入後大小不符：{key}（原處 {len}、新位置 {size}）");
        }
        if db::set_storage(pool, &sha, to.name()).await? {
            let k = key.clone();
            store::run(from.clone(), move |s| s.delete(&k)).await?;
            st.moved += 1;
            st.bytes += len;
        }
        db::move_settled(pool, &sha).await?;
    }
    if not_found.is_empty() {
        return Ok(st);
    }
    // 來源儲存本身正常嗎？這一批有讀到別張就算；沒有的話另外抽幾張最新的讀讀看
    let mut healthy = read_ok;
    if !healthy {
        for k in db::probe_keys(pool, from.name(), &shas, 3).await? {
            if store::run(from.clone(), move |s| s.get(&k)).await.is_ok() {
                healthy = true;
                break;
            }
        }
    }
    for (sha, key) in not_found {
        let wait = move_wait_minutes(db::move_fails(pool, &sha).await? + 1);
        // 來源儲存可能有問題時不算數，連續次數也歸零（那不是這張圖的問題）
        let (miss, note) = if healthy {
            (db::MoveMiss::NotFound, "原處沒有這個檔")
        } else {
            (db::MoveMiss::Unverified, "原處沒有這個檔（來源儲存可能沒掛上）")
        };
        let (fails, seen) = db::move_failed(pool, &sha, note, wait, miss).await?;
        // 要在來源儲存正常的情況下「連續」MISSING_AFTER 次都確定不存在才標；之前的逾時不算在裡面
        if healthy && seen >= MISSING_AFTER {
            warn!(key = %key, fails, seen, "原處確定沒有這個檔，標成遺失");
            db::mark_missing(pool, &sha).await?;
            db::move_settled(pool, &sha).await?;
            st.missing += 1;
        } else {
            warn!(key = %key, fails, seen, healthy, wait_minutes = wait, "原處找不到檔案，稍後再確認");
            st.deferred += 1;
        }
    }
    Ok(st)
}
