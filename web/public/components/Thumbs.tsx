// 文章卡片的預覽圖。點了在本頁放大檢視（可左右切換，放大的是原圖、直接連原圖床）；有些圖床擋外站嵌入（例如回 403），
// 載入失敗的圖自動略過、由後面的圖遞補，全部失敗就整塊不顯示。
// 伺服器端渲染的 <img> 可能在 React 接手前就已失敗（onError 不會觸發），所以掛載時再檢查一次。
// 卡片上的小圖依序用：本站做的縮圖（thumbs，公開首頁近期文章）→ imgur 自己的縮小版 → 原圖。
import { useEffect, useRef, useState } from "react";
import { openLightbox } from "./Lightbox";
import { directImage, hostOf, imgReferrer, thumbImage } from "@/lib/format";

type Extra = { src: string; href: string; site: string | null };

/** eager：列表最上面幾張卡片的第一張圖直接載入（不延遲），讓首頁的最大內容早點畫出來；同一張卡片的其他圖照樣延遲 */
export default function Thumbs({ images, thumbs = [], ratios = [], side = false, count, extra = [], eager = false, title = "" }: { images: string[]; thumbs?: (string | null)[]; ratios?: number[]; side?: boolean; count: number; extra?: Extra[]; eager?: boolean; title?: string }) {
  const [failed, setFailed] = useState<Set<string>>(new Set());
  // 縮小版載入失敗的圖，改用原圖
  const [noThumb, setNoThumb] = useState<Set<string>>(new Set());
  const box = useRef<HTMLDivElement>(null);
  // 各圖的長寬比（載入後才知道，先當 4:3）：同一排高度一致，寬度依長寬比分配（橫圖寬、直圖窄）
  const [ratio, setRatio] = useState<Record<string, number>>({});
  const measure = (u: string, img: HTMLImageElement) => {
    if (!img.naturalWidth || !img.naturalHeight) return;
    const r = Math.min(2.4, Math.max(0.5, img.naturalWidth / img.naturalHeight));
    setRatio((m) => (m[u] === r ? m : { ...m, [u]: r }));
  };
  const fail = (u: string) => setFailed((f) => (f.has(u) ? f : new Set(f).add(u)));
  const broken = (u: string, usedThumb: boolean) =>
    usedThumb ? setNoThumb((t) => (t.has(u) ? t : new Set(t).add(u))) : fail(u);
  useEffect(() => {
    box.current?.querySelectorAll<HTMLImageElement>("img[data-u]").forEach((img) => {
      if (img.complete && img.naturalWidth === 0) broken(img.dataset.u!, img.dataset.thumb === "1");
      else if (img.complete) measure(img.dataset.u!, img);
    });
  }, []);
  // 原圖在前、連結預覽卡片的縮圖接在後面
  const ok = [
    ...images.map((u, i) => ({ u, src: directImage(u), own: thumbs[i] ?? null, label: hostOf(u), image: true, r0: ratios[i] || 0 })),
    ...extra.map((e) => ({ u: e.href, src: e.src as string | null, own: null, label: e.site || hostOf(e.href).replace(/^www\./, ""), image: false, r0: 0 })),
  ].filter((x, i, all) => x.src && !failed.has(x.u) && all.findIndex((y) => y.u === x.u) === i);
  const shown = ok.slice(0, 4);
  if (shown.length === 0) return null;
  const rest = count + extra.length - failed.size - 3;
  return (
    <div className={"thumbs jrow" + (side ? " side" : "")} ref={box} style={side ? ({ "--ar": String(shown.length === 1 ? Math.min(2.4, Math.max(0.5, ratio[shown[0].u] ?? (shown[0].r0 || 0.8))) : 0.8) } as React.CSSProperties) : undefined}>
      {shown.map((x, k) => {
        // 長寬比：載入後量到的 → API 給的（本站備份過的圖）→ 先當 4:3
        const r = ratio[x.u] ?? (x.r0 > 0 ? Math.min(2.4, Math.max(0.5, x.r0)) : 4 / 3);
        // 卡片上用本站縮圖或圖床自己的縮小版（imgur：單張大圖 1024px、小格 640px）；放大檢視仍是原圖
        const thumb = x.image && !noThumb.has(x.u) ? x.own ?? thumbImage(x.u, shown.length === 1 ? "h" : "l") : null;
        const src = thumb ?? x.src!;
        const priority = eager && k === 0 && (x.image || src.startsWith("/api/lp/"));
        return (
          <button type="button" key={x.u} className="img-btn" style={{ flexGrow: r, maxWidth: `calc(var(--th) * ${(r * 1.6).toFixed(3)})` }} aria-label={title ? `放大圖片：${title}` : "放大圖片"}
                  onClick={() => openLightbox(ok.map((y) => ({ src: y.src!, href: y.u, noReferrer: !y.image })), k)}>
            <img src={src} data-u={x.u} data-thumb={thumb ? "1" : "0"} alt={title ? `${title} 預覽圖 ${k + 1}` : ""} loading={priority ? "eager" : "lazy"}
                 fetchPriority={priority ? "high" : undefined} referrerPolicy={x.image ? imgReferrer(src) : "no-referrer"} decoding="auto"
                 onLoad={(e) => measure(x.u, e.currentTarget)} onError={() => broken(x.u, thumb !== null)} />
            {k === 3 && rest > 1 && <span className="more">+{rest}</span>}
            {k === 0 && <span className="host">{x.label}</span>}
          </button>
        );
      })}
    </div>
  );
}
