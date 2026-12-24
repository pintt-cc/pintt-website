// 梗圖的共用元件：縮圖格、檢視視窗（左邊圖、右邊出處）、檢舉、使用紀錄。
// 檢視視窗由 Lightbox 開：全站任何一張有梗圖頁的圖，放大時都是這個樣子；再點圖就是一般的放大檢視。
import Link from "next/link";
import { useEffect, useRef, useState, type MouseEvent } from "react";
import { MemeBookmark } from "./Bookmark";
import { articleHref, directImage, fmtShort, imageCandidates, imgReferrer, memeHref, num, thumbImage, titleOf } from "@/lib/format";
import type { Meme, MemeUse } from "@/lib/types";

const REASONS: [string, string][] = [["sexual", "色情或裸露"], ["privacy", "個人隱私"], ["copyright", "著作權"], ["other", "其他"]];

export const memeTitle = (m: Pick<Meme, "title">) => m.title || "PTT 梗圖";
/** 圖片的替代文字：標題加圖上的字（標題就是那句字的時候不重複） */
export const memeAlt = (m: Meme) => [memeTitle(m), m.text && !m.text.includes(m.title) ? m.text : m.description].filter(Boolean).join("：").slice(0, 160);

/** 依序試：本站縮圖 → 圖床的縮小版 → 原圖 */
function smallSources(m: Meme): string[] {
  return [...new Set([m.thumb, m.animated ? null : thumbImage(m.url, "l"), ...imageCandidates(m.url)].filter((x): x is string => !!x))];
}
/** 原圖在前（動圖才會動），都讀不到才用本站縮圖 */
export function fullSources(m: Meme): string[] {
  return [...new Set([...imageCandidates(m.url), ...(m.thumb ? [m.thumb] : [])])];
}

export function MemeTile({ m, onOpen }: { m: Meme; onOpen?: () => void }) {
  const srcs = smallSources(m);
  const [i, setI] = useState(0);
  const ref = useRef<HTMLImageElement>(null);
  // 伺服器端先排好的圖可能在接上事件之前就載入失敗
  useEffect(() => { const n = ref.current; if (n && n.complete && n.naturalWidth === 0 && n.currentSrc) setI((v) => v + 1); }, []);
  // 動圖：先放靜態縮圖，快捲到的時候才換成原圖（會動）。原圖先在背景載好再換，讀不到就留著縮圖。
  // 使用者要求減少動態效果、或開了省流量模式時不換。
  const [live, setLive] = useState<string | null>(null);
  useEffect(() => {
    // 觀察整格（外層的連結）：裡面的圖讀不到換來源時會換成另一個元素
    const el = ref.current?.parentElement;
    if (!m.animated || !el || typeof IntersectionObserver === "undefined") return;
    if (window.matchMedia?.("(prefers-reduced-motion: reduce)").matches || (navigator as { connection?: { saveData?: boolean } }).connection?.saveData) return;
    const full = imageCandidates(m.url);
    let stop = false;
    const tryLoad = (k: number) => {
      if (stop || k >= full.length) return;
      const im = new Image();
      im.referrerPolicy = imgReferrer(full[k]);
      im.onload = () => { if (!stop) setLive(full[k]); };
      im.onerror = () => tryLoad(k + 1);
      im.src = full[k];
    };
    const io = new IntersectionObserver((es) => {
      if (!es.some((e) => e.isIntersecting)) return;
      io.disconnect();
      tryLoad(0);
    }, { rootMargin: "300px 0px" });
    io.observe(el);
    return () => { stop = true; io.disconnect(); };
  }, [m.animated, m.url]);
  const ratio = Math.min(1.8, Math.max(0.45, m.height / Math.max(1, m.width)));
  const click = (e: MouseEvent) => {
    if (!onOpen || e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    onOpen();
  };
  return (
    <Link href={memeHref(m.page)} prefetch={false} className="meme" style={{ gridRowEnd: `span ${Math.round(ratio * 40) + 2}` }} onClick={click} title={m.title || undefined}>
      {live ? (
        // eslint-disable-next-line @next/next/no-img-element
        <img src={live} alt={memeAlt(m)} decoding="async" referrerPolicy={imgReferrer(live)} data-live="1" onError={() => setLive(null)} />
      ) : i >= srcs.length ? <span className="meme-x">圖床暫時讀不到</span> : (
        // eslint-disable-next-line @next/next/no-img-element
        <img ref={ref} key={srcs[i]} src={srcs[i]} alt={memeAlt(m)} loading="lazy" decoding="async" referrerPolicy={imgReferrer(srcs[i])} onError={() => setI(i + 1)} />
      )}
      <span className="meme-n">{num(m.users)} 人用過</span>
      {m.animated && <span className="meme-gif">GIF</span>}
    </Link>
  );
}

export function MemeUses({ uses }: { uses: MemeUse[] }) {
  return (
    <ul className="meme-uses">
      {uses.map((u) => (
        <li key={`${u.board}/${u.ptt_id}`}>
          <Link href={articleHref(u.board, u.ptt_id)} prefetch={false}><span className="chip">{u.board_title}</span> {titleOf(u.title)}</Link>
          <span className="muted">{u.tag} {u.user}{u.text ? `：${u.text}` : ""}・{fmtShort(u.at)}</span>
        </li>
      ))}
    </ul>
  );
}

export function MemeReport({ id }: { id: string }) {
  const [report, setReport] = useState<"" | "ask" | "busy" | "done" | "fail">("");
  const send = async (reason: string) => {
    setReport("busy");
    try {
      const r = await fetch(`/api/memes/${id}/report`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ reason }) });
      setReport(r.ok ? "done" : "fail");
    } catch { setReport("fail"); }
  };
  return (
    <>
      {report === "" && <button type="button" onClick={() => setReport("ask")}>檢舉這張圖</button>}
      {report === "ask" && <span className="meme-why">原因：{REASONS.map(([k, l]) => <button type="button" key={k} onClick={() => send(k)}>{l}</button>)}</span>}
      <span role="status">{report === "busy" ? "送出中…" : report === "done" ? "已收到，我們會盡快處理。" : report === "fail" ? "送出失敗，請稍後再試。" : ""}</span>
    </>
  );
}

type DialogProps = {
  page: number;
  /** 牆上已經有資料的就不用再抓 */
  data?: Meme;
  /** 打開它的那張圖：資料還沒到之前先顯示 */
  src: string; href: string; noReferrer?: boolean;
  count?: string;
  onPrev?: () => void; onNext?: () => void;
  onZoom: (src: string, href: string) => void;
  onClose: () => void;
};

export default function MemeDialog({ page, data, src, href, noReferrer, count, onPrev, onNext, onZoom, onClose }: DialogProps) {
  const dlg = useRef<HTMLDialogElement>(null);
  const [m, setM] = useState<Meme | null>(data ?? null);
  const [failed, setFailed] = useState(false);
  const [i, setI] = useState(0);
  const srcs = [...new Set([src, ...(m ? fullSources(m) : [])])];
  useEffect(() => { const d = dlg.current; if (d && !d.open) d.showModal(); }, []);
  useEffect(() => {
    if (data) return;
    const c = new AbortController();
    const get = async (id: number): Promise<Meme> => {
      const r = await fetch(`/api/app/memes/${id}`, { signal: c.signal });
      if (!r.ok) throw new Error();
      const d = await r.json();
      // 剛好被併進別組
      return d.moved ? get(d.moved) : d.meme;
    };
    get(page).then(setM).catch(() => { if (!c.signal.aborted) setFailed(true); });
    return () => c.abort();
  }, [page, data]);
  const now = srcs[i];
  return (
    <dialog ref={dlg} className="meme-dlg" aria-label="梗圖出處" onClose={onClose} onClick={(e) => { if (e.target === e.currentTarget) dlg.current?.close(); }}>
      <div className="meme-box">
        <div className="meme-pic">
          {now
            ? <button type="button" aria-label="放大圖片" onClick={() => onZoom(now, href)}>
                {/* eslint-disable-next-line @next/next/no-img-element */}
                <img key={now} src={now} alt={m ? memeAlt(m) : ""} referrerPolicy={noReferrer ? "no-referrer" : imgReferrer(now)} onError={() => setI(i + 1)} />
              </button>
            : <span className="muted">圖床暫時讀不到這張圖</span>}
          {onPrev && <button type="button" className="meme-nav prev" onClick={onPrev} aria-label="上一張">‹</button>}
          {onNext && <button type="button" className="meme-nav next" onClick={onNext} aria-label="下一張">›</button>}
          {count && <span className="meme-n">{count}</span>}
        </div>
        <div className="meme-info">
          <div className="meme-head">
            <strong>{m ? memeTitle(m) : "梗圖"}</strong>
            <button type="button" className="meme-close" onClick={() => dlg.current?.close()} aria-label="關閉" autoFocus>✕</button>
          </div>
          {m && <div className="muted meme-sum">{num(m.users)} 人用過・出現在 {num(m.articles)} 篇文章</div>}
          {m ? <MemeUses uses={m.uses.slice(0, 8)} /> : <p className="muted" role="status">{failed ? "暫時讀不到出處。" : "載入出處中…"}</p>}
          <div className="meme-foot">
            <Link href={memeHref(m?.page ?? page)} prefetch={false} className="meme-go">梗圖頁 ›</Link>
            <MemeBookmark id={m?.page ?? page} />
            <a href={href} target="_blank" rel="noopener noreferrer nofollow ugc">開啟原圖 ↗</a>
            {m && <MemeReport id={m.id} />}
          </div>
        </div>
      </div>
    </dialog>
  );
}

/** 牆上、梗圖頁打開檢視視窗要的資料 */
export const memeLb = (m: Meme) => ({ src: fullSources(m)[0] ?? m.url, href: directImage(m.url) ?? m.url, meme: m.page, data: m });
