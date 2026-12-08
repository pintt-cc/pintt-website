//! 異地備份用的最小 WebDAV 用戶端：PUT／GET／DELETE／MKCOL，Basic 驗證，只走 https。
//! 測試過 Koofr（https://app.koofr.net/dav/Koofr，密碼要用「應用程式密碼」）；
//! Nextcloud 等標準 WebDAV 也適用。所有路徑都在設定的資料夾底下。

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use std::collections::HashSet;
use std::io::Read;
use std::sync::Mutex;
use std::time::Duration;

const MAX_GET: u64 = 64 * 1024 * 1024;

pub struct WebDav {
    root: url::Url,
    folder: Vec<String>,
    auth: String,
    agent: ureq::Agent,
    /// 已確認存在的資料夾（省掉重複的 MKCOL）
    made: Mutex<HashSet<String>>,
}

fn segments(p: &str) -> Result<Vec<String>> {
    let segs: Vec<String> = p.trim_matches('/').split('/').map(str::to_string).collect();
    if segs.iter().any(|s| s.is_empty() || s == "." || s == ".." || s.contains('\\')) {
        bail!("路徑格式錯誤：{p}");
    }
    Ok(segs)
}

impl WebDav {
    pub fn new(url: &str, folder: &str, user: &str, pass: &str) -> Result<Self> {
        let root = url::Url::parse(url.trim()).context("WebDAV 網址格式錯誤")?;
        if root.scheme() != "https" {
            bail!("WebDAV 網址必須是 https://");
        }
        if root.cannot_be_a_base() || root.query().is_some() || !root.username().is_empty() {
            bail!("WebDAV 網址格式錯誤（不要把帳號密碼寫在網址裡）");
        }
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .allow_non_standard_methods(true)
            // 大檔上傳最多 5 分鐘；但連線與等回應各自有較短的上限，伺服器卡住時不用等滿 5 分鐘
            .timeout_global(Some(Duration::from_secs(300)))
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(90)))
            .user_agent("pintt-backup/0.1 (+https://pintt.cc)")
            .max_redirects(0)
            .build()
            .into();
        let token = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
        Ok(WebDav {
            root,
            folder: segments(folder).context("資料夾名稱格式錯誤")?,
            auth: format!("Basic {token}"),
            agent,
            made: Mutex::new(HashSet::new()),
        })
    }

    fn url(&self, segs: &[String]) -> url::Url {
        let mut u = self.root.clone();
        u.path_segments_mut().expect("已檢查可當 base").pop_if_empty().extend(segs);
        u
    }

    fn full(&self, rel: &str) -> Result<Vec<String>> {
        let mut v = self.folder.clone();
        if !rel.is_empty() {
            v.extend(segments(rel)?);
        }
        Ok(v)
    }

    fn send(&self, method: &str, segs: &[String], body: Vec<u8>) -> Result<(u16, Vec<u8>)> {
        self.send_with(method, segs, body, None)
    }

    fn send_with(&self, method: &str, segs: &[String], body: Vec<u8>, range: Option<(u64, u64)>) -> Result<(u16, Vec<u8>)> {
        let extra: Vec<(&str, String)> = range.map(|(start, len)| ("range", format!("bytes={}-{}", start, start + len - 1))).into_iter().collect();
        self.send_headers(method, segs, body, &extra)
    }

    fn send_headers(&self, method: &str, segs: &[String], body: Vec<u8>, extra: &[(&str, String)]) -> Result<(u16, Vec<u8>)> {
        let mut b = ureq::http::Request::builder()
            .method(method)
            .uri(self.url(segs).as_str())
            .header("authorization", &self.auth);
        for (k, v) in extra {
            b = b.header(*k, v);
        }
        let req = b.body(body).map_err(|e| anyhow!("建立請求失敗：{e}"))?;
        let mut res = self.agent.run(req).map_err(|e| anyhow!("連線失敗：{e}"))?;
        let status = res.status().as_u16();
        let mut buf = Vec::new();
        res.body_mut().as_reader().take(MAX_GET + 1).read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX_GET {
            bail!("檔案太大");
        }
        Ok((status, buf))
    }

    fn fail(op: &str, segs: &[String], status: u16) -> anyhow::Error {
        let hint = match status {
            401 => "（帳號或密碼錯誤；Koofr 要用「應用程式密碼」，不是登入密碼）",
            403 => "（沒有權限）",
            507 => "（空間已滿）",
            _ => "",
        };
        anyhow!("{op} {} 失敗：HTTP {status}{hint}", segs.join("/"))
    }

    /// 建立 segs 的每一層資料夾（已存在的略過）
    fn mkdirs(&self, segs: &[String]) -> Result<()> {
        for i in 1..=segs.len() {
            let p = segs[..i].join("/");
            if self.made.lock().unwrap().contains(&p) {
                continue;
            }
            let (s, _) = self.send("MKCOL", &segs[..i], Vec::new())?;
            // 201 建立；405 已存在
            if !(s == 201 || s == 405 || (200..300).contains(&s)) {
                return Err(Self::fail("建立資料夾", &segs[..i], s));
            }
            self.made.lock().unwrap().insert(p);
        }
        Ok(())
    }

    pub fn put(&self, rel: &str, data: Vec<u8>) -> Result<()> {
        let segs = self.full(rel)?;
        self.mkdirs(&segs[..segs.len() - 1])?;
        match self.send("PUT", &segs, data)?.0 {
            200..=299 => Ok(()),
            s => Err(Self::fail("上傳", &segs, s)),
        }
    }

    pub fn get(&self, rel: &str) -> Result<Vec<u8>> {
        let segs = self.full(rel)?;
        match self.send("GET", &segs, Vec::new())? {
            (200, b) => Ok(b),
            (s, _) => Err(Self::fail("下載", &segs, s)),
        }
    }

    /// 讀檔案的一段（HTTP Range）。伺服器不支援 Range、回整個檔案時，從裡面切出需要的部分。
    pub fn get_range(&self, rel: &str, offset: u64, len: u64) -> Result<Vec<u8>> {
        anyhow::ensure!(len > 0 && len <= MAX_GET, "讀取長度不合理");
        let segs = self.full(rel)?;
        match self.send_with("GET", &segs, Vec::new(), Some((offset, len)))? {
            (206, b) if b.len() as u64 == len => Ok(b),
            (200, b) => {
                let (a, z) = (offset as usize, (offset + len) as usize);
                anyhow::ensure!(z <= b.len(), "檔案比預期短");
                Ok(b[a..z].to_vec())
            }
            (206, b) => bail!("回傳的長度不對（{}，預期 {len}）", b.len()),
            (s, _) => Err(Self::fail("下載", &segs, s)),
        }
    }

    /// 搬移（改名）檔案，目的地的上層資料夾會先建立；不覆蓋已存在的檔案。
    /// 來源不存在但目的地已經有了（上次搬完還沒記錄就中斷）也算成功。
    pub fn move_to(&self, from: &str, to: &str) -> Result<()> {
        let (src, dst) = (self.full(from)?, self.full(to)?);
        self.mkdirs(&dst[..dst.len() - 1])?;
        let dest = self.url(&dst).to_string();
        match self.send_headers("MOVE", &src, Vec::new(), &[("destination", dest), ("overwrite", "F".into())])?.0 {
            200..=299 => Ok(()),
            404 if matches!(self.send("HEAD", &dst, Vec::new())?.0, 200..=299) => Ok(()),
            s => Err(Self::fail("搬移", &src, s)),
        }
    }

    /// 刪除檔案或整個資料夾；本來就不存在也算成功
    pub fn delete(&self, rel: &str) -> Result<()> {
        let segs = self.full(rel)?;
        match self.send("DELETE", &segs, Vec::new())?.0 {
            200..=299 | 404 => {
                let p = segs.join("/");
                self.made.lock().unwrap().retain(|d| d != &p && !d.starts_with(&format!("{p}/")));
                Ok(())
            }
            s => Err(Self::fail("刪除", &segs, s)),
        }
    }

    /// 連線測試：寫一個小檔、讀回比對、刪掉
    pub fn test(&self) -> Result<()> {
        let body = format!("pintt offsite test {}", chrono::Utc::now().to_rfc3339()).into_bytes();
        self.put(".pintt-test", body.clone())?;
        let got = self.get(".pintt-test")?;
        self.delete(".pintt-test")?;
        if got != body {
            bail!("讀回的內容與寫入的不同");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_urls_under_folder() {
        let d = WebDav::new("https://app.koofr.net/dav/Koofr", "pintt backup/a", "u", "p").unwrap();
        let segs = d.full("db/pintt-20261206-040000/part-00000.enc").unwrap();
        assert_eq!(
            d.url(&segs).as_str(),
            "https://app.koofr.net/dav/Koofr/pintt%20backup/a/db/pintt-20261206-040000/part-00000.enc"
        );
        let d2 = WebDav::new("https://example.com/remote.php/dav/files/x/", "f", "u", "p").unwrap();
        assert_eq!(d2.url(&d2.full("").unwrap()).as_str(), "https://example.com/remote.php/dav/files/x/f");
    }

    #[test]
    fn rejects_bad_input() {
        assert!(WebDav::new("http://app.koofr.net/dav/Koofr", "f", "u", "p").is_err());
        assert!(WebDav::new("https://u:p@app.koofr.net/dav", "f", "u", "p").is_err());
        assert!(WebDav::new("https://app.koofr.net/dav/Koofr", "../x", "u", "p").is_err());
        assert!(WebDav::new("https://app.koofr.net/dav/Koofr", "", "u", "p").is_err());
        let d = WebDav::new("https://app.koofr.net/dav/Koofr", "f", "u", "p").unwrap();
        assert!(d.full("a/../b").is_err());
    }
}
