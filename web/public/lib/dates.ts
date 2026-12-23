// 日期與列表頁網址的小工具（不依賴 Next.js：網站的頁面與共用畫面都用）

/** 台灣時間的今天（YYYY-MM-DD） */
export function taipeiToday(now = new Date()): string {
  return new Date(now.getTime() + 8 * 3600_000).toISOString().slice(0, 10);
}

/** 日期加減幾天（YYYY-MM-DD） */
export function shiftDay(d: string, n: number): string {
  const t = new Date(`${d}T00:00:00Z`);
  t.setUTCDate(t.getUTCDate() + n);
  return t.toISOString().slice(0, 10);
}

/** 月份加減（YYYY-MM） */
export function shiftMonth(m: string, n: number): string {
  const [y, mm] = m.split("-").map(Number);
  const t = new Date(Date.UTC(y, mm - 1 + n, 1));
  return t.toISOString().slice(0, 7);
}

/** 2026-12-20 → 2026年12月20日；2026-12 → 2026年12月；2026 → 2026年 */
export function dayLabel(d: string): string {
  const [y, m, dd] = d.split("-").map(Number);
  return dd ? `${y}年${m}月${dd}日` : m ? `${y}年${m}月` : `${y}年`;
}

export const dayHref = (board: string | null, d: string) => (board ? `/b/${board}/d/${d}` : `/d/${d}`);
export const periodHref = (board: string | null, p: string) => {
  const seg = p.length === 4 ? "y" : p.length === 7 ? "m" : "d";
  return board ? `/b/${board}/${seg}/${p}` : `/${seg}/${p}`;
};
export const catHref = (board: string, c: string) => `/b/${board}/t/${encodeURIComponent(c)}`;
export const topicHref = (t: string) => `/topic/${encodeURIComponent(t)}`;
