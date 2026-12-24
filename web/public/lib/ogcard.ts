// 分享圖卡（1200×630）：看板、標題、推噓數、「鄉民怎麼說」的摘要開頭。這裡只組 SVG 字串，轉成 PNG 在 pages/api/og。
// 換行自己算：SVG 的文字不會自動換行。字寬用估的（中日韓全形 1 個字寬，英數約 0.55～0.65），寧可估寬一點、提早換行。

export type CardData = {
  board: string; board_title: string; title: string | null; posted_ts: string;
  hot: boolean; net: number; up: number; down: number; summary: string | null;
};

const esc = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");

/** 圖上畫不出來的字（控制字元、表情符號等基本平面以外的字）拿掉，空白併成一個 */
export function clean(s: string): string {
  return Array.from(s).filter((c) => { const p = c.codePointAt(0)!; return p >= 0x20 && p !== 0x7f && p <= 0xffff && !(p >= 0xd800 && p <= 0xdfff) && !(p >= 0xfe00 && p <= 0xfe0f) && p !== 0x200d; })
    .join("").replace(/\s+/g, " ").trim();
}

/** 一個字佔幾個全形字寬 */
function unit(c: string): number {
  const p = c.codePointAt(0)!;
  if (p === 0x20) return 0.3;
  if (p < 0x7f) return /[A-Z0-9@#%&mwMW]/.test(c) ? 0.68 : /[ilj.,:;'|!\[\]()]/.test(c) ? 0.36 : 0.58;
  if (p < 0x2e80) return 0.7;
  return 1;
}
export const width = (s: string) => Array.from(s).reduce((n, c) => n + unit(c), 0);

/** 折成最多 lines 行、每行最多 max 個全形字寬；放不下的結尾加「…」 */
export function wrap(text: string, max: number, lines: number): string[] {
  const out: string[] = [];
  let cur = "", w = 0;
  const chars = Array.from(text);
  for (let i = 0; i < chars.length; i++) {
    const c = chars[i], u = unit(c);
    // 句讀不放在行首：超出一點也留在這一行
    if (w + u > max && cur && !"，。；：！？、）」』】》…".includes(c)) {
      if (out.length === lines - 1) {
        // 最後一行放不下：退到留得下「…」的地方
        let t = Array.from(cur);
        while (t.length && width(t.join("")) + 1 > max) t = t.slice(0, -1);
        out.push(t.join("").trimEnd() + "…");
        return out;
      }
      out.push(cur.trimEnd());
      cur = c === " " ? "" : c; w = c === " " ? 0 : u;
    } else { cur += c; w += u; }
  }
  if (cur.trim()) out.push(cur.trimEnd());
  return out;
}

const FONT = "Noto Sans TC";
const n = (v: number) => v.toLocaleString("en-US");

export function cardSvg(d: CardData): string {
  const title = wrap(clean(d.title ?? "") || "（無標題文章）", 17, 3);
  const summary = d.summary ? wrap(clean(d.summary), 35, title.length >= 3 ? 2 : 3) : [];
  const board = clean(`${d.board_title || d.board}板`).slice(0, 20);
  const chipW = Math.round(width(board) * 30 + 52);
  const text = (x: number, y: number, size: number, weight: number, fill: string, s: string, anchor = "start") =>
    `<text x="${x}" y="${y}" font-family="${FONT}" font-size="${size}" font-weight="${weight}" fill="${fill}" text-anchor="${anchor}">${esc(s)}</text>`;
  const titleY = 222;
  const summaryY = titleY + (title.length - 1) * 80 + 76;
  const up = `推 ${n(d.up)}`;
  return [
    `<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="630" viewBox="0 0 1200 630">`,
    `<rect width="1200" height="630" fill="#ffffff"/>`,
    `<rect width="1200" height="14" fill="#d70000"/>`,
    `<rect x="64" y="64" width="${chipW}" height="56" rx="28" fill="#fff0f0"/>`,
    text(64 + 26, 103, 30, 700, "#d0282e", board),
    d.hot ? `<rect x="${64 + chipW + 16}" y="64" width="72" height="56" rx="28" fill="#d0282e"/>` + text(64 + chipW + 16 + 36, 103, 30, 700, "#ffffff", "爆", "middle") : "",
    ...title.map((l, i) => text(64, titleY + i * 80, 62, 700, "#16181d", l)),
    ...summary.map((l, i) => text(64, summaryY + i * 46, 30, 400, "#505664", l)),
    `<rect x="64" y="528" width="1072" height="2" fill="#e4e6eb"/>`,
    text(64, 586, 36, 700, "#d0282e", up),
    text(64 + Math.round(width(up) * 36) + 36, 586, 36, 400, "#505664", `噓 ${n(d.down)}`),
    text(1136, 586, 40, 700, "#d70000", "PinTT", "end"),
    text(1136 - 142, 584, 26, 400, "#505664", "pintt.cc ·", "end"),
    `</svg>`,
  ].join("");
}
