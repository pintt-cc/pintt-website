//! 圖片儲存。以內容雜湊當鍵：`<前2碼>/<3-4碼>/<sha256>.<副檔名>`，同內容只存一份。
//!
//! 透過 `BlobStore` 抽象：目前只有本機實作；之後要搬到別的地方（例如 S3 相容儲存）時，
//! 新增一個實作即可。每張圖在資料庫記錄 `storage`（存在哪個後端）與 `storage_key`，
//! 搬移時可以逐張轉移、兩邊並存。

use crate::process::Kind;
use anyhow::{Context, Result};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

pub trait BlobStore: Send + Sync {
    /// 寫入 images.storage 的名稱
    fn name(&self) -> &'static str;
    fn put(&self, key: &str, bytes: &[u8]) -> Result<()>;
    fn get(&self, key: &str) -> Result<Vec<u8>>;
    fn delete(&self, key: &str) -> Result<()>;
    /// 移到回收區（近似重複合併用：誤合併時還救得回來），之後由 purge_trash 清掉
    fn trash(&self, key: &str) -> Result<()>;
    /// 刪掉放進回收區超過 days 天的檔案，回傳刪了幾個
    fn purge_trash(&self, days: u32) -> Result<u64>;
    /// 剩餘空間；不適用（例如雲端儲存）回傳 None
    fn free_bytes(&self) -> Result<Option<u64>>;
}

/// 讀取失敗是不是「確定不存在」（本機沒有這個檔、物件儲存回 404）；逾時、連線失敗、5xx 都不算
pub fn is_not_found(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.downcast_ref::<std::io::Error>().is_some_and(|i| i.kind() == std::io::ErrorKind::NotFound))
}

pub fn key_for(sha: &[u8; 32], kind: Kind) -> String {
    let h = hex::encode(sha);
    format!("{}/{}/{h}.{}", &h[0..2], &h[2..4], kind.ext())
}

/// 回收區目錄（在 root 底下；內容雜湊的鍵都是兩碼十六進位開頭，不會撞名）
const TRASH: &str = ".trash";

fn count_files(p: &Path) -> u64 {
    fs::read_dir(p)
        .map(|it| {
            it.flatten()
                .map(|e| if e.path().is_dir() { count_files(&e.path()) } else { 1 })
                .sum()
        })
        .unwrap_or(0)
}

pub struct LocalStore {
    pub root: PathBuf,
}

/// 鍵是程式產生的，仍檢查一次：只允許一般路徑片段，不能跳出 root
pub fn safe_join(root: &Path, key: &str) -> Result<PathBuf> {
    let p = Path::new(key);
    anyhow::ensure!(
        !key.is_empty() && p.components().all(|c| matches!(c, Component::Normal(_))),
        "不合法的儲存鍵"
    );
    Ok(root.join(p))
}

impl LocalStore {
    fn path(&self, key: &str) -> Result<PathBuf> {
        safe_join(&self.root, key)
    }
}

impl BlobStore for LocalStore {
    fn name(&self) -> &'static str {
        "local"
    }

    /// 寫入暫存檔 → fsync → rename，避免留下寫一半的檔案。
    fn put(&self, key: &str, bytes: &[u8]) -> Result<()> {
        let path = self.path(key)?;
        if path.exists() {
            return Ok(());
        }
        let dir = path.parent().context("沒有上層目錄")?;
        fs::create_dir_all(dir)?;
        let tmp = dir.join(format!(".tmp-{:016x}", fastrand::u64(..)));
        let mut f = fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.set_permissions(fs::Permissions::from_mode(0o640))?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, &path).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })?;
        Ok(())
    }

    fn get(&self, key: &str) -> Result<Vec<u8>> {
        Ok(fs::read(self.path(key)?)?)
    }

    fn delete(&self, key: &str) -> Result<()> {
        match fs::remove_file(self.path(key)?) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            r => Ok(r?),
        }
    }

    fn trash(&self, key: &str) -> Result<()> {
        let src = self.path(key)?;
        let day = chrono::Utc::now().format("%Y%m%d").to_string();
        let dst = self.path(&format!("{TRASH}/{day}/{key}"))?;
        fs::create_dir_all(dst.parent().context("沒有上層目錄")?)?;
        match fs::rename(&src, &dst) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            r => Ok(r?),
        }
    }

    fn purge_trash(&self, days: u32) -> Result<u64> {
        let dir = self.root.join(TRASH);
        let Ok(entries) = fs::read_dir(&dir) else { return Ok(0) };
        let cutoff = (chrono::Utc::now() - chrono::Duration::days(i64::from(days))).format("%Y%m%d").to_string();
        let mut n = 0;
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            // 只處理 8 位數日期目錄
            if name.len() == 8 && name.bytes().all(|b| b.is_ascii_digit()) && name < cutoff {
                n += count_files(&e.path());
                fs::remove_dir_all(e.path())?;
            }
        }
        Ok(n)
    }

    fn free_bytes(&self) -> Result<Option<u64>> {
        let s = rustix::fs::statvfs(&self.root).context("statvfs")?;
        Ok(Some(s.f_bavail.saturating_mul(s.f_frsize)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_roundtrip_and_key_safety() {
        let dir = std::env::temp_dir().join(format!("pintt-store-{}", fastrand::u64(..)));
        fs::create_dir_all(&dir).unwrap();
        let s = LocalStore { root: dir.clone() };
        let key = key_for(&[0xab; 32], Kind::WebP);
        assert!(key.starts_with("ab/ab/abab") && key.ends_with(".webp"));
        s.put(&key, b"hello").unwrap();
        assert_eq!(s.get(&key).unwrap(), b"hello");
        s.delete(&key).unwrap();
        s.delete(&key).unwrap(); // 刪兩次不報錯
        s.put(&key, b"again").unwrap();
        s.trash(&key).unwrap();
        assert!(s.get(&key).is_err());
        assert_eq!(s.purge_trash(1).unwrap(), 0); // 今天放進去的不會被清
        assert_eq!(s.purge_trash(0).unwrap(), 0);
        assert!(s.put("../escape", b"x").is_err());
        assert!(s.put("/etc/passwd", b"x").is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}

// ---------- 多個儲存後端 ----------

use std::sync::{Arc, RwLock};

/// 本機一定有；物件儲存（R2）設定好才有。新圖寫到「主要」後端，讀取依 images.storage 找對應的後端。
pub struct Stores {
    pub local: Arc<dyn BlobStore>,
    remote: RwLock<Option<(crate::s3::S3Config, Arc<dyn BlobStore>)>>,
    remote_primary: std::sync::atomic::AtomicBool,
}

impl Stores {
    pub fn new(local: Arc<dyn BlobStore>) -> Stores {
        Stores { local, remote: RwLock::new(None), remote_primary: std::sync::atomic::AtomicBool::new(false) }
    }

    /// 更新物件儲存設定（設定或金鑰變了才重建連線）。primary = 新圖是否寫到物件儲存。
    pub fn set_remote(&self, cfg: Option<crate::s3::S3Config>, primary: bool) -> Result<bool> {
        let mut g = self.remote.write().unwrap();
        let changed = g.as_ref().map(|(c, _)| c) != cfg.as_ref();
        if changed {
            *g = match cfg {
                Some(c) => {
                    let st: Arc<dyn BlobStore> = Arc::new(crate::s3::S3Store::new("r2", &c)?);
                    Some((c, st))
                }
                None => None,
            };
        }
        self.remote_primary.store(primary && g.is_some(), std::sync::atomic::Ordering::Relaxed);
        Ok(changed)
    }

    pub fn remote(&self) -> Option<Arc<dyn BlobStore>> {
        self.remote.read().unwrap().as_ref().map(|(_, s)| s.clone())
    }

    pub fn primary(&self) -> Arc<dyn BlobStore> {
        if self.remote_primary.load(std::sync::atomic::Ordering::Relaxed) {
            if let Some(r) = self.remote() {
                return r;
            }
        }
        self.local.clone()
    }

    pub fn by_name(&self, name: &str) -> Option<Arc<dyn BlobStore>> {
        if name == self.local.name() {
            return Some(self.local.clone());
        }
        self.remote().filter(|r| r.name() == name)
    }

    pub fn all(&self) -> Vec<Arc<dyn BlobStore>> {
        let mut v = vec![self.local.clone()];
        v.extend(self.remote());
        v
    }
}

/// 在 blocking 執行緒跑儲存操作（物件儲存是網路呼叫，不能卡住 async 執行緒）
pub async fn run<T: Send + 'static>(
    st: Arc<dyn BlobStore>,
    f: impl FnOnce(&dyn BlobStore) -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(move || f(st.as_ref())).await?
}
