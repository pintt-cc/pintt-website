// 爆文排行（網址 /fastest）：最快爆文（發文後幾分鐘淨推文到 100）、最熱爆文（現在推文最多）。
// 每一篇用首頁熱門文章的卡片，左邊是名次與「幾分鐘後爆文」。時間用推文自己的時間算（PTT 記到分鐘）。
import type { GetServerSideProps } from "next";
import Link from "next/link";
import Card from "@/components/Card";
import Dropdown from "@/components/Dropdown";
import Layout from "@/components/Layout";
import Pager from "@/components/Pager";
import RankTabs from "@/components/RankTabs";
import Status from "@/components/Status";
import { api, bbsFromCookie } from "@/lib/api";
import { num, span } from "@/lib/format";
import type { Fastest } from "@/lib/types";

type Props = { ok: true; bbs: boolean; data: Fastest } | { ok: false; bbs: boolean; kind: "maintenance" | "error" | "notfound" };

const RANGES: [string, string][] = [["today", "一天內"], ["week", "一週內"], ["month", "一個月內"]];

const SORTS: [string, string][] = [["fast", "最快爆文"], ["hot", "最熱爆文"]];

type Q = { range: string; sort: string; board: string | null };
function query(d: Q, over: Partial<Q & { page: number }> = {}) {
  const v = { page: 1, ...d, ...over };
  const p = new URLSearchParams();
  if (v.range !== "week") p.set("range", v.range);
  if (v.sort !== "fast") p.set("sort", v.sort);
  if (v.board) p.set("board", v.board);
  if (v.page > 1) p.set("page", String(v.page));
  const s = p.toString();
  return s ? `?${s}` : "";
}

export const getServerSideProps: GetServerSideProps<Props> = async ({ req, res, query: q }) => {
  const bbs = bbsFromCookie(req);
  const p = new URLSearchParams();
  for (const k of ["range", "sort", "board", "page"]) if (typeof q[k] === "string") p.set(k, q[k] as string);
  // 頁碼不是數字時 API 會拒絕整個請求：當成第一頁
  if (!/^\d{1,3}$/.test(p.get("page") ?? "")) p.delete("page");
  const r = await api<Fastest>(req, `/api/fastest?${p}`);
  if (r.kind === "ok") return { props: { ok: true, bbs, data: r.data } };
  const kind = r.kind === "maintenance" ? "maintenance" as const : r.kind === "notfound" ? "notfound" as const : "error" as const;
  res.statusCode = kind === "maintenance" ? 503 : kind === "notfound" ? 404 : 502;
  return { props: { ok: false, bbs, kind } };
};

export default function FastestPage(p: Props) {
  if (!p.ok) return <Status kind={p.kind} bbs={p.bbs} />;
  const d = p.data;
  const self = query(d, { page: d.page });
  const hottest = d.sort === "hot";
  // 選了看板但這段時間它沒有爆文：照樣列出來，才看得出目前選的是什麼
  const boards = d.board && !d.boards.some((b) => b.name === d.board) ? [...d.boards, { name: d.board, title: d.board, n: 0 }] : d.boards;
  return (
    <Layout title="PTT 爆文排行：最快爆文、最熱爆文 · PinTT" bbs={p.bbs} site={d.site} boards={d.nav_boards} noindex={self !== "" || d.items.length === 0}
            meta={{ path: `/fastest${self}`, description: `PTT 爆文排行：哪些文章爆得最快（發文後幾分鐘淨推文就到 ${d.hot_net}）、哪些推文最多，可依看板與時間範圍篩選。與 PTT 官方無關。` }}>
      <div className="wrap" style={{ paddingTop: 28, paddingBottom: 64 }}>
        <div className="titlebar inline">
          <div className="titlebar-head"><h1>PTT 爆文排行</h1><span className="muted">{num(d.total)} 篇</span></div>
          <div className="filters-bar">
            <RankTabs on="fastest" links={!!d.site.links} />
            <Dropdown label="排序" value={d.sort} options={SORTS.map(([k, l]) => ({ key: k, label: l, href: `/fastest${query(d, { sort: k })}` }))} />
            <Dropdown label="時間範圍" value={d.range} options={RANGES.map(([k, l]) => ({ key: k, label: l, href: `/fastest${query(d, { range: k })}` }))} />
          </div>
        </div>
        <nav className="chips-row meme-boards" aria-label="看板">
          <Link href={`/fastest${query(d, { board: null })}`} className={`chip${d.board ? "" : " on"}`}>全部看板</Link>
          {boards.map((b) => <Link key={b.name} href={`/fastest${query(d, { board: b.name })}`} className={`chip${d.board === b.name ? " on" : ""}`}>{b.title} <span className="muted">{b.n}</span></Link>)}
        </nav>
        <p className="muted meme-note">
          {hottest ? "依現在的淨推文（推 − 噓）排行；" : ""}「幾分鐘後爆文」是發文後淨推文到 {d.hot_net} 花的時間，用每則推文的時間算（PTT 只記到分鐘）。實況、閒聊這類例行文章不列。
        </p>
        {d.items.length === 0
          ? <div className="empty">這段時間還沒有爆文。<br />試試「一個月內」{d.board ? "或其他看板" : ""}。</div>
          : (
            <ol className="hr-list">
              {d.items.map((a, i) => (
                <li key={a.id} className="hr-row">
                  {/* 名次與幾分鐘後爆文：一行、不換行；手機上放在卡片上面 */}
                  <div className="hr-side"><b className="lk-rank">{a.rank}</b><span>{span(a.mins)}後爆文</span></div>
                  <Card a={a} index={i} />
                </li>
              ))}
            </ol>
          )}
        <div style={{ marginTop: 20 }}><Pager page={d.page} hasMore={d.has_more} href={(n) => `/fastest${query(d, { page: n })}`} /></div>
      </div>
    </Layout>
  );
}
