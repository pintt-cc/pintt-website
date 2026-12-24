// 連結頁：一個被轉貼的外部連結（新聞、影片、貼文）的預覽，以及 PTT 上有哪些文章貼了它。
// 網址是 /link/<代號>（代號由連結預覽的編號換算，見 lib/slug.ts）。
import type { GetServerSideProps } from "next";
import Link from "next/link";
import Layout from "@/components/Layout";
import { LinkBookmark } from "@/components/Bookmark";
import { LinkArticles, linkSite, LinkZoom, OUT_REL } from "@/components/LinkView";
import Status from "@/components/Status";
import { api, bbsFromCookie } from "@/lib/api";
import { fmtShort, linkHref, num } from "@/lib/format";
import { idOf } from "@/lib/slug";
import type { LinkPage } from "@/lib/types";

type Props = { ok: true; bbs: boolean; data: LinkPage } | { ok: false; bbs: boolean; kind: "maintenance" | "error" | "notfound" };

export const getServerSideProps: GetServerSideProps<Props> = async ({ req, res, params }) => {
  const bbs = bbsFromCookie(req);
  const n = idOf("link", String(params?.id ?? ""));
  const r = n !== null ? await api<LinkPage | { moved: number }>(req, `/api/link/${n}`) : { kind: "notfound" as const };
  // 和別的連結併成一張（同一篇文章裡預覽完全相同的幾個網址）：轉到留下的那一頁
  if (r.kind === "ok" && "moved" in r.data) return { redirect: { destination: linkHref(r.data.moved), statusCode: 308 } };
  if (r.kind === "ok") return { props: { ok: true, bbs, data: r.data as LinkPage } };
  const kind = r.kind === "maintenance" ? "maintenance" as const : r.kind === "notfound" ? "notfound" as const : "error" as const;
  res.statusCode = kind === "maintenance" ? 503 : kind === "notfound" ? 404 : 502;
  return { props: { ok: false, bbs, kind } };
};

export default function LinkItemPage(p: Props) {
  if (!p.ok) return <Status kind={p.kind} bbs={p.bbs} />;
  const d = p.data;
  const l = d.link;
  const base = /^https:\/\/[A-Za-z0-9.-]+$/.test((d.site.base_url ?? "").replace(/\/$/, "")) ? d.site.base_url!.replace(/\/$/, "") : "https://pintt.cc";
  const path = linkHref(l.id);
  const site = linkSite(l);
  const title = l.title.length > 60 ? `${l.title.slice(0, 60)}…` : l.title;
  const description = `PTT 有 ${l.n} 篇文章貼了這個連結（${site}），合計 ${l.heat} 推：列出每一篇的看板、推噓數與時間。${l.description ? l.description.slice(0, 60) : ""}`;
  // 分享預覽用本站轉存的縮圖；外站的圖不拿來當本站的預覽圖
  const image = l.img && !l.ext ? base + l.img : undefined;
  const ld = {
    "@context": "https://schema.org", "@type": "BreadcrumbList", itemListElement: [
      { "@type": "ListItem", position: 1, name: "PinTT", item: `${base}/` },
      { "@type": "ListItem", position: 2, name: "PTT 轉貼排行", item: `${base}/links` },
      { "@type": "ListItem", position: 3, name: title, item: base + path },
    ],
  };
  return (
    <Layout title={`${title}｜PTT 上的討論 · PinTT`} bbs={p.bbs} site={d.site} boards={d.nav_boards} noindex={!d.indexable} jsonLd={ld}
            meta={{ path, description, image }}>
      <div className="wrap mp" key={l.id}>
        <nav className="muted mp-crumb" aria-label="目前位置"><Link href="/links">轉貼排行</Link> › {title}</nav>
        <div className="lp-top">
          <LinkZoom l={l} className="lp-img" />
          <div className="mp-side">
            <span className="lk-site">{site}</span>
            <h1>{l.title}</h1>
            {l.description && <p className="muted lp-desc">{l.description}</p>}
            <p className="mp-sum"><strong>{num(l.n)}</strong> 篇文章貼了這個連結・合計 <strong>{num(l.heat)}</strong> 推{l.boards > 1 ? `・${l.boards} 個看板` : ""}</p>
            <p className="muted lp-when">最早 {fmtShort(l.first)}{l.n > 1 ? `・最近 ${fmtShort(l.last)}` : ""}</p>
            <div className="lk-acts"><a className="btn primary lk-out" href={l.url} target="_blank" rel={OUT_REL}>前往原始連結 ↗</a><LinkBookmark id={l.id} /></div>
            <p className="muted lp-url">{l.url}</p>
          </div>
        </div>
        <section className="panel">
          <h2>哪些文章貼了這個連結 <span className="muted">{num(l.n)} 篇</span></h2>
          <LinkArticles articles={l.articles} />
          {l.n > l.articles.length && <p className="muted">只列出推文最多的 {l.articles.length} 篇。</p>}
        </section>
        {d.related.length > 0 && (
          <section className="panel">
            <h2>相關的連結</h2>
            <ul className="lp-related">
              {d.related.map((x) => (
                <li key={x.id}>
                  <Link href={linkHref(x.id)} prefetch={false}>{x.title}</Link>
                  <span className="muted">{linkSite(x)}・{num(x.n)} 篇文章・{num(x.heat)} 推</span>
                </li>
              ))}
            </ul>
          </section>
        )}
      </div>
    </Layout>
  );
}
