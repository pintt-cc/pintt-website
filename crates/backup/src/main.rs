//! pintt-backup：資料庫備份。
//!
//! - 每天在設定的時間（台灣時間）用 pg_dump 備份一次；後台也能要求「立即備份」。
//! - pg_dump 的輸出邊讀邊切成 32 MB 一段，每段用 backup_key（XChaCha20-Poly1305）加密，
//!   存到本機 volume（/backups/<名稱>/）或 R2（backups/<名稱>/），最後寫一個 manifest.json。
//!   記憶體用量固定，不受資料庫大小影響。
//! - 每個存放位置只保留最近 N 份，舊的刪除。
//! - 異地備份（網站設定 offsite.*，WebDAV，例如 Koofr）：備份完成後把加密的分段複製一份過去；
//!   另外在背景把備份圖片逐張加密上傳（檔名是 HMAC 過的雜湊），圖片被刪除時異地那份也刪除。
//! - 還原：`pintt-backup decrypt <名稱>` 把解密後的 pg_dump 檔輸出到 stdout（會驗證雜湊），
//!   再交給 pg_restore。backup_key 一定要另外離線保存，主機壞掉時才解得開。
//!   主機整台不見時：從 WebDAV 把檔案下載回來，用 `decrypt-dir`、`decrypt-images` 解開，不需要資料庫。
//!
//! 資料庫角色 pintt_backup：讀得到全部資料（pg_read_all_data＋BYPASSRLS），只能寫備份紀錄與狀態。

/// s3.rs 與抓圖服務共用；它需要的 BlobStore 介面在這裡提供同樣的定義
#[allow(dead_code)]
mod store {
    use anyhow::Result;
    pub trait BlobStore: Send + Sync {
        fn name(&self) -> &'static str;
        fn put(&self, key: &str, bytes: &[u8]) -> Result<()>;
        fn get(&self, key: &str) -> Result<Vec<u8>>;
        fn delete(&self, key: &str) -> Result<()>;
        fn trash(&self, key: &str) -> Result<()>;
        fn purge_trash(&self, days: u32) -> Result<u64>;
        fn free_bytes(&self) -> Result<Option<u64>>;
    }
}
#[path = "../../imager/src/s3.rs"]
#[allow(dead_code)]
mod s3;
mod webdav;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Duration, FixedOffset, Timelike, Utc};
use hmac::{Hmac, KeyInit, Mac};
use pintt_common::crypto::Cipher;
use pintt_common::notify::{enqueue, secret_aad};
use s3::{S3Config, S3Store};
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::Row;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use store::BlobStore;
use tokio::io::AsyncReadExt;
use tracing::{info, warn};
use webdav::WebDav;

const PART: usize = 32 * 1024 * 1024;
const PREFIX: &str = "backups";

fn env(k: &str, d: Option<&str>) -> Result<String> {
    match (std::env::var(k), d) {
        (Ok(v), _) => Ok(v),
        (Err(_), Some(d)) => Ok(d.into()),
        _ => bail!("缺少環境變數 {k}"),
    }
}

fn taipei() -> FixedOffset {
    FixedOffset::east_opt(8 * 3600).expect("UTC+8")
}

fn part_aad(name: &str, i: usize) -> Vec<u8> {
    format!("pintt-backup:{name}:{i}").into_bytes()
}

/// 備份存放位置：本機目錄、R2、異地 WebDAV；還原時也可以是下載回來的資料夾
enum Target {
    Local(PathBuf),
    R2(Arc<S3Store>),
    Offsite(Arc<WebDav>),
    /// 一份備份的資料夾（裡面直接是 manifest.json 與 part-*.enc），唯讀
    Dir(PathBuf),
}

impl Target {
    fn label(&self) -> &'static str {
        match self {
            Target::Local(_) => "local",
            Target::R2(_) => "r2",
            Target::Offsite(_) => "offsite",
            Target::Dir(_) => "dir",
        }
    }

    async fn put(&self, name: &str, file: &str, data: Vec<u8>) -> Result<()> {
        match self {
            Target::Offsite(d) => {
                let (d, rel) = (d.clone(), format!("db/{name}/{file}"));
                tokio::task::spawn_blocking(move || d.put(&rel, data)).await?
            }
            Target::Dir(_) => bail!("還原用的資料夾是唯讀的"),
            Target::Local(root) => {
                let dir = root.join(name);
                tokio::fs::create_dir_all(&dir).await?;
                let tmp = dir.join(format!("{file}.tmp"));
                tokio::fs::write(&tmp, &data).await?;
                tokio::fs::rename(&tmp, dir.join(file)).await?;
                Ok(())
            }
            Target::R2(s) => {
                let (s, key) = (s.clone(), format!("{PREFIX}/{name}/{file}"));
                tokio::task::spawn_blocking(move || s.put(&key, &data)).await?
            }
        }
    }

    async fn get(&self, name: &str, file: &str) -> Result<Vec<u8>> {
        match self {
            Target::Offsite(d) => {
                let (d, rel) = (d.clone(), format!("db/{name}/{file}"));
                tokio::task::spawn_blocking(move || d.get(&rel)).await?
            }
            Target::Dir(dir) => Ok(tokio::fs::read(dir.join(file)).await.with_context(|| format!("讀不到 {file}"))?),
            Target::Local(root) => Ok(tokio::fs::read(root.join(name).join(file)).await?),
            Target::R2(s) => {
                let (s, key) = (s.clone(), format!("{PREFIX}/{name}/{file}"));
                tokio::task::spawn_blocking(move || s.get(&key)).await?
            }
        }
    }

    async fn remove(&self, name: &str) -> Result<()> {
        match self {
            Target::Offsite(d) => {
                let (d, rel) = (d.clone(), format!("db/{name}"));
                tokio::task::spawn_blocking(move || d.delete(&rel)).await?
            }
            Target::Dir(_) => bail!("還原用的資料夾是唯讀的"),
            Target::Local(root) => match tokio::fs::remove_dir_all(root.join(name)).await {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            },
            Target::R2(s) => {
                let (s, prefix) = (s.clone(), format!("{PREFIX}/{name}/"));
                tokio::task::spawn_blocking(move || {
                    for k in s.list(&prefix, 100_000)? {
                        s.delete(&k)?;
                    }
                    Ok(())
                })
                .await?
            }
        }
    }
}

struct Ctx {
    pool: sqlx::PgPool,
    live: pintt_common::settings::Live,
    cipher: Cipher,
    secrets: Cipher,
    local: PathBuf,
    db_host: String,
    db_name: String,
    db_user: String,
    db_pw_file: String,
    /// 異地圖片檔名用的 HMAC 金鑰（由 backup_key 推導，不另外保存）
    name_key: [u8; 32],
    /// 本機圖片目錄（唯讀掛載），異地備份讀 storage = local 的圖
    images_dir: PathBuf,
    /// 目前的 WebDAV 連線（設定或金鑰變了才重建；保留已建立資料夾的快取）
    dav: tokio::sync::Mutex<Option<(String, Arc<WebDav>)>>,
}

/// 解開資料庫裡加密存放的第三方金鑰
async fn read_secrets(ctx: &Ctx, keys: &[&str]) -> Result<HashMap<String, String>> {
    let mut out = HashMap::new();
    for r in sqlx::query("SELECT key, value_enc FROM config.secrets WHERE key = ANY($1)")
        .bind(keys.iter().map(|k| k.to_string()).collect::<Vec<_>>())
        .fetch_all(&ctx.pool)
        .await?
    {
        let k: String = r.get("key");
        let v = ctx.secrets.open_aad(&r.get::<Vec<u8>, _>("value_enc"), &secret_aad(&k))?;
        out.insert(k, String::from_utf8(v)?);
    }
    Ok(out)
}

/// 依網站設定與加密的金鑰建立 WebDAV 連線
async fn offsite(ctx: &Ctx) -> Result<Arc<WebDav>> {
    let s = ctx.live.get();
    let keys = read_secrets(ctx, &["offsite.username", "offsite.password"]).await?;
    let (Some(u), Some(p)) = (keys.get("offsite.username"), keys.get("offsite.password")) else {
        bail!("WebDAV 帳號或密碼尚未設定");
    };
    let (url, folder) = (s.text("offsite.url"), s.text("offsite.folder"));
    let sig = hex::encode(Sha256::digest(format!("{url}\0{folder}\0{u}\0{p}")));
    let mut cur = ctx.dav.lock().await;
    if let Some((old, d)) = cur.as_ref() {
        if *old == sig {
            return Ok(d.clone());
        }
    }
    let d = Arc::new(WebDav::new(&url, &folder, u, p)?);
    *cur = Some((sig, d.clone()));
    Ok(d)
}

/// 依網站設定與加密的金鑰建立 R2 連線
async fn r2(ctx: &Ctx) -> Result<Arc<S3Store>> {
    let s = ctx.live.get();
    let (account, bucket) = (s.text("imager.r2.account_id").trim().to_string(), s.text("imager.r2.bucket").trim().to_string());
    if account.is_empty() || bucket.is_empty() {
        bail!("R2 尚未設定帳號 ID 或 bucket");
    }
    let keys = read_secrets(ctx, &["r2.access_key_id", "r2.secret_access_key"]).await?;
    let (Some(a), Some(b)) = (keys.get("r2.access_key_id"), keys.get("r2.secret_access_key")) else {
        bail!("R2 金鑰尚未設定");
    };
    Ok(Arc::new(S3Store::new("r2", &S3Config::r2(&account, &bucket, a, b)?)?))
}

async fn target(ctx: &Ctx, r2_wanted: bool) -> Result<Target> {
    Ok(if r2_wanted { Target::R2(r2(ctx).await?) } else { Target::Local(ctx.local.clone()) })
}

/// 執行一次備份，回傳（加密後大小, 段數）
async fn dump(ctx: &Ctx, t: &Target, name: &str) -> Result<(u64, usize, Vec<u8>)> {
    let pw = std::fs::read_to_string(&ctx.db_pw_file).with_context(|| format!("無法讀取 {}", ctx.db_pw_file))?;
    let mut child = tokio::process::Command::new("pg_dump")
        .args(["-h", &ctx.db_host, "-U", &ctx.db_user, "-d", &ctx.db_name, "-Fc", "-Z", "6", "--no-password"])
        .env("PGPASSWORD", pw.trim())
        .env("PGAPPNAME", "pintt-backup")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("無法執行 pg_dump")?;
    let mut out = child.stdout.take().expect("stdout");
    let mut err_pipe = child.stderr.take().expect("stderr");
    let err_task = tokio::spawn(async move {
        let mut s = String::new();
        let _ = err_pipe.read_to_string(&mut s).await;
        s
    });
    let mut hasher = Sha256::new();
    let (mut total, mut parts, mut plain) = (0u64, 0usize, 0u64);
    loop {
        let mut buf = vec![0u8; PART];
        let mut n = 0;
        while n < PART {
            let r = out.read(&mut buf[n..]).await?;
            if r == 0 {
                break;
            }
            n += r;
        }
        if n == 0 {
            break;
        }
        buf.truncate(n);
        hasher.update(&buf);
        plain += n as u64;
        let sealed = ctx.cipher.seal_aad(&buf, &part_aad(name, parts))?;
        total += sealed.len() as u64;
        t.put(name, &format!("part-{parts:05}.enc"), sealed).await?;
        parts += 1;
        if n < PART {
            break;
        }
    }
    let status = child.wait().await?;
    let stderr = err_task.await.unwrap_or_default();
    if !status.success() {
        bail!("pg_dump 失敗（{status}）：{}", stderr.chars().take(500).collect::<String>());
    }
    if parts == 0 {
        bail!("pg_dump 沒有輸出");
    }
    let sha = hasher.finalize().to_vec();
    let manifest = serde_json::json!({
        "name": name, "format": "pg_dump custom (-Fc)", "parts": parts, "plain_bytes": plain,
        "sha256": hex::encode(&sha), "cipher": "XChaCha20-Poly1305, key = secrets/backup_key, aad = pintt-backup:<name>:<part>",
        "created_at": Utc::now().to_rfc3339(),
    });
    t.put(name, "manifest.json", serde_json::to_vec_pretty(&manifest)?).await?;
    Ok((total, parts, sha))
}

async fn set_status(ctx: &Ctx, ok: bool, detail: serde_json::Value) -> Result<()> {
    sqlx::query("UPDATE ops.status SET ok = $1, detail = $2, checked_at = now() WHERE component = 'backup'")
        .bind(ok)
        .bind(sqlx::types::Json(detail))
        .execute(&ctx.pool)
        .await?;
    Ok(())
}

async fn run_backup(ctx: &Ctx, trigger: &str) -> Result<()> {
    let s = ctx.live.get();
    let name = format!("pintt-{}", Utc::now().with_timezone(&taipei()).format("%Y%m%d-%H%M%S"));
    let want_r2 = s.bool("backup.r2");
    let id: i64 = sqlx::query_scalar("INSERT INTO ops.backups (name, target, trigger) VALUES ($1, $2, $3) RETURNING id")
        .bind(&name)
        .bind(if want_r2 { "r2" } else { "local" })
        .bind(trigger)
        .fetch_one(&ctx.pool)
        .await?;
    let t0 = std::time::Instant::now();
    let res = async {
        let t = target(ctx, want_r2).await?;
        match dump(ctx, &t, &name).await {
            Ok(r) => Ok((t, r)),
            Err(e) => {
                // 半途失敗：清掉已寫入的段落
                if let Err(e2) = t.remove(&name).await {
                    warn!(error = %e2, "清除失敗的備份段落失敗");
                }
                Err(e)
            }
        }
    }
    .await;
    match res {
        Ok((t, (bytes, parts, sha))) => {
            sqlx::query("UPDATE ops.backups SET finished_at = now(), bytes = $2, parts = $3, sha256 = $4 WHERE id = $1")
                .bind(id)
                .bind(bytes as i64)
                .bind(parts as i32)
                .bind(&sha)
                .execute(&ctx.pool)
                .await?;
            info!(name, target = t.label(), mb = bytes >> 20, secs = t0.elapsed().as_secs(), "備份完成");
            let removed = prune(ctx, &t, s.int("backup.keep")).await.unwrap_or_else(|e| {
                warn!(error = %e, "刪除舊備份失敗");
                0
            });
            if s.bool("offsite.enabled") {
                copy_offsite(ctx, id, &t, &name, parts).await?;
            }
            set_status(ctx, true, serde_json::json!({
                "message": format!("備份完成：{name}（{:.1} MB，{} 秒）", bytes as f64 / 1048576.0, t0.elapsed().as_secs()),
                "name": name, "removed_old": removed,
            }))
            .await
        }
        Err(e) => {
            let msg: String = format!("{e:#}").chars().take(900).collect();
            warn!(name, error = %msg, "備份失敗");
            sqlx::query("UPDATE ops.backups SET finished_at = now(), error = $2 WHERE id = $1").bind(id).bind(&msg).execute(&ctx.pool).await?;
            enqueue(&ctx.pool, "alert", "alert.backup_failed", "💾 資料庫備份失敗", &msg, 4, &["floppy_disk", "warning"]).await?;
            set_status(ctx, false, serde_json::json!({ "message": format!("備份失敗：{msg}"), "name": name })).await
        }
    }
}

/// 把剛完成的備份（已加密的分段）複製一份到異地，再刪掉異地超過保留數量的舊備份。
/// 失敗只記錄與通知，不影響主要備份。
async fn copy_offsite(ctx: &Ctx, id: i64, from: &Target, name: &str, parts: usize) -> Result<()> {
    let t0 = std::time::Instant::now();
    let to = match offsite(ctx).await {
        Ok(d) => Target::Offsite(d),
        Err(e) => return offsite_failed(ctx, id, name, e).await,
    };
    let res = async {
        for i in 0..parts {
            let f = format!("part-{i:05}.enc");
            to.put(name, &f, from.get(name, &f).await?).await?;
        }
        // manifest 最後寫：有 manifest 才代表這份完整
        to.put(name, "manifest.json", from.get(name, "manifest.json").await?).await
    }
    .await;
    if let Err(e) = res {
        if let Err(e2) = to.remove(name).await {
            warn!(error = %e2, "清除異地不完整的備份失敗");
        }
        return offsite_failed(ctx, id, name, e).await;
    }
    sqlx::query("UPDATE ops.backups SET offsite_at = now(), offsite_error = NULL WHERE id = $1").bind(id).execute(&ctx.pool).await?;
    info!(name, secs = t0.elapsed().as_secs(), "異地備份完成");
    let keep = ctx.live.get().int("offsite.keep");
    let old: Vec<(i64, String)> = sqlx::query(
        r"SELECT id, name FROM ops.backups
           WHERE offsite_at IS NOT NULL AND offsite_deleted_at IS NULL
           ORDER BY started_at DESC OFFSET $1",
    )
    .bind(keep)
    .fetch_all(&ctx.pool)
    .await?
    .into_iter()
    .map(|r| (r.get("id"), r.get("name")))
    .collect();
    for (old_id, old_name) in old {
        match to.remove(&old_name).await {
            Ok(()) => {
                sqlx::query("UPDATE ops.backups SET offsite_deleted_at = now() WHERE id = $1").bind(old_id).execute(&ctx.pool).await?;
                info!(name = old_name, "刪除異地的舊備份");
            }
            Err(e) => warn!(name = old_name, error = %e, "刪除異地的舊備份失敗"),
        }
    }
    Ok(())
}

async fn offsite_failed(ctx: &Ctx, id: i64, name: &str, e: anyhow::Error) -> Result<()> {
    let msg: String = format!("{e:#}").chars().take(900).collect();
    warn!(name, error = %msg, "異地備份失敗");
    sqlx::query("UPDATE ops.backups SET offsite_error = $2 WHERE id = $1").bind(id).bind(&msg).execute(&ctx.pool).await?;
    enqueue(&ctx.pool, "alert", "alert.offsite_failed", "💾 異地備份失敗", &msg, 4, &["floppy_disk", "warning"]).await?;
    Ok(())
}

// ---------- 異地備份：圖片 ----------

/// 每批處理幾張
const IMG_BATCH: i64 = 50;

fn derive_name_key(backup_key_file: &str) -> Result<[u8; 32]> {
    let raw = std::fs::read_to_string(backup_key_file).with_context(|| format!("無法讀取 {backup_key_file}"))?;
    let mut h = Sha256::new();
    h.update(b"pintt-offsite-names\0");
    h.update(raw.trim().as_bytes());
    Ok(h.finalize().into())
}

/// 異地檔名：HMAC(name_key, storage_key)。不用原本的內容雜湊，WebDAV 那邊就無法拿雜湊比對出是哪張圖
fn remote_name(name_key: &[u8; 32], storage_key: &str) -> String {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(name_key).expect("HMAC 接受任意長度的金鑰");
    m.update(storage_key.as_bytes());
    hex::encode(m.finalize().into_bytes())
}

fn image_rel(remote: &str) -> String {
    format!("images/{}/{remote}.enc", &remote[..2])
}

fn image_aad(remote: &str) -> Vec<u8> {
    format!("pintt-offsite-image:{remote}").into_bytes()
}

/// 明文 = 2 位元組鍵長 ‖ storage_key ‖ 圖片內容：解開就知道放回哪裡，不需要資料庫
fn seal_image(cipher: &Cipher, remote: &str, storage_key: &str, bytes: &[u8]) -> Result<Vec<u8>> {
    let k = storage_key.as_bytes();
    let mut plain = Vec::with_capacity(2 + k.len() + bytes.len());
    plain.extend_from_slice(&u16::try_from(k.len())?.to_be_bytes());
    plain.extend_from_slice(k);
    plain.extend_from_slice(bytes);
    cipher.seal_aad(&plain, &image_aad(remote))
}

fn open_image(cipher: &Cipher, remote: &str, sealed: &[u8]) -> Result<(String, Vec<u8>)> {
    let plain = cipher.open_aad(sealed, &image_aad(remote)).context("解密失敗（金鑰不對或檔案損毀）")?;
    anyhow::ensure!(plain.len() >= 2, "內容太短");
    let n = u16::from_be_bytes([plain[0], plain[1]]) as usize;
    anyhow::ensure!(plain.len() >= 2 + n, "內容太短");
    let key = String::from_utf8(plain[2..2 + n].to_vec())?;
    Ok((key, plain[2 + n..].to_vec()))
}

/// storage_key 只能是一般的相對路徑
fn safe_rel(key: &str) -> Result<&Path> {
    let p = Path::new(key);
    anyhow::ensure!(!key.is_empty() && p.components().all(|c| matches!(c, Component::Normal(_))), "不合法的儲存鍵 {key}");
    Ok(p)
}

/// 處理一批：先刪掉異地多出來的（圖片已被刪除），再上傳還沒備份的。回傳（上傳, 刪除, 是否還有剩）
async fn sync_images(ctx: &Ctx, d: &Arc<WebDav>, skip: &mut HashSet<String>) -> Result<(u64, u64, bool)> {
    let gone: Vec<(String, String)> = sqlx::query(
        r"SELECT o.storage_key, o.remote FROM ops.offsite_images o
           WHERE NOT EXISTS (SELECT 1 FROM archive.images i WHERE i.storage_key = o.storage_key) LIMIT 500",
    )
    .fetch_all(&ctx.pool)
    .await?
    .into_iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect();
    let mut deleted = 0;
    for (key, remote) in &gone {
        let (d2, rel) = (d.clone(), image_rel(remote));
        tokio::task::spawn_blocking(move || d2.delete(&rel)).await??;
        sqlx::query("DELETE FROM ops.offsite_images WHERE storage_key = $1").bind(key).execute(&ctx.pool).await?;
        deleted += 1;
    }

    let todo: Vec<(String, String)> = sqlx::query(
        r"SELECT storage, storage_key FROM archive.images i
           WHERE NOT EXISTS (SELECT 1 FROM ops.offsite_images o WHERE o.storage_key = i.storage_key)
             AND NOT (storage_key = ANY($2))
           ORDER BY created_at LIMIT $1",
    )
    .bind(IMG_BATCH)
    .bind(skip.iter().cloned().collect::<Vec<_>>())
    .fetch_all(&ctx.pool)
    .await?
    .into_iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect();
    let mut r2c: Option<Arc<S3Store>> = None;
    let mut uploaded = 0;
    for (storage, key) in &todo {
        // 讀不到的圖（剛好被刪掉、檔案遺失）記下來跳過，不卡住整個佇列；重新啟動後會再試
        let bytes = match storage.as_str() {
            "local" => match safe_rel(key) {
                Ok(rel) => tokio::fs::read(ctx.images_dir.join(rel)).await.map_err(anyhow::Error::from),
                Err(e) => Err(e),
            },
            "r2" => {
                if r2c.is_none() {
                    r2c = Some(r2(ctx).await?);
                }
                let (s, k) = (r2c.clone().expect("剛建立"), key.clone());
                tokio::task::spawn_blocking(move || s.get(&k)).await?
            }
            other => Err(anyhow::anyhow!("不認得的儲存位置 {other}")),
        };
        let bytes = match bytes {
            Ok(b) => b,
            Err(e) => {
                warn!(key, error = %e, "讀不到圖片，略過異地備份");
                skip.insert(key.clone());
                continue;
            }
        };
        let remote = remote_name(&ctx.name_key, key);
        let sealed = seal_image(&ctx.cipher, &remote, key, &bytes)?;
        let size = sealed.len() as i32;
        let (d2, rel) = (d.clone(), image_rel(&remote));
        tokio::task::spawn_blocking(move || d2.put(&rel, sealed)).await??;
        sqlx::query("INSERT INTO ops.offsite_images (storage_key, remote, bytes) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
            .bind(key)
            .bind(&remote)
            .bind(size)
            .execute(&ctx.pool)
            .await?;
        uploaded += 1;
    }
    Ok((uploaded, deleted, todo.len() as i64 == IMG_BATCH || gone.len() == 500))
}

async fn offsite_status(ctx: &Ctx, ok: bool, detail: serde_json::Value, tested: bool) -> Result<()> {
    let sql = if tested {
        "UPDATE ops.status SET ok = $1, detail = $2, checked_at = now() WHERE component = 'offsite'"
    } else {
        // 背景同步不動 checked_at：那是「測試連線」完成的時間
        "UPDATE ops.status SET ok = $1, detail = $2 WHERE component = 'offsite'"
    };
    sqlx::query(sql).bind(ok).bind(sqlx::types::Json(detail)).execute(&ctx.pool).await?;
    Ok(())
}

/// 後台按了「測試連線」就測一次
async fn maybe_test(ctx: &Ctx) -> Result<()> {
    let r = sqlx::query("SELECT requested_at, checked_at FROM ops.status WHERE component = 'offsite'").fetch_one(&ctx.pool).await?;
    let requested: Option<DateTime<Utc>> = r.get(0);
    let checked: Option<DateTime<Utc>> = r.get(1);
    if !requested.is_some_and(|q| checked.is_none_or(|c| q > c)) {
        return Ok(());
    }
    let t0 = std::time::Instant::now();
    let res = async {
        let d = offsite(ctx).await?;
        tokio::task::spawn_blocking(move || d.test()).await?
    }
    .await;
    let ms = t0.elapsed().as_millis() as u64;
    match res {
        Ok(()) => offsite_status(ctx, true, serde_json::json!({ "message": "連線成功（寫入、讀回、刪除都正常）", "ms": ms }), true).await,
        Err(e) => offsite_status(ctx, false, serde_json::json!({ "message": format!("連線失敗：{e:#}").chars().take(500).collect::<String>() }), true).await,
    }
}

/// 背景工作：處理測試要求；開啟異地備份圖片時，持續把新圖上傳、把已刪除的圖從異地刪掉
async fn offsite_loop(ctx: Arc<Ctx>) {
    let mut skip = HashSet::new();
    let mut next = tokio::time::Instant::now();
    let mut healthy = true;
    loop {
        if let Err(e) = maybe_test(&ctx).await {
            warn!(error = %e, "異地備份連線測試失敗");
        }
        let s = ctx.live.get();
        if s.bool("offsite.enabled") && s.bool("offsite.images") && tokio::time::Instant::now() >= next {
            let res = async {
                let d = offsite(&ctx).await?;
                sync_images(&ctx, &d, &mut skip).await
            }
            .await;
            match res {
                Ok((up, del, more)) => {
                    if up + del > 0 {
                        info!(uploaded = up, deleted = del, "異地備份圖片");
                    }
                    if up + del > 0 || !healthy {
                        let msg = if more { "圖片同步中…" } else { "圖片已全部同步" };
                        if let Err(e) = offsite_status(&ctx, true, serde_json::json!({ "message": msg }), false).await {
                            warn!(error = %e, "更新異地備份狀態失敗");
                        }
                    }
                    healthy = true;
                    next = tokio::time::Instant::now() + std::time::Duration::from_secs(if more { 1 } else { 600 });
                }
                Err(e) => {
                    let msg: String = format!("{e:#}").chars().take(500).collect();
                    warn!(error = %msg, "異地備份圖片失敗，10 分鐘後再試");
                    if healthy {
                        let _ = enqueue(&ctx.pool, "alert", "alert.offsite_failed", "💾 異地備份圖片失敗", &msg, 4, &["floppy_disk", "warning"]).await;
                    }
                    let _ = offsite_status(&ctx, false, serde_json::json!({ "message": format!("圖片同步失敗：{msg}") }), false).await;
                    healthy = false;
                    next = tokio::time::Instant::now() + std::time::Duration::from_secs(600);
                }
            }
        }
        let wait = next.saturating_duration_since(tokio::time::Instant::now()).min(std::time::Duration::from_secs(30));
        tokio::time::sleep(wait.max(std::time::Duration::from_millis(200))).await;
    }
}

/// 還原用：把從 WebDAV 下載回來的 images/ 資料夾解密，依原本的儲存鍵放到 dst（之後可放回圖片 volume 或上傳 R2）
fn decrypt_images(cipher: &Cipher, src: &Path, dst: &Path) -> Result<()> {
    let (mut ok, mut bad) = (0u64, 0u64);
    let mut stack = vec![src.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).with_context(|| format!("讀不到 {}", dir.display()))? {
            let p = e?.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let Some(remote) = p.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".enc")) else { continue };
            let res = std::fs::read(&p).map_err(anyhow::Error::from).and_then(|b| open_image(cipher, remote, &b)).and_then(|(key, bytes)| {
                let out = dst.join(safe_rel(&key)?);
                std::fs::create_dir_all(out.parent().expect("有上層"))?;
                std::fs::write(&out, bytes)?;
                Ok(())
            });
            match res {
                Ok(()) => ok += 1,
                Err(e) => {
                    eprintln!("{}：{e:#}", p.display());
                    bad += 1;
                }
            }
        }
    }
    eprintln!("完成：{ok} 張解開，{bad} 張失敗");
    if bad > 0 {
        bail!("有 {bad} 張解不開");
    }
    Ok(())
}

/// 同一個存放位置只保留最近 keep 份成功的備份
async fn prune(ctx: &Ctx, t: &Target, keep: i64) -> Result<u64> {
    let old: Vec<(i64, String)> = sqlx::query(
        r"SELECT id, name FROM ops.backups
           WHERE target = $1 AND error IS NULL AND finished_at IS NOT NULL AND deleted_at IS NULL
           ORDER BY started_at DESC OFFSET $2",
    )
    .bind(t.label())
    .bind(keep)
    .fetch_all(&ctx.pool)
    .await?
    .into_iter()
    .map(|r| (r.get("id"), r.get("name")))
    .collect();
    let mut n = 0;
    for (id, name) in old {
        t.remove(&name).await?;
        sqlx::query("UPDATE ops.backups SET deleted_at = now() WHERE id = $1").bind(id).execute(&ctx.pool).await?;
        info!(name, "刪除舊備份");
        n += 1;
    }
    Ok(n)
}

/// 該不該備份：後台要求立即備份，或到了每天的時間、而且最近 20 小時內沒有成功的備份
async fn due(ctx: &Ctx) -> Result<Option<&'static str>> {
    let r = sqlx::query(
        r"SELECT requested_at, checked_at,
                 (SELECT max(started_at) FROM ops.backups WHERE error IS NULL AND finished_at IS NOT NULL) AS last_ok,
                 (SELECT max(started_at) FROM ops.backups) AS last_try
            FROM ops.status WHERE component = 'backup'",
    )
    .fetch_one(&ctx.pool)
    .await?;
    let requested: Option<DateTime<Utc>> = r.get("requested_at");
    let checked: Option<DateTime<Utc>> = r.get("checked_at");
    if requested.is_some_and(|q| checked.is_none_or(|c| q > c)) {
        return Ok(Some("manual"));
    }
    let s = ctx.live.get();
    if !s.bool("backup.enabled") {
        return Ok(None);
    }
    let now = Utc::now();
    let last_ok: Option<DateTime<Utc>> = r.get("last_ok");
    let last_try: Option<DateTime<Utc>> = r.get("last_try");
    let in_hour = now.with_timezone(&taipei()).hour() as i64 == s.int("backup.hour");
    // 失敗後 1 小時內不重試（避免同一個小時內一直失敗一直重試）
    let recent_try = last_try.is_some_and(|t| now - t < Duration::hours(1));
    Ok((in_hour && last_ok.is_none_or(|t| now - t > Duration::hours(20)) && !recent_try).then_some("schedule"))
}

fn check_name(name: &str) -> Result<()> {
    if !name.starts_with("pintt-") || name.contains('/') || name.contains("..") {
        bail!("備份名稱格式錯誤");
    }
    Ok(())
}

/// 還原用：把備份解密後寫到 stdout。name 為 None 時從 manifest 讀（解開下載回來的資料夾用）
async fn decrypt(cipher: &Cipher, t: &Target, name: Option<&str>) -> Result<()> {
    use std::io::Write;
    let manifest: serde_json::Value = serde_json::from_slice(&t.get(name.unwrap_or(""), "manifest.json").await?)?;
    let name = match name {
        Some(n) => n.to_string(),
        None => manifest["name"].as_str().context("manifest 缺少 name")?.to_string(),
    };
    check_name(&name)?;
    let name = name.as_str();
    let parts = manifest["parts"].as_u64().context("manifest 缺少 parts")? as usize;
    let want = manifest["sha256"].as_str().context("manifest 缺少 sha256")?.to_string();
    let mut hasher = Sha256::new();
    let mut stdout = std::io::stdout().lock();
    for i in 0..parts {
        let plain = cipher.open_aad(&t.get(name, &format!("part-{i:05}.enc")).await?, &part_aad(name, i)).with_context(|| format!("第 {i} 段解密失敗（金鑰不對或檔案損毀）"))?;
        hasher.update(&plain);
        stdout.write_all(&plain)?;
    }
    stdout.flush()?;
    let got = hex::encode(hasher.finalize());
    if got != want {
        bail!("雜湊不符：備份可能損毀（預期 {want}，實際 {got}）");
    }
    eprintln!("解密完成：{name}，{parts} 段，雜湊相符");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    // 記錄寫到 stderr：decrypt 的 stdout 是備份內容
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    // 不需要資料庫的還原指令（主機整台不見、只剩 WebDAV 上的檔案時用）
    match args.first().map(String::as_str) {
        Some("decrypt-dir") => {
            let dir = args.get(1).context("用法：pintt-backup decrypt-dir <備份資料夾>（裡面有 manifest.json 與 part-*.enc）")?;
            let cipher = Cipher::from_file(&env("BACKUP_KEY_FILE", None)?)?;
            return decrypt(&cipher, &Target::Dir(PathBuf::from(dir)), None).await;
        }
        Some("decrypt-images") => {
            let (Some(src), Some(dst)) = (args.get(1), args.get(2)) else {
                bail!("用法：pintt-backup decrypt-images <下載回來的 images 資料夾> <輸出資料夾>");
            };
            let cipher = Cipher::from_file(&env("BACKUP_KEY_FILE", None)?)?;
            return decrypt_images(&cipher, Path::new(src), Path::new(dst));
        }
        _ => {}
    }
    let db_pw_file = env("DB_PASSWORD_FILE", None)?;
    let pw = std::fs::read_to_string(&db_pw_file).with_context(|| format!("無法讀取 {db_pw_file}"))?;
    let (db_host, db_name, db_user) = (env("DB_HOST", Some("db"))?, env("DB_NAME", Some("pintt"))?, env("DB_USER", Some("pintt_backup"))?);
    let opts = PgConnectOptions::new()
        .host(&db_host)
        .database(&db_name)
        .username(&db_user)
        .password(pw.trim())
        .application_name("pintt-backup");
    // 每日備份、異地圖片同步、設定監看各用一條連線（角色上限 3）
    let pool = PgPoolOptions::new().max_connections(3).connect_with(opts).await?;
    let backup_key_file = env("BACKUP_KEY_FILE", None)?;
    let ctx = Arc::new(Ctx {
        live: pintt_common::settings::Live::start(pool.clone()).await?,
        pool,
        cipher: Cipher::from_file(&backup_key_file)?,
        secrets: Cipher::from_file(&env("SECRETS_KEY_FILE", None)?)?,
        local: PathBuf::from(env("BACKUP_DIR", Some("/backups"))?),
        db_host,
        db_name,
        db_user,
        db_pw_file,
        name_key: derive_name_key(&backup_key_file)?,
        images_dir: PathBuf::from(env("IMAGE_DIR", Some("/data/images"))?),
        dav: tokio::sync::Mutex::new(None),
    });

    match args.first().map(String::as_str) {
        Some("decrypt") => {
            let name = args.get(1).context("用法：pintt-backup decrypt <備份名稱> [--r2 | --offsite]")?;
            check_name(name)?;
            let t = if args.iter().any(|a| a == "--offsite") {
                Target::Offsite(offsite(&ctx).await?)
            } else {
                target(&ctx, args.iter().any(|a| a == "--r2")).await?
            };
            return decrypt(&ctx.cipher, &t, Some(name)).await;
        }
        Some("now") => return run_backup(&ctx, "manual").await,
        Some(other) => bail!("不認得的指令 {other}（可用：decrypt、decrypt-dir、decrypt-images、now）"),
        None => {}
    }
    tokio::spawn(offsite_loop(ctx.clone()));

    if !Path::new(&ctx.local).exists() {
        warn!(dir = %ctx.local.display(), "本機備份目錄不存在");
    }
    info!(version = env!("CARGO_PKG_VERSION"), commit = option_env!("GIT_COMMIT").unwrap_or("dev"), "pintt-backup 啟動");
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    loop {
        match due(&ctx).await {
            Ok(Some(trigger)) => {
                if let Err(e) = run_backup(&ctx, trigger).await {
                    warn!(error = %e, "備份流程錯誤");
                }
            }
            Ok(None) => {}
            Err(e) => warn!(error = %e, "檢查備份時間失敗"),
        }
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {}
            _ = term.recv() => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aad_differs_per_part() {
        assert_ne!(part_aad("pintt-20261204-040000", 0), part_aad("pintt-20261204-040000", 1));
        assert_ne!(part_aad("pintt-20261204-040000", 0), part_aad("pintt-20261205-040000", 0));
    }

    #[test]
    fn offsite_image_roundtrip() {
        let c = Cipher::from_key(&[7u8; 32]).unwrap();
        let nk = [9u8; 32];
        let key = "ab/cd/abcdef.webp";
        let remote = remote_name(&nk, key);
        assert_eq!(remote.len(), 64);
        assert!(!remote.contains("abcdef"));
        assert_eq!(remote, remote_name(&nk, key));
        assert_ne!(remote, remote_name(&[8u8; 32], key));
        let sealed = seal_image(&c, &remote, key, b"img-bytes").unwrap();
        assert_eq!(open_image(&c, &remote, &sealed).unwrap(), (key.to_string(), b"img-bytes".to_vec()));
        // 檔案被換名（搬到別張圖的位置）就解不開
        assert!(open_image(&c, &remote_name(&nk, "x/y/z.jpg"), &sealed).is_err());
        assert_eq!(image_rel(&remote), format!("images/{}/{remote}.enc", &remote[..2]));
    }

    #[test]
    fn safe_rel_rejects_escape() {
        assert!(safe_rel("ab/cd/x.webp").is_ok());
        assert!(safe_rel("../x").is_err());
        assert!(safe_rel("/etc/passwd").is_err());
        assert!(safe_rel("").is_err());
    }
}
