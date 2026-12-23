//! 需要資料庫的測試（審查 P1-08、P2-18）。
//! `scripts/test-db.sh up` 起一個隔離的資料庫，把印出的 PINTT_TEST_DB 設成環境變數；沒設定就略過。
//! 連線以 pintt_crawler 角色執行（含 Row-Level Security），公開查詢以 pintt_public 角色執行。

use crate::{crypto, db, ptt, schedule};
use pintt_common::settings::Settings;
use sqlx::{Executor, Row};

pub(crate) static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Kit {
    pool: sqlx::PgPool,
    owner: sqlx::PgPool,
    public: sqlx::PgPool,
    _guard: tokio::sync::MutexGuard<'static, ()>,
}

async fn role_pool(url: &str, set_role: &'static str) -> sqlx::PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .after_connect(move |conn, _| Box::pin(async move { conn.execute(set_role).await.map(|_| ()) }))
        .connect(url)
        .await
        .unwrap()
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
    owner.execute("TRUNCATE archive.articles, archive.boards CASCADE").await.unwrap();
    owner.execute("INSERT INTO archive.boards (name) VALUES ('Test')").await.unwrap();
    Some(Kit { pool: role_pool(&url, "SET ROLE pintt_crawler").await, public: role_pool(&url, "SET ROLE pintt_public").await, owner, _guard: guard })
}

impl Kit {
    /// 一篇排入補檔、還沒抓的舊文
    async fn pending(&self, n: u32) -> db::Job {
        let ptt_id = format!("M.{}.A.{:03X}", 1_600_000_000 + n, n);
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO archive.articles (board_id, ptt_id, index_title, index_author, posted_ts, backfill_at, index_nrec)
             VALUES ((SELECT id FROM archive.boards WHERE name = 'Test'), $1, '舊文', 'tester', to_timestamp($2), now(), 30) RETURNING id",
        )
        .bind(&ptt_id)
        .bind((1_600_000_000 + n) as f64)
        .fetch_one(&self.owner)
        .await
        .unwrap();
        db::Job { id, board: "Test".into(), ptt_id }
    }
    /// 公開站看不看得到這一篇（pub.articles，以 pintt_public 角色）
    async fn publicly_visible(&self, id: i64) -> bool {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pub.articles WHERE id = $1").bind(id).fetch_one(&self.public).await.unwrap() > 0
    }
    async fn row(&self, id: i64) -> (String, bool, Option<String>, bool, Option<String>) {
        let r = sqlx::query("SELECT state::text, captured_at IS NOT NULL, source, ptt_deleted_at IS NOT NULL, ptt_delete_reason FROM archive.articles WHERE id = $1")
            .bind(id)
            .fetch_one(&self.owner)
            .await
            .unwrap();
        (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4))
    }
}

/// 一篇淨推 8 的文章
fn article() -> ptt::Article {
    ptt::Article {
        author: "tester (測試)".into(),
        title: "[閒聊] 舊文".into(),
        time_text: "Sun Sep 13 12:26:40 2020".into(),
        body: "內文".into(),
        ips: vec![],
        pushes: (0..8)
            .map(|i| ptt::Push { tag: "推".into(), user_id: format!("user{i}"), content: format!("推 {i}"), time_text: "09/13 12:30".into(), ip: None })
            .collect(),
        links: vec![],
        signature: None,
    }
}

fn tools() -> (crypto::Cipher, schedule::Policy) {
    (crypto::Cipher::from_key(&[3u8; 32]).unwrap(), schedule::Policy::from_settings(&Settings::with_overrides(Vec::new()).0))
}

/// P1-08：已刪的舊文補回來時，標記寫不進去 → 正文也不提交（公開查詢看不到、之後還會被領取重跑）；
/// 重跑成功後直接是「已刪除」，中間沒有「公開但沒標記」的狀態
#[tokio::test]
async fn backfilled_deleted_article_is_never_public_without_its_mark() {
    let Some(k) = kit().await else { return };
    let (cipher, policy) = tools();
    let job = k.pending(1).await;
    let art = article();

    // 標記寫入失敗（來源名稱不合法，違反 CHECK）：整筆都不能留下
    let bad = db::Mark { source: "bogus", partial: false, recycled: false, deleted: true };
    assert!(db::record_fetch(&k.pool, &cipher, &policy, &job, &art, Some(bad)).await.is_err());
    assert_eq!(k.row(job.id).await, ("watching".into(), false, None, false, None), "正文沒有提交");
    assert!(!k.publicly_visible(job.id).await);
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM archive.pushes WHERE article_id = $1").bind(job.id).fetch_one(&k.owner).await.unwrap(), 0);
    // 還領得到（沒有變成「已擷取」而被永遠跳過）
    let pending: i64 = sqlx::query_scalar("SELECT count(*) FROM archive.articles WHERE backfill_at IS NOT NULL AND captured_at IS NULL AND state = 'watching'")
        .fetch_one(&k.owner)
        .await
        .unwrap();
    assert_eq!(pending, 1);

    // 重跑：正文與「已刪除」一起提交
    let mark = db::Mark { source: "pttweb", partial: true, recycled: false, deleted: true };
    db::record_fetch(&k.pool, &cipher, &policy, &job, &art, Some(mark)).await.unwrap();
    assert_eq!(k.row(job.id).await, ("deleted".into(), true, Some("pttweb".into()), true, Some("vanished".into())));
    assert!(!k.publicly_visible(job.id).await, "已刪的文章不公開");
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM archive.pushes WHERE article_id = $1").bind(job.id).fetch_one(&k.owner).await.unwrap(), 8);
}

/// P1-08：別的交易在提交前看不到半套狀態；沒被刪的舊文正常完成後是公開的
#[tokio::test]
async fn backfill_commit_is_atomic_and_normal_articles_complete() {
    let Some(k) = kit().await else { return };
    let (cipher, policy) = tools();
    let art = article();
    // 正常完成（沒被刪）
    let ok = k.pending(2).await;
    db::record_fetch(&k.pool, &cipher, &policy, &ok, &art, Some(db::Mark { source: "moptt", partial: false, recycled: false, deleted: false })).await.unwrap();
    assert_eq!(k.row(ok.id).await, ("public".into(), true, Some("moptt".into()), false, None));
    // 已回收（過期）：留著公開狀態，但有刪除時間與原因
    let rec = k.pending(3).await;
    db::record_fetch(&k.pool, &cipher, &policy, &rec, &art, Some(db::Mark { source: "pttweb", partial: false, recycled: true, deleted: false })).await.unwrap();
    assert_eq!(k.row(rec.id).await, ("public".into(), true, Some("pttweb".into()), true, Some("expired".into())));
    // 一般爬文（不帶標記）不受影響
    let plain = k.pending(4).await;
    db::record_fetch(&k.pool, &cipher, &policy, &plain, &art, None).await.unwrap();
    assert_eq!(k.row(plain.id).await.2, None);
}

/// P2-18：列表頁判斷不出下一頁時游標不動、不標翻完，退避後再輪到；讀到正常頁才往下走並清掉失敗紀錄
#[tokio::test]
async fn unreadable_list_page_keeps_the_cursor() {
    let Some(k) = kit().await else { return };
    let board: i16 = sqlx::query_scalar("SELECT id FROM archive.boards WHERE name = 'Test'").fetch_one(&k.owner).await.unwrap();
    sqlx::query("INSERT INTO archive.backfill_boards (board_id, next_page) VALUES ($1, 5000)").bind(board).execute(&k.owner).await.unwrap();
    let state = || async {
        let r = sqlx::query("SELECT next_page, done_at IS NOT NULL, list_fails, list_retry_at > now() FROM archive.backfill_boards WHERE board_id = $1")
            .bind(board)
            .fetch_one(&k.owner)
            .await
            .unwrap();
        (r.get::<Option<i32>, _>(0), r.get::<bool, _>(1), r.get::<i32, _>(2), r.get::<Option<bool>, _>(3))
    };
    let next = || async { db::next_backfill_board(&k.pool, &[board], false, 0).await.unwrap().map(|b| b.next_page) };
    assert_eq!(next().await, Some(Some(5000)));

    // 連續兩次讀不出來：等待時間 60、120 分鐘，游標還在 5000
    assert_eq!(db::backfill_list_failed(&k.pool, board).await.unwrap(), 60);
    assert_eq!(state().await, (Some(5000), false, 1, Some(true)));
    assert_eq!(next().await, None, "退避期間不輪到這個看板");
    sqlx::query("UPDATE archive.backfill_boards SET list_retry_at = now()").execute(&k.owner).await.unwrap();
    assert_eq!(next().await, Some(Some(5000)), "到期後從同一頁再試");
    assert_eq!(db::backfill_list_failed(&k.pool, board).await.unwrap(), 120);
    assert_eq!(state().await, (Some(5000), false, 2, Some(true)));
    // 最長一天
    sqlx::query("UPDATE archive.backfill_boards SET list_fails = 20").execute(&k.owner).await.unwrap();
    assert_eq!(db::backfill_list_failed(&k.pool, board).await.unwrap(), 1440);

    // 之後讀到正常頁：往舊走、失敗紀錄清掉
    db::backfill_page(&k.pool, board, &[], Some(4975), db::BoardStage::Full).await.unwrap();
    assert_eq!(state().await, (Some(4975), false, 0, None));
    // 真的最舊一頁才標翻完
    db::backfill_page(&k.pool, board, &[], None, db::BoardStage::Full).await.unwrap();
    assert_eq!(state().await.1, true);
}

#[tokio::test]
async fn removing_earlier_pushes_does_not_leave_duplicate_current_ordinals() {
    let Some(k) = kit().await else { return };
    let (cipher, policy) = tools();
    let job = k.pending(12).await;
    let mut art = article();
    db::record_fetch(&k.pool, &cipher, &policy, &job, &art, None).await.unwrap();
    art.pushes.drain(..2);
    let mut new_push = art.pushes.last().unwrap().clone();
    new_push.user_id = "newuser".into();
    art.pushes.push(new_push);
    db::record_fetch(&k.pool, &cipher, &policy, &job, &art, None).await.unwrap();
    let actual: Vec<(i32, String)> = sqlx::query_as(
        "SELECT ord, user_id FROM archive.pushes p JOIN archive.articles a ON a.id=p.article_id
         WHERE p.article_id=$1 AND p.last_seen_at >= a.last_fetched_at ORDER BY ord",
    ).bind(job.id).fetch_all(&k.owner).await.unwrap();
    let expected: Vec<_> = art.pushes.iter().enumerate()
        .map(|(i,p)| (i as i32,p.user_id.clone())).collect();
    assert_eq!(actual, expected);
}
