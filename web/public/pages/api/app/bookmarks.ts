// 收藏清單的內容（沒登入的收藏存在瀏覽器，只有編號；會員收藏的連結也用這個查）
//   POST /api/app/bookmarks  {"articles":[編號…],"memes":[梗圖頁編號…],"links":[連結編號…]}（每一種最多 500 個）
//   → { articles: [...], memes: [...], links: [...] }，照送來的順序；目前不公開的只有 { id, available: false }
// 只轉給 public-api（那裡只讀公開資料），什麼都不保存。
import type { NextApiRequest, NextApiResponse } from "next";

const BASE = process.env.PUBLIC_API ?? "http://public-api:8082";
const MAX = 500;

const ids = (v: unknown): number[] | null =>
  v === undefined ? [] : Array.isArray(v) && v.length <= MAX && v.every((x) => Number.isSafeInteger(x) && x > 0 && x < 2 ** 31 * 2 ** 20) ? (v as number[]) : null;

export default async function handler(req: NextApiRequest, res: NextApiResponse) {
  if (req.method !== "POST") return res.status(405).end();
  const articles = ids(req.body?.articles), memes = ids(req.body?.memes), links = ids(req.body?.links);
  res.setHeader("Cache-Control", "no-store");
  if (!articles || !memes || !links || memes.some((x) => x >= 2 ** 31)) return res.status(400).json({ error: "bad_request" });
  const headers: Record<string, string> = { "content-type": "application/json" };
  const ip = req.headers["x-real-ip"];
  if (typeof ip === "string") headers["x-real-ip"] = ip;
  try {
    const r = await fetch(`${BASE}/api/bookmarks`, { method: "POST", headers, body: JSON.stringify({ articles, memes, links }), signal: AbortSignal.timeout(10000) });
    if (!r.ok) return res.status(r.status === 503 ? 503 : 502).json({ error: "upstream" });
    res.status(200).json(await r.json());
  } catch {
    res.status(502).json({ error: "upstream" });
  }
}
