// 圖片放大檢視：點圖片在本頁放大，不離開 PinTT。
// - 放大鏡按鈕／滾輪放大縮小；滑鼠點一下放大、再點一下還原；手機點兩下切換；放大後可拖曳移動
// - 多張圖可左右切換（鍵盤 ← →），Esc 關閉
// - 「原圖」連到圖床頁面（新分頁）
// 用法：openLightbox([{ src, href }], index)；<LightboxHost /> 放在 Layout 裡（全站一個）。
import { useCallback, useEffect, useRef, useState } from "react";

export type LbImage = { src: string; href: string };
type Req = { images: LbImage[]; index: number };

let listener: ((r: Req) => void) | null = null;
export function openLightbox(images: LbImage[], index = 0) {
  if (images.length) listener?.({ images, index: Math.max(0, Math.min(index, images.length - 1)) });
}

const MIN = 1, MAX = 6;
const clamp = (v: number, a: number, b: number) => Math.min(b, Math.max(a, v));

export default function LightboxHost() {
  const [req, setReq] = useState<Req | null>(null);
  const [i, setI] = useState(0);
  const [z, setZ] = useState(1);
  const [pos, setPos] = useState({ x: 0, y: 0 });
  const drag = useRef<{ x: number; y: number; px: number; py: number; moved: boolean } | null>(null);
  const lastTap = useRef(0);
  const ptype = useRef("mouse");
  const moved = useRef(false);
  const closeBtn = useRef<HTMLButtonElement>(null);
  const opener = useRef<Element | null>(null);

  useEffect(() => {
    listener = (r) => { opener.current = document.activeElement; setReq(r); setI(r.index); };
    return () => { listener = null; };
  }, []);
  const reset = () => { setZ(1); setPos({ x: 0, y: 0 }); };
  const close = useCallback(() => {
    setReq(null); reset();
    (opener.current as HTMLElement | null)?.focus?.();
  }, []);
  const n = req?.images.length ?? 0;
  const go = useCallback((d: number) => { if (n > 1) { setI((v) => (v + d + n) % n); reset(); } }, [n]);
  const zoomTo = (nz: number, cx = 0, cy = 0) => {
    const next = clamp(nz, MIN, MAX);
    // 以 (cx, cy)（相對畫面中心）為中心縮放
    setPos((p) => (next === 1 ? { x: 0, y: 0 } : { x: cx - ((cx - p.x) * next) / z, y: cy - ((cy - p.y) * next) / z }));
    setZ(next);
  };

  useEffect(() => {
    if (!req) return;
    closeBtn.current?.focus();
    const prev = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") close();
      else if (e.key === "ArrowLeft") go(-1);
      else if (e.key === "ArrowRight") go(1);
      else if (e.key === "+" || e.key === "=") setZ((v) => clamp(v * 1.5, MIN, MAX));
      else if (e.key === "-") { setZ((v) => { const nv = clamp(v / 1.5, MIN, MAX); if (nv === 1) setPos({ x: 0, y: 0 }); return nv; }); }
    };
    window.addEventListener("keydown", onKey);
    return () => { window.removeEventListener("keydown", onKey); document.body.style.overflow = prev; };
  }, [req, close, go]);

  if (!req) return null;
  const img = req.images[i];
  const center = (e: { clientX: number; clientY: number }) => ({ cx: e.clientX - window.innerWidth / 2, cy: e.clientY - window.innerHeight / 2 });

  return (
    <div className="lb" role="dialog" aria-modal="true" aria-label="圖片檢視"
         onClick={(e) => { if (e.target === e.currentTarget) close(); }}
         onWheel={(e) => { const { cx, cy } = center(e); zoomTo(z * (e.deltaY < 0 ? 1.2 : 1 / 1.2), cx, cy); }}>
      <div className="lb-bar">
        {n > 1 && <span className="lb-count">{i + 1} / {n}</span>}
        <span className="sp" />
        <button type="button" onClick={() => zoomTo(z * 1.5)} disabled={z >= MAX} aria-label="放大" title="放大">
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true"><circle cx="11" cy="11" r="7" /><path d="m20 20-3.5-3.5M8 11h6M11 8v6" /></svg>
        </button>
        <button type="button" onClick={() => zoomTo(z / 1.5)} disabled={z <= MIN} aria-label="縮小" title="縮小">
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true"><circle cx="11" cy="11" r="7" /><path d="m20 20-3.5-3.5M8 11h6" /></svg>
        </button>
        <span className="lb-zoom">{Math.round(z * 100)}%</span>
        <a href={img.href} target="_blank" rel="noopener noreferrer nofollow ugc" title="在圖床開啟原圖">原圖 ↗</a>
        <button type="button" ref={closeBtn} onClick={close} aria-label="關閉" title="關閉（Esc）">
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" aria-hidden="true"><path d="M6 6l12 12M18 6 6 18" /></svg>
        </button>
      </div>
      {/* eslint-disable-next-line @next/next/no-img-element */}
      <img key={img.src} src={img.src} alt="" referrerPolicy="no-referrer" draggable={false}
           className={z > 1 ? "zoomed" : ""}
           style={{ transform: `translate(${pos.x}px, ${pos.y}px) scale(${z})` }}
           onPointerDown={(e) => {
             ptype.current = e.pointerType;
             const now = Date.now();
             if (e.pointerType !== "mouse" && now - lastTap.current < 300) {
               const { cx, cy } = center(e); zoomTo(z > 1 ? 1 : 2.5, cx, cy); lastTap.current = 0; return;
             }
             lastTap.current = now;
             if (z === 1) return;
             (e.target as HTMLElement).setPointerCapture(e.pointerId);
             drag.current = { x: e.clientX, y: e.clientY, px: pos.x, py: pos.y, moved: false };
           }}
           onPointerMove={(e) => {
             const d = drag.current;
             if (!d) return;
             d.moved = true;
             setPos({ x: d.px + e.clientX - d.x, y: d.py + e.clientY - d.y });
           }}
           onPointerUp={() => { moved.current = !!drag.current?.moved; drag.current = null; }}
           onClick={(e) => {
             if (ptype.current !== "mouse") return;
             if (z === 1) { const { cx, cy } = center(e); zoomTo(2.5, cx, cy); }
             else if (!drag.current?.moved && !moved.current) reset();
             moved.current = false;
           }} />
      {n > 1 && (
        <>
          <button type="button" className="lb-nav prev" onClick={() => go(-1)} aria-label="上一張">‹</button>
          <button type="button" className="lb-nav next" onClick={() => go(1)} aria-label="下一張">›</button>
        </>
      )}
    </div>
  );
}
