// 梗圖頁：一張梗圖的圖、圖上的文字、用在哪些文章、有哪些圖床網址。
import type { GetServerSideProps } from "next";
import Link from "next/link";
import { useEffect, useRef, useState } from "react";
import { MemeBookmark } from "@/components/Bookmark";
import Layout from "@/components/Layout";
import { openLightbox } from "@/components/Lightbox";
import { fullSources, memeAlt, memeLb, MemeReport, MemeTile, memeTitle, MemeUses } from "@/components/MemeView";
import Status from "@/components/Status";
import { api, bbsFromCookie } from "@/lib/api";
import { directImage, fmtShort, hostOf, imgReferrer, memeHref, num } from "@/lib/format";
import { idOf, legacyNumber } from "@/lib/slug";
import type { MemePage } from "@/lib/types";

type Props = { ok: true; bbs: boolean; data: MemePage } | { ok: false; bbs: boolean; kind: "maintenance" | "error" | "notfound" };

export const getServerSideProps: GetServerSideProps<Props> = async ({ req, res, params }) => {
  const bbs = bbsFromCookie(req);
  const id = String(params?.id ?? "");
  // 舊網址是流水號：永久轉到代號的網址（搜尋引擎收錄的舊網址才不會斷）
  const old = legacyNumber(id);
  if (old !== null) return { redirect: { destination: memeHref(old), permanent: true } };
  // 梗圖的編號是 32 位元整數：代號換出來超過的一定不存在
  const n = idOf("meme", id);
  const r = n !== null && n <= 0x7fffffff ? await api<MemePage | { moved: number }>(req, `/api/meme/${n}`) : { kind: "notfound" as const };
  if (r.kind === "ok") {
    // 和另一張併成同一組：舊網址永久轉過去
    if ("moved" in r.data) return { redirect: { destination: memeHref(r.data.moved), permanent: true } };
    return { props: { ok: true, bbs, data: r.data } };
  }
  const kind = r.kind === "maintenance" ? "maintenance" as const : r.kind === "notfound" ? "notfound" as const : "error" as const;
  res.statusCode = kind === "maintenance" ? 503 : kind === "notfound" ? 404 : 502;
  return { props: { ok: false, bbs, kind } };
};

function Picture({ d }: { d: MemePage }) {
  const m = d.meme;
  // 靜態圖先用本站縮圖（不怕圖床失效，搜尋引擎抓得到）；動圖、會被裁切的長條圖用原圖。點圖放大是原圖
  const long = Math.max(m.width, m.height) > 2.5 * Math.min(m.width, m.height);
  const srcs = m.thumb && !m.animated && !long ? [...new Set([m.thumb, ...fullSources(m)])] : fullSources(m);
  const [i, setI] = useState(0);
  const ref = useRef<HTMLImageElement>(null);
  useEffect(() => { const n = ref.current; if (n && n.complete && n.naturalWidth === 0 && n.currentSrc) setI((v) => v + 1); }, []);
  const src = srcs[i];
  if (!src) return <div className="mp-pic"><span className="muted">圖床暫時讀不到這張圖</span></div>;
  return (
    <div className="mp-pic">
      <button type="button" className="img-btn" aria-label="放大圖片" onClick={() => openLightbox([{ src: fullSources(m).find((x) => x !== m.thumb) ?? src, href: memeLb(m).href }])}>
        {/* eslint-disable-next-line @next/next/no-img-element */}
        <img ref={ref} key={src} src={src} alt={memeAlt(m)} width={m.width} height={m.height} referrerPolicy={imgReferrer(src)} onError={() => setI(i + 1)} />
      </button>
    </div>
  );
}

function Copy({ text }: { text: string }) {
  const [done, setDone] = useState(false);
  return (
    <button type="button" className="mp-copy" onClick={() => { navigator.clipboard?.writeText(text).then(() => { setDone(true); setTimeout(() => setDone(false), 1500); }).catch(() => {}); }}>
      <span role="status">{done ? "已複製" : "複製"}</span>
    </button>
  );
}

export default function MemeItemPage(p: Props) {
  if (!p.ok) return <Status kind={p.kind} bbs={p.bbs} />;
  const d = p.data;
  const m = d.meme;
  const base = /^https:\/\/[A-Za-z0-9.-]+$/.test((d.site.base_url ?? "").replace(/\/$/, "")) ? d.site.base_url!.replace(/\/$/, "") : "https://pintt.cc";
  const title = memeTitle(m);
  const path = memeHref(m.page);
  const hosts = [...new Set(m.urls.map((u) => hostOf(u.url)))];
  const said = m.text && m.text !== m.title ? `圖上文字：「${m.text.slice(0, 60)}」。` : "";
  const description = `${m.description ? `${m.description.replace(/。$/, "")}。` : ""}${said}PTT 鄉民 ${m.users} 人用過，出現在 ${m.articles} 篇文章，附出處與圖床網址。`;
  // 圖片搜尋：用本站的縮圖（搜尋引擎抓得到、不會失效）
  const image = m.thumb ? base + m.thumb : undefined;
  const ld: Record<string, unknown>[] = [
    ...(image ? [{
      "@context": "https://schema.org", "@type": "ImageObject", contentUrl: image, url: base + path, name: title, caption: m.text || m.description || title,
      ...(m.tags.length ? { keywords: m.tags.join(", ") } : {}), uploadDate: m.first_at ?? m.added_at, inLanguage: "zh-Hant-TW",
    }] : []),
    {
      "@context": "https://schema.org", "@type": "BreadcrumbList", itemListElement: [
        { "@type": "ListItem", position: 1, name: "PinTT", item: `${base}/` },
        { "@type": "ListItem", position: 2, name: "PTT 梗圖牆", item: `${base}/memes` },
        { "@type": "ListItem", position: 3, name: title, item: base + path },
      ],
    },
  ];
  return (
    <Layout title={`${title}｜梗圖 · PinTT`} bbs={p.bbs} site={d.site} boards={d.nav_boards} noindex={!d.indexable} jsonLd={ld}
            meta={{ path, description, image }}>
      <div className="wrap mp" key={m.page}>
        <nav className="muted mp-crumb" aria-label="目前位置"><Link href="/memes">梗圖牆</Link> › {title}</nav>
        <div className="mp-top">
          <Picture d={d} />
          <div className="mp-side">
            <h1>{title}</h1>
            <p className="mp-sum"><strong>{num(m.users)}</strong> 人用過・出現在 <strong>{num(m.articles)}</strong> 篇文章{m.first_at && <span className="muted">・最早 {fmtShort(m.first_at)}</span>}</p>
            {m.text && <section><h2>圖上的文字</h2><p className="mp-text">{m.text} <Copy text={m.text} /></p></section>}
            {m.description && <p className="muted mp-desc">{m.description}</p>}
            {m.tags.length > 0 && <div className="chips-row">{m.tags.map((t) => <Link key={t} href={`/memes?range=all&q=${encodeURIComponent(t)}`} prefetch={false} className="chip" rel="nofollow">{t}</Link>)}</div>}
            <div className="meme-foot">
              <MemeBookmark id={m.page} />
              <a href={directImage(m.url) ?? m.url} target="_blank" rel="noopener noreferrer nofollow ugc">開啟原圖 ↗</a>
              <MemeReport id={m.id} />
            </div>
            {(m.text || m.description || m.title) && <p className="muted mp-ai">標題、文字與說明由 AI 辨識，可能有誤。</p>}
          </div>
        </div>
        <section className="panel">
          <h2>圖床網址 <span className="muted">{num(m.url_count)} 個{hosts.length > 1 ? `，${hosts.length} 個圖床` : ""}</span></h2>
          <ul className="mp-urls">
            {m.urls.map((u) => (
              <li key={u.url}>
                <a href={u.url} target="_blank" rel="noopener noreferrer nofollow ugc">{u.url}</a>
                <span className="muted">用過 {num(u.n)} 次・{fmtShort(u.last_at)}</span>
                <Copy text={u.url} />
              </li>
            ))}
          </ul>
          {m.url_count > m.urls.length && <p className="muted">只列出最常用的 {m.urls.length} 個。</p>}
        </section>
        <section className="panel">
          <h2>用在哪些文章 <span className="muted">{num(m.articles)} 篇</span></h2>
          <MemeUses uses={m.uses} />
          {m.articles > m.uses.length && <p className="muted">只列出最近 {m.uses.length} 篇。</p>}
        </section>
        {d.similar.length > 0 && (
          <section>
            <h2 className="mp-h2">相關的梗圖</h2>
            <div className="meme-wrap"><div className="meme-wall">{d.similar.map((x) => <MemeTile key={x.page} m={x} />)}</div></div>
          </section>
        )}
      </div>
    </Layout>
  );
}
