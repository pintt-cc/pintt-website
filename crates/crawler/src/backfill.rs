//! 補舊文：讀 pttweb.cc 的看板列表由新往舊，把開站前的文章補進來（包括 PTT 上已經回收或刪除的）。
//! 文章分兩個來源抓（0050 的 backfill_src，讀列表時決定）：
//! - **pttweb**：獨立的背景工作（`run`），自己的連線與節流（backfill.pttweb_gap_ms）。
//!   每一步一個請求，依序：只能從 pttweb 抓的（列表標已刪文／已回收）→ 等 PTT 超過 3 天的 →
//!   兩邊都可以的不多時替下一個看板往舊讀一頁列表（各看板輪流）→ 兩邊都可以的（舊的先）。
//! - **PTT 本站**：爬蟲主迴圈沒有到期工作時才做一步（`ptt_step`），和平常的爬取共用同一個連線與節流，
//!   有正事立刻讓出。先抓推文多的（pttweb 會截斷推文，只有 PTT 有完整版），再抓兩邊都可以的（新的先）。
//!   PTT 上已經不在 → 改由 pttweb 抓。
//! - pttweb 的文章頁轉成 PTT 格式交給原本的解析器（見 pttweb.rs）。
//!   - 推文被截斷（只有前後各約 40 則）而 PTT 上還在：改排給 PTT；等太久才由 pttweb 先存部分推文，標 pushes_partial。
//!   - 「已回收」= PTT 過期 → 已刪除：過期；「已刪文」= 作者或板主刪除 → 已刪除：原因不明（只有有權限的會員看得到）。
//!   - 來源（pttweb／ptt）記在 source，只在後台顯示。
//! - 補回的文章只抓一次、直接定案（db::record_fetch 依 backfill_at 處理），公開站不顯示。
//!   不抓文章圖片與連結預覽的縮圖（imager 依 backfill_at 略過）；連結預覽的文字與縮網址照做。
//! - 開站後才發的文章一律略過（平常的爬取已經抓過；搬到冷儲存的不能被當成新文章重抓，見 db::backfill_page）。
//! - 補回的文章抓完後由備份服務整篇搬到冷儲存（archive.rs），伺服器上不留。
//! - 資料庫超過 backfill.max_db_gb 就暫停。

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use pintt_common::settings::{self, Settings};
use tracing::{debug, info, warn};

use crate::{crypto, db, moptt, ptt, pttweb, schedule};

/// 「Gossiping, c_chat ,Stock」→ 合法的看板名稱（去重、保留順序）；「*」= 所有已收錄的看板
pub fn board_names(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in s.split([',', '，', ' ', '\n']).map(str::trim).filter(|n| !n.is_empty()) {
        if (n == "*" || ptt::valid_board(n)) && !out.iter().any(|o| o.eq_ignore_ascii_case(n)) {
            out.push(n.to_string());
        }
    }
    out
}

pub async fn run(
    pool: sqlx::PgPool,
    cipher: Arc<crypto::Cipher>,
    live: settings::Live,
) -> Result<()> {
    let web = ptt::Client::with_base(ptt::PTTWEB_BASE)?;
    let mut key = String::new();
    let mut ids: Vec<i16> = Vec::new();
    let mut ids_at: Option<Instant> = None;
    let mut size_at: Option<Instant> = None;
    let mut too_big = false;
    tokio::time::sleep(Duration::from_secs(30)).await;
    loop {
        let s = live.get();
        if !s.bool("backfill.enabled") {
            tokio::time::sleep(Duration::from_secs(60)).await;
            continue;
        }
        web.set_gap_ms(s.int("backfill.pttweb_gap_ms") as u64);
        // 硬碟保護：每 10 分鐘看一次資料庫大小
        if size_at.is_none_or(|t| t.elapsed() > Duration::from_secs(600)) {
            size_at = Some(Instant::now());
            let gb = db::db_size_bytes(&pool).await? as f64 / 1e9;
            let limit = s.int("backfill.max_db_gb") as f64;
            let was = too_big;
            too_big = gb > limit;
            if too_big && !was {
                warn!(gb = format!("{gb:.1}"), limit, "資料庫超過上限，暫停補舊文");
            } else if was && !too_big {
                info!("資料庫低於上限，繼續補舊文");
            }
        }
        if too_big {
            tokio::time::sleep(Duration::from_secs(600)).await;
            continue;
        }
        // 看板清單：設定改了、或每小時（「*」時新收錄的看板也加進來）
        let names = board_names(s.text("backfill.boards"));
        let k = names.join(",");
        if k != key || ids_at.is_none_or(|t| t.elapsed() > Duration::from_secs(3600)) {
            ids = db::backfill_boards_ensure(&pool, &names).await?;
            key = k;
            ids_at = Some(Instant::now());
        }
        let policy = schedule::Policy::from_settings(&s);
        let did = match step(&pool, &web, &cipher, &policy, &ids, &s).await {
            Ok(d) => d,
            Err(e) => {
                warn!(error = %e, "補舊文失敗");
                tokio::time::sleep(Duration::from_secs(30)).await;
                true
            }
        };
        if !did {
            // 沒有 pttweb 能做的（都補完了，或剩下的在等 PTT）：等一下再看
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    }
}

/// 推文數達這個門檻的文章，pttweb 多半會截斷推文：排給 PTT / moptt / ptt.best 抓完整版
const PTT_NREC: i32 = 30;
/// 待補文章少於這個數，pttweb 才再讀列表（四來源並行時留足高推文緩衝）
const SHARED_BUFFER: i64 = 5000;
/// 單一外部來源（moptt / ptt.best）本機略過快取上限，避免對查無資料的文章重複空轉
const MISS_CACHE_CAP: usize = 4096;

#[derive(Default)]
struct MissCache {
    set: HashSet<i64>,
    order: VecDeque<i64>,
}

impl MissCache {
    fn push(&mut self, id: i64) {
        if self.set.insert(id) {
            self.order.push_back(id);
            while self.order.len() > MISS_CACHE_CAP {
                if let Some(old) = self.order.pop_front() {
                    self.set.remove(&old);
                }
            }
        }
    }

    fn as_vec(&self) -> Vec<i64> {
        self.order.iter().copied().collect()
    }
}

/// 檢查資料庫大小是否超過上限（每 10 分鐘查一次）。
async fn check_db_limit(
    pool: &sqlx::PgPool,
    s: &Settings,
    size_at: &mut Option<Instant>,
    too_big: &mut bool,
    tag: &str,
) -> Result<bool> {
    if size_at.is_none_or(|t| t.elapsed() > Duration::from_secs(600)) {
        *size_at = Some(Instant::now());
        let gb = db::db_size_bytes(pool).await? as f64 / 1e9;
        let limit = s.int("backfill.max_db_gb") as f64;
        let was = *too_big;
        *too_big = gb > limit;
        if *too_big && !was {
            warn!(source = tag, gb = format!("{gb:.1}"), limit, "資料庫超過上限，暫停補舊文");
        } else if was && !*too_big {
            info!(source = tag, "資料庫低於上限，繼續補舊文");
        }
    }
    Ok(*too_big)
}

/// pttweb 的一步（一個請求）。回傳 false = 沒事可做。
async fn step(
    pool: &sqlx::PgPool,
    web: &ptt::Client,
    cipher: &crypto::Cipher,
    policy: &schedule::Policy,
    ids: &[i16],
    s: &Settings,
) -> Result<bool> {
    for lane in [db::Lane::PttwebOnly, db::Lane::PttwebStale] {
        if let Some(job) = db::claim_backfill(pool, lane).await? {
            fetch_pttweb(pool, web, cipher, policy, job, lane == db::Lane::PttwebOnly).await?;
            return Ok(true);
        }
    }
    if db::backfill_shared_pending(pool).await? < SHARED_BUFFER && read_list(pool, web, ids, s).await? {
        return Ok(true);
    }
    if let Some(job) = db::claim_backfill(pool, db::Lane::PttwebShared).await? {
        fetch_pttweb(pool, web, cipher, policy, job, true).await?;
        return Ok(true);
    }
    Ok(false)
}

/// 依目前階段決定這篇列表文章要不要排入。
/// - Full（第 1 階段小板／非分階段）：依 min_push（-100 = 全部）
/// - HighOnly（第 2 階段大板）：只收 nrec >= stage2_min_push
/// - Complement（第 3 階段大板補集）：只收 nrec < stage2_min_push（含無推文數）且 >= min_push，與第 2 階段完全互斥
fn accept_entry(stage: db::BoardStage, nrec: Option<i32>, min_push: i32, stage2_min_push: i32) -> bool {
    match stage {
        db::BoardStage::Full => nrec.is_none_or(|n| n >= min_push),
        db::BoardStage::HighOnly => nrec.is_some_and(|n| n >= stage2_min_push.max(min_push)),
        db::BoardStage::Complement => nrec.is_none_or(|n| n < stage2_min_push && n >= min_push),
    }
}

/// 替下一個看板往舊讀一頁 pttweb 列表、排入。回傳 false = 所有看板都翻完了。
async fn read_list(pool: &sqlx::PgPool, web: &ptt::Client, ids: &[i16], s: &Settings) -> Result<bool> {
    let staged = s.bool("backfill.staged");
    let small_max = s.int("backfill.small_board_max") as i32;
    let stage2_min = s.int("backfill.stage2_min_push") as i32;
    let Some(b) = db::next_backfill_board(pool, ids, staged, small_max).await? else { return Ok(false) };
    if !ptt::valid_board(&b.name) {
        db::backfill_page(pool, b.board_id, &[], None, db::BoardStage::Full).await?;
        return Ok(true);
    }
    let page = match web.get(&pttweb::list_path(&b.name, b.next_page.map(i64::from))).await? {
        ptt::Fetched::Ok(html) => pttweb::parse_list(&html, &b.name),
        // 第一頁就 404：pttweb 沒有這個看板
        ptt::Fetched::NotFound if b.next_page.is_none() => {
            db::backfill_page(pool, b.board_id, &[], None, db::BoardStage::Full).await?;
            warn!(board = %b.name, "補舊文：pttweb 沒有這個看板，略過");
            return Ok(true);
        }
        // 翻到一半才 404：不是「沒有這個看板」，保留游標稍後再試
        ptt::Fetched::NotFound => {
            let wait = db::backfill_list_failed(pool, b.board_id).await?;
            warn!(board = %b.name, page = ?b.next_page, wait_minutes = wait, "補舊文：列表頁回 404，保留游標稍後再試");
            return Ok(true);
        }
    };
    // 下一頁：能證實往舊還有、或證實已經是最舊一頁才往下走；看不出來的（空白、錯誤頁、版型變了、下一頁指回原頁）
    // 不能當成翻完，游標留在原地退避重試
    let next = match pttweb::older(&page, b.next_page.map(i64::from)) {
        pttweb::Older::Next(n) => Some(n),
        pttweb::Older::End => None,
        pttweb::Older::Unknown(why) => {
            let wait = db::backfill_list_failed(pool, b.board_id).await?;
            warn!(board = %b.name, page = ?b.next_page, why, wait_minutes = wait, "補舊文：列表頁判斷不出下一頁，保留游標稍後再試");
            return Ok(true);
        }
    };
    let min = s.int("backfill.min_push") as i32;
    let picks: Vec<db::Pick> = page
        .entries
        .iter()
        .filter(|e| accept_entry(b.stage, e.nrec, min, stage2_min))
        .filter_map(|e| {
            ptt::id_timestamp(&e.ptt_id).map(|t| db::Pick {
                ptt_id: e.ptt_id.clone(),
                title: e.title.clone(),
                author: e.author.clone(),
                posted: t,
                nrec: e.nrec,
                src: route(e),
            })
        })
        .collect();
    let queued = db::backfill_page(pool, b.board_id, &picks, next, b.stage).await?;
    if next.is_none() {
        match b.stage {
            db::BoardStage::HighOnly => {
                info!(board = %b.name, stage = "2_high", "補舊文：第 2 階段高推文已翻完，待第 3 階段補齊剩餘文章");
            }
            db::BoardStage::Full => {
                info!(board = %b.name, stage = "1_small", "補舊文：小板全部翻完");
            }
            db::BoardStage::Complement => {
                info!(board = %b.name, stage = "3_rest", "補舊文：第 3 階段全部翻完");
            }
        }
    } else if queued > 0 && next.is_some_and(|n| n % 25_000 == 0) {
        info!(board = %b.name, stage = ?b.stage, n = ?next, queued, "補舊文：讀完一頁列表");
    }
    Ok(true)
}

/// 列表上的一篇由誰抓
fn route(e: &pttweb::ListEntry) -> &'static str {
    if e.deleted || e.recycled {
        "pttweb"
    } else if e.nrec.is_some_and(|n| n >= PTT_NREC) {
        "ptt"
    } else {
        "any"
    }
}

/// 從 pttweb 抓一篇。`final_` = 推文被截斷也直接存（PTT 上沒有，或已經等 PTT 太久）；
/// 否則截斷而 PTT 上還在的改排給 PTT。
async fn fetch_pttweb(
    pool: &sqlx::PgPool,
    web: &ptt::Client,
    cipher: &crypto::Cipher,
    policy: &schedule::Policy,
    job: db::Job,
    final_: bool,
) -> Result<()> {
    if !ptt::valid_board(&job.board) {
        return db::backfill_retry(pool, job.id, None).await;
    }
    let html = match web.get(&pttweb::article_path(&job.board, &job.ptt_id)).await? {
        ptt::Fetched::Ok(h) => h,
        ptt::Fetched::NotFound => return db::backfill_retry(pool, job.id, None).await,
    };
    let conv = match pttweb::convert_article(&html, &job.board) {
        Ok(c) => c,
        Err(e) => {
            warn!(board = %job.board, id = %job.ptt_id, error = %e, "補舊文：pttweb 頁面解析失敗，明天再試");
            return db::backfill_retry(pool, job.id, Some(chrono::Duration::days(1))).await;
        }
    };
    // 推文被截斷、PTT 上應該還在：交給 PTT 抓完整版（爬蟲空閒時）
    if conv.truncated && !conv.deleted && !conv.recycled && !final_ {
        return db::backfill_reroute(pool, job.id, "ptt").await;
    }
    let art = match ptt::parse_article(&conv.html) {
        Ok(a) => a,
        Err(e) => {
            warn!(board = %job.board, id = %job.ptt_id, error = %e, "補舊文：轉換後解析失敗，明天再試");
            return db::backfill_retry(pool, job.id, Some(chrono::Duration::days(1))).await;
        }
    };
    let mark = db::Mark { source: "pttweb", partial: conv.truncated, recycled: conv.recycled, deleted: conv.deleted };
    db::record_fetch(pool, cipher, policy, &job, &art, Some(mark)).await?;
    info!(board = %job.board, id = %job.ptt_id, pushes = art.pushes.len(), source = "pttweb",
          partial = conv.truncated, deleted = conv.deleted, recycled = conv.recycled, "補舊文完成");
    Ok(())
}

/// PTT 的一步：爬蟲主迴圈沒有到期工作時呼叫（共用對 PTT 的連線與節流）。回傳 true = 送出了一個請求。
pub async fn ptt_step(
    pool: &sqlx::PgPool,
    client: &ptt::Client,
    cipher: &crypto::Cipher,
    policy: &schedule::Policy,
    s: &Settings,
) -> Result<bool> {
    if !s.bool("backfill.enabled") {
        return Ok(false);
    }
    let Some(job) = db::claim_backfill(pool, db::Lane::Ptt).await? else { return Ok(false) };
    if !ptt::valid_board(&job.board) {
        db::backfill_retry(pool, job.id, None).await?;
        return Ok(false);
    }
    match client.get(&ptt::article_path(&job.board, &job.ptt_id)).await? {
        ptt::Fetched::Ok(h) => match ptt::parse_article(&h) {
            Ok(art) => {
                let mark = db::Mark { source: "ptt", partial: false, recycled: false, deleted: false };
                db::record_fetch(pool, cipher, policy, &job, &art, Some(mark)).await?;
                info!(board = %job.board, id = %job.ptt_id, pushes = art.pushes.len(), source = "ptt", "補舊文完成");
            }
            Err(e) => {
                warn!(board = %job.board, id = %job.ptt_id, error = %e, "補舊文：PTT 頁面解析失敗，改由 pttweb 抓");
                db::backfill_reroute(pool, job.id, "pttweb").await?;
            }
        },
        // 讀列表之後才被刪或回收：改由 pttweb 抓（它會標出是哪一種）
        ptt::Fetched::NotFound => db::backfill_reroute(pool, job.id, "pttweb").await?,
    }
    Ok(true)
}

/// moptt.tw 背景補舊文迴圈（全年代 7 天前以上的歷史主力，完整保留推文與推文 IP，不抓圖片）。
pub async fn run_moptt(
    pool: sqlx::PgPool,
    cipher: Arc<crypto::Cipher>,
    live: settings::Live,
) -> Result<()> {
    let client = ptt::Client::with_base(ptt::MOPTT_BASE)?;
    let mut size_at: Option<Instant> = None;
    let mut too_big = false;
    let mut missed = MissCache::default();
    tokio::time::sleep(Duration::from_secs(35)).await;
    loop {
        let s = live.get();
        if !s.bool("backfill.enabled") || !s.bool("backfill.moptt_enabled") {
            tokio::time::sleep(Duration::from_secs(60)).await;
            continue;
        }
        client.set_gap_ms(s.int("backfill.moptt_gap_ms") as u64);
        match check_db_limit(&pool, &s, &mut size_at, &mut too_big, "moptt").await {
            Ok(true) => {
                tokio::time::sleep(Duration::from_secs(600)).await;
                continue;
            }
            Err(e) => {
                warn!(error = %e, "補舊文（moptt）查詢資料庫大小失敗");
                tokio::time::sleep(Duration::from_secs(30)).await;
                continue;
            }
            Ok(false) => {}
        }
        let policy = schedule::Policy::from_settings(&s);
        let skip = missed.as_vec();
        let claimed = match db::claim_backfill_skip(&pool, db::Lane::Moptt, &skip).await {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, "補舊文（moptt）領取工作失敗");
                tokio::time::sleep(Duration::from_secs(30)).await;
                continue;
            }
        };
        let Some((job, index_nrec)) = claimed else {
            tokio::time::sleep(Duration::from_secs(60)).await;
            continue;
        };
        if !ptt::valid_board(&job.board) {
            let _ = db::backfill_retry(&pool, job.id, None).await;
            continue;
        }
        match client.get(&moptt::article_path(&job.board, &job.ptt_id)).await {
            Ok(ptt::Fetched::Ok(html)) => {
                let parsed = moptt::convert_article(&html, &job.board)
                    .and_then(|ptt_html| ptt::parse_article(&ptt_html));
                match parsed {
                    Ok(art) if !(art.pushes.is_empty() && index_nrec.unwrap_or(0) >= 5) => {
                        let mark = db::Mark { source: "moptt", partial: false, recycled: false, deleted: false };
                        if let Err(e) = db::record_fetch(&pool, &cipher, &policy, &job, &art, Some(mark)).await {
                            warn!(board = %job.board, id = %job.ptt_id, error = %e, "補舊文（moptt）寫入失敗");
                            tokio::time::sleep(Duration::from_secs(15)).await;
                            continue;
                        }
                        info!(board = %job.board, id = %job.ptt_id, pushes = art.pushes.len(), source = "moptt", "補舊文完成");
                    }
                    Ok(_) => {
                        debug!(board = %job.board, id = %job.ptt_id, ?index_nrec, "moptt 推文快取為空，交由其他來源");
                        missed.push(job.id);
                        let _ = db::backfill_release(&pool, job.id).await;
                    }
                    Err(e) => {
                        debug!(board = %job.board, id = %job.ptt_id, error = %e, "moptt 解析失敗或無內容，交由其他來源");
                        missed.push(job.id);
                        let _ = db::backfill_release(&pool, job.id).await;
                    }
                }
            }
            Ok(ptt::Fetched::NotFound) => {
                debug!(board = %job.board, id = %job.ptt_id, "moptt 404，交由其他來源");
                missed.push(job.id);
                let _ = db::backfill_release(&pool, job.id).await;
            }
            Err(e) => {
                warn!(board = %job.board, id = %job.ptt_id, error = %e, "補舊文（moptt）連線失敗");
                let _ = db::backfill_release(&pool, job.id).await;
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        }
    }
}

/// www.ptt.best 背景補舊文迴圈（限 2025 年以後，與 ptt.cc 相同 HTML 格式、保留作者 IP 與完整推文，不抓圖片）。
pub async fn run_pttbest(
    pool: sqlx::PgPool,
    cipher: Arc<crypto::Cipher>,
    live: settings::Live,
) -> Result<()> {
    let client = ptt::Client::with_base(ptt::PTTBEST_BASE)?;
    let mut size_at: Option<Instant> = None;
    let mut too_big = false;
    let mut missed = MissCache::default();
    tokio::time::sleep(Duration::from_secs(40)).await;
    loop {
        let s = live.get();
        if !s.bool("backfill.enabled") || !s.bool("backfill.pttbest_enabled") {
            tokio::time::sleep(Duration::from_secs(60)).await;
            continue;
        }
        client.set_gap_ms(s.int("backfill.pttbest_gap_ms") as u64);
        match check_db_limit(&pool, &s, &mut size_at, &mut too_big, "pttbest").await {
            Ok(true) => {
                tokio::time::sleep(Duration::from_secs(600)).await;
                continue;
            }
            Err(e) => {
                warn!(error = %e, "補舊文（ptt.best）查詢資料庫大小失敗");
                tokio::time::sleep(Duration::from_secs(30)).await;
                continue;
            }
            Ok(false) => {}
        }
        let policy = schedule::Policy::from_settings(&s);
        let skip = missed.as_vec();
        let claimed = match db::claim_backfill_skip(&pool, db::Lane::Pttbest, &skip).await {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, "補舊文（ptt.best）領取工作失敗");
                tokio::time::sleep(Duration::from_secs(30)).await;
                continue;
            }
        };
        let Some((job, _)) = claimed else {
            tokio::time::sleep(Duration::from_secs(60)).await;
            continue;
        };
        if !ptt::valid_board(&job.board) {
            let _ = db::backfill_retry(&pool, job.id, None).await;
            continue;
        }
        match client.get(&ptt::article_path(&job.board, &job.ptt_id)).await {
            Ok(ptt::Fetched::Ok(html)) => match ptt::parse_article(&html) {
                Ok(art) => {
                    let mark = db::Mark { source: "pttbest", partial: false, recycled: false, deleted: false };
                    if let Err(e) = db::record_fetch(&pool, &cipher, &policy, &job, &art, Some(mark)).await {
                        warn!(board = %job.board, id = %job.ptt_id, error = %e, "補舊文（ptt.best）寫入失敗");
                        tokio::time::sleep(Duration::from_secs(15)).await;
                        continue;
                    }
                    info!(board = %job.board, id = %job.ptt_id, pushes = art.pushes.len(), source = "pttbest", "補舊文完成");
                }
                // ptt.best 未收錄的文章會回 200 但沒有 #main-content（軟 404）
                Err(_) => {
                    debug!(board = %job.board, id = %job.ptt_id, "ptt.best 未收錄，交由其他來源");
                    missed.push(job.id);
                    let _ = db::backfill_release(&pool, job.id).await;
                }
            },
            Ok(ptt::Fetched::NotFound) => {
                debug!(board = %job.board, id = %job.ptt_id, "ptt.best 404，交由其他來源");
                missed.push(job.id);
                let _ = db::backfill_release(&pool, job.id).await;
            }
            Err(e) => {
                warn!(board = %job.board, id = %job.ptt_id, error = %e, "補舊文（ptt.best）連線失敗");
                let _ = db::backfill_release(&pool, job.id).await;
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(board_names("Gossiping, c_chat ,Stock，gossiping\nbad/name"), vec!["Gossiping", "c_chat", "Stock"]);
        assert_eq!(board_names("*, Stock"), vec!["*", "Stock"]);
        assert!(board_names("").is_empty());
    }

    #[test]
    fn stage_partition_is_disjoint_and_complete() {
        for nrec in [None, Some(-100), Some(-10), Some(0), Some(19), Some(20), Some(99), Some(100)] {
            let s2 = accept_entry(db::BoardStage::HighOnly, nrec, -100, 20);
            let s3 = accept_entry(db::BoardStage::Complement, nrec, -100, 20);
            assert_ne!(s2, s3, "nrec={nrec:?} 應恰好落在第 2 或第 3 階段之一");
            assert!(accept_entry(db::BoardStage::Full, nrec, -100, 20));
        }
        assert!(accept_entry(db::BoardStage::HighOnly, Some(20), -100, 20));
        assert!(!accept_entry(db::BoardStage::HighOnly, Some(19), -100, 20));
        assert!(!accept_entry(db::BoardStage::HighOnly, None, -100, 20));
        assert!(accept_entry(db::BoardStage::Complement, Some(19), -100, 20));
        assert!(accept_entry(db::BoardStage::Complement, None, -100, 20));
        assert!(!accept_entry(db::BoardStage::Complement, Some(20), -100, 20));
    }
}
