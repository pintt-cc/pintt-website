// App 用：一篇文章在本站的附加資料（App 的內文、推文直接跟 PTT 拿；這裡給本站已經整理好的部分，讓 App 不用自己一個個抓）
//   GET /api/app/a/{board}/{pid}
//   - previews：連結預覽卡片（本站抓好的 Open Graph，縮圖是本站轉存的）
//   - shortlinks：縮網址 → 實際網址
//   - image_direct：圖片分享頁 → 真正的圖片網址
//   - heat：熱度曲線；related：同板近兩天的熱門文章
import type { NextApiRequest, NextApiResponse } from "next";
import { api } from "@/lib/api";
import { fail, one, validBoard } from "@/lib/app";
import type { ArticleData } from "@/lib/types";

export default async function handler(req: NextApiRequest, res: NextApiResponse) {
  const board = one(req.query.board) ?? "";
  const pid = one(req.query.pid) ?? "";
  if (!validBoard(board) || !/^M\.[A-Za-z0-9.]{1,38}$/.test(pid)) return res.status(404).json({ error: "not_found" });
  const r = await api<ArticleData>(req, `/api/a/${encodeURIComponent(board)}/${encodeURIComponent(pid)}`);
  if (r.kind !== "ok") return fail(res, r);
  const d = r.data;
  res.setHeader("Cache-Control", "public, max-age=60");
  res.status(200).json({
    net: d.article.net,
    up: d.article.up,
    down: d.article.down,
    arrow: d.article.arrow,
    deleted: d.article.deleted_on_ptt,
    previews: d.previews ?? [],
    shortlinks: d.shortlinks ?? [],
    image_direct: d.image_direct ?? {},
    heat: d.heat,
    related: d.related,
  });
}
