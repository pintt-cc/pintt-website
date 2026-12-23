// /sitemap/sitemap.xml（robots.txt 指向這裡）；內容見 lib/sitemap.ts
import { sitemapProps } from "@/lib/sitemap";

export const getServerSideProps = sitemapProps;

export default function Sitemap() {
  return null;
}
