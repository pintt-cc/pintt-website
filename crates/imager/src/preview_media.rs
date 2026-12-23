//! Open Graph 縮圖抓取。先查圖片來源的 robots.txt，再逐跳檢查下載權限。

use crate::{net, preview};
use anyhow::Result;
use reqwest::{header, redirect, Client, Response};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use url::Url;

const MAX_ROBOTS: usize = 512_000;
const MAX_HOSTS: usize = 512;
const GAP: Duration = Duration::from_secs(3);
const COOLDOWN: Duration = Duration::from_secs(600);

struct Rule {
    allow: bool,
    pattern: String,
}

enum Rules {
    Retry,
    Blocked,
    File(Vec<Rule>),
}

#[derive(Default)]
struct Origin {
    robots: Option<(Instant, Rules)>,
    last_hit: Option<Instant>,
    cooldown: Option<Instant>,
}

pub enum Fetch<T> {
    Ready(T),
    Unavailable,
    Retry,
}

pub struct ImageFetcher {
    client: Client,
    origins: Mutex<HashMap<String, Arc<Mutex<Origin>>>>,
}

impl ImageFetcher {
    pub fn new() -> Result<Self> {
        let client = Client::builder()
            .user_agent(preview::UA)
            .https_only(true)
            .no_proxy()
            .redirect(redirect::Policy::none())
            .dns_resolver(Arc::new(net::PublicOnlyResolver))
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self { client, origins: Mutex::new(HashMap::new()) })
    }

    async fn origin(&self, host: &str) -> Option<Arc<Mutex<Origin>>> {
        let mut origins = self.origins.lock().await;
        if let Some(existing) = origins.get(host) { return Some(existing.clone()); }
        if origins.len() >= MAX_HOSTS {
            let now = Instant::now();
            let old = origins.iter().filter_map(|(host, state)| {
                if Arc::strong_count(state) != 1 {
                    return None;
                }
                let state = state.try_lock().ok()?;
                if state.cooldown.is_some_and(|until| until > now)
                    || state.last_hit.is_some_and(|last| now.duration_since(last) < GAP) {
                    return None;
                }
                Some((host, state.last_hit))
            }).min_by_key(|(_, last)| *last).map(|(host, _)| host.clone());
            origins.remove(&old?);
        }
        let state = Arc::new(Mutex::new(Origin::default()));
        origins.insert(host.to_owned(), state.clone());
        Some(state)
    }

    async fn reserve(state: &mut Origin) -> bool {
        if state.cooldown.is_some_and(|t| t > Instant::now()) {
            return false;
        }
        if let Some(last) = state.last_hit {
            tokio::time::sleep(GAP.saturating_sub(last.elapsed())).await;
        }
        state.last_hit = Some(Instant::now());
        true
    }

    /// 預覽原網頁和同網域的 robots／圖片請求共用間隔。
    pub async fn page_slot(&self, url: &Url) -> bool {
        let Some(host) = url.host_str() else { return false };
        let Some(state) = self.origin(host.trim_end_matches('.')).await else { return false };
        let mut state = state.lock().await;
        Self::reserve(&mut state).await
    }

    #[cfg(test)]
    pub(crate) async fn cool_for_test(&self, host: &str) {
        self.origin(host).await.unwrap().lock().await.cooldown = Some(Instant::now() + COOLDOWN);
    }

    async fn request(&self, state: &mut Origin, url: Url, accept: &'static str) -> Option<Response> {
        if !Self::reserve(state).await {
            return None;
        }
        let response = self.client.get(url).header(header::ACCEPT, accept).send().await.ok()?;
        if response.status().as_u16() == 429 {
            state.cooldown = Some(Instant::now() + COOLDOWN);
        }
        Some(response)
    }

    async fn robots(&self, state: &mut Origin, image: &Url) -> (Duration, Rules) {
        let mut robots = image.join("/robots.txt").expect("已檢查 HTTPS URL");
        for _ in 0..=3 {
            let Some(response) = self.request(state, robots.clone(), "text/plain,*/*;q=0.1").await else {
                break;
            };
            match response.status().as_u16() {
                200 => {
                    let body = preview::read_limited(response, MAX_ROBOTS, false).await.ok();
                    let file = body.as_deref().and_then(|b| std::str::from_utf8(b).ok());
                    let rules = file.and_then(parse_robots).map(Rules::File).unwrap_or(Rules::Blocked);
                    return (Duration::from_secs(6 * 3600), rules);
                }
                // 401／403 可能是來源明確拒絕。保守留給瀏覽器，只有 404／410 當作沒有規則。
                404 | 410 => return (Duration::from_secs(3600), Rules::File(vec![])),
                301 | 302 | 303 | 307 | 308 => {
                    let Some(next) = location(&robots, &response).filter(|u| u.origin() == robots.origin()) else {
                        return (Duration::from_secs(3600), Rules::Blocked);
                    };
                    robots = next;
                }
                429 | 500..=599 => break,
                _ => return (Duration::from_secs(3600), Rules::Blocked),
            }
        }
        (COOLDOWN, Rules::Retry)
    }

    pub async fn bytes(&self, mut url: Url, max: usize) -> Fetch<Vec<u8>> {
        for _ in 0..=3 {
            if !downloadable(&url) {
                return Fetch::Unavailable;
            }
            let host = url.host_str().expect("已檢查圖片網域").trim_end_matches('.');
            let Some(state) = self.origin(host).await else { return Fetch::Retry };
            let mut state = state.lock().await;
            if state.robots.as_ref().is_none_or(|(until, _)| *until <= Instant::now()) {
                let (ttl, rules) = self.robots(&mut state, &url).await;
                state.robots = Some((Instant::now() + ttl, rules));
            }
            match &state.robots.as_ref().expect("已讀取 robots.txt").1 {
                Rules::Retry => return Fetch::Retry,
                rules if !rules.allows(&url) => return Fetch::Unavailable,
                _ => {}
            }
            let Some(response) = self.request(&mut state, url.clone(), "image/webp,image/png,image/jpeg,image/gif;q=0.9").await else {
                return Fetch::Retry;
            };
            match response.status().as_u16() {
                200 => return match preview::read_limited(response, max, false).await {
                    Ok(bytes) => Fetch::Ready(bytes),
                    Err(e) if e == "太大" => Fetch::Unavailable,
                    Err(_) => Fetch::Retry,
                },
                301 | 302 | 303 | 307 | 308 => {
                    let Some(next) = location(&url, &response) else { return Fetch::Unavailable };
                    url = next;
                }
                429 | 500..=599 => return Fetch::Retry,
                _ => return Fetch::Unavailable,
            }
        }
        Fetch::Unavailable
    }
}

fn downloadable(url: &Url) -> bool {
    net::direct_https(url) && url.username().is_empty() && url.password().is_none()
        && url.host_str().is_some_and(|h| h.contains('.'))
        && url.as_str().len() <= 1000
}

fn location(base: &Url, response: &Response) -> Option<Url> {
    let location = response.headers().get(header::LOCATION)?.to_str().ok()?;
    base.join(location).ok().filter(downloadable)
}

impl Rules {
    fn allows(&self, url: &Url) -> bool {
        let Self::File(rules) = self else { return false };
        let mut path = url.path().to_owned();
        if let Some(query) = url.query() {
            path.push('?');
            path.push_str(query);
        }
        let target = normalize(&path);
        rules.iter().filter(|r| matches(&r.pattern, &target))
            .max_by_key(|r| (r.pattern.trim_end_matches('$').len(), r.allow))
            .is_none_or(|r| r.allow)
    }
}

fn parse_robots(raw: &str) -> Option<Vec<Rule>> {
    let mut specific = Vec::new();
    let mut wildcard = Vec::new();
    let (mut exact, mut any, mut seen_rule, mut found_exact) = (false, false, false, false);
    for line in raw.trim_start_matches('\u{feff}').lines() {
        let line = line.split('#').next()?.trim();
        let Some((key, value)) = line.split_once(':') else { continue };
        let (key, value) = (key.trim(), value.trim());
        if key.eq_ignore_ascii_case("user-agent") {
            if seen_rule { (exact, any, seen_rule) = (false, false, false); }
            exact |= value.eq_ignore_ascii_case("pintt-mirror");
            found_exact |= exact;
            any |= value == "*";
        } else if key.eq_ignore_ascii_case("allow") || key.eq_ignore_ascii_case("disallow") {
            seen_rule = true;
            if !value.starts_with('/') { continue; }
            if value.len() > 1024 || specific.len() + wildcard.len() >= 2048 { return None; }
            if exact || any {
                let rule = Rule { allow: key.eq_ignore_ascii_case("allow"), pattern: normalize(value) };
                if exact { specific.push(rule); } else { wildcard.push(rule); }
            }
        }
    }
    Some(if found_exact { specific } else { wildcard })
}

fn hex_digit(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|n| n as u8)
}

fn normalize(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let bytes = s.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let decoded = if b == b'%' && i + 2 < bytes.len() {
            hex_digit(bytes[i+1]).zip(hex_digit(bytes[i+2])).map(|(hi, lo)| hi * 16 + lo)
        } else { None };
        if let Some(c) = decoded {
            if c.is_ascii_alphanumeric() || b"-._~".contains(&c) {
                out.push(c as char);
            } else {
                out.push('%');
                out.push(HEX[(c >> 4) as usize] as char);
                out.push(HEX[(c & 15) as usize] as char);
            }
            i += 3;
        } else {
            if b.is_ascii() {
                out.push(b as char);
            } else {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 15) as usize] as char);
            }
            i += 1;
        }
    }
    out
}

fn matches(pattern: &str, path: &str) -> bool {
    let anchored = pattern.ends_with('$');
    let p = pattern.strip_suffix('$').unwrap_or(pattern).as_bytes();
    let s = path.as_bytes();
    let (mut i, mut j, mut star) = (0usize, 0usize, None);
    while i < s.len() {
        if j == p.len() && !anchored { return true; }
        if p.get(j) == Some(&b'*') {
            j += 1;
            star = Some((j, i));
        } else if p.get(j) == Some(&s[i]) {
            i += 1;
            j += 1;
        } else if let Some((after_star, consumed)) = star {
            i = consumed + 1;
            j = after_star;
            star = Some((j, i));
        } else {
            return false;
        }
    }
    p[j..].iter().all(|&c| c == b'*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn robots_respects_agent_specificity_longest_allow_and_escaped_path() {
        let robots = Rules::File(parse_robots("\u{feff}User-agent: *\nDisallow: /\n\
            User-agent: pintt-mirror\nDisallow: /private/*\nAllow: /private/public.png$\n\
            User-agent: PINTT-MIRROR\nDisallow: /a%2Fb\nDisallow: /caf%C3%A9\n").unwrap());
        for (path, expected) in [
            ("/open.png", true), ("/private/image.png", false),
            ("/private/public.png", true), ("/private/public.png?track=1", false),
            ("/a%2fb", false), ("/a/b", true), ("/caf%c3%a9", false),
        ] {
            let url = Url::parse(&format!("https://example.com{path}")).unwrap();
            assert_eq!(robots.allows(&url), expected, "{path}");
        }
        assert!(downloadable(&Url::parse("https://static.example.org/thumb.jpg").unwrap()));
        assert!(!downloadable(&Url::parse("https://i.imgur.com/example.jpg").unwrap()));
        assert!(!downloadable(&Url::parse("https://127.0.0.1/a.png").unwrap()));
    }
}
