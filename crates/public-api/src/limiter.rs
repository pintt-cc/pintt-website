//! 簡單的固定時間窗流量限制（記憶體內，單一程序）。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Limiter(Mutex<HashMap<String, (u32, Instant)>>);

impl Limiter {
    /// 在 `window` 內最多 `max` 次；超過回傳 false。
    pub fn check(&self, key: &str, max: u32, window: Duration) -> bool {
        let mut m = self.0.lock().unwrap();
        let now = Instant::now();
        if m.len() > 50_000 {
            m.retain(|_, (_, t)| now.duration_since(*t) < window);
        }
        let e = m.entry(key.to_string()).or_insert((0, now));
        if now.duration_since(e.1) >= window {
            *e = (0, now);
        }
        e.0 += 1;
        e.0 <= max
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
