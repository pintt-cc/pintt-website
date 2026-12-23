//! 解析 moptt.tw（補舊文的歷史主力來源：2016–2026 涵蓋率極高、保留全部推文與推文 IP，不擋 18 禁看板）。
//!
//! - 文章網址：`/p/<看板>.<文章代碼>`（例如 `/p/Olympics_ISG.M.1722940966.A.321`）。
//! - 單一 SSR HTML 內嵌 React Router v7 的 turbo-stream 資料流：
//!   `window.__reactRouterContext.streamController.enqueue("...");`
//!   解開 `loaderData["routes/post"].post` 後取得標題、作者、UTC 時間、正文與全部推文，
//!   轉回 PTT 網頁版 HTML 格式交給 `ptt::parse_article`，連結擷取、IP 遮蔽與簽名檔處理皆與 PTT 本站一致。
//! - MoPTT 不保留 PTT 已刪文（回 404），且剛發幾小時內的新文推文快取可能尚未更新，
//!   因此只用來補 7 天以前的歷史舊文，遇到 404 或異常缺推文就退回其他來源處理。

use std::sync::LazyLock;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, FixedOffset, Utc};
use regex::Regex;
use scraper::{Html, Node};
use serde_json::{Map, Value};

static RE_ENQUEUE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"streamController\.enqueue\(("(?:[^"\\]|\\.)*")\);"#).unwrap());
static RE_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"https?://[A-Za-z0-9\-._~:/?#\[\]@!$&'()*+,;=%]+"#).unwrap()
});

pub fn article_path(board: &str, ptt_id: &str) -> String {
    format!("/p/{board}.{ptt_id}")
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// 把文字裡的純網址包成 `<a href>`（ptt::parse_article 靠 `<a>` 收集連結），其餘字元做 HTML 跳脫。
fn linkify_escaped(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    for m in RE_URL.find_iter(s) {
        out.push_str(&esc(&s[last..m.start()]));
        let url = m.as_str().trim_end_matches(|c| matches!(c, ')' | ']' | ',' | '.' | ';' | '!' | '?' | '\'' | '"'));
        let trail = &m.as_str()[url.len()..];
        if !url.is_empty() {
            let e = esc(url);
            out.push_str(&format!("<a href=\"{e}\">{e}</a>"));
        }
        out.push_str(&esc(trail));
        last = m.end();
    }
    out.push_str(&esc(&s[last..]));
    out
}

/// 把 MoPTT 內文（常含 `<span class="f3 hl">...</span>` 等 ANSI 標記）剝除標籤保留文字與換行，並把網址包成 `<a>`。
fn render_content(raw: &str) -> String {
    let frag = Html::parse_fragment(raw);
    let mut plain = String::with_capacity(raw.len());
    let mut stack = vec![frag.tree.root()];
    while let Some(node) = stack.pop() {
        match node.value() {
            Node::Text(t) => plain.push_str(t),
            Node::Element(e) => {
                if e.name() == "br" {
                    plain.push('\n');
                    continue;
                }
                if matches!(e.name(), "script" | "style" | "iframe" | "img" | "video" | "button") {
                    continue;
                }
                let kids: Vec<_> = node.children().collect();
                for child in kids.into_iter().rev() {
                    stack.push(child);
                }
            }
            _ => {
                let kids: Vec<_> = node.children().collect();
                for child in kids.into_iter().rev() {
                    stack.push(child);
                }
            }
        }
    }
    linkify_escaped(&plain)
}

/// PTT 文章頁「時間」欄的格式（台灣時間）：`Thu Dec  4 14:00:05 2026`
fn ptt_time(t: DateTime<Utc>) -> String {
    let tw = FixedOffset::east_opt(8 * 3600).expect("offset");
    t.with_timezone(&tw).format("%a %b %e %H:%M:%S %Y").to_string()
}

/// 解開 React Router v7 的 turbo-stream 扁平陣列。
/// 物件鍵 `_N` 代表陣列第 `N` 項的字串；整數值 `N` 代表陣列第 `N` 項（負數為 null/undefined）；
/// `["D", <ms或ISO>]` 為 Date 包裝。設深度上限避免惡意或異常資料遞迴爆棧。
fn decode_turbo(arr: &[Value], idx: usize, depth: u8) -> Value {
    if depth > 32 {
        return Value::Null;
    }
    let Some(v) = arr.get(idx) else { return Value::Null };
    decode_val(arr, v, depth)
}

fn decode_ref(arr: &[Value], v: &Value, depth: u8) -> Value {
    if depth > 32 {
        return Value::Null;
    }
    if let Some(i) = v.as_i64() {
        if i < 0 {
            return Value::Null;
        }
        return decode_turbo(arr, i as usize, depth + 1);
    }
    decode_val(arr, v, depth + 1)
}

fn decode_val(arr: &[Value], v: &Value, depth: u8) -> Value {
    if depth > 32 {
        return Value::Null;
    }
    match v {
        Value::Object(obj) => {
            let mut out = Map::with_capacity(obj.len());
            for (k, val) in obj {
                let key = if let Some(rest) = k.strip_prefix('_') {
                    if let Ok(ki) = rest.parse::<usize>() {
                        arr.get(ki).and_then(Value::as_str).unwrap_or(k).to_string()
                    } else {
                        k.clone()
                    }
                } else {
                    k.clone()
                };
                out.insert(key, decode_ref(arr, val, depth + 1));
            }
            Value::Object(out)
        }
        Value::Array(items) => {
            if items.len() == 2 && items[0].as_str() == Some("D") {
                return items[1].clone();
            }
            Value::Array(items.iter().map(|it| decode_ref(arr, it, depth + 1)).collect())
        }
        other => other.clone(),
    }
}

/// 從 MoPTT HTML 裡找出 `routes/post` 的 `post` 物件。
fn extract_post(html: &str) -> Result<Value> {
    for cap in RE_ENQUEUE.captures_iter(html) {
        let Ok(payload_str) = serde_json::from_str::<String>(&cap[1]) else { continue };
        if !payload_str.contains("routes/post") {
            continue;
        }
        let arr: Vec<Value> = serde_json::from_str(&payload_str).context("moptt：turbo-stream JSON 解析失敗")?;
        if arr.is_empty() {
            continue;
        }
        let root = decode_turbo(&arr, 0, 0);
        if let Some(post) = root
            .get("loaderData")
            .and_then(|d| d.get("routes/post"))
            .and_then(|r| r.get("post"))
            .filter(|p| p.is_object())
        {
            return Ok(post.clone());
        }
    }
    bail!("moptt：找不到 routes/post 資料")
}

/// 把 MoPTT 頁面轉成 PTT 網頁版 HTML（給 `ptt::parse_article` 解析）。
pub fn convert_article(html: &str, board: &str) -> Result<String> {
    let post = extract_post(html)?;
    let title = post.get("title").and_then(Value::as_str).unwrap_or("").trim();
    let author = post.get("author").and_then(Value::as_str).unwrap_or("").trim();
    let content = post.get("content").and_then(Value::as_str).unwrap_or("");
    if title.is_empty() && content.trim().is_empty() {
        bail!("moptt：文章內容為空");
    }
    let published = post
        .get("timestamp")
        .and_then(|v| {
            v.as_str()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok().map(|t| t.with_timezone(&Utc)))
                .or_else(|| v.as_i64().and_then(DateTime::from_timestamp_millis))
        })
        .map(ptt_time)
        .unwrap_or_default();

    let mut out = String::from("<div id=\"main-content\">");
    for (tag, val) in [("作者", author), ("看板", board), ("標題", title), ("時間", published.as_str())] {
        out.push_str(&format!(
            "<div class=\"article-metaline\"><span class=\"article-meta-tag\">{tag}</span><span class=\"article-meta-value\">{}</span></div>",
            esc(val)
        ));
    }
    out.push_str(&render_content(content));
    if !out.ends_with('\n') {
        out.push('\n');
    }

    if let Some(items) = post.get("comments").and_then(|c| c.get("items")).and_then(Value::as_array) {
        for item in items {
            let user = item.get("user").and_then(Value::as_str).unwrap_or("").trim();
            if user.is_empty() {
                continue;
            }
            let tag = item.get("tag").and_then(Value::as_str).unwrap_or("→").trim();
            let msg = item.get("content").and_then(Value::as_str).unwrap_or("");
            let date = item.get("date").and_then(Value::as_str).unwrap_or("").trim();
            out.push_str(&format!(
                "<div class=\"push\"><span class=\"push-tag\">{} </span><span class=\"push-userid\">{}</span><span class=\"push-content\">: {}</span><span class=\"push-ipdatetime\"> {}\n</span></div>",
                esc(tag),
                esc(user),
                linkify_escaped(msg.trim()),
                esc(date)
            ));
        }
    }
    out.push_str("</div>");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ptt;

    #[test]
    fn converts_turbo_stream_post() {
        // 模擬 React Router v7 turbo-stream 結構
        let arr = serde_json::json!([
            {"_1": 2},
            "loaderData",
            {"_3": 4},
            "routes/post",
            {"_5": 6},
            "post",
            {"_7": 8, "_9": 10, "_11": 12, "_13": 14, "_15": 16},
            "title",
            "[LIVE] 桌球 男子團體8強賽 臺灣 VS 日本",
            "author",
            "dream2000",
            "timestamp",
            "2024-08-06T10:42:41.000Z",
            "content",
            "\n<span class=\"f3 hl\">即時成績：</span>\nhttps://olympics.com/zh/paris-2024\n內文第二行\n",
            "comments",
            {"_17": 18},
            "items",
            [19, 20],
            {"_21": 22, "_23": 24, "_25": 26, "_27": 28},
            {"_21": 29, "_23": 30, "_25": 31, "_27": 32},
            "tag", "推", "user", "ylangylang", "content", "加油！ https://example.com/a", "date", "42.72.203.44 08/06 18:43",
            "噓", "bob", "普通", "1.168.1.2 08/06 18:45"
        ]);
        let payload_json = serde_json::to_string(&arr).unwrap();
        let js_str = serde_json::to_string(&payload_json).unwrap();
        let html = format!(
            "<html><body><script>window.__reactRouterContext.streamController.enqueue({js_str});</script></body></html>"
        );

        let ptt_html = convert_article(&html, "Olympics_ISG").unwrap();
        let art = ptt::parse_article(&ptt_html).unwrap();
        assert_eq!(art.title, "[LIVE] 桌球 男子團體8強賽 臺灣 VS 日本");
        assert_eq!(art.author, "dream2000");
        assert_eq!(art.time_text, "Tue Aug  6 18:42:41 2024");
        assert!(art.body.contains("即時成績："));
        assert!(art.body.contains("內文第二行"));
        assert_eq!(art.pushes.len(), 2);
        assert_eq!(art.pushes[0].tag.trim(), "推");
        assert_eq!(art.pushes[0].user_id, "ylangylang");
        assert_eq!(art.pushes[0].ip.as_deref(), Some("42.72.203.44"));
        assert_eq!(art.pushes[0].time_text, "08/06 18:43");
        assert_eq!(art.pushes[1].tag.trim(), "噓");
        assert_eq!(art.pushes[1].ip.as_deref(), Some("1.168.1.2"));
        assert!(art.links.contains(&"https://olympics.com/zh/paris-2024".to_string()));
        assert!(art.links.contains(&"https://example.com/a".to_string()));
    }

    #[test]
    fn rejects_missing_post() {
        assert!(convert_article("<html><body>404</body></html>", "Gossiping").is_err());
        assert_eq!(article_path("Gossiping", "M.1722940966.A.321"), "/p/Gossiping.M.1722940966.A.321");
    }
}
