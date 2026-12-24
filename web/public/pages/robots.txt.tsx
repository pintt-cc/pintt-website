// robots.txt：依網站設定 site.indexable。沒開放時全部擋；開放時只收錄爆文、看板與關於頁。
import type { GetServerSideProps } from "next";
import { api } from "@/lib/api";
import type { Site } from "@/lib/types";

export const getServerSideProps: GetServerSideProps = async ({ req, res }) => {
  const r = await api<{ site: Site }>(req, "/api/site");
  // 讀不到網站設定（逾時、維護中、後端重啟）不等於「不開放收錄」：回 503 請搜尋引擎晚點再來。
  // 回 200 加「全部禁止」的話，搜尋引擎會照做，而且把這份 robots.txt 記上好幾個小時
  if (r.kind !== "ok") {
    res.statusCode = 503;
    res.setHeader("Retry-After", "300");
    res.setHeader("Cache-Control", "no-store");
    res.setHeader("Content-Type", "text/plain; charset=utf-8");
    res.end("# 暫時無法取得網站設定，請稍後再試\n");
    return { props: {} };
  }
  const open = !!r.data.site?.indexable;
  // 正式網址來自網站設定（不用請求的 Host 標頭，避免被偽造）
  const base = (r.kind === "ok" && /^https:\/\/[A-Za-z0-9.-]+$/.test(r.data.site?.base_url ?? "") ? r.data.site!.base_url! : "https://pintt.cc");
  const body = open
    ? [
        "User-agent: *",
        "Allow: /",
        "Allow: /api/th/",
        "Allow: /api/lp/",
        "Allow: /api/og/",
        "Disallow: /api/",
        "Disallow: /account",
        "Disallow: /bookmarks",
        "Disallow: /login",
        "Disallow: /join",
        "Disallow: /verify",
        "Disallow: /request",
        "Disallow: /search",
        "",
        // SEO 工具與資料蒐集的爬蟲：量很大（佔流量一半以上），對搜尋排名沒有幫助
        ...["AhrefsBot", "SemrushBot", "MJ12bot", "DotBot", "DataForSeoBot", "BLEXBot", "Bytespider", "PetalBot"].flatMap((b) => [`User-agent: ${b}`, "Disallow: /", ""]),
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
