//! pintt-ops-agent：唯一碰得到 Docker 的元件。
//!
//! - 沒有網路（network_mode: none），只開一個 Unix socket 給 admin-api 與 notifier。
//! - 只做四件事：主機狀態、pintt 容器狀態、讀日誌、重啟白名單裡的 pintt 服務。
//!   不能停止／刪除容器、不能碰其他專案、不能更新套件、不能重開機。
//! - 每個服務 60 秒內只能重啟一次。

mod docker;
mod host;
mod proto;

use anyhow::{bail, Context, Result};
use docker::Docker;
use proto::{Container, Request, Response};
use serde_json::Value;
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Mutex;
use tracing::{info, warn};

struct Agent {
    docker: Docker,
    project: String,
    restartable: Vec<String>,
    last_restart: Mutex<HashMap<String, Instant>>,
}

const RESTART_COOLDOWN: Duration = Duration::from_secs(60);

fn str_at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    path.iter().try_fold(v, |v, k| v.get(*k))?.as_str()
}

impl Agent {
    /// 找出這個專案的容器（以 compose 標籤過濾，碰不到其他專案）
    async fn list(&self) -> Result<Vec<Value>> {
        let filter = format!(r#"{{"label":["com.docker.compose.project={}"]}}"#, self.project);
        let enc: String = filter
            .bytes()
            .map(|b| if b.is_ascii_alphanumeric() || b"-_.".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
            .collect();
        match self.docker.json(&format!("/containers/json?all=1&filters={enc}")).await? {
            Value::Array(a) => Ok(a),
            _ => bail!("Docker 回應格式錯誤"),
        }
    }

    async fn find(&self, service: &str) -> Result<String> {
        for c in self.list().await? {
            let labels = &c["Labels"];
            if labels["com.docker.compose.project"].as_str() == Some(self.project.as_str())
                && labels["com.docker.compose.service"].as_str() == Some(service)
            {
                if let Some(id) = c["Id"].as_str() {
                    return Ok(id.to_string());
                }
            }
        }
        bail!("找不到服務 {service}")
    }

    async fn containers(&self) -> Result<Vec<Container>> {
        let mut out = Vec::new();
        for c in self.list().await? {
            let Some(id) = c["Id"].as_str() else { continue };
            let service = c["Labels"]["com.docker.compose.service"].as_str().unwrap_or("").to_string();
            let inspect = self.docker.json(&format!("/containers/{id}/json")).await.unwrap_or(Value::Null);
            let running = c["State"].as_str() == Some("running");
            let (mem_usage, mem_limit) = if running {
                match self.docker.json(&format!("/containers/{id}/stats?stream=false&one-shot=true")).await {
                    Ok(s) => {
                        let usage = s["memory_stats"]["usage"].as_u64();
                        let cache = s["memory_stats"]["stats"]["inactive_file"].as_u64().unwrap_or(0);
                        (usage.map(|u| u.saturating_sub(cache)), s["memory_stats"]["limit"].as_u64())
                    }
                    Err(_) => (None, None),
                }
            } else {
                (None, None)
            };
            out.push(Container {
                restartable: self.restartable.contains(&service),
                service,
                name: c["Names"][0].as_str().unwrap_or("").trim_start_matches('/').to_string(),
                image: c["Image"].as_str().unwrap_or("").to_string(),
                state: c["State"].as_str().unwrap_or("").to_string(),
                status: c["Status"].as_str().unwrap_or("").to_string(),
                health: str_at(&inspect, &["State", "Health", "Status"]).map(str::to_string),
                started_at: str_at(&inspect, &["State", "StartedAt"]).map(str::to_string),
                finished_at: str_at(&inspect, &["State", "FinishedAt"]).map(str::to_string),
                exit_code: inspect["State"]["ExitCode"].as_i64(),
                restart_count: inspect["RestartCount"].as_i64().unwrap_or(0),
                mem_usage,
                mem_limit,
            });
        }
        out.sort_by(|a, b| a.service.cmp(&b.service));
        Ok(out)
    }

    async fn restart(&self, service: &str) -> Result<()> {
        if !self.restartable.iter().any(|s| s == service) {
            bail!("{service} 不在可重啟清單");
        }
        {
            let mut last = self.last_restart.lock().await;
            if last.get(service).is_some_and(|t| t.elapsed() < RESTART_COOLDOWN) {
                bail!("{service} 剛重啟過，請稍候再試");
            }
            last.insert(service.to_string(), Instant::now());
        }
        let id = self.find(service).await?;
        warn!(service, "重啟服務");
        self.docker.restart(&id).await
    }

    async fn handle(&self, req: Request) -> Response {
        let r: Result<Response> = async {
            Ok(match req {
                Request::Host => Response::Host(host::read().await?),
                Request::Containers => Response::Containers { items: self.containers().await? },
                Request::Restart { service } => {
                    self.restart(&service).await?;
                    Response::Restarted { service }
                }
                Request::Logs { service, lines } => {
                    let id = self.find(&service).await?;
                    Response::Logs { text: self.docker.logs(&id, lines.clamp(1, 2000)).await?, service }
                }
            })
        }
        .await;
        r.unwrap_or_else(|e| Response::Error { message: format!("{e:#}") })
    }
}

async fn serve_conn(agent: Arc<Agent>, stream: UnixStream) -> Result<()> {
    let (rd, mut wr) = stream.into_split();
    let mut line = String::new();
    // 請求最多 4KB、10 秒內要送完
    tokio::time::timeout(Duration::from_secs(10), BufReader::new(rd.take(4096)).read_line(&mut line))
        .await
        .context("請求逾時")??;
    let resp = match serde_json::from_str::<Request>(line.trim()) {
        Ok(req) => agent.handle(req).await,
        Err(_) => Response::Error { message: "請求格式錯誤".into() },
    };
    let mut out = serde_json::to_vec(&resp)?;
    out.push(b'\n');
    wr.write_all(&out).await?;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).init();
    let path = std::env::var("AGENT_SOCKET").unwrap_or_else(|_| "/run/pintt-ops/agent.sock".into());
    let agent = Arc::new(Agent {
        docker: Docker { socket: std::env::var("DOCKER_SOCKET").unwrap_or_else(|_| "/var/run/docker.sock".into()) },
        project: std::env::var("COMPOSE_PROJECT").unwrap_or_else(|_| "pintt".into()),
        restartable: std::env::var("RESTARTABLE")
            .unwrap_or_else(|_| "crawler,imager,admin-api,admin-web,notifier,public-api,public-web".into())
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        last_restart: Mutex::new(HashMap::new()),
    });
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).with_context(|| format!("無法建立 {path}"))?;
    // 只有同一個使用者（admin-api、notifier 都是 65532）連得進來
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    info!(version = env!("CARGO_PKG_VERSION"), socket = %path, project = %agent.project, restartable = ?agent.restartable, "pintt-ops-agent 啟動");

    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    // 同時最多處理 4 個請求
    let sem = Arc::new(tokio::sync::Semaphore::new(4));
    loop {
        tokio::select! {
            _ = term.recv() => break,
            r = listener.accept() => {
                let (stream, _) = r?;
                let Ok(permit) = sem.clone().try_acquire_owned() else { continue };
                let agent = agent.clone();
                tokio::spawn(async move {
                    if let Err(e) = serve_conn(agent, stream).await {
                        warn!("請求失敗：{e:#}");
                    }
                    drop(permit);
                });
            }
        }
    }
    let _ = std::fs::remove_file(&path);
    Ok(())
}
