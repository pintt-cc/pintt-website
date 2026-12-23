// App（pintt-app）用的共用函式：把網站的資料縮成 App 清單要的欄位。App 自己排版，不需要網站版面用的資料
import type { NextApiResponse } from "next";
import type { ApiResult } from "@/lib/api";
import type { Item } from "@/lib/types";

export const one = (v: string | string[] | undefined) => (Array.isArray(v) ? v[0] : v);
export const validBoard = (b: string) => /^[A-Za-z0-9_-]{1,12}$/.test(b);

/** 一篇熱門文章（封面故事、熱門清單、搜尋結果） */
export function appItem(it: Item) {
  return {
    board: it.board,
    board_title: it.board_title,
    ptt_id: it.ptt_id,
    title: it.title,
    posted_ts: it.posted_ts,
    net: it.net,
    up: it.up,
    down: it.down,
    arrow: it.arrow,
    // 即時熱門：最近一小時推文增加多少（只有 sort=trend 有）
    gain: it.gain ?? null,
    deleted: it.deleted_on_ptt,
    image_count: it.image_count,
    // 卡片縮圖：本站做的小張 WebP；沒有的話用連結預覽的縮圖
    thumb: it.thumbs?.find((t) => !!t) ?? it.previews?.[0]?.src ?? null,
    // 原圖網址（App 沒有縮圖時自己抓）
    images: (it.images ?? []).slice(0, 4),
    // 熱度曲線（淨推數，舊到新）
    heat: (it.heat ?? []).slice(-24).map(([, n]) => n),
    // 前幾則推文（ID 已遮蔽，App 只顯示內容）
    top: (it.top ?? []).slice(0, 3).map((p) => ({ tag: p.tag, content: p.content })),
  };
}

/** 失敗時的回應（維護中 503、找不到 404、下架 410、其他 502） */
export function fail(res: NextApiResponse, r: Exclude<ApiResult<unknown>, { kind: "ok" }>) {
  res.setHeader("Cache-Control", "no-store");
  if (r.kind === "maintenance") return res.status(503).json({ error: "maintenance", message: r.message, ends_at: r.ends_at });
  if (r.kind === "notfound") return res.status(404).json({ error: "not_found" });
  if (r.kind === "expired") return res.status(410).json({ error: "expired" });
  return res.status(502).json({ error: "upstream" });
}
