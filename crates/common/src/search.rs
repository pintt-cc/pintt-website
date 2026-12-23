//! 文章標題搜尋：把使用者輸入的字拆成關鍵字，轉成 ILIKE 用的樣式（`%關鍵字%`，特殊字元已跳脫）。
//! 多個關鍵字（空白分隔）都要出現在標題裡。SQL 端用：
//! `(a.title ILIKE ALL($n::text[]))`

/// 最多幾個關鍵字、整段最長幾個字
pub const MAX_TERMS: usize = 5;
pub const MAX_CHARS: usize = 50;

/// 沒有可用的關鍵字（空白、太長）回 None
pub fn patterns(q: &str) -> Option<Vec<String>> {
    let q = q.trim();
    if q.is_empty() || q.chars().count() > MAX_CHARS {
        return None;
    }
    let v: Vec<String> = q
        .split_whitespace()
        .filter(|t| !t.chars().any(char::is_control))
        .take(MAX_TERMS)
        .map(|t| {
            let mut s = String::from("%");
            for c in t.chars() {
                if matches!(c, '%' | '_' | '\\') {
                    s.push('\\');
                }
                s.push(c);
            }
            s.push('%');
            s
        })
        .collect();
    (!v.is_empty()).then_some(v)
}

/// 內文搜尋結果的摘要：找到第一個出現的關鍵字（不分大小寫），取它前後一段文字（換行、連續空白壓成一個空白）。
/// 找不到任何關鍵字時回 None。
pub fn snippet(text: &str, q: &str, width: usize) -> Option<String> {
    let flat: Vec<char> = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().collect();
    let low: Vec<char> = flat.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect();
    let pos = q
        .split_whitespace()
        .take(MAX_TERMS)
        .filter_map(|t| {
            let t: Vec<char> = t.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect();
            (!t.is_empty() && t.len() <= low.len()).then(|| low.windows(t.len()).position(|w| w == t.as_slice())).flatten()
        })
        .min()?;
    let start = pos.saturating_sub(width / 4);
    let end = (start + width).min(flat.len());
    let start = end.saturating_sub(width).min(start);
    let mut s: String = flat[start..end].iter().collect::<String>().trim().to_string();
    if start > 0 {
        s.insert(0, '…');
    }
    if end < flat.len() {
        s.push('…');
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippet_around_first_term() {
        let body = "第一行\n\n  前面的字前面的字 台積電ABC 後面\n的字";
        assert_eq!(snippet(body, "abc", 100).as_deref(), Some("第一行 前面的字前面的字 台積電ABC 後面 的字"));
        assert_eq!(snippet(body, "台積電", 6).as_deref(), Some("…台積電AB…"));
        assert_eq!(snippet(body, "沒有", 10), None);
        assert_eq!(snippet("", "x", 10), None);
    }

    #[test]
    fn splits_and_escapes() {
        assert_eq!(patterns("  台積電  50%_ "), Some(vec!["%台積電%".into(), "%50\\%\\_%".into()]));
        assert_eq!(patterns("   "), None);
        assert_eq!(patterns(&"字".repeat(51)), None);
        assert_eq!(patterns("a b c d e f g").unwrap().len(), MAX_TERMS);
    }
}

// 每個 API 程序的連線池有八條，最多四條同時做搜尋，同會員一次一項。
static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
static BUSY: std::sync::Mutex<Vec<i64>> = std::sync::Mutex::new(Vec::new());

pub struct SearchPermit {
    _slot: tokio::sync::SemaphorePermit<'static>,
    member: Option<i64>,
}

pub fn try_search(member: Option<i64>) -> Option<SearchPermit> {
    let slot = SLOTS.try_acquire().ok()?;
    if let Some(id) = member {
        let mut busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
        if busy.contains(&id) { return None; }
        busy.push(id);
    }
    Some(SearchPermit { _slot: slot, member })
}

impl Drop for SearchPermit {
    fn drop(&mut self) {
        if let Some(id) = self.member {
            BUSY.lock().unwrap_or_else(|e| e.into_inner()).retain(|x| *x != id);
        }
    }
}

/// PostgreSQL query_canceled，包括 statement_timeout。
pub fn timed_out(e: &sqlx::Error) -> bool {
    e.as_database_error().and_then(|e| e.code()).as_deref() == Some("57014")
}

pub async fn transaction(pool: &sqlx::PgPool) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL statement_timeout = '20s'").execute(&mut *tx).await?;
    Ok(tx)
}

#[test]
fn concurrent_searches_are_bounded() {
    let first = try_search(Some(1)).unwrap();
    assert!(try_search(Some(1)).is_none());
    let others: Vec<_> = (2..5).map(|id| try_search(Some(id)).unwrap()).collect();
    assert!(try_search(None).is_none());
    drop(first);
    assert!(try_search(Some(1)).is_some());
    drop(others);
}
