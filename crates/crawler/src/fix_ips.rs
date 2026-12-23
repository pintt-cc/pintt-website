//! 一次性維護：舊資料裡「文字形式推文行」的明碼 IP 改成加密存放（2026-12-13）。
//! 2026-12-21 起也處理補回舊文的舊格式系統行「◆ From: IP」（當時的解析只認「※ 」開頭的系統行）。
//!
//! 作者編輯過的文章，PTT 網頁版把之後的推文當成普通文字；舊版爬蟲沒認出來，這些推文的 IP 以明碼存在內文
//! （最新版 `latest_body` 與歷史版本 `article_versions`）。新版爬蟲已經會把它們轉回推文。
//!
//! 用法（資料庫擁有者帳號，因為 pintt_crawler 不能改歷史版本）：
//!   pintt-crawler fix-text-push-ips           只檢查：列出會改幾篇、幾行，不寫入
//!   pintt-crawler fix-text-push-ips --apply   真的改
//!
//! 每篇在一個交易裡（先鎖住那一列，避免和正在跑的爬蟲同時改）：解開 `ip_enc` 的 IP 清單，
//! 推文行的 IP 加進清單、換成 `⟦ip:N⟧`，封回去。最新版與所有歷史版本用同一個對照換；
//! 歷史版本是以行為單位的反向差異，所以寫入前先確認每個舊版本都還能從最新版還原，不行就跳過那篇。

use crate::crypto::Cipher;
use anyhow::{Context, Result};
use pintt_common::ptt_text::parse_push_line;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use tracing::{info, warn};

/// 推文行（差異裡可能多一個行首的 ' '、'+'、'-'）的明碼 IP 換成 ⟦ip:N⟧；回傳新文字與換了幾行
fn replace_ips(text: &str, ips: &mut Vec<String>) -> (String, usize) {
    let mut n = 0;
    let out: Vec<String> = text
        .split('\n')
        .map(|l| {
            let (prefix, body) = match l.chars().next() {
                Some(c @ (' ' | '+' | '-'))
                    if parse_push_line(&l[c.len_utf8()..]).is_some() || l[c.len_utf8()..].starts_with("◆ From:") =>
                {
                    l.split_at(c.len_utf8())
                }
                _ => ("", l),
            };
            // 舊格式（2012 年以前）的系統行「◆ From: IP」
            if let Some(m) = (body.starts_with("◆ From:")).then(|| FROM_IP.find(body)).flatten() {
                let ip = m.as_str();
                let idx = ips.iter().position(|x| x == ip).unwrap_or_else(|| {
                    ips.push(ip.to_string());
                    ips.len() - 1
                });
                n += 1;
                return format!("{prefix}{}⟦ip:{idx}⟧{}", &body[..m.start()], &body[m.end()..]);
            }
            match parse_push_line(body).and_then(|p| p.ip.filter(|ip| !ip.starts_with('⟦'))) {
                Some(ip) => {
                    let idx = ips.iter().position(|x| x == ip).unwrap_or_else(|| {
                        ips.push(ip.to_string());
                        ips.len() - 1
                    });
                    n += 1;
                    // 時間前面那個 IP（行裡最後一次出現）
                    let cut = body.rfind(ip).expect("剛剛解析出來的");
                    format!("{prefix}{}⟦ip:{idx}⟧{}", &body[..cut], &body[cut + ip.len()..])
                }
                None => l.to_string(),
            }
        })
        .collect();
    (out.join("\n"), n)
}

/// 從最新版往回還原每個歷史版本（快照直接取用、差異逐一套上），全部成功才算可以
fn chain_ok(latest: &str, versions: &[(i32, bool, String)]) -> bool {
    let mut cur = latest.to_string();
    for (_, snapshot, data) in versions.iter().rev() {
        if *snapshot {
            cur = data.clone();
            continue;
        }
        let Ok(patch) = diffy::Patch::from_str(data) else { return false };
        match diffy::apply(&cur, &patch) {
            Ok(older) => cur = older,
            Err(_) => return false,
        }
    }
    true
}

const PATTERN: &str = r"(^|\n)[+ -]?(推|噓|→) [A-Za-z0-9]{2,12}: [^\n]*[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3} [0-9]{2}/[0-9]{2} [0-9]{2}:[0-9]{2}|(^|\n)[+ -]?◆ From: [0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}";

static FROM_IP: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"\b\d{1,3}(?:\.\d{1,3}){3}\b").unwrap());

pub async fn run(pool: &PgPool, cipher: &Cipher, apply: bool) -> Result<()> {
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT a.id FROM archive.articles a WHERE a.latest_body ~ $1
         UNION SELECT v.article_id FROM archive.article_versions v WHERE v.data ~ $1 ORDER BY 1",
    )
    .bind(PATTERN)
    .fetch_all(pool)
    .await?;
    info!(articles = ids.len(), apply, "文字推文行的明碼 IP：找到的文章");
    let (mut done, mut lines_total, mut skipped) = (0, 0, 0);
    for id in ids {
        let mut tx = pool.begin().await?;
        let row = sqlx::query("SELECT latest_body, ip_enc FROM archive.articles WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        let body: Option<String> = row.get("latest_body");
        let Some(body) = body else { continue };
        let enc: Option<Vec<u8>> = row.get("ip_enc");
        let mut ips: Vec<String> = match &enc {
            Some(e) => String::from_utf8(cipher.open(e).context("解不開 ip_enc")?)?.split('\n').filter(|s| !s.is_empty()).map(String::from).collect(),
            None => Vec::new(),
        };
        let versions: Vec<(i32, bool, String)> =
            sqlx::query("SELECT seq, is_snapshot, data FROM archive.article_versions WHERE article_id = $1 ORDER BY seq")
                .bind(id)
                .fetch_all(&mut *tx)
                .await?
                .into_iter()
                .map(|r| (r.get("seq"), r.get("is_snapshot"), r.get("data")))
                .collect();
        let before_ok = chain_ok(&body, &versions);
        let (new_body, mut n) = replace_ips(&body, &mut ips);
        let mut new_versions = Vec::with_capacity(versions.len());
        for (seq, snap, data) in &versions {
            let (d, k) = replace_ips(data, &mut ips);
            n += k;
            new_versions.push((*seq, *snap, d));
        }
        if n == 0 {
            continue;
        }
        // 原本就還原得了的，改完也要還原得了
        if before_ok && !chain_ok(&new_body, &new_versions) {
            warn!(id, "換完之後歷史版本還原不了，跳過這篇");
            skipped += 1;
            continue;
        }
        lines_total += n;
        done += 1;
        if !apply {
            continue;
        }
        let sha = Sha256::digest(new_body.as_bytes()).to_vec();
        let sealed = cipher.seal(ips.join("\n").as_bytes())?;
        sqlx::query("UPDATE archive.articles SET latest_body = $1, latest_sha256 = $2, ip_enc = $3 WHERE id = $4")
            .bind(&new_body)
            .bind(sha)
            .bind(sealed)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        for ((seq, _, old), (_, _, new)) in versions.iter().zip(&new_versions) {
            if old != new {
                sqlx::query("UPDATE archive.article_versions SET data = $1 WHERE article_id = $2 AND seq = $3")
                    .bind(new)
                    .bind(id)
                    .bind(seq)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await?;
    }
    info!(articles = done, lines = lines_total, skipped, apply, "文字推文行的明碼 IP：{}", if apply { "已改成加密" } else { "只檢查，沒有寫入" });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_consistently_and_keeps_patches_working() {
        let old = "本文\n--\n※ 發信站: x ⟦ip:0⟧\n⟦push:1⟧\n→ idtvgame: 測試 61.230.242.148 12/13 00:23";
        let new = "本文\n--\n※ 發信站: x ⟦ip:0⟧\n⟦push:1⟧\n→ idtvgame: 測試 61.230.242.148 12/13 00:23\n推 Alexchen0704: 好 42.79.130.159 12/13 00:53";
        // 反向差異：從新版還原舊版
        let patch = diffy::create_patch(new, old).to_string();
        let versions = vec![(0, false, patch)];
        assert!(chain_ok(new, &versions));
        let mut ips = vec!["1.2.3.4".to_string()];
        let (nb, n1) = replace_ips(new, &mut ips);
        let (np, n2) = replace_ips(&versions[0].2, &mut ips);
        assert_eq!((n1, ips.len()), (2, 3));
        assert!(n2 >= 1);
        assert!(!nb.contains("61.230.242.148") && !nb.contains("42.79.130.159"));
        assert!(nb.contains("→ idtvgame: 測試 ⟦ip:1⟧ 12/13 00:23") && nb.contains("⟦ip:2⟧ 12/13 00:53"));
        assert!(chain_ok(&nb, &[(0, false, np)]));
    }

    #[test]
    fn old_from_lines() {
        let mut ips = vec!["1.2.3.4".to_string()];
        let (b, n) = replace_ips("內文 8.8.8.8\n--\n◆ From: 140.112.1.2\n", &mut ips);
        assert_eq!(n, 1);
        assert_eq!(b, "內文 8.8.8.8\n--\n◆ From: ⟦ip:1⟧\n");
        let (d, k) = replace_ips("+◆ From: 140.112.1.2", &mut ips);
        assert_eq!((d.as_str(), k, ips.len()), ("+◆ From: ⟦ip:1⟧", 1, 2));
    }
}
