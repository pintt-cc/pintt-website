//! 通知佇列（ops.notifications）。實際送出由 notifier 服務負責。

use anyhow::Result;

pub const NTFY_TOKEN_KEY: &str = "notify.ntfy.token";

/// 第三方憑證加密時綁定的 AAD
pub fn secret_aad(key: &str) -> Vec<u8> {
    format!("pintt-secret:{key}").into_bytes()
}

pub async fn enqueue<'e, E>(db: E, source: &str, kind: &str, title: &str, message: &str, priority: i16, tags: &[&str]) -> Result<()>
where
    E: sqlx::PgExecutor<'e>,
{
    let title: String = title.chars().take(200).collect();
    let message: String = message.chars().take(4000).collect();
    sqlx::query(
        "INSERT INTO ops.notifications (source, kind, title, message, priority, tags) VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(source)
    .bind(kind)
    .bind(title)
    .bind(message)
    .bind(priority.clamp(1, 5))
    .bind(tags.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    .execute(db)
    .await?;
    Ok(())
}
