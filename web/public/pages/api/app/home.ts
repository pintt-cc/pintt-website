// App 用：封面故事／熱門文章（精簡版的 /api/home）
//   GET /api/app/home?range=today|week|month&sort=hot|new|trend&page=1&board=Gossiping
//   sort=trend（即時熱門）：最近一小時推文增加最多的在前，還沒爆的也列；固定看最近一天
import type { NextApiRequest, NextApiResponse } from "next";
import { pageParam } from "@/lib/format";
import { api } from "@/lib/api";
import { appItem, fail, one, validBoard } from "@/lib/app";
import type { Home } from "@/lib/types";

export default async function handler(req: NextApiRequest, res: NextApiResponse) {
  const range = ["today", "week", "month"].includes(one(req.query.range) ?? "") ? one(req.query.range)! : "today";
  const s = one(req.query.sort);
  const sort = s === "new" ? "new" : s === "trend" ? "trend" : "hot";
  const page = pageParam(req.query.page, 500);
  const qs = new URLSearchParams({ range: sort === "trend" ? "today" : range, sort, page: String(page) });
  if (sort === "trend") qs.set("all", "1");
  const board = one(req.query.board) ?? "";
  if (board) {
    if (!validBoard(board)) return res.status(400).json({ error: "bad_board" });
    qs.set("board", board);
  }
  const r = await api<Home>(req, `/api/home?${qs}`);
  if (r.kind !== "ok") return fail(res, r);
  const d = r.data;
  res.setHeader("Cache-Control", "public, max-age=60");
  res.status(200).json({
    items: d.items.map(appItem),
    page: d.page,
    pages: d.pages ?? null,
    has_more: d.has_more,
    // 正在變熱的文章（推數增加最多）
    rising: (d.rising ?? []).slice(0, 10),
  });
}
