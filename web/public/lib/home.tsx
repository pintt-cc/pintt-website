import type { GetServerSideProps } from "next";
import Link from "next/link";
import Card from "@/components/Card";
import Layout from "@/components/Layout";
import MemberBoard, { UnlockCard } from "@/components/MemberBoard";
import Status from "@/components/Status";
import { api, bbsFromCookie } from "@/lib/api";
import { articleHref, titleOf } from "@/lib/format";
import type { Home } from "@/lib/types";

type Props =
  | { ok: true; bbs: boolean; data: Home; board: string | null; range: string; sort: string; view: string }
  | { ok: false; bbs: boolean; kind: "maintenance" | "notfound" | "error"; message?: string; endsAt?: string | null };

const RANGES: [string, string][] = [["today", "一天內"], ["week", "一週內"], ["month", "一個月內"]];
const one = (v: string | string[] | undefined) => (Array.isArray(v) ? v[0] : v);

export const getHomeProps: GetServerSideProps<Props> = async ({ req, res, query, params }) => {
  const bbs = bbsFromCookie(req);
  const board = one(params?.board as string | undefined) ?? null;
  // 預設：最新、一週內
  const range = RANGES.some(([k]) => k === one(query.range)) ? one(query.range)! : "week";
  const sort = one(query.sort) === "hot" ? "hot" : "new";
  // 看板頁：爆文（預設）或全部文章（會員）
  const view = board && one(query.view) === "all" ? "all" : "hot";
  const page = Math.max(1, Math.min(500, Number(one(query.page)) || 1));
  const qs = new URLSearchParams({ range, sort, page: String(page) });
  if (board) qs.set("board", board);
  const r = await api<Home>(req, `/api/home?${qs}`);
  if (r.kind === "ok") {
    return { props: { ok: true, bbs, data: r.data, board, range, sort, view } };
  }
  if (r.kind === "maintenance") {
    res.statusCode = 503;
    res.setHeader("Retry-After", "600");
    return { props: { ok: false, bbs, kind: "maintenance", message: r.message, endsAt: r.ends_at } };
  }
  res.statusCode = r.kind === "notfound" ? 404 : 502;
  return { props: { ok: false, bbs, kind: r.kind === "notfound" ? "notfound" : "error" } };
};

export default function HomePage(p: Props) {
  if (!p.ok) return <Status kind={p.kind} bbs={p.bbs} message={p.message} endsAt={p.endsAt} />;
  const { data, board, range, sort, view } = p;
  const boardTitle = board ? data.board_title ?? board : null;
  const base = board ? `/b/${board}` : "/";
  const link = (o: Record<string, string | number>) => {
    const q = new URLSearchParams({ range, sort, ...Object.fromEntries(Object.entries(o).map(([k, v]) => [k, String(v)])) });
    if (q.get("range") === "week") q.delete("range");
    if (q.get("sort") === "new") q.delete("sort");
    if (q.get("page") === "1") q.delete("page");
    const s = q.toString();
    return s ? `${base}?${s}` : base;
  };
  const heading = view === "all"
    ? `${boardTitle}板・全部文章`
    : `${boardTitle ? boardTitle + "板" : ""}${{ today: "一天內", week: "一週內", month: "一個月內" }[range]}爆文`;
  return (
    <Layout title={`${heading} · PinTT`} bbs={p.bbs} site={data.site} boards={data.boards} activeBoard={board} ticker={data.ticker}
            meta={{ path: base, description: boardTitle ? `PTT ${boardTitle}板（${board}）近期熱門文章整理：熱度曲線、推噓統計、推文整理。與 PTT 官方無關。` : undefined }}>
      <div className="wrap layout">
        <main className="main">
          <div className="titlebar">
            <div style={{ display: "flex", alignItems: "center", gap: 12, flexWrap: "wrap" }}>
              <h1>{heading}</h1>
            </div>
            <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
              {board && (
                <nav className="seg" aria-label="顯示">
                  <Link href={`/b/${board}`} className={view === "hot" ? "on" : ""}>爆文</Link>
                  <Link href={`/b/${board}?view=all`} className={view === "all" ? "on" : ""}>全部文章</Link>
                </nav>
              )}
              {view === "hot" && <>
              <nav className="seg" aria-label="排序">
                <Link href={link({ sort: "hot", page: 1 })} className={sort === "hot" ? "on" : ""}>最爆</Link>
                <Link href={link({ sort: "new", page: 1 })} className={sort === "new" ? "on" : ""}>最新</Link>
              </nav>
              <nav className="seg" aria-label="時間範圍">
                {RANGES.map(([k, label]) => (
                  <Link key={k} href={link({ range: k, page: 1 })} className={range === k ? "on" : ""}>{label}</Link>
                ))}
              </nav>
              </>}
            </div>
          </div>
          {view === "all" && board && <MemberBoard board={board} />}
          {view === "hot" && board && <UnlockCard compact />}
          {view === "hot" && data.items.length === 0 && <div className="empty">這段時間還沒有爆文。<br />試試「一個月內」{board ? "或「全部文章」" : ""}。</div>}
          {view === "hot" && data.items.map((a, i) => <Card key={a.id} a={a} index={i} />)}
          {view === "hot" && (data.page > 1 || data.has_more) && (
            <div className="pager">
              {data.page > 1 && <Link className="btn" href={link({ page: data.page - 1 })}>‹ 上一頁</Link>}
              {data.has_more && <Link className="btn" href={link({ page: data.page + 1 })}>下一頁 ›</Link>}
            </div>
          )}
        </main>
        <aside className="aside">
          {data.rising.length > 0 && (
            <section className="panel rising">
              <h2><svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="var(--hot)" strokeWidth="2.2" aria-hidden="true"><path d="m3 17 6-6 4 4 8-8M15 7h6v6" /></svg>竄升最快</h2>
              {data.rising.map((r) => (
                <Link key={r.ptt_id} href={articleHref(r.board, r.ptt_id)}>
                  <span className="t">{titleOf(r.title)}</span>
                  <span className="s">{r.board_title} · <span className="g">▲ {r.gain}／小時</span> · 目前 {r.net}</span>
                </Link>
              ))}
            </section>
          )}
          <section className="panel">
            <h2>是你的文章或推文？</h2>
            <p className="muted" style={{ margin: 0, lineHeight: 1.7, fontSize: 14 }}>可以線上申請刪除整篇文章、遮蔽某篇裡你的推文，或遮蔽你在全站的文章與推文（推文保留位置、內容隱藏）。</p>
            <Link href="/request" rel="nofollow" style={{ color: "var(--hot)", fontWeight: 700, fontSize: 14 }}>線上申請刪除／遮蔽 ›</Link>
          </section>
          <p className="muted" style={{ fontSize: 13, lineHeight: 1.7, margin: "0 4px" }}>PinTT 僅公開展示近期 PTT 熱門文章，提供更好讀的介面。每篇都附原文連結，不顯示 IP，圖片只連到原圖。</p>
        </aside>
      </div>
    </Layout>
  );
}
