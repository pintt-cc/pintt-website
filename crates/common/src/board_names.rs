//! 常見看板的中文名稱（顯示用），優先於從 PTT 自動抓的名稱。
//!
//! PTT 看板標題裡的中文簡稱由板主隨時修改（例如八卦板常改成玩笑字）。所以：
//! - 這份固定對照表列常見看板，名稱以這裡為準（title_source = 'table'）；
//! - 其他看板用爬蟲每週從 PTT 分類看板讀到的簡稱（crawler/src/board_dir.rs，title_source = 'ptt'）；
//! - 兩者都沒有就顯示英文板名。
//! 發現某個看板被板主改成奇怪的名字時，把它加進這份表即可。

pub const BOARD_NAMES: &[(&str, &str)] = &[
    ("Gossiping", "八卦"),
    ("Stock", "股票"),
    ("C_Chat", "希洽"),
    ("HatePolitics", "政黑"),
    ("SportLottery", "運彩"),
    ("basketballTW", "台籃"),
    ("Baseball", "棒球"),
    ("BaseballXXXX", "四叉"),
    ("FAPL", "英超"),
    ("FORMULA1", "F1"),
    ("MayDay", "五月天"),
    ("LoL", "英雄聯盟"),
    ("miHoYo", "米哈遊"),
    ("Teacher", "教師"),
    ("sex", "西斯"),
    ("movie", "電影"),
    ("Lakers", "湖人"),
    ("Spurs", "馬刺"),
    ("Warriors", "勇士"),
    ("Marginalman", "邊緣人"),
    ("Lifeismoney", "省錢"),
    ("Beauty", "表特"),
    ("car", "汽車"),
    ("KoreaStar", "韓星"),
    ("KoreaDrama", "韓劇"),
    ("Japandrama", "日劇"),
    ("PC_Shopping", "電蝦"),
    ("nb-shopping", "筆電蝦"),
    ("MobileComm", "通訊"),
    ("home-sale", "房版"),
    ("HardwareSale", "硬交"),
    ("Gamesale", "遊戲交易"),
    ("e-shopping", "網購"),
    ("WomenTalk", "女孩"),
    ("Boy-Girl", "男女"),
    ("Tech_Job", "科技業"),
    ("Salary", "薪水"),
    ("Military", "軍事"),
    ("Japan_Travel", "日旅"),
    ("Food", "美食"),
    ("fastfood", "速食"),
    ("Diary", "日記"),
    ("joke", "笑話"),
    ("Hate", "黑特"),
    ("Kaohsiung", "高雄"),
    ("Tainan", "台南"),
    ("TaichungBun", "台中"),
    ("Taoyuan", "桃園"),
    ("Hsinchu", "新竹"),
    ("ChangHua", "彰化"),
    ("ShuangHe", "雙和"),
    ("creditcard", "信用卡"),
    ("Bank_Service", "銀行"),
    ("DigiCurrency", "數位貨幣"),
    ("Option", "期權"),
    ("Finance", "金融"),
    // 板主把看板標題改成暱稱或公告的（2026-12-21 檢查）
    ("SET", "三立"),
    ("FTV", "民視"),
    ("NBA", "NBA"),
    ("NBAEasyChat", "NBA閒聊"),
    ("NBA_Fantasy", "NBA範特西"),
    ("Celtics", "塞爾提克"),
    ("Cavaliers", "騎士"),
    ("Kings", "國王"),
    ("MiamiHeat", "熱火"),
    ("LaClippers", "快艇"),
    ("PACERS", "溜馬"),
    ("Rockets", "火箭"),
    ("Mavericks", "獨行俠"),
    ("G-S-WARRIORS", "勇士"),
    ("NFL", "美式足球"),
    ("Liverpool", "利物浦"),
    ("Arsenal", "兵工廠"),
    ("RealMadrid", "皇馬"),
    ("Billiard", "撞球"),
    ("Road_Running", "跑步"),
    ("CheerGirlsTW", "啦啦隊"),
    ("Steam", "Steam"),
    ("PlayStation", "PlayStation"),
    ("NSwitch", "Switch"),
    ("WOW", "魔獸世界"),
    ("FATE_GO", "FGO"),
    ("PathofExile", "流亡黯道"),
    ("DMM_GAMES", "DMM遊戲"),
    ("EAseries", "EA"),
    ("SakuraMiko", "櫻巫女"),
    ("iOS", "iOS"),
    ("AI", "AI"),
    ("CVS", "超商"),
    ("MobilePay", "行動支付"),
    ("PttEarnMoney", "賺錢"),
    ("CarShop", "汽車買賣"),
    ("shoes", "鞋"),
    ("Coffee", "咖啡"),
    ("cat", "貓"),
    ("Christianity", "基督教"),
    ("regimen", "養生"),
    ("Palmar_Drama", "布袋戲"),
    ("KoreanPop", "韓樂"),
    ("Jolin", "蔡依林"),
    ("Thailand", "泰國"),
    ("MACAU", "澳門"),
    ("TY_Research", "颱風"),
    ("Psychiatry", "精神"),
    ("J-PopStation", "日本音樂"),
    ("HBL", "HBL"),
];

/// 看板的中文名稱；不在表上回傳 None
pub fn zh_name(board: &str) -> Option<&'static str> {
    BOARD_NAMES.iter().find(|(n, _)| n.eq_ignore_ascii_case(board)).map(|(_, t)| *t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup() {
        assert_eq!(zh_name("Gossiping"), Some("八卦"));
        assert_eq!(zh_name("gossiping"), Some("八卦"));
        assert_eq!(zh_name("NoSuchBoard"), None);
        assert_eq!(zh_name("SET"), Some("三立"));
        let mut names: Vec<_> = BOARD_NAMES.iter().map(|(n, _)| n.to_ascii_lowercase()).collect();
        names.sort();
        let n = names.len();
        names.dedup();
        assert_eq!(n, names.len(), "看板重複");
    }
}
