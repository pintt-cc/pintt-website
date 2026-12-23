//! 看板目錄：從 PTT 的分類看板（/cls/1 開始的樹）讀出所有看板的中文簡稱與分類，存進 archive.board_directory。
//!
//! - 每週一次（上次讀完超過 7 天才再讀），和其他請求共用同一個 Client，所以一樣遵守請求間隔。
//! - 看板標題通常是「◎[股票] 板主自訂的說明」：取中括號裡的字當中文簡稱；沒有中括號就取第一段文字。
//!   簡稱是板主自訂的，可能會改成玩笑字；常見看板以固定對照表（pintt_common::board_names）為準。
//! - 只更新目錄與看板的顯示名稱，不會新增要備份的看板。

use crate::ptt::{Client, Fetched};
use anyhow::Result;
use scraper::{Html, Selector};
use sqlx::PgPool;
use std::collections::{HashSet, VecDeque};
use std::sync::LazyLock;
use tracing::{info, warn};

/// 一次最多讀幾頁分類（防止樹狀結構異常時無限讀下去）
const MAX_PAGES: usize = 3000;
/// 多久重新讀一次
const REFRESH_DAYS: i64 = 7;

static S_ENT: LazyLock<Selector> = LazyLock::new(|| Selector::parse("div.b-ent > a.board").expect("selector"));
static S_CLASS: LazyLock<Selector> = LazyLock::new(|| Selector::parse("div.board-class").expect("selector"));
static S_TITLE: LazyLock<Selector> = LazyLock::new(|| Selector::parse("div.board-title").expect("selector"));

#[derive(Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub title: Option<String>,
    pub class: String,
    pub description: String,
}

/// 解析一頁分類：回傳（子分類的編號, 看板）
pub fn parse(html: &str) -> (Vec<u32>, Vec<Entry>) {
    let doc = Html::parse_document(html);
    let mut groups = Vec::new();
    let mut boards = Vec::new();
    for a in doc.select(&S_ENT) {
        let href = a.value().attr("href").unwrap_or("");
        let text = |s: &Selector| a.select(s).next().map(|e| e.text().collect::<String>().trim().to_string()).unwrap_or_default();
        if let Some(n) = href.strip_prefix("/cls/").and_then(|n| n.parse::<u32>().ok()) {
            groups.push(n);
        } else if let Some(name) = href.strip_prefix("/bbs/").and_then(|x| x.strip_suffix("/index.html")) {
            if !crate::ptt::valid_board(name) {
                continue;
            }
            let desc = text(&S_TITLE);
            boards.push(Entry {
                name: name.to_string(),
                title: short_name(&desc),
                class: text(&S_CLASS).chars().take(20).collect(),
                description: desc.chars().take(200).collect(),
            });
        }
    }
    (groups, boards)
}

/// 「◎[股票] 說明」→「股票」；「◎台大電機 說明」→「台大電機」。只收含中文的、12 字以內的。
/// 結尾的「板／版」拿掉（網站顯示時會自己加「板」）。
/// 沒有中括號的標題常是板主寫的公告（「本板禁止買賣合購代購代刷」），只收 6 字以內的。
pub fn short_name(desc: &str) -> Option<String> {
    let t = desc.trim().trim_start_matches(|c: char| !c.is_alphanumeric() && c != '[' && c != '［').trim_start();
    let (s, max) = if let Some(rest) = t.strip_prefix('[').or_else(|| t.strip_prefix('［')) {
        (rest.split([']', '］']).next()?, 12)
    } else {
        (t.split_whitespace().next()?, 6)
    };
    let s = s.trim();
    let s = match s.strip_suffix('板').or_else(|| s.strip_suffix('版')) {
        Some(x) if !x.trim().is_empty() => x.trim(),
        _ => s,
    };
    let ok = !s.is_empty() && s.chars().count() <= max && s.chars().any(|c| !c.is_ascii()) && !s.chars().any(char::is_control);
    ok.then(|| s.to_string())
}

/// 需要的話讀一次整個分類樹。回傳讀到幾個看板（沒到時間就是 0）。
pub async fn sync_if_due(pool: &PgPool, client: &Client) -> Result<usize> {
    let fresh: bool = sqlx::query_scalar(
        "SELECT coalesce(max(seen_at) > now() - make_interval(days => $1::int), false) FROM archive.board_directory",
    )
    .bind(REFRESH_DAYS as i32)
    .fetch_one(pool)
    .await?;
    if fresh {
        return Ok(0);
    }
    let mut queue: VecDeque<u32> = VecDeque::from([1]);
    let mut seen: HashSet<u32> = HashSet::from([1]);
    let mut pages = 0;
    let mut found = 0;
    while let Some(n) = queue.pop_front() {
        if pages >= MAX_PAGES {
            warn!(pages, "看板目錄頁數超過上限，停止");
            break;
        }
        pages += 1;
        let html = match client.get(&format!("/cls/{n}")).await {
            Ok(Fetched::Ok(h)) => h,
            Ok(Fetched::NotFound) => continue,
            Err(e) => {
                warn!(cls = n, error = %e, "讀取看板分類失敗，略過");
                continue;
            }
        };
        let (groups, boards) = parse(&html);
        for g in groups {
            if seen.insert(g) {
                queue.push_back(g);
            }
        }
        for b in boards {
            sqlx::query(
                "INSERT INTO archive.board_directory (name, title, class, description, seen_at) VALUES ($1, $2, $3, $4, now())
                 ON CONFLICT (name) DO UPDATE SET title = EXCLUDED.title, class = EXCLUDED.class,
                                                 description = EXCLUDED.description, seen_at = now()",
            )
            .bind(&b.name)
            .bind(&b.title)
            .bind(&b.class)
            .bind(&b.description)
            .execute(pool)
            .await?;
            found += 1;
        }
    }
    info!(pages, boards = found, "已更新看板目錄");
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_names() {
        assert_eq!(short_name("◎[股票] 師父R.I.P."), Some("股票".into()));
        assert_eq!(short_name("◎[八又翻]不要政問崩╰(〒皿〒)╯潰 "), Some("八又翻".into()));
        assert_eq!(short_name("◎台大電機 歡迎"), Some("台大電機".into()));
        assert_eq!(short_name("◎[NBA] 美國職籃"), None, "沒有中文就用英文板名");
        assert_eq!(short_name(""), None);
        assert_eq!(short_name("◎[醫學美容版] 漂漂亮亮每一天"), Some("醫學美容".into()));
        assert_eq!(short_name("◎公務員板"), Some("公務員".into()));
        assert_eq!(short_name("◎本板禁止買賣合購代購代刷"), None, "沒有中括號的長句是公告");
        assert_eq!(short_name("◎[板] 只有板"), Some("板".into()));
    }

    #[test]
    fn parses_cls_page() {
        let html = r#"<div class="b-ent"><a class="board" href="/cls/2870"><div class="board-name">A_Group</div>
            <div class="board-class">一一</div><div class="board-title">&#931;市民廣場 報告站長</div></a></div>
            <div class="b-ent"><a class="board" href="/bbs/Stock/index.html"><div class="board-name">Stock</div>
            <div class="board-class">學術</div><div class="board-title">&#9678;[股票] 師父R.I.P.</div></a></div>"#;
        let (g, b) = parse(html);
        assert_eq!(g, vec![2870]);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].name, "Stock");
        assert_eq!(b[0].title.as_deref(), Some("股票"));
        assert_eq!(b[0].class, "學術");
    }
}
