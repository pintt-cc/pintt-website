// 會員收藏：整頁共用一份已收藏的 id（只抓一次）。沒登入時 ids 為 null，收藏按鈕就不顯示。
import { useEffect, useState } from "react";
import { m } from "./member";

let ids: Set<number> | null | undefined; // undefined = 還沒抓
let loading: Promise<void> | null = null;
const subs = new Set<() => void>();
const emit = () => subs.forEach((f) => f());

function load() {
  if (ids !== undefined || loading) return;
  loading = m<{ ids: number[] }>("GET", "/bookmarks/ids")
    .then((r) => { ids = new Set(r.ids); })
    .catch(() => { ids = null; })
    .finally(() => { loading = null; emit(); });
}

export function useBookmark(id: number): { show: boolean; on: boolean; toggle: () => Promise<void> } {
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
    await m(on ? "DELETE" : "PUT", `/bookmarks/${id}`);
    if (on) ids.delete(id); else ids.add(id);
    emit();
  };
  return { show: !!ids, on, toggle };
}
