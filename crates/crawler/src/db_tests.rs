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

pub(crate) fn tools() -> (crypto::Cipher, schedule::Policy) {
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
    let next = || async { db::next_backfill_board(&k.pool, &[board], false, 0, &[]).await.unwrap().map(|b| b.next_page) };
    assert_eq!(next().await, Some(Some(5000)));

    // 連續兩次讀不出來：等待時間 60、120 分鐘，游標還在 5000
    assert_eq!(db::backfill_list_failed(&k.pool, board, Some(5000)).await.unwrap(), Some(60));
    assert_eq!(state().await, (Some(5000), false, 1, Some(true)));
    assert_eq!(next().await, None, "退避期間不輪到這個看板");
    sqlx::query("UPDATE archive.backfill_boards SET list_retry_at = now()").execute(&k.owner).await.unwrap();
    assert_eq!(next().await, Some(Some(5000)), "到期後從同一頁再試");
    assert_eq!(db::backfill_list_failed(&k.pool, board, Some(5000)).await.unwrap(), Some(120));
    assert_eq!(state().await, (Some(5000), false, 2, Some(true)));
    // 最長一天
    sqlx::query("UPDATE archive.backfill_boards SET list_fails = 20").execute(&k.owner).await.unwrap();
    assert_eq!(db::backfill_list_failed(&k.pool, board, Some(5000)).await.unwrap(), Some(1440));
    // 游標不在這一頁的失敗回報（晚到的）不算
    assert_eq!(db::backfill_list_failed(&k.pool, board, Some(4000)).await.unwrap(), None);

    // 之後讀到正常頁：往舊走、失敗紀錄清掉
    db::backfill_page(&k.pool, board, Some(5000), &[], Some(4975), db::BoardStage::Full, -100).await.unwrap().unwrap();
    assert_eq!(state().await, (Some(4975), false, 0, None));
    // 真的最舊一頁才標翻完
    db::backfill_page(&k.pool, board, Some(4975), &[], None, db::BoardStage::Full, -100).await.unwrap().unwrap();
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

fn pick(n: i64, nrec: Option<i32>) -> db::Pick {
    let ptt_id = format!("M.{}.A.{n:03X}", 1_500_000_000 + n);
    let posted = ptt::id_timestamp(&ptt_id).unwrap();
    db::Pick { ptt_id, title: format!("標題 {n}"), author: "someone".into(), posted, nrec, src: if n % 2 == 0 { "any" } else { "ptt" } }
}

/// 0100：階段順序。小板 → 大板（存列表）→ 都翻完也都排完才輪到買賣類；翻到剩不多的大板不能被當成小板
#[tokio::test]
async fn staged_backfill_visits_small_then_big_then_last_boards() {
    let Some(k) = kit().await else { return };
    let mut ids = Vec::new();
    for (name, next) in [("Small", 500), ("Big", 50_000), ("MacShop", 300)] {
        let id: i16 = sqlx::query_scalar("INSERT INTO archive.boards (name) VALUES ($1) RETURNING id").bind(name).fetch_one(&k.owner).await.unwrap();
        sqlx::query("INSERT INTO archive.backfill_boards (board_id, next_page) VALUES ($1, $2)").bind(id).bind(next).execute(&k.owner).await.unwrap();
        ids.push(id);
    }
    let last = vec!["macshop".to_string()];
    let next = || async { db::next_backfill_board(&k.pool, &ids, true, 10_000, &last).await.unwrap().map(|b| (b.name, b.stage)) };
    assert_eq!(next().await, Some(("Small".into(), db::BoardStage::Full)));
    db::backfill_page(&k.pool, ids[0], Some(500), &[], None, db::BoardStage::Full, -100).await.unwrap().unwrap();
    assert_eq!(next().await, Some(("Big".into(), db::BoardStage::Store)));
    db::backfill_page(&k.pool, ids[1], Some(50_000), &[pick(1, Some(60)), pick(2, None)], Some(25), db::BoardStage::Store, -100).await.unwrap().unwrap();
    assert_eq!(next().await, Some(("Big".into(), db::BoardStage::Store)), "剩 25 篇還是照大板存列表");
    db::backfill_page(&k.pool, ids[1], Some(25), &[pick(3, Some(12))], None, db::BoardStage::Store, -100).await.unwrap().unwrap();
    assert_eq!(next().await, None, "存下來的還沒排完，買賣類不能開始");
    while db::release_list(&k.pool, &ids, 0, -100).await.unwrap().is_some() {}
    let done: bool = sqlx::query_scalar("SELECT done_at IS NOT NULL FROM archive.backfill_boards WHERE board_id = $1").bind(ids[1]).fetch_one(&k.owner).await.unwrap();
    assert!(done, "列表翻完、也都排完才算完成");
    assert_eq!(next().await, Some(("MacShop".into(), db::BoardStage::Full)));
}

/// 0100：存下來的文章依 50、30、10、其餘的順序排入，每篇剛好一次，內容不變；壞掉的一頁不擋別頁
#[tokio::test]
async fn stored_lists_are_released_once_by_tier() {
    let Some(k) = kit().await else { return };
    let id: i16 = sqlx::query_scalar("SELECT id FROM archive.boards WHERE name = 'Test'").fetch_one(&k.owner).await.unwrap();
    sqlx::query("INSERT INTO archive.backfill_boards (board_id, next_page) VALUES ($1, 75)").bind(id).execute(&k.owner).await.unwrap();
    let a = [pick(1, Some(9)), pick(2, Some(100)), pick(3, Some(30)), pick(4, Some(-5))];
    let b = [pick(5, Some(50)), pick(6, Some(49)), pick(7, Some(10)), pick(8, None), pick(9, Some(29))];
    // 開站之後才發的不補
    let mut fresh = pick(10, Some(80));
    fresh.ptt_id = "M.4000000000.A.00A".into();
    fresh.posted = ptt::id_timestamp(&fresh.ptt_id).unwrap();
    db::backfill_page(&k.pool, id, Some(75), &a, Some(50), db::BoardStage::Store, -100).await.unwrap().unwrap();
    db::backfill_page(&k.pool, id, Some(50), &b, Some(25), db::BoardStage::Store, -100).await.unwrap().unwrap();
    db::backfill_page(&k.pool, id, Some(25), &[fresh], None, db::BoardStage::Store, -100).await.unwrap().unwrap();
    // 同一頁不會存兩次（游標和存列表同一個交易）
    assert_eq!(db::backfill_page(&k.pool, id, Some(50), &b, Some(25), db::BoardStage::Store, -100).await.unwrap(), None);

    // 從第 4 階段取：這時每一頁都還有更高級的，取不到
    assert_eq!(db::release_list(&k.pool, &[id], 4, -100).await.unwrap(), None);
    // 別的看板的設定範圍取不到
    assert_eq!(db::release_list(&k.pool, &[id + 1], 0, -100).await.unwrap(), None);
    let mut order: Vec<Vec<i64>> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    while let Some(n) = db::release_list(&k.pool, &[id], 0, -100).await.unwrap() {
        let all: Vec<(String, Option<i16>, String, String, String)> = sqlx::query_as(
            "SELECT ptt_id, index_nrec, index_title, index_author, backfill_src FROM archive.articles ORDER BY ptt_id").fetch_all(&k.owner).await.unwrap();
        let new: Vec<_> = all.iter().filter(|r| !seen.contains(&r.0)).cloned().collect();
        assert_eq!(new.len() as u64, n);
        for r in &new {
            let p = a.iter().chain(&b).find(|p| p.ptt_id == r.0).expect("只排入列表上的");
            assert_eq!((r.1.map(i32::from), &r.2, &r.3, r.4.as_str()), (p.nrec, &p.title, &p.author, p.src));
            seen.push(r.0.clone());
        }
        order.push(new.iter().map(|r| ptt::id_timestamp(&r.0).unwrap().timestamp() - 1_500_000_000).collect());
    }
    assert_eq!(order, vec![vec![2], vec![5], vec![], vec![3], vec![6], vec![7, 9], vec![1, 4], vec![8]]);
    let r = sqlx::query("SELECT tier_found, tier_queued, queued, done_at IS NOT NULL FROM archive.backfill_boards WHERE board_id = $1").bind(id).fetch_one(&k.owner).await.unwrap();
    assert_eq!(r.get::<Vec<i32>, _>(0), vec![3, 2, 2, 3]);
    assert_eq!(r.get::<Vec<i32>, _>(1), vec![3, 2, 2, 3]);
    assert_eq!((r.get::<i32, _>(2), r.get::<bool, _>(3)), (9, true));

    // 壞掉的一頁：略過、留著，看板不算完成；其他頁照常
    k.owner.execute("UPDATE archive.backfill_boards SET done_at = NULL, list_done_at = NULL, next_page = 75; TRUNCATE archive.articles CASCADE").await.unwrap();
    db::backfill_page(&k.pool, id, Some(75), &a[..2], Some(50), db::BoardStage::Store, -100).await.unwrap().unwrap();
    k.owner.execute("UPDATE archive.backfill_lists SET entries = 'x'").await.unwrap();
    db::backfill_page(&k.pool, id, Some(50), &b[..1], None, db::BoardStage::Store, -100).await.unwrap().unwrap();
    assert_eq!(db::release_list(&k.pool, &[id], 0, -100).await.unwrap(), Some(0));
    assert_eq!(db::release_list(&k.pool, &[id], 0, -100).await.unwrap(), Some(1));
    assert_eq!(db::release_list(&k.pool, &[id], 0, -100).await.unwrap(), None);
    let done: bool = sqlx::query_scalar("SELECT done_at IS NOT NULL FROM archive.backfill_boards WHERE board_id = $1").bind(id).fetch_one(&k.owner).await.unwrap();
    assert!(!done);
}

/// 只補一定推文數以上：分級取出時低於門檻的略過
#[tokio::test]
async fn min_push_applies_when_releasing() {
    let Some(k) = kit().await else { return };
    let id: i16 = sqlx::query_scalar("SELECT id FROM archive.boards WHERE name = 'Test'").fetch_one(&k.owner).await.unwrap();
    sqlx::query("INSERT INTO archive.backfill_boards (board_id, next_page) VALUES ($1, 25)").bind(id).execute(&k.owner).await.unwrap();
    db::backfill_page(&k.pool, id, Some(25), &[pick(1, Some(40)), pick(2, Some(15)), pick(3, Some(3))], None, db::BoardStage::Store, 20).await.unwrap().unwrap();
    let mut n = 0;
    while let Some(q) = db::release_list(&k.pool, &[id], 0, 20).await.unwrap() { n += q; }
    assert_eq!(n, 1);
}

async fn board(k: &Kit, name: &str, next: Option<i32>) -> i16 {
    let id: i16 = sqlx::query_scalar("INSERT INTO archive.boards (name) VALUES ($1) RETURNING id").bind(name).fetch_one(&k.owner).await.unwrap();
    sqlx::query("INSERT INTO archive.backfill_boards (board_id, next_page) VALUES ($1, $2)").bind(id).bind(next).execute(&k.owner).await.unwrap();
    id
}

/// 審查 57a-1：最後一批看板（買賣類）不管有沒有探測過、前面的看板是不是在退避，都不能提前讀
#[tokio::test]
async fn last_boards_wait_for_every_earlier_board() {
    let Some(k) = kit().await else { return };
    let small = board(&k, "Small", Some(500)).await;
    let big = board(&k, "Big", Some(30_000)).await;
    let trade = board(&k, "MacShop", None).await; // 全新、還沒探測
    let ids = [small, big, trade];
    let last = vec!["macshop".to_string()];
    let next = || async { db::next_backfill_board(&k.pool, &ids, true, 10_000, &last).await.unwrap().map(|b| b.name) };
    // 還沒探測的最後一批看板不走「新板探測」：先輪到小板
    assert_eq!(next().await.as_deref(), Some("Small"));
    // 小板、大板都在退避：沒有可以翻的，也不能改讀買賣類
    k.owner.execute("UPDATE archive.backfill_boards SET list_fails = 1, list_retry_at = now() + interval '1 hour' WHERE next_page IS NOT NULL").await.unwrap();
    assert_eq!(next().await, None, "前面的看板只是暫時讀不到，買賣類不能提前");
    // 小板補完、大板還在退避（游標還在 30,000）：一樣不行
    k.owner.execute("UPDATE archive.backfill_boards SET list_fails = 0, list_retry_at = NULL").await.unwrap();
    db::backfill_page(&k.pool, small, Some(500), &[], None, db::BoardStage::Full, -100).await.unwrap().unwrap();
    k.owner.execute("UPDATE archive.backfill_boards SET list_fails = 2, list_retry_at = now() + interval '2 hours' WHERE next_page = 30000").await.unwrap();
    assert_eq!(next().await, None, "大板退避中、列表還沒翻完，買賣類不能提前");
    // 大板翻完但存下來的還沒排完：不行；排完才輪到，而且從第一頁（探測）開始、直接排入
    k.owner.execute("UPDATE archive.backfill_boards SET list_fails = 0, list_retry_at = NULL").await.unwrap();
    db::backfill_page(&k.pool, big, Some(30_000), &[pick(1, Some(60))], None, db::BoardStage::Store, -100).await.unwrap().unwrap();
    assert_eq!(next().await, None, "存下來的還沒排完");
    while db::release_list(&k.pool, &ids, 0, -100).await.unwrap().is_some() {}
    let b = db::next_backfill_board(&k.pool, &ids, true, 10_000, &last).await.unwrap().unwrap();
    assert_eq!((b.name.as_str(), b.next_page, b.stage), ("MacShop", None, db::BoardStage::Full));

    // 卡住的看板（連續失敗很多次）不會永遠擋住最後一批
    let stuck = board(&k, "Broken", Some(40_000)).await;
    let ids = [small, big, trade, stuck];
    sqlx::query("UPDATE archive.backfill_boards SET list_fails = $2, list_retry_at = now() + interval '1 day' WHERE board_id = $1")
        .bind(stuck).bind(db::STUCK_FAILS - 1).execute(&k.owner).await.unwrap();
    assert_eq!(db::next_backfill_board(&k.pool, &ids, true, 10_000, &last).await.unwrap().map(|b| b.name), None, "還沒到卡住的次數：等它");
    sqlx::query("UPDATE archive.backfill_boards SET list_fails = $2 WHERE board_id = $1").bind(stuck).bind(db::STUCK_FAILS).execute(&k.owner).await.unwrap();
    assert_eq!(db::next_backfill_board(&k.pool, &ids, true, 10_000, &last).await.unwrap().map(|b| b.name).as_deref(), Some("MacShop"));
}

/// 審查 57a-2：只還原網站資料備份（沒有 backfill_lists）之後，受影響的看板要能重新翻；正常的看板不能被動到
#[tokio::test]
async fn boards_whose_stored_lists_vanished_are_read_again() {
    let Some(k) = kit().await else { return };
    let done_list = board(&k, "ListDone", Some(30_000)).await; // 列表翻完、還沒排完
    let midway = board(&k, "Midway", Some(20_000)).await;      // 翻到一半
    let drained = board(&k, "Drained", Some(10_000)).await;    // 翻到一半，但存下來的都排完了
    let ids = [done_list, midway, drained];
    db::backfill_page(&k.pool, done_list, Some(30_000), &[pick(1, Some(60)), pick(2, Some(5))], Some(25), db::BoardStage::Store, -100).await.unwrap().unwrap();
    db::backfill_page(&k.pool, done_list, Some(25), &[pick(3, Some(40))], None, db::BoardStage::Store, -100).await.unwrap().unwrap();
    db::backfill_page(&k.pool, midway, Some(20_000), &[pick(4, Some(70))], Some(19_975), db::BoardStage::Store, -100).await.unwrap().unwrap();
    db::backfill_page(&k.pool, drained, Some(10_000), &[pick(5, Some(80))], Some(9_975), db::BoardStage::Store, -100).await.unwrap().unwrap();
    // 只排了 ListDone 的最高一級和 Drained 的全部
    assert_eq!(db::release_list(&k.pool, &[done_list], 0, -100).await.unwrap(), Some(1));
    assert_eq!(db::release_list(&k.pool, &[drained], 0, -100).await.unwrap(), Some(1));
    // 存頁都還在：啟動時的檢查不動任何看板
    assert_eq!(db::rewind_lost_lists(&k.pool).await.unwrap(), 0);

    // 模擬只還原網站資料備份：backfill_boards 在，backfill_lists 是空的
    k.owner.execute("TRUNCATE archive.backfill_lists").await.unwrap();
    let last: Vec<String> = Vec::new();
    let pickable = || async {
        let mut names = Vec::new();
        for id in ids {
            if let Some(b) = db::next_backfill_board(&k.pool, &[id], true, 100, &last).await.unwrap() { names.push((b.name, b.next_page)); }
        }
        names
    };
    assert_eq!(pickable().await, vec![("Midway".to_string(), Some(19_975)), ("Drained".to_string(), Some(9_975))], "還原後：翻完的那個板再也挑不到");
    assert_eq!(db::rewind_lost_lists(&k.pool).await.unwrap(), 2, "ListDone 與 Midway 要重翻；Drained 沒有東西不見");
    assert_eq!(pickable().await, vec![("ListDone".to_string(), Some(30_000)), ("Midway".to_string(), Some(20_000)), ("Drained".to_string(), Some(9_975))]);
    assert_eq!(db::rewind_lost_lists(&k.pool).await.unwrap(), 0, "再檢查一次不會重複倒退");
    // 重翻：已經排入過的不會重複，沒排到的補回來，最後看板完成
    db::backfill_page(&k.pool, done_list, Some(30_000), &[pick(1, Some(60)), pick(2, Some(5))], Some(25), db::BoardStage::Store, -100).await.unwrap().unwrap();
    db::backfill_page(&k.pool, done_list, Some(25), &[pick(3, Some(40))], None, db::BoardStage::Store, -100).await.unwrap().unwrap();
    while db::release_list(&k.pool, &[done_list], 0, -100).await.unwrap().is_some() {}
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM archive.articles WHERE board_id = $1").bind(done_list).fetch_one(&k.owner).await.unwrap();
    let done: bool = sqlx::query_scalar("SELECT done_at IS NOT NULL FROM archive.backfill_boards WHERE board_id = $1").bind(done_list).fetch_one(&k.owner).await.unwrap();
    assert_eq!((n, done), (3, true));
}

/// 審查 57b：晚到的回應（游標已經往前走、甚至看板已經翻完）不能把游標倒退、把完成的看板改回沒完成
#[tokio::test]
async fn late_responses_do_not_move_the_cursor_back() {
    let Some(k) = kit().await else { return };
    let id = board(&k, "Late", Some(75)).await;
    let state = || async {
        let r = sqlx::query("SELECT next_page, list_done_at IS NOT NULL, done_at IS NOT NULL, pages_read, list_fails FROM archive.backfill_boards WHERE board_id = $1").bind(id).fetch_one(&k.owner).await.unwrap();
        let lists: i64 = sqlx::query_scalar("SELECT count(*) FROM archive.backfill_lists").fetch_one(&k.owner).await.unwrap();
        (r.get::<Option<i32>, _>(0), r.get::<bool, _>(1), r.get::<bool, _>(2), r.get::<i32, _>(3), r.get::<i32, _>(4), lists)
    };
    let p75 = [pick(1, Some(60))];
    db::backfill_page(&k.pool, id, Some(75), &p75, Some(50), db::BoardStage::Store, -100).await.unwrap().unwrap();
    while db::release_list(&k.pool, &[id], 0, -100).await.unwrap().is_some() {}
    // 游標在 50 時，第 75 頁的回應又來一次
    assert_eq!(db::backfill_page(&k.pool, id, Some(75), &p75, Some(50), db::BoardStage::Store, -100).await.unwrap(), None);
    assert_eq!(state().await, (Some(50), false, false, 1, 0, 0));
    // 翻完、也排完了
    db::backfill_page(&k.pool, id, Some(50), &[], None, db::BoardStage::Store, -100).await.unwrap().unwrap();
    let done = state().await;
    assert_eq!(done, (None, true, true, 2, 0, 0));
    // 之後才到的：第 75 頁、第 50 頁的成功回應（存列表或直接排入），和失敗回報，全部不算
    assert_eq!(db::backfill_page(&k.pool, id, Some(75), &p75, Some(50), db::BoardStage::Store, -100).await.unwrap(), None);
    assert_eq!(db::backfill_page(&k.pool, id, Some(50), &p75, Some(25), db::BoardStage::Full, -100).await.unwrap(), None);
    assert_eq!(db::backfill_page(&k.pool, id, None, &p75, Some(25), db::BoardStage::Full, -100).await.unwrap(), None, "游標是空的（翻完）不等於還沒開始");
    assert_eq!(db::backfill_list_failed(&k.pool, id, Some(50)).await.unwrap(), None);
    assert_eq!(db::backfill_list_failed(&k.pool, id, None).await.unwrap(), None);
    assert_eq!(state().await, done);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM archive.articles WHERE board_id = $1").bind(id).fetch_one(&k.owner).await.unwrap();
    assert_eq!(n, 1, "晚到的回應沒有排入任何文章");
}

/// 審查 57c：階段門檻。小板還沒補完（包括退避中）時，平常的補滿和空閒時的提前取都不能取大板的文章
#[tokio::test]
async fn small_boards_gate_both_normal_and_idle_release() {
    let Some(k) = kit().await else { return };
    let small = board(&k, "Small", Some(5)).await;
    let big = board(&k, "Big", Some(30_000)).await;
    let ids = [small, big];
    let last: Vec<String> = Vec::new();
    db::backfill_page(&k.pool, big, Some(30_000), &[pick(1, Some(60)), pick(2, Some(20))], Some(29_975), db::BoardStage::Store, -100).await.unwrap().unwrap();
    let refill = |idle| { let ids = ids; let last = last.clone(); let pool = k.pool.clone(); async move { crate::backfill::refill(&pool, &ids, true, 1000, &last, -100, idle).await.unwrap() } };
    let queued = || async { sqlx::query_scalar::<_, i64>("SELECT count(*) FROM archive.articles").fetch_one(&k.owner).await.unwrap() };
    assert!(db::small_pending(&k.pool, &ids, 1000, &last).await.unwrap());
    assert_eq!((refill(false).await, refill(true).await, queued().await), (0, 0, 0), "小板還在第 5 頁");
    // 小板退避中：還是沒補完
    sqlx::query("UPDATE archive.backfill_boards SET list_fails = 1, list_retry_at = now() + interval '1 hour' WHERE board_id = $1").bind(small).execute(&k.owner).await.unwrap();
    assert_eq!((refill(false).await, refill(true).await, queued().await), (0, 0, 0), "退避中的小板一樣擋著");
    // 不分階段（設定關掉）時沒有這道門檻
    assert_eq!(crate::backfill::refill(&k.pool, &ids, false, 1000, &last, -100, false).await.unwrap(), 2);
    k.owner.execute("TRUNCATE archive.articles CASCADE; TRUNCATE archive.backfill_lists").await.unwrap();
    sqlx::query("UPDATE archive.backfill_boards SET next_page = 30000, tier_found = '{0,0,0,0}', tier_queued = '{0,0,0,0}' WHERE board_id = $1").bind(big).execute(&k.owner).await.unwrap();
    db::backfill_page(&k.pool, big, Some(30_000), &[pick(1, Some(60)), pick(2, Some(20))], Some(29_975), db::BoardStage::Store, -100).await.unwrap().unwrap();
    // 小板卡住（連續失敗太多次）：不再擋
    sqlx::query("UPDATE archive.backfill_boards SET list_fails = $2 WHERE board_id = $1").bind(small).bind(db::STUCK_FAILS).execute(&k.owner).await.unwrap();
    assert!(!db::small_pending(&k.pool, &ids, 1000, &last).await.unwrap());
    // 小板補完：空閒時提前取第 4 階段（10～29 推）的那一篇；平常的補滿取全部
    sqlx::query("UPDATE archive.backfill_boards SET list_fails = 0, list_retry_at = NULL WHERE board_id = $1").bind(small).execute(&k.owner).await.unwrap();
    db::backfill_page(&k.pool, small, Some(5), &[], None, db::BoardStage::Full, -100).await.unwrap().unwrap();
    assert_eq!(refill(true).await, 0, "這一頁還有 50 推以上的沒取，空閒時不跳過它");
    assert_eq!((refill(false).await, queued().await), (2, 2));
}

/// 審查 57c：兩種待抓的水位。一邊滿了，另一邊還是補得到自己能抓的文章
#[tokio::test]
async fn one_full_source_does_not_starve_the_other() {
    assert_eq!(crate::backfill::release_room(0, 0), 5000);
    assert_eq!(crate::backfill::release_room(5000, 0), 0, "PTT 能抓的滿了：不再補（pttweb 靠空閒時的提前取）");
    assert_eq!(crate::backfill::release_room(0, 5000), 5000, "只能從 pttweb 抓的滿了：PTT 那邊還是補");
    assert_eq!(crate::backfill::release_room(0, 9000), 1000, "合計有上限，不會無限堆積");
    assert_eq!(crate::backfill::release_room(0, 20_000), 0);
    assert_eq!(crate::backfill::release_room(7000, 0), 0);

    let Some(k) = kit().await else { return };
    let big = board(&k, "Big", Some(30_000)).await;
    let other = board(&k, "Other", Some(40_000)).await;
    let last: Vec<String> = Vec::new();
    let fill = |src: &'static str| { let owner = k.owner.clone(); async move {
        sqlx::query("INSERT INTO archive.articles (board_id, ptt_id, index_title, index_author, posted_ts, backfill_at, index_nrec, backfill_src)
                     SELECT $1, 'M.' || (1400000000 + g) || '.A.' || upper(lpad(to_hex(g % 4096), 3, '0')), 't', 'a', to_timestamp(1400000000 + g), now(), 5, $2
                       FROM generate_series(1, 5000) g").bind(other).bind(src).execute(&owner).await.unwrap();
    } };
    let ptt_pending = || async { sqlx::query_scalar::<_, i64>("SELECT count(*) FROM archive.articles WHERE board_id = $1 AND backfill_src = 'ptt'").bind(big).fetch_one(&k.owner).await.unwrap() };
    // 方向一：只能從 pttweb 抓的積了 5,000 篇、PTT 待抓是 0 → 仍然從存下來的列表補進 PTT 要抓的（50 推以上）
    fill("pttweb").await;
    db::backfill_page(&k.pool, big, Some(30_000), &[pick(1, Some(60)), pick(3, Some(55))], Some(29_975), db::BoardStage::Store, -100).await.unwrap().unwrap();
    assert_eq!(db::backfill_pending(&k.pool).await.unwrap(), (0, 5000));
    assert_eq!(crate::backfill::refill(&k.pool, &[big], true, 0, &last, -100, false).await.unwrap(), 2);
    assert_eq!(ptt_pending().await, 2);
    // 方向二：PTT 能抓的滿了、只能從 pttweb 抓的是 0 → 平常不再補，但空閒時 pttweb 拿得到後面階段的文章
    k.owner.execute("TRUNCATE archive.articles CASCADE; TRUNCATE archive.backfill_lists").await.unwrap();
    fill("ptt").await;
    db::backfill_page(&k.pool, big, Some(29_975), &[pick(2, Some(20)), pick(4, Some(12))], Some(29_950), db::BoardStage::Store, -100).await.unwrap().unwrap();
    assert_eq!(db::backfill_pending(&k.pool).await.unwrap(), (5000, 0));
    assert_eq!(crate::backfill::refill(&k.pool, &[big], true, 0, &last, -100, false).await.unwrap(), 0);
    assert_eq!(crate::backfill::refill(&k.pool, &[big], true, 0, &last, -100, true).await.unwrap(), 2);
    let any: i64 = sqlx::query_scalar("SELECT count(*) FROM archive.articles WHERE board_id = $1 AND backfill_src = 'any'").bind(big).fetch_one(&k.owner).await.unwrap();
    assert!(any >= 1, "pttweb 有自己能抓的文章");
}

/// 審查 59d：兩個工作者同時取同一個看板的末兩頁，看板要標成完成（以前兩邊都看不到對方刪掉的那一頁）
#[tokio::test]
async fn parallel_releases_still_finish_the_board() {
    let Some(k) = kit().await else { return };
    let id = board(&k, "Par", Some(50)).await;
    db::backfill_page(&k.pool, id, Some(50), &[pick(801, Some(80))], Some(25), db::BoardStage::Store, -100).await.unwrap().unwrap();
    db::backfill_page(&k.pool, id, Some(25), &[pick(802, Some(80))], None, db::BoardStage::Store, -100).await.unwrap().unwrap();
    let mut blocker = k.owner.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM archive.backfill_boards WHERE board_id = $1 FOR UPDATE").bind(id).execute(&mut *blocker).await.unwrap();
    let spawn_release = || {
        let pool = k.pool.clone();
        tokio::spawn(async move { db::release_list(&pool, &[id], 0, -100).await.unwrap() })
    };
    let (first, second) = (spawn_release(), spawn_release());
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock' AND query LIKE '%archive.backfill_boards%'",
            )
            .fetch_one(&k.owner)
            .await
            .unwrap();
            if waiting == 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("兩個工作者都要等在看板那一列的鎖上");
    blocker.commit().await.unwrap();
    assert_eq!((first.await.unwrap(), second.await.unwrap()), (Some(1), Some(1)));
    let result: (bool, bool, i64, i32) = sqlx::query_as(
        "SELECT list_done_at IS NOT NULL, done_at IS NOT NULL, (SELECT count(*) FROM archive.backfill_lists WHERE board_id = $1), queued
           FROM archive.backfill_boards WHERE board_id = $1",
    )
    .bind(id)
    .fetch_one(&k.owner)
    .await
    .unwrap();
    assert_eq!(result, (true, true, 0, 2), "（列表翻完, 看板完成, 存頁, 排入）");
}

/// 審查 60b：列表頁被拒絕（403）要記在看板上退避，下一步換別的看板；記滿就不再擋最後一批看板
#[tokio::test]
async fn rejected_list_pages_back_the_board_off() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let Some(k) = kit().await else { return };
    let small = board(&k, "Small", Some(5)).await;
    let other = board(&k, "Other", Some(7)).await;
    let trade = board(&k, "Trade", Some(50)).await;
    let ids = [small, other, trade];
    let last = ["trade".to_owned()];
    let srv = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", srv.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut conn, _) = srv.accept().await.unwrap();
            let mut request = [0u8; 2048];
            let _ = conn.read(&mut request).await.unwrap();
            conn.write_all(b"HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await.unwrap();
        }
    });
    let web = ptt::Client::for_test(Box::leak(url.into_boxed_str())).unwrap();
    let owner = k.owner.clone();
    let state = |id: i16| {
        let owner = owner.clone();
        async move {
            sqlx::query_as::<_, (Option<i32>, i32, bool)>("SELECT next_page, list_fails, list_retry_at > now() FROM archive.backfill_boards WHERE board_id = $1")
                .bind(id)
                .fetch_one(&owner)
                .await
                .unwrap()
        }
    };
    let b = db::next_backfill_board(&k.pool, &ids, true, 10, &last).await.unwrap().unwrap();
    let first = b.board_id;
    assert!(first == small || first == other);
    assert!(crate::backfill::read_list(&k.pool, &web, Some(b), -100).await.unwrap(), "被拒絕不是整站的錯誤：記下來、繼續");
    let (page, fails, waiting) = state(first).await;
    assert_eq!((page.is_some(), fails, waiting), (true, 1, true), "游標不動、記一次、退避中");
    let b = db::next_backfill_board(&k.pool, &ids, true, 10, &last).await.unwrap().unwrap();
    assert!(b.board_id != first && b.board_id != trade, "換另一個小板，最後一批還不能開始");
    assert!(crate::backfill::read_list(&k.pool, &web, Some(b), -100).await.unwrap());
    assert!(db::next_backfill_board(&k.pool, &ids, true, 10, &last).await.unwrap().is_none(), "兩個都在退避，最後一批仍要等");
    // 一直被拒絕到記滿：不再擋最後一批看板
    sqlx::query("UPDATE archive.backfill_boards SET list_fails = $2 WHERE board_id = ANY($1)").bind(&[small, other][..]).bind(db::STUCK_FAILS).execute(&k.owner).await.unwrap();
    let b = db::next_backfill_board(&k.pool, &ids, true, 10, &last).await.unwrap().unwrap();
    assert_eq!(b.board_id, trade);
}

/// 看板列表喚醒複查的規則（2026-12-24：冷門文章略過中間複查後，十幾二十推的文章沒人叫醒、停在 0 推）
#[tokio::test]
async fn list_counts_wake_the_right_articles() {
    let Some(k) = kit().await else { return };
    let b: i16 = sqlx::query_scalar("INSERT INTO archive.boards (name) VALUES ('Wake') RETURNING id").fetch_one(&k.owner).await.unwrap();
    // （代碼, 我們存的淨推文, 是否已爆, 上次擷取是幾小時前）
    let rows: [(&str, i32, bool, i32); 9] = [
        ("M.1700000001.A.001", 0, false, 5),   // 列表 8：越過公開門檻
        ("M.1700000002.A.002", 0, false, 5),   // 列表 3：沒過門檻、跳得不夠
        ("M.1700000003.A.003", 20, false, 5),  // 列表 31：跳了 11
        ("M.1700000004.A.004", 20, false, 5),  // 列表 24：只多 4
        ("M.1700000005.A.005", 150, true, 5),  // 列表 爆：已經爆了，同一格
        ("M.1700000006.A.006", -34, false, 5), // 列表 X3：同一格
        ("M.1700000007.A.007", -12, false, 5), // 列表 X3：不同格
        ("M.1700000008.A.008", 0, false, 1),   // 列表 3：一小時前才抓過
        ("M.1700000009.A.009", 7, false, 5),   // 列表 7：沒變
    ];
    for (pid, net, hot, hours) in rows {
        sqlx::query(
            "INSERT INTO archive.articles (board_id, ptt_id, index_title, index_author, posted_ts, state, captured_at, last_fetched_at, next_check_at, net_push, hot_at)
             VALUES ($1, $2, 't', 'a', now() - interval '1 day', 'watching', now() - interval '1 day', now() - make_interval(hours => $4), now() + interval '20 days', $3,
                     CASE WHEN $5 THEN now() END)",
        )
        .bind(b).bind(pid).bind(net).bind(hours).bind(hot)
        .execute(&k.owner).await.unwrap();
    }
    let ids: Vec<String> = rows.iter().map(|r| r.0.to_owned()).collect();
    let list = [8, 3, 31, 24, 100, -30, -30, 3, 7];
    let woken = || async {
        let v: Vec<String> = sqlx::query_scalar("SELECT right(ptt_id, 3) FROM archive.articles WHERE board_id = $1 AND next_check_at <= now() ORDER BY ptt_id").bind(b).fetch_all(&k.owner).await.unwrap();
        v
    };
    // 熱門看板快掃：越過公開門檻、跳升夠多
    assert_eq!(db::bump_from_index(&k.pool, b, &ids, &list, 100, 10, None).await.unwrap(), 2);
    assert_eq!(woken().await, ["001", "003"]);
    // 全面掃描：數字不一樣、而且三小時內沒抓過的都叫醒；同一格的、沒變的、剛抓過的不動
    assert_eq!(db::bump_from_index(&k.pool, b, &ids, &list, 100, 10, Some(3)).await.unwrap(), 3);
    assert_eq!(woken().await, ["001", "002", "003", "004", "007"]);
    assert_eq!(db::sweep_boards(&k.pool, 72).await.unwrap().iter().map(|x| x.name.clone()).collect::<Vec<_>>(), ["Wake"]);
}

/// 全面掃描一次叫醒幾千篇舊文時，一天內的文章要先複查（不然正在熱的文章推文數停在 0）
#[tokio::test]
async fn fresh_articles_are_claimed_before_an_older_backlog() {
    let Some(k) = kit().await else { return };
    let b = board(&k, "ClaimOrder", None).await;
    // (代號, 幾小時前發的, 到期多久了（分鐘）, 擷取過了嗎)
    let rows = [("M.1700000101.A.001", 100, 180, true), ("M.1700000102.A.002", 80, 120, true), ("M.1700000103.A.003", 2, 5, true), ("M.1700000104.A.004", 0, 1, false)];
    for (pid, age, due, captured) in rows {
        sqlx::query(
            "INSERT INTO archive.articles (board_id, ptt_id, index_title, index_author, posted_ts, state, captured_at, next_check_at)
             VALUES ($1, $2, $$t$$, $$a$$, now() - make_interval(hours => $3), $$watching$$, CASE WHEN $5 THEN now() END, now() - make_interval(mins => $4))",
        )
        .bind(b).bind(pid).bind(age).bind(due).bind(captured)
        .execute(&k.owner).await.unwrap();
    }
    let mut order = Vec::new();
    // 同一個測試資料庫裡可能有別的測試留下的到期文章：領到四篇自己的為止
    for _ in 0..500 {
        if order.len() == 4 { break; }
        let jobs = db::claim_due(&k.pool, 1).await.unwrap();
        order.extend(jobs.into_iter().filter(|j| j.board == "ClaimOrder").map(|j| j.ptt_id[j.ptt_id.len() - 3..].to_owned()));
    }
    assert_eq!(order, ["004", "003", "001", "002"]);
}
