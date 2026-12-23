//! 舊文冷儲存刪除的故障情境（審查 P1-06、P1-07）。需要測試資料庫，見 testkit.rs。

use super::*;
use crate::testkit::{kit, Kit};

const BOARD: &str = "Test";

fn pid(n: u32) -> String {
    // 2023-11 的文章代碼（同一個月份 → 同一段索引）
    format!("M.{}.A.{:03X}", 1_700_000_000 + n, n)
}

/// 在假儲存放一包文章（每篇一筆），資料庫記好這一包。回傳（包路徑, 這一包各篇的索引項目）
async fn make_pack(k: &Kit, ids: &[u32]) -> (String, Vec<Value>) {
    let mut p = new_pack();
    let mut entries = Vec::new();
    for &n in ids {
        let id = pid(n);
        let key = record_key(&k.ctx.name_key, BOARD, &id);
        let rec = json!({ "v": 1, "id": n, "board": BOARD, "ptt_id": id, "title": format!("文章 {n}"), "body": format!("內文 {n}") });
        let sealed = seal_json(&k.ctx.cipher, &record_aad(&key), rec.to_string().as_bytes()).unwrap();
        let at = append_record(&mut p.buf, &key, &sealed).unwrap();
        entries.push(json!({ "id": n, "p": id, "t": format!("文章 {n}"), "a": "tester", "ts": 1_700_000_000 + n, "n": 0, "c": "alive_old", "h": false,
                             "k": p.rel, "o": at.offset, "l": at.len }));
    }
    sqlx::query("INSERT INTO ops.archive_packs (remote, bytes, records) VALUES ($1, $2, $3)")
        .bind(&p.rel)
        .bind(p.buf.len() as i64)
        .bind(ids.len() as i32)
        .execute(&k.ctx.pool)
        .await
        .unwrap();
    k.dav.put(&p.rel, p.buf).unwrap();
    (p.rel, entries)
}

/// 把索引項目寫成一段索引（同一看板月份）
async fn make_segment(k: &Kit, entries: &[Value]) {
    let month = month_of(pid_time(&pid(1)).unwrap());
    let mut w = IdxWriter::new();
    w.add(&k.ctx, &k.dav, BOARD, month, entries).await.unwrap();
    w.upload(&k.ctx, &k.dav).await.unwrap();
    let mut tx = k.ctx.pool.begin().await.unwrap();
    w.insert(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
}

async fn mark_gone(k: &Kit, n: u32) {
    sqlx::query("INSERT INTO ops.archive_gone (board, ptt_id) VALUES ($1, $2)").bind(BOARD).bind(pid(n)).execute(&k.owner).await.unwrap();
}

/// 照平常的取回流程讀一篇（索引 → 包 → 解密）；回傳內文
async fn read_article(k: &Kit, n: u32) -> Result<String> {
    fetch_article(&k.ctx, &k.dav, BOARD, &pid(n)).await?;
    let v: Value = sqlx::query_scalar("SELECT data FROM ops.archive_cache WHERE kind = 'article' AND board = $1 AND key = $2")
        .bind(BOARD)
        .bind(pid(n))
        .fetch_one(&k.owner)
        .await?;
    Ok(v["body"].as_str().unwrap_or("").to_string())
}

/// 冷儲存上所有文章包裡有沒有這一篇
fn in_any_pack(k: &Kit, n: u32) -> bool {
    let key = record_key(&k.ctx.name_key, BOARD, &pid(n));
    k.files("archive/packs/").iter().any(|f| parse_pack(&k.dav.get(f).unwrap()).unwrap().iter().any(|r| r.remote == key))
}

/// 索引裡（所有段＋暫存）這一篇指到哪些包
async fn index_packs(k: &Kit, n: u32) -> Vec<String> {
    let segs: Vec<Seg> = sqlx::query(seg_sql!("ORDER BY id")).fetch_all(&k.owner).await.unwrap().iter().map(seg_row).collect();
    let mut out = Vec::new();
    for s in &segs {
        for e in load_segment(&k.ctx, &k.dav, s).await.unwrap() {
            if e["p"].as_str() == Some(pid(n).as_str()) {
                out.push(e["k"].as_str().unwrap().to_string());
            }
        }
    }
    out
}

async fn done(k: &Kit) -> i64 {
    k.count("SELECT count(*) FROM ops.archive_gone WHERE done_at IS NOT NULL").await
}

/// P1-06：原包下載回來是空的、少最後一筆、新包回讀不全 → 都中止，索引、紀錄、原包不動，存活的文章照樣讀得到
#[tokio::test]
async fn purge_aborts_on_damaged_download_or_upload() {
    let Some(k) = kit().await else { return };
    let (old, entries) = make_pack(&k, &[1, 2, 3]).await;
    make_segment(&k, &entries).await;
    mark_gone(&k, 1).await;
    let full = k.dav.get(&old).unwrap();
    let recs = parse_pack(&full).unwrap();
    let last_start = recs[2].offset as usize - 4 - recs[2].remote.len() - 2 - 4;
    assert_eq!(parse_pack(&full[..last_start]).unwrap().len(), 2, "在紀錄邊界截斷，格式本身看不出來");
    let segs_before = k.count("SELECT sum(id)::bigint FROM ops.archive_segments").await;

    for (why, short_get, short_put) in [
        ("空回應", vec![(old.clone(), 0)], vec![]),
        ("少最後一筆", vec![(old.clone(), last_start)], vec![]),
        ("新包回讀不全", vec![], vec![("archive/packs/".to_string(), 50)]),
    ] {
        {
            let mut m = k.dav.mem();
            m.short_get = short_get;
            m.short_put = short_put;
        }
        let (n, problems) = purge_gone(&k.ctx, &k.dav).await.unwrap();
        assert_eq!((n, problems.len()), (0, 1), "{why}：{problems:?}");
        assert_eq!(done(&k).await, 0, "{why}：不能標成已刪除");
        assert_eq!(k.files("archive/packs/"), [old.clone()], "{why}：不能留下新包、不能刪舊包");
        assert_eq!(k.dav.mem().files.get(&old), Some(&full), "{why}：原包內容不變");
        assert_eq!(k.count("SELECT sum(id)::bigint FROM ops.archive_segments").await, segs_before, "{why}：索引段不變");
        assert_eq!(k.count("SELECT count(*) FROM ops.archive_packs").await, 1);
        assert_eq!(k.count("SELECT count(*) FROM ops.offsite_trash").await, 0);
        assert_eq!(index_packs(&k, 1).await, [old.clone()], "{why}：待刪的那篇還查得到在哪一包");
    }
    // 恢復正常：存活的兩篇照樣讀得到，待刪的真的從冷儲存拿掉
    {
        let mut m = k.dav.mem();
        m.short_get.clear();
        m.short_put.clear();
    }
    assert_eq!(read_article(&k, 2).await.unwrap(), "內文 2");
    let (n, problems) = purge_gone(&k.ctx, &k.dav).await.unwrap();
    assert_eq!((n, problems.len()), (1, 0), "{problems:?}");
    assert!(!in_any_pack(&k, 1));
    assert!(!k.files("archive/packs/").contains(&old), "舊包刪掉");
    assert_eq!(read_article(&k, 2).await.unwrap(), "內文 2");
    assert_eq!(read_article(&k, 3).await.unwrap(), "內文 3");
    assert!(read_article(&k, 1).await.is_err());
    assert_eq!(k.count("SELECT records::bigint FROM ops.archive_packs").await, 2);
    assert_eq!(k.count("SELECT count(*) FROM ops.offsite_trash").await, 0);
}

/// P1-06：索引說某一篇在這一包、包裡卻沒有（或位置不對）→ 中止，不能當成「不用留」
#[tokio::test]
async fn purge_aborts_when_an_indexed_article_is_not_in_the_pack() {
    let Some(k) = kit().await else { return };
    let (old, mut entries) = make_pack(&k, &[1, 2]).await;
    // 索引多一篇指到這一包，但包裡沒有
    let mut ghost = entries[1].clone();
    ghost["p"] = json!(pid(9));
    ghost["id"] = json!(9);
    entries.push(ghost);
    make_segment(&k, &entries).await;
    mark_gone(&k, 1).await;
    let (n, problems) = purge_gone(&k.ctx, &k.dav).await.unwrap();
    assert_eq!(n, 0);
    assert!(problems.len() == 1 && problems[0].contains("找不到"), "{problems:?}");
    assert_eq!(k.files("archive/packs/"), [old]);
    assert_eq!(done(&k).await, 0);
    assert_eq!(read_article(&k, 2).await.unwrap(), "內文 2");
}

/// P1-07：兩包同一段索引、同一批待刪。第一包提交後中斷，第二次啟動要還找得到第二包的待刪文章
#[tokio::test]
async fn purge_resumes_after_interruption_between_packs() {
    let Some(k) = kit().await else { return };
    let (pack_a, ea) = make_pack(&k, &[1, 2]).await;
    let (pack_b, eb) = make_pack(&k, &[3, 4]).await;
    make_segment(&k, &[ea, eb].concat()).await;
    mark_gone(&k, 1).await;
    mark_gone(&k, 3).await;
    let gone_keys: HashSet<String> = [1, 3].iter().map(|n| record_key(&k.ctx.name_key, BOARD, &pid(*n))).collect();

    // 第一包重寫並提交，然後「中斷」：還沒輪到第二包，也還沒標成完成
    rewrite_pack(&k.ctx, &k.dav, &pack_a, &gone_keys).await.unwrap();
    assert!(!in_any_pack(&k, 1));
    assert!(in_any_pack(&k, 3), "第二包還沒處理");
    assert_eq!(index_packs(&k, 3).await, [pack_b.clone()], "第二包的待刪文章還留在索引裡，下一輪才找得到");
    assert!(index_packs(&k, 1).await.is_empty());
    assert_eq!(done(&k).await, 0);

    // 第二次啟動
    let (n, problems) = purge_gone(&k.ctx, &k.dav).await.unwrap();
    assert_eq!((n, problems.len()), (2, 0), "{problems:?}");
    assert!(!in_any_pack(&k, 1) && !in_any_pack(&k, 3), "兩包該清的都清掉了");
    assert!(index_packs(&k, 3).await.is_empty());
    assert_eq!(done(&k).await, 2);
    assert_eq!(read_article(&k, 2).await.unwrap(), "內文 2");
    assert_eq!(read_article(&k, 4).await.unwrap(), "內文 4");
    let files = k.files("archive/packs/");
    assert!(files.len() == 2 && !files.contains(&pack_a) && !files.contains(&pack_b), "{files:?}");
    assert_eq!(k.count("SELECT count(*) FROM ops.offsite_trash").await, 0);
}

/// P1-07：其中一包暫時下載不了 → 那一包的待刪文章不標完成，另一包照常；下一輪補上
#[tokio::test]
async fn purge_does_not_mark_done_when_its_pack_failed() {
    let Some(k) = kit().await else { return };
    let (pack_a, ea) = make_pack(&k, &[1, 2]).await;
    let (pack_b, eb) = make_pack(&k, &[3, 4]).await;
    make_segment(&k, &[ea, eb].concat()).await;
    mark_gone(&k, 1).await;
    mark_gone(&k, 3).await;
    k.dav.mem().fail = vec![("get", pack_b.clone(), 1)];
    let (n, problems) = purge_gone(&k.ctx, &k.dav).await.unwrap();
    assert_eq!((n, problems.len()), (1, 1), "{problems:?}");
    assert!(!in_any_pack(&k, 1) && in_any_pack(&k, 3));
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM ops.archive_gone WHERE done_at IS NULL AND ptt_id = $1").bind(pid(3)).fetch_one(&k.owner).await.unwrap();
    assert_eq!(left, 1, "第二包的待刪文章不能標成完成");
    assert_eq!(index_packs(&k, 3).await, [pack_b.clone()]);
    assert!(!k.files("archive/packs/").contains(&pack_a));

    let (n, problems) = purge_gone(&k.ctx, &k.dav).await.unwrap();
    assert_eq!((n, problems.len()), (1, 0), "{problems:?}");
    assert!(!in_any_pack(&k, 3));
    assert_eq!(done(&k).await, 2);
    assert_eq!(read_article(&k, 2).await.unwrap(), "內文 2");
    assert_eq!(read_article(&k, 4).await.unwrap(), "內文 4");
}

/// P1-07：遠端刪除舊包暫時失敗 → 留在待刪清單，重試到刪掉為止；這段期間資料照樣讀得到
#[tokio::test]
async fn old_archive_pack_delete_is_retried() {
    let Some(k) = kit().await else { return };
    let (old, entries) = make_pack(&k, &[1, 2]).await;
    make_segment(&k, &entries).await;
    mark_gone(&k, 1).await;
    k.dav.mem().fail = vec![("delete", old.clone(), 2)];
    let (n, problems) = purge_gone(&k.ctx, &k.dav).await.unwrap();
    assert_eq!((n, problems.len()), (1, 0), "{problems:?}");
    assert!(k.files("archive/packs/").contains(&old), "刪除失敗，舊檔還在冷儲存上");
    assert_eq!(k.count("SELECT count(*) FROM ops.offsite_trash WHERE attempts = 1 AND last_error IS NOT NULL").await, 1);
    assert_eq!(read_article(&k, 2).await.unwrap(), "內文 2");
    for left in [1, 0] {
        sqlx::query("UPDATE ops.offsite_trash SET next_try = now()").execute(&k.owner).await.unwrap();
        crate::packs::sweep_trash(&k.ctx, &k.dav).await.unwrap();
        assert_eq!(k.count("SELECT count(*) FROM ops.offsite_trash").await, left);
    }
    assert!(!k.files("archive/packs/").contains(&old));
    assert!(!in_any_pack(&k, 1));
    assert_eq!(read_article(&k, 2).await.unwrap(), "內文 2");
}

/// 還在暫存（沒寫成索引段）的項目也一樣處理
#[tokio::test]
async fn purge_handles_pending_entries() {
    let Some(k) = kit().await else { return };
    let (old, entries) = make_pack(&k, &[1, 2]).await;
    let month = month_of(pid_time(&pid(1)).unwrap());
    for e in &entries {
        sqlx::query("INSERT INTO ops.archive_pending (board, month, ptt_id, entry) VALUES ($1, $2, $3, $4)")
            .bind(BOARD)
            .bind(month)
            .bind(e["p"].as_str().unwrap())
            .bind(e)
            .execute(&k.ctx.pool)
            .await
            .unwrap();
    }
    mark_gone(&k, 1).await;
    let (n, problems) = purge_gone(&k.ctx, &k.dav).await.unwrap();
    assert_eq!((n, problems.len()), (1, 0), "{problems:?}");
    assert_eq!(k.count("SELECT count(*) FROM ops.archive_pending").await, 1);
    assert!(!in_any_pack(&k, 1) && !k.files("archive/packs/").contains(&old));
    assert_eq!(read_article(&k, 2).await.unwrap(), "內文 2");
}

// ---------- 第 4 輪 B、D：搬移時的競態、重建索引、月份快取、離線解開 ----------

/// 在資料庫放一篇可以搬走的文章（2023-11 發文、兩小時前擷取、沒有排複查）。回傳文章 id
async fn add_article(k: &Kit, n: u32, body: &str) -> i64 {
    sqlx::query("INSERT INTO archive.boards (name) VALUES ($1) ON CONFLICT DO NOTHING").bind(BOARD).execute(&k.owner).await.unwrap();
    sqlx::query_scalar(
        "INSERT INTO archive.articles (board_id, ptt_id, index_title, index_author, title, author, posted_ts, captured_at, last_fetched_at, state, latest_body)
         VALUES ((SELECT id FROM archive.boards WHERE name = $1), $2, $3, 'tester', $3, 'tester', to_timestamp($4), now() - interval '2 hours',
                 now() - interval '2 hours', 'public', $5) RETURNING id",
    )
    .bind(BOARD)
    .bind(pid(n))
    .bind(format!("文章 {n}"))
    .bind((1_700_000_000 + n) as f64)
    .bind(body)
    .fetch_one(&k.owner)
    .await
    .unwrap()
}

async fn articles_left(k: &Kit) -> i64 {
    k.count("SELECT count(*) FROM archive.articles").await
}

#[tokio::test]
async fn evict_moves_articles_and_they_stay_readable() {
    let Some(k) = kit().await else { return };
    add_article(&k, 1, "第一篇").await;
    add_article(&k, 2, "第二篇").await;
    assert_eq!(evict_batch(&k.ctx, &k.dav, 30).await.unwrap(), 2);
    assert_eq!(articles_left(&k).await, 0);
    assert_eq!(read_article(&k, 1).await.unwrap(), "第一篇");
    assert_eq!(read_article(&k, 2).await.unwrap(), "第二篇");
    assert_eq!(k.count("SELECT count(*) FROM ops.offsite_trash").await, 0, "提交後新包不在待刪清單");
    assert_eq!(k.files("archive/packs/").len(), 1);
}

/// P1-09：打包上傳之後、提交之前，文章被改了內文／重新排了複查／被刪掉 → 整批不提交，伺服器上的資料不動
#[tokio::test]
async fn evict_does_not_delete_articles_changed_during_upload() {
    let Some(k) = kit().await else { return };
    for (why, change) in [
        ("內文更新", "UPDATE archive.articles SET latest_body = '新版內文', latest_seq = latest_seq + 1 WHERE ptt_id = $1"),
        ("重新排入複查", "UPDATE archive.articles SET next_check_at = now() WHERE ptt_id = $1"),
        ("狀態改成撤下", "UPDATE archive.articles SET state = 'taken_down' WHERE ptt_id = $1"),
        ("被刪掉", "DELETE FROM archive.articles WHERE ptt_id = $1"),
    ] {
        sqlx::query("TRUNCATE archive.articles CASCADE").execute(&k.owner).await.unwrap();
        add_article(&k, 1, "第一篇").await;
        let id2 = add_article(&k, 2, "舊版內文").await;
        // 第一個工作：讀內容、打包、上傳完（還沒提交）
        let ev = evict_prepare(&k.ctx, &k.dav, 30, &[]).await.unwrap().unwrap();
        assert_eq!(k.files("archive/packs/").len(), 1, "{why}");
        // 第二個工作在這個間隙改了第 2 篇
        sqlx::query(change).bind(pid(2)).execute(&k.owner).await.unwrap();
        let before = articles_left(&k).await;
        // 提交：發現衝突
        let res = evict_commit(&k.ctx, &k.dav, 30, ev).await.unwrap();
        assert_eq!(res, Err(vec![id2]), "{why}");
        assert_eq!(articles_left(&k).await, before, "{why}：一篇都不能刪");
        assert_eq!(k.count("SELECT count(*) FROM ops.archive_packs").await, 0, "{why}");
        assert_eq!(k.count("SELECT count(*) FROM ops.archive_pending").await, 0, "{why}：舊內容不能列進索引");
        assert!(k.files("archive/packs/").is_empty(), "{why}：剛上傳的包要刪掉");
        assert_eq!(k.count("SELECT count(*) FROM ops.offsite_trash").await, 0, "{why}");
    }
    // 內文更新的情況接著重做：搬走的是新版
    sqlx::query("TRUNCATE archive.articles CASCADE").execute(&k.owner).await.unwrap();
    add_article(&k, 1, "第一篇").await;
    add_article(&k, 2, "舊版內文").await;
    let ev = evict_prepare(&k.ctx, &k.dav, 30, &[]).await.unwrap().unwrap();
    sqlx::query("UPDATE archive.articles SET latest_body = '新版內文' WHERE ptt_id = $1").bind(pid(2)).execute(&k.owner).await.unwrap();
    assert!(evict_commit(&k.ctx, &k.dav, 30, ev).await.unwrap().is_err());
    assert_eq!(evict_batch(&k.ctx, &k.dav, 30).await.unwrap(), 2);
    assert_eq!(read_article(&k, 2).await.unwrap(), "新版內文");
    assert_eq!(read_article(&k, 1).await.unwrap(), "第一篇");
    assert_eq!(articles_left(&k).await, 0);
}

/// 複查 04g 的重現案例：暫存包在提交前被清理程序收走 → 提交要中止，不能刪掉伺服器上的文章
#[tokio::test]
async fn evict_aborts_when_its_staging_pack_was_swept() {
    let Some(k) = kit().await else { return };
    add_article(&k, 1, "test").await;
    let ev = evict_prepare(&k.ctx, &k.dav, 30, &[]).await.unwrap().unwrap();
    sqlx::query("UPDATE ops.offsite_trash SET next_try = now()").execute(&k.owner).await.unwrap();
    assert_eq!(crate::packs::sweep_trash(&k.ctx, &k.dav).await.unwrap(), 1);
    assert!(k.files("archive/packs/").is_empty(), "暫存包已被清掉");
    let err = evict_commit(&k.ctx, &k.dav, 30, ev).await.unwrap_err();
    assert!(format!("{err:#}").contains("已經被清理程序收走"), "{err:#}");
    assert_eq!(articles_left(&k).await, 1, "文章還在伺服器上");
    assert_eq!(k.count("SELECT count(*) FROM ops.archive_packs").await, 0);
    assert_eq!(k.count("SELECT count(*) FROM ops.archive_pending").await, 0);
    // 下一輪重新搬，一切正常
    assert_eq!(evict_batch(&k.ctx, &k.dav, 30).await.unwrap(), 1);
    assert_eq!(read_article(&k, 1).await.unwrap(), "test");
}

/// 清理先拿到那一筆、還沒刪完檔，提交這時才進來：提交要等清理結束，然後中止（順序一）
#[tokio::test]
async fn evict_waits_for_a_sweeper_that_claimed_first() {
    let Some(k) = kit().await else { return };
    add_article(&k, 1, "test").await;
    let ev = evict_prepare(&k.ctx, &k.dav, 30, &[]).await.unwrap().unwrap();
    let rel = k.files("archive/packs/")[0].clone();
    // 清理程序：和 drop_trashed 的第 1 步一樣先鎖住那一筆（這裡用另一條連線扮演，停在認領提交之前）
    let mut sweeper = k.owner.begin().await.unwrap();
    let claimed: Option<String> = sqlx::query_scalar("SELECT remote FROM ops.offsite_trash WHERE remote = $1 FOR UPDATE SKIP LOCKED").bind(&rel).fetch_optional(&mut *sweeper).await.unwrap();
    assert_eq!(claimed.as_deref(), Some(rel.as_str()));
    let commit = evict_commit(&k.ctx, &k.dav, 30, ev);
    tokio::pin!(commit);
    assert!(tokio::time::timeout(std::time::Duration::from_millis(400), &mut commit).await.is_err(), "清理還拿著那一筆時，提交要等，不能先刪文章");
    assert_eq!(articles_left(&k).await, 1);
    // 清理認領並提交（之後才會去刪檔）：提交那邊這時就該中止了，不用等檔案真的被刪
    sqlx::query("UPDATE ops.offsite_trash SET claimed_at = now() WHERE remote = $1").bind(&rel).execute(&mut *sweeper).await.unwrap();
    sweeper.commit().await.unwrap();
    let err = commit.await.unwrap_err();
    assert!(format!("{err:#}").contains("已經被清理程序收走"), "{err:#}");
    assert_eq!(articles_left(&k).await, 1, "兩份都還在的只有伺服器上這一份：不能刪");
    assert_eq!(k.count("SELECT count(*) FROM ops.archive_packs").await, 0);
}

/// 複查 04k 的重現案例：清理把遠端的檔刪掉了，但接著銷紀錄的資料庫操作失敗 → 那個包不能再被提交拿去用
#[tokio::test]
async fn evict_aborts_after_remote_delete_then_db_failure() {
    let Some(k) = kit().await else { return };
    add_article(&k, 1, "test").await;
    let ev = evict_prepare(&k.ctx, &k.dav, 30, &[]).await.unwrap().unwrap();
    sqlx::query("UPDATE ops.offsite_trash SET next_try = now()").execute(&k.owner).await.unwrap();
    sqlx::raw_sql(
        "CREATE FUNCTION ops.review_stop() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'DB fault'; END $$;
         CREATE TRIGGER review_fault BEFORE DELETE ON ops.offsite_trash FOR EACH ROW EXECUTE FUNCTION ops.review_stop();",
    )
    .execute(&k.owner)
    .await
    .unwrap();
    let sweep = crate::packs::sweep_trash(&k.ctx, &k.dav).await;
    sqlx::raw_sql("DROP TRIGGER review_fault ON ops.offsite_trash; DROP FUNCTION ops.review_stop();").execute(&k.owner).await.unwrap();
    assert!(sweep.is_err());
    assert!(k.files("archive/packs/").is_empty(), "遠端的檔已經刪掉");
    assert_eq!(k.count("SELECT count(*) FROM ops.offsite_trash WHERE claimed_at IS NOT NULL").await, 1, "紀錄還在，而且是已認領");
    let res = evict_commit(&k.ctx, &k.dav, 30, ev).await;
    assert!(res.is_err(), "{res:?}");
    assert!(articles_left(&k).await > 0 || read_article(&k, 1).await.is_ok(), "both copies gone: {res:?}");
    assert_eq!(articles_left(&k).await, 1);
    assert_eq!(k.count("SELECT count(*) FROM ops.archive_packs").await, 0);
    // 之後的清理把留下的紀錄銷掉；文章下一輪重新搬
    sqlx::query("UPDATE ops.offsite_trash SET next_try = now()").execute(&k.owner).await.unwrap();
    assert_eq!(crate::packs::sweep_trash(&k.ctx, &k.dav).await.unwrap(), 1);
    assert_eq!(k.count("SELECT count(*) FROM ops.offsite_trash").await, 0);
    assert_eq!(evict_batch(&k.ctx, &k.dav, 30).await.unwrap(), 1);
    assert_eq!(read_article(&k, 1).await.unwrap(), "test");
}

/// 遠端刪除其實生效了，但回應失敗（逾時）→ 清理以為沒刪成；那個包一樣不能再被提交拿去用，之後重試把紀錄銷掉
#[tokio::test]
async fn evict_aborts_after_remote_delete_took_effect_but_reported_failure() {
    let Some(k) = kit().await else { return };
    add_article(&k, 1, "test").await;
    let ev = evict_prepare(&k.ctx, &k.dav, 30, &[]).await.unwrap().unwrap();
    let rel = k.files("archive/packs/")[0].clone();
    sqlx::query("UPDATE ops.offsite_trash SET next_try = now()").execute(&k.owner).await.unwrap();
    k.dav.mem().delete_then_fail = vec![(rel.clone(), 1)];
    assert_eq!(crate::packs::sweep_trash(&k.ctx, &k.dav).await.unwrap(), 0, "清理看到的是失敗");
    assert!(k.files("archive/packs/").is_empty(), "但檔案其實已經沒了");
    assert_eq!(k.count("SELECT count(*) FROM ops.offsite_trash WHERE claimed_at IS NOT NULL AND attempts = 1 AND next_try > now()").await, 1);
    let res = evict_commit(&k.ctx, &k.dav, 30, ev).await;
    assert!(format!("{res:?}").contains("已經被清理程序收走"), "{res:?}");
    assert_eq!(articles_left(&k).await, 1, "文章還在伺服器上");
    // 重試：檔案本來就不在了，算成功，紀錄銷掉
    sqlx::query("UPDATE ops.offsite_trash SET next_try = now()").execute(&k.owner).await.unwrap();
    assert_eq!(crate::packs::sweep_trash(&k.ctx, &k.dav).await.unwrap(), 1);
    assert_eq!(k.count("SELECT count(*) FROM ops.offsite_trash").await, 0);
}

/// 認領之後、還沒去刪檔就中斷（程序當掉）：檔案還在，但已認領的包一樣不能提交；之後的清理會把它刪掉
#[tokio::test]
async fn a_claimed_staging_pack_is_never_committed_even_if_the_file_still_exists() {
    let Some(k) = kit().await else { return };
    add_article(&k, 1, "test").await;
    let ev = evict_prepare(&k.ctx, &k.dav, 30, &[]).await.unwrap().unwrap();
    let rel = k.files("archive/packs/")[0].clone();
    sqlx::query("UPDATE ops.offsite_trash SET claimed_at = now(), next_try = now()").execute(&k.owner).await.unwrap();
    assert!(evict_commit(&k.ctx, &k.dav, 30, ev).await.is_err());
    assert_eq!(articles_left(&k).await, 1);
    assert_eq!(k.files("archive/packs/"), [rel]);
    assert_eq!(crate::packs::sweep_trash(&k.ctx, &k.dav).await.unwrap(), 1);
    assert!(k.files("archive/packs/").is_empty());
}

/// 提交先拿到那一筆、還沒提交完，清理這時掃到同一個到期的路徑：清理要跳過，不能刪檔（順序二）
#[tokio::test]
async fn sweeper_skips_a_staging_pack_that_a_commit_holds() {
    let Some(k) = kit().await else { return };
    add_article(&k, 1, "test").await;
    let ev = evict_prepare(&k.ctx, &k.dav, 30, &[]).await.unwrap().unwrap();
    let rel = k.files("archive/packs/")[0].clone();
    // 已經到期（例如上傳花了很久）
    sqlx::query("UPDATE ops.offsite_trash SET next_try = now() - interval '1 minute'").execute(&k.owner).await.unwrap();
    // 提交進行中：和 evict_commit 的第一步一樣，在交易裡把那一筆刪掉（還沒提交）
    let mut committing = k.owner.begin().await.unwrap();
    let mine: Option<String> = sqlx::query_scalar("DELETE FROM ops.offsite_trash WHERE remote = $1 RETURNING remote").bind(&rel).fetch_optional(&mut *committing).await.unwrap();
    assert!(mine.is_some());
    // 清理這時跑：挑得到這個到期的路徑，但鎖不到那一筆 → 跳過，檔案還在
    assert_eq!(crate::packs::sweep_trash(&k.ctx, &k.dav).await.unwrap(), 0);
    assert!(!crate::packs::drop_trashed(&k.ctx, &k.dav, &rel, false).await.unwrap());
    assert_eq!(k.files("archive/packs/"), [rel.clone()], "提交拿著的包不能被刪");
    committing.rollback().await.unwrap();
    // 真的提交：成功，之後清理也不會動到它（紀錄已經不在）
    assert_eq!(evict_commit(&k.ctx, &k.dav, 30, ev).await.unwrap(), Ok(1));
    assert_eq!(crate::packs::sweep_trash(&k.ctx, &k.dav).await.unwrap(), 0);
    assert_eq!(k.files("archive/packs/"), [rel]);
    assert_eq!(read_article(&k, 1).await.unwrap(), "test");
    assert_eq!(articles_left(&k).await, 0);
}

/// P1-09：提交的交易鎖住文章之後，另一個交易要改它得等到提交完（改不到已經搬走的那一版之外的東西）
#[tokio::test]
async fn evict_commit_locks_articles_against_concurrent_writers() {
    let Some(k) = kit().await else { return };
    let id = add_article(&k, 1, "第一篇").await;
    // 另一個交易先改了文章、還沒提交：evict_lock 要等它
    let mut other = k.owner.begin().await.unwrap();
    sqlx::query("UPDATE archive.articles SET latest_body = '改到一半' WHERE id = $1").bind(id).execute(&mut *other).await.unwrap();
    let ev = evict_prepare(&k.ctx, &k.dav, 30, &[]).await.unwrap().unwrap();
    let (ctx, dav) = (&k.ctx, &k.dav);
    let commit = evict_commit(ctx, dav, 30, ev);
    tokio::pin!(commit);
    let early = tokio::time::timeout(std::time::Duration::from_millis(400), &mut commit).await;
    assert!(early.is_err(), "另一個交易還沒結束時，提交要等著，不能先刪");
    other.commit().await.unwrap();
    // 對方提交後：內容變了 → 衝突，不刪
    assert_eq!(commit.await.unwrap(), Err(vec![id]));
    assert_eq!(articles_left(&k).await, 1);
}

/// P2-19：先查過（月份索引在快取裡），之後同一個月又搬進一篇 → 快取作廢，重新取回後搜得到新的那篇
#[tokio::test]
async fn month_cache_is_invalidated_when_articles_arrive_later() {
    let Some(k) = kit().await else { return };
    let month = month_of(pid_time(&pid(1)).unwrap());
    add_article(&k, 1, "第一篇").await;
    assert_eq!(evict_batch(&k.ctx, &k.dav, 30).await.unwrap(), 1);
    fetch_index_year(&k.ctx, &k.dav, BOARD, "2023").await.unwrap();
    assert_eq!(k.count("SELECT jsonb_array_length(data)::bigint FROM ops.archive_cache WHERE kind = 'month' AND key = '2023-11'").await, 1);

    // 一個比較慢的取回工作：這時候讀了索引（只有第一篇），還沒寫進快取
    let stale_rev = {
        let mut c = k.ctx.pool.acquire().await.unwrap();
        month_rev(&mut c, BOARD, month).await.unwrap()
    };
    let stale = Value::Array(month_entries(&k.ctx, &k.dav, BOARD, month).await.unwrap());

    add_article(&k, 2, "第二篇").await;
    assert_eq!(evict_batch(&k.ctx, &k.dav, 30).await.unwrap(), 1);
    assert_eq!(k.count("SELECT count(*) FROM ops.archive_cache WHERE kind = 'month'").await, 0, "同月有新文章：舊快取作廢（會員端會重新排取回）");

    // 慢的那個工作現在才要寫：版本已經變了，不能把少一篇的舊內容寫回去
    assert!(!cache_month_put(&k.ctx, BOARD, month, &stale_rev, &stale).await.unwrap());
    assert_eq!(k.count("SELECT count(*) FROM ops.archive_cache WHERE kind = 'month'").await, 0);

    // 重新取回：兩篇都在，不用清整個快取
    fetch_index_year(&k.ctx, &k.dav, BOARD, "2023").await.unwrap();
    let titles: Value = sqlx::query_scalar("SELECT data FROM ops.archive_cache WHERE kind = 'month' AND key = '2023-11'").fetch_one(&k.owner).await.unwrap();
    let mut t: Vec<&str> = titles.as_array().unwrap().iter().map(|e| e["t"].as_str().unwrap()).collect();
    t.sort();
    assert_eq!(t, ["文章 1", "文章 2"]);
}

/// P1-10：重建索引進行中（另一個程序持有鎖）→ 搬移與寫索引都不提交；鎖放掉後照常
#[tokio::test]
async fn writers_wait_while_index_rebuild_holds_the_lock() {
    let Some(k) = kit().await else { return };
    add_article(&k, 1, "第一篇").await;
    assert_eq!(evict_batch(&k.ctx, &k.dav, 30).await.unwrap(), 1);
    // 「另一個程序」：獨立的連線拿獨占鎖
    let mut rebuild = k.owner.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock($1)").bind(INDEX_LOCK).execute(&mut *rebuild).await.unwrap();
    assert!(rebuild_running(&k.ctx).await.unwrap());

    add_article(&k, 2, "第二篇").await;
    let err = evict_batch(&k.ctx, &k.dav, 30).await.unwrap_err();
    assert!(format!("{err:#}").contains("索引重建進行中"), "{err:#}");
    assert_eq!(articles_left(&k).await, 1, "沒搬走，文章還在伺服器上");
    assert_eq!(k.count("SELECT count(*) FROM ops.archive_packs").await, 1);
    assert_eq!(k.count("SELECT count(*) FROM ops.archive_pending").await, 1);
    assert_eq!(k.count("SELECT count(*) FROM ops.offsite_trash WHERE next_try > now()").await, 1, "上傳了沒提交的包記在待刪清單");
    let err = flush_pending(&k.ctx, &k.dav, true).await.unwrap_err();
    assert!(format!("{err:#}").contains("索引重建進行中"), "{err:#}");
    assert_eq!(k.count("SELECT count(*) FROM ops.archive_segments").await, 0);

    sqlx::query("SELECT pg_advisory_unlock($1)").bind(INDEX_LOCK).execute(&mut *rebuild).await.unwrap();
    assert!(!rebuild_running(&k.ctx).await.unwrap());
    assert_eq!(evict_batch(&k.ctx, &k.dav, 30).await.unwrap(), 1);
    assert_eq!(read_article(&k, 2).await.unwrap(), "第二篇");
    // 沒提交的那一包到期後被清掉
    sqlx::query("UPDATE ops.offsite_trash SET next_try = now()").execute(&k.owner).await.unwrap();
    assert_eq!(crate::packs::sweep_trash(&k.ctx, &k.dav).await.unwrap(), 1);
    assert_eq!(k.files("archive/packs/").len(), 2);
}

/// P1-10：重建掃描之後才出現新的包與暫存項目（例如沒拿鎖的舊版程式）→ 重建不提交，新項目保留；重跑才成功
#[tokio::test]
async fn rebuild_keeps_entries_added_after_its_scan() {
    let Some(k) = kit().await else { return };
    add_article(&k, 1, "第一篇").await;
    add_article(&k, 2, "第二篇").await;
    assert_eq!(evict_batch(&k.ctx, &k.dav, 30).await.unwrap(), 2);
    assert!(flush_pending(&k.ctx, &k.dav, true).await.unwrap() > 0);

    let idx_files = k.files("archive/idx/");
    // 工作一：重建讀完清單、掃完包、寫好新索引（還沒提交）
    let scan = rebuild_scan(&k.ctx, &k.dav, false).await.unwrap();
    // 工作二：這時候搬進一篇新的（新的包＋暫存索引項目）
    add_article(&k, 3, "第三篇").await;
    assert_eq!(evict_batch(&k.ctx, &k.dav, 30).await.unwrap(), 1);
    let segs = k.count("SELECT count(*) FROM ops.archive_segments").await;

    let err = rebuild_commit(&k.ctx, &k.dav, scan).await.unwrap_err();
    assert!(format!("{err:#}").contains("有變動"), "{err:#}");
    assert_eq!(k.count("SELECT count(*) FROM ops.archive_pending").await, 1, "新文章的暫存索引項目還在");
    assert_eq!(k.count("SELECT count(*) FROM ops.archive_segments").await, segs, "原本的索引段沒動");
    assert_eq!(k.files("archive/idx/"), idx_files, "沒有留下沒人用的新索引包");
    assert_eq!(read_article(&k, 3).await.unwrap(), "第三篇");

    // 重跑：三篇都在新的索引裡
    let scan = rebuild_scan(&k.ctx, &k.dav, false).await.unwrap();
    let (packs, _, _, _) = rebuild_commit(&k.ctx, &k.dav, scan).await.unwrap();
    assert_eq!(packs, 2);
    assert_eq!(k.count("SELECT count(*) FROM ops.archive_pending").await, 0);
    for (n, body) in [(1, "第一篇"), (2, "第二篇"), (3, "第三篇")] {
        assert_eq!(read_article(&k, n).await.unwrap(), body);
    }
}

#[tokio::test]
async fn rebuild_checks_all_packs_without_replacing_indexes_if_any_are_missing() {
    let Some(k) = kit().await else { return };
    let (first, entries) = make_pack(&k, &[1]).await;
    let (second, _) = make_pack(&k, &[2]).await;
    let (third, _) = make_pack(&k, &[3]).await;
    make_segment(&k, &entries).await;
    let old = k.files("archive/idx/");
    {
        let mut m = k.dav.mem();
        m.files.remove(&first);
        m.files.remove(&second);
        m.fail.push(("get", third, 1));
    }
    let err = match rebuild_scan(&k.ctx, &k.dav, false).await {
        Err(err) => err,
        Ok(_) => panic!("缺少文章包時不能重建"),
    };
    assert!(err.to_string().contains("有 3 個文章包無法讀取"));
    assert_eq!(k.files("archive/idx/"), old);
    assert_eq!(k.count("SELECT count(*) FROM ops.archive_segments").await, 1);
}

#[tokio::test]
async fn partial_rebuild_preserves_indexes_for_missing_packs() {
    let Some(k) = kit().await else { return };
    let (missing, old_items) = make_pack(&k, &[1]).await;
    make_segment(&k, &old_items).await;
    make_pack(&k, &[2]).await;
    k.dav.mem().files.remove(&missing);
    let scan = rebuild_scan(&k.ctx, &k.dav, true).await.unwrap();
    assert_eq!(scan.unreadable, vec![missing.clone()]);
    rebuild_commit(&k.ctx, &k.dav, scan).await.unwrap();
    assert_eq!(index_packs(&k, 1).await, vec![missing]);
    assert_eq!(read_article(&k, 2).await.unwrap(), "內文 2");
}

#[tokio::test]
async fn partial_rebuild_rejects_a_pack_cut_at_a_record_boundary() {
    let Some(k) = kit().await else { return };
    let (short, old_items) = make_pack(&k, &[1, 2]).await;
    make_segment(&k, &old_items).await;
    make_pack(&k, &[3]).await;
    let bytes = k.dav.get(&short).unwrap();
    let records = parse_pack(&bytes).unwrap();
    let first_len = records[0].offset as usize + records[0].len as usize;
    assert_eq!(parse_pack(&bytes[..first_len]).unwrap().len(), 1);
    k.dav.mem().short_get.push((short.clone(), first_len));

    let scan = rebuild_scan(&k.ctx, &k.dav, true).await.unwrap();
    assert_eq!(scan.unreadable, vec![short.clone()]);
    rebuild_commit(&k.ctx, &k.dav, scan).await.unwrap();
    assert_eq!(index_packs(&k, 1).await, vec![short.clone()]);
    assert_eq!(index_packs(&k, 2).await, vec![short]);
    assert_eq!(read_article(&k, 3).await.unwrap(), "內文 3");
}

const REBUILD_LOAD_ROWS: u64 = 1_205_832;
const REBUILD_LOAD_BATCH: u64 = 2000;

fn generate_large_pack(rel: &str) -> Option<Vec<u8>> {
    let batch = rel.strip_prefix("archive/packs/synthetic-")?.parse::<u64>().ok()?;
    let cipher = crate::Cipher::from_key(&[7u8; 32]).ok()?;
    let mut buf = Vec::new();
    for n in batch * REBUILD_LOAD_BATCH..((batch + 1) * REBUILD_LOAD_BATCH).min(REBUILD_LOAD_ROWS) {
        let id = format!("M.{}.A.001", 1_700_000_000 + n);
        let key = record_key(&[9u8; 32], BOARD, &id);
        let v = json!({
            "id": n, "board": BOARD, "ptt_id": id, "title": "合成文章標題".repeat(8),
            "author": "fixture", "net_push": 23, "body": "合成文章內容".repeat(20), "state": "public",
        });
        let b = seal_json(&cipher, &record_aad(&key), &serde_json::to_vec(&v).ok()?).ok()?;
        append_record(&mut buf, &key, &b).ok()?;
    }
    Some(buf)
}

#[tokio::test]
#[ignore = "大資料量測：使用隔離資料庫與合成文章包，預計需數分鐘"]
async fn rebuild_over_a_million_archive_entries() {
    let Some(k) = kit().await else { return };
    let batches = REBUILD_LOAD_ROWS.div_ceil(REBUILD_LOAD_BATCH);
    sqlx::query(
        "INSERT INTO ops.archive_packs(remote, bytes, records)
         SELECT 'archive/packs/synthetic-' || i, 1, least($2, $3 - i * $2)::int
           FROM generate_series(0::bigint, $1::bigint - 1) i",
    ).bind(batches as i64).bind(REBUILD_LOAD_BATCH as i64).bind(REBUILD_LOAD_ROWS as i64)
        .execute(&k.ctx.pool).await.unwrap();
    k.dav.mem().generate = Some(generate_large_pack);
    let scan = rebuild_scan(&k.ctx, &k.dav, false).await.unwrap();
    assert_eq!(scan.w.segs.iter().map(|s| u64::try_from(s.entries).unwrap()).sum::<u64>(), REBUILD_LOAD_ROWS);
    rebuild_commit(&k.ctx, &k.dav, scan).await.unwrap();
    assert_eq!(k.count("SELECT sum(entries)::bigint FROM ops.archive_segments").await, REBUILD_LOAD_ROWS as i64);
}

/// P2-31：離線解開——給 archive 根目錄或它底下的 packs 結果一樣；idx 裡的索引包不當成文章；空的要講清楚
#[test]
fn offline_decrypt_accepts_root_or_packs_dir() {
    let cipher = Cipher::from_key(&[7u8; 32]).unwrap();
    let name_key = [9u8; 32];
    let root = std::env::temp_dir().join(format!("pintt-decrypt-{}-{}", std::process::id(), salt()));
    let (packs, idx) = (root.join("packs/2023/11"), root.join("idx/2023/11"));
    std::fs::create_dir_all(&packs).unwrap();
    std::fs::create_dir_all(&idx).unwrap();
    let mut buf = Vec::new();
    for n in [1u32, 2] {
        let key = record_key(&name_key, BOARD, &pid(n));
        let rec = json!({ "id": n, "board": BOARD, "ptt_id": pid(n), "body": format!("內文 {n}") });
        append_record(&mut buf, &key, &seal_json(&cipher, &record_aad(&key), rec.to_string().as_bytes()).unwrap()).unwrap();
    }
    std::fs::write(packs.join("a.pack"), &buf).unwrap();
    // 索引包：同樣的外層格式，但裡面是索引段（用途不同的 AAD），當成文章會解不開
    let mut ibuf = Vec::new();
    let name = seg_name(&name_key, BOARD, month_of(pid_time(&pid(1)).unwrap()));
    append_record(&mut ibuf, &name, &seal_json(&cipher, &seg_aad2(&name), b"[]").unwrap()).unwrap();
    std::fs::write(idx.join("i.pack"), &ibuf).unwrap();

    let run = |dir: &Path| {
        let mut out = Vec::new();
        decrypt_archive_to(&cipher, dir, &mut out).map(|c| (c, String::from_utf8(out).unwrap()))
    };
    let (count_root, from_root) = run(&root).unwrap();
    let (count_packs, from_packs) = run(&root.join("packs")).unwrap();
    assert_eq!((count_root, count_packs), ((1, 2), (1, 2)));
    assert_eq!(from_root, from_packs, "兩種入口輸出一樣");
    assert_eq!(from_root.lines().count(), 2);
    assert!(from_root.contains("內文 1") && from_root.contains("內文 2"));
    // 只有索引包、或空的資料夾：明確說找不到文章包
    let only_idx = std::env::temp_dir().join(format!("pintt-decrypt-idx-{}-{}", std::process::id(), salt()));
    std::fs::create_dir_all(only_idx.join("idx/2023")).unwrap();
    std::fs::write(only_idx.join("idx/2023/i.pack"), &ibuf).unwrap();
    for dir in [&only_idx, &only_idx.join("idx/2023").parent().unwrap().join("2023-empty")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    assert!(format!("{:#}", run(&only_idx).unwrap_err()).contains("找不到文章包"));
    assert!(format!("{:#}", run(&only_idx.join("idx/2023-empty")).unwrap_err()).contains("找不到文章包"));
    assert!(run(&root.join("nope")).is_err());
    std::fs::remove_dir_all(&root).unwrap();
    std::fs::remove_dir_all(&only_idx).unwrap();
}

#[tokio::test]
async fn zero_keep_days_only_archives_backfilled_articles() {
    let Some(k) = kit().await else { return };
    let ordinary = add_article(&k, 1, "一般文章").await;
    let backfill = add_article(&k, 2, "回填舊文").await;
    sqlx::query(
        "UPDATE archive.articles SET posted_ts = now() - interval '31 days',
             backfill_at = CASE WHEN id = $1 THEN now() ELSE NULL END WHERE id = ANY($2)",
    )
    .bind(backfill)
    .bind(vec![ordinary, backfill])
    .execute(&k.owner)
    .await
    .unwrap();

    for (keep, expected) in [(0, vec![backfill]), (30, vec![ordinary, backfill])] {
        assert_eq!(candidates(&k.ctx, keep, &[]).await.unwrap(), expected);
        assert_eq!(ready_count(&k.ctx, keep).await.unwrap().0, expected.len() as i64);
        let mut conn = k.ctx.pool.acquire().await.unwrap();
        assert_eq!(
            still_eligible(&mut conn, keep, &[ordinary, backfill]).await.unwrap(),
            expected.into_iter().collect(),
        );
    }

    assert_eq!(evict_batch(&k.ctx, &k.dav, 0).await.unwrap(), 1);
    assert_eq!(articles_left(&k).await, 1);
    assert_eq!(evict_batch(&k.ctx, &k.dav, 30).await.unwrap(), 1);
    assert_eq!(articles_left(&k).await, 0);
}
