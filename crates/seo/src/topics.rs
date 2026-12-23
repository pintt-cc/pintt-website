//! 話題字典：標註結果 → 話題。
//!
//! - 名稱（正規化後）先查別名表；查不到時，模型給的別名裡有某個同類別既有話題的「正式名稱」才算同一個；
//!   都沒有就建立待審話題。只是別名撞到不算：一個錯的別名會把不相干的對象一路併進來
//!   （2026-12-21：「鯨寶」被誤列為兔田佩克拉的別名，月野兔、月亮等一併被併進去）。
//! - 新別名只記到待審話題上；已審核的話題（啟用、拒絕）別名由審核與管理員決定，標註結果不再新增。
//!   審核或清理時刪掉的別名記在 seo.alias_blocked，不會再被加回同一個話題。
//! - 已拒絕的話題不再掛到文章上。
//! - 新公開、還沒標註的文章先用字典比對標題（source = local），標註結果回來後整批取代。

use crate::Ctx;
use anyhow::Result;
use pintt_common::topic_key::topic_key;
use serde_json::Value;
use sqlx::Row;
use std::collections::HashSet;

const KINDS: [&str; 5] = ["person", "name", "event", "place", "thing"];

/// 別名至少要 2 個字（單字的簡稱太容易對錯）
fn usable_alias(k: &str) -> bool {
    k.chars().count() >= 2
}

pub async fn apply(ctx: &Ctx, article_id: i64, result: &Value) -> Result<()> {
    let mut tx = ctx.pool.begin().await?;
    sqlx::query("DELETE FROM seo.article_topics WHERE article_id = $1").bind(article_id).execute(&mut *tx).await?;
    let mut linked: HashSet<i64> = HashSet::new();
    for (rank, e) in result["entities"].as_array().map(Vec::as_slice).unwrap_or(&[]).iter().enumerate() {
        let name = e["name"].as_str().unwrap_or("").trim();
        let kind = e["kind"].as_str().unwrap_or("");
        let key = topic_key(name);
        if name.is_empty() || name.chars().count() > 60 || !KINDS.contains(&kind) || !usable_alias(&key) {
            continue;
        }
        let aliases: Vec<String> = e["aliases"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str()).map(topic_key).filter(|k| usable_alias(k) && *k != key).take(8).collect())
            .unwrap_or_default();

        // 1) 名稱本身 2) 別名對到同類別的既有話題 3) 新建待審話題
        let mut found: Option<(i64, String)> = sqlx::query(
            "SELECT t.id, t.status FROM seo.topic_aliases a JOIN seo.topics t ON t.id = a.topic_id WHERE a.alias = $1",
        )
        .bind(&key)
        .fetch_optional(&mut *tx)
        .await?
        .map(|r| (r.get("id"), r.get("status")));
        if found.is_none() && !aliases.is_empty() {
            let cands: Vec<(i64, String, String)> = sqlx::query_as(
                "SELECT DISTINCT t.id, t.status, t.name FROM seo.topic_aliases a JOIN seo.topics t ON t.id = a.topic_id
                  WHERE a.alias = ANY($1) AND t.kind = $2",
            )
            .bind(&aliases)
            .bind(kind)
            .fetch_all(&mut *tx)
            .await?;
            found = cands.into_iter().find(|(_, _, n)| aliases.contains(&topic_key(n))).map(|(id, st, _)| (id, st));
        }
        let (tid, status) = match found {
            Some(f) => f,
            None => {
                let id: i64 = sqlx::query_scalar(
                    "INSERT INTO seo.topics (name, kind) VALUES ($1, $2)
                     ON CONFLICT (name) DO UPDATE SET name = EXCLUDED.name RETURNING id",
                )
                .bind(name)
                .bind(kind)
                .fetch_one(&mut *tx)
                .await?;
                let status: String = sqlx::query_scalar("SELECT status FROM seo.topics WHERE id = $1").bind(id).fetch_one(&mut *tx).await?;
                (id, status)
            }
        };
        if status == "merged" {
            continue;
        }
        // 待審話題：名稱本身直接記；其他寫法要有 2 篇以上的文章都這樣寫才加進別名表
        // （單一篇的誤判，例如把別人的暱稱當成這個人的，就進不來）。已被別的話題佔用、或審核時刪掉的不動。
        if status == "pending" {
            sqlx::query(
                "INSERT INTO seo.alias_votes (alias, topic_id, article_id) SELECT unnest($1::text[]), $2, $3 ON CONFLICT DO NOTHING",
            )
            .bind(&aliases)
            .bind(tid)
            .bind(article_id)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO seo.topic_aliases (alias, topic_id)
                 SELECT k, $2 FROM unnest($1::text[]) AS k
                  WHERE (k = $3 OR (SELECT count(*) FROM seo.alias_votes v WHERE v.alias = k AND v.topic_id = $2) >= 2)
                    AND NOT EXISTS (SELECT 1 FROM seo.alias_blocked b WHERE b.alias = k AND b.topic_id = $2)
                 ON CONFLICT DO NOTHING",
            )
            .bind(aliases.iter().cloned().chain([key.clone()]).collect::<Vec<_>>())
            .bind(tid)
            .bind(&key)
            .execute(&mut *tx)
            .await?;
        }
        if status == "rejected" || !linked.insert(tid) {
            continue;
        }
        sqlx::query("INSERT INTO seo.article_topics (article_id, topic_id, rank, source) VALUES ($1, $2, $3, 'llm') ON CONFLICT DO NOTHING")
            .bind(article_id)
            .bind(tid)
            .bind(rank as i16)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// 標題裡出現哪些別名（英數別名要前後不是英數字，避免 "ai" 對到 "said"）；長的別名優先，
/// 被更長的命中包含的短別名不算（「黃金神威」不會再帶出「黃金」），最多 6 個話題
pub fn match_title(title: &str, aliases: &[(String, i64)]) -> Vec<i64> {
    let t = pintt_common::topic_key::normalize(title);
    let mut hits: Vec<(usize, &str, i64)> = Vec::new();
    for (a, id) in aliases {
        let ascii = a.chars().all(|c| c.is_ascii_alphanumeric());
        if ascii && a.len() < 3 {
            continue;
        }
        let found = if ascii {
            t.match_indices(a.as_str()).any(|(i, _)| {
                let before = t[..i].chars().next_back();
                let after = t[i + a.len()..].chars().next();
                !before.is_some_and(|c| c.is_ascii_alphanumeric()) && !after.is_some_and(|c| c.is_ascii_alphanumeric())
            })
        } else {
            t.contains(a.as_str())
        };
        if found {
            hits.push((a.chars().count(), a.as_str(), *id));
        }
    }
    hits.sort_by(|x, y| y.0.cmp(&x.0));
    let mut out = Vec::new();
    let mut taken: Vec<&str> = Vec::new();
    for (_, a, id) in hits {
        if taken.iter().any(|t| t.contains(a)) {
            continue;
        }
        taken.push(a);
        if !out.contains(&id) {
            out.push(id);
        }
        if out.len() == 6 {
            break;
        }
    }
    out
}

/// 近 3 天公開、還沒標註也還沒有話題的文章：先用已啟用話題的別名比對標題
/// 清掉指向已經不在伺服器上的文章（冷儲存搬走、整筆刪除）的話題連結。
/// 暫時不公開的文章（推文數掉下去、被隱藏）還在 archive.articles，連結保留，回來時不用重標。
/// 刪掉話題的幾個別名（正式名稱不能刪），記進 seo.alias_blocked 不再加回；回傳實際刪掉的別名
pub async fn drop_aliases(tx: &mut sqlx::PgConnection, topic_id: i64, aliases: &[String], by: &str) -> Result<Vec<String>> {
    let name: String = sqlx::query_scalar("SELECT name FROM seo.topics WHERE id = $1").bind(topic_id).fetch_one(&mut *tx).await?;
    let keep = topic_key(&name);
    let keys: Vec<String> = aliases.iter().map(|a| topic_key(a)).filter(|k| !k.is_empty() && *k != keep).collect();
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let gone: Vec<String> = sqlx::query_scalar("DELETE FROM seo.topic_aliases WHERE topic_id = $1 AND alias = ANY($2) RETURNING alias")
        .bind(topic_id)
        .bind(&keys)
        .fetch_all(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO seo.alias_blocked (alias, topic_id, blocked_by) SELECT unnest($1::text[]), $2, $3 ON CONFLICT DO NOTHING")
        .bind(&gone)
        .bind(topic_id)
        .bind(by)
        .execute(&mut *tx)
        .await?;
    Ok(gone)
}

/// 用保存的標註結果重新掛這些文章的話題（字典改過之後；不呼叫模型）
pub async fn relink(ctx: &Ctx, article_ids: &[i64]) -> Result<usize> {
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT DISTINCT ON (t.article_id) t.article_id, t.result::text FROM seo.tag_runs t
          WHERE t.article_id = ANY($1) AND NOT t.trial AND t.error IS NULL AND t.result IS NOT NULL
          ORDER BY t.article_id, t.created_at DESC",
    )
    .bind(article_ids)
    .fetch_all(&ctx.pool)
    .await?;
    for (id, r) in &rows {
        apply(ctx, *id, &serde_json::from_str(r)?).await?;
    }
    Ok(rows.len())
}

pub async fn prune_gone(ctx: &Ctx) -> Result<u64> {
    Ok(sqlx::query(
        "DELETE FROM seo.article_topics x WHERE NOT EXISTS (SELECT 1 FROM seo.article_state s WHERE s.id = x.article_id)",
    )
    .execute(&ctx.pool)
    .await?
    .rows_affected())
}

/// 已啟用話題的別名表與名稱（標題比對、標註時的參考清單用）
pub async fn active_dictionary(ctx: &Ctx) -> Result<(Vec<(String, i64)>, std::collections::HashMap<i64, String>)> {
    let aliases: Vec<(String, i64)> = sqlx::query_as(
        "SELECT a.alias, t.id FROM seo.topic_aliases a JOIN seo.topics t ON t.id = a.topic_id WHERE t.status = 'active'",
    )
    .fetch_all(&ctx.pool)
    .await?;
    let names: std::collections::HashMap<i64, String> = sqlx::query_as::<_, (i64, String)>("SELECT id, name FROM seo.topics WHERE status = 'active'")
        .fetch_all(&ctx.pool)
        .await?
        .into_iter()
        .collect();
    Ok((aliases, names))
}

pub async fn local_match(ctx: &Ctx) -> Result<usize> {
    let aliases: Vec<(String, i64)> = sqlx::query_as(
        "SELECT a.alias, t.id FROM seo.topic_aliases a JOIN seo.topics t ON t.id = a.topic_id WHERE t.status = 'active'",
    )
    .fetch_all(&ctx.pool)
    .await?;
    if aliases.is_empty() {
        return Ok(0);
    }
    let rows: Vec<(i64, Option<String>)> = sqlx::query_as(
        "SELECT a.id, a.title FROM pub.articles a
          WHERE a.posted_ts > now() - interval '3 days'
            AND NOT EXISTS (SELECT 1 FROM seo.tag_runs t WHERE t.article_id = a.id AND NOT t.trial AND t.error IS NULL)
            AND NOT EXISTS (SELECT 1 FROM seo.article_topics x WHERE x.article_id = a.id)",
    )
    .fetch_all(&ctx.pool)
    .await?;
    let mut n = 0;
    for (id, title) in rows {
        let ids = match_title(title.as_deref().unwrap_or(""), &aliases);
        for (i, tid) in ids.iter().enumerate() {
            sqlx::query("INSERT INTO seo.article_topics (article_id, topic_id, rank, source) VALUES ($1, $2, $3, 'local') ON CONFLICT DO NOTHING")
                .bind(id)
                .bind(tid)
                .bind(100 + i as i16)
                .execute(&ctx.pool)
                .await?;
        }
        n += usize::from(!ids.is_empty());
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_matching() {
        let al = vec![
            ("台積電".to_string(), 1),
            ("nba".to_string(), 2),
            ("ai".to_string(), 3),
            ("黃金神威".to_string(), 4),
            ("黃金".to_string(), 5),
        ];
        assert_eq!(match_title("[新聞] 臺積電美國廠動土", &al), vec![1]);
        assert_eq!(match_title("[情報] NBA 今日賽程", &al), vec![2]);
        assert!(match_title("[問卦] NBAX 是什麼", &al).is_empty());
        // 兩個字的英數別名不比對
        assert!(match_title("[問卦] AI 會取代工程師嗎", &al).is_empty());
        // 長的優先
        assert_eq!(match_title("[情報] 黃金神威 新作", &al), vec![4]);
        assert_eq!(match_title("[問卦] 黃金價格", &al), vec![5]);
    }
}
