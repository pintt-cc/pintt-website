//! 客服信箱：IMAP 收信（加密存進 mail.messages，有新信發 ntfy 通知），SMTP 寄出後台排入的回覆（mail.outbox）。
//!
//! 只用到 IMAP／SMTP 很小的一部分，所以直接實作在 TLS 連線上（IMAP 993、SMTP 465，都是 SSL）：
//! - IMAP：LOGIN、LIST、SELECT（收件匣＋垃圾信匣）、UID SEARCH、UID FETCH (BODY.PEEK[])（PEEK：不會把信標成已讀）
//! - SMTP：EHLO、AUTH PLAIN、MAIL FROM、RCPT TO、DATA
//! 信件解析（MIME、各種編碼、HTML 轉純文字）用 mail-parser。

use anyhow::{bail, Context, Result};
use base64::Engine;
use mail_parser::MimeHeaders;
use chrono::{DateTime, Utc};
use pintt_common::crypto::Cipher;
use pintt_common::notify::{enqueue, secret_aad};
use pintt_common::settings::Settings;
use serde_json::{json, Value};
use sqlx::{PgPool, Row};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;
use tracing::{info, warn};

pub const PASSWORD_KEY: &str = "mail.password";
/// 信件內容加密時綁定的 AAD（後台解密用同一個）
pub const MESSAGE_AAD: &[u8] = b"pintt-mail:message";
pub const OUTBOX_AAD: &[u8] = b"pintt-mail:outbox";

const TIMEOUT: Duration = Duration::from_secs(60);
/// 一次最多收幾封（太多就下一輪再收）
const FETCH_BATCH: usize = 50;
/// 單封信最大位元組（超過只記標題、不存內文）
const MAX_MESSAGE: usize = 25 * 1024 * 1024;
const MAX_TEXT_CHARS: usize = 200_000;

type Tls = BufReader<TlsStream<TcpStream>>;

fn valid_host(h: &str) -> bool {
    !h.is_empty() && h.len() <= 100 && h.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-') && h.contains('.')
}

/// 簡單檢查 Email 地址（不允許換行等，避免標頭注入）
pub fn valid_address(a: &str) -> bool {
    let Some((local, domain)) = a.rsplit_once('@') else { return false };
    !local.is_empty()
        && a.len() <= 254
        && valid_host(domain)
        && local.bytes().all(|c| c.is_ascii_graphic() && !matches!(c, b'<' | b'>' | b'(' | b')' | b',' | b';' | b':' | b'"' | b'\\' | b'[' | b']'))
}

async fn connect(host: &str, port: u16) -> Result<Tls> {
    if !valid_host(host) {
        bail!("伺服器名稱不合法：{host}");
    }
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    // 明確指定加密實作（相依套件可能同時帶進 ring 與 aws-lc，不指定時 rustls 會無法決定）
    let cfg = ClientConfig::builder_with_provider(Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let tcp = tokio::time::timeout(TIMEOUT, TcpStream::connect((host, port))).await.context("連線逾時")??;
    let name = ServerName::try_from(host.to_string())?;
    let tls = tokio::time::timeout(TIMEOUT, TlsConnector::from(Arc::new(cfg)).connect(name, tcp)).await.context("TLS 逾時")??;
    Ok(BufReader::new(tls))
}

async fn read_line(s: &mut Tls) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    let n = tokio::time::timeout(TIMEOUT, s.read_until(b'\n', &mut buf)).await.context("讀取逾時")??;
    if n == 0 {
        bail!("連線被關閉");
    }
    if buf.len() > 1_000_000 {
        bail!("回應太長");
    }
    Ok(buf)
}

async fn write_all(s: &mut Tls, b: &[u8]) -> Result<()> {
    tokio::time::timeout(TIMEOUT, async {
        s.get_mut().write_all(b).await?;
        s.get_mut().flush().await
    })
    .await
    .context("寫入逾時")??;
    Ok(())
}

// ---------- IMAP ----------

struct Imap {
    s: Tls,
    n: u32,
}

/// 一個 IMAP 指令的回應：未標記的行（含 literal 內容）
struct Reply {
    lines: Vec<Vec<u8>>,
    literals: Vec<Vec<u8>>,
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

impl Imap {
    async fn open(host: &str) -> Result<Imap> {
        let mut s = connect(host, 993).await?;
        let greet = read_line(&mut s).await?;
        if !greet.starts_with(b"* OK") {
            bail!("IMAP 伺服器回應異常");
        }
        Ok(Imap { s, n: 0 })
    }

    async fn cmd(&mut self, c: &str) -> Result<Reply> {
        self.n += 1;
        let tag = format!("a{}", self.n);
        write_all(&mut self.s, format!("{tag} {c}\r\n").as_bytes()).await?;
        let mut r = Reply { lines: Vec::new(), literals: Vec::new() };
        loop {
            let line = read_line(&mut self.s).await?;
            if line.starts_with(tag.as_bytes()) && line.get(tag.len()) == Some(&b' ') {
                let rest = String::from_utf8_lossy(&line[tag.len() + 1..]).trim().to_string();
                if rest.starts_with("OK") {
                    return Ok(r);
                }
                // 不回傳伺服器訊息全文（可能含帳號），只留開頭
                bail!("IMAP 指令失敗：{}", rest.chars().take(80).collect::<String>());
            }
            // 行尾 {n}：接著是 n 位元組的 literal
            if let Some(n) = literal_len(&line) {
                let mut lit = vec![0u8; n.min(MAX_MESSAGE + 1)];
                if n > MAX_MESSAGE {
                    // 太大：讀掉丟棄
                    let mut left = n;
                    let mut chunk = vec![0u8; 64 * 1024];
                    while left > 0 {
                        let k = left.min(chunk.len());
                        tokio::time::timeout(TIMEOUT, self.s.read_exact(&mut chunk[..k])).await.context("讀取逾時")??;
                        left -= k;
                    }
                    lit.clear();
                } else {
                    tokio::time::timeout(TIMEOUT, self.s.read_exact(&mut lit)).await.context("讀取逾時")??;
                }
                r.literals.push(lit);
            }
            r.lines.push(line);
        }
    }
}

fn literal_len(line: &[u8]) -> Option<usize> {
    let l = line.strip_suffix(b"\r\n").or_else(|| line.strip_suffix(b"\n"))?;
    let l = l.strip_suffix(b"}")?;
    let open = l.iter().rposition(|&c| c == b'{')?;
    std::str::from_utf8(&l[open + 1..]).ok()?.parse().ok()
}

fn uidvalidity(r: &Reply) -> Option<i64> {
    r.lines.iter().find_map(|l| {
        let s = String::from_utf8_lossy(l);
        let i = s.find("[UIDVALIDITY ")?;
        s[i + 13..].split(']').next()?.trim().parse().ok()
    })
}

fn search_uids(r: &Reply) -> Vec<i64> {
    r.lines
        .iter()
        .filter_map(|l| String::from_utf8_lossy(l).strip_prefix("* SEARCH").map(str::to_string))
        .flat_map(|s| s.split_whitespace().filter_map(|x| x.parse().ok()).collect::<Vec<i64>>())
        .collect()
}

fn internal_date(r: &Reply) -> Option<DateTime<Utc>> {
    r.lines.iter().find_map(|l| {
        let s = String::from_utf8_lossy(l);
        let i = s.find("INTERNALDATE \"")?;
        let d = s[i + 14..].split('"').next()?.trim();
        DateTime::parse_from_str(d, "%d-%b-%Y %H:%M:%S %z").ok().map(|d| d.with_timezone(&Utc))
    })
}

fn imap_date(d: DateTime<Utc>) -> String {
    d.format("%d-%b-%Y").to_string()
}

// ---------- 解析信件 ----------

fn addr_list(a: Option<&mail_parser::Address>) -> Vec<Value> {
    let Some(a) = a else { return Vec::new() };
    a.iter()
        .map(|x| json!({ "name": x.name.as_deref(), "address": x.address.as_deref() }))
        .collect()
}

pub fn parse_message(raw: &[u8]) -> Value {
    if raw.is_empty() {
        return json!({ "subject": "（信件太大，未保存內容）", "text": "", "from": [], "to": [] });
    }
    let Some(m) = mail_parser::MessageParser::default().parse(raw) else {
        return json!({ "subject": "（無法解析的信件）", "text": String::from_utf8_lossy(&raw[..raw.len().min(20_000)]) });
    };
    let text: String = m.body_text(0).map(|t| t.into_owned()).unwrap_or_default().chars().take(MAX_TEXT_CHARS).collect();
    let attachments: Vec<String> = m
        .attachments()
        .map(|a| a.attachment_name().unwrap_or("（未命名附件）").to_string())
        .take(50)
        .collect();
    let refs: Vec<String> = m.references().as_text_list().map(|v| v.iter().map(|s| s.to_string()).collect()).unwrap_or_default();
    json!({
        "from": addr_list(m.from()),
        "reply_to": addr_list(m.reply_to()),
        "to": addr_list(m.to()),
        "cc": addr_list(m.cc()),
        "subject": m.subject().unwrap_or(""),
        "date": m.date().map(|d| d.to_rfc3339()),
        "message_id": m.message_id(),
        "references": refs,
        "text": text,
        "attachments": attachments,
    })
}

// ---------- 收信 ----------

async fn password(pool: &PgPool, cipher: &Cipher) -> Result<Option<String>> {
    let enc: Option<Vec<u8>> = sqlx::query_scalar("SELECT value_enc FROM config.secrets WHERE key = $1")
        .bind(PASSWORD_KEY)
        .fetch_optional(pool)
        .await?;
    match enc {
        Some(e) => Ok(Some(String::from_utf8(cipher.open_aad(&e, &secret_aad(PASSWORD_KEY))?)?)),
        None => Ok(None),
    }
}

fn display_from(v: &Value) -> String {
    let f = v["from"].get(0);
    let name = f.and_then(|x| x["name"].as_str()).unwrap_or("");
    let addr = f.and_then(|x| x["address"].as_str()).unwrap_or("");
    match (name.is_empty(), addr.is_empty()) {
        (false, false) => format!("{name} <{addr}>"),
        (false, true) => name.to_string(),
        _ => addr.to_string(),
    }
}

/// 從 LIST 回應找出垃圾信匣（RFC 6154 的 \Junk 屬性；沒有就看常見名稱）
fn junk_folder(r: &Reply) -> Option<String> {
    let names: Vec<(bool, String)> = r
        .lines
        .iter()
        .filter_map(|l| {
            let s = String::from_utf8_lossy(l).trim_end().to_string();
            let rest = s.strip_prefix("* LIST ")?;
            let close = rest.find(')')?;
            let attrs = rest[..close].to_ascii_lowercase();
            // 剩下：分隔字元（"/" 或 NIL）＋ 資料夾名稱（可能有引號）
            let tail = rest[close + 1..].trim();
            let name = if let Some(t) = tail.strip_prefix('"') {
                // 跳過分隔字元
                let after = t.split_once('"')?.1.trim();
                after.to_string()
            } else {
                tail.split_once(' ')?.1.trim().to_string()
            };
            let name = name.strip_prefix('"').and_then(|n| n.strip_suffix('"')).map(str::to_string).unwrap_or(name);
            (!name.is_empty() && !name.contains(['\r', '\n'])).then_some((attrs.contains("\\junk"), name))
        })
        .collect();
    if let Some((_, n)) = names.iter().find(|(junk, _)| *junk) {
        return Some(n.clone());
    }
    ["Spam", "Junk", "Junk Email", "INBOX.Spam", "INBOX.Junk"]
        .iter()
        .find_map(|want| names.iter().find(|(_, n)| n.eq_ignore_ascii_case(want)).map(|(_, n)| n.clone()))
}

/// 用來辨識同一封信（在資料夾間移動時 UID 會變）：Message-ID 的 SHA-256；沒有就用整封信
fn message_hash(data: &Value, raw: &[u8]) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    match data["message_id"].as_str().filter(|m| !m.is_empty()) {
        Some(m) => Sha256::digest(format!("mid:{m}").as_bytes()).to_vec(),
        None => Sha256::digest(raw).to_vec(),
    }
}

/// 0026 之前收的信沒有 msg_hash：用存著的 Message-ID 補上（沒有 Message-ID 的就用加密內容的雜湊，只是佔位）
async fn backfill_hashes(pool: &PgPool, cipher: &Cipher) -> Result<()> {
    use sha2::{Digest, Sha256};
    let rows: Vec<(i64, Vec<u8>)> = sqlx::query_as("SELECT id, data_enc FROM mail.messages WHERE msg_hash IS NULL LIMIT 200")
        .fetch_all(pool)
        .await?;
    for (id, enc) in rows {
        let data: Value = cipher.open_aad(&enc, MESSAGE_AAD).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
        let hash = match data["message_id"].as_str().filter(|m| !m.is_empty()) {
            Some(_) => message_hash(&data, &[]),
            None => Sha256::digest(&enc).to_vec(),
        };
        // 萬一和別封重複（同一封信收了兩次），保留舊的雜湊為空，不報錯
        let _ = sqlx::query("UPDATE mail.messages SET msg_hash = $2 WHERE id = $1").bind(id).bind(hash).execute(pool).await;
    }
    Ok(())
}

/// 收新信（收件匣＋垃圾信匣）。回傳收到幾封。
async fn poll(pool: &PgPool, cipher: &Cipher, s: &Settings, pass: &str) -> Result<usize> {
    let user = s.text("mail.address").to_string();
    let mut imap = Imap::open(s.text("mail.imap_host")).await?;
    imap.cmd(&format!("LOGIN {} {}", quote(&user), quote(pass))).await.map_err(|_| anyhow::anyhow!("IMAP 登入失敗（帳號或應用程式密碼錯誤？）"))?;
    backfill_hashes(pool, cipher).await?;
    let mut got = poll_folder(pool, cipher, s, &mut imap, "INBOX", "INBOX").await?;
    match imap.cmd("LIST \"\" \"*\"").await.ok().as_ref().and_then(junk_folder) {
        Some(junk) => got += poll_folder(pool, cipher, s, &mut imap, &junk, "Junk").await?,
        None => warn!("客服信箱：找不到垃圾信匣，只收收件匣"),
    }
    let _ = imap.cmd("LOGOUT").await;
    Ok(got)
}

/// 收一個資料夾的新信。`kind` 是存進資料庫的分類（INBOX／Junk）。
async fn poll_folder(pool: &PgPool, cipher: &Cipher, s: &Settings, imap: &mut Imap, name: &str, kind: &str) -> Result<usize> {
    let sel = imap.cmd(&format!("SELECT {}", quote(name))).await?;
    let validity = uidvalidity(&sel).context("伺服器沒有回傳 UIDVALIDITY")?;
    let cursor: Option<(i64, i64, Option<i64>, Option<DateTime<Utc>>)> =
        sqlx::query_as("SELECT uidvalidity, last_uid, import_until, import_since FROM mail.cursors WHERE folder = $1")
            .bind(kind)
            .fetch_optional(pool)
            .await?;
    // 沒記錄過，或伺服器重編了 UID（UIDVALIDITY 變了）：當成第一次匯入（不逐封通知；重複的信靠 msg_hash 去掉）
    let cursor = cursor.filter(|(v, _, _, _)| *v == validity).map(|(_, last, until, since)| Cursor { last, until, since });
    let plan = plan_poll(cursor, s.int("mail.import_days"), Utc::now(), &mut ImapSearch(imap)).await?;
    if plan.save {
        sqlx::query(
            "INSERT INTO mail.cursors (folder, uidvalidity, last_uid, import_until, import_since) VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (folder) DO UPDATE SET uidvalidity = EXCLUDED.uidvalidity, last_uid = EXCLUDED.last_uid,
                                                import_until = EXCLUDED.import_until, import_since = EXCLUDED.import_since",
        )
        .bind(kind)
        .bind(validity)
        .bind(plan.cursor.last)
        .bind(plan.cursor.until)
        .bind(plan.cursor.since)
        .execute(pool)
        .await?;
    }
    // 第一次匯入時信箱裡最新一封的 UID：這個編號以內的是匯入的舊信（分好幾批、中途失敗重來都一樣），不通知
    let import_until = plan.cursor.until;
    let mut uids = plan.uids;
    uids.sort();
    uids.dedup();
    let mut got = 0;
    let mut imported = 0;
    for uid in uids.into_iter().take(FETCH_BATCH) {
        let r = imap.cmd(&format!("UID FETCH {uid} (UID INTERNALDATE BODY.PEEK[])")).await?;
        let raw = r.literals.into_iter().max_by_key(|l| l.len()).unwrap_or_default();
        let fr = Reply { lines: r.lines, literals: Vec::new() };
        let received = internal_date(&fr).unwrap_or_else(Utc::now);
        let data = parse_message(&raw);
        let hash = message_hash(&data, &raw);
        let enc = cipher.seal_aad(serde_json::to_vec(&data)?.as_slice(), MESSAGE_AAD)?;
        // 新信 → inserted = true；已收過、這次是從垃圾信匣移回收件匣 → 只改資料夾（false）；其他重複 → 沒有回傳列
        let inserted: Option<bool> = sqlx::query_scalar(
            "INSERT INTO mail.messages (uidvalidity, uid, received_at, data_enc, folder, msg_hash) VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (msg_hash) DO UPDATE SET folder = 'INBOX'
               WHERE mail.messages.folder <> 'INBOX' AND EXCLUDED.folder = 'INBOX'
             RETURNING (xmax = 0)",
        )
        .bind(validity)
        .bind(uid)
        .bind(received)
        .bind(enc)
        .bind(kind)
        .bind(&hash)
        .fetch_optional(pool)
        .await?;
        sqlx::query("UPDATE mail.cursors SET last_uid = greatest(last_uid, $2) WHERE folder = $1")
            .bind(kind)
            .bind(uid)
            .execute(pool)
            .await?;
        if inserted != Some(true) {
            continue;
        }
        got += 1;
        // 第一次匯入的舊信不逐封通知；通知失敗不影響收信
        let importing = import_until.is_some_and(|b| uid <= b);
        if importing {
            imported += 1;
        }
        if !importing && s.bool("notify.event.mail") {
            let subject = data["subject"].as_str().unwrap_or("");
            let body = format!("{}\n{}", display_from(&data), subject);
            let res = if kind == "Junk" {
                // 垃圾信可能很多：低優先度（手機不響），但不漏掉被誤判的正常來信
                enqueue(pool, "event", "event.mail_junk", "🗑️ 客服信箱：垃圾信匣有新信", &body, 2, &["wastebasket"]).await
            } else {
                enqueue(pool, "event", "event.mail", "📧 客服信箱有新信", &body, 3, &["email"]).await
            };
            if let Err(e) = res {
                warn!(error = %e, "客服信箱：通知失敗");
            }
        }
    }
    if imported > 0 {
        info!(got = imported, folder = kind, "客服信箱：已匯入舊信");
    }
    Ok(got)
}

/// 收信游標。`until`／`since` 只有第一次匯入舊信時才有：
/// UID 在 `until` 以內的是「匯入的舊信」（只收日期在 `since` 之後的、不通知）；`until` 之後的是新信（全收、通知）。
#[derive(Clone, Copy, Debug, PartialEq)]
struct Cursor {
    last: i64,
    until: Option<i64>,
    since: Option<DateTime<Utc>>,
}

/// 信箱的查詢（正式用 IMAP；測試用假信箱）
trait MailSearch {
    /// 全部信件的 UID
    async fn all(&mut self) -> Result<Vec<i64>>;
    /// UID 在 from..=to 之間、日期在 since 之後的
    async fn range_since(&mut self, from: i64, to: i64, since: DateTime<Utc>) -> Result<Vec<i64>>;
    /// UID 大於 after 的
    async fn after(&mut self, after: i64) -> Result<Vec<i64>>;
}

struct ImapSearch<'a>(&'a mut Imap);

impl MailSearch for ImapSearch<'_> {
    async fn all(&mut self) -> Result<Vec<i64>> {
        Ok(search_uids(&self.0.cmd("UID SEARCH ALL").await?))
    }
    async fn range_since(&mut self, from: i64, to: i64, since: DateTime<Utc>) -> Result<Vec<i64>> {
        let r = self.0.cmd(&format!("UID SEARCH UID {from}:{to} SINCE {}", imap_date(since))).await?;
        Ok(search_uids(&r).into_iter().filter(|u| (from..=to).contains(u)).collect())
    }
    async fn after(&mut self, after: i64) -> Result<Vec<i64>> {
        // 「N:*」在沒有更新的信時會回傳最後一封，所以要再篩一次
        let r = self.0.cmd(&format!("UID SEARCH UID {}:*", after + 1)).await?;
        Ok(search_uids(&r).into_iter().filter(|u| *u > after).collect())
    }
}

struct Plan {
    /// 這一輪要收的 UID（由小到大；呼叫端一次只收一批，每收一封就把游標往前移）
    uids: Vec<i64>,
    cursor: Cursor,
    /// 游標有變、要存起來
    save: bool,
}

/// 決定這一輪要收哪些信。
/// - 第一次（沒有游標）：以「全部信件」查到的最新 UID 為上界。import_days = 0 或上界以內沒有近期的信 → 游標直接放在上界，
///   之後只收新信。有近期的信 → 游標從 0 開始，上界以內只收日期符合的；上界與起始日期存起來，分幾批、中斷重來都用同一組。
///   查詢之間才進來的信（UID 大於上界）是新信，照常通知。
/// - 匯入還沒收完（游標 < 上界）：上界以內繼續照同一個日期收，加上上界之後的新信。上界以內收完了就把游標推到上界。
/// - 平常：收游標之後的。
async fn plan_poll(cursor: Option<Cursor>, import_days: i64, now: DateTime<Utc>, m: &mut impl MailSearch) -> Result<Plan> {
    let (mut cur, mut save) = match cursor {
        Some(c) => (c, false),
        None => {
            let newest = m.all().await?.into_iter().max().unwrap_or(0);
            let c = if import_days > 0 && newest > 0 {
                Cursor { last: 0, until: Some(newest), since: Some(now - chrono::Duration::days(import_days)) }
            } else {
                Cursor { last: newest, until: None, since: None }
            };
            (c, true)
        }
    };
    let mut uids = Vec::new();
    if let Some(until) = cur.until {
        // 起始日期不見了（0073 版建立、還沒收完就升級的游標只有上界，沒有記日期）：原本的日期無從得知，
        // 上界以內剩下的信全部收（寧可多收幾封舊信，也不能漏信）。這些仍算匯入的舊信，不通知。
        let since = cur.since.unwrap_or(DateTime::UNIX_EPOCH);
        if cur.last < until {
            let old = m.range_since(cur.last + 1, until, since).await?;
            if old.is_empty() {
                // 上界以內沒有要收的了：匯入結束
                cur.last = until;
                save = true;
            }
            uids.extend(old);
        }
    }
    uids.extend(m.after(cur.last.max(cur.until.unwrap_or(0))).await?);
    uids.sort();
    uids.dedup();
    Ok(Plan { uids, cursor: cur, save })
}

// ---------- 寄信 ----------

/// 標頭用的 RFC 2047 編碼（UTF-8, Base64）
fn encode_header(s: &str) -> String {
    let s: String = s.chars().filter(|c| !c.is_control()).collect();
    if s.is_ascii() {
        return s;
    }
    format!("=?UTF-8?B?{}?=", base64::engine::general_purpose::STANDARD.encode(s.as_bytes()))
}

fn clean_id(s: &str) -> Option<String> {
    let s = s.trim().trim_start_matches('<').trim_end_matches('>');
    (!s.is_empty() && s.len() <= 300 && s.bytes().all(|c| c.is_ascii_graphic() && c != b'<' && c != b'>')).then(|| format!("<{s}>"))
}

pub fn build_message(from_name: &str, from: &str, to: &str, subject: &str, text: &str, in_reply_to: Option<&str>, references: &[String]) -> Result<(String, Vec<u8>)> {
    if !valid_address(from) || !valid_address(to) {
        bail!("Email 地址不合法");
    }
    let domain = from.rsplit_once('@').map(|x| x.1).unwrap_or("localhost");
    let now = Utc::now();
    let mid = format!("<{:x}.{:x}@{domain}>", now.timestamp_nanos_opt().unwrap_or(0), std::process::id());
    let mut h = String::new();
    h.push_str(&format!("From: {} <{from}>\r\n", encode_header(from_name)));
    h.push_str(&format!("To: <{to}>\r\n"));
    h.push_str(&format!("Subject: {}\r\n", encode_header(subject)));
    h.push_str(&format!("Date: {}\r\n", now.to_rfc2822()));
    h.push_str(&format!("Message-ID: {mid}\r\n"));
    if let Some(r) = in_reply_to.and_then(clean_id) {
        h.push_str(&format!("In-Reply-To: {r}\r\n"));
        let mut refs: Vec<String> = references.iter().filter_map(|x| clean_id(x)).collect();
        if !refs.contains(&r) {
            refs.push(r);
        }
        let refs: Vec<String> = refs.into_iter().rev().take(20).collect::<Vec<_>>().into_iter().rev().collect();
        h.push_str(&format!("References: {}\r\n", refs.join(" ")));
    }
    h.push_str("MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n");
    let body = base64::engine::general_purpose::STANDARD.encode(text.replace("\r\n", "\n").replace('\n', "\r\n").as_bytes());
    let mut out = h.into_bytes();
    for chunk in body.as_bytes().chunks(76) {
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\r\n");
    }
    Ok((mid, out))
}

async fn smtp_expect(s: &mut Tls, code: &str) -> Result<()> {
    loop {
        let line = read_line(s).await?;
        let l = String::from_utf8_lossy(&line);
        if l.len() < 4 || !l.starts_with(code) {
            bail!("SMTP 回應異常：{}", l.trim().chars().take(80).collect::<String>());
        }
        if l.as_bytes()[3] == b' ' {
            return Ok(());
        }
    }
}

async fn smtp_send(host: &str, user: &str, pass: &str, from: &str, to: &str, msg: &[u8]) -> Result<()> {
    let mut s = connect(host, 465).await?;
    smtp_expect(&mut s, "220").await?;
    write_all(&mut s, b"EHLO pintt\r\n").await?;
    smtp_expect(&mut s, "250").await?;
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("\0{user}\0{pass}"));
    write_all(&mut s, format!("AUTH PLAIN {auth}\r\n").as_bytes()).await?;
    smtp_expect(&mut s, "235").await.map_err(|_| anyhow::anyhow!("SMTP 登入失敗（帳號或應用程式密碼錯誤？）"))?;
    write_all(&mut s, format!("MAIL FROM:<{from}>\r\n").as_bytes()).await?;
    smtp_expect(&mut s, "250").await?;
    write_all(&mut s, format!("RCPT TO:<{to}>\r\n").as_bytes()).await?;
    smtp_expect(&mut s, "25").await?;
    write_all(&mut s, b"DATA\r\n").await?;
    smtp_expect(&mut s, "354").await?;
    // 行首的「.」要多加一個（dot-stuffing）
    let mut data = Vec::with_capacity(msg.len() + 16);
    for line in msg.split_inclusive(|&c| c == b'\n') {
        if line.first() == Some(&b'.') {
            data.push(b'.');
        }
        data.extend_from_slice(line);
    }
    data.extend_from_slice(b".\r\n");
    write_all(&mut s, &data).await?;
    smtp_expect(&mut s, "250").await?;
    let _ = write_all(&mut s, b"QUIT\r\n").await;
    Ok(())
}

async fn send_outbox(pool: &PgPool, cipher: &Cipher, s: &Settings, pass: &str) -> Result<()> {
    let rows = sqlx::query(
        "SELECT id, reply_to, data_enc, attempts FROM mail.outbox WHERE sent_at IS NULL AND NOT gave_up AND next_attempt_at <= now() ORDER BY next_attempt_at, id LIMIT 10",
    )
    .fetch_all(pool)
    .await?;
    let from = s.text("mail.address").to_string();
    for r in rows {
        let id: i64 = r.get("id");
        let res: Result<()> = async {
            let d: Value = serde_json::from_slice(&cipher.open_aad(&r.get::<Vec<u8>, _>("data_enc"), OUTBOX_AAD)?)?;
            let to = d["to"].as_str().unwrap_or("");
            let refs: Vec<String> = d["references"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
            let (_, msg) = build_message(s.text("mail.from_name"), &from, to, d["subject"].as_str().unwrap_or(""), d["text"].as_str().unwrap_or(""), d["in_reply_to"].as_str(), &refs)?;
            smtp_send(s.text("mail.smtp_host"), &from, pass, &from, to, &msg).await
        }
        .await;
        match res {
            Ok(()) => {
                sqlx::query("UPDATE mail.outbox SET sent_at = now(), attempts = attempts + 1, last_error = NULL WHERE id = $1").bind(id).execute(pool).await?;
                if let Some(m) = r.get::<Option<i64>, _>("reply_to") {
                    sqlx::query("UPDATE mail.messages SET replied_at = now() WHERE id = $1").bind(m).execute(pool).await?;
                }
                info!(id, "客服信箱：回覆已寄出");
            }
            Err(e) => {
                let attempts: i32 = r.get::<i32, _>("attempts") + 1;
                let msg: String = format!("{e:#}").chars().take(300).collect();
                sqlx::query("UPDATE mail.outbox SET attempts = $2, last_error = $3, gave_up = $2 >= 5, next_attempt_at = now() + make_interval(mins => $4) WHERE id = $1")
                    .bind(id)
                    .bind(attempts)
                    .bind(&msg)
                    .bind([15, 60, 180, 360][(attempts - 1).clamp(0, 3) as usize])
                    .execute(pool)
                    .await?;
                if attempts >= 5 {
                    enqueue(pool, "alert", "mail.outbox_failed", "客服回覆寄送失敗",
                        &format!("回覆 #{id} 已暫停重試，請到客服信箱重寄。"), 4, &["mailbox"]).await?;
                }
                warn!(id, attempts, error = %msg, "客服信箱：寄信失敗");
            }
        }
    }
    Ok(())
}

/// 背景迴圈：每 mail.poll_seconds 收一次信；每 15 秒寄出排隊的回覆
pub async fn run(pool: PgPool, live: pintt_common::settings::Live, cipher: Arc<Cipher>) {
    let mut last_poll = tokio::time::Instant::now() - Duration::from_secs(3600);
    let mut fail_notified = false;
    loop {
        tokio::time::sleep(Duration::from_secs(15)).await;
        let s = live.get();
        if !s.bool("mail.enabled") {
            continue;
        }
        let pass = match password(&pool, &cipher).await {
            Ok(Some(p)) => p,
            Ok(None) => continue,
            Err(e) => {
                warn!(error = %e, "客服信箱：讀不到密碼");
                continue;
            }
        };
        if let Err(e) = send_outbox(&pool, &cipher, &s, &pass).await {
            warn!(error = %e, "客服信箱：寄信佇列失敗");
        }
        if last_poll.elapsed() < Duration::from_secs(s.int("mail.poll_seconds").max(30) as u64) {
            continue;
        }
        last_poll = tokio::time::Instant::now();
        match poll(&pool, &cipher, &s, &pass).await {
            Ok(n) => {
                if n > 0 {
                    info!(n, "客服信箱：收到新信");
                }
                fail_notified = false;
            }
            Err(e) => {
                warn!(error = %e, "客服信箱：收信失敗");
                // 連續失敗只通知一次，恢復後再重置
                if !fail_notified {
                    let _ = enqueue(&pool, "alert", "alert.mail", "客服信箱收信失敗", &format!("{e:#}").chars().take(300).collect::<String>(), 4, &["warning"]).await;
                    fail_notified = true;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_and_parse() {
        assert_eq!(literal_len(b"* 1 FETCH (UID 5 BODY[] {123}\r\n"), Some(123));
        assert_eq!(literal_len(b"* OK done\r\n"), None);
        let r = Reply { lines: vec![b"* OK [UIDVALIDITY 1700] ok\r\n".to_vec(), b"* SEARCH 3 4 10\r\n".to_vec(),
                                    b"* 1 FETCH (UID 3 INTERNALDATE \" 6-Dec-2026 10:00:00 +0800\" BODY[] {5}\r\n".to_vec()], literals: vec![] };
        assert_eq!(uidvalidity(&r), Some(1700));
        assert_eq!(search_uids(&r), vec![3, 4, 10]);
        assert_eq!(internal_date(&r).map(|d| d.to_rfc3339()), Some("2026-12-06T02:00:00+00:00".to_string()));
    }

    #[test]
    fn finds_junk_folder() {
        let r = |ls: &[&str]| Reply { lines: ls.iter().map(|l| format!("{l}\r\n").into_bytes()).collect(), literals: vec![] };
        assert_eq!(junk_folder(&r(&["* LIST (\\HasNoChildren) \"/\" \"INBOX\"", "* LIST (\\HasNoChildren \\Junk) \"/\" \"Spam\""])), Some("Spam".into()));
        assert_eq!(junk_folder(&r(&["* LIST () \".\" INBOX", "* LIST () \".\" Junk"])), Some("Junk".into()));
        assert_eq!(junk_folder(&r(&["* LIST () \"/\" \"INBOX\""])), None);
    }

    #[test]
    fn addresses_and_headers() {
        assert!(valid_address("support@pintt.cc"));
        assert!(!valid_address("a@b.cc\r\nBcc: x@y.z"));
        assert!(!valid_address("no-at-sign"));
        assert_eq!(encode_header("Re: hi"), "Re: hi");
        assert!(encode_header("回覆：申請").starts_with("=?UTF-8?B?"));
        assert_eq!(clean_id("<abc@x>\r\nX: y"), None);
        let (_, m) = build_message("PinTT", "support@pintt.cc", "user@example.com", "Re: 你好", "第一行\n.第二行", Some("<orig@example.com>"), &[]).unwrap();
        let m = String::from_utf8(m).unwrap();
        assert!(m.contains("In-Reply-To: <orig@example.com>\r\n"));
        assert!(m.contains("References: <orig@example.com>\r\n"));
        assert!(m.contains("Content-Transfer-Encoding: base64"));
    }

    /// 假信箱：(UID, 日期)
    struct FakeBox(Vec<(i64, DateTime<Utc>)>);

    impl MailSearch for FakeBox {
        async fn all(&mut self) -> Result<Vec<i64>> {
            Ok(self.0.iter().map(|m| m.0).collect())
        }
        async fn range_since(&mut self, from: i64, to: i64, since: DateTime<Utc>) -> Result<Vec<i64>> {
            Ok(self.0.iter().filter(|m| (from..=to).contains(&m.0) && m.1 >= since).map(|m| m.0).collect())
        }
        async fn after(&mut self, after: i64) -> Result<Vec<i64>> {
            Ok(self.0.iter().filter(|m| m.0 > after).map(|m| m.0).collect())
        }
    }

    /// 跑一輪收信（同 poll_folder：一次一批、每封推進游標）。回傳這一輪收的（UID, 有沒有通知）。
    /// `stop_after`：收了幾封之後中斷（模擬連線斷掉）。
    async fn round(cur: &mut Option<Cursor>, days: i64, now: DateTime<Utc>, b: &mut FakeBox, batch: usize, stop_after: Option<usize>) -> Vec<(i64, bool)> {
        let plan = plan_poll(*cur, days, now, b).await.unwrap();
        let mut c = plan.cursor;
        let mut got = Vec::new();
        for uid in plan.uids.into_iter().take(batch) {
            if stop_after.is_some_and(|n| got.len() >= n) {
                break;
            }
            got.push((uid, !c.until.is_some_and(|u| uid <= u)));
            c.last = c.last.max(uid);
        }
        *cur = Some(c);
        got
    }

    #[tokio::test]
    async fn first_import_keeps_date_filter_across_batches() {
        let now = Utc::now();
        let (recent, old) = (now - chrono::Duration::days(1), now - chrono::Duration::days(400));
        // 審查的例子：1–50 與 52 是近期的信，51 是後來才搬進來、日期很舊的信
        let mut b = FakeBox((1..=52).map(|u| (u, if u == 51 { old } else { recent })).collect());
        let mut cur = None;
        let r1 = round(&mut cur, 7, now, &mut b, 50, None).await;
        assert_eq!(r1.iter().map(|x| x.0).collect::<Vec<_>>(), (1..=50).collect::<Vec<_>>());
        let r2 = round(&mut cur, 7, now, &mut b, 50, None).await;
        assert_eq!(r2, vec![(52, false)], "第二批不能把日期不合的 51 收進來，52 是匯入的舊信不通知");
        assert!(r1.iter().all(|x| !x.1));
        // 之後進來的新信：只通知一次
        b.0.push((53, now));
        assert_eq!(round(&mut cur, 7, now, &mut b, 50, None).await, vec![(53, true)]);
        assert!(round(&mut cur, 7, now, &mut b, 50, None).await.is_empty());
    }

    #[tokio::test]
    async fn first_import_resumes_after_interruption() {
        let now = Utc::now();
        let recent = now - chrono::Duration::days(1);
        let mut b = FakeBox((1..=30).map(|u| (u, recent)).collect());
        let mut cur = None;
        // 收到第 10 封就斷線
        let r1 = round(&mut cur, 7, now, &mut b, 50, Some(10)).await;
        assert_eq!(r1.len(), 10);
        // 中斷期間進了一封新信
        b.0.push((31, now));
        let r2 = round(&mut cur, 7, now, &mut b, 50, None).await;
        assert_eq!(r2.iter().map(|x| x.0).collect::<Vec<_>>(), (11..=31).collect::<Vec<_>>());
        assert!(r2.iter().filter(|x| x.0 <= 30).all(|x| !x.1), "重跑的舊信還是不通知");
        assert_eq!(r2.last(), Some(&(31, true)), "中斷期間的新信要通知");
        assert!(round(&mut cur, 7, now, &mut b, 50, None).await.is_empty());
    }

    #[tokio::test]
    async fn legacy_cursor_without_date_keeps_importing() {
        let now = Utc::now();
        let old = now - chrono::Duration::days(400);
        // 0073 版留下的游標：收到 50、上界 120、沒有起始日期。51–120 不能漏掉（其中有很舊的信也照收）
        let mut b = FakeBox((1..=120).map(|u| (u, if u % 2 == 0 { old } else { now })).collect());
        let mut cur = Some(Cursor { last: 50, until: Some(120), since: None });
        let mut got = Vec::new();
        for _ in 0..3 {
            got.extend(round(&mut cur, 7, now, &mut b, 50, None).await);
        }
        assert_eq!(got.iter().map(|x| x.0).collect::<Vec<_>>(), (51..=120).collect::<Vec<_>>());
        assert!(got.iter().all(|x| !x.1), "上界以內的都是匯入的舊信，不通知");
        b.0.push((121, now));
        assert_eq!(round(&mut cur, 7, now, &mut b, 50, None).await, vec![(121, true)]);
    }

    #[tokio::test]
    async fn first_import_edge_cases() {
        let now = Utc::now();
        let old = now - chrono::Duration::days(400);
        // 只有舊信：不回頭收，游標直接到最新一封；之後只收新信
        let mut b = FakeBox((1..=120).map(|u| (u, old)).collect());
        let mut cur = None;
        assert!(round(&mut cur, 7, now, &mut b, 50, None).await.is_empty());
        assert_eq!(cur.unwrap().last, 120);
        assert!(round(&mut cur, 7, now, &mut b, 50, None).await.is_empty(), "下一輪也不能從第 1 封開始收");
        b.0.push((121, now));
        assert_eq!(round(&mut cur, 7, now, &mut b, 50, None).await, vec![(121, true)]);
        // import_days = 0：不匯入舊信
        let mut b = FakeBox(vec![(5, now), (6, now)]);
        let mut cur = None;
        assert!(round(&mut cur, 0, now, &mut b, 50, None).await.is_empty());
        assert_eq!(cur.unwrap(), Cursor { last: 6, until: None, since: None });
        // 空信箱
        let mut b = FakeBox(vec![]);
        let mut cur = None;
        assert!(round(&mut cur, 7, now, &mut b, 50, None).await.is_empty());
        b.0.push((1, now));
        assert_eq!(round(&mut cur, 7, now, &mut b, 50, None).await, vec![(1, true)]);
        // 51 封近期信：分兩批，都不通知
        let mut b = FakeBox((1..=51).map(|u| (u, now)).collect());
        let mut cur = None;
        let r1 = round(&mut cur, 7, now, &mut b, 50, None).await;
        let r2 = round(&mut cur, 7, now, &mut b, 50, None).await;
        assert_eq!((r1.len(), r2.len()), (50, 1));
        assert!(r1.iter().chain(&r2).all(|x| !x.1));
    }

    #[test]
    fn parses_mime() {
        let raw = b"From: =?UTF-8?B?546L5bCP5piO?= <a@example.com>\r\nTo: support@pintt.cc\r\nSubject: =?UTF-8?B?55Sz6KuL5Yiq6Zmk?=\r\nMessage-ID: <m1@example.com>\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nhello\r\n";
        let v = parse_message(raw);
        assert_eq!(v["subject"], "申請刪除");
        assert_eq!(v["from"][0]["address"], "a@example.com");
        assert_eq!(v["from"][0]["name"], "王小明");
        assert_eq!(v["message_id"], "m1@example.com");
        assert!(v["text"].as_str().unwrap().contains("hello"));
    }
}
