import { slugOf } from "./slug";
const TZ = "Asia/Taipei";

/** 2026/12/09 14:03（台灣時間，一律帶年份） */
export function fmtTime(iso: string) {
  return new Date(iso).toLocaleString("zh-TW", { timeZone: TZ, hourCycle: "h23", year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit" });
}

/** 推文時間（PTT 只有「MM/DD HH:MM」）補上年份：用發文的年份，推文月份比發文早就是跨年後的推文 */
export function pushTimeWithYear(postedIso: string, time: string) {
  const m = /^(\s*)(\d{1,2})\/(\d{1,2})(.*)$/.exec(time);
  if (!m) return time;
  const p = new Date(postedIso);
  const year = Number(p.toLocaleString("en-US", { timeZone: TZ, year: "numeric" }));
  const month = Number(p.toLocaleString("en-US", { timeZone: TZ, month: "numeric" }));
  const y = Number(m[2]) < month ? year + 1 : year;
  return `${m[1]}${y}/${m[2].padStart(2, "0")}/${m[3].padStart(2, "0")}${m[4]}`;
}

/** 今天的文章只顯示時間，其他顯示年月日與時間 */
export function fmtShort(iso: string) {
  const d = new Date(iso);
  const day = (x: Date) => x.toLocaleDateString("zh-TW", { timeZone: TZ });
  const time = d.toLocaleTimeString("zh-TW", { timeZone: TZ, hourCycle: "h23", hour: "2-digit", minute: "2-digit" });
  return day(d) === day(new Date()) ? `今天 ${time}` : fmtTime(iso);
}

export const num = (n: number) => n.toLocaleString("en-US");

/** 原圖網址 → 可直接當 <img> 的網址（imgur 頁面網址轉成圖片網址；其他照用） */
export function directImage(url: string): string | null {
  try {
    const u = new URL(url);
    if (u.protocol !== "https:" && u.protocol !== "http:") return null;
    // YouTube 影片：用 YouTube 自己的預覽圖（卡片封面）；文章內文仍顯示影片卡片
    const yt = youtubeId(url);
    if (yt) return `https://i.ytimg.com/vi/${yt.id}/hqdefault.jpg`;
    // 單圖分享頁本身不是圖：真正的網址由 API 的 image_direct 提供，沒有就不顯示
    if (["ibb.co", "uploads.tw", "postimg.cc", "imgpile.com", "imgbox.com"].includes(u.hostname)) return null;
    if (u.hostname === "imgur.com" || u.hostname === "m.imgur.com" || u.hostname === "www.imgur.com") {
      // imgur.com/AbCd123 與 imgur.com/AbCd123.jpg 都是同一張圖（帶副檔名的以前被當成不是圖片）；
      // gif 保留 .gif 才會動，其他一律 .jpg（imgur 會依實際格式回傳）
      const last = u.pathname.split("/").filter(Boolean).pop() ?? "";
      const m = /^([A-Za-z0-9]{5,8})(?:\.(jpe?g|png|gif|webp))?$/i.exec(last);
      if (m) return `https://i.imgur.com/${m[1]}.${m[2]?.toLowerCase() === "gif" ? "gif" : "jpg"}`;
      return null;
    }
    // i.verb.tw 沒有副檔名的短網址：先用 .jpg（推文裡的縮圖會再依序試其他格式，見 imageCandidates）
    if (u.hostname === "i.verb.tw" && /^\/[A-Za-z0-9]{4,16}$/.test(u.pathname)) return `https://i.verb.tw${u.pathname}.jpg`;
    u.protocol = "https:";
    return u.toString();
  } catch {
    return null;
  }
}

/** 卡片縮圖：imgur 的圖改用 imgur 自己的縮小版（h = 長邊 1024px、l = 640px、m = 320px，保持比例），
 *  一樣直接連原圖床、不在本站轉存。GIF 不換（縮小版是靜態圖）。其他圖床用原圖 */
export function thumbImage(url: string, size: "h" | "l" | "m"): string | null {
  const src = directImage(url);
  if (!src) return null;
  const m = /^https:\/\/i\.imgur\.com\/([A-Za-z0-9]{7})\.(jpe?g|png|webp)$/i.exec(src);
  return m ? `https://i.imgur.com/${m[1]}${size}.jpg` : src;
}

/** 列表列右側小縮圖：本站 /api/ 縮圖直接用，外部圖床網址轉成 320px 小圖或直連圖 */
export function resolveRowThumb(url?: string | null): string | null {
  if (!url) return null;
  if (url.startsWith("/")) return url;
  return thumbImage(url, "m") ?? directImage(url);
}

/** 載入圖片時送出的 Referer：預設完全不送；少數圖床（verb.tw）沒有 Referer 的圖片請求一律回 403，
 *  對這些只送本站網域（https://pintt.cc/），不送文章網址 */
const NEED_REFERER = ["verb.tw"];
export function imgReferrer(src: string): "no-referrer" | "strict-origin" {
  try {
    const h = new URL(src).hostname;
    return NEED_REFERER.some((d) => h === d || h.endsWith("." + d)) ? "strict-origin" : "no-referrer";
  } catch {
    return "no-referrer";
  }
}

/** 可以當 <img> 的候選網址（依序試，載入失敗就換下一個） */
export function imageCandidates(url: string): string[] {
  try {
    const u = new URL(url);
    // i.verb.tw 沒有副檔名的短網址會轉到 HTML 檢視頁；圖片本身要帶正確的副檔名
    if (u.hostname === "i.verb.tw" && /^\/[A-Za-z0-9]{4,16}$/.test(u.pathname)) {
      return ["jpg", "png", "gif", "webp"].map((e) => `https://i.verb.tw${u.pathname}.${e}`);
    }
  } catch {
    return [];
  }
  const d = directImage(url);
  return d ? [d] : [];
}

/** YouTube 影片 ID 與起始秒數（watch、youtu.be、shorts、live、embed） */
export function youtubeId(url: string): { id: string; start: number } | null {
  try {
    const u = new URL(url);
    const host = u.hostname.replace(/^(www\.|m\.|music\.)/, "");
    let id: string | null = null;
    if (host === "youtu.be") {
      // 「youtu.be/ID&t=30」（少了 ?）是 PTT 上常見的寫法，YouTube 也接受：& 之後當成參數
      const [first, ...rest] = (u.pathname.split("/")[1] ?? "").split("&");
      id = first || null;
      for (const kv of rest) {
        const [k, v = ""] = kv.split("=");
        if (!u.searchParams.has(k)) u.searchParams.set(k, v);
      }
    }
    else if (host === "youtube.com" || host === "youtube-nocookie.com") {
      const seg = u.pathname.split("/").filter(Boolean);
      if (seg[0] === "watch") id = u.searchParams.get("v");
      else if (["shorts", "live", "embed", "v"].includes(seg[0])) id = seg[1] ?? null;
    }
    if (!id || !/^[A-Za-z0-9_-]{11}$/.test(id)) return null;
    const t = u.searchParams.get("t") ?? u.searchParams.get("start") ?? "";
    const m = /^(?:(\d+)h)?(?:(\d+)m)?(?:(\d+)s?)?$/.exec(t);
    const start = m ? (+(m[1] ?? 0)) * 3600 + (+(m[2] ?? 0)) * 60 + (+(m[3] ?? 0)) : 0;
    return { id, start };
  } catch {
    return null;
  }
}

/**
 * 文字裡的網址：只收 ASCII 可見字元（同 PTT 自己的判斷），所以「…/JrXQcLdUIpw乾那賽」這種
 * 網址後面直接接中文的，網址停在中文前面。中文網址（維基百科）貼上時通常已經是 %E5… 編碼，不受影響。
 * 也不收空白、引號與 < >。
 */
export const URL_PATTERN = "https?:\\/\\/[!#-&(-;=?-~]+";

export function hostOf(url: string) {
  try {
    return new URL(url).hostname;
  } catch {
    return "";
  }
}

// 梗圖頁、連結頁的網址用打散過的代號，不直接放資料庫的流水號（見 lib/slug.ts）
export const memeHref = (id: number) => `/meme/${slugOf("meme", id) ?? id}`;
export const linkHref = (id: number) => `/link/${slugOf("link", id) ?? id}`;
export const articleHref = (board: string, pid: string) => `/a/${board}/${pid}`;

/** 文章標題；PTT 上有些文章沒有標題，空白時顯示替代文字（不然連結沒有可點的地方） */
export const titleOf = (t: string | null | undefined) => (t ?? "").trim() || "（無標題文章）";

/** 討論串頁（同看板、同標題的原文與回文）；pid 是串裡最早那篇 */
export const threadHref = (board: string, pid: string) => `/b/${board}/thread/${pid}`;

/** 去掉標題開頭的 Re:／Fw: */
export const threadTitle = (t: string | null | undefined) => titleOf(t).replace(/^\s*((Re|Fw|R)\s*[:：]\s*)+/i, "");

/**
 * 給搜尋結果與分享預覽用的內文摘要：拿掉網址、引文、系統行、簽名檔之後的開頭。
 * 新聞格式（1.媒體來源 … 4.完整新聞內文）直接取新聞內文，不帶欄位名稱。
 */
export function snippet(body: string | null | undefined, max = 120): string {
  let lines = (body ?? "").split("\n");
  const sig = lines.findIndex((l) => l.trim() === "--");
  if (sig > 0) lines = lines.slice(0, sig);
  lines = lines.filter((l) => !/^(:|>|※)/.test(l.trim()));
  // 新聞格式：取「完整新聞內文」到下一個欄位之間
  const start = lines.findIndex((l) => /^\s*\d+\s*[.、．]\s*完整新聞內文/.test(l));
  if (start >= 0) {
    const rest = lines.slice(start + 1);
    const end = rest.findIndex((l) => /^\s*\d+\s*[.、．]\s*(完整新聞連結|備註)/.test(l));
    const first = lines[start].replace(/^\s*\d+\s*[.、．]\s*完整新聞內文[^:：]*[:：]?/, "");
    lines = [first, ...(end >= 0 ? rest.slice(0, end) : rest)];
  } else {
    // 其他格式常見的欄位標籤（「1. 標的：」「【情報來源】」）只拿掉編號，內容留著
    lines = lines.map((l) => l.replace(/^\s*\d+\s*[.、．]\s*/, ""));
  }
  return lines.join(" ").replace(/https?:\/\/\S+/g, "").replace(/\s+/g, " ").trim().slice(0, max);
}

/**
 * 網址上的頁碼 → 1 到 max 的整數。不是正整數的（小數 1.5、文字、空值、重複參數取第一個）一律當第 1 頁；超過上限取上限。
 * （後端只收整數，1.5 這種值原樣送過去會整頁失敗）
 */
export function pageParam(v: string | string[] | undefined, max: number): number {
  const s = (Array.isArray(v) ? v[0] : v) ?? "";
  if (!/^\d{1,9}$/.test(s.trim())) return 1;
  return Math.max(1, Math.min(max, parseInt(s, 10)));
}

/** 幾分鐘 → 「不到 1 分鐘」「7 分鐘」「1 小時 5 分」「2 天 3 小時」 */
export function span(mins: number): string {
  if (mins < 1) return "不到 1 分鐘";
  if (mins < 60) return `${mins} 分鐘`;
  if (mins < 1440) return `${Math.floor(mins / 60)} 小時${mins % 60 ? ` ${mins % 60} 分` : ""}`;
  return `${Math.floor(mins / 1440)} 天${Math.floor((mins % 1440) / 60) ? ` ${Math.floor((mins % 1440) / 60)} 小時` : ""}`;
}
