// 分享圖卡：/api/og/a/<看板>/<文章代碼>.png（1200×630）。文章頁沒有自己的圖時當 og:image，社群貼文也用它。
// 只給公開文章（資料來自 public-api 的 /api/card，找不到就 404）。SVG 用 resvg 轉成 PNG；
// 字型是套件裡的 Noto Sans TC（OFL-1.1，見 NOTICE.md），不讀系統字型。
import type { NextApiRequest, NextApiResponse } from "next";
import path from "path";
import v8 from "v8";
import vm from "vm";
import { renderAsync } from "@resvg/resvg-js";
import { api } from "@/lib/api";
import { cardSvg, type CardData } from "@/lib/ogcard";

const FONTS = ["700Bold/NotoSansTC_700Bold.ttf", "400Regular/NotoSansTC_400Regular.ttf"]
  .map((f) => path.join(process.cwd(), "node_modules/@expo-google-fonts/noto-sans-tc", f));

// 在背景執行緒畫（renderAsync），不佔住處理網頁的主執行緒；一次最多兩張：
// 每張要把兩個字型檔（各 7 MB）讀進來，同時畫太多會吃掉記憶體
let busy = 0;
const waiting: (() => void)[] = [];
async function slot<T>(f: () => Promise<T>): Promise<T> {
  if (busy >= 2) await new Promise<void>((ok) => waiting.push(ok));
  busy++;
  try { return await f(); } finally { busy--; waiting.shift()?.(); }
}

// resvg 每畫一張在 JavaScript 以外佔約 3 MB（點陣圖），要等垃圾回收才釋放；但 Node 看不到這些記憶體、不會急著回收。
// 2026-12 量到：連畫 600 張不回收會漲到 1 GB（容器上限 384 MB），每幾張主動回收一次就停在約 150 MB。
// 所以每畫 GC_EVERY 張請 V8 回收一次（--expose-gc 在執行時打開；拿不到就算了，只是記憶體回得慢）
const GC_EVERY = 8;
let drawn = 0;
let collect: (() => void) | null = null;
try {
  v8.setFlagsFromString("--expose-gc");
  const f: unknown = vm.runInNewContext("typeof gc === 'function' ? gc : null");
  if (typeof f === "function") collect = f as () => void;
} catch { /* 沒有就不主動回收 */ }

// 畫好的圖留一小段時間（同一張圖的字沒變就不重畫）：分享後常在短時間內被各家服務各抓一次。
// 一張約 30～60 KB，最多留 CACHE_MAX 張
const CACHE_MAX = Math.max(0, Number(process.env.OG_CACHE_MAX ?? 200) || 0);
const CACHE_MS = 10 * 60 * 1000;
const cache = new Map<string, { at: number; sig: string; png: Buffer }>();

export default async function handler(req: NextApiRequest, res: NextApiResponse) {
  const board = String(req.query.board ?? "");
  const pid = String(req.query.pid ?? "").replace(/\.png$/, "");
  if (!/^[A-Za-z0-9_-]{1,32}$/.test(board) || !/^[A-Za-z0-9.]{1,40}$/.test(pid)) return res.status(404).end();
  // 帶著讀者的 IP 去問（流量限制算在讀者頭上，不是算在這台伺服器頭上）
  const r = await api<CardData>(req, `/api/card/${board}/${pid}`);
  if (r.kind !== "ok") return res.status(r.kind === "notfound" || r.kind === "expired" ? 404 : r.kind === "maintenance" ? 503 : 502).end();
  const data = r.data;
  const key = `${board}/${pid}`;
  const sig = JSON.stringify([data.title, data.up, data.down, data.arrow, data.gain, data.hot, data.summary, data.excerpt, data.board_title, data.author, data.pushes]);
  try {
    const hit = cache.get(key);
    let png: Buffer;
    if (hit && hit.sig === sig && Date.now() - hit.at < CACHE_MS) {
      png = hit.png;
    } else {
      png = await slot(async () => (await renderAsync(cardSvg(data), {
        font: { fontFiles: FONTS, loadSystemFonts: false, defaultFontFamily: "Noto Sans TC" },
        fitTo: { mode: "width", value: 1200 },
      })).asPng());
      if (++drawn % GC_EVERY === 0) collect?.();
      if (CACHE_MAX > 0) {
        cache.delete(key);
        cache.set(key, { at: Date.now(), sig, png });
        // 滿了就丟最舊的（Map 依放入順序）
        while (cache.size > CACHE_MAX) cache.delete(cache.keys().next().value as string);
      }
    }
    res.setHeader("Content-Type", "image/png");
    // 推噓數會變：快取一天
    res.setHeader("Cache-Control", "public, max-age=86400");
    res.setHeader("X-Content-Type-Options", "nosniff");
    res.status(200).send(png);
  } catch {
    res.status(500).end();
  }
}
