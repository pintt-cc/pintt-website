//! TOTP（RFC 6238）：SHA-1、6 位數、30 秒。允許前後各一個時間窗；
//! 同一個時間窗的驗證碼只能用一次（記錄最後使用的 step）。

use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;

pub const STEP_SECS: u64 = 30;

pub fn code_at(secret: &[u8], step: u64) -> u32 {
    let mut mac = <Hmac<Sha1> as KeyInit>::new_from_slice(secret).expect("HMAC 接受任意長度金鑰");
    mac.update(&step.to_be_bytes());
    let r = mac.finalize().into_bytes();
    let off = (r[r.len() - 1] & 0x0f) as usize;
    let bin = u32::from_be_bytes([r[off] & 0x7f, r[off + 1], r[off + 2], r[off + 3]]);
    bin % 1_000_000
}

/// 驗證成功回傳使用的 step（要存回資料庫防重放）。
pub fn verify(secret: &[u8], code: &str, now_unix: u64, last_step: i64) -> Option<u64> {
    let code = code.trim();
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let want: u32 = code.parse().ok()?;
    let now_step = now_unix / STEP_SECS;
    let mut hit = None;
    // 三個時間窗都算完，不提早結束（時間差不洩漏是哪一個窗）
    for step in [now_step.saturating_sub(1), now_step, now_step + 1] {
        if code_at(secret, step) == want && step as i64 > last_step && hit.is_none() {
            hit = Some(step);
        }
    }
    hit
}

pub fn otpauth_uri(secret: &[u8], username: &str) -> String {
    let s = data_encoding::BASE32_NOPAD.encode(secret);
    format!("otpauth://totp/PinTT:{username}?secret={s}&issuer=PinTT&algorithm=SHA1&digits=6&period=30")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6238_vector() {
        // RFC 6238 附錄 B（SHA-1）：T=59 → 94287082，取後 6 位
        let secret = b"12345678901234567890";
        assert_eq!(code_at(secret, 59 / 30), 287082);
        assert_eq!(code_at(secret, 1111111109 / 30), 7081804 % 1_000_000);
    }

    #[test]
    fn window_and_replay() {
        let secret = b"12345678901234567890";
        let now = 1_000_000_000u64;
        let c = format!("{:06}", code_at(secret, now / 30));
        let step = verify(secret, &c, now, 0).unwrap();
        assert_eq!(verify(secret, &c, now, step as i64), None, "同一組碼不能用第二次");
        let prev = format!("{:06}", code_at(secret, now / 30 - 1));
        assert!(verify(secret, &prev, now, 0).is_some(), "允許前一個時間窗");
        let old = format!("{:06}", code_at(secret, now / 30 - 2));
        assert!(verify(secret, &old, now, 0).is_none());
        assert!(verify(secret, "12345", now, 0).is_none());
        assert!(verify(secret, "abcdef", now, 0).is_none());
    }
}
