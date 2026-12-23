// 檢舉梗圖：轉給 public-api（那裡做次數限制，同一人對同一張圖只算一次）
import type { NextApiRequest, NextApiResponse } from "next";

const BASE = process.env.PUBLIC_API ?? "http://public-api:8082";

export default async function handler(req: NextApiRequest, res: NextApiResponse) {
  if (req.method !== "POST") return res.status(405).end();
  const id = String(req.query.id ?? "");
  const reason = req.body?.reason;
  if (!/^[0-9a-f]{64}$/.test(id)) return res.status(404).json({ error: "not_found" });
  if (typeof reason !== "string") return res.status(400).json({ error: "bad_reason" });
  const headers: Record<string, string> = { "content-type": "application/json" };
  const ip = req.headers["x-real-ip"];
  if (typeof ip === "string") headers["x-real-ip"] = ip;
  try {
    const r = await fetch(`${BASE}/api/memes/${id}/report`, { method: "POST", headers, body: JSON.stringify({ reason: reason.slice(0, 20) }), signal: AbortSignal.timeout(5000) });
    res.status(r.ok ? 200 : r.status).json(r.ok ? { ok: true } : { error: "failed" });
  } catch {
    res.status(502).json({ error: "upstream" });
  }
}
