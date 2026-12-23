// pintt-viewer 用：看板清單
//   GET /api/viewer/boards
import type { NextApiRequest, NextApiResponse } from "next";
import { api } from "@/lib/api";
import { fail } from "@/lib/app";
import type { Board, Site } from "@/lib/types";

export default async function handler(req: NextApiRequest, res: NextApiResponse) {
  const r = await api<{ site: Site; boards: Board[] }>(req, "/api/site");
  if (r.kind !== "ok") return fail(res, r);
  res.setHeader("Cache-Control", "public, max-age=600");
  res.status(200).json({ boards: r.data.boards });
}
