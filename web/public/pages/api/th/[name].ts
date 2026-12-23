// 首頁卡片的縮圖：轉給 public-api（本站從備份的圖做的小張 WebP，只給公開文章卡片上的圖；文章下架就 404）
import type { NextApiRequest, NextApiResponse } from "next";

const BASE = process.env.PUBLIC_API ?? "http://public-api:8082";

export default async function handler(req: NextApiRequest, res: NextApiResponse) {
  const name = String(req.query.name ?? "");
  if (!/^[0-9a-f]{64}\.webp$/.test(name)) return res.status(404).end();
  try {
    const r = await fetch(`${BASE}/api/th/${name}`, { signal: AbortSignal.timeout(10_000) });
    if (!r.ok) return res.status(r.status === 404 ? 404 : 502).end();
    const buf = Buffer.from(await r.arrayBuffer());
    res.setHeader("Content-Type", "image/webp");
    // 內容不會變（檔名是內容的雜湊）。快取一週：文章下架後瀏覽器與 CDN 裡最多再留一週（CDN 可以手動清除）
    res.setHeader("Cache-Control", "public, max-age=604800");
    res.setHeader("X-Content-Type-Options", "nosniff");
    res.status(200).send(buf);
  } catch {
    res.status(502).end();
  }
}
