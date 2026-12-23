//! 解析 www.pttweb.cc（補舊文的來源：PTT 上已經回收或刪除的文章它還留著）。
//!
//! - 看板列表 `/bbs/<看板>/page?n=<n>`：n 從最舊（25）起算、每頁 25 篇；「下一頁」往舊的方向。
//!   每篇有連結、標題、作者、推文數，以及「已回收」（PTT 過期回收）或「已刪文」（作者或板主刪除）標籤。
//! - 文章頁 `/bbs/<看板>/<文章代碼>`：轉回 PTT 網頁版的 HTML 格式（`#main-content`、`article-metaline`、
//!   `div.push`），交給 `ptt::parse_article`，IP 遮蔽、推文之間的作者補充、簽名檔、連結的處理都和 PTT 一樣。
//! - pttweb 的文章頁只放前後各約 40 則推文（中間要按「載入全部」）；有「還有 N 則推文」就是被截斷。

use std::sync::LazyLock;

use anyhow::{Context, Result};
use chrono::{DateTime, FixedOffset, Utc};
use regex::Regex;
use scraper::{ElementRef, Html, Node, Selector};

fn sel(s: &str) -> Selector {
    Selector::parse(s).expect("selector")
}

static S_ARTICLE_LINK: LazyLock<Selector> = LazyLock::new(|| sel("a.e7-article-default[href]"));
static S_TITLE: LazyLock<Selector> = LazyLock::new(|| sel("span.e7-show-if-device-is-not-xs > span"));
static S_SCORE: LazyLock<Selector> = LazyLock::new(|| sel(".e7-recommendScore"));
static S_META_AUTHOR: LazyLock<Selector> = LazyLock::new(|| sel(".e7-meta-container a span"));
static S_PAGE_LINK: LazyLock<Selector> = LazyLock::new(|| sel("a[href]"));
static S_HEADLINE: LazyLock<Selector> = LazyLock::new(|| sel("h1 span[itemprop=headline]"));
static S_HEAD_LABEL: LazyLock<Selector> = LazyLock::new(|| sel("span.e7-head-label"));
static S_PUBLISHED: LazyLock<Selector> = LazyLock::new(|| sel("meta[itemprop=datePublished]"));
static S_BLOCKS: LazyLock<Selector> = LazyLock::new(|| sel("div.e7-main-content, div[itemprop=comment]"));
static S_PUSH_TAG: LazyLock<Selector> = LazyLock::new(|| sel(".e7-left"));
static S_PUSH_USER: LazyLock<Selector> = LazyLock::new(|| sel(".e7-author"));
static S_PUSH_MSG: LazyLock<Selector> = LazyLock::new(|| sel(".e7-recommend-message"));
static S_PUSH_IPDT: LazyLock<Selector> = LazyLock::new(|| sel(".e7-ipdatetime2 > span"));
static RE_ARTICLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/bbs/([A-Za-z0-9_-]+)/(M\.\d+\.A\.[0-9A-F]{3})$").unwrap());
static RE_PAGE_N: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/bbs/([A-Za-z0-9_-]+)/page\?n=(\d+)$").unwrap());
static RE_TRUNCATED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"還有\s*\d+\s*則推文").unwrap());

pub fn list_path(board: &str, n: Option<i64>) -> String {
    match n {
        Some(n) => format!("/bbs/{board}/page?n={n}"),
        None => format!("/bbs/{board}/page"),
    }
}

pub fn article_path(board: &str, ptt_id: &str) -> String {
    format!("/bbs/{board}/{ptt_id}")
}

fn text(el: ElementRef) -> String {
    el.text().collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Debug, Clone, PartialEq)]
pub struct ListEntry {
    pub ptt_id: String,
    pub title: String,
    pub author: String,
    pub nrec: Option<i32>,
    pub deleted: bool,
    pub recycled: bool,
}

#[derive(Debug, Default)]
pub struct ListPage {
    pub entries: Vec<ListEntry>,
    /// 「下一頁」（往舊）的 n；沒有 = 已經是最舊
    pub older_n: Option<i64>,
    /// 頁面上有「下一頁」連結而且指到 n=0（最舊一頁的樣子）
    pub older_zero: bool,
    /// 頁面上「這個看板」的換頁連結數（上一頁、下一頁、最舊…）。別的看板的換頁連結不算
    pub pager_links: usize,
}

/// 讀完一頁列表之後往哪走
#[derive(Debug, PartialEq)]
pub enum Older {
    /// 往舊的下一頁
    Next(i64),
    /// 可以證實已經是最舊一頁
    End,
    /// 判斷不出來（原因）。不能當成翻完
    Unknown(&'static str),
}

/// 每頁 25 篇；頁碼 n 是那一頁最新一篇的序號，最舊一頁 n <= 25
const PAGE_SIZE: i64 = 25;

/// 依解析結果與目前頁碼（None = 最新一頁）決定下一步。
///
/// 先決條件：這一頁要讀得到「這個看板」的文章。一篇都沒有的頁面——空白、錯誤頁、版型變了、回成別的看板的頁——
/// 不管上面有沒有換頁連結，都不能據此往下翻或結案（真的列表頁不會沒有文章；新開的空板沒有可信的證據能和這些情況分開，
/// 一律當成 Unknown 重試）。換頁連結也只認這個看板的（見 parse_list）。
///
/// 有文章之後，只有這幾種情況算「最舊一頁」：「下一頁」指到 n=0；或沒有「下一頁」而且目前頁碼 <= 25；
/// 或沒有「下一頁」、是最新一頁、而且文章不滿一頁（整個看板只有一頁）。
/// 下一頁指回原頁或更新的頁、還沒到最舊一頁卻沒有下一頁，都是 Unknown。
pub fn older(page: &ListPage, cur: Option<i64>) -> Older {
    if page.entries.is_empty() {
        return Older::Unknown("頁面上沒有這個看板的文章");
    }
    match page.older_n {
        Some(n) if cur.is_none_or(|c| n < c) => Older::Next(n),
        Some(_) => Older::Unknown("下一頁沒有往舊走"),
        None if page.older_zero => Older::End,
        None => match cur {
            Some(c) if c <= PAGE_SIZE => Older::End,
            None if (page.entries.len() as i64) < PAGE_SIZE => Older::End,
            _ => Older::Unknown("還沒到最舊一頁卻沒有下一頁連結"),
        },
    }
}

/// 看板列表。只收這個看板的文章（同一篇出現多次只算一次）。
pub fn parse_list(html: &str, board: &str) -> ListPage {
    let doc = Html::parse_document(html);
    let mut page = ListPage::default();
    for a in doc.select(&S_ARTICLE_LINK) {
        let Some(cap) = a.value().attr("href").and_then(|h| RE_ARTICLE.captures(h)) else { continue };
        if !cap[1].eq_ignore_ascii_case(board) || page.entries.iter().any(|e| e.ptt_id == cap[2]) {
            continue;
        }
        let label = text(a);
        let container = a.ancestors().filter_map(ElementRef::wrap).find(|e| e.value().classes().any(|c| c == "e7-container"));
        let nrec = container
            .and_then(|c| c.select(&S_SCORE).next())
            .map(text)
            .and_then(|t| match t.trim() {
                "爆" => Some(100),
                t => t.parse::<i32>().ok(),
            });
        let author = container.and_then(|c| c.select(&S_META_AUTHOR).next()).map(text).unwrap_or_default();
        page.entries.push(ListEntry {
            ptt_id: cap[2].to_string(),
            title: a.select(&S_TITLE).next().map(text).unwrap_or_default(),
            author,
            nrec,
            deleted: label.contains("已刪文"),
            recycled: label.contains("已回收"),
        });
    }
    // 換頁連結只認這個看板的：別的看板的「下一頁」（回錯頁、頁面上的推薦連結）不能拿來決定這個看板翻到哪
    let pager: Vec<(bool, i64)> = doc
        .select(&S_PAGE_LINK)
        .filter_map(|a| {
            let cap = a.value().attr("href").and_then(|h| RE_PAGE_N.captures(h))?;
            if !cap[1].eq_ignore_ascii_case(board) {
                return None;
            }
            Some((text(a).contains("下一頁"), cap[2].parse::<i64>().ok()?))
        })
        .collect();
    page.pager_links = pager.len();
    page.older_n = pager.iter().filter(|(next, _)| *next).map(|(_, n)| *n).find(|n| *n > 0);
    page.older_zero = pager.iter().any(|(next, n)| *next && *n == 0);
    page
}

/// 文章頁轉成 PTT 格式後的結果
#[derive(Debug)]
pub struct Converted {
    /// PTT 網頁版格式的 HTML（給 ptt::parse_article）
    pub html: String,
    pub deleted: bool,
    pub recycled: bool,
    /// 推文被截斷（只有前後一部分）
    pub truncated: bool,
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// 內文區塊的文字：保留換行；連結輸出成 `<a href>`（解析器靠它收集連結），其他元素只取文字
fn body_html(el: ElementRef, out: &mut String) {
    for node in el.children() {
        match node.value() {
            Node::Text(t) => out.push_str(&esc(t)),
            Node::Element(e) => {
                let child = ElementRef::wrap(node).expect("element");
                if e.name() == "a" {
                    let href = e.attr("href").unwrap_or("");
                    let t: String = child.text().collect();
                    if href.starts_with("https://") || href.starts_with("http://") {
                        out.push_str(&format!("<a href=\"{}\">{}</a>", esc(href), esc(&t)));
                    } else {
                        out.push_str(&esc(&t));
                    }
                } else if !matches!(e.name(), "img" | "iframe" | "video" | "script" | "style" | "button") {
                    body_html(child, out);
                }
            }
            _ => {}
        }
    }
}

/// 標題：headline 的文字，不含「已刪文」等標籤
fn headline(el: ElementRef, out: &mut String) {
    for node in el.children() {
        match node.value() {
            Node::Text(t) => out.push_str(t),
            Node::Element(e) if !e.classes().any(|c| c == "v-chip") => headline(ElementRef::wrap(node).expect("element"), out),
            _ => {}
        }
    }
}

/// PTT 文章頁「時間」欄的格式（台灣時間）：`Thu Dec  4 14:00:05 2026`
fn ptt_time(t: DateTime<Utc>) -> String {
    let tw = FixedOffset::east_opt(8 * 3600).expect("offset");
    t.with_timezone(&tw).format("%a %b %e %H:%M:%S %Y").to_string()
}

pub fn convert_article(html: &str, board: &str) -> Result<Converted> {
    let doc = Html::parse_document(html);
    let head = doc.select(&S_HEADLINE).next().context("pttweb：找不到標題")?;
    let mut title = String::new();
    headline(head, &mut title);
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let chips = text(head);
    let author = doc
        .select(&S_HEAD_LABEL)
        .find(|l| text(*l) == "作者")
        .and_then(|l| l.next_siblings().filter_map(ElementRef::wrap).next())
        .map(text)
        .unwrap_or_default();
    let published = doc
        .select(&S_PUBLISHED)
        .next()
        .and_then(|m| m.value().attr("content"))
        .and_then(|c| DateTime::parse_from_rfc3339(c).ok())
        .map(|t| ptt_time(t.with_timezone(&Utc)))
        .unwrap_or_default();

    let mut out = String::from("<div id=\"main-content\">");
    for (tag, val) in [("作者", author.as_str()), ("看板", board), ("標題", title.as_str()), ("時間", published.as_str())] {
        out.push_str(&format!(
            "<div class=\"article-metaline\"><span class=\"article-meta-tag\">{tag}</span><span class=\"article-meta-value\">{}</span></div>",
            esc(val)
        ));
    }
    let mut blocks = 0;
    for b in doc.select(&S_BLOCKS) {
        if b.value().classes().any(|c| c == "e7-main-content") {
            // 推文之間作者的補充：PTT 原文裡直接接在上一則推文（以換行結尾）之後，開頭不另加空行
            let mut part = String::new();
            body_html(b, &mut part);
            out.push_str(if blocks > 0 { part.trim_start_matches('\n') } else { &part });
        } else {
            let tag = b.select(&S_PUSH_TAG).next().map(text).unwrap_or_default();
            let user = b.select(&S_PUSH_USER).next().map(text).unwrap_or_default();
            let msg = b.select(&S_PUSH_MSG).next().map(|m| m.text().collect::<String>()).unwrap_or_default();
            let ipdt = b.select(&S_PUSH_IPDT).next().map(text).unwrap_or_default();
            if user.is_empty() {
                continue;
            }
            out.push_str(&format!(
                "<div class=\"push\"><span class=\"push-tag\">{} </span><span class=\"push-userid\">{}</span><span class=\"push-content\">: {}</span><span class=\"push-ipdatetime\"> {}\n</span></div>",
                esc(&tag),
                esc(&user),
                esc(msg.trim()),
                esc(&ipdt)
            ));
        }
        blocks += 1;
    }
    out.push_str("</div>");
    if blocks == 0 {
        anyhow::bail!("pttweb：找不到內文");
    }
    Ok(Converted {
        html: out,
        deleted: chips.contains("已刪文"),
        recycled: chips.contains("已回收"),
        truncated: RE_TRUNCATED.is_match(&doc.root_element().text().collect::<String>()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ptt;

    const LIST: &str = r#"<html><body>
<div class="e7-container"><div class="e7-left"><div class="e7-recommendScore"> 585 </div></div><div class="e7-right">
<a href="/bbs/Gossiping/M.1626714845.A.BE2" class="e7-article-default"><span class="e7-title"><span class="e7-show-if-device-is-not-xs"><span>[新聞] 戴資穎擠3星旅店</span><span></span></span><span class="e7-show-if-device-is-xs"> 戴資穎 </span></span>
<span><span class="v-chip"><span class="v-chip__content"><i></i>已回收</span></span></span></a>
<div class="e7-meta-container"><div><span><a href="https://www.pttweb.cc/user/abc"><span>abc</span></a></span></div></div></div></div>
<div class="e7-container"><div class="e7-left"><div class="e7-recommendScore"> 2 </div></div><div class="e7-right">
<a href="/bbs/Gossiping/M.1626714862.A.347" class="e7-article-default"><span class="e7-title"><span class="e7-show-if-device-is-not-xs"><span>[問卦] 商務艙</span></span></span>
<span><span class="v-chip"><span class="v-chip__content"><i></i>已刪文</span></span></span></a>
<div class="e7-meta-container"><div><span><a href="https://www.pttweb.cc/user/hungayo"><span>hungayo</span></a></span></div></div></div></div>
<a href="/bbs/Gossiping/M.1626714862.A.347" class="e7-article-default">dup</a>
<a href="/bbs/Other/M.1626714000.A.111" class="e7-article-default">other board</a>
<a href="/bbs/Gossiping/page?n=3000025"><div class="v-btn__content">上一頁</div></a>
<a href="/bbs/Gossiping/page?n=2999975"><div class="v-btn__content">下一頁</div></a>
<a href="/bbs/Gossiping/page?n=25">最舊</a>
</body></html>"#;

    #[test]
    fn list() {
        let p = parse_list(LIST, "Gossiping");
        assert_eq!(p.entries.len(), 2);
        assert_eq!(p.entries[0].ptt_id, "M.1626714845.A.BE2");
        assert_eq!(p.entries[0].title, "[新聞] 戴資穎擠3星旅店");
        assert_eq!(p.entries[0].nrec, Some(585));
        assert_eq!(p.entries[0].author, "abc");
        assert!(p.entries[0].recycled && !p.entries[0].deleted);
        assert!(p.entries[1].deleted && !p.entries[1].recycled);
        assert_eq!(p.older_n, Some(2999975));
        // 最舊一頁：「下一頁」是 n=0 或沒有
        assert_eq!(parse_list(r#"<a href="/bbs/G/page?n=0">下一頁</a>"#, "G").older_n, None);
        // 往哪走：正常頁往舊；空白、錯誤頁、版型變了、下一頁指回原頁都不能當成翻完
        assert_eq!(older(&p, None), Older::Next(2999975));
        assert_eq!(older(&p, Some(3000000)), Older::Next(2999975));
        assert_eq!(older(&p, Some(2999975)), Older::Unknown("下一頁沒有往舊走"), "下一頁解析成原頁");
        assert_eq!(older(&p, Some(2999950)), Older::Unknown("下一頁沒有往舊走"), "下一頁比現在還新");
        let blank = parse_list("", "Gossiping");
        const NO_ARTICLES: Older = Older::Unknown("頁面上沒有這個看板的文章");
        assert_eq!(older(&blank, Some(5000)), NO_ARTICLES, "空白頁");
        assert_eq!(older(&blank, None), NO_ARTICLES, "新空板和空白頁分不出來，一律重試");
        let error = parse_list("<html><body><h1>Service Unavailable</h1><a href=\"/\">回首頁</a></body></html>", "Gossiping");
        assert_eq!(older(&error, Some(5000)), NO_ARTICLES, "錯誤模板");
        // 複查 04h 的兩個反例：頁面上只剩換頁連結、沒有這個看板的文章
        // （1）別的看板的「下一頁」指到 n=0：不能結案
        let other = parse_list(r#"<a href="/bbs/Other/page?n=0">下一頁</a>"#, "Gossiping");
        assert_eq!((other.pager_links, other.older_zero), (0, false), "別的看板的換頁連結不算");
        assert_eq!(older(&other, Some(5000)), NO_ARTICLES);
        // （2）同板的「下一頁」n=4975，但一篇文章都沒有：不能往下翻（會漏掉整頁）
        let pager_only = parse_list(r#"<a href="/bbs/Gossiping/page?n=4975">下一頁</a>"#, "Gossiping");
        assert_eq!((pager_only.pager_links, pager_only.older_n), (1, Some(4975)));
        assert_eq!(older(&pager_only, Some(5000)), NO_ARTICLES);
        // 同板 n=0、沒有文章：也不能結案
        let zero_only = parse_list(r#"<a href="/bbs/Gossiping/page?n=0">下一頁</a>"#, "Gossiping");
        assert_eq!(older(&zero_only, Some(5000)), NO_ARTICLES);
        // 回成別的看板的整頁（有文章、有換頁連結，但都不是這個看板的）
        let wrong_board = parse_list(LIST, "Stock");
        assert!(wrong_board.entries.is_empty() && wrong_board.pager_links == 0);
        assert_eq!(older(&wrong_board, Some(3000000)), NO_ARTICLES);
        // 有這個看板的文章，但「下一頁」是別的看板的：當成沒有下一頁
        let mixed = parse_list(&LIST.replace("/bbs/Gossiping/page?n=2999975", "/bbs/Other/page?n=0"), "Gossiping");
        assert_eq!(older(&mixed, Some(3000000)), Older::Unknown("還沒到最舊一頁卻沒有下一頁連結"));
        // 看板名稱大小寫不同仍算同一個看板
        assert_eq!(older(&parse_list(LIST, "gossiping"), Some(3000000)), Older::Next(2999975));
        // 版型變了：文章還讀得到，但「下一頁」的字樣或網址不一樣了
        let changed = parse_list(&LIST.replace("下一頁", "Older").replace("最舊", "Oldest"), "Gossiping");
        assert_eq!(changed.entries.len(), 2);
        assert_eq!(older(&changed, Some(3000000)), Older::Unknown("還沒到最舊一頁卻沒有下一頁連結"));
        // 真的最舊一頁：下一頁指到 n=0，或頁碼已經 <= 25 而沒有下一頁
        let last = parse_list(&LIST.replace("page?n=2999975", "page?n=0"), "Gossiping");
        assert_eq!(older(&last, Some(25)), Older::End);
        assert_eq!(older(&last, Some(5000)), Older::End);
        let last2 = parse_list(&LIST.replace("下一頁", ""), "Gossiping");
        assert_eq!(older(&last2, Some(25)), Older::End);
        assert_eq!(older(&last2, Some(13)), Older::End);
        assert_eq!(older(&last2, Some(50)), Older::Unknown("還沒到最舊一頁卻沒有下一頁連結"));
        // 整個看板只有一頁（最新一頁、不滿 25 篇、沒有下一頁）
        assert_eq!(older(&last2, None), Older::End);
        assert_eq!(list_path("Stock", Some(50)), "/bbs/Stock/page?n=50");
        assert_eq!(list_path("Stock", None), "/bbs/Stock/page");
    }

    const ARTICLE: &str = r#"<html><body>
<h1><span itemprop="headline"> [問卦] 朋友說美國平民 <span class="e7-full-title-appended-part">對黃人勳很反感</span><span><span class="v-chip"><span>已刪文</span></span></span></span></h1>
<div class="e7-head"><span class="e7-head-label">看板</span><span class="e7-head-content">Gossiping</span>
<span class="e7-head-label">作者</span><span class="e7-head-content"><a><span itemprop="name">Tapqou</span><span class="e7-head-small"> (三三三)</span></a></span>
<span class="e7-head-label">時間</span><span class="e7-head-content">5天前<meta itemprop="datePublished" content="2026-12-04T09:10:42.000Z"></span></div>
<div itemprop="articleBody" class="e7-main-content"><span class="">
真的假的
看 <a href="https://example.com/x" class="externalHref">https://example.com/x</a> 這個
<img src="https://i.imgur.com/a.jpg">
--
</span><span class=" f3">※ 發信站: 批踢踢實業坊(ptt.cc), 來自: 122.135.88.20 (日本)
※ 文章網址: </span><span><a href="https://www.ptt.cc/bbs/Gossiping/M.1796375442.A.F95.html"><span>https://www.ptt.cc/bbs/Gossiping/M.1796375442.A.F95.html</span></a></span><span class=" f3">
</span></div>
<div itemprop="comment"><div class="e7-left"><div>推</div></div><div class="e7-right"><div class="e7-author"><span>firemothra</span></div>
<div class="e7-recommend-message"><div><span class="">辛普森黃人</span></div></div><div class="e7-ipdatetime2"><span>12/04 17:11</span><span class="e7-floor">, 1F</span></div></div></div>
<div itemprop="articleBody" class="e7-main-content"><span class="">我有NVDA的股票
</span></div>
<div itemprop="comment"><div class="e7-left"><div>噓</div></div><div class="e7-right"><div class="e7-author"><span>bob</span></div>
<div class="e7-recommend-message"><div><span class="">不要</span></div></div><div class="e7-ipdatetime2"><span>1.168.47.157 12/04 17:12</span></div></div></div>
<div>還有 1409 則推文</div>
</body></html>"#;

    #[test]
    fn article() {
        let c = convert_article(ARTICLE, "Gossiping").unwrap();
        assert!(c.deleted && !c.recycled && c.truncated);
        let a = ptt::parse_article(&c.html).unwrap();
        assert_eq!(a.author, "Tapqou (三三三)");
        assert_eq!(a.title, "[問卦] 朋友說美國平民 對黃人勳很反感");
        assert_eq!(a.time_text, "Fri Dec  4 17:10:42 2026");
        assert_eq!(a.pushes.len(), 2);
        assert_eq!(a.pushes[0].tag.trim(), "推");
        assert_eq!(a.pushes[0].user_id, "firemothra");
        assert_eq!(a.pushes[0].content, "辛普森黃人");
        assert_eq!(a.pushes[0].time_text, "12/04 17:11");
        assert_eq!(a.pushes[1].ip.as_deref(), Some("1.168.47.157"));
        // 發信站的 IP 遮起來，另存
        assert!(a.body.contains("⟦ip:0⟧") && !a.body.contains("122.135.88.20"));
        assert_eq!(a.ips, vec!["122.135.88.20".to_string()]);
        // 推文之間作者的補充
        assert!(a.body.contains("⟦push:1⟧\n我有NVDA的股票"));
        assert!(a.links.contains(&"https://example.com/x".to_string()));
        assert!(!a.body.contains("imgur"));
    }

    /// 用真的 pttweb 頁面驗證（不放進版本庫）：PTTWEB_FIXTURES=<目錄> cargo test -- --ignored real_pages
    #[test]
    #[ignore]
    fn real_pages() {
        let dir = std::env::var("PTTWEB_FIXTURES").expect("PTTWEB_FIXTURES");
        let read = |f: &str| std::fs::read_to_string(format!("{dir}/{f}")).unwrap();
        let l = parse_list(&read("g3000000.html"), "Gossiping");
        println!("list: {} entries, older_n={:?}, first={:?}", l.entries.len(), l.older_n, l.entries.first());
        assert!(l.entries.len() >= 20 && l.older_n == Some(2999975));
        assert!(l.entries.iter().any(|e| e.recycled) && l.entries.iter().any(|e| e.deleted));
        for (f, board) in [("article.html", "Gossiping"), ("big.html", "Stock")] {
            let c = convert_article(&read(f), board).unwrap();
            let a = ptt::parse_article(&c.html).unwrap();
            println!(
                "{f}: author={:?} title={:?} time={:?} pushes={} ips={:?} links={} deleted={} truncated={}\nbody head: {:?}",
                a.author, a.title, a.time_text, a.pushes.len(), a.ips, a.links.len(), c.deleted, c.truncated,
                a.body.chars().take(120).collect::<String>()
            );
            assert!(!a.author.is_empty() && !a.title.is_empty() && !a.time_text.is_empty() && !a.pushes.is_empty());
        }
    }
}

