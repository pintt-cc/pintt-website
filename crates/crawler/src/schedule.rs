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
    /// 第 1 級冷門非公開文章：略過試探與中間檢查點，直跳最後一個（第 28 天）最終檢查點
    pub cold_final_only: bool,
    /// 爆文發文後 24 小時內，至少每隔這麼久查一次（熱度曲線與推文較完整）
    pub hot_first_day: Duration,
    /// 公式排程（開啟時取代分級間隔）
    pub formula: Formula,
    /// 負載倍率（≥ 1）：預估請求量超過上限時，公式的間隔等比例拉長。由 worker 定期更新
    pub load_scale: f64,
}

#[derive(Debug, Clone)]
pub struct Formula {
    pub enabled: bool,
    /// 每次複查預計的新推文數
    pub target: f64,
    pub min: Duration,
    /// 文章年齡分段（小時，遞增）與各段最長間隔
    pub age_hours: Vec<i64>,
    pub caps: Vec<Duration>,
    pub load_percent: i64,
}

/// 小時數（可為小數）→ Duration；太大的值截斷，避免溢位
fn hours_f(h: f64) -> Duration {
    Duration::seconds((h * 3600.0).clamp(0.0, 1e9) as i64)
}

fn scaled(d: Duration, s: f64) -> Duration {
    hours_f(d.num_seconds() as f64 / 3600.0 * s)
}

/// 平滑後的推文速度：這次區間的速度與上次的平均（沒有上次就用這次）
pub fn smooth_rate(prev: Option<f64>, now: f64) -> f64 {
    match prev {
        Some(p) if p.is_finite() && p >= 0.0 => 0.5 * p + 0.5 * now,
        _ => now,
    }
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
            cold_final_only: s.bool("crawler.tiers.cold_final_only"),
            hot_first_day: Duration::minutes(s.int("crawler.hot_first_day_minutes")),
            formula: Formula {
                enabled: s.bool("crawler.formula.enabled"),
                target: s.int("crawler.formula.target_pushes") as f64,
                min: Duration::minutes(s.int("crawler.formula.min_minutes")),
                age_hours: s.int_list("crawler.formula.age_hours"),
                caps: s.int_list("crawler.formula.cap_minutes").into_iter().map(Duration::minutes).collect(),
                load_percent: s.int("crawler.formula.load_percent"),
            },
            load_scale: 1.0,
        }
    }

    /// 負載倍率：下一小時預計的複查數 ÷（每小時最大處理量 × 上限比例），限制在 1～4 倍
    pub fn load_scale_for(&self, due_next_hour: i64, gap_ms: i64) -> f64 {
        // 每次請求的平均間隔 = 設定值 + 平均 250 毫秒隨機
        let capacity = 3_600_000.0 / (gap_ms.max(1000) + 250) as f64;
        let budget = capacity * self.formula.load_percent as f64 / 100.0;
        (due_next_hour as f64 / budget).clamp(1.0, 4.0)
    }

    /// 公式排程：預計累積 target 則新推文時再查。
    /// - 間隔 ＝ target ÷ 推文速度，限制在最短間隔～該年齡段的最長間隔
    /// - 速度慢到連最長的那段都等不到 → 冷門，只在固定檢查點查
    /// - 還沒爆、淨推文在增加：預計達到門檻的時間的一半就查
    /// - 超過最後一個年齡段：只在固定檢查點查
    /// - 一律不跳過固定檢查點；過了最後一個 → None（凍結）
    pub fn next_formula(
        &self,
        first_seen: DateTime<Utc>,
        posted: DateTime<Utc>,
        now: DateTime<Utc>,
        rate: f64,
        net: i32,
        net_rate: f64,
    ) -> Option<DateTime<Utc>> {
        let last = first_seen + Duration::hours(*self.checkpoints.last()?);
        if now >= last - Duration::minutes(1) {
            return None;
        }
        let checkpoint = self.checkpoints.iter().map(|h| first_seen + Duration::hours(*h)).find(|t| *t > now + Duration::minutes(1))?;
        let f = &self.formula;
        let s = self.load_scale.max(1.0);
        let age = now - posted;
        let Some(i) = f.age_hours.iter().position(|h| age < Duration::hours(*h)) else {
            return Some(checkpoint);
        };
        let cap = scaled(*f.caps.get(i)?, s);
        let cap_max = scaled(f.caps.iter().copied().max()?, s);
        let min = f.min.min(cap);
        let mut iv = (rate > 0.0)
            .then(|| hours_f(f.target * s / rate))
            .filter(|d| *d <= cap_max)
            .map(|d| d.clamp(min, cap));
        if net < self.hot_threshold && net_rate > 0.0 {
            let hit = hours_f((self.hot_threshold - net) as f64 / net_rate / 2.0).max(min);
            iv = Some(iv.map_or(hit, |d| d.min(hit)));
        }
        Some(iv.map_or(checkpoint, |d| (now + d).min(checkpoint)))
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
    /// 若開啟 `cold_final_only`，第 1 級且非公開爆文會略過中間檢查點，直跳最後一個（第 28 天）最終檢查點。
    /// 回傳（下次時間, 等級）；None = 已過最後一個檢查點 → 凍結。
    pub fn next_tiered(
        &self,
        first_seen: DateTime<Utc>,
        now: DateTime<Utc>,
        level: u8,
        is_public: bool,
    ) -> Option<(DateTime<Utc>, u8)> {
        let last = first_seen + Duration::hours(*self.checkpoints.last()?);
        if now >= last - Duration::minutes(1) {
            return None;
        }
        if level <= 1 && !is_public && self.cold_final_only {
            return Some((last, level));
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

    /// 爆文發文後 24 小時內：下次複查不晚於 hot_first_day 之後
    pub fn cap_hot_first_day(&self, next: Option<DateTime<Utc>>, net: i32, posted: DateTime<Utc>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        if net >= self.hot_threshold && now - posted < Duration::hours(24) {
            next.map(|t| t.min(now + self.hot_first_day))
        } else {
            next
        }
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
    fn hot_first_day() {
        let p = p();
        let t0 = Utc::now();
        let late = Some(t0 + Duration::hours(6));
        assert_eq!(p.cap_hot_first_day(late, 150, t0 - Duration::hours(3), t0), Some(t0 + Duration::minutes(60)));
        assert_eq!(p.cap_hot_first_day(late, 50, t0 - Duration::hours(3), t0), late);
        assert_eq!(p.cap_hot_first_day(late, 150, t0 - Duration::hours(30), t0), late);
        assert_eq!(p.cap_hot_first_day(None, 150, t0 - Duration::hours(3), t0), None);
    }

    #[test]
    fn formula() {
        let p = p();
        let t0 = t0();
        let (h, m) = (Duration::hours, Duration::minutes);
        let now = t0 + h(2);
        let next = |rate, net, net_rate| p.next_formula(t0, t0, now, rate, net, net_rate).map(|t| t - now);
        // 每小時 30 則 → 15 則要 30 分鐘
        assert_eq!(next(30.0, 10, 0.0), Some(m(30)));
        // 很快 → 不短於 15 分鐘
        assert_eq!(next(1000.0, 10, 0.0), Some(m(15)));
        // 每小時 2 則 → 7.5 小時，但發文 6 小時內最長 3 小時
        assert_eq!(next(2.0, 10, 0.0), Some(h(3)));
        // 冷門（15 則要 30 小時以上）→ 下一個檢查點（第 24 小時）
        assert_eq!(next(0.4, 0, 0.0), Some(h(22)));
        assert_eq!(next(0.0, 0, 0.0), Some(h(22)));
        // 淨推文 80、每小時 +20：1 小時後到 100 → 半小時後查
        assert_eq!(next(10.0, 80, 20.0), Some(m(30)));
        // 已爆：不套門檻規則
        assert_eq!(next(10.0, 150, 20.0), Some(m(90)));
        // 發文 10 小時：最長 6 小時
        let later = t0 + h(10);
        assert_eq!(p.next_formula(t0, t0, later, 1.0, 0, 0.0), Some(later + h(6)));
        // 超過 72 小時：只在檢查點
        let old = t0 + h(80);
        assert_eq!(p.next_formula(t0, t0, old, 50.0, 0, 0.0), Some(t0 + h(672)));
        assert_eq!(p.next_formula(t0, t0, t0 + h(672), 50.0, 0, 0.0), None);
        // 負載 2 倍：間隔加倍
        let mut busy = p.clone();
        busy.load_scale = 2.0;
        assert_eq!(busy.next_formula(t0, t0, now, 30.0, 10, 0.0).map(|t| t - now), Some(h(1)));
        assert_eq!(p.load_scale_for(1000, 1000), 1.0);
        assert!((p.load_scale_for(4032, 1000) - 2.0).abs() < 1e-9);
        assert_eq!(p.load_scale_for(1_000_000, 1000), 4.0);
        assert_eq!(smooth_rate(None, 10.0), 10.0);
        assert_eq!(smooth_rate(Some(20.0), 10.0), 15.0);
    }

    #[test]
    fn probe() {
        let p = p();
        let t0 = t0();
        let m = Duration::minutes;
        assert_eq!(p.next_probe(t0, t0 + m(1)), Some(t0 + m(30)));
        assert_eq!(p.next_probe(t0, t0 + m(30)), Some(t0 + m(120)));
        assert_eq!(p.next_probe(t0, t0 + m(120)), None);
        // 冷門文章（第 1 級）第一次擷取後，若關閉 cold_final_only，下次是 30 分鐘後的試探
        let mut p_legacy = p.clone();
        p_legacy.cold_final_only = false;
        let (cp, _) = p_legacy.next_tiered(t0, t0 + m(1), 1, false).unwrap();
        assert_eq!(cp.min(p_legacy.next_probe(t0, t0 + m(1)).unwrap()), t0 + m(30));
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
        // 爆發中：1 小時後；冷門非公開（預設 cold_final_only=true）：直跳第 28 天最終檢查點
        assert_eq!(p.next_tiered(t0, t0, 5, false), Some((t0 + h(1), 5)));
        assert_eq!(p.next_tiered(t0, t0, 1, false), Some((t0 + h(672), 1)));
        assert!(p.next_tiered(t0, t0 + h(672), 1, false).is_none());
        // 冷門非公開文章一生只查 2 次：初次擷取＋第 28 天最終檢查點
        let (mut now, mut n) = (t0, 1);
        while let Some((next, _)) = p.next_tiered(t0, now, 1, false) {
            now = next;
            n += 1;
        }
        assert_eq!(n, 2);
        // 已公開爆文就算降到第 1 級，仍照走 24h／72h／28 天檢查點
        assert_eq!(p.next_tiered(t0, t0, 1, true), Some((t0 + h(24), 1)));
        // 第 2 級（24 小時）也不會跳過第 72 小時的公開判定
        assert_eq!(p.next_tiered(t0, t0 + h(60), 2, false), Some((t0 + h(72), 2)));
        // 關閉 cold_final_only 時回到原本 4 次（擷取＋24h＋72h＋28天）
        let mut p_legacy = p.clone();
        p_legacy.cold_final_only = false;
        assert_eq!(p_legacy.next_tiered(t0, t0, 1, false), Some((t0 + h(24), 1)));
        let (mut now, mut n) = (t0, 1);
        while let Some((next, _)) = p_legacy.next_tiered(t0, now, 1, false) {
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
