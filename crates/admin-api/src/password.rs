//! 密碼：Argon2id（m=64MiB, t=3, p=1）。雜湊在 blocking 執行緒跑，並用 semaphore 限制同時數量，
//! 避免大量登入請求把記憶體吃光。

use anyhow::{anyhow, Result};
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::{Algorithm, Argon2, Params, Version};
use std::sync::{Arc, LazyLock};
use tokio::sync::Semaphore;

static LIMIT: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(2)));

/// 帳號不存在時也跑一次驗證，讓回應時間一致
pub static DUMMY_HASH: LazyLock<String> = LazyLock::new(|| hash_sync("pintt-dummy-password").unwrap());

fn argon() -> Argon2<'static> {
    Argon2::new(Algorithm::Argon2id, Version::V0x13, Params::new(64 * 1024, 3, 1, None).unwrap())
}

fn hash_sync(pw: &str) -> Result<String> {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|e| anyhow!("亂數：{e}"))?;
    let h: PasswordHash = argon().hash_password_with_salt(pw.as_bytes(), &salt).map_err(|e| anyhow!("{e}"))?;
    Ok(h.to_string())
}

fn verify_sync(pw: &str, phc: &str) -> bool {
    argon().verify_password(pw.as_bytes(), phc).is_ok()
}

pub async fn hash(pw: String) -> Result<String> {
    let _permit = LIMIT.clone().acquire_owned().await?;
    tokio::task::spawn_blocking(move || hash_sync(&pw)).await?
}

pub async fn verify(pw: String, phc: String) -> Result<bool> {
    let _permit = LIMIT.clone().acquire_owned().await?;
    Ok(tokio::task::spawn_blocking(move || verify_sync(&pw, &phc)).await?)
}

/// 新密碼規則：12～128 字、不能跟帳號相同。
pub fn acceptable(pw: &str, username: &str) -> Result<(), &'static str> {
    let n = pw.chars().count();
    if n < 12 {
        return Err("密碼至少 12 個字");
    }
    if n > 128 {
        return Err("密碼最多 128 個字");
    }
    if pw.eq_ignore_ascii_case(username) {
        return Err("密碼不能跟帳號相同");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_and_verify() {
        let h = hash_sync("correct horse battery").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(verify_sync("correct horse battery", &h));
        assert!(!verify_sync("wrong", &h));
        assert!(acceptable("short", "u").is_err());
        assert!(acceptable("admin_user_01", "admin_user_01").is_err());
        assert!(acceptable("a long enough passphrase", "u").is_ok());
    }
}
