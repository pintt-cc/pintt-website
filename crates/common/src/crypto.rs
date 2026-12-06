//! 敏感欄位的應用層加密（XChaCha20-Poly1305，隨機 nonce）。
//! 儲存格式：24 位元組 nonce || 密文。
//!
//! `*_aad` 版本把「這筆資料屬於誰」（例如管理員 ID）綁進驗證：
//! 就算有人能改資料庫，把 A 的密文搬到 B 的欄位也會解密失敗。

use anyhow::{anyhow, bail, Context, Result};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};

pub struct Cipher(XChaCha20Poly1305);

impl Cipher {
    /// 金鑰檔內容為 64 個十六進位字元（32 位元組）。
    pub fn from_file(path: &str) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("無法讀取金鑰檔 {path}"))?;
        let key = hex::decode(text.trim()).context("金鑰必須是十六進位字串")?;
        if key.len() != 32 {
            bail!("金鑰長度必須是 32 位元組");
        }
        Self::from_key(&key)
    }

    pub fn from_key(key: &[u8]) -> Result<Self> {
        Ok(Self(XChaCha20Poly1305::new_from_slice(key).map_err(|_| anyhow!("金鑰無效"))?))
    }

    pub fn seal(&self, plain: &[u8]) -> Result<Vec<u8>> {
        self.seal_aad(plain, b"")
    }

    pub fn open(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        self.open_aad(sealed, b"")
    }

    pub fn seal_aad(&self, plain: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
        let mut n = [0u8; 24];
        getrandom::fill(&mut n).map_err(|e| anyhow!("無法取得亂數：{e}"))?;
        let ct = self
            .0
            .encrypt(&XNonce::from(n), Payload { msg: plain, aad })
            .map_err(|_| anyhow!("加密失敗"))?;
        let mut out = n.to_vec();
        out.extend(ct);
        Ok(out)
    }

    pub fn open_aad(&self, sealed: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
        if sealed.len() < 24 {
            bail!("密文太短");
        }
        let (nonce, ct) = sealed.split_at(24);
        let nonce = XNonce::try_from(nonce).map_err(|_| anyhow!("nonce 長度錯誤"))?;
        self.0.decrypt(&nonce, Payload { msg: ct, aad }).map_err(|_| anyhow!("解密失敗"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let c = Cipher::from_key(&[7u8; 32]).unwrap();
        let a = c.seal(b"1.2.3.4").unwrap();
        let b = c.seal(b"1.2.3.4").unwrap();
        assert_ne!(a, b, "每次加密的 nonce 不同");
        assert_eq!(c.open(&a).unwrap(), b"1.2.3.4");
    }

    #[test]
    fn aad_binds_owner() {
        let c = Cipher::from_key(&[9u8; 32]).unwrap();
        let s = c.seal_aad(b"secret", b"admin:1").unwrap();
        assert_eq!(c.open_aad(&s, b"admin:1").unwrap(), b"secret");
        assert!(c.open_aad(&s, b"admin:2").is_err());
        assert!(c.open(&s).is_err());
    }
}
