//! 假 Docker（Unix socket 上的最小 HTTP 伺服器）測代理的容器狀態收集，以及服務異常的判斷（審查 P2-20、P2-21）。

use super::*;
use proto::container_problems;
use std::sync::atomic::{AtomicUsize, Ordering};

/// 假 Docker：列出 names 這些服務的容器；slow 裡的服務查細節時先等 delay
struct FakeDocker {
    path: String,
    /// 收到幾個「查細節／記憶體」的請求
    detail_requests: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeDocker {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

fn fake_docker(tag: &str, names: &[&str], slow: &[&str], delay: Duration) -> FakeDocker {
    let path = std::env::temp_dir().join(format!("pintt-fake-docker-{}-{tag}.sock", std::process::id())).to_string_lossy().to_string();
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let list: Vec<Value> = names
        .iter()
        .map(|n| {
            serde_json::json!({
                "Id": format!("id-{n}"), "Names": [format!("/pintt-{n}-1")], "Image": format!("pintt-{n}:dev"),
                "State": "running", "Status": "Up 2 hours",
                "Labels": { "com.docker.compose.project": "pintt", "com.docker.compose.service": n },
            })
        })
        .collect();
    let (list, slow): (String, Vec<String>) = (Value::Array(list).to_string(), slow.iter().map(|s| format!("id-{s}/")).collect());
    let detail_requests = Arc::new(AtomicUsize::new(0));
    let counter = detail_requests.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else { return };
            let (list, slow, counter) = (list.clone(), slow.clone(), counter.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; 2048];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = head.split(' ').nth(1).unwrap_or("").to_string();
                let body = if path.contains("/containers/json") {
                    list
                } else {
                    counter.fetch_add(1, Ordering::SeqCst);
                    if slow.iter().any(|id| path.contains(id.as_str())) {
                        tokio::time::sleep(delay).await;
                    }
                    if path.contains("/stats") {
                        r#"{"memory_stats":{"usage":1000,"limit":5000,"stats":{"inactive_file":100}}}"#.to_string()
                    } else {
                        r#"{"State":{"Health":{"Status":"healthy"},"StartedAt":"2026-12-22T00:00:00Z","ExitCode":0},"RestartCount":0}"#.to_string()
                    }
                };
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await;
            });
        }
    });
    FakeDocker { path, detail_requests, task }
}

fn agent(docker: &FakeDocker, deadline: Duration) -> Arc<Agent> {
    Arc::new(Agent {
        docker: Docker { socket: docker.path.clone() },
        project: "pintt".into(),
        restartable: vec!["crawler".into()],
        required: vec!["db".into(), "crawler".into()],
        last_restart: Mutex::new(HashMap::new()),
        collect_deadline: deadline,
    })
}

/// P2-21：兩個容器回得很慢 → 整批在期限內回來，快的有細節，慢的標成 incomplete，但「在執行」的狀態都留著
#[tokio::test]
async fn slow_containers_do_not_fail_the_whole_batch() {
    let d = fake_docker("slow", &["db", "crawler", "imager", "seo", "backup"], &["imager", "seo"], Duration::from_secs(30));
    let a = agent(&d, Duration::from_millis(800));
    let t0 = Instant::now();
    let (items, incomplete) = a.containers().await.unwrap();
    assert!(t0.elapsed() < Duration::from_millis(1500), "整批共用一個期限，不是每個容器各等一次：{:?}", t0.elapsed());
    assert_eq!(items.len(), 5);
    assert_eq!(incomplete, ["imager", "seo"]);
    assert!(items.iter().all(|c| c.state == "running"), "清單上的狀態都保留");
    let db = items.iter().find(|c| c.service == "db").unwrap();
    assert_eq!((db.health.as_deref(), db.mem_usage, db.mem_limit), (Some("healthy"), Some(900), Some(5000)));
    let slow = items.iter().find(|c| c.service == "imager").unwrap();
    assert_eq!((slow.health.as_deref(), slow.mem_usage), (None, None));
    // 細節沒拿到不代表服務掛了：不會因此報異常
    assert!(container_problems(&items, &a.required).is_empty());
}

/// P2-21：並行查詢——6 個各要 300 毫秒，總共不會是 6 倍
#[tokio::test]
async fn details_are_fetched_in_parallel() {
    let names = ["a", "b", "c", "d", "e", "f"];
    let d = fake_docker("par", &names, &names, Duration::from_millis(300));
    let a = agent(&d, Duration::from_secs(10));
    let t0 = Instant::now();
    let (items, incomplete) = a.containers().await.unwrap();
    assert!(incomplete.is_empty() && items.len() == 6);
    // 依序的話是 6 × (300 + 300) = 3.6 秒；並行約 0.6 秒
    assert!(t0.elapsed() < Duration::from_millis(1800), "{:?}", t0.elapsed());
}

/// P2-21：呼叫端等不及斷線之後，代理不再繼續向 Docker 查
#[tokio::test]
async fn work_stops_when_the_client_leaves() {
    let d = fake_docker("leave", &["db", "crawler"], &["db", "crawler"], Duration::from_millis(600));
    let a = agent(&d, Duration::from_secs(10));
    let (mut client, server) = UnixStream::pair().unwrap();
    let serving = tokio::spawn(serve_conn(a, server));
    client.write_all(b"{\"op\":\"containers\"}\n").await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(d.detail_requests.load(Ordering::SeqCst), 2, "兩個容器的細節查詢已經送出");
    drop(client);
    // 連線的處理馬上結束；等超過細節查詢的時間，第二階段（記憶體）的查詢沒有再發出去
    tokio::time::timeout(Duration::from_millis(300), serving).await.expect("對方斷線後處理要馬上結束").unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(d.detail_requests.load(Ordering::SeqCst), 2, "斷線後沒有新的 Docker 查詢");
}

/// 對照：呼叫端有等的話，同樣的情況會查完（細節＋記憶體共 4 個請求）並收到回應
#[tokio::test]
async fn a_waiting_client_gets_the_full_answer() {
    let d = fake_docker("stay", &["db", "crawler"], &["db", "crawler"], Duration::from_millis(100));
    let a = agent(&d, Duration::from_secs(10));
    let (client, server) = UnixStream::pair().unwrap();
    tokio::spawn(serve_conn(a, server));
    let (rd, mut wr) = client.into_split();
    wr.write_all(b"{\"op\":\"containers\"}\n").await.unwrap();
    let mut line = String::new();
    BufReader::new(rd).read_line(&mut line).await.unwrap();
    let Response::Containers { items, required, incomplete } = serde_json::from_str(&line).unwrap() else { panic!("{line}") };
    assert_eq!((items.len(), required, incomplete.len()), (2, vec!["db".to_string(), "crawler".to_string()], 0));
    assert_eq!(d.detail_requests.load(Ordering::SeqCst), 4);
}

fn c(service: &str, state: &str, health: Option<&str>, exit: Option<i64>) -> Container {
    Container {
        service: service.into(),
        name: format!("pintt-{service}-1"),
        image: String::new(),
        state: state.into(),
        status: if state == "running" { "Up 2 hours".into() } else { format!("Exited ({})", exit.unwrap_or(0)) },
        health: health.map(str::to_string),
        started_at: None,
        finished_at: None,
        exit_code: exit,
        restart_count: 0,
        mem_usage: None,
        mem_limit: None,
        restartable: false,
    }
}

/// P2-20：容器清單是空的、少一個必要服務都要報；選用服務刻意停著不報；恢復後不報
#[test]
fn missing_required_services_are_problems() {
    let required: Vec<String> = ["db", "crawler", "notifier"].iter().map(|s| s.to_string()).collect();
    let all = vec![c("db", "running", Some("healthy"), None), c("crawler", "running", None, None), c("notifier", "running", None, None)];
    assert!(container_problems(&all, &required).is_empty(), "全部正常");

    // 空清單：每個必要服務都列出來（以前是「所有服務正常」）
    let empty = container_problems(&[], &required);
    assert_eq!(empty, ["db（沒有這個容器）", "crawler（沒有這個容器）", "notifier（沒有這個容器）"]);
    // 舊版代理沒給必要清單時，空清單也不能算正常
    assert_eq!(container_problems(&[], &[]), ["容器清單是空的"]);

    // 少一個必要服務（容器被移除）
    assert_eq!(container_problems(&all[..2], &required), ["notifier（沒有這個容器）"]);
    // 必要服務停了、或不健康
    let mut down = all.clone();
    down[1] = c("crawler", "exited", None, Some(137));
    down[0] = c("db", "running", Some("unhealthy"), None);
    assert_eq!(container_problems(&down, &required), ["db（Up 2 hours）", "crawler（Exited (137)）"]);

    // 選用服務（不在必要清單）：沒有容器、或刻意停著都不報；一次性的 migrate 正常結束不報
    let mut with_optional = all.clone();
    with_optional.push(c("tunnel", "exited", None, Some(0)));
    with_optional.push(c("migrate", "exited", None, Some(0)));
    assert!(container_problems(&with_optional, &required).is_empty());
    // 但選用服務在跑卻不健康、一直重啟，或 migrate 失敗，要報
    let mut broken = all.clone();
    broken.push(c("tunnel", "running", Some("unhealthy"), None));
    broken.push(c("migrate", "exited", None, Some(1)));
    let mut restarting = c("extra", "restarting", None, None);
    restarting.status = "Restarting (1) 5 seconds ago".into();
    broken.push(restarting);
    assert_eq!(container_problems(&broken, &required), ["tunnel（Up 2 hours）", "migrate（Exited (1)）", "extra（Restarting (1) 5 seconds ago）"]);

    // 恢復：必要服務回來之後沒有問題（警報端會送出「已恢復」）
    assert!(container_problems(&all, &required).is_empty());
}
