//! 話題名稱正規化：別名表、話題網址都用這個比對，讓「臺北／台北」「Ｎ Ｂ Ａ／nba」「唐納·川普／唐納川普」視為同一個。

/// 小寫、全形英數轉半形、臺→台、去掉空白與間隔號；超過 80 字截斷
pub fn topic_key(s: &str) -> String {
    normalize(s).chars().take(80).collect()
}

/// 同 topic_key 但不截斷：拿來在標題、內文裡找別名
pub fn normalize(s: &str) -> String {
    s.trim()
        .chars()
        .map(|c| match c as u32 {
            0xFF01..=0xFF5E => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            _ => c,
        })
        .map(|c| if c == '臺' { '台' } else { c })
        .filter(|c| !c.is_whitespace() && !matches!(c, '·' | '・' | '‧' | '•' | '．'))
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::topic_key;

    #[test]
    fn normalizes() {
        assert_eq!(topic_key(" 臺北市 "), "台北市");
        assert_eq!(topic_key("ＮＢＡ"), "nba");
        assert_eq!(topic_key("唐納·川普"), "唐納川普");
        assert_eq!(topic_key("Golden Kamuy"), "goldenkamuy");
        assert_eq!(topic_key("ゴールデンカムイ"), "ゴールデンカムイ");
    }
}
