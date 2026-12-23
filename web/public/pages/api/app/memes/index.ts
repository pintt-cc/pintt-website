// 梗圖牆（App 與網頁「看更多」共用）
//   GET /api/app/memes?range=today|week|month|all&sort=hot|new&board=Stock&q=關鍵字&page=1
//   一張梗圖的詳細資料：GET /api/app/memes/<page>
//   檢舉：POST /api/memes/<id>/report  {"reason":"sexual|privacy|copyright|other"}
// thumb 是本站縮圖（相對網址，可能是 null，這時用 url）；url 是圖床上的原圖。
import type { NextApiRequest, NextApiResponse } from "next";
import { api } from "@/lib/api";
import { fail, one, validBoard } from "@/lib/app";
import { pageParam } from "@/lib/format";
import type { Memes } from "@/lib/types";

export default async function handler(req: NextApiRequest, res: NextApiResponse) {
  const range = ["today", "week", "month", "all"].includes(one(req.query.range) ?? "") ? one(req.query.range)! : "week";
  const qs = new URLSearchParams({ range, sort: one(req.query.sort) === "new" ? "new" : "hot", page: String(pageParam(req.query.page, 500)) });
  const q = (one(req.query.q) ?? "").trim().slice(0, 50);
  if (q) qs.set("q", q);
  const board = one(req.query.board) ?? "";
  if (board) {
    if (!validBoard(board)) return res.status(400).json({ error: "bad_board" });
    qs.set("board", board);
  }
  const r = await api<Memes>(req, `/api/memes?${qs}`);
  if (r.kind !== "ok") return fail(res, r);
  const { items, page, total, has_more, boards } = r.data;
  res.setHeader("Cache-Control", "public, max-age=60");
  res.status(200).json({ items, page, total, has_more, boards });
}
