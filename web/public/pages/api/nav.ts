// 頁面統計：瀏覽器每次換頁送頁面路徑與進站來源，轉給 public-api 計數（只記數字，不記 IP、不用 Cookie）
import type { NextApiRequest, NextApiResponse } from "next";

const BASE = process.env.PUBLIC_API ?? "http://public-api:8082";

export default async function handler(req: NextApiRequest, res: NextApiResponse) {
  if (req.method !== "POST") return res.status(405).end();
  const b = typeof req.body === "string" ? safeJson(req.body) : req.body;
  const body = {
    p: typeof b?.p === "string" ? b.p.slice(0, 300) : "/",
    r: typeof b?.r === "string" ? b.r.slice(0, 500) : null,
    f: b?.f === true,
  };
  const headers: Record<string, string> = { "content-type": "application/json" };
  const ip = req.headers["x-real-ip"];
  if (typeof ip === "string") headers["x-real-ip"] = ip; // 只給流量限制用，不會存
  const ua = req.headers["user-agent"];
  if (typeof ua === "string") headers["user-agent"] = ua.slice(0, 300);
  try {
    await fetch(`${BASE}/api/nav`, { method: "POST", headers, body: JSON.stringify(body), signal: AbortSignal.timeout(3000) });
  } catch { /* 統計失敗不影響瀏覽 */ }
  res.status(204).end();
}

function safeJson(s: string) {
  try { return JSON.parse(s); } catch { return null; }
}
