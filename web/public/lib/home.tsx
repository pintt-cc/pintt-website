import type { GetServerSideProps } from "next";
import Link from "next/link";
import Dropdown from "@/components/Dropdown";
import Card from "@/components/Card";
import Layout from "@/components/Layout";
import MemberBoard from "@/components/MemberBoard";
import PublicRows from "@/components/PublicRows";
import Pager from "@/components/Pager";
import Status from "@/components/Status";
import { api, bbsFromCookie } from "@/lib/api";
import { articleHref, titleOf, pageParam } from "@/lib/format";
import type { Home } from "@/lib/types";
import { CatsPanel, DaysPanel, TrendingPanel, taipeiToday } from "@/lib/day";

type Props =
  | { ok: true; bbs: boolean; data: Home; board: string | null; range: string; sort: string; view: string; page: number; today: string }
  | { ok: false; bbs: boolean; kind: "maintenance" | "notfound" | "error"; message?: string; endsAt?: string | null };

const RANGES: [string, string][] = [["today", "一天內"], ["week", "一週內"], ["month", "一個月內"]];
// 看板的「全部文章」移除「一天內」，提供一週內／一個月內／不限時間
const ALL_RANGES: [string, string][] = [["week", "一週內"], ["month", "一個月內"], ["all", "不限時間"]];
const RANGE_LABEL: Record<string, string> = { today: "一天內", week: "一週內", month: "一個月內", all: "" };
const one = (v: string | string[] | undefined) => (Array.isArray(v) ? v[0] : v);

export const getHomeProps: GetServerSideProps<Props> = async ({ req, res, query, params }) => {
  const bbs = bbsFromCookie(req);
  const board = one(params?.board as string | undefined) ?? null;
  // 預設：最新、一週內
  // 看板頁：爆文（預設）或全部文章（會員）
  const view = board && one(query.view) === "all" ? "all" : "hot";
  // 排序。首頁與看板的第一個分頁預設「即時」：最近一小時推文增加最多的在前，還沒爆的也列（一進來就知道現在在燒什麼）；
  // 「最爆」「最新」只列爆文。全部文章沒有「即時」，預設最新
  const qsort = one(query.sort);
  const sort = qsort === "hot" ? "hot" : qsort === "new" ? "new" : view === "all" ? "new" : "trend";
  const trend = sort === "trend";
  // 全部：預設不限時間（讓搜尋引擎能從第 1 頁一路翻到最舊的文章）；爆文：預設一週內；即時：固定看最近一天
  const range = trend ? "today"
    : (view === "all" ? ALL_RANGES : RANGES).some(([k]) => k === one(query.range)) ? one(query.range)! : view === "all" ? "all" : "week";
  // 會員的「全部文章」最多 1000 頁；公開列表（爆文、沒登入時的全部文章）最多 500 頁
  const page = pageParam(query.page, view === "all" ? 1000 : 500);
  const PUBLIC_MAX = 500;
  // 全部：伺服器端先取公開文章（不需登入、搜尋引擎看得到）；會員在瀏覽器再換成依權限的完整列表
  const qs = new URLSearchParams({ range, sort, page: String(Math.min(page, PUBLIC_MAX)) });
  if (view === "all" || trend) qs.set("all", "1");
  if (board) qs.set("board", board);
  const r = await api<Home>(req, `/api/home?${qs}`);
  if (r.kind === "ok") {
    if (board && view === "hot" && trend && page === 1 && r.data.items.length === 0) {
      return { redirect: { destination: `/b/${encodeURIComponent(board)}/all`, permanent: false } };
    }
    // 第 501 頁以後只有會員列表有：公開的替代列表給空的（不要把第 500 頁的內容顯示在第 501 頁的網址下）
    const data = page > PUBLIC_MAX ? { ...r.data, items: [], has_more: false, page } : r.data;
    return { props: { ok: true, bbs, data, board, range, sort, view, page, today: taipeiToday() } };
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
  const { data, board, range, sort, view, page } = p;
  const boardTitle = board ? data.board_title ?? board : null;
  const base = board ? (view === "all" ? `/b/${board}/all` : `/b/${board}`) : "/";
  const trend = sort === "trend";
  const defRange = view === "all" ? "all" : "week";
  const defSort = view === "all" ? "new" : "trend";
  const link = (o: Record<string, string | number>) => {
    const q = new URLSearchParams({ range, sort, ...Object.fromEntries(Object.entries(o).map(([k, v]) => [k, String(v)])) });
    // 即時固定看最近一天：不帶時間範圍
    if (q.get("range") === defRange || q.get("sort") === "trend") q.delete("range");
    if (q.get("sort") === defSort) q.delete("sort");
    if (q.get("page") === "1") q.delete("page");
    const s = q.toString();
    return s ? `${base}?${s}` : base;
  };
  const variant = view === "all" ? sort !== defSort || range !== defRange : !trend;
  // 手機一行放不下時只留看板名（時間範圍、熱門或全部在旁邊的選單看得到）
  const headRest = trend ? "即時熱門" : `${RANGE_LABEL[range] ?? ""}${view === "all" ? "全部文章" : "爆文"}`;
  const heading = trend ? `${boardTitle ? boardTitle + "板" : "PTT "}即時熱門`
    : `${boardTitle ? boardTitle + "板" : ""}${RANGE_LABEL[range] ?? ""}${view === "all" ? "全部文章" : "爆文"}`;
  const siteBase = (data.site?.base_url ?? "").replace(/\/$/, "");
  const ldBase = /^https:\/\/[A-Za-z0-9.-]+$/.test(siteBase) ? siteBase : "https://pintt.cc";
  const homeLd: Record<string, unknown>[] = view === "hot" && page === 1 && data.items.length > 0
    ? [
        {
          "@context": "https://schema.org",
          "@type": "CollectionPage",
          name: `${heading} · PinTT`,
          url: `${ldBase}${base}`,
          mainEntity: {
            "@type": "ItemList",
            itemListElement: data.items.slice(0, 10).map((it, idx) => ({
              "@type": "ListItem",
              position: idx + 1,
              url: `${ldBase}${articleHref(it.board, it.ptt_id)}`,
              name: titleOf(it.title),
            })),
          },
        },
        ...(board
          ? [{
              "@context": "https://schema.org",
              "@type": "BreadcrumbList",
              itemListElement: [
                { "@type": "ListItem", position: 1, name: "PinTT", item: `${ldBase}/` },
                { "@type": "ListItem", position: 2, name: `${boardTitle} (${board})`, item: `${ldBase}/b/${board}` },
              ],
            }]
          : []),
      ]
    : [];
  return (
    <Layout title={`${heading} · PinTT`} bbs={p.bbs} site={data.site} boards={data.boards} activeBoard={board} ticker={data.ticker}
            jsonLd={homeLd.length > 0 ? homeLd : undefined}
            rss={board ? { href: `/b/${board}/rss.xml`, title: `PinTT ${boardTitle}板熱門文章` } : undefined}
            noindex={variant || (data.items.length === 0 && (Boolean(board) || page > 1))}
            meta={{ path: link({ page }), description: boardTitle ? (view === "all" ? `PTT ${boardTitle}板（${board}）全部文章列表，第 ${page} 頁：推噓統計、內文預覽。與 PTT 官方無關。` : `PTT ${boardTitle}板（${board}）近期熱門文章整理：熱度曲線、推噓統計、推文整理。與 PTT 官方無關。`) : undefined }}>
      <div className="wrap layout">
        <main className="main">
          <div className="titlebar inline">
            <div className="titlebar-head">
              <h1>{boardTitle ? <>{boardTitle}板<span className="h-rest">{headRest}</span></> : heading}</h1>
            </div>
            <div className="filters-bar">
              {board && (
                <nav className="seg" aria-label="顯示">
                  {/* 切換時保留排序與時間範圍（「不限時間」只有全部文章有） */}
                  <Link href={`/b/${board}`} className={view === "hot" ? "on" : ""}>熱門</Link>
                  <Link href={`/b/${board}/all?${new URLSearchParams({ ...(range !== "all" && range !== "today" ? { range } : {}), ...(sort === "hot" ? { sort } : {}) })}`.replace(/\?$/, "")} className={view === "all" ? "on" : ""}>全部</Link>
                  <Link href={`/b/${board}/stats`}>數據</Link>
                </nav>
              )}
              <Dropdown label="排序" value={sort} options={[
                ...(view === "hot" ? [{ key: "trend", label: "即時", href: link({ sort: "trend", page: 1 }) }] : []),
                { key: "hot", label: "最爆", href: link({ sort: "hot", range: trend ? "week" : range, page: 1 }) },
                { key: "new", label: view === "hot" ? "最新爆文" : "最新", href: link({ sort: "new", range: trend ? "week" : range, page: 1 }) },
              ]} />
              {/* 即時固定看最近一天：選更長的時間就換成那段時間的「最爆」 */}
              <Dropdown label="時間範圍" value={range} options={(view === "all" ? ALL_RANGES : RANGES).map(([k, label]) => (
                { key: k, label, href: link({ range: k, page: 1, ...(trend && k !== range ? { sort: "hot" } : {}) }) }))} />
            </div>
          </div>
          {view === "all" && board && (
            <MemberBoard board={board} sort={sort} range={range} page={page} pageHref={(n) => link({ page: n })}
                         fallback={<PublicRows items={data.items} page={data.page} pages={data.pages} hasMore={data.has_more} href={(n) => link({ page: n })} empty="這段時間沒有公開的文章。" />} />
          )}
          {view === "hot" && data.items.length === 0 && <div className="empty">{trend ? "最近一天還沒有熱門文章。" : "這段時間還沒有爆文。"}<br />試試{trend ? "「最爆」" : "「一個月內」"}{board ? "或「全部文章」" : ""}。</div>}
          {view === "hot" && data.items.map((a, i) => <Card key={a.id} a={a} index={i} />)}
          {view === "hot" && <Pager page={data.page} pages={data.pages} hasMore={data.has_more} href={(n) => link({ page: n })} />}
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
          {(data.trending_topics?.length ?? 0) > 0 && <TrendingPanel topics={data.trending_topics!} />}
          {board && (data.categories?.length ?? 0) > 0 && <CatsPanel board={board} boardTitle={boardTitle} cats={data.categories!} />}
          <section className="panel ranks">
            <h2>排行榜</h2>
            <div className="chips-row">
              <Link href="/fastest" className="chip">最快爆文</Link>
              {data.site.links && <Link href="/links" className="chip">轉貼排行</Link>}
              {data.site.memes && <Link href="/memes" className="chip">梗圖牆</Link>}
              {board && <Link href={`/b/${board}/stats`} className="chip">{boardTitle}板數據</Link>}
            </div>
          </section>
          <DaysPanel board={board} boardTitle={boardTitle} from={p.today} />
          <section className="panel">
            <h2>是你的文章或推文？</h2>
            <p className="muted" style={{ margin: 0, lineHeight: 1.7, fontSize: 14 }}>可以線上申請刪除整篇文章、遮蔽某篇裡你的推文，或遮蔽你在全站的文章與推文（推文保留位置、內容隱藏）。</p>
            <Link href="/request" rel="nofollow" style={{ color: "var(--hot)", fontWeight: 700, fontSize: 14 }}>線上申請刪除／遮蔽 ›</Link>
          </section>
          <p className="muted" style={{ fontSize: 13, lineHeight: 1.7, margin: "0 4px" }}>PinTT 公開展示 PTT 爆文與推文超過 5 則的文章，提供更好讀的介面。每篇都附原文連結，不顯示 IP，圖片只連到原圖。</p>
        </aside>
      </div>
    </Layout>
  );
}
