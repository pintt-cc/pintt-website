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
//! - 分階段（backfill.staged，見 0100）：小板先全收；大板的列表只翻一次、整頁存在資料庫，再依推文數
//!   50 以上 → 30～49 → 10～29 → 其餘的順序取出來排入；買賣、徵求類看板（backfill.last_boards）最後才補。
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
    let mut turn = 0u32;
    tokio::time::sleep(Duration::from_secs(30)).await;
    // 存下來的列表不見了（列表那張表被清掉或損壞）：把受影響的看板改回重翻（見 db::rewind_lost_lists）。
    // 只用網站資料備份還原不在這裡處理：那時文章也都不在了，要照 docs/architecture.md 手動把補舊文歸零
    match db::rewind_lost_lists(&pool).await {
        Ok(0) => {}
        Ok(n) => warn!(boards = n, "補舊文：有看板存下來的列表不見了（還原過備份？），改回從開始存列表的那一頁重翻"),
        Err(e) => warn!(error = %e, "補舊文：檢查存下來的列表失敗"),
    }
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
        let did = match step(&pool, &web, &cipher, &policy, &ids, &s, &mut turn).await {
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

/// 推文數（推減噓）達這個門檻的文章，pttweb 幾乎都會截斷推文：排給 PTT / moptt / ptt.best 抓完整版。
/// pttweb 的頁面放得下約 80 則：2026-12 量到 50 以上只有 5% 放得下，30～49 有一半、10～29 有 94%。
/// 低於門檻的兩邊都可以抓，pttweb 抓到被截斷的再改排給 PTT
const PTT_NREC: i32 = 50;
/// 待補文章少於這個數，pttweb 才再讀列表（四來源並行時留足高推文緩衝）
const SHARED_BUFFER: i64 = 5000;
/// 翻大板列表時，每幾個請求留一個抓文章（只能從 pttweb 抓的、等 PTT 太久的）
const ARTICLE_EVERY: u32 = 4;
/// pttweb 沒事做時，提前取第 4 階段（10～29 推）以後的文章：PTT 專抓高推文，這些 pttweb 多半抓得到完整推文
const IDLE_RANK: i16 = 4;
/// 每一步最多從存下來的列表取幾頁（避免一次佔住太久；不夠的下一步再取）
const RELEASE_PAGES: usize = 200;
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

/// pttweb 的一步（最多一個請求）。回傳 false = 沒事可做。
async fn step(
    pool: &sqlx::PgPool,
    web: &ptt::Client,
    cipher: &crypto::Cipher,
    policy: &schedule::Policy,
    ids: &[i16],
    s: &Settings,
    turn: &mut u32,
) -> Result<bool> {
    let small_max = s.int("backfill.small_board_max") as i32;
    let last: Vec<String> = board_names(s.text("backfill.last_boards")).iter().map(|n| n.to_ascii_lowercase()).collect();
    let staged = s.bool("backfill.staged");
    let board = db::next_backfill_board(pool, ids, staged, small_max, &last).await?;
    let storing = board.as_ref().is_some_and(|b| b.stage == db::BoardStage::Store);
    let min_push = s.int("backfill.min_push") as i32;
    // 待抓的不多就從存下來的列表補滿（小板還沒補完時不取，見 refill）
    refill(pool, ids, staged, small_max, &last, min_push, false).await?;
    let (shared, _) = db::backfill_pending(pool).await?;
    // 翻大板列表：多數請求拿來翻頁，其餘照常抓文章
    if storing {
        *turn = turn.wrapping_add(1);
        if !turn.is_multiple_of(ARTICLE_EVERY) {
            return read_list(pool, web, board, min_push).await;
        }
    }
    for lane in [db::Lane::PttwebOnly, db::Lane::PttwebStale] {
        if let Some(job) = db::claim_backfill(pool, lane).await? {
            fetch_pttweb(pool, web, cipher, policy, job, true).await?;
            return Ok(true);
        }
    }
    if board.is_some() && (storing || shared < SHARED_BUFFER) {
        return read_list(pool, web, board, min_push).await;
    }
    if let Some(job) = db::claim_backfill(pool, db::Lane::PttwebShared).await? {
        // PTT 上還在的，被截斷就改排給 PTT，不存不完整的
        fetch_pttweb(pool, web, cipher, policy, job, false).await?;
        return Ok(true);
    }
    // 剩下的都在等 PTT：pttweb 先做後面階段的（下一步就領得到）
    Ok(refill(pool, ids, staged, small_max, &last, min_push, true).await? > 0)
}

/// 從存下來的列表（大板，第 2～5 階段）排入文章。回傳排入幾篇。
///
/// 階段門檻只在這裡把關，平常的補滿與空閒時的提前取共用：小板（第 1 階段）還有沒翻完的——包括退避中的——
/// 就一篇都不取。大板的列表可以先翻、先存，但文章要等小板補完才排入。
///
/// idle = pttweb 沒事可做（剩下的待抓都在等 PTT）：提前取一頁第 4 階段以後的，那些 pttweb 多半抓得到完整推文。
pub(crate) async fn refill(
    pool: &sqlx::PgPool,
    ids: &[i16],
    staged: bool,
    small_max: i32,
    last: &[String],
    min_push: i32,
    idle: bool,
) -> Result<i64> {
    if staged && db::small_pending(pool, ids, small_max, last).await? {
        return Ok(0);
    }
    if idle {
        return release(pool, ids, IDLE_RANK, min_push, 1).await;
    }
    let (ptt, only) = db::backfill_pending(pool).await?;
    release(pool, ids, 0, min_push, release_room(ptt, only)).await
}

/// 還可以從存下來的列表補進幾篇。
///
/// 看的是「PTT 能抓的」水位：它不夠就補，不管「只能從 pttweb 抓的」積了多少——
/// 以前取兩者較大的，pttweb 那邊積滿時 PTT 就算沒事做也補不到文章。
/// 存下來的一頁裡兩種都有、分不開取，所以另外設合計的放行目標（兩倍），pttweb 那邊不會無限堆積。
/// 這是「還要不要再取下一頁」的水位，不是硬上限：一頁整頁排入，最後一頁可以超過一點；空閒時的提前取也不看它（一次只取一頁）。
/// 反過來 PTT 那邊滿了、pttweb 沒事做時，由空閒時的提前取（refill 的 idle）給它工作——但一頁只有一個級別記號（還沒排的最高一級），
/// 同一頁有 50 推以上還沒取時，它的低推文也取不到，pttweb 會暫時空等。這是維持「高推文先」的取捨，兩個來源不保證都補得滿。
pub(crate) fn release_room(ptt: i64, only: i64) -> i64 {
    (SHARED_BUFFER - ptt).min(2 * SHARED_BUFFER - ptt - only).max(0)
}

/// 從存下來的列表排入文章，直到排了 room 篇、取了 RELEASE_PAGES 頁、或沒有了。回傳排入幾篇
async fn release(pool: &sqlx::PgPool, ids: &[i16], min_rank: i16, min_push: i32, room: i64) -> Result<i64> {
    let mut queued = 0;
    for _ in 0..RELEASE_PAGES {
        if queued >= room {
            break;
        }
        let Some(n) = db::release_list(pool, ids, min_rank, min_push).await? else { break };
        queued += n as i64;
    }
    Ok(queued)
}

/// 替看板 b 往舊讀一頁 pttweb 列表：排入，或存起來（大板）。回傳 false = 沒有要翻的看板。
pub(crate) async fn read_list(pool: &sqlx::PgPool, web: &ptt::Client, b: Option<db::BackfillBoard>, min_push: i32) -> Result<bool> {
    let Some(b) = b else { return Ok(false) };
    if !ptt::valid_board(&b.name) {
        db::backfill_page(pool, b.board_id, b.next_page, &[], None, db::BoardStage::Full, min_push).await?;
        return Ok(true);
    }
    let got = match web.get(&pttweb::list_path(&b.name, b.next_page.map(i64::from))).await {
        Ok(g) => g,
        // 讀不到（403、連續 500、重試用完的連線錯誤…）：都記在這個看板上退避，下一步換別的看板。
        // 不記的話同一個看板會被一挑再挑，後面的階段永遠輪不到（審查 60b）；記滿 STUCK_FAILS 次就不再擋後面的階段。
        // 整個網站都連不上時每個看板各記一次、各自退避，恢復後讀成功就歸零。
        Err(e) => {
            let wait = db::backfill_list_failed(pool, b.board_id, b.next_page).await?;
            warn!(board = %b.name, page = ?b.next_page, wait_minutes = ?wait, error = %e, "補舊文：列表頁讀不到，這個看板稍後再試");
            // 被拒絕的是這一頁的事，換下一個看板繼續；其他的（可能是整站的問題）照舊往上報，外層會停一下
            return if e.is::<ptt::Rejected>() { Ok(true) } else { Err(e) };
        }
    };
    let page = match got {
        ptt::Fetched::Ok(html) => pttweb::parse_list(&html, &b.name),
        // 第一頁就 404：pttweb 沒有這個看板
        ptt::Fetched::NotFound if b.next_page.is_none() => {
            db::backfill_page(pool, b.board_id, None, &[], None, db::BoardStage::Full, min_push).await?;
            warn!(board = %b.name, "補舊文：pttweb 沒有這個看板，略過");
            return Ok(true);
        }
        // 翻到一半才 404：不是「沒有這個看板」，保留游標稍後再試
        ptt::Fetched::NotFound => {
            let wait = db::backfill_list_failed(pool, b.board_id, b.next_page).await?;
            warn!(board = %b.name, page = ?b.next_page, wait_minutes = ?wait, "補舊文：列表頁回 404，保留游標稍後再試");
            return Ok(true);
        }
    };
    // 下一頁：能證實往舊還有、或證實已經是最舊一頁才往下走；看不出來的（空白、錯誤頁、版型變了、下一頁指回原頁）
    // 不能當成翻完，游標留在原地退避重試
    let next = match pttweb::older(&page, b.next_page.map(i64::from)) {
        pttweb::Older::Next(n) => Some(n),
        pttweb::Older::End => None,
        pttweb::Older::Unknown(why) => {
            let wait = db::backfill_list_failed(pool, b.board_id, b.next_page).await?;
            warn!(board = %b.name, page = ?b.next_page, why, wait_minutes = ?wait, "補舊文：列表頁判斷不出下一頁，保留游標稍後再試");
            return Ok(true);
        }
    };
    let picks: Vec<db::Pick> = page
        .entries
        .iter()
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
    let Some((queued, stored)) = db::backfill_page(pool, b.board_id, b.next_page, &picks, next, b.stage, min_push).await? else {
        info!(board = %b.name, page = ?b.next_page, "補舊文：游標已經不在這一頁（別的工作者先寫了），這次讀到的不用");
        return Ok(true);
    };
    if next.is_none() {
        info!(board = %b.name, stage = ?b.stage, "補舊文：看板列表翻完");
    } else if next.is_some_and(|n| n % 25_000 == 0) {
        info!(board = %b.name, stage = ?b.stage, n = ?next, queued, stored, "補舊文：讀完一頁列表");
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
    fn only_heavily_pushed_articles_are_left_to_ptt() {
        let e = |nrec, deleted| pttweb::ListEntry { ptt_id: String::new(), title: String::new(), author: String::new(), nrec, deleted, recycled: false };
        assert_eq!(route(&e(Some(50), false)), "ptt");
        assert_eq!(route(&e(Some(49), false)), "any");
        assert_eq!(route(&e(None, false)), "any");
        assert_eq!(route(&e(Some(100), true)), "pttweb");
    }

    /// 0100：對著假的 pttweb 跑排程：大板翻列表存起來、待抓的由高推文補進來，翻完、排完就完成
    #[tokio::test]
    async fn step_stores_big_board_lists_and_releases_high_push_first() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let Some(url) = std::env::var("PINTT_TEST_DB").ok().filter(|u| !u.is_empty()) else { return };
        let _guard = crate::db_tests::LOCK.lock().await;
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
        let marked: bool = sqlx::query_scalar("SELECT to_regclass('meta.test_database') IS NOT NULL").fetch_one(&pool).await.unwrap();
        assert!(marked);
        sqlx::raw_sql("TRUNCATE archive.articles, archive.boards CASCADE; INSERT INTO archive.boards (name) VALUES ('Big');
                       INSERT INTO archive.backfill_boards (board_id, next_page) SELECT id, 50 FROM archive.boards").execute(&pool).await.unwrap();
        let id: i16 = sqlx::query_scalar("SELECT id FROM archive.boards").fetch_one(&pool).await.unwrap();

        // n=50 → 下一頁 25 → 最舊。每頁一篇 80 推、一篇 5 推；文章頁一律 404
        let srv = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", srv.local_addr().unwrap());
        let hits = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let log = hits.clone();
        tokio::spawn(async move {
            while let Ok((mut c, _)) = srv.accept().await {
                let mut buf = vec![0u8; 4096];
                let n = c.read(&mut buf).await.unwrap_or(0);
                let path = String::from_utf8_lossy(&buf[..n]).split(' ').nth(1).unwrap_or("").to_string();
                log.lock().unwrap().push(path.clone());
                let entry = |i: i64, nrec: i32| format!(
                    "<div class='e7-container'><span class='e7-recommendScore'>{nrec}</span><a class='e7-article-default' href='/bbs/Big/M.{}.A.0AB'><span class='e7-show-if-device-is-not-xs'><span>t{i}</span></span></a></div>",
                    1_500_000_000 + i);
                let (code, body) = match path.strip_prefix("/bbs/Big/page?n=").and_then(|n| n.parse::<i64>().ok()) {
                    Some(n) => ("200 OK", format!("{}{}<a href='/bbs/Big/page?n={}'>下一頁</a>", entry(n, 80), entry(n + 1, 5), n - 25)),
                    None => ("404 Not Found", String::new()),
                };
                let _ = c.write_all(format!("HTTP/1.1 {code}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
            }
        });
        let web = ptt::Client::for_test(Box::leak(base.into_boxed_str())).unwrap();
        let (cipher, _) = crate::db_tests::tools();
        let (s, _) = Settings::with_overrides([
            ("backfill.min_push".to_string(), serde_json::json!(-100)),
            ("backfill.small_board_max".to_string(), serde_json::json!(10)),
        ]);
        let policy = schedule::Policy::from_settings(&s);
        let nrecs = || async {
            sqlx::query_scalar::<_, i16>("SELECT index_nrec FROM archive.articles ORDER BY id").fetch_all(&pool).await.unwrap()
        };
        let mut turn = 0;
        assert!(step(&pool, &web, &cipher, &policy, &[id], &s, &mut turn).await.unwrap());
        assert!(nrecs().await.is_empty(), "先存列表，不直接排入");
        assert!(step(&pool, &web, &cipher, &policy, &[id], &s, &mut turn).await.unwrap());
        assert_eq!(hits.lock().unwrap().clone(), ["/bbs/Big/page?n=50", "/bbs/Big/page?n=25"]);
        // 列表翻完：全部依序補進來，沒有再翻一次列表
        step(&pool, &web, &cipher, &policy, &[id], &s, &mut turn).await.unwrap();
        let mut all = nrecs().await;
        all.sort();
        assert_eq!(all, [5, 5, 80, 80]);
        // 待抓的不滿時會往下一級補，但領取時一律高推文先
        let mut claimed = Vec::new();
        while let Some((_, n)) = db::claim_backfill_skip(&pool, db::Lane::Ptt, &[]).await.unwrap() {
            claimed.push(n.unwrap());
        }
        assert_eq!(claimed[..2], [80, 80]);
        let done: bool = sqlx::query_scalar("SELECT done_at IS NOT NULL FROM archive.backfill_boards").fetch_one(&pool).await.unwrap();
        assert!(done);
        assert!(hits.lock().unwrap().iter().filter(|p| p.contains("page?")).count() == 2);
    }
}
