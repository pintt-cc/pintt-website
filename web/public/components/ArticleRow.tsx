// 文章列表的一列（看板的「全部文章」、搜尋結果共用）
import Link from "next/link";
import { useEffect, useRef, useState } from "react";
import { openLightbox, type LbImage } from "./Lightbox";
import { articleHref, directImage, fmtTime, imgReferrer, num, resolveRowThumb, titleOf } from "@/lib/format";

export type Row = {
  id: number; board?: string; board_title?: string; ptt_id: string; title: string | null; author: string; posted_ts: string;
  hot: boolean; net: number; up: number; down: number; arrow: number; category?: string; deleted_on_ptt: boolean;
  /** 約 3 行智慧內文預覽（已跳過各板模板與引文） */
  excerpt?: string | null;
  /** 右側單張縮圖與備援網址 */
  thumb?: string | null;
  thumb_fb?: string | null;
  preview_thumb?: string | null;
  /** 縮圖長寬比（寬／高）；不知道就先當方形 */
  thumb_ratio?: number | null;
  /** 點縮圖放大時的全部圖片；沒給就只放大縮圖那一張 */
  gallery?: LbImage[];
  /** 搜尋內文／推文時，符合的那段內文（kind: "body"）或那則推文 */
  hit?: { kind?: "body"; tag?: string; user?: string | null; content: string | null };
};

const CATEGORY: Record<string, string> = {
  del_expired: "已被 PTT 過期清除",
  del_self: "作者已刪除",
  del_mod: "板主已刪除",
  del_unknown: "已消失",
};

// 歷史紀錄的列表快照被淘汰或 Next 因文章 404 重新載入時，完整的會員列會比較晚出現。
// 只記被點的列與視窗偏移，不把會員文章內容寫進瀏覽器儲存。
function rowPath() {
  // 搜尋詞不寫入 sessionStorage，站內返回由 history key 區分。
  return location.pathname === "/search" ? location.pathname : location.pathname + location.search;
}

function rememberRow(id: number, el: HTMLElement) {
  restoredEntry = undefined;
  try {
    const raw = sessionStorage.getItem("pintt-row-anchors");
    const saved: RowAnchor[] = raw ? JSON.parse(raw) : [];
    const entry = history.state?.key;
    const row = { entry, id, y: el.getBoundingClientRect().top, path: rowPath() };
    sessionStorage.setItem("pintt-row-anchors", JSON.stringify([...saved.filter(r => r.entry !== entry).slice(-79), row]));
  } catch { /* 瀏覽器不提供儲存空間時沿用 Next 的捲動還原 */ }
}

type RowAnchor = { entry: string; id: number; y: number; path: string };
let backTo = typeof window !== "undefined" &&
  (performance.getEntriesByType("navigation")[0] as PerformanceNavigationTiming | undefined)?.type === "back_forward"
  ? rowPath() : null;
let restoredEntry: string | undefined;

/** 在會員清單到齊後才補回捲動位置；一般 push 會有新鍵，重新整理也不套用。 */
export function useRowAnchor(items: Row[] | undefined) {
  useEffect(() => {
    const entry = history.state?.key;
    if (!items?.length || !entry || restoredEntry === entry) return;
    const path = rowPath();
    try {
      const saved: RowAnchor[] = JSON.parse(sessionStorage.getItem("pintt-row-anchors") || "[]");
      const anchor = saved.slice().reverse().find(r => r.path === path && (r.entry === entry || (backTo === path && !restoredEntry)));
      if (!anchor || !items.some(r => r.id === anchor.id)) return;
      const frame = requestAnimationFrame(() => {
        const row = document.querySelector<HTMLElement>(`[data-row-id="${anchor.id}"]`);
        if (!row || history.state?.key !== entry) return;
        backTo = null;
        restoredEntry = entry;
        const dy = row.getBoundingClientRect().top - anchor.y;
        if (Math.abs(dy) > 1) window.scrollBy(0, dy);
      });
      return () => cancelAnimationFrame(frame);
    } catch { /* 隱私模式 */ }
  }, [items]);
}

/** board、boardTitle：這一列的看板（資料裡沒帶看板名稱時用） */
export default function ArticleRow({ r, board, boardTitle }: { r: Row; board: string; boardTitle?: string }) {
  const title = r.board_title ?? boardTitle ?? board;
  const total = r.up + r.down + r.arrow || 1;
  const cat = r.category ? CATEGORY[r.category] : undefined;
  const preview = r.preview_thumb ?? null;
  const resolve = (url?: string | null) => (url && url === preview ? preview : resolveRowThumb(url));
  const cands = [resolve(r.thumb), resolve(r.thumb_fb), preview].filter((x, i, a): x is string => !!x && a.indexOf(x) === i);
  const [tIdx, setTIdx] = useState(0);
  const imgRef = useRef<HTMLImageElement>(null);
  useEffect(() => {
    setTIdx(0);
  }, [r.id]);
  useEffect(() => {
    const el = imgRef.current;
    if (el && el.complete && el.naturalWidth === 0) setTIdx((n) => n + 1);
  }, [tIdx]);
  const thumbSrc = cands[tIdx] ?? null;
  // 圖片載入、改用備援或載入失敗都保留相同的版面；未知比例用方形。
  const ar = Math.min(1.8, Math.max(0.7, r.thumb_ratio || 1));
  const thumbStyle = { "--ar": String(ar) } as React.CSSProperties;
  const enlarge = () => {
    if (r.gallery?.length) return openLightbox(r.gallery);
    // 沒有圖片清單（會員列表、搜尋）：優先放大原圖，沒有原圖網址才放大縮圖本身
    const orig = [r.thumb, r.thumb_fb].find((u) => u && !u.startsWith("/") && directImage(u));
    if (orig) openLightbox([{ src: directImage(orig)!, href: orig }]);
    else if (thumbSrc) openLightbox([{ src: thumbSrc, href: thumbSrc, noReferrer: true }]);
  };
  // 標題連結的點擊範圍撐滿整列（CSS .mlink::after）；看板標籤與縮圖疊在上面，有自己的動作
  return (
    <article className="mrow" data-row-id={r.id}>
      <span className="mmain">
        <span className="mtitle">
          <Link href={`/b/${encodeURIComponent(board)}/all`} className="chip" title={`${title}板全部文章`}>{title}</Link>{" "}
          <Link href={articleHref(board, r.ptt_id)} className="mlink"
                onClick={e => { if (!e.ctrlKey && !e.metaKey && !e.shiftKey && !e.altKey) rememberRow(r.id, e.currentTarget.closest<HTMLElement>(".mrow")!); }}>{titleOf(r.title)}</Link>
          {r.hot && <span className="mtag hot">爆 {num(r.net)}</span>}
        </span>
        {/* 作者、時間 與 推噓箭頭＋紅綠條 同一行 */}
        <span className="mline">
          <span className="mmeta">
            <span>{r.author} · {fmtTime(r.posted_ts)}</span>
            {cat && <span className={"mtag" + (r.category!.startsWith("del") ? " del" : "")}>{cat}</span>}
          </span>
          <span className="counts-bar">
            <span className="counts">
              <span className="up">推 {num(r.up)}</span>
              <span className="down">噓 {num(r.down)}</span>
              <span className="muted">→ {num(r.arrow)}</span>
            </span>
            <span className="ratio" aria-hidden="true">
              <span className="u" style={{ width: `${(100 * r.up) / total}%` }} />
              <span className="d" style={{ width: `${(100 * r.down) / total}%` }} />
            </span>
          </span>
        </span>
        {r.hit
          ? (r.hit.kind === "body"
              ? <span className="mhit"><span className="mhit-k">內文</span>{r.hit.content}</span>
              : <span className="mhit"><span className={r.hit.tag === "推" ? "up" : "down"}>{r.hit.tag}</span>{r.hit.user}：{r.hit.content}</span>)
          : (r.excerpt && <span className="excerpt">{r.excerpt}</span>)}
      </span>
      {thumbSrc ? (
        <button type="button" className="img-btn mthumb-btn" onClick={enlarge} aria-label={`放大圖片：${titleOf(r.title)}`}>
          <img ref={imgRef} className="mthumb" src={thumbSrc} alt="" loading="lazy" decoding="async"
               style={thumbStyle}
               referrerPolicy={thumbSrc === preview ? "no-referrer" : imgReferrer(thumbSrc)} onError={() => setTIdx((n) => n + 1)} />
        </button>
      ) : cands.length > 0 ? (
        <span aria-hidden="true" className="mthumb" style={{ ...thumbStyle, visibility: "hidden" }} />
      ) : null}
    </article>
  );
}
