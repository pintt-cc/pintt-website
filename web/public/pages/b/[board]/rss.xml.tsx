// RSS（board）；內容見 lib/rss.ts
import { rssProps } from "@/lib/rss";

export const getServerSideProps = rssProps("board");

export default function Rss() {
  return null;
}
