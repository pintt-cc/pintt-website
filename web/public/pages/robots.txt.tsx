// robots.txt：依網站設定 site.indexable。沒開放時全部擋；開放時只收錄爆文、看板與關於頁。
import type { GetServerSideProps } from "next";
import { api } from "@/lib/api";
import type { Site } from "@/lib/types";

export const getServerSideProps: GetServerSideProps = async ({ req, res }) => {
  const r = await api<{ site: Site }>(req, "/api/site");
  const open = r.kind === "ok" && !!r.data.site?.indexable;
  // 正式網址來自網站設定（不用請求的 Host 標頭，避免被偽造）
  const base = (r.kind === "ok" && /^https:\/\/[A-Za-z0-9.-]+$/.test(r.data.site?.base_url ?? "") ? r.data.site!.base_url! : "https://pintt.cc");
  const body = open
    ? [
        "User-agent: *",
        "Allow: /",
        "Disallow: /api/",
        "Disallow: /account",
        "Disallow: /bookmarks",
        "Disallow: /login",
        "Disallow: /join",
        "Disallow: /verify",
        "Disallow: /request",
        "Disallow: /*view=all",
        "",
        `Sitemap: ${base}/sitemap.xml`,
        "",
      ].join("\n")
    : "# 尚未開放搜尋引擎收錄\nUser-agent: *\nDisallow: /\n";
  res.setHeader("Content-Type", "text/plain; charset=utf-8");
  res.setHeader("Cache-Control", "public, max-age=600");
  res.end(body);
  return { props: {} };
};

export default function Robots() {
  return null;
}
