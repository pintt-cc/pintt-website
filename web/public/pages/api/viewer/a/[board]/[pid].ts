// pintt-viewer 用：一篇文章的完整內容（和文章頁相同的資料，去掉網站版面用的看板列、跑馬燈）
//   GET /api/viewer/a/{board}/{pid}
//   GET /api/viewer/a/{board}/{pid}?peek=1   預先載入：不算一次瀏覽
// 不給 CDN 快取：下架、遮蔽要馬上反映，瀏覽次數也才算得到
import type { NextApiRequest, NextApiResponse } from "next";
import { api } from "@/lib/api";
import { fail, one, validBoard } from "@/lib/app";
import type { ArticleData } from "@/lib/types";

export default async function handler(req: NextApiRequest, res: NextApiResponse) {
  const board = one(req.query.board) ?? "";
  const pid = one(req.query.pid) ?? "";
  if (!validBoard(board) || !/^M\.[A-Za-z0-9.]{1,38}$/.test(pid)) return res.status(404).json({ error: "not_found" });
  const peek = one(req.query.peek) === "1";
  const r = await api<ArticleData>(req, `/api/a/${encodeURIComponent(board)}/${encodeURIComponent(pid)}${peek ? "?peek=1" : ""}`);
  if (r.kind !== "ok") return fail(res, r);
  // eslint-disable-next-line @typescript-eslint/no-unused-vars
  const { site, boards, ticker, headlines, rising, same_topic, ...d } = r.data;
  res.setHeader("Cache-Control", "private, no-store");
  res.status(200).json(d);
}
