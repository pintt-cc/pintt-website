//! 對外抓圖的 HTTP 用戶端，防 SSRF：
//! - 只連白名單主機（完全比對），轉址也必須留在白名單內且是 https
//! - 自訂 DNS 解析：只接受公網位址，內網／保留位址一律拒絕（連線用的就是檢查過的位址，沒有 DNS rebinding 空窗）
//! - 大小上限、逾時、不使用環境變數裡的代理
//! - 後台設定的代抓網域改由 pintt-catch 代抓（另一台機器）；轉址仍在這裡依白名單判斷

use anyhow::Result;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{ACCEPT, CONTENT_LENGTH, CONTENT_TYPE, LOCATION};
use reqwest::{redirect, StatusCode};
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use url::Url;

const UA: &str = "pintt-mirror/0.1 (+https://pintt.cc)";

pub type Allowlist = Arc<RwLock<HashSet<String>>>;

pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_v4(v4);
            }
            let s = v6.segments();
            // 只接受全球單播 2000::/3，再排除文件用、6to4/Teredo 等可夾帶內網位址的範圍
            (s[0] & 0xe000) == 0x2000
                && !(s[0] == 0x2001 && s[1] == 0x0db8)
                && !(s[0] == 0x2001 && s[1] < 0x0200) // 2001::/23（含 Teredo）
                && s[0] != 0x2002 // 6to4
                && v6 != Ipv6Addr::UNSPECIFIED
        }
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        || o[0] == 0
        || (o[0] == 100 && (o[1] & 0xc0) == 64) // 100.64.0.0/10（CGNAT／Tailscale）
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0.0/24
        || (o[0] == 198 && (o[1] & 0xfe) == 18) // 198.18.0.0/15
        || o[0] >= 240)
}

pub struct PublicOnlyResolver;

impl Resolve for PublicOnlyResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|a| is_public_ip(a.ip()))
                .collect();
            if addrs.is_empty() {
                return Err(format!("{host} 沒有可用的公網位址").into());
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

pub enum Fetched {
    Ok { bytes: Vec<u8>, content_type: Option<String> },
    /// 404／410，或 imgur 轉到 removed.png
    Gone,
    TooLarge,
    Video,
    /// 轉址到白名單外、或其他不可重試的狀況
    Unsupported(String),
    /// 可以稍後重試（429、5xx、網路錯誤）
    Retry(String),
    /// 代抓服務連不上或拒絕（設定問題）：暫停該圖床，不算重試次數
    CatchDown(String),
}

/// 以 URL 解析器正規化後的主機判斷（包含十進位表示的 IP）。
pub fn direct_host(u: &Url) -> bool {
    matches!(u.host(), Some(url::Host::Domain(h)) if !pintt_common::settings::catch_host_matches("imgur.com,imgur.io", h))
}

pub fn direct_https(u: &Url) -> bool {
    u.scheme() == "https" && u.port().is_none() && direct_host(u)
}

pub fn client(allow: Allowlist, live: pintt_common::settings::Live) -> Result<reqwest::Client> {
    let policy = redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 3 {
            return attempt.stop();
        }
        let u = attempt.url();
        let ok_host = u
            .host_str()
            .map(|h| allow.read().map(|s| s.contains(h)).unwrap_or(false))
            .unwrap_or(false);
        let removed = u.host_str() == Some("i.imgur.com") && u.path() == "/removed.png";
        if !direct_https(u) || !ok_host || removed
            || pintt_common::settings::catch_host_matches(live.get().text("imager.catch.hosts"), u.host_str().unwrap_or_default()) {
            // 停下來，交給呼叫端看 3xx 回應判斷原因
            return attempt.stop();
        }
        attempt.follow()
    });
    Ok(reqwest::Client::builder()
        .user_agent(UA)
        .https_only(true)
        .no_proxy()
        .redirect(policy)
        .dns_resolver(Arc::new(PublicOnlyResolver))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(90))
        .build()?)
}

const ACCEPT_IMAGES: &str = "image/webp,image/png,image/jpeg,image/gif;q=0.9,*/*;q=0.1";

pub async fn fetch(client: &reqwest::Client, url: &Url, max_bytes: usize) -> Fetched {
    if !direct_https(url) { return Fetched::Unsupported("不允許直連這個主機".into()); }
    let resp = match client.get(url.clone()).header(ACCEPT, ACCEPT_IMAGES).send().await {
        Ok(r) => r,
        Err(e) => return Fetched::Retry(format!("連線失敗：{e}")),
    };
    read(resp, max_bytes).await
}

/// 連代抓服務（pintt-catch）用的用戶端：只連後台設定的那個 IP:埠（明文 HTTP，走內網／VPN），
/// 不跟隨轉址、不使用環境變數裡的代理。
pub fn catch_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent(UA)
        .no_proxy()
        .redirect(redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        // 代抓服務對圖床的逾時是 90 秒，這裡多留一點
        .timeout(Duration::from_secs(120))
        .build()?)
}

/// 轉址是否可以跟：https、預設埠、主機在白名單（removed.png 由呼叫端先判斷）
fn redirect_ok(u: &Url, allow: &Allowlist) -> bool {
    matches!(u.host(), Some(url::Host::Domain(_))) && u.scheme() == "https"
        && u.port().is_none()
        && u.host_str().is_some_and(|h| allow.read().map(|s| s.contains(h)).unwrap_or(false))
}

/// 透過代抓服務抓圖。圖床的回應會原樣轉回來，轉址在這裡依白名單自己跟（規則同直接抓）。
pub async fn fetch_via_catch(
    client: &reqwest::Client,
    catch: SocketAddr,
    url: &Url,
    allow: &Allowlist,
    max_bytes: usize,
) -> Fetched {
    let mut url = url.clone();
    for _ in 0..=3 {
        let mut endpoint = Url::parse(&format!("http://{catch}/fetch")).expect("代抓服務網址");
        endpoint.query_pairs_mut().append_pair("url", url.as_str());
        let resp = match client.get(endpoint).header(ACCEPT, ACCEPT_IMAGES).send().await {
            Ok(r) => r,
            Err(e) => return Fetched::CatchDown(format!("連不到代抓服務 {catch}：{e}")),
        };
        if !resp.headers().contains_key("x-catch-upstream") {
            // 代抓服務自己的回應（不是圖床的）
            let code = resp.headers().get("x-catch-error").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            let status = resp.status();
            let body: String = resp.text().await.unwrap_or_default().chars().take(200).collect();
            return match code.as_str() {
                "upstream" => Fetched::Retry(format!("代抓服務連不到圖床：{body}")),
                "too-large" => Fetched::TooLarge,
                _ => Fetched::CatchDown(format!("代抓服務拒絕（HTTP {status} {code}）：{body}")),
            };
        }
        if !resp.status().is_redirection() {
            return read(resp, max_bytes).await;
        }
        let loc = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        let next = match url.join(&loc) {
            Ok(n) => n,
            Err(_) => return Fetched::Unsupported(format!("轉址網址不合法：{}", loc.chars().take(200).collect::<String>())),
        };
        if loc.contains("removed.png") || (next.host_str() == Some("i.imgur.com") && next.path() == "/removed.png") {
            return Fetched::Gone;
        }
        if !redirect_ok(&next, allow) {
            return Fetched::Unsupported(format!("轉址到白名單外：{}", loc.chars().take(200).collect::<String>()));
        }
        url = next;
    }
    Fetched::Unsupported("轉址次數過多".into())
}

/// 依圖床的回應判斷結果、讀取內容（直接抓與透過代抓服務共用）
async fn read(resp: reqwest::Response, max_bytes: usize) -> Fetched {
    let status = resp.status();
    if status.is_redirection() {
        let loc = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()).unwrap_or("");
        if loc.contains("removed.png") {
            return Fetched::Gone;
        }
        return Fetched::Unsupported(format!("轉址到白名單外：{}", loc.chars().take(200).collect::<String>()));
    }
    if matches!(status, StatusCode::NOT_FOUND | StatusCode::GONE) {
        return Fetched::Gone;
    }
    if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        return Fetched::Retry(format!("HTTP {status}"));
    }
    if !status.is_success() {
        return Fetched::Unsupported(format!("HTTP {status}"));
    }
    let content_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_ascii_lowercase());
    if content_type.as_deref().is_some_and(|c| c.starts_with("video/")) {
        return Fetched::Video;
    }
    let declared = resp
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());
    if declared.is_some_and(|n| n > max_bytes as u64) {
        return Fetched::TooLarge;
    }
    let mut resp = resp;
    let mut bytes = Vec::with_capacity(declared.unwrap_or(256 * 1024).min(max_bytes as u64) as usize);
    loop {
        match resp.chunk().await {
            Ok(Some(c)) => {
                if bytes.len() + c.len() > max_bytes {
                    return Fetched::TooLarge;
                }
                bytes.extend_from_slice(&c);
            }
            Ok(None) => break,
            Err(e) => return Fetched::Retry(format!("下載中斷：{e}")),
        }
    }
    Fetched::Ok { bytes, content_type }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_internal_addresses() {
        for s in [
            "127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.1.10", "100.64.0.1", "169.254.169.254",
            "0.0.0.0", "255.255.255.255", "198.18.0.1", "::1", "::", "fe80::1", "fd7a:115c:a1e0::3",
            "::ffff:127.0.0.1", "::ffff:192.168.1.1", "2002:c0a8:0101::1", "2001:0:4136:e378::1",
        ] {
            assert!(!is_public_ip(s.parse().unwrap()), "{s} 應被擋下");
        }
        for s in ["151.101.0.193", "8.8.8.8", "2606:4700::6810:84e5", "::ffff:8.8.8.8"] {
            assert!(is_public_ip(s.parse().unwrap()), "{s} 應允許");
        }
    }
}

#[test]
fn direct_requests_only_to_permitted_domains() {
    for h in ["imgur.com", "i.stack.imgur.com", "i.Imgur.COM.", "imgur.io", "m.imgur.io.", "127.0.0.1", "2130706433", "[::ffff:10.0.0.1]"] {
        assert!(!direct_https(&Url::parse(&format!("https://{h}/p")).unwrap()), "{h}");
    }
    assert!(direct_https(&Url::parse("https://notimgur.com/p").unwrap()));
}
