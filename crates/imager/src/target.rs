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
    /// 「一張圖一個網頁」的圖床（ibb.co）：抓這個網頁、讀 og:image 才知道圖片網址
    OgImage(Url),
    /// 影片：只保留連結
    Video,
    /// 不支援（相簿、非預設埠、帳密等）
    Unsupported(&'static str),
}

static IMGUR_PAGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/([A-Za-z0-9]{5,10})(?:\.(?:jpe?g|png|gif|webp))?$").unwrap());
/// i.verb.tw 沒有副檔名的短網址（會轉到 HTML 檢視頁；圖片本身要帶正確的副檔名才拿得到）
static VERB_BARE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/([A-Za-z0-9]{4,16})$").unwrap());
/// ibb.co 的分享頁（https://ibb.co/AbC123）
static IBB_PAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/([A-Za-z0-9]{5,12})/?$").unwrap());
/// uploads.tw 的分享頁（https://uploads.tw/i/BbDlc8mqDh）
static UPLOADS_TW_PAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/i/([A-Za-z0-9_-]{4,24})/?$").unwrap());
/// postimg.cc 的分享頁（https://postimg.cc/vgm0wnWL）
static POSTIMG_PAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/([A-Za-z0-9]{5,16})/?$").unwrap());
/// imgpile.com 的分享頁（https://imgpile.com/p/xxx 或 /i/xxx）
static IMGPILE_PAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/(p|i)/([A-Za-z0-9]{4,16})/?$").unwrap());
/// imgbox.com 的分享頁（https://imgbox.com/AbCd1234）
static IMGBOX_PAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/([A-Za-z0-9]{5,14})/?$").unwrap());
static YT_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{11}$").unwrap());
pub const YOUTUBE_HOSTS: [&str; 4] = ["youtu.be", "youtube.com", "www.youtube.com", "m.youtube.com"];

/// YouTube 影片網址 → 影片代碼（youtu.be/ID、watch?v=ID、shorts／live／embed/ID）
pub fn youtube_id(u: &Url) -> Option<String> {
    let host = u.host_str()?.to_ascii_lowercase();
    let seg: Vec<&str> = u.path_segments()?.filter(|s| !s.is_empty()).collect();
    let id = if host == "youtu.be" {
        // 「youtu.be/ID&t=30」（少了 ?）是 PTT 上常見的寫法，YouTube 也接受
        seg.first()?.split('&').next()?.to_string()
    } else if YOUTUBE_HOSTS.contains(&host.as_str()) {
        match seg.as_slice() {
            ["watch"] => u.query_pairs().find(|(k, _)| k == "v")?.1.into_owned(),
            ["shorts" | "live" | "embed", id, ..] => id.to_string(),
            _ => return None,
        }
    } else {
        return None;
    };
    YT_ID.is_match(&id).then_some(id)
}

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
    // YouTube：備份影片的預覽圖（YouTube 自己的圖床 i.ytimg.com），先試高畫質，沒有就用 480×360 那張
    if YOUTUBE_HOSTS.contains(&host) {
        let Some(id) = youtube_id(&u) else { return Target::Unsupported("不是 YouTube 影片網址") };
        return Target::FetchAny(
            ["maxresdefault", "hqdefault"].iter().map(|n| Url::parse(&format!("https://i.ytimg.com/vi/{id}/{n}.jpg")).unwrap()).collect(),
        );
    }
    if host == "ibb.co" {
        let Some(c) = IBB_PAGE.captures(u.path()) else { return Target::Unsupported("ibb.co 網址格式") };
        return Target::OgImage(Url::parse(&format!("https://ibb.co/{}", &c[1])).unwrap());
    }
    if host == "uploads.tw" {
        let Some(c) = UPLOADS_TW_PAGE.captures(u.path()) else { return Target::Unsupported("uploads.tw 網址格式") };
        return Target::OgImage(Url::parse(&format!("https://uploads.tw/i/{}", &c[1])).unwrap());
    }
    if host == "postimg.cc" {
        let Some(c) = POSTIMG_PAGE.captures(u.path()) else { return Target::Unsupported("postimg.cc 網址格式") };
        return Target::OgImage(Url::parse(&format!("https://postimg.cc/{}", &c[1])).unwrap());
    }
    if host == "imgpile.com" {
        let Some(c) = IMGPILE_PAGE.captures(u.path()) else { return Target::Unsupported("imgpile.com 網址格式") };
        return Target::OgImage(Url::parse(&format!("https://imgpile.com/{}/{}", &c[1], &c[2])).unwrap());
    }
    if host == "imgbox.com" {
        let Some(c) = IMGBOX_PAGE.captures(u.path()) else { return Target::Unsupported("imgbox.com 網址格式") };
        return Target::OgImage(Url::parse(&format!("https://imgbox.com/{}", &c[1])).unwrap());
    }
    if matches!(host, "imgur.com" | "m.imgur.com" | "www.imgur.com") {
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
    fn youtube_thumbnails() {
        for (u, h) in [
            ("https://youtu.be/dQw4w9WgXcQ?t=30", "youtu.be"),
            ("https://youtu.be/dQw4w9WgXcQ&t=2164", "youtu.be"),
            ("https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=x", "www.youtube.com"),
            ("https://m.youtube.com/shorts/dQw4w9WgXcQ", "m.youtube.com"),
            ("https://youtube.com/live/dQw4w9WgXcQ", "youtube.com"),
        ] {
            let Target::FetchAny(v) = resolve(u, h) else { panic!("{u}") };
            assert_eq!(v[0].as_str(), "https://i.ytimg.com/vi/dQw4w9WgXcQ/maxresdefault.jpg");
            assert_eq!(v[1].as_str(), "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg");
        }
        assert!(matches!(resolve("https://www.youtube.com/@someone", "www.youtube.com"), Target::Unsupported(_)));
        assert!(matches!(resolve("https://www.youtube.com/watch?v=short", "www.youtube.com"), Target::Unsupported(_)));
    }

    #[test]
    fn ibb_pages() {
        assert_eq!(resolve("http://ibb.co/ZxCv123", "ibb.co"), Target::OgImage(Url::parse("https://ibb.co/ZxCv123").unwrap()));
        assert!(matches!(resolve("https://ibb.co/album/abc", "ibb.co"), Target::Unsupported(_)));
    }

    #[test]
    fn more_og_image_pages_and_mobile_imgur() {
        assert_eq!(
            resolve("https://uploads.tw/i/BbDlc8mqDh", "uploads.tw"),
            Target::OgImage(Url::parse("https://uploads.tw/i/BbDlc8mqDh").unwrap())
        );
        assert!(matches!(resolve("https://uploads.tw/about", "uploads.tw"), Target::Unsupported(_)));
        assert_eq!(
            resolve("https://postimg.cc/vgm0wnWL", "postimg.cc"),
            Target::OgImage(Url::parse("https://postimg.cc/vgm0wnWL").unwrap())
        );
        assert!(matches!(resolve("https://postimg.cc/gallery/abc", "postimg.cc"), Target::Unsupported(_)));
        assert_eq!(
            resolve("https://imgpile.com/p/Ab12Cd", "imgpile.com"),
            Target::OgImage(Url::parse("https://imgpile.com/p/Ab12Cd").unwrap())
        );
        assert_eq!(
            resolve("https://imgbox.com/AbCd1234", "imgbox.com"),
            Target::OgImage(Url::parse("https://imgbox.com/AbCd1234").unwrap())
        );
        assert_eq!(
            resolve("https://m.imgur.com/GtvS3yv", "m.imgur.com"),
            fetch("https://i.imgur.com/GtvS3yv.jpeg")
        );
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
