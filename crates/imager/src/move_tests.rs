//! 圖片在儲存後端之間搬移的故障情境（審查 P2-16）。
//!
//! 需要資料庫的測試：`scripts/test-db.sh up` 起一個隔離的，把印出的 PINTT_TEST_DB 設成環境變數；沒設定就略過。
//! 儲存後端都是記憶體裡的假儲存。連線以 pintt_imager 角色執行。

use super::*;
use sqlx::Executor;
use std::collections::VecDeque;
use std::sync::Mutex;

#[derive(Clone, Copy)]
enum Fault {
    /// 暫時失敗（逾時）
    Timeout,
    /// 這一次不出錯（用來排出「前幾次正常、之後才逾時」的順序）
    Pass,
}

struct Fake {
    name: &'static str,
    files: Mutex<HashMap<String, Vec<u8>>>,
    /// 每個鍵接下來幾次讀取的故障（用完就正常）
    faults: Mutex<HashMap<String, VecDeque<Fault>>>,
    /// 整個儲存沒掛上：什麼都「不存在」
    unmounted: Mutex<bool>,
}

impl Fake {
    fn new(name: &'static str) -> Arc<Fake> {
        Arc::new(Fake { name, files: Mutex::new(HashMap::new()), faults: Mutex::new(HashMap::new()), unmounted: Mutex::new(false) })
    }
    fn fault(&self, key: &str, f: &[Fault]) {
        self.faults.lock().unwrap().insert(key.to_string(), f.iter().copied().collect());
    }
    fn has(&self, key: &str) -> bool {
        self.files.lock().unwrap().contains_key(key)
    }
}

fn gone(key: &str) -> anyhow::Error {
    std::io::Error::new(std::io::ErrorKind::NotFound, format!("沒有 {key}")).into()
}

impl BlobStore for Fake {
    fn name(&self) -> &'static str {
        self.name
    }
    fn put(&self, key: &str, bytes: &[u8]) -> Result<()> {
        self.files.lock().unwrap().insert(key.to_string(), bytes.to_vec());
        Ok(())
    }
    fn get(&self, key: &str) -> Result<Vec<u8>> {
        if *self.unmounted.lock().unwrap() {
            return Err(gone(key));
        }
        match self.faults.lock().unwrap().get_mut(key).and_then(VecDeque::pop_front) {
            Some(Fault::Timeout) => bail!("讀取 {key} 逾時"),
            Some(Fault::Pass) | None => {}
        }
        self.files.lock().unwrap().get(key).cloned().ok_or_else(|| gone(key))
    }
    fn delete(&self, key: &str) -> Result<()> {
        self.files.lock().unwrap().remove(key);
        Ok(())
    }
    fn trash(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn purge_trash(&self, _: u32) -> Result<u64> {
        Ok(0)
    }
    fn free_bytes(&self) -> Result<Option<u64>> {
        Ok(None)
    }
}

static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Kit {
    pool: sqlx::PgPool,
    owner: sqlx::PgPool,
    from: Arc<Fake>,
    to: Arc<Fake>,
    _guard: tokio::sync::MutexGuard<'static, ()>,
}

async fn kit() -> Option<Kit> {
    let Some(url) = std::env::var("PINTT_TEST_DB").ok().filter(|u| !u.is_empty()) else {
        eprintln!("略過：沒有設定 PINTT_TEST_DB（見 scripts/test-db.sh）");
        return None;
    };
    assert!(url.contains("@127.0.0.1:") || url.contains("@localhost:"), "PINTT_TEST_DB 只能指向本機的測試資料庫");
    let guard = LOCK.lock().await;
    let owner = sqlx::postgres::PgPoolOptions::new().max_connections(2).connect(&url).await.expect("連線測試資料庫");
    let marked: bool = sqlx::query_scalar("SELECT to_regclass('meta.test_database') IS NOT NULL").fetch_one(&owner).await.unwrap();
    assert!(marked, "這個資料庫沒有 meta.test_database 記號表，不是 scripts/test-db.sh 建的測試資料庫，不執行");
    owner.execute("TRUNCATE ops.image_move_fails, ops.offsite_images, ops.image_packs, archive.images CASCADE").await.unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .after_connect(|conn, _| Box::pin(async move { conn.execute("SET ROLE pintt_imager").await.map(|_| ()) }))
        .connect(&url)
        .await
        .unwrap();
    Some(Kit { pool, owner, from: Fake::new("local"), to: Fake::new("r2"), _guard: guard })
}

impl Kit {
    /// 加一張在來源儲存的圖（n 決定雜湊與先後順序）；file = 來源有沒有這個檔
    async fn add(&self, n: u8, file: bool) -> String {
        let key = format!("{n:02x}/img{n}.webp");
        sqlx::query(
            "INSERT INTO archive.images (sha256, mime, width, height, bytes, original_bytes, compressed, storage, storage_key, created_at)
             VALUES ($1, 'image/webp', 1, 1, 4, 4, false, 'local', $2, now() - make_interval(mins => $3::int))",
        )
        .bind(vec![n; 32])
        .bind(&key)
        .bind(1000 - n as i32)
        .execute(&self.owner)
        .await
        .unwrap();
        if file {
            self.from.put(&key, format!("img{n}").as_bytes()).unwrap();
        }
        key
    }
    /// 跑一輪搬移（和 migrate_batch 一樣先從資料庫拿一批）
    async fn round(&self) -> MoveStat {
        let batch = db::images_in_storage(&self.pool, "local", 20).await.unwrap();
        move_images(&self.pool, self.from.clone(), self.to.clone(), batch).await.unwrap()
    }
    /// 讓等重試的都到期
    async fn due(&self) {
        sqlx::query("UPDATE ops.image_move_fails SET next_try = now()").execute(&self.owner).await.unwrap();
    }
    async fn image(&self, n: u8) -> (String, String) {
        let r = sqlx::query("SELECT storage, profile FROM archive.images WHERE sha256 = $1").bind(vec![n; 32]).fetch_one(&self.owner).await.unwrap();
        (r.get(0), r.get(1))
    }
    async fn not_found(&self, n: u8) -> Option<i32> {
        sqlx::query_scalar("SELECT not_found FROM ops.image_move_fails WHERE sha256 = $1").bind(vec![n; 32]).fetch_optional(&self.owner).await.unwrap()
    }
    async fn fails(&self, n: u8) -> Option<i32> {
        sqlx::query_scalar("SELECT fails FROM ops.image_move_fails WHERE sha256 = $1").bind(vec![n; 32]).fetch_optional(&self.owner).await.unwrap()
    }
}

use sqlx::Row;

#[test]
fn move_wait_doubles_up_to_six_hours() {
    assert_eq!((1..=9).map(move_wait_minutes).collect::<Vec<_>>(), [10, 20, 40, 80, 160, 320, 360, 360, 360]);
    assert_eq!(move_wait_minutes(0), 10);
}

#[test]
fn not_found_is_told_apart_from_other_errors() {
    assert!(store::is_not_found(&gone("x")));
    assert!(store::is_not_found(&anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::NotFound)).context("讀圖")));
    assert!(!store::is_not_found(&anyhow::anyhow!("逾時")));
    assert!(!store::is_not_found(&std::io::Error::from(std::io::ErrorKind::TimedOut).into()));
    let dir = std::env::temp_dir().join(format!("pintt-move-{}", fastrand::u64(..)));
    std::fs::create_dir_all(&dir).unwrap();
    let local = store::LocalStore { root: dir.clone() };
    assert!(store::is_not_found(&local.get("ab/none.webp").unwrap_err()), "本機沒有這個檔");
    std::fs::remove_dir_all(dir).unwrap();
}

/// 第一次逾時、第二次成功：不會被標成遺失，其他圖照常搬
#[tokio::test]
async fn timeout_then_success_is_moved_not_marked_missing() {
    let Some(k) = kit().await else { return };
    let x = k.add(1, true).await;
    let (y, z) = (k.add(2, true).await, k.add(3, true).await);
    k.from.fault(&x, &[Fault::Timeout]);

    let st = k.round().await;
    assert_eq!((st.moved, st.deferred, st.missing), (2, 1, 0), "後面兩張不受影響");
    assert!(k.to.has(&y) && k.to.has(&z) && !k.to.has(&x));
    assert_eq!(k.image(1).await, ("local".into(), "std_v2".into()), "還在原處，沒有被標成遺失");
    assert_eq!(k.fails(1).await, Some(1));
    // 還沒到重試時間：這一批不會再拿到它
    assert!(db::images_in_storage(&k.pool, "local", 20).await.unwrap().is_empty());
    assert_eq!(db::move_waiting(&k.pool, "local").await.unwrap(), 1, "不能當成全部搬完");

    k.due().await;
    let st = k.round().await;
    assert_eq!((st.moved, st.deferred, st.missing), (1, 0, 0));
    assert_eq!(k.image(1).await.0, "r2");
    assert!(k.to.has(&x) && !k.from.has(&x));
    assert_eq!(k.fails(1).await, None, "搬好了，失敗紀錄銷掉");
    assert_eq!(db::move_waiting(&k.pool, "local").await.unwrap(), 0);
}

/// 連續逾時：等待時間拉長、次數留著，但永遠不會因此標成遺失；其他圖照常推進
#[tokio::test]
async fn repeated_timeouts_never_mark_missing_and_do_not_starve_others() {
    let Some(k) = kit().await else { return };
    let w = k.add(1, true).await;
    k.from.fault(&w, &[Fault::Timeout; 6]);
    for round in 1..=6 {
        let other = k.add(10 + round, true).await;
        k.due().await;
        let st = k.round().await;
        assert_eq!((st.moved, st.deferred, st.missing), (1, 1, 0), "第 {round} 輪");
        assert!(k.to.has(&other), "排在後面的圖照樣搬走");
        assert_eq!(k.fails(1).await, Some(round as i32));
        assert_eq!(k.image(1).await, ("local".into(), "std_v2".into()));
    }
    let wait: f64 = sqlx::query_scalar("SELECT extract(epoch FROM next_try - failed_at)::float8 FROM ops.image_move_fails").fetch_one(&k.owner).await.unwrap();
    assert_eq!((wait / 60.0).round() as i64, 320, "第 6 次失敗後等 320 分鐘");
    // 來源恢復後還是搬得走
    k.due().await;
    let st = k.round().await;
    assert_eq!((st.moved, st.deferred, st.missing), (1, 0, 0));
    assert_eq!(k.image(1).await.0, "r2");
}

/// 確定不存在：來源儲存正常（同一批有別張讀得到）而且連續看到三次，才標成遺失
#[tokio::test]
async fn definitely_missing_is_marked_after_repeated_confirmation() {
    let Some(k) = kit().await else { return };
    k.add(1, false).await;
    for round in 1..=2u8 {
        k.add(10 + round, true).await;
        k.due().await;
        let st = k.round().await;
        assert_eq!((st.moved, st.deferred, st.missing), (1, 1, 0), "第 {round} 輪先不標");
        assert_eq!(k.image(1).await.1, "std_v2");
        assert_eq!(k.fails(1).await, Some(round as i32));
    }
    // 第三次：這一批只有它（另一張還在等重試，不在這一批），另外抽最新的圖確認來源正常
    k.add(20, true).await;
    k.due().await;
    sqlx::query("INSERT INTO ops.image_move_fails (sha256, fails, next_try) VALUES ($1, 0, now() + interval '1 hour')").bind(vec![20u8; 32]).execute(&k.owner).await.unwrap();
    let st = k.round().await;
    assert_eq!((st.moved, st.deferred, st.missing), (0, 0, 1));
    assert_eq!(k.image(1).await, ("local".into(), "std_v2_missing".into()));
    assert_eq!(k.fails(1).await, None);
    assert!(db::images_in_storage(&k.pool, "local", 20).await.unwrap().is_empty());
}

/// 整個來源儲存沒掛上（每一張都「不存在」）：一律當成暫時失敗，不累計、不標遺失；掛回來就照常搬
#[tokio::test]
async fn unmounted_store_marks_nothing_missing() {
    let Some(k) = kit().await else { return };
    for n in 1..=6 {
        k.add(n, true).await;
    }
    *k.from.unmounted.lock().unwrap() = true;
    for round in 1..=5 {
        k.due().await;
        let st = k.round().await;
        assert_eq!((st.moved, st.deferred, st.missing), (0, 6, 0), "第 {round} 輪");
    }
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM archive.images WHERE profile LIKE '%missing'").fetch_one(&k.owner).await.unwrap(), 0);
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT coalesce(max(fails), 0)::bigint FROM ops.image_move_fails").fetch_one(&k.owner).await.unwrap(), 0);
    *k.from.unmounted.lock().unwrap() = false;
    k.due().await;
    let st = k.round().await;
    assert_eq!((st.moved, st.deferred, st.missing), (6, 0, 0));
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM ops.image_move_fails").fetch_one(&k.owner).await.unwrap(), 0);
}

/// 複查 04f 的重現案例：前兩輪逾時、第三輪才確定不存在 → 逾時不能算進「三次確認不存在」
#[tokio::test]
async fn timeouts_do_not_count_toward_missing() {
    let Some(k) = kit().await else { return };
    let key = k.add(1, false).await;
    k.from.fault(&key, &[Fault::Timeout; 2]);
    for round in 1..=3u8 {
        k.add(10 + round, true).await;
        k.due().await;
        let st = k.round().await;
        assert_eq!(st.missing, 0, "第 {round} 輪");
    }
    assert_eq!(k.image(1).await.1, "std_v2");
    // 退避次數照樣累計（3 次失敗），但連續確定不存在只有 1 次
    assert_eq!(k.fails(1).await, Some(3));
    assert_eq!(k.not_found(1).await, Some(1));
    // 之後再連續兩輪確定不存在（共連續三次）才標
    for (round, missing) in [(4u8, 0), (5, 1)] {
        k.add(10 + round, true).await;
        k.due().await;
        assert_eq!(k.round().await.missing, missing, "第 {round} 輪");
    }
    assert_eq!(k.image(1).await.1, "std_v2_missing");
}

/// 逾時、或來源儲存沒掛上，都會打斷「連續確定不存在」：要重新連續三次
#[tokio::test]
async fn timeout_or_unmounted_store_resets_the_not_found_streak() {
    let Some(k) = kit().await else { return };
    // 圖 1：不存在、不存在、逾時、不存在、不存在、不存在
    let a = k.add(1, false).await;
    k.from.fault(&a, &[Fault::Pass, Fault::Pass, Fault::Timeout]);
    let mut seen = Vec::new();
    for round in 1..=6u8 {
        k.add(10 + round, true).await;
        k.due().await;
        let st = k.round().await;
        seen.push((k.not_found(1).await, st.missing));
    }
    assert_eq!(seen, [(Some(1), 0), (Some(2), 0), (Some(0), 0), (Some(1), 0), (Some(2), 0), (None, 1)]);
    assert_eq!(k.image(1).await.1, "std_v2_missing");

    // 圖 2：不存在兩次之後，整個來源儲存沒掛上一輪，再回來
    k.add(2, false).await;
    for round in 1..=2u8 {
        k.add(30 + round, true).await;
        k.due().await;
        assert_eq!(k.round().await.missing, 0);
    }
    assert_eq!(k.not_found(2).await, Some(2));
    k.add(40, true).await;
    *k.from.unmounted.lock().unwrap() = true;
    k.due().await;
    let st = k.round().await;
    assert_eq!((st.moved, st.missing), (0, 0));
    assert_eq!(k.not_found(2).await, Some(0), "來源儲存異常的那一輪讓連續次數歸零");
    *k.from.unmounted.lock().unwrap() = false;
    k.due().await;
    assert_eq!(k.round().await.missing, 0, "掛回來後的第一次只算 1 次");
    assert_eq!(k.not_found(2).await, Some(1));
    assert_eq!(k.image(2).await.1, "std_v2");
}

// ---------- 重新壓縮（審查 P2-29） ----------

fn std_profile() -> process::Profile {
    process::Profile::standard(&settings::Settings::with_overrides(Vec::new()).0)
}

impl Kit {
    /// 把目前所有圖都改成舊規格（會被重新壓縮挑出來）
    async fn make_old(&self) {
        sqlx::query("UPDATE archive.images SET profile = 'std_v0'").execute(&self.owner).await.unwrap();
    }
    async fn old(&self, stores: &[&str]) -> Vec<db::OldImage> {
        let names: Vec<String> = stores.iter().map(|s| s.to_string()).collect();
        db::old_images(&self.pool, std_profile().name, &names, 20).await.unwrap()
    }
}

/// 20 張只在冷儲存（現在讀不到）加 1 張在本機：只挑本機那張，不會整批都是處理不了的
#[tokio::test]
async fn recompress_only_picks_images_in_readable_stores() {
    let Some(k) = kit().await else { return };
    for n in 1..=21 {
        k.add(n, true).await;
    }
    k.make_old().await;
    sqlx::query("UPDATE archive.images SET storage = 'offsite' WHERE sha256 <> $1").bind(vec![21u8; 32]).execute(&k.owner).await.unwrap();
    let picked = k.old(&["local"]).await;
    assert_eq!(picked.len(), 1);
    assert_eq!(picked[0].sha, vec![21u8; 32]);
    // 全部都在讀不到的儲存：沒有東西要處理（recompress_batch 會回報做完，不會空轉）
    sqlx::query("UPDATE archive.images SET storage = 'offsite'").execute(&k.owner).await.unwrap();
    assert!(k.old(&["local"]).await.is_empty());
    assert!(k.old(&["local", "r2"]).await.is_empty());
}

/// 來源暫時讀不到、或整個儲存沒掛上：一張都不標遺失，回報零進度（呼叫端就不會馬上重跑）
#[tokio::test]
async fn recompress_reports_no_progress_instead_of_marking_missing() {
    let Some(k) = kit().await else { return };
    for n in 1..=3 {
        let key = k.add(n, true).await;
        k.from.fault(&key, &[Fault::Timeout]);
    }
    k.make_old().await;
    let stores = store::Stores::new(k.from.clone());
    let st = recompress_images(&k.pool, &stores, std_profile(), k.old(&["local"]).await).await.unwrap();
    assert_eq!(st, Recompressed { settled: 0, replaced: 0, freed: 0, unreadable: 3 });
    *k.from.unmounted.lock().unwrap() = true;
    let st = recompress_images(&k.pool, &stores, std_profile(), k.old(&["local"]).await).await.unwrap();
    assert_eq!(st, Recompressed { settled: 0, replaced: 0, freed: 0, unreadable: 3 });
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM archive.images WHERE profile = 'std_v0'").fetch_one(&k.owner).await.unwrap(), 3, "規格標記都沒動");
}
