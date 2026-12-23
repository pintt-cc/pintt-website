//! 需要資料庫的測試共用的準備工作。
//!
//! 資料庫用 `scripts/test-db.sh up` 起一個隔離的（資料在記憶體），把它印出的 PINTT_TEST_DB 設成環境變數。
//! 沒設定就略過這些測試。冷儲存一律用記憶體裡的假儲存（`WebDav::in_memory`），不連任何外部服務。
//! 連線以服務實際使用的資料庫角色（pintt_backup）執行，權限不夠的話測試會失敗。

use crate::webdav::WebDav;
use crate::Ctx;
use pintt_common::crypto::Cipher;
use sqlx::postgres::PgPoolOptions;
use sqlx::Executor;
use std::sync::Arc;

/// 這些測試共用同一個資料庫，一次只跑一個
static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub struct Kit {
    pub ctx: Ctx,
    pub dav: Arc<WebDav>,
    /// 擁有者連線：準備資料、檢查結果用
    pub owner: sqlx::PgPool,
    _guard: tokio::sync::MutexGuard<'static, ()>,
}

/// 測試資料庫的連線字串；沒設定回 None（測試略過）。只接受本機的資料庫。
pub fn test_db_url() -> Option<String> {
    let url = std::env::var("PINTT_TEST_DB").ok().filter(|u| !u.is_empty())?;
    let host = url::Url::parse(&url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
    assert!(host == "127.0.0.1" || host == "localhost", "PINTT_TEST_DB 只能指向本機的測試資料庫");
    Some(url)
}

pub async fn kit() -> Option<Kit> {
    let Some(url) = test_db_url() else {
        eprintln!("略過：沒有設定 PINTT_TEST_DB（見 scripts/test-db.sh）");
        return None;
    };
    let guard = LOCK.lock().await;
    let owner = PgPoolOptions::new().max_connections(2).connect(&url).await.expect("連線測試資料庫");
    let marked: bool = sqlx::query_scalar("SELECT to_regclass('meta.test_database') IS NOT NULL").fetch_one(&owner).await.unwrap();
    assert!(marked, "這個資料庫沒有 meta.test_database 記號表，不是 scripts/test-db.sh 建的測試資料庫，不執行");
    owner
        .execute(
            "TRUNCATE ops.offsite_images, ops.image_packs, ops.offsite_trash, ops.image_restores, ops.archive_packs, ops.archive_segments,
                      ops.archive_idx_packs, ops.archive_pending, ops.archive_gone, ops.archive_cache, ops.archive_requests,
                      ops.image_move_fails, archive.images, archive.articles, archive.boards CASCADE",
        )
        .await
        .expect("清空測試資料");
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .after_connect(|conn, _| Box::pin(async move { conn.execute("SET ROLE pintt_backup").await.map(|_| ()) }))
        .connect(&url)
        .await
        .expect("連線測試資料庫");
    let tmp = std::env::temp_dir().join(format!("pintt-backup-test-{}-{}", std::process::id(), crate::archive::test_salt()));
    let (images_dir, cache_dir) = (tmp.join("images"), tmp.join("cache"));
    std::fs::create_dir_all(&images_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();
    let ctx = Ctx {
        live: pintt_common::settings::Live::start(pool.clone()).await.expect("讀設定"),
        pool,
        cipher: Cipher::from_key(&[7u8; 32]).unwrap(),
        secrets: Cipher::from_key(&[8u8; 32]).unwrap(),
        local: tmp.join("backups"),
        db_host: String::new(),
        db_name: String::new(),
        db_user: String::new(),
        db_pw_file: String::new(),
        name_key: [9u8; 32],
        images_dir,
        cache_dir,
        dav: tokio::sync::Mutex::new(None),
        offsite_write: tokio::sync::Mutex::new(()),
    };
    Some(Kit { ctx, dav: Arc::new(WebDav::in_memory()), owner, _guard: guard })
}

impl Kit {
    /// 假儲存裡某個前綴底下的檔案
    pub fn files(&self, prefix: &str) -> Vec<String> {
        let mut v: Vec<String> = self.dav.mem().files.keys().filter(|k| k.starts_with(prefix)).cloned().collect();
        v.sort();
        v
    }
    pub async fn count(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(&self.owner).await.unwrap()
    }
}
