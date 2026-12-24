// 轉貼排行（網頁「看更多連結」與 App 共用）
//   GET /api/app/links?range=today|week|month&sort=hot|shares&board=Stock&page=1
// 每個連結：id（連結頁是 /link/<代號>，代號由 id 換算）、url、title、description、site、img（本站縮圖或原站圖片，可能是 null）、
// n（幾篇文章貼了它）、heat（那些文章的推文數合計）、articles（推文最多的幾篇）。
import type { NextApiRequest, NextApiResponse } from "next";
import { api } from "@/lib/api";
import { fail, one, validBoard } from "@/lib/app";
import { pageParam } from "@/lib/format";
import type { SharedLinks } from "@/lib/types";

export default async function handler(req: NextApiRequest, res: NextApiResponse) {
  const range = ["today", "week", "month"].includes(one(req.query.range) ?? "") ? one(req.query.range)! : "today";
  const qs = new URLSearchParams({ range, sort: one(req.query.sort) === "shares" ? "shares" : "hot", page: String(pageParam(req.query.page, 200)) });
  const board = one(req.query.board) ?? "";
  if (board) {
    if (!validBoard(board)) return res.status(400).json({ error: "bad_board" });
    qs.set("board", board);
  }
  const r = await api<SharedLinks>(req, `/api/links?${qs}`);
  if (r.kind !== "ok") return fail(res, r);
  const { items, page, total, has_more, boards } = r.data;
  res.setHeader("Cache-Control", "public, max-age=60");
  res.status(200).json({ items, page, total, has_more, boards });
}
