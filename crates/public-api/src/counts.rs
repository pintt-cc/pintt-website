//! 頁面統計（只記數字）：網頁每次換頁送一次 /api/nav（頁面路徑、進站時的來源網站），
//! 這裡歸類後把當天（台灣時間）的計數加一。不記 IP、不用 Cookie；機器的瀏覽另外計。

use regex::Regex;
use std::sync::LazyLock;

/// 一次瀏覽要加一的計數：(kind, key)
pub fn keys(path: &str, referrer: Option<&str>, first: bool, ua: &str) -> Vec<(&'static str, String)> {
    let page = page_kind(path);
    if is_bot(ua) {
        return vec![("bot", page.0.to_string())];
    }
    let mut out = vec![("page", page.0.to_string())];
    if let Some(b) = page.1 {
        out.push(("board", b));
    }
    // 來源網站與裝置只在進站（第一頁）時記，站內換頁不重複算
    if first {
        out.push(("ref", referrer.and_then(ref_host).unwrap_or_else(|| "direct".into())));
        out.push(("device", if is_mobile(ua) { "mobile" } else { "desktop" }.into()));
    }
    out
}

static BOARD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{1,32}$").unwrap());

/// 路徑 → (頁面種類, 看板)
pub fn page_kind(path: &str) -> (&'static str, Option<String>) {
    let p = path.split(['?', '#']).next().unwrap_or("");
    let seg: Vec<&str> = p.split('/').filter(|s| !s.is_empty()).collect();
    let board = |s: &str| BOARD.is_match(s).then(|| s.to_string());
    match seg.as_slice() {
        [] => ("home", None),
        ["b", b] => ("board", board(b)),
        // 看板的全部文章也算看板頁（報表的「看板」與各看板統計才不會漏掉）
        ["b", b, "all"] => ("board", board(b)),
        ["b", b, "thread", _] => ("thread", board(b)),
        ["b", b, "t", _] => ("category", board(b)),
        ["b", b, "d" | "m" | "y", _] => ("period", board(b)),
        ["d" | "m" | "y", _] => ("period", None),
        ["topic", _] => ("topic", None),
        ["topics"] => ("topics", None),
        ["bbs", b, ..] => ("article", board(b)),
        ["a", b, _] => ("article", board(b)),
        ["search"] => ("search", None),
        ["boards"] => ("boards", None),
        ["memes"] | ["meme", _] => ("memes", None),
        ["about"] => ("about", None),
        ["bookmarks"] => ("bookmarks", None),
        ["account"] => ("account", None),
        ["login"] | ["join"] | ["verify"] => ("login", None),
        ["request", ..] => ("request", None),
        _ => ("other", None),
    }
}

static BOT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)bot\b|bot/|crawl|spider|slurp|headless|lighthouse|preview|facebookexternalhit|curl/|wget|python|go-http|java/|okhttp|^$").unwrap()
});

pub fn is_bot(ua: &str) -> bool {
    BOT.is_match(ua.trim())
}

fn is_mobile(ua: &str) -> bool {
    let u = ua.to_ascii_lowercase();
    u.contains("mobile") || u.contains("iphone") || u.contains("android")
}

static HOST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9.-]{1,80}$").unwrap());

/// 來源網址 → 網域（去掉 www.）；本站自己的、不合法的回 None
pub fn ref_host(r: &str) -> Option<String> {
    let u = url::Url::parse(r).ok()?;
    if !matches!(u.scheme(), "http" | "https" | "android-app") {
        return None;
    }
    let h = u.host_str()?.to_ascii_lowercase();
    let h = h.strip_prefix("www.").unwrap_or(&h).to_string();
    if h == "pintt.cc" || h.ends_with(".pintt.cc") || !HOST.is_match(&h) {
        return None;
    }
    Some(h)
}

#[cfg(test)]
mod tests {
    use super::*;
    const CHROME: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 Mobile/15E148 Safari/604.1";

    #[test]
    fn classifies_pages() {
        assert_eq!(page_kind("/"), ("home", None));
        assert_eq!(page_kind("/b/Gossiping?page=2"), ("board", Some("Gossiping".into())));
        assert_eq!(page_kind("/a/Stock/M.1.A.123"), ("article", Some("Stock".into())));
        assert_eq!(page_kind("/search"), ("search", None));
        assert_eq!(page_kind("/b/<x>"), ("board", None));
        assert_eq!(page_kind("/wp-admin"), ("other", None));
        assert_eq!(page_kind("/b/Stock/all?page=3"), ("board", Some("Stock".into())));
        assert_eq!(page_kind("/b/Stock/thread/M.1.A.123"), ("thread", Some("Stock".into())));
        assert_eq!(page_kind("/b/Stock/t/標的"), ("category", Some("Stock".into())));
        assert_eq!(page_kind("/b/Stock/d/2026-12-20"), ("period", Some("Stock".into())));
        assert_eq!(page_kind("/m/2026-12"), ("period", None));
        assert_eq!(page_kind("/topic/台積電"), ("topic", None));
        assert_eq!(page_kind("/topics"), ("topics", None));
        assert_eq!(page_kind("/memes?range=today"), ("memes", None));
        assert_eq!(page_kind("/meme/12"), ("memes", None));
        assert_eq!(page_kind("/b/Stock/unknown/x"), ("other", None));
    }

    #[test]
    fn counts_landing_once() {
        let k = keys("/a/Stock/M.1.A.123", Some("https://www.google.com/"), true, CHROME);
        assert_eq!(k, vec![("page", "article".into()), ("board", "Stock".into()), ("ref", "google.com".into()), ("device", "mobile".into())]);
        let k = keys("/", Some("https://pintt.cc/b/Stock"), false, CHROME);
        assert_eq!(k, vec![("page", "home".into())]);
        assert_eq!(keys("/", None, true, CHROME)[1], ("ref", "direct".into()));
        assert_eq!(keys("/", None, true, "Mozilla/5.0 (compatible; Googlebot/2.1)"), vec![("bot", "home".into())]);
        assert!(is_bot(""));
    }

    #[test]
    fn referrer_hosts() {
        assert_eq!(ref_host("https://www.ptt.cc/bbs/Gossiping/index.html").as_deref(), Some("ptt.cc"));
        assert_eq!(ref_host("https://pintt.cc/"), None);
        assert_eq!(ref_host("javascript:alert(1)"), None);
        assert_eq!(ref_host("android-app://com.google.android.gm/").as_deref(), Some("com.google.android.gm"));
    }
}
