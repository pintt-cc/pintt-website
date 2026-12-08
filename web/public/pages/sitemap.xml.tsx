// sitemap.xml：開放收錄（網站設定 site.indexable）時，列出公開站的爆文與看板頁
import type { GetServerSideProps } from "next";
import { api } from "@/lib/api";
import type { Site } from "@/lib/types";

type Sm = { indexable: boolean; articles: { board: string; ptt_id: string; lastmod: string }[]; boards: string[] };

const esc = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

export const getServerSideProps: GetServerSideProps = async ({ req, res }) => {
  const r = await api<Sm>(req, "/api/sitemap");
  if (r.kind !== "ok" || !r.data.indexable) {
    res.statusCode = 404;
    res.end();
    return { props: {} };
  }
  // 正式網址來自網站設定（不用請求的 Host 標頭，避免被偽造）
  const si = await api<{ site: Site }>(req, "/api/site");
  const b = si.kind === "ok" ? si.data.site?.base_url ?? "" : "";
  const base = /^https:\/\/[A-Za-z0-9.-]+$/.test(b) ? b : "https://pintt.cc";
  const urls = [
    `<url><loc>${base}/</loc><changefreq>hourly</changefreq></url>`,
    `<url><loc>${base}/about</loc></url>`,
    ...r.data.boards.map((b) => `<url><loc>${esc(`${base}/b/${encodeURIComponent(b)}`)}</loc><changefreq>hourly</changefreq></url>`),
    ...r.data.articles.map((a) => `<url><loc>${esc(`${base}/a/${encodeURIComponent(a.board)}/${encodeURIComponent(a.ptt_id)}`)}</loc><lastmod>${esc(a.lastmod.replace(/\.\d+(?=Z|[+-]\d)/, ""))}</lastmod></url>`),
  ];
  res.setHeader("Content-Type", "application/xml; charset=utf-8");
  res.setHeader("Cache-Control", "public, max-age=1800");
  res.end(`<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n${urls.join("\n")}\n</urlset>\n`);
  return { props: {} };
};

export default function Sitemap() {
  return null;
}
