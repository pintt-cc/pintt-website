//! 複查時程：自第一次發現文章起算。
//!
//! 第 1 天每小時一次（24 次）→ 第 2、3 天各一次（第 3 天定案：之後作者刪文也保留；爆文本身一變爆就公開）
//! → 第 7／14／21／28 天各一次 → 凍結。
//!
//! 時程以「時間」而不是「次數」決定：服務中斷後不會補跑錯過的複查，直接跳到下一個時間點。
//! 時程、公開時間、爆文門檻都是網站設定（crawler.*）。

use chrono::{DateTime, Duration, Utc};
use pintt_common::settings::Settings;

/// 從網站設定取出的規則
#[derive(Debug, Clone)]
pub struct Policy {
    /// 複查時間點（自第一次發現起的小時數，遞增）
    pub schedule_hours: Vec<i64>,
    pub publish_after_hours: i64,
    /// 淨推文數（推 − 噓）達到這個值就是「爆」
    pub hot_threshold: i32,
    /// 依熱度分級觀察（關閉則用 schedule_hours 固定時程）
    pub tiered: bool,
    /// 第 2～5 級的門檻（每小時新推文數，由低到高）
    pub tier_velocity: Vec<i64>,
    /// 第 5～2 級的間隔
    pub tier_interval: Vec<Duration>,
    /// 每一級都一定會查的時間點（小時）；最後一個之後凍結
    pub checkpoints: Vec<i64>,
    /// 新文章試探複查（自發文起的分鐘數）
    pub probe_minutes: Vec<i64>,
}

impl Policy {
    pub fn from_settings(s: &Settings) -> Policy {
        Policy {
            schedule_hours: s.int_list("crawler.schedule_hours"),
            publish_after_hours: s.int("crawler.publish_after_hours"),
            hot_threshold: s.int("crawler.hot_threshold") as i32,
            tiered: s.bool("crawler.tiered"),
            tier_velocity: s.int_list("crawler.tiers.velocity"),
            tier_interval: s.int_list("crawler.tiers.interval_minutes").into_iter().map(Duration::minutes).collect(),
            checkpoints: s.int_list("crawler.tiers.checkpoints_hours"),
            probe_minutes: s.int_list("crawler.tiers.probe_minutes"),
        }
    }

    /// 下一次複查時間：第一個晚於 `now` 的時間點。None 代表已過最後一次 → 凍結。
    pub fn next_check(&self, first_seen: DateTime<Utc>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.schedule_hours.iter().map(|h| first_seen + Duration::hours(*h)).find(|t| *t > now)
    }

    /// 觀察等級（1～5）：依每小時新推文數。內文有修改至少算第 2 級。
    pub fn level(&self, velocity: f64, body_changed: bool) -> u8 {
        let mut lv = 1u8;
        for (i, t) in self.tier_velocity.iter().enumerate() {
            if velocity >= *t as f64 {
                lv = 2 + i as u8;
            }
        }
        if body_changed { lv.max(2) } else { lv }
    }

    /// 依熱度分級：第 5～2 級隔固定時間再查，第 1 級只在檢查點查；任何一級都不跳過檢查點。
    /// 回傳（下次時間, 等級）；None = 已過最後一個檢查點 → 凍結。
    pub fn next_tiered(&self, first_seen: DateTime<Utc>, now: DateTime<Utc>, level: u8) -> Option<(DateTime<Utc>, u8)> {
        let last = first_seen + Duration::hours(*self.checkpoints.last()?);
        if now >= last - Duration::minutes(1) {
            return None;
        }
        let checkpoint = self.checkpoints.iter().map(|h| first_seen + Duration::hours(*h)).find(|t| *t > now + Duration::minutes(1))?;
        let next = match level {
            5 | 4 | 3 | 2 => {
                let iv = self.tier_interval.get((5 - level) as usize).copied().unwrap_or(Duration::hours(24));
                (now + iv).min(checkpoint)
            }
            _ => checkpoint,
        };
        Some((next, level))
    }

    /// 下一個試探複查時間（自發文起算；已過的不補）
    pub fn next_probe(&self, posted: DateTime<Utc>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let mut ps: Vec<_> = self.probe_minutes.iter().map(|m| posted + Duration::minutes(*m)).collect();
        ps.sort();
        ps.into_iter().find(|t| *t > now + Duration::minutes(1))
    }

    /// 這次複查是否已達公開條件（容許 1 分鐘時鐘誤差）
    pub fn old_enough_to_publish(&self, first_seen: DateTime<Utc>, now: DateTime<Utc>) -> bool {
        now - first_seen >= Duration::hours(self.publish_after_hours) - Duration::minutes(1)
    }
}

/// PTT 的推文數：推 +1、噓 −1、→ 不計
pub fn net_push<'a>(tags: impl IntoIterator<Item = &'a str>) -> i32 {
    tags.into_iter()
        .map(|t| match t.trim() {
            "推" => 1,
            "噓" => -1,
            _ => 0,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p() -> Policy {
        Policy::from_settings(&Settings::default())
    }

    fn t0() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-03T00:00:00Z").unwrap().with_timezone(&Utc)
    }

    #[test]
    fn schedule() {
        let t0 = t0();
        let p = p();
        assert_eq!(p.schedule_hours.len(), 30);
        assert_eq!(p.next_check(t0, t0), Some(t0 + Duration::hours(1)));
        assert_eq!(p.next_check(t0, t0 + Duration::hours(1)), Some(t0 + Duration::hours(2)));
        assert_eq!(p.next_check(t0, t0 + Duration::hours(24)), Some(t0 + Duration::hours(48)));
        assert_eq!(p.next_check(t0, t0 + Duration::hours(48)), Some(t0 + Duration::hours(72)));
        assert_eq!(p.next_check(t0, t0 + Duration::hours(72)), Some(t0 + Duration::days(7)));
        assert_eq!(p.next_check(t0, t0 + Duration::days(21)), Some(t0 + Duration::days(28)));
        assert_eq!(p.next_check(t0, t0 + Duration::days(28)), None);
        // 中斷 5 小時後恢復：直接跳到下一個整點，不補跑
        assert_eq!(
            p.next_check(t0, t0 + Duration::minutes(5 * 60 + 30)),
            Some(t0 + Duration::hours(6))
        );
    }

    #[test]
    fn probe() {
        let p = p();
        let t0 = t0();
        let m = Duration::minutes;
        assert_eq!(p.next_probe(t0, t0 + m(1)), Some(t0 + m(30)));
        assert_eq!(p.next_probe(t0, t0 + m(30)), Some(t0 + m(120)));
        assert_eq!(p.next_probe(t0, t0 + m(120)), None);
        // 冷門文章（第 1 級）第一次擷取後，下次是 30 分鐘後的試探，而不是 24 小時後
        let (cp, _) = p.next_tiered(t0, t0 + m(1), 1).unwrap();
        assert_eq!(cp.min(p.next_probe(t0, t0 + m(1)).unwrap()), t0 + m(30));
    }

    #[test]
    fn tiered() {
        let t0 = t0();
        let p = p();
        let h = Duration::hours;
        assert_eq!(p.level(120.0, false), 5);
        assert_eq!(p.level(30.0, false), 4);
        assert_eq!(p.level(5.0, false), 3);
        assert_eq!(p.level(1.5, false), 2);
        assert_eq!(p.level(0.0, false), 1);
        assert_eq!(p.level(0.0, true), 2);
        // 爆發中：1 小時後；冷門：直接到下一個檢查點（第 24 小時）
        assert_eq!(p.next_tiered(t0, t0, 5), Some((t0 + h(1), 5)));
        assert_eq!(p.next_tiered(t0, t0, 1), Some((t0 + h(24), 1)));
        // 第 2 級（24 小時）也不會跳過第 72 小時的公開判定
        assert_eq!(p.next_tiered(t0, t0 + h(60), 2), Some((t0 + h(72), 2)));
        // 第 72 小時之後冷門 → 第 28 天；之後凍結
        assert_eq!(p.next_tiered(t0, t0 + h(72), 1), Some((t0 + h(672), 1)));
        assert!(p.next_tiered(t0, t0 + h(672), 1).is_none());
        // 一篇從頭到尾都冷門的文章：擷取＋第 24 小時＋第 3 天＋第 28 天 = 4 次
        let (mut now, mut n) = (t0, 1);
        while let Some((next, _)) = p.next_tiered(t0, now, 1) {
            now = next;
            n += 1;
        }
        assert_eq!(n, 4);
    }

    #[test]
    fn publish_and_hot() {
        let t0 = t0();
        let p = p();
        assert!(!p.old_enough_to_publish(t0, t0 + Duration::hours(48)));
        assert!(p.old_enough_to_publish(t0, t0 + Duration::hours(72)));
        assert_eq!(net_push(["推", "推 ", "噓", "→"]), 1);
        assert_eq!(net_push(std::iter::repeat_n("推", 100)), p.hot_threshold);
    }
}
