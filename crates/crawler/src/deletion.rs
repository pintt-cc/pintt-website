//! 刪除原因：文章在 PTT 消失後，到看板列表找它原本的位置。
//!
//! - 作者自刪：列表留下「(本文已被刪除) [作者]」
//! - 板主／站方刪除：「(已被 某ID 刪除) <作者>」
//! - 過期：PTT 依看板文章數上限從最舊的開始清，整列移除、不留標記；被標記（M）的不清。
//!   所以「比看板目前最舊的未標記文章還舊」就是過期。
//! - 都不符合：原因不明（整列消失但不在最舊那批）。
//!
//! 找位置用發文時間（文章代碼裡的時間戳）在列表頁之間內插搜尋，一般 5～10 次請求。

use crate::ptt::{self, DeleteMark, IndexRow};
use anyhow::{bail, Result};
use std::collections::BTreeMap;

#[derive(Debug, PartialEq, Eq)]
pub enum Reason {
    SelfDeleted,
    Moderator(String),
    Expired,
    Vanished,
}

impl Reason {
    pub fn code(&self) -> &'static str {
        match self {
            Reason::SelfDeleted => "self",
            Reason::Moderator(_) => "moderator",
            Reason::Expired => "expired",
            Reason::Vanished => "vanished",
        }
    }
    pub fn detail(&self) -> Option<&str> {
        match self {
            Reason::Moderator(by) => Some(by),
            _ => None,
        }
    }
}

const MAX_FETCHES: usize = 20;

struct Pages<'a> {
    client: &'a ptt::Client,
    board: &'a str,
    cache: BTreeMap<u32, Vec<IndexRow>>,
    fetches: usize,
}

impl Pages<'_> {
    async fn get(&mut self, page: u32) -> Result<&Vec<IndexRow>> {
        if !self.cache.contains_key(&page) {
            if self.fetches >= MAX_FETCHES {
                bail!("找刪除原因：請求次數超過上限");
            }
            self.fetches += 1;
            let html = match self.client.get(&ptt::board_page_path(self.board, page)).await? {
                ptt::Fetched::Ok(h) => h,
                ptt::Fetched::NotFound => bail!("看板列表頁不存在"),
            };
            self.cache.insert(page, ptt::parse_index_rows(&html).0);
        }
        Ok(&self.cache[&page])
    }
}

fn range(rows: &[IndexRow]) -> Option<(i64, i64)> {
    let ts: Vec<i64> = rows.iter().filter_map(IndexRow::ts).collect();
    Some((*ts.iter().min()?, *ts.iter().max()?))
}

/// 看板目前最舊的未標記文章時間（比它舊的未標記文章都已過期）
pub fn expire_floor(page1: &[IndexRow]) -> Option<i64> {
    page1.iter().filter(|r| !r.marked).filter_map(IndexRow::ts).min()
}

/// 從第一頁往後找第一篇沒被標記的文章（前面常是一整頁被標記保留的老文章），最多翻 max_pages 頁。
/// 找不到回傳 None（下次再試）。
pub async fn board_floor(client: &ptt::Client, board: &str, max_pages: u32) -> Result<Option<i64>> {
    for page in 1..=max_pages {
        let html = match client.get(&ptt::board_page_path(board, page)).await? {
            ptt::Fetched::Ok(h) => h,
            ptt::Fetched::NotFound => return Ok(None),
        };
        let (rows, _) = ptt::parse_index_rows(&html);
        if rows.is_empty() {
            return Ok(None);
        }
        if let Some(f) = expire_floor(&rows) {
            return Ok(Some(f));
        }
    }
    Ok(None)
}

/// 在依時間排序的列裡，找目標時間兩側之間、作者相符的刪除標記
fn find_mark(rows: &[IndexRow], target: i64, author: &str) -> Option<DeleteMark> {
    let before = rows.iter().rposition(|r| r.ts().is_some_and(|t| t < target)).map_or(0, |i| i + 1);
    let after = rows.iter().position(|r| r.ts().is_some_and(|t| t > target)).unwrap_or(rows.len());
    let (lo, hi) = if before <= after { (before, after) } else { (after, before) };
    rows[lo..hi].iter().filter(|r| r.ptt_id.is_none()).find_map(|r| {
        let m = ptt::parse_delete_mark(&r.title)?;
        let who = match &m {
            DeleteMark::SelfDeleted { author } | DeleteMark::Moderator { author, .. } => author,
        };
        who.eq_ignore_ascii_case(author).then_some(m)
    })
}

pub async fn find_reason(client: &ptt::Client, board: &str, ptt_id: &str, author: &str) -> Result<Reason> {
    let Some(target) = ptt::id_timestamp(ptt_id).map(|t| t.timestamp()) else { bail!("文章代碼沒有時間") };
    let mut pages = Pages { client, board, cache: BTreeMap::new(), fetches: 0 };

    // 過期判斷：比看板目前最舊的未標記文章還舊
    if board_floor(client, board, 5).await?.is_some_and(|floor| target < floor) {
        return Ok(Reason::Expired);
    }
    pages.fetches += 1;

    // 最新一頁：得到總頁數
    let latest = match client.get(&ptt::index_path(board)).await? {
        ptt::Fetched::Ok(h) => h,
        ptt::Fetched::NotFound => bail!("看板不存在"),
    };
    pages.fetches += 1;
    let (latest_rows, prev) = ptt::parse_index_rows(&latest);
    let last = prev.map_or(1, |p| p + 1);
    pages.cache.insert(last, latest_rows);

    // 內插搜尋：目標落在哪一頁
    let (mut lo, mut hi) = (1u32, last);
    let mut found = None;
    while lo <= hi && pages.fetches < MAX_FETCHES {
        let (lo_t, hi_t) = (
            pages.cache.get(&lo).and_then(|r| range(r)).map(|r| r.0),
            pages.cache.get(&hi).and_then(|r| range(r)).map(|r| r.1),
        );
        let guess = match (lo_t, hi_t) {
            (Some(a), Some(b)) if b > a && target >= a && target <= b => {
                lo + (((target - a) as f64 / (b - a) as f64) * f64::from(hi - lo)).round() as u32
            }
            _ => lo + (hi - lo) / 2,
        }
        .clamp(lo, hi);
        let Some((a, b)) = range(pages.get(guess).await?) else {
            // 整頁都是刪除列：往中間縮
            if guess == hi { hi = hi.saturating_sub(1) } else { lo = guess + 1 }
            continue;
        };
        if target < a {
            if guess == 0 || guess <= lo { found = Some(guess); break; }
            hi = guess - 1;
        } else if target > b {
            if guess >= hi { found = Some(guess); break; }
            lo = guess + 1;
        } else {
            found = Some(guess);
            break;
        }
    }
    let Some(p) = found.or(Some(lo.min(last))) else { return Ok(Reason::Vanished) };

    // 目標可能在這一頁或相鄰頁的交界：把前後頁接起來找
    let mut rows = Vec::new();
    for q in [p.saturating_sub(1), p, p + 1] {
        if q >= 1 && q <= last {
            if let Ok(r) = pages.get(q).await {
                rows.extend(r.iter().cloned());
            }
        }
    }
    Ok(match find_mark(&rows, target, author) {
        Some(DeleteMark::SelfDeleted { .. }) => Reason::SelfDeleted,
        Some(DeleteMark::Moderator { by, .. }) => Reason::Moderator(by),
        None => Reason::Vanished,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: Option<&str>, title: &str, author: &str, marked: bool) -> IndexRow {
        IndexRow { ptt_id: id.map(str::to_string), title: title.into(), author: author.into(), marked }
    }

    #[test]
    fn finds_marks_and_floor() {
        let rows = vec![
            row(Some("M.1000.A.AAA"), "a", "x", true),
            row(Some("M.2000.A.AAA"), "b", "y", false),
            row(None, "(本文已被刪除) [locdan]", "-", false),
            row(None, "(已被ModA刪除) <bob>", "-", false),
            row(Some("M.4000.A.AAA"), "c", "z", false),
        ];
        assert_eq!(expire_floor(&rows), Some(2000));
        assert_eq!(find_mark(&rows, 3000, "locdan"), Some(DeleteMark::SelfDeleted { author: "locdan".into() }));
        assert_eq!(find_mark(&rows, 3000, "Bob"), Some(DeleteMark::Moderator { by: "ModA".into(), author: "bob".into() }));
        assert_eq!(find_mark(&rows, 3000, "other"), None);
        // 時間範圍外不算
        assert_eq!(find_mark(&rows, 5000, "locdan"), None);
    }
}
