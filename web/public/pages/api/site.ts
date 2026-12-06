// 瀏覽器端取網站基本設定：置頂說明列的原始碼連結、看板導覽列（沒有伺服器端資料的頁面用，讓全站看板列一致）
import type { NextApiRequest, NextApiResponse } from "next";
import { api } from "@/lib/api";
import type { Board, Site } from "@/lib/types";

export default async function handler(req: NextApiRequest, res: NextApiResponse) {
  const r = await api<{ site: Site; boards?: Board[] }>(req, "/api/site");
  res.setHeader("Cache-Control", "public, max-age=300");
  const ok = r.kind === "ok";
  res.status(200).json({
    source_url: ok ? r.data.site?.source_url ?? "" : "",
    boards: ok && Array.isArray(r.data.boards) ? r.data.boards : [],
  });
}
