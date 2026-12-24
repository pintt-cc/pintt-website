//! 網址上的代號：梗圖頁 /meme/<代號>、連結頁 /link/<代號>。
//!
//! 資料庫裡的編號是流水號（1、2、3…），直接放在網址上看得出有幾個、下一個是什麼。
//! 這裡把編號打散成 8 個字的代號（小寫英文與數字，去掉容易看錯的 l、o、0、1），同一個編號永遠得到同一個代號，
//! 也能換回編號——所以不用在資料庫多存一欄，重啟、備份還原、換機器都不會變。
//! 做法是固定常數的四輪 Feistel 置換（40 位元），梗圖和連結用不同的常數。
//! 這不是加密：程式碼是公開的，看得懂的人可以換算回編號；這些頁面本來就是公開的，目的只是網址不要是流水號。
//! 前台（web/public/lib/slug.ts）有同一套算法，兩邊的測試用同一組對照值。

const ALPHABET: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
const MAX: i64 = (1 << 40) - 1;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Meme,
    Link,
}

fn keys(kind: Kind) -> [u32; 4] {
    match kind {
        Kind::Meme => [0x6d65_6d65, 0x1b87_3593, 0xcc9e_2d51, 0x27d4_eb2f],
        Kind::Link => [0x6c69_6e6b, 0x1656_67b1, 0xd3a2_646c, 0xfd70_46c5],
    }
}

fn f(x: u32, k: u32) -> u32 {
    let mut v = x.wrapping_add(k).wrapping_mul(0x9E37_79B1);
    v ^= v >> 15;
    v = v.wrapping_mul(0x85EB_CA77);
    v ^= v >> 13;
    v & 0xF_FFFF
}

/// 編號 → 代號。編號要在 1 到 2^40 − 1 之間
pub fn encode(kind: Kind, id: i64) -> Option<String> {
    if !(1..=MAX).contains(&id) {
        return None;
    }
    let (mut l, mut r) = ((id >> 20) as u32, (id & 0xF_FFFF) as u32);
    for k in keys(kind) {
        (l, r) = (r, l ^ f(r, k));
    }
    let mut out = String::with_capacity(8);
    for half in [l, r] {
        for shift in [15, 10, 5, 0] {
            out.push(ALPHABET[((half >> shift) & 31) as usize] as char);
        }
    }
    Some(out)
}

/// 代號 → 編號。不是 8 個合法的字、或換回來不是有效編號的回 None
pub fn decode(kind: Kind, slug: &str) -> Option<i64> {
    let b = slug.as_bytes();
    if b.len() != 8 {
        return None;
    }
    let mut halves = [0u32; 2];
    for (i, c) in b.iter().enumerate() {
        let v = ALPHABET.iter().position(|a| a == c)? as u32;
        halves[i / 4] = (halves[i / 4] << 5) | v;
    }
    let (mut l, mut r) = (halves[0], halves[1]);
    for k in keys(kind).into_iter().rev() {
        (l, r) = (r ^ f(l, k), l);
    }
    let id = (i64::from(l) << 20) | i64::from(r);
    (1..=MAX).contains(&id).then_some(id)
}

/// 舊網址上的流水號（最多 7 位數字；8 個字的一律當代號）
pub fn legacy_number(s: &str) -> Option<i64> {
    if s.is_empty() || s.len() > 7 || s.starts_with('0') || !s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 和 web/public/lib/slug.ts 的測試同一組：兩邊算出來要一樣
    const VECTORS: &[(Kind, i64, &str)] = &[
        (Kind::Meme, 1, "d6ustqux"), (Kind::Meme, 2, "347z28v5"), (Kind::Meme, 3, "9m3x85pb"), (Kind::Meme, 238, "6y6s3wbt"),
        (Kind::Meme, 3_459_404, "azp8zvsg"), (Kind::Meme, MAX, "cxjfc96h"),
        (Kind::Link, 1, "6stt4js6"), (Kind::Link, 2, "7vj8he22"), (Kind::Link, 3, "dhix7qxg"), (Kind::Link, 238, "5apr97md"),
        (Kind::Link, 3_459_404, "5ha4h24b"), (Kind::Link, MAX, "dn86p7qn"),
    ];

    #[test]
    fn known_values_and_round_trip() {
        for (kind, id, slug) in VECTORS {
            assert_eq!(encode(*kind, *id).as_deref(), Some(*slug));
            assert_eq!(decode(*kind, slug), Some(*id));
        }
        // 每個編號的代號都不一樣，而且換得回來
        let mut seen = std::collections::HashSet::new();
        for id in 1..50_000i64 {
            let s = encode(Kind::Link, id).unwrap();
            assert_eq!(decode(Kind::Link, &s), Some(id));
            assert!(seen.insert(s));
        }
    }

    #[test]
    fn rejects_what_is_not_a_slug() {
        assert_eq!(encode(Kind::Meme, 0), None);
        assert_eq!(encode(Kind::Meme, MAX + 1), None);
        for bad in ["", "abc", "d6ustqu", "d6ustquxx", "D6USTQUX", "d6ustqu0", "d6ustqul", "d6ust-ux"] {
            assert_eq!(decode(Kind::Meme, bad), None, "{bad}");
        }
        // 梗圖的代號拿去當連結的代號，換出來是別的編號（兩種用不同的常數）
        assert_ne!(decode(Kind::Link, "d6ustqux"), Some(1));
    }

    #[test]
    fn old_numeric_urls() {
        assert_eq!(legacy_number("12"), Some(12));
        assert_eq!(legacy_number("9999999"), Some(9_999_999));
        for no in ["", "0", "012", "12345678", "12a", "-1"] {
            assert_eq!(legacy_number(no), None, "{no}");
        }
    }
}
