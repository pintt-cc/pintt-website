# PinTT 標誌

| 檔案 | 用途 |
|---|---|
| `pintt-logo-square.svg` | 方形標誌（向量），黑底滿版 |
| `pintt-logo-square-rounded.svg` | 圓角方形版本（App 圖示預覽等） |
| `pintt-logo-square-1024.png`、`pintt-logo-square-512.png` | 點陣版本（GitHub、社群平台大頭貼、App 商店） |
| `gen-square-logo.py` | 產生以上檔案的程式（只用 Python 標準函式庫：`python3 gen-square-logo.py`） |

- 設計：左邊一個跨兩行的細筆畫「P」，右邊 2×2 排「i T／n T」，i 是一根圖釘（Pin＝釘住保存），i 與 n 放大、上下靠近。
  像素風格、顏色、字型與網站上的橫式標誌相同（BBS「▀」半格條紋、藍色陰影）。
- **圓形裁切安全**：圖案（含陰影）完全在內切圓 90% 的範圍內（產生時會檢查），被裁成圓形大頭貼也不會切到字。
- 網站名稱與標誌不在 AGPL 授權範圍內；自行架設請使用自己的名稱與標誌。
