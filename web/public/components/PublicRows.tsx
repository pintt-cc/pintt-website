// 公開文章列表（不需登入）：看板「全部」、分類頁、話題頁共用。版面同會員的全部文章（ArticleRow）。
import ArticleRow, { type Row } from "./ArticleRow";
import Pager from "./Pager";
import { directImage } from "@/lib/format";
import type { Item } from "@/lib/types";

export function toRow(a: Item): Row {
  return {
    id: a.id, board: a.board, board_title: a.board_title, ptt_id: a.ptt_id, title: a.title, author: a.author, posted_ts: a.posted_ts,
    hot: a.hot_at !== null, net: a.net, up: a.up, down: a.down, arrow: a.arrow, deleted_on_ptt: a.deleted_on_ptt,
    excerpt: a.excerpt ?? null,
    // 右側縮圖：本站縮圖優先，其次第一張原圖（ArticleRow 會轉成小圖）；文章沒有圖就用新聞連結的預覽縮圖
    thumb: a.thumbs?.find((t) => !!t) ?? a.images[0] ?? a.previews?.[0]?.src ?? null,
    thumb_fb: a.images[0] ?? a.previews?.[0]?.src ?? null,
    preview_thumb: a.previews?.[0]?.src ?? null,
    // 放大檢視：原圖在前，連結預覽的縮圖接在後面（同首頁卡片 Thumbs）
    gallery: [
      ...a.images.map((u, i) => ({ src: directImage(u) ?? a.thumbs?.[i] ?? "", href: u })),
      ...(a.previews ?? []).map((p) => ({ src: p.src, href: p.href, noReferrer: true })),
    ].filter((x, i, all) => x.src && all.findIndex((y) => y.href === x.href) === i),
    thumb_ratio: a.ratios?.find((x) => x > 0) ?? null,
  };
}

export default function PublicRows({ items, page, pages, hasMore, href, empty = "這裡還沒有文章。", pager = true }: {
  items: Item[]; page: number; pages?: number; hasMore: boolean; href: (n: number) => string; empty?: string;
  /** false：不顯示頁碼（同一頁分成幾段時，頁碼只放最後） */
  pager?: boolean;
}) {
  if (items.length === 0) return <div className="empty">{empty}</div>;
  return (
    <>
      <section className="mlist" aria-label="文章列表">
        {items.map((a) => <ArticleRow key={a.id} r={toRow(a)} board={a.board} />)}
      </section>
      {pager && <Pager page={page} pages={pages} hasMore={hasMore} href={href} />}
    </>
  );
}
