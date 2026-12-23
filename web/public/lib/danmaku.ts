// 推文彈幕：把整篇的推文壓進 1 分鐘（循環播放），排好每則出場的時間與軌道。
//
// 編排方式：
// 1. 出場順序照樓層；時間點 = 「真實推文時間」與「樓層名次」混合。
//    - 真實時間用對數壓縮：推文最密的前段攤開、拖好幾天的長尾壓短，保留「一爆文就湧進來」的節奏。
//    - 混入名次：同一分鐘湧進的幾百則也會分散開，不會全擠在同一秒。
// 2. 同樣的內容（例如一排「笑死」）在 4 秒內重複的併成一則「笑死 ×12」。
// 3. 軌道（橫列）從上往下找第一條空的；所有彈幕同速，所以同一軌不會追撞。
//    人少時只用上面幾條、不擋內文；推文湧入時自然往下鋪滿。
// 4. 推文多到 1 分鐘放不下：先依樓層平均抽樣到容量的八成（原 PO 的推文都留著）。
//    再依密度拉伸時間軸：超過容量的時段拉長、整條等比例縮回 1 分鐘，
//    密的地方還是比較密，但不會前半段塞爆、後半段冷清。
//    還是排不進的（等超過 1.5 秒仍沒有空軌）才略過。
// 5. 循環接縫：上一輪結尾還在飛的彈幕佔著的軌道，下一輪開頭也避開。
import { mergePushes } from "./pushes";
import type { Push } from "./types";

export const LOOP_MS = 60_000;
const LEAD_MS = 400; // 開頭留一點空，按下播放後不是同時冒出一堆
const TAIL_MS = 2_500; // 最後一則在這之前出場
const MERGE_MS = 4_000; // 同樣內容在這段時間內重複就合併
const MAX_LEN = 40; // 太長的推文截斷（字）
const GAP_PX = 28; // 同一軌前後兩則的最小間距
const WAIT_MS = 1_500; // 沒有空軌時最多延後多久

/** 推文時間（"MM/DD HH:MM"，台灣時間）→ 發文後第幾分鐘 */
export function minutesAfter(posted: Date, timeText: string): number | null {
  const m = /(\d{1,2})\/(\d{1,2})\s+(\d{1,2}):(\d{2})/.exec(timeText);
  if (!m) return null;
  const year = Number(posted.toLocaleString("en-US", { timeZone: "Asia/Taipei", year: "numeric" }));
  let t = Date.UTC(year, Number(m[1]) - 1, Number(m[2]), Number(m[3]) - 8, Number(m[4]));
  if (t < posted.getTime() - 86400000) t = Date.UTC(year + 1, Number(m[1]) - 1, Number(m[2]), Number(m[3]) - 8, Number(m[4]));
  return Math.max(0, (t - posted.getTime()) / 60000);
}

export type Bullet = { text: string; tag: string; op: boolean; count: number; at: number };
export type Placed = Bullet & { label: string; lane: number; start: number; w: number; dur: number };

function clean(s: string): string {
  const t = s.replace(/https?:\/\/\S+/g, "🔗").replace(/\s+/g, " ").trim();
  const chars = [...t];
  return chars.length > MAX_LEN ? chars.slice(0, MAX_LEN - 1).join("") + "…" : t;
}

/** 推文 → 依出場時間排好的彈幕（還沒分軌道） */
export function timeline(postedTs: string, pushes: Push[]): Bullet[] {
  const posted = new Date(postedTs);
  const items = mergePushes(pushes)
    .filter((p) => !p.masked && p.content)
    .map((p) => ({ text: clean(p.content ?? ""), tag: p.tag, op: !!p.op, m: minutesAfter(posted, p.time) }))
    .filter((x) => x.text);
  const n = items.length;
  if (n === 0) return [];
  // 沒有時間或時間倒退（跨年、格式怪）的：沿用前一則
  let last = 0;
  const mins = items.map((x) => (last = x.m === null ? last : Math.max(last, x.m)));
  const span = Math.max(mins[n - 1], 1);
  const k = Math.max(span / 20, 1);
  const norm = Math.log1p(span / k);
  const usable = LOOP_MS - LEAD_MS - TAIL_MS;

  const out: Bullet[] = [];
  const recent = new Map<string, number>();
  items.forEach((x, i) => {
    const f = 0.6 * (Math.log1p(mins[i] / k) / norm) + 0.4 * (n === 1 ? 0 : i / (n - 1));
    const at = LEAD_MS + f * usable;
    const key = x.text.toLowerCase();
    const j = recent.get(key);
    if (j !== undefined && at - out[j].at <= MERGE_MS && out[j].tag === x.tag) {
      out[j] = { ...out[j], count: out[j].count + 1, op: out[j].op || x.op };
      return;
    }
    recent.set(key, out.length);
    out.push({ text: x.text, tag: x.tag, op: x.op, count: 1, at });
  });
  return out;
}

export const labelOf = (b: Bullet) => (b.count > 1 ? `${b.text} ×${b.count}` : b.text);

/**
 * 依密度拉伸時間軸：切成 0.5 秒一格，則數超過 rate（每毫秒幾則）的格子按比例拉長，
 * 再整條等比例縮回原本的長度；重複幾次收斂。不擠的地方維持原本節奏，擠的地方攤開。
 * ts 須已排序；回傳同順序的新時間。
 */
function spread(ts: number[], rate: number): number[] {
  const lo = LEAD_MS, hi = LOOP_MS - TAIL_MS, BIN = 500;
  const nb = Math.ceil((hi - lo) / BIN);
  let cur = ts.map((t) => Math.min(hi, Math.max(lo, t)));
  for (let iter = 0; iter < 6; iter++) {
    const count = Array(nb).fill(0);
    for (const t of cur) count[Math.min(nb - 1, Math.floor((t - lo) / BIN))]++;
    const stretch = count.map((c) => Math.max(1, c / (rate * BIN)));
    if (stretch.every((s) => s <= 1.05)) break;
    const acc = [0];
    for (const s of stretch) acc.push(acc[acc.length - 1] + s * BIN);
    const k = (hi - lo) / acc[nb];
    cur = cur.map((t) => {
      const b = Math.min(nb - 1, Math.floor((t - lo) / BIN));
      return lo + (acc[b] + (t - lo - b * BIN) * stretch[b]) * k;
    });
  }
  return cur;
}

/** 依畫面大小分軌道。measure：文字寬度（px）；speed：每秒移動幾 px */
export function place(bullets: Bullet[], measure: (s: string) => number, lanes: number, width: number, speed: number): Placed[] {
  const withW = bullets.map((b) => ({ b, label: labelOf(b), w: measure(labelOf(b)) }));
  // 容量：每條軌一則佔用的平均時間
  const avg = withW.reduce((s, x) => s + x.w, 0) / Math.max(1, withW.length);
  const cap = Math.floor((0.8 * lanes * (LOOP_MS - TAIL_MS)) / (((avg + GAP_PX) / speed) * 1000));
  let list = withW;
  if (list.length > cap) {
    const ops = list.filter((x) => x.b.op);
    const rest = list.filter((x) => !x.b.op);
    const keep = Math.max(0, cap - ops.length);
    const step = rest.length / Math.max(1, keep);
    const picked = keep > 0 ? Array.from({ length: Math.min(keep, rest.length) }, (_, i) => rest[Math.floor(i * step)]) : [];
    list = [...ops, ...picked].sort((x, y) => x.b.at - y.b.at);
  }
  // 依容量攤平出場時間（容量的九成速率）
  const rate = ((cap / 0.8) * 0.9) / (LOOP_MS - TAIL_MS - LEAD_MS);
  const at = spread(list.map((x) => x.b.at), rate);
  list = list.map((x, i) => ({ ...x, b: { ...x.b, at: at[i] } }));

  const run = (free: number[]) => {
    const out: Placed[] = [];
    for (const { b, label, w } of list) {
      let lane = free.findIndex((t) => t <= b.at);
      let start = b.at;
      if (lane < 0) {
        const min = Math.min(...free);
        if (min - b.at > WAIT_MS) continue;
        lane = free.indexOf(min);
        start = min;
      }
      free[lane] = start + ((w + GAP_PX) / speed) * 1000;
      out.push({ ...b, label, lane, start, w, dur: ((width + w) / speed) * 1000 });
    }
    return out;
  };
  // 先排一次，得到每條軌在這一輪結尾被佔到何時；再以此為起點重排，讓循環接縫不重疊
  const first = Array(lanes).fill(-Infinity);
  run(first);
  return run(first.map((t) => t - LOOP_MS));
}
