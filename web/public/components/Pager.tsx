// 分頁：上一頁、頁碼（1 … 4 5 [6] 7 8 … 20）、下一頁。pages 不知道時只用 hasMore 判斷有沒有下一頁。
import Link from "next/link";

export default function Pager({ page, pages, hasMore, href }: { page: number; pages?: number; hasMore: boolean; href: (p: number) => string }) {
  const last = Math.max(page, pages ?? (hasMore ? page + 1 : page));
  if (last <= 1) return null;
  const nums: (number | "gap")[] = [];
  const from = Math.max(1, Math.min(page - 2, last - 4));
  const to = Math.min(last, Math.max(page + 2, 5));
  if (from > 1) nums.push(1);
  if (from > 2) nums.push("gap");
  for (let i = from; i <= to; i++) nums.push(i);
  if (to < last - 1) nums.push("gap");
  if (to < last) nums.push(last);
  return (
    <nav className="pager" aria-label="分頁">
      {page > 1 && <Link className="btn" href={href(page - 1)} rel="prev">‹ 上一頁</Link>}
      {nums.map((n, i) => n === "gap"
        ? <span key={`g${i}`} className="pg-gap" aria-hidden="true">…</span>
        : <Link key={n} className={"btn pg" + (n === page ? " on" : "")} href={href(n)} aria-current={n === page ? "page" : undefined}>{n}</Link>)}
      {page < last && <Link className="btn" href={href(page + 1)} rel="next">下一頁 ›</Link>}
    </nav>
  );
}
