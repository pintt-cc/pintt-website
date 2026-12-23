// 文章內文：純文字（React 會跳脫，不會執行任何 HTML）。
// - 「※ 引述《…》之銘言」與「: 」開頭的引用行 → 框起來顯示，巢狀引用（: : ）顏色更淡
// - 「※ 」開頭的系統行（發信站、文章網址、編輯）→ 小字
// - 網址變連結；確認是圖片的原圖在本文段落下方預覽（點了在本頁放大），影片檔直接播放，YouTube 顯示影片卡片；
//   引用（引述別人的文章）裡的圖片、影片、連結預覽也一樣顯示（回文常只引用原文的新聞圖）
import { Fragment, useContext, useEffect, useRef, useState } from "react";
import { openLightbox, type LbImage } from "./Lightbox";
import { Video, YouTube } from "./PushText";
import BackupImage, { BackupToggle, useBackupUrl } from "./BackupImage";
import { directImage, hostOf, imgReferrer, URL_PATTERN, youtubeId } from "@/lib/format";
import type { Preview } from "@/lib/types";
import { ShortDest } from "@/lib/shortlinks";
import { MemeChip, MemeLinkContext } from "@/lib/memelinks";
import { PinttChip, RefText } from "@/lib/pttref";

const URL_RE = new RegExp(`(${URL_PATTERN})`, "g");

function Img({ url, src, gallery, alt = "" }: { url: string; src: string; gallery: LbImage[]; alt?: string }) {
  const [bad, setBad] = useState(false);
  const [useBackup, setUseBackup] = useState(false);
  const backup = useBackupUrl(url);
  const memes = useContext(MemeLinkContext);
  // 原圖載入失敗：有權限的會員可以按按鈕改看本站備份
  if (bad) return backup ? <figure><BackupImage url={backup} /></figure> : null;
  if (backup && useBackup) {
    return (
      <figure>
        <BackupImage url={backup} start />
        <BackupToggle on onClick={() => setUseBackup(false)} />
      </figure>
    );
  }
  return (
    <figure>
      <button type="button" className="img-btn" aria-label="放大圖片"
              onClick={() => openLightbox(gallery.map((g) => ({ ...g, meme: memes.get(g.href) })), Math.max(0, gallery.findIndex((g) => g.href === url)))}>
        {/* eslint-disable-next-line @next/next/no-img-element */}
        <img src={src} alt={alt} loading="lazy" referrerPolicy={imgReferrer(src)} decoding="async" onError={() => setBad(true)} />
      </button>
      {backup && <BackupToggle on={false} onClick={() => setUseBackup(true)} />}
    </figure>
  );
}

/**
 * 連結預覽卡片（Open Graph 標題、說明、縮圖）。點縮圖在本頁放大，點文字開連結。
 * 有備份時使用本站縮圖，其他圖片由讀者瀏覽器載入，失敗時保留文字
 */
function xPostId(raw: string): string | null {
  try {
    const url = new URL(raw);
    const host = url.hostname.replace(/^(www|mobile)\./, "");
    if (host !== "x.com" && host !== "twitter.com") return null;
    return /^\/[^/]+\/status\/([0-9]{1,19})(?:\/|$)/.exec(url.pathname)?.[1] ?? null;
  } catch {
    return null;
  }
}

function xDateFromUrl(raw: string): string | null {
  const id = xPostId(raw);
  if (!id || id.length < 12) return null;
  try {
    const time = Number(BigInt(id) >> BigInt(22)) + 1288834974657;
    if (time > Date.now() + 86400000) return null;
    return new Intl.DateTimeFormat("sv-SE", {
      timeZone: "Asia/Taipei", year: "numeric", month: "2-digit", day: "2-digit",
      hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23",
    }).format(time).replaceAll("-", "/");
  } catch {
    return null;
  }
}

const X_EMBED_ORIGIN = "https://platform.twitter.com";

function XEmbed({ id, auto }: { id: string; auto: boolean }) {
  const marker = useRef<HTMLDivElement>(null);
  const frame = useRef<HTMLIFrameElement>(null);
  const [nearby, setNearby] = useState(false);
  const [clicked, setClicked] = useState(false);
  const [failed, setFailed] = useState(false);
  const [height, setHeight] = useState<number>();
  useEffect(() => {
    const onResize = (event: MessageEvent<unknown>) => {
      const source = frame.current?.contentWindow;
      if (!source || event.origin !== X_EMBED_ORIGIN || event.source !== source) return;
      if (!event.data || typeof event.data !== "object") return;
      const resize = (event.data as {
        "twttr.embed"?: { jsonrpc?: string; method?: string; params?: { height?: unknown }[] };
      })["twttr.embed"];
      if (resize?.jsonrpc !== "2.0" || resize.method !== "twttr.private.resize" || !Array.isArray(resize.params)) return;
      const next = resize.params[0]?.height;
      if (typeof next !== "number" || !Number.isFinite(next)) return;
      setHeight(Math.ceil(Math.min(1200, Math.max(150, next))));
    };
    window.addEventListener("message", onResize);
    return () => window.removeEventListener("message", onResize);
  }, []);
  useEffect(() => {
    if (!auto || !marker.current || typeof IntersectionObserver === "undefined") return;
    const observer = new IntersectionObserver(([entry]) => {
      if (entry.isIntersecting) {
        setNearby(true);
        observer.disconnect();
      }
    }, { rootMargin: "240px 0px" });
    observer.observe(marker.current);
    return () => observer.disconnect();
  }, [auto]);
  return (
    <div className="x-embed" ref={marker}>
      {!failed && (clicked || (auto && nearby)) ? (
        <iframe ref={frame} title="X 原文與媒體" src={`${X_EMBED_ORIGIN}/embed/Tweet.html?id=${id}&dnt=true`}
                style={{ height }} loading="lazy" referrerPolicy="no-referrer"
                onError={() => { setHeight(undefined); setFailed(true); }} />
      ) : (
        <button type="button" className="linkish" onClick={() => { setFailed(false); setClicked(true); }}>載入 X 原文與媒體</button>
      )}
    </div>
  );
}

function LinkCard({ p, autoX }: { p: Preview; autoX: boolean }) {
  const date = p.site === "X" ? xDateFromUrl(p.url) : null;
  const site = date ? `X・${date}` : p.site || hostOf(p.url).replace(/^www\./, "");
  const [bad, setBad] = useState(false);
  const image = useRef<HTMLImageElement>(null);
  useEffect(() => {
    const img = image.current;
    setBad(Boolean(img?.complete && !img.naturalWidth));
  }, [p.img]);
  const id = p.site === "X" || p.site?.startsWith("X・") ? xPostId(p.url) : null;
  return (
    <>
    <div className="lpv">
      {p.img && !bad && (
        <button type="button" className="lpv-img" aria-label="放大圖片" onClick={() => openLightbox([{ src: p.img!, href: p.url, noReferrer: true }], 0)}>
          {/* eslint-disable-next-line @next/next/no-img-element */}
          <img ref={image} src={p.img} alt="" loading="lazy" width={p.w ?? undefined} height={p.h ?? undefined}
               referrerPolicy={p.ext ? "no-referrer" : undefined} onError={() => setBad(true)} />
        </button>
      )}
      <a className="lpv-text" href={p.url} target="_blank" rel="noopener noreferrer nofollow ugc">
        <span className="lpv-site">{site}</span>
        <strong className="lpv-title">{p.title}</strong>
        {p.description && <span className={p.site?.startsWith("X・") || p.site === "X" ? "lpv-desc x-desc" : "lpv-desc"}>{p.description}</span>}
      </a>
    </div>
    {id && <XEmbed key={id} id={id} auto={autoX} />}
    </>
  );
}

type Previews = { map: Map<string, Preview>; shown: Set<string>; autoX: Set<string> };

/** direct：圖片網址對照（ibb.co 分享頁 → 真正的圖片網址）；沒有的照 directImage 換 */
function Linkify({ text, images, videos, gallery, previews, direct, alt }: { text: string; images?: Set<string>; videos?: Set<string>; gallery?: LbImage[]; previews?: Previews; direct?: Record<string, string>; alt?: string }) {
  const parts = text.split(URL_RE);
  return (
    <>
      {parts.map((p, i) => {
        if (i % 2 === 0) return <RefText key={i} text={p} />;
        const yt = images ? youtubeId(p) : null;
        const vid = !yt && !!images && !!videos?.has(p);
        const src = !yt && !vid && images?.has(p) ? (direct?.[p] ?? directImage(p)) : null;
        // 同一個連結只顯示一次預覽
        const pv = !yt && !vid && !src && previews && !previews.shown.has(p) ? previews.map.get(p) : undefined;
        if (pv) previews!.shown.add(p);
        return (
          <Fragment key={i}>
            <a href={p} target="_blank" rel="noopener noreferrer nofollow ugc">{p}</a><PinttChip url={p} /><MemeChip url={p} />
            <ShortDest url={p} />
            {yt && <span className="body-media"><YouTube id={yt.id} start={yt.start} /></span>}
            {vid && <span className="body-media"><Video url={p} /></span>}
            {src && <Img url={p} src={src} gallery={gallery ?? []} alt={alt ? `${alt} 圖 ${Math.max(1, (gallery ?? []).findIndex((g) => g.href === p) + 1)}` : ""} />}
            {pv && <LinkCard p={pv} autoX={previews!.autoX.has(p)} />}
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
/** PTT 的欄寬：ASCII 1 欄，其他 2 欄 */
const cols = (s: string) => [...s].reduce((n, c) => n + (c.charCodeAt(0) < 128 ? 1 : 2), 0);
/**
 * 引文行寫到接近行尾（76 欄以上）時，PTT 會把剩下的字硬換到下一行，而且那一行沒有「: 」
 * （例如「…沈伯洋9」下一行只有「日」）。這種短的接續行接回上一行，引文框才不會被切成好幾塊
 */
const isWrapTail = (prev: string, l: string) =>
  cols(prev) >= 76 && l.trim() !== "" && !isQuoteLine(l) && !QUOTE_HEAD.test(l) && cols(l) <= 40;

/**
 * PTT 的內文每行最多約 78 欄，貼上的新聞、長段落會被硬切成好幾行；在手機的窄螢幕上再折一次，就變成長短不一的斷行。
 * 把「寫到接近行尾才換行」的行和下一行接回去，讓瀏覽器照螢幕寬度自己換行。
 * 只接看起來是一般文字的行：有連續空白（表格、排版）、框線字元、網址的行不動；下一行是空行、清單、引文、系統行也不接。
 */
const BOX = /[\u2500-\u257F\u2580-\u259F]/;
export function reflow(lines: string[]): string[] {
  const out: string[] = [];
  let joined = false;
  let hard = false;
  for (const l of lines) {
    const prev = out.length > 0 ? out[out.length - 1] : null;
    const plain = (x: string) => !/ {2,}|\u3000{2,}|\t/.test(x.trim()) && !BOX.test(x) && !/https?:\/\//.test(x);
    const canJoin =
      prev !== null &&
      // 上一行寫滿了（接過的行看最後一段原始行的寬度，用 joined 記住上一行是不是剛好寫滿）
      joined &&
      l.trim() !== "" &&
      plain(l) &&
      !/^\s*([-*•・◆■□▲△●○※＊>:：]|\d+[.、)）]|[（(]\d+[)）]|[一二三四五六七八九十]+[、.])/.test(l);
    // 連續好幾個空行只留一個（PTT 的新聞格式常空兩三行，手機上會空出一大塊）
    if (l.trim() === "" && prev !== null && prev.trim() === "") {
      joined = false;
      continue;
    }
    if (canJoin) {
      const a = prev!;
      // 英文字之間補空白；但剛好寫到最後一欄才換行的，是 PTT 從字中間硬切（例如「1」「9日」），不補
      const glue = !hard && /[A-Za-z,.;:!?)]$/.test(a) && /^[A-Za-z(]/.test(l) ? " " : "";
      out[out.length - 1] = a + glue + l.trimStart();
    } else {
      out.push(l);
    }
    // 這一行（原始的）有沒有寫到接近行尾：下一行才可能是被硬切下來的
    joined = cols(l) >= 72 && plain(l);
    hard = cols(l) >= 78;
  }
  return out;
}

function quoteLine(l: string) {
  let depth = 0;
  let rest = l;
  while (/^:( |$)/.test(rest)) {
    depth++;
    rest = rest.replace(/^: ?/, "");
  }
  return { depth, text: rest };
}

function findLastIdx<T>(arr: T[], end: number, pred: (x: T) => boolean): number {
  for (let k = end - 1; k >= 0; k--) if (pred(arr[k])) return k;
  return -1;
}

export function parseBody(body: string): Block[] {
  const lines = body.split("\n");
  const blocks: Block[] = [];
  let text: string[] = [];
  const flush = () => {
    if (text.length) blocks.push({ kind: "text", text: reflow(text).join("\n") });
    text = [];
  };
  let i = 0;
  // 結尾的系統行區塊（從最後一個「--」開始）
  const sysStart = (() => {
    const f = findLastIdx(lines, lines.length, (l) => l.startsWith("※ 發信站"));
    if (f < 0) return lines.length;
    const s = findLastIdx(lines, f, (l) => l.trim() === "--");
    return s >= 0 ? s : f;
  })();
  while (i < sysStart) {
    const l = lines[i];
    if (QUOTE_HEAD.test(l) || isQuoteLine(l)) {
      flush();
      const header = QUOTE_HEAD.test(l) ? l : null;
      if (header) i++;
      const q: { depth: number; text: string }[] = [];
      while (i < sysStart) {
        if (isQuoteLine(lines[i])) {
          q.push(quoteLine(lines[i++]));
        } else if (q.length > 0 && isWrapTail(lines[i - 1], lines[i])) {
          q[q.length - 1].text += lines[i++];
        } else if (q.length > 0 && lines[i].trim() === "" && isQuoteLine(lines.slice(i + 1, sysStart).find((l) => l.trim() !== "") ?? "")) {
          // 引文中間夾著真的空行（前面沒有「: 」）、後面還是引文：同一個引述框，空行當間隔
          q.push({ depth: q[q.length - 1].depth, text: "" });
          i++;
        } else {
          break;
        }
      }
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

/** alt：圖片的替代文字用（通常是文章標題；搜尋引擎的圖片搜尋會用到） */
export default function Body({ text, images, videos, previews = [], direct, alt }: { text: string; images: Set<string>; videos?: Set<string>; previews?: Preview[]; direct?: Record<string, string>; alt?: string }) {
  const blocks = parseBody(text);
  const [autoX, setAutoX] = useState(false);
  useEffect(() => {
    const dataSaver = (navigator as Navigator & { connection?: { saveData?: boolean } }).connection?.saveData
      || window.matchMedia("(prefers-reduced-data: reduce)").matches;
    setAutoX(!dataSaver);
  }, []);
  const xUrls = [...new Set(previews.filter(p => p.title && (p.site === "X" || p.site?.startsWith("X・")) && xPostId(p.url)).map(p => p.url))];
  const pv: Previews = { map: new Map(previews.filter((p) => p.title).map((p) => [p.url, p])), shown: new Set(), autoX: new Set(autoX ? xUrls.slice(0, 3) : []) };
  // 本文與引用裡的圖片，依出現順序，放大檢視時可左右切換
  const gallery: LbImage[] = [];
  for (const b of blocks) {
    if (b.kind === "sys") continue;
    const text = b.kind === "text" ? b.text : b.lines.map((l) => l.text).join("\n");
    for (const u of text.match(URL_RE) ?? []) {
      const src = images.has(u) && !youtubeId(u) ? (direct?.[u] ?? directImage(u)) : null;
      if (src && !gallery.some((g) => g.href === u)) gallery.push({ src, href: u });
    }
  }
  return (
    <>
      {blocks.map((b, i) => {
        if (b.kind === "text") return <div key={i} className="para"><Linkify text={b.text} images={images} videos={videos} gallery={gallery} previews={pv} direct={direct} alt={alt} /></div>;
        if (b.kind === "sys") return <div key={i} className="sys"><Linkify text={b.text} /></div>;
        return (
          <blockquote key={i} className="quote">
            {b.header && <div className="quote-head"><RefText text={b.header.replace(/^※\s*/, "")} /></div>}
            {b.lines.map((l, k) => (
              <div key={k} className={l.depth > 1 ? "q2" : ""}>{l.text ? <Linkify text={l.text} images={images} videos={videos} gallery={gallery} previews={pv} direct={direct} /> : " "}</div>
            ))}
          </blockquote>
        );
      })}
    </>
  );
}
