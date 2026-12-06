// 文章卡片的預覽圖。點了在本頁放大檢視（可左右切換）；圖片直接連原圖床；有些圖床擋外站嵌入（例如回 403），
// 載入失敗的圖自動略過、由後面的圖遞補，全部失敗就整塊不顯示。
// 伺服器端渲染的 <img> 可能在 React 接手前就已失敗（onError 不會觸發），所以掛載時再檢查一次。
import { useEffect, useRef, useState } from "react";
import { openLightbox } from "./Lightbox";
import { directImage, hostOf } from "@/lib/format";

export default function Thumbs({ images, count }: { images: string[]; count: number }) {
  const [failed, setFailed] = useState<Set<string>>(new Set());
  const box = useRef<HTMLDivElement>(null);
  const fail = (u: string) => setFailed((f) => (f.has(u) ? f : new Set(f).add(u)));
  useEffect(() => {
    box.current?.querySelectorAll<HTMLImageElement>("img[data-u]").forEach((img) => {
      if (img.complete && img.naturalWidth === 0) fail(img.dataset.u!);
    });
  }, []);
  const ok = images.map((u) => ({ u, src: directImage(u) })).filter((x) => x.src && !failed.has(x.u));
  const shown = ok.slice(0, 4);
  if (shown.length === 0) return null;
  const rest = count - failed.size - 3;
  return (
    <div className="thumbs" ref={box}>
      {shown.map((x, k) => {
        const cls = shown.length === 1 ? "wide tall" : shown.length === 3 && k === 0 ? "wide" : "";
        return (
          <button type="button" key={x.u} className={`img-btn ${cls}`} aria-label="放大圖片"
                  onClick={() => openLightbox(ok.map((y) => ({ src: y.src!, href: y.u })), k)}>
            <img src={x.src!} data-u={x.u} alt="" loading="lazy" referrerPolicy="no-referrer" decoding="async" onError={() => fail(x.u)} />
            {k === 3 && rest > 1 && <span className="more">+{rest}</span>}
            {k === 0 && <span className="host">{hostOf(x.u)}</span>}
          </button>
        );
      })}
    </div>
  );
}
