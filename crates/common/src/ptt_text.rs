//! PTT 文章內文的結構：本文、簽名檔、系統行。
//!
//! PTT 文章結尾通常是：
//! ```text
//! 本文……
//! --            ← 簽名檔開始（有簽名檔才有）
//! 簽名檔（最多數行，常是 ANSI 圖）
//! --            ← 系統行開始
//! ※ 發信站: 批踢踢實業坊(ptt.cc), 來自: …
//! ※ 文章網址: …
//! ```
//! 簽名檔另外存（依 PTT ID），公開文章頁不顯示、裡面的圖片也不抓。

/// 簽名檔最多幾行（超過就不當成簽名檔，避免把內文誤判掉）
const MAX_SIGNATURE_LINES: usize = 12;

pub struct Split {
    /// 本文（不含簽名檔與系統行）
    pub main: String,
    /// 簽名檔（去掉前後空行）；沒有則 None
    pub signature: Option<String>,
    /// 從「--」開始的系統行（發信站、文章網址、編輯紀錄）
    pub footer: Option<String>,
}

pub fn split(body: &str) -> Split {
    let lines: Vec<&str> = body.split('\n').collect();
    let none = || Split { main: body.to_string(), signature: None, footer: None };
    let Some(f) = lines.iter().rposition(|l| l.starts_with("※ 發信站")) else { return none() };
    let Some(s2) = lines[..f].iter().rposition(|l| l.trim() == "--") else { return none() };
    // 「--」和發信站之間只能是空行
    if lines[s2 + 1..f].iter().any(|l| !l.trim().is_empty()) {
        return none();
    }
    let footer = Some(lines[s2..].join("\n"));
    let sig = lines[..s2].iter().rposition(|l| l.trim() == "--").and_then(|s1| {
        let content: Vec<&str> = lines[s1 + 1..s2].to_vec();
        let n = content.iter().filter(|l| !l.trim().is_empty()).count();
        (n > 0 && content.len() <= MAX_SIGNATURE_LINES).then_some((s1, content.join("\n").trim_matches('\n').to_string()))
    });
    match sig {
        Some((s1, text)) => Split {
            main: lines[..s1].join("\n").trim_end().to_string(),
            signature: Some(text),
            footer,
        },
        None => Split { main: lines[..s2].join("\n").trim_end().to_string(), signature: None, footer },
    }
}

/// 公開顯示用：本文＋系統行（不含簽名檔）
pub fn without_signature(body: &str) -> String {
    let s = split(body);
    match s.footer {
        Some(f) => format!("{}\n\n{}", s.main, f),
        None => s.main,
    }
}

/// 從「作者」欄位取出 PTT ID（「comp2468 (ilikemiku)」→「comp2468」）
pub fn author_id(author: &str) -> Option<&str> {
    let id = author.split_whitespace().next()?;
    (id.len() <= 16 && id.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WITH_SIG: &str = "然後還換了新的視覺圖\n\nhttps://pbs.twimg.com/media/a.jpg\n\n--\n在這邊簽個名，\n就能實現願望喔！ https://i.imgur.com/sig.png\n\n--\n※ 發信站: 批踢踢實業坊(ptt.cc), 來自: ⟦ip:0⟧ (臺灣)\n※ 文章網址: https://www.ptt.cc/bbs/C_Chat/M.1.A.CBE.html";
    const NO_SIG: &str = "大家怎摸看\n-----\nSent from JPTT on my iPhone\n\n--\n※ 發信站: 批踢踢實業坊(ptt.cc), 來自: ⟦ip:0⟧ (臺灣)\n※ 文章網址: https://www.ptt.cc/bbs/Gossiping/M.1.A.AB2.html";

    #[test]
    fn splits_signature() {
        let s = split(WITH_SIG);
        assert!(s.main.ends_with("https://pbs.twimg.com/media/a.jpg"));
        assert_eq!(s.signature.as_deref(), Some("在這邊簽個名，\n就能實現願望喔！ https://i.imgur.com/sig.png"));
        assert!(s.footer.as_deref().unwrap().starts_with("--\n※ 發信站"));
        let pub_body = without_signature(WITH_SIG);
        assert!(!pub_body.contains("簽個名") && !pub_body.contains("sig.png"));
        assert!(pub_body.contains("※ 文章網址"));
    }

    #[test]
    fn no_signature() {
        let s = split(NO_SIG);
        assert!(s.signature.is_none());
        assert!(s.main.ends_with("Sent from JPTT on my iPhone"));
        assert_eq!(without_signature(NO_SIG).matches("Sent from JPTT").count(), 1);
        // 沒有發信站就原樣
        assert_eq!(split("只有內文\n--\n不是簽名").main, "只有內文\n--\n不是簽名");
        // 太長的不當簽名檔
        let long = format!("本文\n--\n{}\n--\n※ 發信站: x", vec!["行"; 20].join("\n"));
        assert!(split(&long).signature.is_none());
        assert_eq!(author_id("comp2468 (ilikemiku)"), Some("comp2468"));
        assert_eq!(author_id("壞 (x)"), None);
    }
}
