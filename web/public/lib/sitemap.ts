// sitemap：開放收錄（網站設定 site.indexable）時才提供。
//   /sitemap.xml（與舊的 /sitemap/sitemap.xml）：索引檔，列出下面幾個分檔
//   /sitemap/pages.xml：首頁、看板（爆文、全部）、年／月／日爆文、看板分類、話題
//   /sitemap/articles-N.xml：文章，每檔 4 萬篇（單一檔上限 5 萬）
// 分檔後在 Google Search Console 可以分開看各類頁面的收錄狀況。
import type { GetServerSideProps } from "next";
import { api } from "@/lib/api";
import { linkHref, memeHref } from "@/lib/format";
import type { Site } from "@/lib/types";

type Sm = {
  indexable: boolean;
  articles: { board: string; ptt_id: string; lastmod: string }[];
  boards: string[];
  trend_boards?: string[];
  days?: { board: string | null; date: string }[];
  periods?: { board: string | null; p: string }[];
  cats?: { board: string; c: string }[];
  topics?: string[];
  memes?: boolean;
  links?: boolean;
  board_stats?: string[];
  meme_pages?: number[];
  link_pages?: number[];
  threads?: { board: string; root: string }[];
};

const PER_FILE = 40000;
const esc = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

/** 取得 sitemap 資料。"off"：網站設定成不開放收錄（回 404）；"fail"：暫時取不到（回 503，請搜尋引擎晚點再來，不要當成網頁不見了） */
async function load(req: Parameters<GetServerSideProps>[0]["req"]): Promise<{ sm: Sm; base: string } | "off" | "fail"> {
  const r = await api<Sm>(req, "/api/sitemap");
  if (r.kind !== "ok") return "fail";
  if (!r.data.indexable) return "off";
  // 正式網址來自網站設定（不用請求的 Host 標頭，避免被偽造）
  const si = await api<{ site: Site }>(req, "/api/site");
  if (si.kind !== "ok") return "fail";
  const b = si.data.site?.base_url ?? "";
  const base = /^https:\/\/[A-Za-z0-9.-]+$/.test(b) ? b : "https://pintt.cc";
  return { sm: r.data, base };
}

function send(res: Parameters<GetServerSideProps>[0]["res"], body: string) {
  res.setHeader("Content-Type", "application/xml; charset=utf-8");
  res.setHeader("Cache-Control", "public, max-age=1800");
  res.end(`<?xml version="1.0" encoding="UTF-8"?>\n${body}\n`);
}

function notFound(res: Parameters<GetServerSideProps>[0]["res"]) {
  res.statusCode = 404;
  res.end();
}

function unavailable(res: Parameters<GetServerSideProps>[0]["res"]) {
  res.statusCode = 503;
  res.setHeader("Retry-After", "300");
  res.setHeader("Cache-Control", "no-store");
  res.end();
}

/** 文章以外的頁面（看板、日期、分類、話題、討論串）的網址，依固定順序 */
function pageUrls(sm: Sm): [string, string][] {
  const enc = encodeURIComponent;
  return [
    ["/", "<changefreq>hourly</changefreq>"],
    ["/boards", "<changefreq>daily</changefreq>"],
    ["/topics", "<changefreq>daily</changefreq>"],
    ...(sm.memes ? [["/memes", "<changefreq>hourly</changefreq>"] as [string, string]] : []),
    ...(sm.links ? [["/links", "<changefreq>hourly</changefreq>"] as [string, string]] : []),
    // 爆文排行（網址沿用 /fastest）
    ["/fastest", "<changefreq>hourly</changefreq>"],
    ...(sm.board_stats ?? []).map((b): [string, string] => [`/b/${enc(b)}/stats`, "<changefreq>daily</changefreq>"]),
    ...(sm.meme_pages ?? []).map((id): [string, string] => [memeHref(id), ""]),
    ...(sm.link_pages ?? []).map((id): [string, string] => [linkHref(id), ""]),
    ["/about", ""],
    ...(sm.trend_boards ?? []).map((b): [string, string] => [`/b/${enc(b)}`, "<changefreq>hourly</changefreq>"]),
    ...sm.boards.map((b): [string, string] => [`/b/${enc(b)}/all`, "<changefreq>hourly</changefreq>"]),
    ...(sm.periods ?? []).map((p): [string, string] => [`${p.board ? `/b/${enc(p.board)}` : ""}/${p.p.length === 4 ? "y" : "m"}/${p.p}`, ""]),
    ...(sm.days ?? []).map((d): [string, string] => [`${d.board ? `/b/${enc(d.board)}` : ""}/d/${d.date}`, ""]),
    ...(sm.cats ?? []).map((c): [string, string] => [`/b/${enc(c.board)}/t/${enc(c.c)}`, ""]),
    ...(sm.topics ?? []).map((t): [string, string] => [`/topic/${enc(t)}`, ""]),
    ...(sm.threads ?? []).map((t): [string, string] => [`/b/${enc(t.board)}/thread/${enc(t.root)}`, ""]),
  ];
}

/** 分檔名稱：pages.xml、pages-2.xml…（每檔 PER_FILE 筆；pages.xml 一定有）、articles-1.xml…（沒有文章就不列） */
export function sitemapFiles(pages: number, articles: number): string[] {
  const np = Math.max(1, Math.ceil(pages / PER_FILE));
  const na = Math.ceil(articles / PER_FILE);
  return [
    ...Array.from({ length: np }, (_, i) => (i === 0 ? "pages.xml" : `pages-${i + 1}.xml`)),
    ...Array.from({ length: na }, (_, i) => `articles-${i + 1}.xml`),
  ];
}

/** 索引檔 */
export const sitemapProps: GetServerSideProps = async ({ req, res }) => {
  const x = await load(req);
  if (x === "fail") {
    unavailable(res);
    return { props: {} };
  }
  if (x === "off") {
    notFound(res);
    return { props: {} };
  }
  const files = sitemapFiles(pageUrls(x.sm).length, x.sm.articles.length);
  send(res, `<sitemapindex xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n${files.map((f) => `<sitemap><loc>${x.base}/sitemap/${f}</loc></sitemap>`).join("\n")}\n</sitemapindex>`);
  return { props: {} };
};

/** 分檔：pages.xml、pages-N.xml、articles-N.xml */
export const sitemapPartProps: GetServerSideProps = async ({ req, res, params }) => {
  const name = String(params?.name ?? "");
  const x = await load(req);
  if (x === "fail") {
    unavailable(res);
    return { props: {} };
  }
  if (x === "off") {
    notFound(res);
    return { props: {} };
  }
  const { sm, base } = x;
  const u = (path: string, extra = "") => `<url><loc>${esc(base + path)}</loc>${extra}</url>`;
  const enc = encodeURIComponent;
  let urls: string[];
  const pm = name === "pages.xml" ? ["", "1"] : /^pages-(\d{1,4})\.xml$/.exec(name);
  const am = /^articles-(\d{1,4})\.xml$/.exec(name);
  if (pm) {
    const i = Number(pm[1]);
    // pages.xml 是第 1 檔；pages-1.xml 不是正式名稱
    const part = i >= 1 && !(i === 1 && name !== "pages.xml") ? pageUrls(sm).slice((i - 1) * PER_FILE, i * PER_FILE) : [];
    if (part.length === 0) {
      notFound(res);
      return { props: {} };
    }
    urls = part.map(([path, extra]) => u(path, extra));
  } else {
    const i = am ? Number(am[1]) : 0;
    const part = i >= 1 ? sm.articles.slice((i - 1) * PER_FILE, i * PER_FILE) : [];
    if (part.length === 0) {
      notFound(res);
      return { props: {} };
    }
    urls = part.map((a) => u(`/a/${enc(a.board)}/${enc(a.ptt_id)}`, `<lastmod>${esc(a.lastmod.replace(/\.\d+(?=Z|[+-]\d)/, ""))}</lastmod>`));
  }
  send(res, `<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n${urls.join("\n")}\n</urlset>`);
  return { props: {} };
};
