//! 極簡 Docker Engine API 用戶端（HTTP/1.1 over Unix socket）。
//! 只用到四個端點：列容器、查容器、容器記憶體、重啟、日誌。

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::time::{timeout, Duration};

const API: &str = "/v1.47";
const MAX_RESPONSE: usize = 8 * 1024 * 1024;

#[derive(Clone)]
pub struct Docker {
    pub socket: String,
}

impl Docker {
    async fn call(&self, method: &str, path: &str, wait: Duration) -> Result<(u16, Vec<u8>)> {
        let fut = async {
            let mut s = UnixStream::connect(&self.socket).await.context("無法連到 Docker")?;
            let req = format!("{method} {API}{path} HTTP/1.1\r\nHost: docker\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
            s.write_all(req.as_bytes()).await?;
            let mut buf = Vec::new();
            (&mut s).take(MAX_RESPONSE as u64 + 1).read_to_end(&mut buf).await?;
            if buf.len() > MAX_RESPONSE {
                bail!("Docker 回應太大");
            }
            parse_http(&buf)
        };
        timeout(wait, fut).await.map_err(|_| anyhow!("Docker 逾時"))?
    }

    pub async fn json(&self, path: &str) -> Result<Value> {
        self.json_within(path, Duration::from_secs(15)).await
    }

    pub async fn json_within(&self, path: &str, wait: Duration) -> Result<Value> {
        let (st, body) = self.call("GET", path, wait).await?;
        if st != 200 {
            bail!("Docker 回應 {st}：{}", String::from_utf8_lossy(&body).chars().take(200).collect::<String>());
        }
        Ok(serde_json::from_slice(&body)?)
    }

    pub async fn restart(&self, id: &str) -> Result<()> {
        let (st, body) = self.call("POST", &format!("/containers/{id}/restart?t=20"), Duration::from_secs(60)).await?;
        if st != 204 {
            bail!("重啟失敗（{st}）：{}", String::from_utf8_lossy(&body).chars().take(200).collect::<String>());
        }
        Ok(())
    }

    pub async fn logs(&self, id: &str, lines: u32) -> Result<String> {
        let (st, body) = self
            .call("GET", &format!("/containers/{id}/logs?stdout=1&stderr=1&timestamps=0&tail={lines}"), Duration::from_secs(15))
            .await?;
        if st != 200 {
            bail!("讀取日誌失敗（{st}）");
        }
        Ok(strip_ansi(&demux(&body)))
    }
}

fn parse_http(buf: &[u8]) -> Result<(u16, Vec<u8>)> {
    let end = buf.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(|| anyhow!("HTTP 回應格式錯誤"))?;
    let head = std::str::from_utf8(&buf[..end])?;
    let mut lines = head.split("\r\n");
    let status: u16 = lines
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|c| c.parse().ok())
        .ok_or_else(|| anyhow!("HTTP 狀態列錯誤"))?;
    let chunked = lines.any(|l| {
        let l = l.to_ascii_lowercase();
        l.starts_with("transfer-encoding:") && l.contains("chunked")
    });
    let body = &buf[end + 4..];
    Ok((status, if chunked { dechunk(body)? } else { body.to_vec() }))
}

fn dechunk(mut b: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let nl = b.windows(2).position(|w| w == b"\r\n").ok_or_else(|| anyhow!("chunk 格式錯誤"))?;
        let size_str = std::str::from_utf8(&b[..nl])?.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_str, 16)?;
        b = &b[nl + 2..];
        if size == 0 {
            return Ok(out);
        }
        if b.len() < size {
            bail!("chunk 被截斷");
        }
        out.extend_from_slice(&b[..size]);
        b = b.get(size + 2..).unwrap_or(&[]);
    }
}

/// 沒有 TTY 的容器日誌是多工格式：每段前面 8 位元組（串流種類、3 個 0、長度）。
fn demux(mut b: &[u8]) -> String {
    let mut out = Vec::new();
    while b.len() >= 8 && b[0] <= 2 && b[1..4] == [0, 0, 0] {
        let n = u32::from_be_bytes([b[4], b[5], b[6], b[7]]) as usize;
        let end = (8 + n).min(b.len());
        out.extend_from_slice(&b[8..end]);
        b = &b[end..];
    }
    out.extend_from_slice(b);
    String::from_utf8_lossy(&out).into_owned()
}

/// 去掉終端機顏色碼（ESC [ ... 字母）
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' && it.peek() == Some(&'[') {
            it.next();
            for d in it.by_ref() {
                if d.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_chunked() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let (st, body) = parse_http(raw).unwrap();
        assert_eq!(st, 200);
        assert_eq!(body, b"hello world");
    }

    #[test]
    fn logs_demux_and_ansi() {
        let line = b"\x1b[32mINFO\x1b[0m x\n";
        let mut raw = vec![1, 0, 0, 0, 0, 0, 0, line.len() as u8];
        raw.extend_from_slice(line);
        raw.extend_from_slice(&[2, 0, 0, 0, 0, 0, 0, 4]);
        raw.extend_from_slice(b"err\n");
        assert_eq!(strip_ansi(&demux(&raw)), "INFO x\nerr\n");
    }
}
