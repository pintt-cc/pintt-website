// 文章內文：純文字（React 會跳脫，不會執行任何 HTML）。
// - 「※ 引述《…》之銘言」與「: 」開頭的引用行 → 框起來顯示，巢狀引用（: : ）顏色更淡
// - 「※ 」開頭的系統行（發信站、文章網址、編輯）→ 小字
// - 網址變連結；確認是圖片的原圖在本文段落下方預覽（點了在本頁放大），YouTube 顯示影片卡片（引用裡只顯示連結）
import { Fragment, useState } from "react";
import { openLightbox, type LbImage } from "./Lightbox";
import { YouTube } from "./PushText";
import BackupImage, { useBackupId } from "./BackupImage";
import { directImage, youtubeId } from "@/lib/format";

const URL_RE = /(https?:\/\/[^\s<>"'）】]+)/g;

function Img({ url, src, gallery }: { url: string; src: string; gallery: LbImage[] }) {
  const [bad, setBad] = useState(false);
  const backup = useBackupId(url);
  // 原圖載入失敗：有權限的會員改看本站備份
  if (bad) return backup ? <figure><BackupImage id={backup} /></figure> : null;
  return (
    <figure>
      <button type="button" className="img-btn" aria-label="放大圖片"
              onClick={() => openLightbox(gallery, Math.max(0, gallery.findIndex((g) => g.href === url)))}>
        {/* eslint-disable-next-line @next/next/no-img-element */}
        <img src={src} alt="" loading="lazy" referrerPolicy="no-referrer" decoding="async" onError={() => setBad(true)} />
      </button>
    </figure>
  );
}

function Linkify({ text, images, gallery }: { text: string; images?: Set<string>; gallery?: LbImage[] }) {
  const parts = text.split(URL_RE);
  return (
    <>
      {parts.map((p, i) => {
        if (i % 2 === 0) return <Fragment key={i}>{p}</Fragment>;
        const yt = images ? youtubeId(p) : null;
        const src = !yt && images?.has(p) ? directImage(p) : null;
        return (
          <Fragment key={i}>
            <a href={p} target="_blank" rel="noopener noreferrer nofollow ugc">{p}</a>
            {yt && <span className="body-media"><YouTube id={yt.id} start={yt.start} /></span>}
            {src && <Img url={p} src={src} gallery={gallery ?? []} />}
          </Fragment>
        );
      })}
    </>
  );
}

type Block =
  | { kind: "text"; text: string }
  | { kind: "quote"; header: string | null; lines: { depth: number; text: string }[] }
  | { kind: "sys"; text: string };

const QUOTE_HEAD = /^※ 引述《.*》之銘言[:：]?\s*$/;
const isQuoteLine = (l: string) => /^:( |$)/.test(l) || l === ":";

function quoteLine(l: string) {
  let depth = 0;
  let rest = l;
  while (/^:( |$)/.test(rest)) {
    depth++;
    rest = rest.replace(/^: ?/, "");
  }
  return { depth, text: rest };
}

export function parseBody(body: string): Block[] {
  const lines = body.split("\n");
  const blocks: Block[] = [];
  let text: string[] = [];
  const flush = () => {
    if (text.length) blocks.push({ kind: "text", text: text.join("\n") });
    text = [];
  };
  let i = 0;
  // 結尾的系統行區塊（從最後一個「--」開始）
  const sysStart = (() => {
    const f = lines.findLastIndex((l) => l.startsWith("※ 發信站"));
    if (f < 0) return lines.length;
    const s = lines.slice(0, f).findLastIndex((l) => l.trim() === "--");
    return s >= 0 ? s : f;
  })();
  while (i < sysStart) {
    const l = lines[i];
    if (QUOTE_HEAD.test(l) || isQuoteLine(l)) {
      flush();
      const header = QUOTE_HEAD.test(l) ? l : null;
      if (header) i++;
      const q: { depth: number; text: string }[] = [];
      while (i < sysStart && isQuoteLine(lines[i])) q.push(quoteLine(lines[i++]));
      if (q.length === 0 && header) {
        text.push(header);
        continue;
      }
      blocks.push({ kind: "quote", header, lines: q });
      continue;
    }
    text.push(l);
    i++;
  }
  flush();
  // 去掉頭尾的空白段落
  const trimmed = blocks.map((b) => (b.kind === "text" ? { ...b, text: b.text.replace(/^\n+|\n+$/g, "") } : b)).filter((b) => b.kind !== "text" || b.text.length > 0);
  const sys = lines.slice(sysStart).filter((l) => l.trim() !== "--").join("\n").trim();
  if (sys) trimmed.push({ kind: "sys", text: sys });
  return trimmed;
}

export default function Body({ text, images }: { text: string; images: Set<string> }) {
  const blocks = parseBody(text);
  // 本文（不含引用）裡的圖片，依出現順序，放大檢視時可左右切換
  const gallery: LbImage[] = [];
  for (const b of blocks) {
    if (b.kind !== "text") continue;
    for (const u of b.text.match(URL_RE) ?? []) {
      const src = images.has(u) && !youtubeId(u) ? directImage(u) : null;
      if (src && !gallery.some((g) => g.href === u)) gallery.push({ src, href: u });
    }
  }
  return (
    <>
      {blocks.map((b, i) => {
        if (b.kind === "text") return <div key={i} className="para"><Linkify text={b.text} images={images} gallery={gallery} /></div>;
        if (b.kind === "sys") return <div key={i} className="sys"><Linkify text={b.text} /></div>;
        return (
          <blockquote key={i} className="quote">
            {b.header && <div className="quote-head">{b.header.replace(/^※\s*/, "")}</div>}
            {b.lines.map((l, k) => (
              <div key={k} className={l.depth > 1 ? "q2" : ""}>{l.text ? <Linkify text={l.text} /> : " "}</div>
            ))}
          </blockquote>
        );
      })}
    </>
  );
}
