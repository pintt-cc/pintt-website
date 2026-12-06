//! 呼叫維運代理（admin-api 與 notifier 以 #[path] 引入）。

use super::proto::{Request, Response};
use anyhow::{anyhow, Context, Result};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::time::{timeout, Duration};

pub async fn call(socket: &str, req: &Request, wait: Duration) -> Result<Response> {
    let fut = async {
        let mut s = UnixStream::connect(socket).await.context("連不到維運代理")?;
        let mut line = serde_json::to_vec(req)?;
        line.push(b'\n');
        s.write_all(&line).await?;
        let mut out = String::new();
        BufReader::new(s.take(16 * 1024 * 1024)).read_line(&mut out).await?;
        Ok::<_, anyhow::Error>(serde_json::from_str::<Response>(out.trim())?)
    };
    match timeout(wait, fut).await.map_err(|_| anyhow!("維運代理逾時"))?? {
        Response::Error { message } => Err(anyhow!(message)),
        r => Ok(r),
    }
}
