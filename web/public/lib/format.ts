const TZ = "Asia/Taipei";

export function fmtTime(iso: string) {
  return new Date(iso).toLocaleString("zh-TW", { timeZone: TZ, hour12: false, month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit" });
}

/** 今天的文章只顯示時間，其他顯示日期 */
export function fmtShort(iso: string) {
  const d = new Date(iso);
  const day = (x: Date) => x.toLocaleDateString("zh-TW", { timeZone: TZ });
  const time = d.toLocaleTimeString("zh-TW", { timeZone: TZ, hour12: false, hour: "2-digit", minute: "2-digit" });
  return day(d) === day(new Date()) ? `今天 ${time}` : fmtTime(iso);
}

export const num = (n: number) => n.toLocaleString("en-US");

/** 原圖網址 → 可直接當 <img> 的網址（imgur 頁面網址轉成圖片網址；其他照用） */
export function directImage(url: string): string | null {
  try {
    const u = new URL(url);
    if (u.protocol !== "https:" && u.protocol !== "http:") return null;
    if (u.hostname === "imgur.com" || u.hostname === "m.imgur.com") {
      const id = u.pathname.split("/").filter(Boolean).pop();
      if (id && /^[A-Za-z0-9]{5,8}$/.test(id)) return `https://i.imgur.com/${id}.jpg`;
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
    if (host === "youtu.be") id = u.pathname.split("/")[1] ?? null;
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

export function hostOf(url: string) {
  try {
    return new URL(url).hostname;
  } catch {
    return "";
  }
}

export const articleHref = (board: string, pid: string) => `/a/${board}/${pid}`;

/** 文章標題；PTT 上有些文章沒有標題，空白時顯示替代文字（不然連結沒有可點的地方） */
export const titleOf = (t: string | null | undefined) => (t ?? "").trim() || "（無標題文章）";
