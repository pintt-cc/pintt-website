//! S3 相容物件儲存（Cloudflare R2；測試時用 MinIO）。
//!
//! 只用到五個操作：PUT、GET、DELETE、COPY（回收區）、LIST（清回收區）。
//! 簽章用 AWS Signature V4，自己實作（不引入整套 AWS SDK）。
//! 這些呼叫是阻塞的：在 async 環境請透過 `store::run` 放到 blocking 執行緒。

use crate::store::BlobStore;
use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::time::Duration;

const TRASH: &str = "trash/";
const MAX_OBJECT: u64 = 64 * 1024 * 1024;

pub struct S3Store {
    name: &'static str,
    /// 例如 https://<account>.r2.cloudflarestorage.com
    endpoint: String,
    host: String,
    bucket: String,
    region: String,
    access_key: String,
    secret_key: String,
    agent: ureq::Agent,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct S3Config {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub access_key: String,
    pub secret_key: String,
}

impl S3Config {
    /// Cloudflare R2：帳號 ID 是 32 位十六進位；bucket 名稱 3–63 字元
    pub fn r2(account_id: &str, bucket: &str, access_key: &str, secret_key: &str) -> Result<S3Config> {
        if account_id.len() != 32 || !account_id.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("R2 帳號 ID 格式錯誤（應為 32 位十六進位）");
        }
        if !(3..=63).contains(&bucket.len())
            || !bucket.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            bail!("R2 bucket 名稱格式錯誤");
        }
        Ok(S3Config {
            endpoint: format!("https://{}.r2.cloudflarestorage.com", account_id.to_ascii_lowercase()),
            bucket: bucket.into(),
            region: "auto".into(),
            access_key: access_key.into(),
            secret_key: secret_key.into(),
        })
    }
}

type HmacSha256 = Hmac<Sha256>;

fn hmac(key: &[u8], data: &str) -> Vec<u8> {
    let mut m = HmacSha256::new_from_slice(key).expect("HMAC 接受任意長度的金鑰");
    m.update(data.as_bytes());
    m.finalize().into_bytes().to_vec()
}

fn sha_hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

/// S3 的 URI 編碼：保留 A-Z a-z 0-9 - _ . ~，其餘 %XX；路徑裡的 / 視需要保留
fn uri_encode(s: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) || (keep_slash && b == b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

impl S3Store {
    pub fn new(name: &'static str, cfg: &S3Config) -> Result<S3Store> {
        let url = url::Url::parse(&cfg.endpoint).context("endpoint 格式錯誤")?;
        let host = match url.port() {
            Some(p) => format!("{}:{p}", url.host_str().unwrap_or_default()),
            None => url.host_str().unwrap_or_default().to_string(),
        };
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(120)))
            .max_redirects(0)
            .build()
            .into();
        Ok(S3Store {
            name,
            endpoint: cfg.endpoint.trim_end_matches('/').to_string(),
            host,
            bucket: cfg.bucket.clone(),
            region: cfg.region.clone(),
            access_key: cfg.access_key.clone(),
            secret_key: cfg.secret_key.clone(),
            agent,
        })
    }

    fn check_key(key: &str) -> Result<()> {
        if key.is_empty() || key.starts_with('/') || key.split('/').any(|p| p.is_empty() || p == "." || p == "..") {
            bail!("不合法的儲存鍵");
        }
        Ok(())
    }

    /// 簽章後送出。query 是已排序、已編碼的 key=value 清單。
    fn send(
        &self,
        method: &str,
        key: &str,
        query: &[(String, String)],
        body: &[u8],
        extra: &[(&str, String)],
    ) -> Result<(u16, Vec<u8>)> {
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date = now.format("%Y%m%d").to_string();
        let path = format!("/{}/{}", uri_encode(&self.bucket, false), uri_encode(key, true));
        let path = if key.is_empty() { format!("/{}", uri_encode(&self.bucket, false)) } else { path };
        let mut q: Vec<(String, String)> = query.iter().map(|(k, v)| (uri_encode(k, false), uri_encode(v, false))).collect();
        q.sort();
        let canonical_query = q.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&");
        let payload_hash = sha_hex(body);

        let mut headers: Vec<(String, String)> = vec![
            ("host".into(), self.host.clone()),
            ("x-amz-content-sha256".into(), payload_hash.clone()),
            ("x-amz-date".into(), amz_date.clone()),
        ];
        for (k, v) in extra {
            headers.push((k.to_ascii_lowercase(), v.trim().to_string()));
        }
        headers.sort();
        let canonical_headers: String = headers.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
        let signed_headers = headers.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(";");
        let canonical_request =
            format!("{method}\n{path}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}");
        let scope = format!("{date}/{}/s3/aws4_request", self.region);
        let to_sign = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}", sha_hex(canonical_request.as_bytes()));
        let k_date = hmac(format!("AWS4{}", self.secret_key).as_bytes(), &date);
        let k_region = hmac(&k_date, &self.region);
        let k_service = hmac(&k_region, "s3");
        let k_signing = hmac(&k_service, "aws4_request");
        let signature = hex::encode(hmac(&k_signing, &to_sign));
        let auth = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
            self.access_key
        );

        let url = if canonical_query.is_empty() {
            format!("{}{path}", self.endpoint)
        } else {
            format!("{}{path}?{canonical_query}", self.endpoint)
        };
        let mut req = ureq::http::Request::builder().method(method).uri(&url).header("authorization", auth);
        for (k, v) in &headers {
            if k != "host" {
                req = req.header(k.as_str(), v.as_str());
            }
        }
        let req = req.body(body.to_vec()).map_err(|e| anyhow!("建立請求失敗：{e}"))?;
        let mut res = self.agent.run(req).map_err(|e| anyhow!("連線失敗：{e}"))?;
        let status = res.status().as_u16();
        let mut buf = Vec::new();
        res.body_mut().as_reader().take(MAX_OBJECT + 1).read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX_OBJECT {
            bail!("物件太大");
        }
        Ok((status, buf))
    }

    fn ok(&self, op: &str, key: &str, r: (u16, Vec<u8>)) -> Result<Vec<u8>> {
        match r.0 {
            200..=299 => Ok(r.1),
            s => {
                let msg: String = String::from_utf8_lossy(&r.1).chars().take(300).collect();
                bail!("{op} {key} 失敗（{s}）：{msg}")
            }
        }
    }

    /// 列出某個前綴下的鍵（ListObjectsV2，自動翻頁）
    pub fn list(&self, prefix: &str, max_total: usize) -> Result<Vec<String>> {
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut q = vec![("list-type".to_string(), "2".to_string()), ("prefix".to_string(), prefix.to_string())];
            if let Some(t) = &token {
                q.push(("continuation-token".to_string(), t.clone()));
            }
            let body = self.ok("LIST", prefix, self.send("GET", "", &q, b"", &[])?)?;
            let xml = String::from_utf8_lossy(&body);
            for part in xml.split("<Key>").skip(1) {
                if let Some(end) = part.find("</Key>") {
                    out.push(xml_unescape(&part[..end]));
                }
            }
            if out.len() >= max_total || !xml.contains("<IsTruncated>true</IsTruncated>") {
                return Ok(out);
            }
            token = xml
                .split("<NextContinuationToken>")
                .nth(1)
                .and_then(|s| s.split("</NextContinuationToken>").next())
                .map(xml_unescape);
            if token.is_none() {
                return Ok(out);
            }
        }
    }

    /// 物件大小（不存在回傳 None）
    pub fn size(&self, key: &str) -> Result<Option<u64>> {
        Self::check_key(key)?;
        // 用 GET 帶 Range 只取 1 位元組，從 Content-Range 讀總長度會需要標頭；直接 GET 完整物件最單純
        let (st, body) = self.send("GET", key, &[], b"", &[])?;
        match st {
            200 => Ok(Some(body.len() as u64)),
            404 => Ok(None),
            s => bail!("讀取 {key} 失敗（{s}）"),
        }
    }
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

impl BlobStore for S3Store {
    fn name(&self) -> &'static str {
        self.name
    }

    fn put(&self, key: &str, bytes: &[u8]) -> Result<()> {
        Self::check_key(key)?;
        // 內容雜湊當鍵：同一個鍵內容必定相同，重複寫入無妨
        let r = self.send("PUT", key, &[], bytes, &[("content-type", mime_for(key).into())])?;
        self.ok("PUT", key, r).map(|_| ())
    }

    fn get(&self, key: &str) -> Result<Vec<u8>> {
        Self::check_key(key)?;
        let r = self.send("GET", key, &[], b"", &[])?;
        if r.0 == 404 {
            // 確定不存在（和逾時、5xx 等暫時失敗分開；呼叫端用 io::ErrorKind::NotFound 判斷）
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, format!("GET {key} 失敗（404）")).into());
        }
        self.ok("GET", key, r)
    }

    fn delete(&self, key: &str) -> Result<()> {
        Self::check_key(key)?;
        let r = self.send("DELETE", key, &[], b"", &[])?;
        // 不存在也算成功
        if r.0 == 404 {
            return Ok(());
        }
        self.ok("DELETE", key, r).map(|_| ())
    }

    fn trash(&self, key: &str) -> Result<()> {
        Self::check_key(key)?;
        let day = Utc::now().format("%Y%m%d").to_string();
        let dst = format!("{TRASH}{day}/{key}");
        let src = format!("/{}/{}", self.bucket, uri_encode(key, true));
        let r = self.send("PUT", &dst, &[], b"", &[("x-amz-copy-source", src)])?;
        if r.0 == 404 {
            return Ok(());
        }
        self.ok("COPY", key, r)?;
        self.delete(key)
    }

    fn purge_trash(&self, days: u32) -> Result<u64> {
        let cutoff = (Utc::now() - chrono::Duration::days(i64::from(days))).format("%Y%m%d").to_string();
        let mut n = 0;
        for k in self.list(TRASH, 100_000)? {
            let day = k.trim_start_matches(TRASH).split('/').next().unwrap_or("");
            if day.len() == 8 && day.bytes().all(|b| b.is_ascii_digit()) && day < cutoff.as_str() {
                self.delete(&k)?;
                n += 1;
            }
        }
        Ok(n)
    }

    fn free_bytes(&self) -> Result<Option<u64>> {
        Ok(None)
    }
}

fn mime_for(key: &str) -> &'static str {
    match key.rsplit('.').next() {
        Some("webp") => "image/webp",
        Some("jpg") => "image/jpeg",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sigv4_known_vector() {
        // AWS 文件的 GET Object 範例（examplebucket／test.txt），驗證簽章演算法
        let k_date = hmac(b"AWS4wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", "20130524");
        let k_region = hmac(&k_date, "us-east-1");
        let k_service = hmac(&k_region, "s3");
        let k_signing = hmac(&k_service, "aws4_request");
        let canonical = "GET\n/test.txt\n\nhost:examplebucket.s3.amazonaws.com\nrange:bytes=0-9\nx-amz-content-sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\nx-amz-date:20130524T000000Z\n\nhost;range;x-amz-content-sha256;x-amz-date\ne3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n20130524T000000Z\n20130524/us-east-1/s3/aws4_request\n{}",
            sha_hex(canonical.as_bytes())
        );
        assert_eq!(
            hex::encode(hmac(&k_signing, &to_sign)),
            "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    #[test]
    fn r2_config_validation() {
        assert!(S3Config::r2("0123456789abcdef0123456789abcdef", "pintt-images", "a", "b").is_ok());
        assert!(S3Config::r2("evil.example.com/x", "pintt-images", "a", "b").is_err());
        assert!(S3Config::r2("0123456789abcdef0123456789abcdef", "Bad_Bucket", "a", "b").is_err());
        assert_eq!(uri_encode("ab/cd/x y.webp", true), "ab/cd/x%20y.webp");
        assert!(S3Store::check_key("../x").is_err());
    }

    /// 需要 S3 相容服務（scripts/test-s3.sh 會啟動 MinIO 並設定環境變數）
    #[test]
    #[ignore]
    fn s3_roundtrip() {
        let env = |k: &str| std::env::var(k).unwrap();
        let cfg = S3Config {
            endpoint: env("S3_TEST_ENDPOINT"),
            bucket: env("S3_TEST_BUCKET"),
            region: "us-east-1".into(),
            access_key: env("S3_TEST_KEY"),
            secret_key: env("S3_TEST_SECRET"),
        };
        let s = S3Store::new("s3test", &cfg).unwrap();
        // 建立 bucket（服務剛啟動時重試）
        let mut ok = false;
        for _ in 0..30 {
            if let Ok((st, _)) = s.send("PUT", "", &[], b"", &[]) {
                if st == 200 || st == 409 {
                    ok = true;
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        assert!(ok, "無法建立測試 bucket");
        let key = "ab/cd/test-object.webp";
        s.put(key, b"hello pintt").unwrap();
        assert_eq!(s.get(key).unwrap(), b"hello pintt");
        assert_eq!(s.size(key).unwrap(), Some(11));
        s.trash(key).unwrap();
        assert!(s.get(key).is_err());
        assert_eq!(s.list(TRASH, 100).unwrap().len(), 1);
        assert_eq!(s.purge_trash(1).unwrap(), 0); // 今天的不清
        s.delete(key).unwrap(); // 不存在也成功
        assert_eq!(s.size(key).unwrap(), None);
    }
}
