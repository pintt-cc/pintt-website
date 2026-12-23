// sitemap.xml（舊網址，保留）；內容見 lib/sitemap.ts
import { sitemapProps } from "@/lib/sitemap";

export const getServerSideProps = sitemapProps;

export default function Sitemap() {
  return null;
}
