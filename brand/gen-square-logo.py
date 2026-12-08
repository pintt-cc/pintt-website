# PinTT 方形標誌 v2：一根圖釘（Pin）釘住一則 BBS 貼文對話框，框裡是「TT」→ Pin＋TT。
# 像素風格與網站標誌相同（每格上半亮、下半暗的「▀」條紋＋藍色陰影）。只用標準函式庫。
import zlib, struct, math, sys
# 依建議草圖：左邊一個跨兩行的大「P」（粗筆畫），右邊 2×2 排「i T／n T」，i 是一根圖釘。
N = 32
cells = {}
def put(x, y, c): cells[(x, y)] = c
# 大 P 改成細筆畫（不搶戲）；i（圖釘）與 n 放大、上下靠近；T 跟著放大對齊
BIG_P = ["111110", "100001", "100001", "100001", "100001", "111110"] + ["100000"] * 11
G = {
    "pin": ["0hhhhh0", "hwwhhhh", "hwhhhhh", "hhhhhhh", "0hhhhh0", "000g000", "000g000", "000g000", "000g000"],
    "n": ["1111110", "1000001", "1000001", "1000001", "1000001", "1000001", "1000001"],
    "T9": ["ttttttt", "000t000", "000t000", "000t000", "000t000", "000t000", "000t000", "000t000", "000t000"],
    "T7": ["ttttttt", "000t000", "000t000", "000t000", "000t000", "000t000", "000t000"],
}
def glyph(rows, x0, y0):
    for r, row in enumerate(rows):
        for k, ch in enumerate(row):
            if ch != "0": put(x0 + k, y0 + r, ch)
glyph(BIG_P, 0, 0)                                  # P：高 17 格，和右邊兩行同高
glyph(G["pin"], 8, 0);  glyph(G["T9"], 16, 0)       # 上排：i（圖釘）T
glyph(G["n"], 8, 10);   glyph(G["T7"], 16, 10)      # 下排：n T（和 i 只隔 1 格）
COL = {"1": ("#7cf7ff", "#00b8d4"), "t": ("#ffd75f", "#ff8700"), "h": ("#ff5f5f", "#d70000"),
       "w": ("#ffffff", "#ffffff"), "g": ("#e4e4e4", "#9e9e9e"), "f": ("#0d1a5c", "#0d1a5c")}
SHADOW, BG = "#1f2fa8", "#000000"
xs = [x for x, _ in cells]; ys = [y for _, y in cells]
bx0, bx1, by0, by1 = min(xs), max(xs) + 1, min(ys), max(ys) + 1      # 圖案邊界（格）
def geom(S):
    c = S * 0.0300
    off = max(1, round(c / 3))
    cx, cy = (bx0 + bx1) / 2, (by0 + by1) / 2
    ox, oy = S / 2 - cx * c - off / 2, S / 2 - cy * c - off / 2
    return c, off, ox, oy
def rects(S):
    c, off, ox, oy = geom(S)
    out = [(ox + x * c + off, oy + y * c + off, c, c, SHADOW) for (x, y), ch in cells.items() if ch != "f"]
    for (x, y), ch in cells.items():
        a, b = COL[ch]
        out += [(ox + x * c, oy + y * c, c, c / 2, a), (ox + x * c, oy + y * c + c / 2, c, c / 2, b)]
    return out
# 圓形安全檢查：每個方塊（含陰影）的四個角都在內切圓 90% 內
S = 1024
worst = max(math.hypot(px - S / 2, py - S / 2) for x, y, w, h, _ in rects(S) for px in (x, x + w) for py in (y, y + h))
print("最遠的角 / 半徑 =", round(worst / (S / 2), 3)); assert worst <= 0.9 * S / 2, "超出圓形安全範圍"
def svg(S, path, rounded=False):
    p = [f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {S} {S}" width="{S}" height="{S}" shape-rendering="crispEdges">',
         f'<title>PinTT</title><rect width="{S}" height="{S}"' + (f' rx="{round(S * 0.18)}"' if rounded else "") + f' fill="{BG}"/>']
    p += [f'<rect x="{x:.2f}" y="{y:.2f}" width="{w:.2f}" height="{h:.2f}" fill="{col}"/>' for x, y, w, h, col in rects(S)]
    open(path, "w").write("\n".join(p + ["</svg>"]))
def png(S, path, circle=False):
    img = [[(0, 0, 0, 255)] * S for _ in range(S)]
    for x, y, w, h, col in rects(S):
        cc = (int(col[1:3], 16), int(col[3:5], 16), int(col[5:7], 16), 255)
        for yy in range(int(round(y)), int(round(y + h))):
            row = img[yy]
            for xx in range(int(round(x)), int(round(x + w))): row[xx] = cc
    if circle:
        R = S / 2
        img = [[px if (xx + .5 - R) ** 2 + (yy + .5 - R) ** 2 <= R * R else (0, 0, 0, 0) for xx, px in enumerate(row)] for yy, row in enumerate(img)]
    raw = b"".join(b"\x00" + bytes(v for px in row for v in px) for row in img)
    ch = lambda t, d: struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xffffffff)
    open(path, "wb").write(b"\x89PNG\r\n\x1a\n" + ch(b"IHDR", struct.pack(">IIBBBBB", S, S, 8, 6, 0, 0, 0)) + ch(b"IDAT", zlib.compress(raw, 9)) + ch(b"IEND", b""))
if __name__ == "__main__":
    svg(512, "pintt-logo-square.svg"); svg(512, "pintt-logo-square-rounded.svg", rounded=True)
    png(1024, "pintt-logo-square-1024.png"); png(512, "pintt-logo-square-512.png"); png(512, "pintt-logo-circle-preview.png", circle=True)
