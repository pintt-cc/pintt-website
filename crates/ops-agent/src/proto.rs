//! 維運代理的通訊格式：一行 JSON 請求、一行 JSON 回應（Unix socket）。
//! admin-api 與 notifier 共用同一份定義（以 #[path] 引入）。

use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// 主機 CPU／記憶體／磁碟／負載
    Host,
    /// pintt 的容器狀態
    Containers,
    /// 重啟一個 pintt 服務（只限白名單）
    Restart { service: String },
    /// 最近的日誌
    Logs { service: String, lines: u32 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Host {
    pub cpus: u32,
    pub cpu_percent: f64,
    pub load: [f64; 3],
    pub mem_total: u64,
    pub mem_available: u64,
    pub swap_total: u64,
    pub swap_free: u64,
    pub disk_total: u64,
    pub disk_free: u64,
    pub uptime_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Container {
    pub service: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub status: String,
    pub health: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub exit_code: Option<i64>,
    pub restart_count: i64,
    pub mem_usage: Option<u64>,
    pub mem_limit: Option<u64>,
    pub restartable: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Response {
    Host(Host),
    Containers {
        items: Vec<Container>,
        /// 這個部署一定要有、而且要在執行的服務（代理的設定）。清單裡的服務不見了也算異常
        #[serde(default)]
        required: Vec<String>,
        /// 期限內沒拿到細節（健康狀態、記憶體）的服務：狀態仍以容器清單為準
        #[serde(default)]
        incomplete: Vec<String>,
    },
    Restarted { service: String },
    Logs { service: String, text: String },
    Error { message: String },
}

/// 哪些服務有問題（給警報與後台用）。
/// - 必要服務（required）：容器不見了、不在執行、或不健康都算。容器清單整個是空的時，每個必要服務都會列出來。
/// - 其他容器：一次性的 migrate 正常結束不算；選用的服務停著不算（刻意停用）；
///   但在執行卻不健康、一直重啟、或 migrate 失敗要算。
/// - required 是空的（舊版代理沒給）：退回舊規則——不在執行就算，而且容器清單不能是空的。
#[allow(dead_code)]
pub fn container_problems(items: &[Container], required: &[String]) -> Vec<String> {
    let mut bad = Vec::new();
    for svc in required {
        let mine: Vec<&Container> = items.iter().filter(|c| &c.service == svc).collect();
        if mine.is_empty() {
            bad.push(format!("{svc}（沒有這個容器）"));
        }
    }
    if required.is_empty() && items.is_empty() {
        bad.push("容器清單是空的".to_string());
    }
    for c in items {
        let one_shot_ok = c.service == "migrate" && c.state == "exited" && c.exit_code == Some(0);
        let unhealthy = c.health.as_deref() == Some("unhealthy");
        let must_run = required.is_empty() || required.contains(&c.service) || c.service == "migrate";
        let wrong = if must_run {
            !one_shot_ok && (c.state != "running" || unhealthy)
        } else {
            (c.state == "running" && unhealthy) || c.state == "restarting" || c.state == "dead"
        };
        if wrong {
            bad.push(format!("{}（{}）", c.service, if c.status.is_empty() { c.state.as_str() } else { c.status.as_str() }));
        }
    }
    bad
}
