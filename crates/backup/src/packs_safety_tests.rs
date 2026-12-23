//! 圖片冷儲存的故障情境（審查 P1-05、P1-06、P2-17）。需要測試資料庫，見 testkit.rs。

use super::*;
use crate::testkit::{kit, Kit};
use chrono::{Duration, Utc};

/// 在假儲存放一包圖，資料庫記好。回傳（包 id, 包路徑）。gone = 各張的 gone_at（相對現在的秒數，None = 沒刪）
async fn make_pack(k: &Kit, images: &[(&str, &[u8], Option<i64>)]) -> (i64, String) {
    let mut buf = Vec::new();
    let mut recs = Vec::new();
    for (key, bytes, _) in images {
        let remote = remote_name(&k.ctx.name_key, key);
        let sealed = seal_image(&k.ctx.cipher, &remote, key, bytes).unwrap();
        recs.push(append_record(&mut buf, &remote, &sealed).unwrap());
    }
    let rel = pack_name();
    let id: i64 = sqlx::query_scalar("INSERT INTO ops.image_packs (remote, bytes, records) VALUES ($1, $2, $3) RETURNING id")
        .bind(&rel)
        .bind(buf.len() as i64)
        .bind(recs.len() as i32)
        .fetch_one(&k.owner)
        .await
        .unwrap();
    k.dav.put(&rel, buf).unwrap();
    for ((key, _, gone), r) in images.iter().zip(&recs) {
        sqlx::query(
            "INSERT INTO ops.offsite_images (storage_key, remote, bytes, pack_id, pack_offset, pack_len, gone_at)
             VALUES ($1, $2, $3, $4, $5, $6, now() + make_interval(secs => $7::double precision))",
        )
        .bind(key)
        .bind(&r.remote)
        .bind(r.len as i32)
        .bind(id)
        .bind(r.offset as i64)
        .bind(r.len as i32)
        .bind(gone.map(|g| g as f64))
        .execute(&k.owner)
        .await
        .unwrap();
    }
    (id, rel)
}

/// 從冷儲存把一張圖讀回來解開（照資料庫記的位置）
async fn read_back(k: &Kit, key: &str) -> Vec<u8> {
    let r = sqlx::query("SELECT o.remote, p.remote, o.pack_offset, o.pack_len FROM ops.offsite_images o JOIN ops.image_packs p ON p.id = o.pack_id WHERE o.storage_key = $1")
        .bind(key)
        .fetch_one(&k.owner)
        .await
        .unwrap();
    let (remote, pack, off, len): (String, String, i64, i32) = (r.get(0), r.get(1), r.get(2), r.get(3));
    let sealed = k.dav.get_range(&pack, off as u64, len as u64).unwrap();
    let (got_key, bytes) = open_image(&k.ctx.cipher, &remote, &sealed).unwrap();
    assert_eq!(got_key, key);
    bytes
}

const DAY: i64 = 86400;

#[test]
fn expiry_uses_one_cutoff_and_is_strict() {
    let cutoff = Utc::now();
    assert!(!expired(None, cutoff), "沒刪的不算過期");
    assert!(!expired(Some(cutoff), cutoff), "剛好等於截止時間的還不算過期");
    assert!(!expired(Some(cutoff + Duration::milliseconds(1)), cutoff));
    assert!(expired(Some(cutoff - Duration::milliseconds(1)), cutoff));
}

#[test]
fn rebuild_rejects_short_or_empty_packs() {
    let mut buf = Vec::new();
    append_record(&mut buf, "aa", b"one").unwrap();
    append_record(&mut buf, "bb", b"two").unwrap();
    let last = append_record(&mut buf, "cc", b"three").unwrap();
    let expect = Some((buf.len() as u64, 3));
    let ok = rebuild_pack(&buf, expect, |r| r != "aa").unwrap();
    assert_eq!(ok.kept.iter().map(|r| r.remote.as_str()).collect::<Vec<_>>(), ["bb", "cc"]);
    assert_eq!(ok.old.len(), 3);
    assert_eq!(parse_pack(&ok.buf).unwrap().len(), 2);
    // 空回應：parse_pack 本身會成功（0 筆），要靠長度擋下來
    assert!(parse_pack(&[]).unwrap().is_empty());
    assert!(rebuild_pack(&[], expect, |_| true).is_err());
    // 剛好在紀錄邊界少了最後一筆：parse_pack 也會成功（2 筆）
    let cut = last.offset as usize - 4 - 2 - 4 - 2;
    assert_eq!(parse_pack(&buf[..cut]).unwrap().len(), 2);
    assert!(rebuild_pack(&buf[..cut], expect, |_| true).is_err());
    // 沒有長度可比時，至少筆數要對
    assert!(rebuild_pack(&buf[..cut], Some((cut as u64, 3)), |_| true).is_err());
}

#[test]
fn retry_backs_off_and_expires() {
    let t0 = Utc::now();
    let mut r = Retry::default();
    r.failed("a", t0);
    assert_eq!(r.waiting(t0 + Duration::minutes(9)), ["a"]);
    assert!(r.waiting(t0 + Duration::minutes(10)).is_empty(), "10 分鐘後可以再試");
    // 連續失敗：10、20、40…分鐘，最長 6 小時
    let waits: Vec<i64> = (1..=9).map(|n| Retry::wait(n).num_minutes()).collect();
    assert_eq!(waits, [10, 20, 40, 80, 160, 320, 360, 360, 360]);
    r.succeeded("a");
    assert!(r.waiting(t0).is_empty());
    r.failed("b", t0);
    r.prune(t0 + Duration::days(3));
    assert!(r.map.is_empty(), "很久沒再失敗的忘掉");
}

/// P1-05：同一包裡 A 已過寬限期、B 剛標記、C 正常 → 只拿掉 A；B 留著而且標記還在
#[tokio::test]
async fn compact_keeps_images_still_in_grace() {
    let Some(k) = kit().await else { return };
    let (old_id, old_rel) = make_pack(&k, &[("aa/a.webp", b"AAAA", Some(-8 * DAY)), ("bb/b.webp", b"BBBBBB", Some(-60)), ("cc/c.webp", b"CC", None)]).await;
    assert_eq!(compact_one(&k.ctx, &k.dav).await.unwrap(), Compact::Done);

    assert_eq!(k.count("SELECT count(*) FROM ops.offsite_images WHERE storage_key = 'aa/a.webp'").await, 0, "過期的 A 拿掉");
    assert_eq!(k.count("SELECT count(*) FROM ops.offsite_images WHERE storage_key = 'bb/b.webp' AND gone_at IS NOT NULL").await, 1, "B 留著，標記也留著");
    assert_eq!(k.count("SELECT count(*) FROM ops.offsite_images WHERE storage_key = 'cc/c.webp' AND gone_at IS NULL").await, 1);
    assert_eq!(read_back(&k, "bb/b.webp").await, b"BBBBBB");
    assert_eq!(read_back(&k, "cc/c.webp").await, b"CC");
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM ops.image_packs WHERE id = $1").bind(old_id).fetch_one(&k.owner).await.unwrap(), 0);
    assert_eq!(k.count("SELECT count(*) FROM ops.image_packs WHERE records = 2").await, 1);
    let files = k.files("images/packs/");
    assert_eq!(files.len(), 1, "舊包刪掉、只剩新包：{files:?}");
    assert_ne!(files[0], old_rel);
    let new = k.dav.get(&files[0]).unwrap();
    let a_remote = remote_name(&k.ctx.name_key, "aa/a.webp");
    assert!(parse_pack(&new).unwrap().iter().all(|r| r.remote != a_remote), "新包裡沒有 A");
    assert_eq!(k.count("SELECT count(*) FROM ops.offsite_trash").await, 0);
    // B 還沒到期：不會再重寫
    assert_eq!(compact_one(&k.ctx, &k.dav).await.unwrap(), Compact::Idle);
}

/// P1-05 邊界：差一分鐘才滿寬限期的不算（整包不動）
#[tokio::test]
async fn compact_ignores_almost_expired() {
    let Some(k) = kit().await else { return };
    let (_, old_rel) = make_pack(&k, &[("aa/a.webp", b"AAAA", Some(-7 * DAY + 60)), ("cc/c.webp", b"CC", None)]).await;
    assert_eq!(compact_one(&k.ctx, &k.dav).await.unwrap(), Compact::Idle);
    assert_eq!(k.files("images/packs/"), [old_rel]);
    assert_eq!(k.count("SELECT count(*) FROM ops.offsite_images").await, 2);
}

/// P1-06：下載回來是空的、少最後一筆、新包回讀不全 → 都中止，資料庫與原包不動；恢復正常後才重寫
#[tokio::test]
async fn compact_aborts_on_damaged_download_or_upload() {
    let Some(k) = kit().await else { return };
    let (old_id, old_rel) = make_pack(&k, &[("aa/a.webp", b"AAAA", Some(-8 * DAY)), ("bb/b.webp", b"BBBBBB", None), ("cc/c.webp", b"CCCCCCCC", None)]).await;
    let full = k.dav.get(&old_rel).unwrap();
    let recs = parse_pack(&full).unwrap();
    let last_start = recs[2].offset as usize - 4 - recs[2].remote.len() - 2 - 4;
    assert_eq!(parse_pack(&full[..last_start]).unwrap().len(), 2, "在紀錄邊界截斷，格式本身看不出來");

    for (why, set) in [
        ("空回應", Box::new(|m: &mut crate::webdav::Mem, old: &str| m.short_get = vec![(old.to_string(), 0)]) as Box<dyn Fn(&mut crate::webdav::Mem, &str)>),
        ("少最後一筆", Box::new(move |m: &mut crate::webdav::Mem, old: &str| m.short_get = vec![(old.to_string(), last_start)])),
        ("新包回讀不全", Box::new(|m: &mut crate::webdav::Mem, _: &str| m.short_put = vec![("images/packs/".to_string(), 40)])),
    ] {
        {
            let mut m = k.dav.mem();
            m.short_get.clear();
            m.short_put.clear();
            set(&mut m, &old_rel);
        }
        sqlx::query("UPDATE ops.image_packs SET compact_failed_at = NULL").execute(&k.owner).await.unwrap();
        let res = compact_one(&k.ctx, &k.dav).await.unwrap();
        assert!(matches!(res, Compact::Failed(_)), "{why}：{res:?}");
        assert_eq!(k.files("images/packs/"), [old_rel.clone()], "{why}：不能留下新包、不能刪舊包");
        assert_eq!(k.dav.mem().files.get(&old_rel), Some(&full), "{why}：原包內容不變");
        assert_eq!(k.count("SELECT count(*) FROM ops.offsite_images").await, 3, "{why}：三筆都還在");
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM ops.offsite_images WHERE pack_id = $1").bind(old_id).fetch_one(&k.owner).await.unwrap(), 3, "{why}：仍指向原包");
        assert_eq!(k.count("SELECT count(*) FROM ops.image_packs WHERE compact_failed_at IS NOT NULL AND compact_error IS NOT NULL").await, 1, "{why}：記下失敗");
        assert_eq!(k.count("SELECT count(*) FROM ops.offsite_trash").await, 0);
        // 剛失敗的包不會馬上再試（不卡住後面的工作）
        assert_eq!(compact_one(&k.ctx, &k.dav).await.unwrap(), Compact::Idle, "{why}");
    }
    // 恢復正常（到了重試時間）
    {
        let mut m = k.dav.mem();
        m.short_get.clear();
        m.short_put.clear();
    }
    sqlx::query("UPDATE ops.image_packs SET compact_failed_at = now() - interval '7 hours'").execute(&k.owner).await.unwrap();
    assert_eq!(compact_one(&k.ctx, &k.dav).await.unwrap(), Compact::Done);
    assert_eq!(read_back(&k, "bb/b.webp").await, b"BBBBBB");
    assert_eq!(read_back(&k, "cc/c.webp").await, b"CCCCCCCC");
    assert_eq!(k.count("SELECT count(*) FROM ops.offsite_images").await, 2);
    assert!(!k.files("images/packs/").contains(&old_rel));
}

/// P1-06：資料庫說該留的圖，包裡卻沒有（長度筆數剛好都對也一樣）→ 中止
#[tokio::test]
async fn compact_aborts_when_a_live_image_is_not_in_the_pack() {
    let Some(k) = kit().await else { return };
    let (old_id, old_rel) = make_pack(&k, &[("aa/a.webp", b"AAAA", Some(-8 * DAY)), ("bb/b.webp", b"BBBBBB", None)]).await;
    // 另一張圖的紀錄指到這一包，但包裡沒有它
    sqlx::query("INSERT INTO ops.offsite_images (storage_key, remote, bytes, pack_id, pack_offset, pack_len) VALUES ('zz/z.webp', $1, 4, $2, 0, 4)")
        .bind(remote_name(&k.ctx.name_key, "zz/z.webp"))
        .bind(old_id)
        .execute(&k.owner)
        .await
        .unwrap();
    let res = compact_one(&k.ctx, &k.dav).await.unwrap();
    assert!(matches!(&res, Compact::Failed(m) if m.contains("應該保留")), "{res:?}");
    assert_eq!(k.files("images/packs/"), [old_rel]);
    assert_eq!(k.count("SELECT count(*) FROM ops.offsite_images").await, 3);
}

/// 換掉的舊包刪除失敗：留在待刪清單，之後重試到刪掉為止
#[tokio::test]
async fn old_pack_delete_is_retried() {
    let Some(k) = kit().await else { return };
    let (_, old_rel) = make_pack(&k, &[("aa/a.webp", b"AAAA", Some(-8 * DAY)), ("bb/b.webp", b"BBBBBB", None)]).await;
    k.dav.mem().fail = vec![("delete", old_rel.clone(), 2)];
    assert_eq!(compact_one(&k.ctx, &k.dav).await.unwrap(), Compact::Done);
    assert!(k.files("images/packs/").contains(&old_rel), "刪除失敗，舊檔還在");
    assert_eq!(k.count("SELECT count(*) FROM ops.offsite_trash WHERE attempts = 1 AND last_error IS NOT NULL AND next_try > now()").await, 1);
    assert_eq!(sweep_trash(&k.ctx, &k.dav).await.unwrap(), 0, "還沒到重試時間");
    sqlx::query("UPDATE ops.offsite_trash SET next_try = now()").execute(&k.owner).await.unwrap();
    assert_eq!(sweep_trash(&k.ctx, &k.dav).await.unwrap(), 0, "第二次還是失敗");
    assert_eq!(k.count("SELECT count(*) FROM ops.offsite_trash WHERE attempts = 2").await, 1);
    sqlx::query("UPDATE ops.offsite_trash SET next_try = now()").execute(&k.owner).await.unwrap();
    assert_eq!(sweep_trash(&k.ctx, &k.dav).await.unwrap(), 1);
    assert!(!k.files("images/packs/").contains(&old_rel));
    assert_eq!(k.count("SELECT count(*) FROM ops.offsite_trash").await, 0);
    assert_eq!(read_back(&k, "bb/b.webp").await, b"BBBBBB");
}

async fn add_image(k: &Kit, n: u8, key: &str, bytes: Option<&[u8]>) {
    sqlx::query(
        "INSERT INTO archive.images (sha256, mime, width, height, bytes, original_bytes, compressed, storage, storage_key, created_at)
         VALUES ($1, 'image/webp', 1, 1, 8, 8, false, 'local', $2, now() - interval '7 hours')",
    )
    .bind(vec![n; 32])
    .bind(key)
    .execute(&k.owner)
    .await
    .unwrap();
    if let Some(b) = bytes {
        let p = k.ctx.images_dir.join(key);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b).unwrap();
    }
}

/// P2-17：來源暫時讀不到的圖不算「已備份」；來源恢復後不用重新啟動就會補上
#[tokio::test]
async fn unreadable_images_are_retried_without_restart() {
    let Some(k) = kit().await else { return };
    add_image(&k, 1, "11/good.webp", Some(b"GOOD")).await;
    add_image(&k, 2, "22/late.webp", None).await;
    let mut retry = Retry::default();
    let t0 = Utc::now();

    let p = pack_images(&k.ctx, &k.dav, &mut retry, t0).await.unwrap();
    assert_eq!(p, Packed { images: 1, more: false, unreadable: 1 }, "讀得到的那張照常打包");
    assert_eq!(read_back(&k, "11/good.webp").await, b"GOOD");
    assert!(crate::offsite_message(p.more, p.unreadable).contains("讀不到"), "狀態不能說全部備份好了");

    // 還在等重試：仍然算一張沒備份
    let p = pack_images(&k.ctx, &k.dav, &mut retry, t0 + Duration::minutes(1)).await.unwrap();
    assert_eq!(p, Packed { images: 0, more: false, unreadable: 1 });

    // 來源恢復。還沒到重試時間時先不動，到了就補上——同一個 Retry、沒有重新啟動
    std::fs::create_dir_all(k.ctx.images_dir.join("22")).unwrap();
    std::fs::write(k.ctx.images_dir.join("22/late.webp"), b"LATE!").unwrap();
    let p = pack_images(&k.ctx, &k.dav, &mut retry, t0 + Duration::minutes(5)).await.unwrap();
    assert_eq!(p, Packed { images: 0, more: false, unreadable: 1 });
    let p = pack_images(&k.ctx, &k.dav, &mut retry, t0 + Duration::minutes(11)).await.unwrap();
    assert_eq!(p, Packed { images: 1, more: false, unreadable: 0 });
    assert_eq!(read_back(&k, "22/late.webp").await, b"LATE!");
    assert_eq!(crate::offsite_message(false, 0), "圖片已全部備份（未滿一包的會在 6 小時內上傳）");
    assert!(retry.map.is_empty());
}

/// P2-17：連續讀不到時等待時間拉長，但一直會再試
#[tokio::test]
async fn unreadable_images_keep_being_retried() {
    let Some(k) = kit().await else { return };
    add_image(&k, 3, "33/never.webp", None).await;
    let mut retry = Retry::default();
    let t0 = Utc::now();
    let mut t = t0;
    for wait in [10, 20, 40] {
        let p = pack_images(&k.ctx, &k.dav, &mut retry, t).await.unwrap();
        assert_eq!(p, Packed { images: 0, more: false, unreadable: 1 });
        assert_eq!(retry.waiting(t + Duration::minutes(wait - 1)), ["33/never.webp"]);
        assert!(retry.waiting(t + Duration::minutes(wait)).is_empty());
        t += Duration::minutes(wait);
    }
}
