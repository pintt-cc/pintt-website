// 推文內容：網址變連結；確認是圖片的（本站抓過、確定是圖片）在推文下方顯示縮圖，
// YouTube 連結顯示影片卡片（點了才載入 youtube-nocookie 播放器，避免一打開頁面就連到 YouTube）。
// 點縮圖在本頁放大檢視；載入失敗（例如圖床擋外站嵌入）就不顯示縮圖，只留連結。
import { Fragment, useContext, useState, type ReactElement } from "react";
import { openLightbox, type LbImage } from "./Lightbox";
import { imageCandidates, imgReferrer, URL_PATTERN, youtubeId } from "@/lib/format";
import BackupImage, { BackupToggle, useBackupUrl } from "./BackupImage";
import { PinttChip, RefText } from "@/lib/pttref";
import { ShortDest } from "@/lib/shortlinks";
import { MemeChip, MemeLinkContext } from "@/lib/memelinks";

const URL_RE = new RegExp(`(${URL_PATTERN})`, "g");

// 原圖網址 → 實際載入成功的圖片網址（放大檢視時用同一個）
const loaded = new Map<string, string>();

function Thumb({ url, srcs, gallery }: { url: string; srcs: string[]; gallery: LbImage[] }) {
  const [i, setI] = useState(0);
  const [useBackup, setUseBackup] = useState(false);
  const backup = useBackupUrl(url);
  // 原圖都載入失敗：有權限的會員可以按按鈕改看本站備份
  if (i >= srcs.length) return backup ? <span className="p-img"><BackupImage url={backup} small /></span> : null;
  if (backup && useBackup) {
    return (
      <span className="p-img bk-wrap">
        <BackupImage url={backup} small start />
        <BackupToggle on onClick={() => setUseBackup(false)} />
      </span>
    );
  }
  const open = () => {
    const g = gallery.map((x) => ({ ...x, src: loaded.get(x.href) ?? x.src }));
    openLightbox(g, Math.max(0, g.findIndex((x) => x.href === url)));
  };
  const thumb = (
    <button type="button" className="p-img img-btn" aria-label="放大圖片" onClick={open}>
      {/* eslint-disable-next-line @next/next/no-img-element */}
      <img key={srcs[i]} src={srcs[i]} alt="" loading="lazy" referrerPolicy={imgReferrer(srcs[i])} decoding="async"
           onLoad={() => loaded.set(url, srcs[i])} onError={() => setI(i + 1)} />
    </button>
  );
  if (!backup) return thumb;
  return (
    <span className="bk-wrap">
      {thumb}
      <BackupToggle on={false} onClick={() => setUseBackup(true)} />
    </span>
  );
}

export function YouTube({ id, start }: { id: string; start: number }) {
  const [play, setPlay] = useState(false);
  const q = `autoplay=1&rel=0${start ? `&start=${start}` : ""}`;
  return (
    <div className="yt">
      {play ? (
        <iframe src={`https://www.youtube-nocookie.com/embed/${id}?${q}`} title="YouTube 影片" loading="lazy"
                allow="autoplay; encrypted-media; picture-in-picture; fullscreen" referrerPolicy="strict-origin-when-cross-origin" allowFullScreen />
      ) : (
        <button type="button" onClick={() => setPlay(true)} aria-label="播放 YouTube 影片">
          {/* eslint-disable-next-line @next/next/no-img-element */}
          <img src={`https://i.ytimg.com/vi/${id}/hqdefault.jpg`} alt="" loading="lazy" referrerPolicy="no-referrer" decoding="async" />
          <span className="play" aria-hidden="true" />
        </button>
      )}
    </div>
  );
}

/** 影片連結（.mp4、.webm；imgur 的 .gifv 換成 .mp4）：讀者的瀏覽器直接播放原檔，載入失敗就不顯示 */
export function Video({ url }: { url: string }) {
  const [bad, setBad] = useState(false);
  if (bad) return null;
  const src = /^https:\/\/i\.imgur\.com\/[^/?#]+\.gifv$/i.test(url) ? url.replace(/\.gifv$/i, ".mp4") : url;
  return <video className="vid" src={src} controls playsInline preload="metadata" onError={() => setBad(true)} />;
}

export default function PushText({ text, images, videos }: { text: string; images: Set<string>; videos?: Set<string> }) {
  const memes = useContext(MemeLinkContext);
  const parts = text.split(URL_RE);
  const media: ReactElement[] = [];
  const gallery: LbImage[] = [];
  parts.forEach((p, i) => {
    if (i % 2 === 0 || youtubeId(p) || !images.has(p)) return;
    const src = imageCandidates(p)[0];
    if (src) gallery.push({ src, href: p, meme: memes.get(p) });
  });
  const out = parts.map((p, i) => {
    if (i % 2 === 0) return <RefText key={i} text={p} />;
    const yt = youtubeId(p);
    const srcs = !yt && images.has(p) ? imageCandidates(p) : [];
    if (yt) media.push(<YouTube key={`m${i}`} id={yt.id} start={yt.start} />);
    else if (videos?.has(p)) media.push(<Video key={`m${i}`} url={p} />);
    else if (srcs.length) media.push(<Thumb key={`m${i}`} url={p} srcs={srcs} gallery={gallery} />);
    return <Fragment key={i}><a href={p} target="_blank" rel="noopener noreferrer nofollow ugc">{p}</a><PinttChip url={p} /><MemeChip url={p} /><ShortDest url={p} /></Fragment>;
  });
  return (
    <>
      {out}
      {media.length > 0 && <span className="p-media">{media.slice(0, 4)}</span>}
    </>
  );
}
