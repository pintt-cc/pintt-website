// 一張梗圖（App 與網頁的檢視視窗共用）
//   GET /api/app/memes/<page>  → { meme, similar }；併進別組時 { moved: <page> }
// meme.page 是梗圖頁編號（/meme/<page>），meme.id 是檢舉用的圖片編號
import type { NextApiRequest, NextApiResponse } from "next";
import { api } from "@/lib/api";
import { fail, one } from "@/lib/app";
import type { MemePage } from "@/lib/types";

export default async function handler(req: NextApiRequest, res: NextApiResponse) {
  const id = one(req.query.id) ?? "";
  if (!/^[1-9]\d{0,8}$/.test(id)) return res.status(404).json({ error: "not_found" });
  const r = await api<MemePage | { moved: number }>(req, `/api/meme/${id}`);
  if (r.kind !== "ok") return fail(res, r);
  res.setHeader("Cache-Control", "public, max-age=60");
  res.status(200).json("moved" in r.data ? { moved: r.data.moved } : { meme: r.data.meme, similar: r.data.similar });
}
