// IndexNow 金鑰檔：搜尋引擎收到我們的通知後，會來這裡確認金鑰屬於本站。
import type { GetServerSideProps } from "next";
import { api } from "@/lib/api";

export const getServerSideProps: GetServerSideProps = async ({ req, res }) => {
  const r = await api<{ key: string | null }>(req, "/api/indexnow-key");
  const key = r.kind === "ok" && /^[A-Za-z0-9-]{8,128}$/.test(r.data.key ?? "") ? r.data.key! : null;
  res.statusCode = key ? 200 : 404;
  res.setHeader("Content-Type", "text/plain; charset=utf-8");
  res.setHeader("Cache-Control", "public, max-age=3600");
  res.end(key ?? "not found\n");
  return { props: {} };
};

export default function IndexNowKey() {
  return null;
}
