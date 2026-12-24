// 收藏（文章、梗圖、連結）。不用登入也能收藏：
// - 沒登入：存在這個瀏覽器（localStorage，一個有版本的鍵），每一種最多 LOCAL_LIMIT 筆。
// - 有登入：存在帳戶（多裝置同步）。瀏覽器裡原本有收藏的話，登入後第一次用到時匯進帳戶，成功才清掉瀏覽器那一份。
// 整頁每一種共用一份已收藏的編號（只抓一次）。暫時抓不到（網路、5xx）時保持「還沒抓」，下一個收藏按鈕出現時再試。
import { useEffect, useState } from "react";
import { forgetListeners, loadMe, m } from "./member";

export type Kind = "articles" | "memes" | "links";
const KINDS: Kind[] = ["articles", "memes", "links"];
const PATH: Record<Kind, string> = { articles: "/bookmarks", memes: "/meme-bookmarks", links: "/link-bookmarks" };
const KEY = "pintt.bookmarks.v1";
export const LOCAL_LIMIT = 500;

/** [編號, 收藏時間（毫秒）]，新的在前 */
type Saved = [number, number];
type Local = Record<Kind, Saved[]>;
const empty = (): Local => ({ articles: [], memes: [], links: [] });

function readLocal(): Local {
  const v = empty();
  try {
    const raw = JSON.parse(window.localStorage.getItem(KEY) ?? "null");
    for (const k of KINDS) {
      if (!Array.isArray(raw?.[k])) continue;
      const seen = new Set<number>();
      for (const x of raw[k]) {
        if (!Array.isArray(x) || !Number.isSafeInteger(x[0]) || x[0] < 1 || seen.has(x[0])) continue;
        seen.add(x[0]);
        v[k].push([x[0], Number.isFinite(x[1]) ? x[1] : 0]);
        if (v[k].length >= LOCAL_LIMIT) break;
      }
    }
  } catch { /* 讀不到（無痕模式、停用網站資料、內容壞了）：當成沒有 */ }
  return v;
}
function writeLocal(v: Local): boolean {
  try {
    if (KINDS.every((k) => v[k].length === 0)) window.localStorage.removeItem(KEY);
    else window.localStorage.setItem(KEY, JSON.stringify(v));
    return true;
  } catch { return false; }
}

/** 存在這個瀏覽器的收藏（沒登入時的清單），新的在前 */
export function localBookmarks(kind: Kind): { id: number; saved_at: string }[] {
  return readLocal()[kind].map(([id, at]) => ({ id, saved_at: new Date(at).toISOString() }));
}

let importing: Promise<void> | null = null;
/** 把瀏覽器裡的收藏匯進帳戶（已登入時呼叫）。成功才清掉瀏覽器那一份；失敗就留著，下次再試 */
function importLocal(): Promise<void> {
  if (importing) return importing;
  const v = readLocal();
  if (KINDS.every((k) => v[k].length === 0)) return Promise.resolve();
  // 舊的先進去：帳戶裡的順序才和原本一樣
  const ids = (k: Kind) => [...v[k]].sort((a, b) => a[1] - b[1]).map((x) => x[0]);
  importing = m("POST", "/bookmarks/import", { articles: ids("articles"), memes: ids("memes"), links: ids("links") })
    .then(() => { writeLocal(empty()); })
    .catch(() => { /* 留著 */ })
    .finally(() => { importing = null; });
  return importing;
}

let mode: "member" | "local" | undefined;
let starting: Promise<void> | null = null;
/** 先確定有沒有登入（和頁首共用同一個 /me）；有登入就先把瀏覽器裡的匯進去 */
function start(): Promise<void> {
  if (mode) return Promise.resolve();
  starting ??= loadMe()
    .then(async (me) => {
      if (me) { await importLocal(); mode = "member"; } else mode = "local";
    })
    .finally(() => { starting = null; });
  return starting;
}
/** 收藏現在存在哪裡：帳戶（member）或這個瀏覽器（local） */
export async function bookmarkMode(): Promise<"member" | "local"> {
  await start();
  return mode ?? "local";
}

type Hook = { show: boolean; on: boolean; toggle: () => Promise<void> };
const resets: (() => void)[] = [];

function store(kind: Kind) {
  let ids: Set<number> | undefined; // undefined = 還沒抓
  let loading: Promise<void> | null = null;
  const subs = new Set<() => void>();
  const emit = () => subs.forEach((f) => f());

  function load() {
    if (ids !== undefined || loading) return;
    loading = start()
      .then(async () => {
        ids = mode === "member" ? new Set((await m<{ ids: number[] }>("GET", `${PATH[kind]}/ids`)).ids) : new Set(readLocal()[kind].map((x) => x[0]));
      })
      .catch(() => { /* 還沒抓 */ })
      .finally(() => { loading = null; emit(); });
  }
  // 登入、登出，或別的分頁改了瀏覽器裡的收藏：重新來
  resets.push(() => { ids = undefined; if (subs.size) load(); else emit(); });

  async function set(id: number, on: boolean) {
    if (mode === "member") await m(on ? "PUT" : "DELETE", `${PATH[kind]}/${id}`);
    else {
      const v = readLocal();
      const had = v[kind].some((x) => x[0] === id);
      if (on && !had) {
        if (v[kind].length >= LOCAL_LIMIT) throw new Error(`這個瀏覽器最多收藏 ${LOCAL_LIMIT} 筆，登入後可以收藏更多`);
        v[kind].unshift([id, Date.now()]);
      } else if (!on) v[kind] = v[kind].filter((x) => x[0] !== id);
      if (!writeLocal(v)) throw new Error("這個瀏覽器存不了收藏（可能是無痕模式或停用了網站資料），登入後就能收藏");
    }
    if (on) ids?.add(id); else ids?.delete(id);
    emit();
  }

  function use(id: number): Hook {
    const [, tick] = useState(0);
    useEffect(() => {
      const f = () => tick((n) => n + 1);
      subs.add(f);
      load();
      return () => { subs.delete(f); };
    }, []);
    const on = !!ids?.has(id);
    return { show: !!ids, on, toggle: async () => { if (ids) await set(id, !on); } };
  }
  return { use, remove: async (id: number) => { await start(); await set(id, false); } };
}

const stores = { articles: store("articles"), memes: store("memes"), links: store("links") };
const resetAll = () => { mode = undefined; resets.forEach((f) => f()); };
forgetListeners.add(resetAll);
if (typeof window !== "undefined") {
  window.addEventListener("storage", (e) => { if (e.key === KEY && mode === "local") resets.forEach((f) => f()); });
}

export const useBookmark = stores.articles.use;
/** 梗圖：id 是梗圖頁編號 */
export const useMemeBookmark = stores.memes.use;
/** 連結：id 是連結編號（網址上的代號由它換算） */
export const useLinkBookmark = stores.links.use;
/** 從收藏清單移除（清單頁用） */
export const removeBookmark = (kind: Kind, id: number) => stores[kind].remove(id);
