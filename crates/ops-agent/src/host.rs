//! 主機狀態。容器裡的 /proc/stat、/proc/meminfo、/proc/loadavg 反映的是整台主機。
//! 磁碟用根目錄（容器的 overlay 檔案系統就在 Docker 資料目錄所在的磁碟上）。

use crate::proto::Host;
use anyhow::{anyhow, Result};
use std::time::Duration;

fn cpu_times(stat: &str) -> Option<(u64, u64)> {
    let f: Vec<u64> = stat.lines().next()?.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
    if f.len() < 4 {
        return None;
    }
    let idle = f[3] + f.get(4).copied().unwrap_or(0);
    Some((f.iter().take(8).sum(), idle))
}

fn meminfo(text: &str, key: &str) -> u64 {
    text.lines()
        .find(|l| l.starts_with(key) && l[key.len()..].starts_with(':'))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        * 1024
}

pub async fn read() -> Result<Host> {
    let s1 = tokio::fs::read_to_string("/proc/stat").await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let s2 = tokio::fs::read_to_string("/proc/stat").await?;
    let (t1, i1) = cpu_times(&s1).ok_or_else(|| anyhow!("無法讀取 CPU"))?;
    let (t2, i2) = cpu_times(&s2).ok_or_else(|| anyhow!("無法讀取 CPU"))?;
    let dt = t2.saturating_sub(t1).max(1);
    let cpu_percent = 100.0 * (dt - i2.saturating_sub(i1).min(dt)) as f64 / dt as f64;
    let cpus = s2.lines().filter(|l| l.starts_with("cpu") && l.as_bytes().get(3).is_some_and(u8::is_ascii_digit)).count() as u32;

    let la = tokio::fs::read_to_string("/proc/loadavg").await?;
    let l: Vec<f64> = la.split_whitespace().take(3).filter_map(|x| x.parse().ok()).collect();
    let mem = tokio::fs::read_to_string("/proc/meminfo").await?;
    let up = tokio::fs::read_to_string("/proc/uptime").await?;
    let st = rustix::fs::statvfs("/")?;
    Ok(Host {
        cpus,
        cpu_percent: (cpu_percent * 10.0).round() / 10.0,
        load: [l.first().copied().unwrap_or(0.0), l.get(1).copied().unwrap_or(0.0), l.get(2).copied().unwrap_or(0.0)],
        mem_total: meminfo(&mem, "MemTotal"),
        mem_available: meminfo(&mem, "MemAvailable"),
        swap_total: meminfo(&mem, "SwapTotal"),
        swap_free: meminfo(&mem, "SwapFree"),
        disk_total: st.f_blocks * st.f_frsize,
        disk_free: st.f_bavail * st.f_frsize,
        uptime_secs: up.split_whitespace().next().and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0) as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_proc() {
        let (t, i) = cpu_times("cpu  10 0 5 80 5 0 0 0 0 0\ncpu0 1 2 3 4\n").unwrap();
        assert_eq!((t, i), (100, 85));
        let m = "MemTotal:        8000 kB\nMemAvailable:    2000 kB\n";
        assert_eq!(meminfo(m, "MemTotal"), 8000 * 1024);
        assert_eq!(meminfo(m, "Mem"), 0);
    }
}
