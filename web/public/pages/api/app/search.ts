// App 用：搜尋公開的爆文標題（精簡版的 /api/search）
//   GET /api/app/search?q=關鍵字&board=&page=1
import type { NextApiRequest, NextApiResponse } from "next";
import { pageParam } from "@/lib/format";
import { api } from "@/lib/api";
import { appItem, fail, one, validBoard } from "@/lib/app";
import type { Item } from "@/lib/types";

export default async function handler(req: NextApiRequest, res: NextApiResponse) {
  const q = (one(req.query.q) ?? "").trim().slice(0, 100);
  if (!q) return res.status(400).json({ error: "bad_query" });
  const page = pageParam(req.query.page, 100);
  const qs = new URLSearchParams({ q, page: String(page) });
  const board = one(req.query.board) ?? "";
  if (board) {
    if (!validBoard(board)) return res.status(400).json({ error: "bad_board" });
    qs.set("board", board);
  }
  const r = await api<{ items: Item[]; page: number; has_more: boolean; pages?: number; total?: number }>(req, `/api/search?${qs}`);
  if (r.kind !== "ok") return fail(res, r);
  res.setHeader("Cache-Control", "public, max-age=60");
  res.status(200).json({ items: r.data.items.map(appItem), page: r.data.page, has_more: r.data.has_more, total: r.data.total ?? null });
}
