//! PTT 文章內文的結構：本文、簽名檔、系統行。
//!
//! PTT 文章結尾通常是：
//! ```text
//! 本文……
//! --            ← 簽名檔開始（有簽名檔才有）
//! 簽名檔（最多數行，常是 ANSI 圖）
//! --            ← 系統行開始
//! ※ 發信站: 批踢踢實業坊(ptt.cc), 來自: …
//! ※ 文章網址: …
//! ```
//! 簽名檔另外存（依 PTT ID），公開文章頁不顯示、裡面的圖片也不抓。

use regex::{Captures, Regex};
use std::sync::LazyLock;

/// 簽名檔最多幾行（超過就不當成簽名檔，避免把內文誤判掉）
const MAX_SIGNATURE_LINES: usize = 12;

pub struct Split {
    /// 本文（不含簽名檔與系統行）
    pub main: String,
    /// 簽名檔（去掉前後空行）；沒有則 None
    pub signature: Option<String>,
    /// 從「--」開始的系統行（發信站、文章網址、編輯紀錄）
    pub footer: Option<String>,
}

pub fn split(body: &str) -> Split {
    let lines: Vec<&str> = body.split('\n').collect();
    let none = || Split { main: body.to_string(), signature: None, footer: None };
    let Some(f) = lines.iter().rposition(|l| l.starts_with("※ 發信站")) else { return none() };
    let Some(s2) = lines[..f].iter().rposition(|l| l.trim() == "--") else { return none() };
    // 「--」和發信站之間只能是空行
    if lines[s2 + 1..f].iter().any(|l| !l.trim().is_empty()) {
        return none();
    }
    let footer = Some(lines[s2..].join("\n"));
    let sig = lines[..s2].iter().rposition(|l| l.trim() == "--").and_then(|s1| {
        let content: Vec<&str> = lines[s1 + 1..s2].to_vec();
        let n = content.iter().filter(|l| !l.trim().is_empty()).count();
        (n > 0 && content.len() <= MAX_SIGNATURE_LINES).then_some((s1, content.join("\n").trim_matches('\n').to_string()))
    });
    match sig {
        Some((s1, text)) => Split {
            main: lines[..s1].join("\n").trim_end().to_string(),
            signature: Some(text),
            footer,
        },
        None => Split { main: lines[..s2].join("\n").trim_end().to_string(), signature: None, footer },
    }
}

/// 搜尋摘要用：只有本文（不含簽名檔、系統行，也去掉爬蟲標記 `⟦push:N⟧` 那幾行）
pub fn main_text(body: &str) -> String {
    split(body).main.split('\n').filter(|l| !(l.starts_with("⟦push:") && l.ends_with('⟧'))).collect::<Vec<_>>().join("\n")
}

/// 公開顯示用：本文＋系統行（不含簽名檔）
pub fn without_signature(body: &str) -> String {
    let s = split(body);
    match s.footer {
        Some(f) => format!("{}\n\n{}", s.main, f),
        None => s.main,
    }
}

/// 從「作者」欄位取出 PTT ID（「comp2468 (ilikemiku)」→「comp2468」）
pub fn author_id(author: &str) -> Option<&str> {
    let id = author.split_whitespace().next()?;
    (id.len() <= 16 && id.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(id)
}

/// 文字形式的推文行：「推 帳號: 內容    1.2.3.4 12/13 00:53」（IP 可能沒有、或已換成 `⟦ip:N⟧`）。
///
/// 作者編輯過文章時，PTT 網頁版會把編輯紀錄之後的推文當成普通文字（不在 `div.push` 裡）；
/// 作者在內文引用推文也是這個樣子。這種行要和推文一樣處理：帳號照公開站規則遮蔽、IP 不顯示。
pub struct PushLine<'a> {
    pub tag: char,
    pub user: &'a str,
    pub content: &'a str,
    pub ip: Option<&'a str>,
    /// 「12/13 00:53」
    pub time: &'a str,
}

fn is_time(t: &str) -> bool {
    let b = t.as_bytes();
    b.len() == 11 && b[2] == b'/' && b[5] == b' ' && b[8] == b':' && [0, 1, 3, 4, 6, 7, 9, 10].iter().all(|&i| b[i].is_ascii_digit())
}

fn is_ip(t: &str) -> bool {
    if t.starts_with("⟦ip:") && t.ends_with('⟧') {
        return true;
    }
    let parts: Vec<&str> = t.split('.').collect();
    parts.len() == 4 && parts.iter().all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// 每段 1～3 位數、0～255 的 IPv4
fn valid_ipv4(t: &str) -> bool {
    let parts: Vec<&str> = t.split('.').collect();
    parts.len() == 4 && parts.iter().all(|p| (1..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok_and(|n| n <= 255))
}

/// 結尾黏在文字後面的 IPv4：取結尾的數字與點，從最長的開始找第一個合法的
fn fused_ip(s: &str) -> Option<&str> {
    let start = s.len() - s.bytes().rev().take_while(|b| b.is_ascii_digit() || *b == b'.').count();
    let tail = &s[start..];
    (0..tail.len()).filter(|&i| tail.as_bytes()[i].is_ascii_digit()).map(|i| &tail[i..]).find(|t| valid_ipv4(t))
}

pub fn parse_push_line(line: &str) -> Option<PushLine<'_>> {
    let line = line.trim_end();
    let tag = line.chars().next().filter(|c| matches!(c, '推' | '噓' | '→'))?;
    let rest = line[tag.len_utf8()..].strip_prefix(' ')?;
    let (user, rest) = rest.split_once(':')?;
    let user = user.trim();
    if !(2..=12).contains(&user.len()) || !user.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    if rest.len() < 11 || !line.is_char_boundary(line.len() - 11) {
        return None;
    }
    let time = &line[line.len() - 11..];
    if !is_time(time) {
        return None;
    }
    // 去掉時間；再看最後一個字是不是 IP
    let before = rest[..rest.len() - 11].trim_end();
    let (content, ip) = match before.rsplit_once(char::is_whitespace) {
        Some((c, t)) if is_ip(t) => (c, Some(t)),
        None if is_ip(before) => ("", Some(before)),
        // 內容太長時 PTT 把內容直接接在 IP 前面（IP 欄位位置固定）：「代買~~~1.2.3.4」
        _ => match fused_ip(before) {
            Some(ip) => (&before[..before.len() - ip.len()], Some(ip)),
            None => (before, None),
        },
    };
    Some(PushLine { tag, user, content: content.trim(), ip, time })
}

/// 內文裡文字形式的推文行：帳號用 `mask_user` 處理（公開站遮蔽、會員保留），IP 一律拿掉
pub fn redact_push_lines(body: &str, mask_user: impl Fn(&str) -> String) -> String {
    body.split('\n')
        .map(|l| match parse_push_line(l) {
            Some(p) => format!("{} {}: {} {}", p.tag, mask_user(p.user), p.content, p.time),
            None => l.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

static RE_IP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b\d{1,3}(?:\.\d{1,3}){3}\b").unwrap());
/// 會帶 IP 的行：系統行（編輯、轉錄者、發信站、From）與推文行。前面可以有引用符號
static RE_IP_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"※\s*(?:編輯|轉錄者|發信站)|◆\s*From|^[\s:>]*(?:推|噓|→)\s+[A-Za-z][A-Za-z0-9]{1,11}\s*:.*\d{1,2}/\d{1,2}").unwrap()
});

/// 引用別人文章時一起帶進內文的系統行、推文行（「: ※ 編輯: abc (1.2.3.4 臺灣)」）：IP 拿掉
pub fn redact_line_ips(body: &str) -> String {
    body.split('\n')
        .map(|l| if RE_IP_LINE.is_match(l) { RE_IP.replace_all(l, "(隱藏)") } else { l.into() })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 引述行：「※ 引述《abc (暱稱)》之銘言」，《》前後可能有空白，暱稱裡可能還有括號
static RE_ID_QUOTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"※[ \t]*引述[ \t]*《[ \t]*([A-Za-z0-9]+)[^\n]*?》[ \t]*之[ \t]*銘言").unwrap());
/// 系統行：「※ 編輯: abc (…)」「※ 轉錄者: abc (…)」
static RE_ID_EDIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(※[ \t]*(?:編輯|轉錄者)[ \t]*[:：][ \t]*)([A-Za-z][A-Za-z0-9]+)").unwrap());
/// 「※ abc:轉錄至看板 …」
static RE_ID_FORWARD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(※[ \t]*)([A-Za-z][A-Za-z0-9]+)([ \t]*[:：][ \t]*轉錄至)").unwrap());
/// 轉錄信頭：「作者: abc (暱稱) 看板: …」
static RE_ID_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^([ \t:>│]*作者[ \t]*[:：]?[ \t]*)([A-Za-z][A-Za-z0-9]+)(?:[ \t]*\([^\n]*\))?([ \t]*(?:看板|站內))").unwrap()
});
/// 引用的推文行：「: 推 abc: …」；「→」常被拿來當條列符號，要有結尾的日期才算
static RE_ID_PUSH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^([ \t:>]*(?:推|噓)[ \t]+)([A-Za-z][A-Za-z0-9]{1,11})([ \t]*:)").unwrap()
});
static RE_ID_ARROW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^([ \t:>]*→[ \t]+)([A-Za-z][A-Za-z0-9]{1,11})([ \t]*:[^\n]*\d{1,2}/\d{1,2}(?:[ \t]+\d{1,2}:\d{2})?[ \t]*)$").unwrap()
});

/// 內文裡所有寫著 PTT ID 的固定格式（引述、編輯、轉錄、信頭、引用的推文）：ID 用 `mask` 處理，暱稱拿掉
pub fn mask_body_ids(body: &str, mask: impl Fn(&str) -> String) -> String {
    let s = RE_ID_QUOTE.replace_all(body, |c: &Captures| format!("※ 引述《{}》之銘言", mask(&c[1])));
    let s = RE_ID_EDIT.replace_all(&s, |c: &Captures| format!("{}{}", &c[1], mask(&c[2])));
    let mut s = s.into_owned();
    for re in [&RE_ID_FORWARD, &RE_ID_HEADER, &RE_ID_PUSH, &RE_ID_ARROW] {
        s = re.replace_all(&s, |c: &Captures| format!("{}{}{}", &c[1], mask(&c[2]), &c[3])).into_owned();
    }
    s
}

// ---------- 列表用的 3 行智慧內容預覽（跳過各板發文／新聞模板、引文、空行與網址，直達正文） ----------

fn display_cols(s: &str) -> usize {
    s.chars().map(|c| if (c as u32) > 0x7f { 2 } else { 1 }).sum()
}

fn strip_urls(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(pos) = rest.find("http://").into_iter().chain(rest.find("https://")).min() {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        let end = after
            .char_indices()
            .find(|&(_, c)| c.is_whitespace() || matches!(c, '）' | '】' | '」' | '』' | '》' | '>' | ')' | ']'))
            .map(|(i, _)| i)
            .unwrap_or(after.len());
        rest = &after[end..];
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_num_prefix(s: &str) -> &str {
    let s = s.trim_start();
    let s = s.strip_prefix('(').or_else(|| s.strip_prefix('（')).unwrap_or(s);
    let digits = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || digits > 2 {
        return s;
    }
    let rest = &s[digits..];
    let rest = rest
        .strip_prefix('.')
        .or_else(|| rest.strip_prefix('、'))
        .or_else(|| rest.strip_prefix(')'))
        .or_else(|| rest.strip_prefix('）'))
        .unwrap_or(rest);
    rest.trim_start()
}

fn split_label(s: &str) -> Option<(&str, &str)> {
    for sep in ['：', ':', '︰'] {
        if let Some((k, v)) = s.split_once(sep) {
            return Some((k.trim(), v.trim()));
        }
    }
    None
}

fn norm_title_core(mut s: &str) -> String {
    loop {
        let t = s.trim_start();
        if let Some(r) = t.strip_prefix("Re:").or_else(|| t.strip_prefix("re:")).or_else(|| t.strip_prefix("Fw:")).or_else(|| t.strip_prefix("fw:")) {
            s = r;
            continue;
        }
        if let Some(r) = t.strip_prefix('[') {
            if let Some(end) = r.find(']') {
                s = &r[end + 1..];
                continue;
            }
        }
        if let Some(r) = t.strip_prefix('【') {
            if let Some(end) = r.find('】') {
                s = &r[end + '】'.len_utf8()..];
                continue;
            }
        }
        s = t;
        break;
    }
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

fn is_box_or_decor(c: char) -> bool {
    matches!(
        c,
        '-' | '=' | '_' | '~' | '*' | '＊' | '★' | '☆' | '◆' | '◇' | '■' | '□' | '▲' | '▼' | '△' | '▽'
            | '─' | '━' | '═' | '│' | '┃' | '╬' | '╠' | '╣' | '╦' | '╩' | '╪' | '╫' | '╱' | '╲' | '╳'
            | '—' | '–' | '￣' | '＿'
    ) || ('\u{2500}'..='\u{259F}').contains(&c)
}

fn is_news_body_marker(s: &str) -> Option<&str> {
    let u = strip_num_prefix(s);
    for kw in ["完整新聞內文", "完整新聞內容", "原文內容", "原文內文", "新聞內文", "新聞內容"] {
        if let Some(rest) = u.strip_prefix(kw) {
            let rest = rest.trim_start().trim_start_matches(['：', ':', '︰']).trim();
            return Some(rest);
        }
    }
    None
}

fn is_news_meta_marker(s: &str) -> bool {
    let u = strip_num_prefix(s);
    [
        "媒體來源", "新聞來源", "新聞網址", "原文連結", "原文網址",
        "原文標題", "原文來源", "記者署名", "完整新聞標題",
    ]
    .iter()
    .any(|kw| u.starts_with(kw))
}

fn is_standalone_media(s: &str) -> bool {
    matches!(
        s,
        "中央社" | "中央通訊社" | "三立新聞網" | "SET三立新聞網" | "ETtoday新聞雲" | "ETtoday"
            | "TVBS" | "TVBS新聞網" | "自由時報" | "聯合報" | "聯合新聞網" | "udn" | "中時新聞網"
            | "中國時報" | "鉅亨網" | "鉅亨網新聞中心" | "經濟日報" | "工商時報" | "鏡週刊"
            | "壹蘋新聞網" | "NOWnews" | "今日新聞" | "民視新聞網" | "東森新聞" | "東森新聞雲"
            | "風傳媒" | "太報" | "Newtalk新聞" | "新頭殼" | "ithome" | "iThome" | "公視新聞網"
    )
}

fn is_opening_dateline_or_byline(s: &str, nchars: usize) -> bool {
    if nchars > 42 {
        return false;
    }
    if is_standalone_media(s) {
        return true;
    }
    if (s.starts_with("首頁") || s.starts_with("即時")) && (s.contains('/') || s.contains('＞') || s.contains('>')) && nchars <= 24 {
        return true;
    }
    // 時間列：2026/12/20 09:09（12/20 09:47 更新）、發布: 2026/12/19 09:30 By 溫振甫、2026-12-19 11:19
    let d = s.strip_prefix("發布:").or_else(|| s.strip_prefix("發布：")).map(str::trim_start).unwrap_or(s);
    if d.len() >= 10 && d.as_bytes()[..4].iter().all(|b| b.is_ascii_digit()) && matches!(d.as_bytes()[4], b'/' | b'-' | b'.') {
        let cjk = d.chars().filter(|&c| ('\u{4e00}'..='\u{9fff}').contains(&c)).count();
        if cjk <= 8 {
            return true;
        }
    }
    if nchars <= 36 {
        if s.starts_with("記者") || s.starts_with("文／") || s.starts_with("文/") || s.starts_with("編譯") {
            return true;
        }
        if s.contains("／綜合報導") || s.contains("/綜合報導") || s.contains("／即時報導") || s.contains("/即時報導") {
            return true;
        }
        if s.contains("記者") && (s.contains("報導") || s.contains("攝影") || s.ends_with('電')) {
            return true;
        }
    }
    // 圖說列：（中央社檔案照片）、（圖／翻攝畫面）、(封面圖/…提供)
    if ["照片）", "照片)", "畫面）", "畫面)", "提供）", "提供)", "翻攝）", "翻攝)", "攝）", "攝)"]
        .iter()
        .any(|suf| s.ends_with(suf))
    {
        return true;
    }
    false
}

fn strip_wire_agency_prefix(s: &str) -> &str {
    let trimmed = s.trim_start();
    let Some((open, close)) = trimmed.starts_with('（').then_some(('（', '）')).or_else(|| trimmed.starts_with('(').then_some(('(', ')'))) else {
        return trimmed;
    };
    let inner = &trimmed[open.len_utf8()..];
    if let Some(end) = inner.find(close) {
        let tag = &inner[..end];
        if tag.chars().count() <= 28 && (tag.contains("記者") || tag.contains("報導") || tag.contains("中央社") || tag.ends_with('電')) {
            let after = inner[end + close.len_utf8()..].trim_start();
            if !after.is_empty() {
                return after;
            }
        }
    }
    trimmed
}

/// 擷取列表卡片／文章列用的約 3 行純文字預覽（跳過開頭空行、引文、新聞與各板公版欄位、重複標題、純網址與簽名檔）
pub fn excerpt(title: Option<&str>, body: &str, max_chars: usize) -> Option<String> {
    if max_chars == 0 {
        return None;
    }
    let main = split(body).main;
    let mut raw_lines: Vec<&str> = Vec::new();
    for l in main.split('\n') {
        let t = l.trim();
        if t.starts_with("⟦push:") && t.ends_with('⟧') {
            break;
        }
        raw_lines.push(l.trim_end_matches('\r'));
    }
    // 去掉結尾手機 App 發信簽名（----- / Sent from JPTT ...）
    if raw_lines.len() >= 2 {
        let last_non_empty = raw_lines.iter().rposition(|l| !l.trim().is_empty());
        if let Some(idx) = last_non_empty {
            let lt = raw_lines[idx].trim();
            if lt.starts_with("Sent from ") || lt.starts_with("發自我的") {
                raw_lines.truncate(idx);
                if let Some(sep_idx) = raw_lines.iter().rposition(|l| !l.trim().is_empty()) {
                    if raw_lines[sep_idx].trim().chars().all(|c| c == '-' || c == '─') {
                        raw_lines.truncate(sep_idx);
                    }
                }
            }
        }
    }

    // 預掃描前 45 行：有沒有「4.完整新聞內文 / 原文內容」或公開資訊觀測站「7.發生緣由」
    let scan_end = raw_lines.len().min(45);
    let news_body_idx = (0..scan_end).find(|&k| is_news_body_marker(raw_lines[k].trim()).is_some());
    let has_mops = (0..scan_end).any(|k| strip_num_prefix(raw_lines[k].trim()).starts_with("事實發生日"));
    let mops_reason_idx = if has_mops {
        (0..scan_end).find(|&k| strip_num_prefix(raw_lines[k].trim()).starts_with("發生緣由"))
    } else {
        None
    };

    let title_norm = title.map(norm_title_core).unwrap_or_default();
    let title_norm_chars = title_norm.chars().count();

    let mut out = String::new();
    let mut out_chars = 0usize;
    let mut prev_hard_wrap = false;
    let mut prev_full = false;
    let mut prev_was_quote = false;
    let mut prev_raw_cols = 0usize;
    let mut skip_next_a = false;

    let mut i = 0usize;
    while i < raw_lines.len() && out_chars < max_chars {
        let raw = raw_lines[i];
        let t = raw.trim();
        let raw_cols = display_cols(raw);

        if t.is_empty() {
            prev_hard_wrap = false;
            i += 1;
            continue;
        }

        // 1. 結構化新聞欄位跳躍（1.媒體來源..3.完整新聞標題 → 直接跳到 4.完整新聞內文）
        if let Some(bi) = news_body_idx {
            if i < bi && (is_news_meta_marker(t) || t.starts_with("文章標題 請使用 原新聞標題")) {
                i = bi;
                continue;
            }
            if i == bi {
                let rem = is_news_body_marker(t).unwrap_or("");
                i += 1;
                if rem.is_empty() {
                    continue;
                }
                // 同一行冒號後直接有內文
                let cleaned = strip_urls(rem);
                if !cleaned.is_empty() {
                    let text = if out.is_empty() { strip_wire_agency_prefix(&cleaned) } else { cleaned.as_str() };
                    for ch in text.chars() {
                        if out_chars >= max_chars { break; }
                        out.push(ch);
                        out_chars += 1;
                    }
                    prev_full = raw_cols == 78 && !raw.ends_with(char::is_whitespace);
                    prev_hard_wrap = raw_cols >= 66;
                }
                continue;
            }
        }
        // 公開資訊觀測站重訊（保留開頭作者短評，跳過 1.標題/來源/事實發生日..6.報導內容 → 直達 7.發生緣由）
        if let Some(ri) = mops_reason_idx {
            let u = strip_num_prefix(t);
            if i < ri && (u.starts_with("標題：") || u.starts_with("標題:") || u.starts_with("事實發生日") || u.starts_with("來源：") || u.starts_with("來源:")) {
                i = ri;
                continue;
            }
            if i == ri {
                i += 1;
                if let Some((_, v)) = split_label(u) {
                    let cleaned = strip_urls(v);
                    if !cleaned.is_empty() {
                        if !out.is_empty() { out.push(' '); out_chars += 1; }
                        for ch in cleaned.chars() {
                            if out_chars >= max_chars { break; }
                            out.push(ch);
                            out_chars += 1;
                        }
                    }
                }
                continue;
            }
        }

        // 2. 引言區塊（※ 引述《…》、: 引文、> 引文，以及引文內自動折行尾巴）
        if t.starts_with("※ 引述") || t.starts_with(':') || t.starts_with('>') {
            prev_was_quote = true;
            prev_raw_cols = raw_cols;
            i += 1;
            continue;
        }
        if prev_was_quote && prev_raw_cols >= 66 {
            let next_is_quote = raw_lines[i + 1..]
                .iter()
                .map(|l| l.trim())
                .find(|l| !l.is_empty())
                .is_some_and(|l| l.starts_with(':') || l.starts_with('>'));
            if next_is_quote {
                prev_raw_cols = raw_cols;
                i += 1;
                continue;
            }
        }
        prev_was_quote = false;

        // 3. 系統行、版規提示（※ … ※）、內嵌推文行、手機簽名
        if t.starts_with("※ 發信站")
            || t.starts_with("※ 文章網址")
            || t.starts_with("※ 編輯:")
            || t.starts_with("※ 轉錄者:")
            || t.starts_with("※ [本文轉錄自")
            || (t.starts_with('※') && t.ends_with('※') && t.chars().count() > 2)
            || (t.starts_with('※') && t.contains("轉錄至看板"))
            || t.starts_with("Sent from ")
            || t.starts_with("發自我的")
            || parse_push_line(raw).is_some()
        {
            i += 1;
            continue;
        }
        // 新聞結尾的「5.完整新聞連結」以後不放進預覽
        if strip_num_prefix(t).starts_with("完整新聞連結") {
            break;
        }

        // 4. 轉錄信頭與各板固定聲明／問答模板
        if i < 12 && (((t.starts_with("作者:") || t.starts_with("作者 ")) && t.contains("看板")) || t.starts_with("標題:") || t.starts_with("時間:")) {
            i += 1;
            continue;
        }
        if skip_next_a {
            skip_next_a = false;
            if t.starts_with("A:") || t.starts_with("A：") {
                i += 1;
                continue;
            }
        }
        if t.starts_with("Q:文章作者與業者") || t.starts_with("Q：文章作者與業者") {
            skip_next_a = true;
            i += 1;
            continue;
        }
        if t.starts_with("備註請放最後面")
            || t.starts_with("本人同意並願意遵守現行法律")
            || t.starts_with("本人願意為本文內容負責")
            || t.starts_with("本文僅授權發表於PTT")
            || t.starts_with("*此為代發文")
            || t.starts_with("〔本文已經過")
            || t.starts_with("【本文已經過")
            || t.starts_with("(本文已經過")
            || t.starts_with("I do not own these pics")
        {
            i += 1;
            continue;
        }

        // Stock [標的] 前置重複欄位（標的／分類／分析/正文）
        if i < 15 {
            let u = strip_num_prefix(t);
            if let Some((k, v)) = split_label(u) {
                if matches!(k, "標的" | "分類") && v.chars().count() <= 24 {
                    i += 1;
                    continue;
                }
                if matches!(k, "分析/正文" | "分析" | "正文" | "內文" | "原文內容") && v.is_empty() {
                    i += 1;
                    continue;
                }
            }
        }

        // 5. 移除網址並過濾純分隔線／ANSI 框線圖／純編號空殼
        let cleaned = strip_urls(t);
        if cleaned.is_empty() {
            prev_hard_wrap = false;
            i += 1;
            continue;
        }
        let u_clean = strip_num_prefix(&cleaned);
        if u_clean.is_empty()
            || matches!(
                u_clean.trim_end_matches(['：', ':', '︰']),
                "原文連結" | "原文網址" | "新聞網址" | "新聞連結" | "新聞出處" | "縮" | "全文如下，部落格好讀版" | "相關新聞連結如下" | "附上照片"
            )
        {
            prev_hard_wrap = false;
            i += 1;
            continue;
        }
        let alnum = cleaned.chars().filter(|c| c.is_alphanumeric()).count();
        let decor = cleaned.chars().filter(|&c| is_box_or_decor(c)).count();
        if alnum == 0 || decor > alnum {
            prev_hard_wrap = false;
            i += 1;
            continue;
        }

        // 6. 開頭段落專屬過濾（還沒收集到正文前：跳過與標題重複的新聞標題、記者時間列、圖說與無意義起手語）
        let line_chars = cleaned.chars().count();
        if out_chars < 12 {
            let trimmed_filler = cleaned.trim_end_matches(['！', '!', '。', '～', '~', '，', ',', '？', '?', '啦', '喔', '欸', '呢']);
            if matches!(trimmed_filler, "如題" | "乳題" | "餓死抬頭" | "安安" | "大家安安" | "各位安安" | "大家好" | "RT" | "rt" | "不囉嗦先上圖") {
                i += 1;
                continue;
            }
            if is_opening_dateline_or_byline(&cleaned, line_chars) {
                i += 1;
                continue;
            }
            if title_norm_chars >= 5 && line_chars <= 56 {
                let ln = norm_title_core(&cleaned);
                let ln_chars = ln.chars().count();
                if ln_chars >= 5 && (ln.starts_with(&title_norm) || title_norm.starts_with(&ln) || (title_norm_chars >= 8 && ln.contains(&title_norm))) {
                    i += 1;
                    continue;
                }
            }
            // 「作者:斜槓青年」或「新聞出處:中天新聞網」這類短欄位
            if line_chars <= 24 {
                if let Some((k, _)) = split_label(&cleaned) {
                    if matches!(k, "作者" | "記者" | "撰文" | "攝影" | "新聞出處" | "新聞來源" | "媒體來源" | "原文來源" | "原文作者") {
                        i += 1;
                        continue;
                    }
                }
            }
        }

        // 7. 接進摘要（處理 PTT ~78 byte 硬斷行 vs 自然分段）
        let piece = if out.is_empty() { strip_wire_agency_prefix(&cleaned) } else { cleaned.as_str() };
        if piece.is_empty() {
            i += 1;
            continue;
        }
        if !out.is_empty() {
            let last_ch = out.chars().last().unwrap_or(' ');
            let first_ch = piece.chars().next().unwrap_or(' ');
            // 寫滿 78 欄才把英文字視為被硬切，77 欄可能剛好在兩個字之間。
            let split_word = prev_full && !raw.starts_with(char::is_whitespace) && last_ch.is_ascii_alphanumeric() && first_ch.is_ascii_alphanumeric();
            let join_direct = prev_hard_wrap && (!last_ch.is_ascii() || !first_ch.is_ascii() || split_word);
            if !join_direct && !last_ch.is_whitespace() {
                out.push(' ');
                out_chars += 1;
            }
        }
        for ch in piece.chars() {
            if out_chars >= max_chars {
                break;
            }
            out.push(ch);
            out_chars += 1;
        }
        let ends_punct = out.chars().last().is_some_and(|c| matches!(c, '。' | '！' | '？' | '!' | '?' | '；' | '：' | ':'));
        prev_full = raw_cols == 78 && !raw.ends_with(char::is_whitespace);
        prev_hard_wrap = raw_cols >= 66 && !ends_punct;
        i += 1;
    }

    let res = out.trim().to_string();
    (!res.is_empty()).then_some(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WITH_SIG: &str = "然後還換了新的視覺圖\n\nhttps://pbs.twimg.com/media/a.jpg\n\n--\n在這邊簽個名，\n就能實現願望喔！ https://i.imgur.com/sig.png\n\n--\n※ 發信站: 批踢踢實業坊(ptt.cc), 來自: ⟦ip:0⟧ (臺灣)\n※ 文章網址: https://www.ptt.cc/bbs/C_Chat/M.1.A.CBE.html";
    const NO_SIG: &str = "大家怎摸看\n-----\nSent from JPTT on my iPhone\n\n--\n※ 發信站: 批踢踢實業坊(ptt.cc), 來自: ⟦ip:0⟧ (臺灣)\n※ 文章網址: https://www.ptt.cc/bbs/Gossiping/M.1.A.AB2.html";

    #[test]
    fn push_lines_in_text() {
        let p = parse_push_line("推 Alexchen0704: http://i.imgur.com/Dt6xjcb.jpg      42.79.130.159 12/13 00:53").unwrap();
        assert_eq!((p.tag, p.user, p.content, p.ip, p.time), ('推', "Alexchen0704", "http://i.imgur.com/Dt6xjcb.jpg", Some("42.79.130.159"), "12/13 00:53"));
        let p = parse_push_line("→ abc12: 測試留言 12/13 00:23").unwrap();
        assert_eq!((p.content, p.ip), ("測試留言", None));
        let p = parse_push_line("噓 abc12:  ⟦ip:3⟧ 12/13 00:23").unwrap();
        assert_eq!((p.content, p.ip), ("", Some("⟦ip:3⟧")));
        for not in ["推薦這篇", "推 這是內文: 不是推文", "→ a: 太短的帳號 12/13 00:23", "推 abc12: 沒有時間", "※ 編輯: abc (1.2.3.4 臺灣), 12/13/2026"] {
            assert!(parse_push_line(not).is_none(), "{not}");
        }
        let p = parse_push_line("推 norehearsal: 很有效率的代買~~~1.172.36.10 12/19 20:19").unwrap();
        assert_eq!((p.content, p.ip), ("很有效率的代買~~~", Some("1.172.36.10")));
        let p = parse_push_line("推 smalltz91: 有溫度的矽膠娃娃111.250.1.2 12/04 11:54").unwrap();
        assert_eq!(p.ip, Some("111.250.1.2"));
        let out = redact_push_lines("本文\n推 Alexchen0704: 好 42.79.130.159 12/13 00:53\n結尾", |u| format!("{}XXX", &u[..3]));
        assert_eq!(out, "本文\n推 AleXXX: 好 12/13 00:53\n結尾");
    }

    #[test]
    fn masks_ids_in_system_lines() {
        let m = |b: &str| mask_body_ids(b, |u| format!("{}XXX", u.chars().take(3).collect::<String>()));
        for (from, to) in [
            ("※ 引述《wei115 (社畜)》之銘言：", "※ 引述《weiXXX》之銘言："),
            (": ※ 引述 《wei115 (a(b))》 之銘言：", ": ※ 引述《weiXXX》之銘言："),
            ("※ 編輯: octobird ((隱藏) 臺灣), 12/19/2026 18:09:18", "※ 編輯: octXXX ((隱藏) 臺灣), 12/19/2026 18:09:18"),
            ("※ 編輯: octobird       來自: (隱藏)       (12/19 18:09)", "※ 編輯: octXXX       來自: (隱藏)       (12/19 18:09)"),
            ("※ 轉錄者: octobird ((隱藏) 臺灣), 12/19/2026 18:09:18", "※ 轉錄者: octXXX ((隱藏) 臺灣), 12/19/2026 18:09:18"),
            ("※ octobird:轉錄至看板 Test      12/19 18:09", "※ octXXX:轉錄至看板 Test      12/19 18:09"),
            ("作者: octobird (暱稱(x)) 看板: Test", "作者: octXXX 看板: Test"),
            (" 作者  octobird (暱稱)      看板  Test ", " 作者  octXXX      看板  Test "),
            (": 推 octobird: 好 12/19 18:09", ": 推 octXXX: 好 12/19 18:09"),
            (": → octobird: 好 12/19 18:09", ": → octXXX: 好 12/19 18:09"),
        ] {
            assert_eq!(m(from), to);
        }
        for same in ["→ iPhone: 續航普通", "作者 Tolkien 的書", "※ 當新聞連結過長時，需提供短網址", "一般內文\n第二行"] {
            assert_eq!(m(same), same);
        }
        assert_eq!(redact_line_ips(": ※ 編輯: abc (1.2.3.4 臺灣), 12/19/2026\n: → abc: 好 5.6.7.8 12/19 18:09\n版本 1.2.3.4"),
                   ": ※ 編輯: abc ((隱藏) 臺灣), 12/19/2026\n: → abc: 好 (隱藏) 12/19 18:09\n版本 1.2.3.4");
    }

    #[test]
    fn splits_signature() {
        let s = split(WITH_SIG);
        assert!(s.main.ends_with("https://pbs.twimg.com/media/a.jpg"));
        assert_eq!(s.signature.as_deref(), Some("在這邊簽個名，\n就能實現願望喔！ https://i.imgur.com/sig.png"));
        assert!(s.footer.as_deref().unwrap().starts_with("--\n※ 發信站"));
        let pub_body = without_signature(WITH_SIG);
        assert!(!pub_body.contains("簽個名") && !pub_body.contains("sig.png"));
        assert!(pub_body.contains("※ 文章網址"));
        assert_eq!(main_text(WITH_SIG), "然後還換了新的視覺圖\n\nhttps://pbs.twimg.com/media/a.jpg");
        assert_eq!(main_text("本文\n⟦push:3⟧\n補充"), "本文\n補充");
    }

    #[test]
    fn no_signature() {
        let s = split(NO_SIG);
        assert!(s.signature.is_none());
        assert!(s.main.ends_with("Sent from JPTT on my iPhone"));
        assert_eq!(without_signature(NO_SIG).matches("Sent from JPTT").count(), 1);
        // 沒有發信站就原樣
        assert_eq!(split("只有內文\n--\n不是簽名").main, "只有內文\n--\n不是簽名");
        // 太長的不當簽名檔
        let long = format!("本文\n--\n{}\n--\n※ 發信站: x", vec!["行"; 20].join("\n"));
        assert!(split(&long).signature.is_none());
        assert_eq!(author_id("comp2468 (ilikemiku)"), Some("comp2468"));
        assert_eq!(author_id("壞 (x)"), None);
    }

    #[test]
    fn stock_template_and_english_wraps() {
        let start = "美國眾議院21日一致通過";
        let end = "（Export Controls Modernizat";
        let first = format!("{start}{}{end}", "X".repeat(78 - display_cols(start) - display_cols(end)));
        let body = format!("文章標題 請使用 原新聞標題 勿刪減或自創標題，違者4-1處分\n原文標題：\n標題\n原文內容：\n{first}\nion Act of 2026）");
        let text = excerpt(None, &body, 160).unwrap();
        assert!(text.starts_with(start) && text.contains("Modernization Act"), "{text}");
        let second = format!("{}（sine die\nadjournment）", "文".repeat(33) + "A");
        assert_eq!(display_cols(second.lines().next().unwrap()), 77);
        assert!(excerpt(None, &second, 160).unwrap().contains("sine die adjournment"));
    }

    #[test]
    fn smart_excerpts_across_board_templates() {
        // 1. Gossiping 6 段式新聞模板＋中央社麵包屑／重複標題／時間／圖說／電頭
        let g = "備註請放最後面 違者新聞文章刪除\n\n1.媒體來源:\n中央通訊社\n\n2.記者署名:\n中央社記者葉臻桃園18日電\n\n3.完整新聞標題:\n高中生辱罵導師丟桌椅挨告　一審判父母連帶賠10萬元\n\n4.完整新聞內文:\n首頁 / 社會\n高中生辱罵導師丟桌椅挨告　一審判父母連帶賠10萬元\n2026/12/18 17:00（12/18 22:05 更新）\n圖為台灣桃園地方法院。（中央社檔案照片）\n\n（中央社記者葉臻桃園18日電）桃園市1名謝姓高中導師提告，指某學生罵謝姓導師。\n\n5.完整新聞連結 (或短網址):\nhttps://www.cna.com.tw/news/1.aspx";
        let ex = excerpt(Some("[新聞] 高中生辱罵導師丟桌椅挨告　一審判父母連"), g, 120).unwrap();
        assert!(ex.starts_with("桃園市1名謝姓高中導師提告"), "got: {ex}");
        assert!(!ex.contains("完整新聞連結"));

        // 2. Stock 自由格式新聞＋PTT 78-byte 硬斷行無縫接合
        let st = "輝達遭控為亞馬遜800億美元GPU採購提供融資 做空機構質疑「循環融資」\n\n原文連結： https://reurl.cc/Qm959q\n\n鉅亨網新聞中心\n2026-12-19 11:19\n\n原文內容：\n\n做空機構Culper Research指出，輝達(NVDA-US)可能正在為亞馬遜(AMZN-US)採購GPU提供\n融資。這項潛在安排可能使股東面臨遠超市場預期的信用風險。";
        let ex = excerpt(Some("[新聞] 輝達遭控為亞馬遜800億美元GPU採購提供融"), st, 120).unwrap();
        assert!(ex.starts_with("做空機構Culper Research指出") && ex.contains("提供融資。"), "got: {ex}");

        // 3. Stock [標的] 模板
        let tg = "----------------------------------------------------\n標的：台指期貨\n分類：空\n分析/正文：\n前一篇文章有說到，不看好大盤直接站上4萬點！\n----\nSent from BePTT on my iPhone";
        let ex = excerpt(Some("[標的] 台指期空 站不上4萬點就給我下去"), tg, 120).unwrap();
        assert_eq!(ex, "前一篇文章有說到，不看好大盤直接站上4萬點！");

        // 4. Re: 回文（跳過引述區塊）
        let re = "※ 引述《Vincent0312 (SantiagoTW)》之銘言：\n: 來源: Nissan官方媒體網站\n: 1. Skyline僅花了26個月研發\n\n我覺得推文很多人嫌棄外觀是把Skyline和GT-R搞混了";
        let ex = excerpt(Some("Re: [情報] Nissan Skyline公開"), re, 120).unwrap();
        assert_eq!(ex, "我覺得推文很多人嫌棄外觀是把Skyline和GT-R搞混了");

        // 5. home-sale 賣屋法定聲明＋Lifeismoney 必填問答＋C_Chat 乳題／純圖網址
        let hs = "本人同意並願意遵守現行法律、本站使用者條款。\n本人願意為本文內容負責。\n本文僅授權發表於PTT實業坊。\n\n建物門牌：新竹縣 竹北市 成功八路\n房屋屋齡：12年";
        let ex = excerpt(Some("[賣/新竹/竹北] 高樓三房"), hs, 120).unwrap();
        assert_eq!(ex, "建物門牌：新竹縣 竹北市 成功八路 房屋屋齡：12年");

        let lm = "Q:文章作者與業者(提供優惠之廠商)之關係?\nA:義工\n\n終身每年免費一張門票\nhttp://i.imgur.com/zNOWFhf.jpg";
        let ex = excerpt(Some("[情報] 免費門票"), lm, 120).unwrap();
        assert_eq!(ex, "終身每年免費一張門票");

        let beauty = "1.https://i.urusai.cc/zuDXS.png\n2.https://i.urusai.cc/anT0A.png\nI do not own these pics, please follow twitter/Ins";
        assert_eq!(excerpt(Some("[正妹] Cosplay"), beauty, 120), None);
    }
}
