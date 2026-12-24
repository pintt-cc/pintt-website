// RSS（topic）；內容見 lib/rss.ts
import { rssProps } from "@/lib/rss";

export const getServerSideProps = rssProps("topic");

export default function Rss() {
  return null;
}
