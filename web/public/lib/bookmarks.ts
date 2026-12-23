// 會員收藏（文章、梗圖）：整頁各共用一份已收藏的 id（只抓一次）。沒登入時 ids 為 null，收藏按鈕就不顯示。
// 暫時抓不到（網路、5xx）時保持「還沒抓」，下一個收藏按鈕出現時會再試，不會整個分頁都沒有按鈕。
import { useEffect, useState } from "react";
import { m, MemberError } from "./member";

function store(path: string) {
  let ids: Set<number> | null | undefined; // undefined = 還沒抓
  let loading: Promise<void> | null = null;
  const subs = new Set<() => void>();
  const emit = () => subs.forEach((f) => f());

  function load() {
    if (ids !== undefined || loading) return;
    loading = m<{ ids: number[] }>("GET", `${path}/ids`)
      .then((r) => { ids = new Set(r.ids); })
      .catch((e) => { if (e instanceof MemberError && e.status === 401) ids = null; })
      .finally(() => { loading = null; emit(); });
  }

  return function useStore(id: number): { show: boolean; on: boolean; toggle: () => Promise<void> } {
    const [, tick] = useState(0);
    useEffect(() => {
      const f = () => tick((n) => n + 1);
      subs.add(f);
      load();
      return () => { subs.delete(f); };
    }, []);
    const on = !!ids?.has(id);
    const toggle = async () => {
      if (!ids) return;
      await m(on ? "DELETE" : "PUT", `${path}/${id}`);
      if (on) ids.delete(id); else ids.add(id);
      emit();
    };
    return { show: !!ids, on, toggle };
  };
}

export const useBookmark = store("/bookmarks");
/** 梗圖：id 是梗圖頁編號 */
export const useMemeBookmark = store("/meme-bookmarks");
