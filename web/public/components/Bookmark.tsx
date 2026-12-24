// 收藏按鈕。沒登入存在這個瀏覽器，登入後存在帳戶（見 lib/bookmarks.ts）
import { useState } from "react";
import { useBookmark, useLinkBookmark, useMemeBookmark } from "@/lib/bookmarks";

type Props = { id: number; className?: string };

export default function Bookmark(p: Props) {
  return <Button {...p} {...useBookmark(p.id)} what="收藏這篇" />;
}
/** 收藏梗圖（id 是梗圖頁編號） */
export function MemeBookmark(p: Props) {
  return <Button {...p} {...useMemeBookmark(p.id)} what="收藏這張梗圖" />;
}
/** 收藏連結（id 是連結編號） */
export function LinkBookmark(p: Props) {
  return <Button {...p} {...useLinkBookmark(p.id)} what="收藏這個連結" />;
}

function Button({ className, show, on, toggle, what }: Props & ReturnType<typeof useBookmark> & { what: string }) {
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState("");
  if (!show) return null;
  return (
    <button type="button" className={`bm${on ? " on" : ""}${className ? " " + className : ""}`} aria-pressed={on} disabled={busy}
            title={err || (on ? "取消收藏" : what)} aria-label={on ? "取消收藏" : what}
            onClick={async (e) => {
              e.preventDefault(); e.stopPropagation();
              setBusy(true); setErr("");
              try { await toggle(); } catch (x: any) { setErr(x.message); alert(x.message); } finally { setBusy(false); }
            }}>
      <svg width="20" height="20" viewBox="0 0 24 24" fill={on ? "currentColor" : "none"} stroke="currentColor" strokeWidth="2" strokeLinejoin="round" aria-hidden="true">
        <path d="M6 3h12a1 1 0 0 1 1 1v17l-7-4.5L5 21V4a1 1 0 0 1 1-1z" />
      </svg>
      <span>{on ? "已收藏" : "收藏"}</span>
    </button>
  );
}
