// 連結預覽的縮圖：轉給 public-api（只給公開文章引用的；WebP、可長時間快取）
import type { NextApiRequest, NextApiResponse } from "next";

const BASE = process.env.PUBLIC_API ?? "http://public-api:8082";

export default async function handler(req: NextApiRequest, res: NextApiResponse) {
  // 網址可以帶 .webp（/api/lp/123.webp?v=…）：CDN 依副檔名決定要不要快取
  const id = String(req.query.id ?? "").replace(/\.webp$/, "");
  if (!/^\d{1,18}$/.test(id)) return res.status(404).end();
  try {
    const r = await fetch(`${BASE}/api/lp/${id}`, { signal: AbortSignal.timeout(10_000) });
    if (!r.ok) return res.status(r.status === 404 ? 404 : 502).end();
    const buf = Buffer.from(await r.arrayBuffer());
    res.setHeader("Content-Type", "image/webp");
    res.setHeader("Cache-Control", "public, max-age=604800");
    res.setHeader("X-Content-Type-Options", "nosniff");
    res.status(200).send(buf);
  } catch {
    res.status(502).end();
  }
}
