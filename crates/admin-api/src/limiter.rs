//! 簡單的固定時間窗流量限制（記憶體內，單一程序）。

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 只用於限流，記錄與審計仍保留完整來源位址。
pub fn ip_key(ip: IpAddr) -> String {
    match ip.to_canonical() {
        IpAddr::V4(v) => v.to_string(),
        IpAddr::V6(v) => Ipv6Addr::from(u128::from(v) & (u128::MAX << 64)).to_string(),
    }
}

#[derive(Default)]
pub struct Limiter(Mutex<HashMap<String, (u32, Instant)>>);

impl Limiter {
    /// 在 `window` 內最多 `max` 次；超過回傳 false。
    pub fn check(&self, key: &str, max: u32, window: Duration) -> bool {
        let mut m = self.0.lock().unwrap();
        let now = Instant::now();
        if m.len() > 50_000 {
            m.retain(|_, (_, t)| now < *t);
        }
        let e = m.entry(key.to_string()).or_insert((0, now + window));
        if now >= e.1 {
            *e = (0, now + window);
        }
        if e.0 >= max { return false; }
        e.0 += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_per_key() {
        let l = Limiter::default();
        let long = Duration::from_secs(3600);
        assert!(l.check("signup", 1, long));
        {
            let mut m = l.0.lock().unwrap();
            let now = Instant::now();
            for i in 0..50_000 {
                m.insert(i.to_string(), (1, now));
            }
        }
        assert!(l.check("login", 1, Duration::ZERO));
        assert_eq!(l.0.lock().unwrap().len(), 2);
        assert!(!l.check("signup", 1, long));
        assert!(l.check("login", 1, Duration::from_secs(60)));
    }

    #[test]
    fn ip_groups() {
        let key = |s: &str| ip_key(s.parse().unwrap());
        assert_eq!(key("2001:db8::1"), key("2001:db8::ffff"));
        assert_ne!(key("2001:db8::1"), key("2001:db8:0:1::1"));
        assert_eq!(key("::ffff:192.0.2.1"), key("192.0.2.1"));
        assert_ne!(key("192.0.2.1"), key("192.0.2.2"));
    }

    #[test]
    fn limits() {
        let l = Limiter::default();
        for _ in 0..3 {
            assert!(l.check("a", 3, Duration::from_secs(60)));
        }
        assert!(!l.check("a", 3, Duration::from_secs(60)));
        assert!(l.check("b", 3, Duration::from_secs(60)));
    }
}
