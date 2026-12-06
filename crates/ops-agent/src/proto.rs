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
    Containers { items: Vec<Container> },
    Restarted { service: String },
    Logs { service: String, text: String },
    Error { message: String },
}
