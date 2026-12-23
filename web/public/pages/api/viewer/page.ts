// pintt-viewer 用：任何一個網站頁面的資料（就是那一頁 getServerSideProps 的結果）。
//   GET /api/viewer/page?path=/b/C_Chat/all%3Fpage%3D2
// App 拿到後用同一個頁面元件畫出來（見 views/routes.ts），所以網站和 App 的頁面只有一份程式。
// 回應：{ props }（狀態碼同那一頁：200、404、410、503…）、{ redirect: "/新網址" }、或 404 { notFound: true }
import type { NextApiRequest, NextApiResponse } from "next";
import { one } from "@/lib/app";
import { matchRoute } from "@/views/routes";

export default async function handler(req: NextApiRequest, res: NextApiResponse) {
  const raw = one(req.query.path) ?? "";
  res.setHeader("Cache-Control", "no-store");
  if (!raw.startsWith("/") || raw.startsWith("//") || raw.length > 600) return res.status(400).json({ error: "bad_path" });
  let url: URL, path: string;
  try {
    url = new URL(raw, "http://viewer.invalid");
    path = decodeURIComponent(url.pathname);
  } catch {
    return res.status(400).json({ error: "bad_path" });
  }
  const m = matchRoute(path);
  if (!m?.mod.getServerSideProps) return res.status(404).json({ notFound: true });
  // 頁面會設定狀態碼與標頭（例如維護中 503、Retry-After）：先接住，最後再決定怎麼回
  const out = { statusCode: 200, headers: {} as Record<string, string | number | readonly string[]> };
  const fake = {
    get statusCode() { return out.statusCode; },
    set statusCode(v: number) { out.statusCode = v; },
    setHeader(k: string, v: string | number | readonly string[]) { out.headers[k.toLowerCase()] = v; return fake; },
  };
  // 和 Next.js 一樣：網址參數也放進 query
  const query: Record<string, string> = { ...Object.fromEntries(url.searchParams), ...m.params };
  const r = await m.mod.getServerSideProps({ req, res: fake, query, params: m.params, resolvedUrl: raw });
  if (r && "redirect" in r) return res.status(200).json({ redirect: String(r.redirect.destination) });
  if (!r || "notFound" in r) return res.status(404).json({ notFound: true });
  if (out.headers["retry-after"]) res.setHeader("Retry-After", String(out.headers["retry-after"]));
  // 列表類的頁面讓瀏覽器留 30 秒（返回、重開同一頁不用再問）；錯誤頁不留
  if (out.statusCode === 200) res.setHeader("Cache-Control", "private, max-age=30");
  res.status(out.statusCode).json({ props: r.props });
}
