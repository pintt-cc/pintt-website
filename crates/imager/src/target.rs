//! 把文章裡的連結轉成實際要抓的網址，或判定為不抓（影片、相簿、不合法）。

use regex::Regex;
use std::sync::LazyLock;
use url::Url;

#[derive(Debug, PartialEq)]
pub enum Target {
    /// 要抓的網址（一律 https）
    Fetch(Url),
    /// 依序試這些網址，回 404 就換下一個（例如不知道副檔名時）
    FetchAny(Vec<Url>),
    /// 影片：只保留連結
    Video,
    /// 不支援（相簿、非預設埠、帳密等）
    Unsupported(&'static str),
}

static IMGUR_PAGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/([A-Za-z0-9]{5,10})(?:\.(?:jpe?g|png|gif|webp))?$").unwrap());
/// i.verb.tw 沒有副檔名的短網址（會轉到 HTML 檢視頁；圖片本身要帶正確的副檔名才拿得到）
static VERB_BARE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/([A-Za-z0-9]{4,16})$").unwrap());
static VIDEO_EXT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\.(gifv|mp4|webm|mov|m4v|mkv|avi)$").unwrap());

/// `host` 必須已經確認在白名單內（小寫）。
pub fn resolve(raw: &str, host: &str) -> Target {
    let Ok(mut u) = Url::parse(raw) else { return Target::Unsupported("網址無法解析") };
    if !matches!(u.scheme(), "http" | "https") {
        return Target::Unsupported("非 http(s)");
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Target::Unsupported("網址含帳密");
    }
    if u.port().is_some() {
        return Target::Unsupported("非預設連接埠");
    }
    if u.host_str() != Some(host) {
        return Target::Unsupported("主機不符");
    }
    // 一律走 https；不支援 https 的圖床就抓不到，這是刻意的
    if u.set_scheme("https").is_err() {
        return Target::Unsupported("無法改成 https");
    }
    u.set_fragment(None);
    if VIDEO_EXT.is_match(u.path()) {
        return Target::Video;
    }
    if host == "imgur.com" {
        let path = u.path().to_string();
        if path.starts_with("/a/") || path.starts_with("/gallery/") || path.starts_with("/t/") {
            return Target::Unsupported("imgur 相簿");
        }
        let Some(c) = IMGUR_PAGE.captures(&path) else { return Target::Unsupported("imgur 頁面格式") };
        // i.imgur.com 會依實際內容回傳正確格式，副檔名只是形式
        return Target::Fetch(Url::parse(&format!("https://i.imgur.com/{}.jpeg", &c[1])).unwrap());
    }
    if host == "i.verb.tw" {
        if let Some(c) = VERB_BARE.captures(u.path()) {
            let id = c[1].to_string();
            return Target::FetchAny(
                ["jpg", "png", "gif", "webp"].iter().map(|e| Url::parse(&format!("https://i.verb.tw/{id}.{e}")).unwrap()).collect(),
            );
        }
    }
    Target::Fetch(u)
}

/// 從網址取出小寫主機名稱（給白名單比對用）。
pub fn host_of(raw: &str) -> Option<String> {
    let u = Url::parse(raw).ok()?;
    Some(u.host_str()?.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fetch(s: &str) -> Target {
        Target::Fetch(Url::parse(s).unwrap())
    }

    #[test]
    fn imgur_forms() {
        assert_eq!(resolve("http://imgur.com/GtvS3yv", "imgur.com"), fetch("https://i.imgur.com/GtvS3yv.jpeg"));
        assert_eq!(resolve("https://imgur.com/Q9p1e4s.gif", "imgur.com"), fetch("https://i.imgur.com/Q9p1e4s.jpeg"));
        assert_eq!(resolve("https://imgur.com/a/fRb7JP8", "imgur.com"), Target::Unsupported("imgur 相簿"));
        assert_eq!(resolve("https://i.imgur.com/abcdefg.gifv", "i.imgur.com"), Target::Video);
        assert_eq!(resolve("https://i.imgur.com/e8Di1fT.jpeg", "i.imgur.com"), fetch("https://i.imgur.com/e8Di1fT.jpeg"));
    }

    #[test]
    fn verb_bare_id() {
        let Target::FetchAny(v) = resolve("https://i.verb.tw/IWarTQ2d", "i.verb.tw") else { panic!("應該是 FetchAny") };
        assert_eq!(v.first().map(|u| u.as_str()), Some("https://i.verb.tw/IWarTQ2d.jpg"));
        assert_eq!(v.len(), 4);
        assert_eq!(resolve("https://i.verb.tw/IWarTQ2d.png", "i.verb.tw"), fetch("https://i.verb.tw/IWarTQ2d.png"));
    }

    #[test]
    fn rejects_tricks() {
        assert!(matches!(resolve("https://user:pw@i.imgur.com/a.jpg", "i.imgur.com"), Target::Unsupported(_)));
        assert!(matches!(resolve("https://i.imgur.com:8443/a.jpg", "i.imgur.com"), Target::Unsupported(_)));
        assert!(matches!(resolve("ftp://i.imgur.com/a.jpg", "i.imgur.com"), Target::Unsupported(_)));
        assert!(matches!(resolve("https://evil.com/a.jpg", "i.imgur.com"), Target::Unsupported(_)));
        assert_eq!(host_of("https://I.IMGUR.com/x.jpg").as_deref(), Some("i.imgur.com"));
    }
}
