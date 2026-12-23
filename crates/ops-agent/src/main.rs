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
    /// 一定要在執行的服務（notifier 用來判斷有沒有服務不見了）
    required: Vec<String>,
    last_restart: Mutex<HashMap<String, Instant>>,
    /// 取容器狀態整批的期限
    collect_deadline: Duration,
}

const RESTART_COOLDOWN: Duration = Duration::from_secs(60);
/// 取容器狀態整批最多花多久。呼叫端（後台、警報）等 20 秒，要比它短，逾時也來得及把已經拿到的回出去
const COLLECT_DEADLINE: Duration = Duration::from_secs(12);
/// 同時向 Docker 查幾個容器
const COLLECT_PARALLEL: usize = 6;
/// 沒設定 REQUIRED 時的必要服務（compose.yaml 裡沒有 profile 的長駐服務；tunnel 是選用的、migrate 是一次性的）
const DEFAULT_REQUIRED: &str = "db,crawler,imager,admin-api,admin-web,public-api,member-api,public-web,backup,ops-agent,notifier,seo";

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

    /// 容器狀態。每個容器要另外查細節（健康狀態、記憶體），Docker 忙的時候一個就可能卡十幾秒：
    /// 有限並行地查，整批共用一個期限；到期就回已經拿到的，沒拿到細節的服務列在 incomplete。
    /// 容器有沒有在執行以清單為準（清單本身拿不到才算失敗），所以部分逾時不會變成「全部不明」。
    /// 呼叫端取消（這個 future 被丟掉）時，還在跑的查詢一起取消。
    async fn containers(&self) -> Result<(Vec<Container>, Vec<String>)> {
        let deadline = tokio::time::Instant::now() + self.collect_deadline;
        let list = tokio::time::timeout_at(deadline, self.list()).await.map_err(|_| anyhow::anyhow!("Docker 逾時"))??;
        let sem = Arc::new(tokio::sync::Semaphore::new(COLLECT_PARALLEL));
        let mut set = tokio::task::JoinSet::new();
        for (i, c) in list.iter().enumerate() {
            let Some(id) = c["Id"].as_str().map(str::to_string) else { continue };
            let running = c["State"].as_str() == Some("running");
            let (docker, sem, wait) = (self.docker.clone(), sem.clone(), self.collect_deadline);
            set.spawn(async move {
                let _permit = sem.acquire_owned().await;
                let inspect = docker.json_within(&format!("/containers/{id}/json"), wait).await.ok();
                let stats = if running { docker.json_within(&format!("/containers/{id}/stats?stream=false&one-shot=true"), wait).await.ok() } else { None };
                (i, inspect, stats)
            });
        }
        let mut details: HashMap<usize, (Option<Value>, Option<Value>)> = HashMap::new();
        loop {
            match tokio::time::timeout_at(deadline, set.join_next()).await {
                Ok(Some(Ok((i, inspect, stats)))) => {
                    details.insert(i, (inspect, stats));
                }
                Ok(Some(Err(_))) => {}
                Ok(None) => break,
                Err(_) => {
                    // 期限到了：剩下的不等了（丟掉 JoinSet 會取消還在跑的查詢）
                    set.abort_all();
                    break;
                }
            }
        }
        let mut out = Vec::new();
        let mut incomplete = Vec::new();
        for (i, c) in list.iter().enumerate() {
            if c["Id"].as_str().is_none() {
                continue;
            }
            let service = c["Labels"]["com.docker.compose.service"].as_str().unwrap_or("").to_string();
            let (inspect, stats) = details.remove(&i).unwrap_or((None, None));
            if inspect.is_none() {
                incomplete.push(service.clone());
            }
            let inspect = inspect.unwrap_or(Value::Null);
            let (mem_usage, mem_limit) = match &stats {
                Some(s) => {
                    let usage = s["memory_stats"]["usage"].as_u64();
                    let cache = s["memory_stats"]["stats"]["inactive_file"].as_u64().unwrap_or(0);
                    (usage.map(|u| u.saturating_sub(cache)), s["memory_stats"]["limit"].as_u64())
                }
                None => (None, None),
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
        incomplete.sort();
        Ok((out, incomplete))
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
                Request::Containers => {
                    let (items, incomplete) = self.containers().await?;
                    Response::Containers { items, required: self.required.clone(), incomplete }
                }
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
    let mut rd = BufReader::new(rd.take(4096));
    let mut line = String::new();
    // 請求最多 4KB、10 秒內要送完
    tokio::time::timeout(Duration::from_secs(10), rd.read_line(&mut line)).await.context("請求逾時")??;
    let resp = match serde_json::from_str::<Request>(line.trim()) {
        // 重啟不能做到一半丟下：就算對方等不及走了也做完
        Ok(req @ Request::Restart { .. }) => agent.handle(req).await,
        // 其他都是唯讀查詢：對方斷線（等不及了）就不用再查，讓出 Docker 與名額
        Ok(req) => {
            let mut probe = [0u8; 1];
            tokio::select! {
                r = agent.handle(req) => r,
                _ = rd.read(&mut probe) => return Ok(()),
            }
        }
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
        required: std::env::var("REQUIRED")
            .unwrap_or_else(|_| DEFAULT_REQUIRED.into())
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        last_restart: Mutex::new(HashMap::new()),
        collect_deadline: COLLECT_DEADLINE,
    });
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).with_context(|| format!("無法建立 {path}"))?;
    // 只有同一個使用者（admin-api、notifier 都是 65532）連得進來
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    info!(version = env!("CARGO_PKG_VERSION"), socket = %path, project = %agent.project, restartable = ?agent.restartable, required = ?agent.required, "pintt-ops-agent 啟動");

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

#[cfg(test)]
mod tests;
