// 轉貼排行的共用元件：連結預覽圖、貼它的文章列表、點卡片跳出來的視窗。
import Link from "next/link";
import { useEffect, useRef, useState } from "react";
import { LinkBookmark } from "./Bookmark";
import { openLightbox } from "./Lightbox";
import { articleHref, fmtShort, hostOf, linkHref, num, titleOf } from "@/lib/format";
import type { SharedArticle, SharedLink } from "@/lib/types";

export const linkSite = (l: Pick<SharedLink, "site" | "url">) => l.site || hostOf(l.url).replace(/^www\./, "");
/** 連到外面的網站：不帶來源、不替它背書 */
export const OUT_REL = "noopener noreferrer nofollow ugc";

/** 預覽圖；讀不到就不顯示（回傳 null，外層照沒有圖排版） */
export function LinkImage({ l, eager, className }: { l: SharedLink; eager?: boolean; className?: string }) {
  const [bad, setBad] = useState(false);
  const image = useRef<HTMLImageElement>(null);
  // 圖在 React 接手前就載入失敗的話收不到 onError：接手後補看一次
  useEffect(() => { const img = image.current; setBad(Boolean(img?.complete && !img.naturalWidth)); }, [l.img]);
  if (!l.img || bad) return null;
  return (
    // eslint-disable-next-line @next/next/no-img-element
    <img ref={image} className={className} src={l.img} alt="" loading={eager ? undefined : "lazy"} width={l.w ?? undefined} height={l.h ?? undefined}
         referrerPolicy={l.ext ? "no-referrer" : undefined} onError={() => setBad(true)} />
  );
}

/** 可以點開全螢幕看的預覽圖（視窗、連結頁用）。before：開檢視之前要做的事；after：關掉檢視之後 */
export function LinkZoom({ l, className, before, after }: { l: SharedLink; className?: string; before?: () => void; after?: () => void }) {
  const open = () => {
    if (!l.img) return;
    before?.();
    openLightbox([{ src: l.img, href: l.img, noReferrer: true }], 0, after);
  };
  return (
    // 圖讀不到時 LinkImage 不畫東西，按鈕也跟著不見（:empty）
    <button type="button" className="lk-zoom" onClick={open} aria-label="放大圖片" title="放大圖片"><LinkImage l={l} eager className={className} /></button>
  );
}

/** 貼了這個連結的文章：標題、看板、推／噓／→、時間 */
export function LinkArticles({ articles }: { articles: SharedArticle[] }) {
  return (
    <ul className="lk-arts">
      {articles.map((a) => (
        <li key={`${a.board}/${a.ptt_id}`}>
          <Link href={articleHref(a.board, a.ptt_id)} prefetch={false}>{titleOf(a.title)}</Link>
          <span className="lk-meta">
            <span className="muted">{a.board_title || a.board}</span>
            <span className="up">推 {num(a.up)}</span>
            <span className="down">噓 {num(a.down)}</span>
            <span className="muted">→ {num(a.arrow)}</span>
            <span className="muted">{fmtShort(a.posted_ts)}</span>
          </span>
        </li>
      ))}
    </ul>
  );
}

/** 點卡片先看這個視窗（和梗圖牆一樣），要去原始網站再按按鈕。Esc、點外面、✕ 都能關。
 *  點圖是全螢幕檢視：<dialog> 在最上層，檢視器蓋不過它，所以先把視窗收起來，關掉檢視再開回來 */
export default function LinkDialog({ l, onClose }: { l: SharedLink; onClose: () => void }) {
  const dlg = useRef<HTMLDialogElement>(null);
  const zooming = useRef(false);
  useEffect(() => { const d = dlg.current; if (d && !d.open) d.showModal(); }, []);
  return (
    <dialog ref={dlg} className="meme-dlg lk-dlg" aria-label="連結與討論它的文章" onClose={() => { if (!zooming.current) onClose(); }}
            onClick={(e) => { if (e.target === e.currentTarget) dlg.current?.close(); }}>
      <div className="lk-box">
        <div className="meme-head">
          <span className="lk-site">{linkSite(l)}</span>
          <button type="button" className="meme-close" onClick={() => dlg.current?.close()} aria-label="關閉" autoFocus>✕</button>
        </div>
        <LinkZoom l={l} className="lk-dlg-img"
                  before={() => { zooming.current = true; dlg.current?.close(); }}
                  after={() => {
                    // 晚一點再開：用 Esc 關檢視時，同一下 Esc 還沒處理完，馬上開回來會被它順手關掉
                    setTimeout(() => { zooming.current = false; const d = dlg.current; if (d && !d.open) d.showModal(); }, 0);
                  }} />
        <strong className="lk-dlg-title">{l.title}</strong>
        {l.description && <p className="lk-dlg-desc">{l.description}</p>}
        <div className="lk-acts">
          <a className="btn primary lk-out" href={l.url} target="_blank" rel={OUT_REL}>前往原始連結 ↗</a>
          <Link href={linkHref(l.id)} prefetch={false} className="meme-go">{l.n > l.articles.length ? `看全部 ${num(l.n)} 篇 ›` : "連結頁 ›"}</Link>
          <LinkBookmark id={l.id} />
        </div>
        <div className="muted lk-dlg-sum">{num(l.n)} 篇文章貼了這個連結{l.boards > 1 ? `・${l.boards} 個看板` : ""}</div>
        <LinkArticles articles={l.articles} />
      </div>
    </dialog>
  );
}
