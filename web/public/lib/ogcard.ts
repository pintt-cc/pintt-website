// 分享圖卡（1200×630）：看板、標題、推噓數、「鄉民怎麼說」的摘要開頭。這裡只組 SVG 字串，轉成 PNG 在 pages/api/og。
// 換行自己算：SVG 的文字不會自動換行。字寬用估的（中日韓全形 1 個字寬，英數約 0.55～0.65），寧可估寬一點、提早換行。

export type CardPush = { tag: string; user_id: string | null; content: string | null };
export type CardData = {
  board: string; board_title: string; title: string | null; posted_ts: string; author?: string;
  hot: boolean; net: number; up: number; down: number; arrow?: number; gain?: number | null;
  summary: string | null; excerpt?: string | null; pushes?: CardPush[];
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
const C = { text: "#16181d", muted: "#505664", line: "#e4e6eb", box: "#f3f4f6", up: "#1a7f37", down: "#d0282e", arrow: "#6b7280", id: "#9a6700", brand: "#d70000", chip: "#eef2ff", chipText: "#3544b0" };

/** 台北時間的「月/日 時:分」 */
function when(iso: string): string {
  const t = new Date(new Date(iso).getTime() + 8 * 3600 * 1000);
  if (Number.isNaN(t.getTime())) return "";
  const p = (v: number) => String(v).padStart(2, "0");
  return `${t.getUTCFullYear()}/${p(t.getUTCMonth() + 1)}/${p(t.getUTCDate())} ${p(t.getUTCHours())}:${p(t.getUTCMinutes())}`;
}

/** 截到最多 max 個全形字寬，超過加「…」 */
function fit(s: string, max: number): string {
  if (width(s) <= max) return s;
  let t = Array.from(s);
  while (t.length && width(t.join("")) + 1 > max) t = t.slice(0, -1);
  return t.join("").trimEnd() + "…";
}

// 版面比照站上的熱門文章卡片：看板、作者與時間、標題、每小時增加與推噓數、內文摘要（有「鄉民怎麼說」就用它）、三則推文。
// 一行裡不同顏色的字用 <tspan> 接在一起，讓繪圖程式自己排，不用估每段的寬度。
export function cardSvg(d: CardData): string {
  const sp = "\u00a0";
  const span = (fill: string, s: string, weight = 400) => `<tspan fill="${fill}" font-weight="${weight}">${esc(s)}</tspan>`;
  const line = (x: number, y: number, size: number, parts: string, anchor = "start") =>
    `<text x="${x}" y="${y}" font-family="${FONT}" font-size="${size}" text-anchor="${anchor}">${parts}</text>`;
  const X = 56, W = 1088;
  const out: string[] = [
    `<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="630" viewBox="0 0 1200 630">`,
    `<rect width="1200" height="630" fill="#ffffff"/>`,
    `<rect width="1200" height="12" fill="${C.brand}"/>`,
  ];
  // 第一列：看板、作者、時間；右邊是站名
  const board = fit(clean(d.board_title || d.board), 10);
  const chipW = Math.round(width(board) * 28 + 36);
  out.push(`<rect x="${X}" y="44" width="${chipW}" height="50" rx="12" fill="${C.chip}"/>`);
  out.push(line(X + 18, 79, 28, span(C.chipText, board, 700)));
  const meta = [fit(clean(d.author ?? ""), 12), when(d.posted_ts)].filter(Boolean).join(`${sp}${sp}・${sp}${sp}`);
  out.push(line(X + chipW + 20, 79, 26, span(C.muted, meta)));
  out.push(line(X + W, 80, 34, span(C.muted, `pintt.cc${sp}${sp}`, 400) + span(C.brand, "PinTT", 700), "end"));
  // 標題（最多兩行）
  const title = wrap(clean(d.title ?? "") || "（無標題文章）", 20, 2);
  let y = 164;
  for (const l of title) { out.push(line(X, y, 52, span(C.text, l, 700))); y += 64; }
  // 推噓數與比例條
  y += 4;
  const gain = d.gain ?? 0, arrow = d.arrow ?? 0;
  out.push(line(X, y, 30,
    (gain > 0 ? span(C.down, `▲ +${n(gain)}／小時${sp}${sp}${sp}`, 700) : "") +
    span(C.up, `推 ${n(d.up)}${sp}${sp}${sp}`, 700) + span(C.down, `噓 ${n(d.down)}${sp}${sp}${sp}`, 700) + span(C.arrow, `→ ${n(arrow)}`) +
    (d.hot ? span(C.down, `${sp}${sp}${sp}爆`, 700) : "")));
  const total = d.up + d.down + arrow || 1, barX = X + W - 300, barW = 300;
  const upW = Math.round((barW * d.up) / total), downW = Math.round((barW * d.down) / total);
  out.push(`<rect x="${barX}" y="${y - 18}" width="${barW}" height="12" rx="6" fill="${C.line}"/>`);
  if (upW > 0) out.push(`<rect x="${barX}" y="${y - 18}" width="${Math.max(upW, 12)}" height="12" rx="6" fill="${C.up}"/>`);
  if (downW > 0) out.push(`<rect x="${barX + upW}" y="${y - 18}" width="${Math.min(Math.max(downW, 6), barW - upW)}" height="12" fill="${C.down}"/>`);
  // 三則推文（放在下方的灰底框；沒有推文就把空間給摘要）
  const pushes = (d.pushes ?? []).filter((p) => p.user_id && p.content).slice(0, 3);
  const boxH = pushes.length ? 30 + pushes.length * 44 : 0;
  const boxY = 630 - 34 - boxH;
  // 內文摘要：框的上面還有幾行就放幾行
  const text = clean(d.summary || d.excerpt || "");
  const room = Math.max(0, Math.min(5, Math.floor(((pushes.length ? boxY : 600) - (y + 22)) / 40)));
  if (text && room > 0) {
    y += 50;
    for (const l of wrap(text, 40, room)) { out.push(line(X, y, 26, span(C.muted, l))); y += 40; }
  }
  if (pushes.length) {
    out.push(`<rect x="${X}" y="${boxY}" width="${W}" height="${boxH}" rx="16" fill="${C.box}"/>`);
    pushes.forEach((p, i) => {
      const tag = p.tag === "推" ? "推" : p.tag === "噓" ? "噓" : "→";
      const id = clean(p.user_id ?? "");
      const content = fit(clean(p.content ?? ""), Math.max(8, 36 - width(`${tag} ${id}: `)));
      out.push(line(X + 24, boxY + 48 + i * 44, 28,
        span(tag === "推" ? C.up : tag === "噓" ? C.down : C.arrow, `${tag}${sp}`, 700) + span(C.id, `${id}:${sp}`) + span(C.text, content)));
    });
  }
  out.push(`</svg>`);
  return out.join("");
}
