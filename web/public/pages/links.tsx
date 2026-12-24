// 轉貼排行：這段時間 PTT 上被轉貼、討論最熱的外部連結。每張卡片是連結的預覽，下面列出在討論它的文章。
// 卡片牆是不等高的瀑布牆：格線的列很細，每張卡片依自己的高度佔幾列，瀏覽器自動往最短的那一欄放，所以名次高的在上面。
// 卡片高度要看文字折幾行，伺服器端算不出來：載入後量一次（之後圖讀不到、視窗變寬窄再量）。沒有 JavaScript 時是對齊的格子。
// 「看更多連結」接著載入下一頁；沒有 JavaScript、搜尋引擎走的是一般的 ?page= 連結。
// 點卡片先跳出視窗（連結的預覽與討論它的文章），要去原始網站再按按鈕；每個連結也有自己的頁面 /link/<代號>。
import type { GetServerSideProps } from "next";
import Link from "next/link";
import { useEffect, useRef, useState, type MouseEvent } from "react";
import Dropdown from "@/components/Dropdown";
import Layout from "@/components/Layout";
import LinkDialog, { LinkArticles, LinkImage, linkSite } from "@/components/LinkView";
import RankTabs from "@/components/RankTabs";
import Status from "@/components/Status";
import { api, bbsFromCookie } from "@/lib/api";
import { linkHref, num } from "@/lib/format";
import type { SharedLink, SharedLinks } from "@/lib/types";

/** 瀑布牆一列的高度（px）；要和 styles 裡 .lk-wall.masonry 的 grid-auto-rows 一樣 */
const ROW = 4;

type Props = { ok: true; bbs: boolean; data: SharedLinks } | { ok: false; bbs: boolean; kind: "maintenance" | "error" | "notfound" };

const RANGES: [string, string][] = [["today", "今日"], ["week", "一週內"], ["month", "一個月內"]];
const SORTS: [string, string][] = [["hot", "討論最熱"], ["shares", "最多篇轉貼"]];

type Q = { range: string; sort: string; board: string | null };
function query(d: Q, over: Partial<Q & { page: number }> = {}) {
  const v = { page: 1, ...d, ...over };
  const p = new URLSearchParams();
  if (v.range !== "today") p.set("range", v.range);
  if (v.sort !== "hot") p.set("sort", v.sort);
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
  const r = await api<SharedLinks>(req, `/api/links?${p}`);
  if (r.kind === "ok") return { props: { ok: true, bbs, data: r.data } };
  const kind = r.kind === "maintenance" ? "maintenance" as const : r.kind === "notfound" ? "notfound" as const : "error" as const;
  res.statusCode = kind === "maintenance" ? 503 : kind === "notfound" ? 404 : 502;
  return { props: { ok: false, bbs, kind } };
};

function Card({ l, rank, onOpen }: { l: SharedLink; rank: number; onOpen: () => void }) {
  // 點卡片先開視窗；沒有 JavaScript、或用新分頁開（Ctrl、⌘、中鍵）時是連結頁
  const click = (e: MouseEvent) => {
    if (e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    onOpen();
  };
  return (
    <article className="lk-card">
      <Link className="lk-main" href={linkHref(l.id)} prefetch={false} onClick={click}>
        <LinkImage l={l} eager={rank <= 6} className="lk-img" />
        <span className="lk-site"><b className="lk-rank">{rank}</b>{linkSite(l)}</span>
        <strong className="lk-title">{l.title}</strong>
        {l.description && <span className="lk-desc">{l.description}</span>}
      </Link>
      <LinkArticles articles={l.articles} />
      {l.n > l.articles.length && <Link className="lk-more muted" href={linkHref(l.id)} prefetch={false}>還有 {l.n - l.articles.length} 篇 ›</Link>}
    </article>
  );
}

function Wall({ data }: { data: SharedLinks }) {
  const [items, setItems] = useState(data.items);
  const [page, setPage] = useState(data.page);
  const [more, setMore] = useState(data.has_more);
  const [state, setState] = useState<"" | "busy" | "fail">("");
  const [open, setOpen] = useState<SharedLink | null>(null);
  const wall = useRef<HTMLDivElement>(null);
  const start = (data.page - 1) * 30;
  // 每張卡片依高度佔幾列。直接改樣式（不經過 React）：量一次就排好，不用整面牆重畫
  useEffect(() => {
    const el = wall.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const gap = parseFloat(getComputedStyle(el).columnGap) || 14;
    const fit = (card: HTMLElement) => { card.style.gridRowEnd = `span ${Math.max(1, Math.ceil((card.offsetHeight + gap) / ROW))}`; };
    const cards = Array.from(el.children) as HTMLElement[];
    el.classList.add("masonry");
    cards.forEach(fit);
    const ro = new ResizeObserver((es) => es.forEach((e) => fit(e.target as HTMLElement)));
    cards.forEach((c) => ro.observe(c));
    return () => ro.disconnect();
  }, [items.length]);
  const load = async () => {
    setState("busy");
    try {
      const r = await fetch(`/api/app/links?${new URLSearchParams({ range: data.range, sort: data.sort, ...(data.board ? { board: data.board } : {}), page: String(page + 1) })}`);
      if (!r.ok) throw new Error();
      const d = (await r.json()) as { items: SharedLink[]; has_more: boolean };
      // 排名在兩次載入之間可能變動：已經有的不重複放
      setItems((v) => { const has = new Set(v.map((x) => x.id)); return [...v, ...d.items.filter((x) => !has.has(x.id))]; });
      setPage(page + 1); setMore(d.has_more); setState("");
    } catch { setState("fail"); }
  };
  return (
    <>
      <div className="lk-wall" ref={wall}>{items.map((l, i) => <Card key={l.id} l={l} rank={start + i + 1} onOpen={() => setOpen(l)} />)}</div>
      {open && <LinkDialog key={open.id} l={open} onClose={() => setOpen(null)} />}
      {more && (
        <div className="meme-more">
          {/* 沒有 JavaScript 或搜尋引擎：一般的下一頁連結 */}
          <a className="btn" href={`/links${query(data, { page: page + 1 })}`} onClick={(e) => { e.preventDefault(); if (state !== "busy") load(); }}>
            {state === "busy" ? "載入中…" : state === "fail" ? "載入失敗，再試一次" : "看更多連結"}
          </a>
        </div>
      )}
    </>
  );
}

export default function LinksPage(p: Props) {
  if (!p.ok) return <Status kind={p.kind} bbs={p.bbs} />;
  const d = p.data;
  const self = query(d, { page: d.page });
  // 選了看板但這段時間它沒有連結：照樣列出來，才看得出目前選的是什麼
  const boards = d.board && !d.boards.some((b) => b.name === d.board) ? [...d.boards, { name: d.board, title: d.board, n: 0 }] : d.boards;
  return (
    <Layout title="PTT 轉貼排行：鄉民都在轉什麼 · PinTT" bbs={p.bbs} site={d.site} boards={d.nav_boards} noindex={self !== "" || d.items.length === 0}
            meta={{ path: `/links${self}`, description: "PTT 今天被轉貼、討論最熱的新聞、影片與貼文：依討論熱度排行，每個連結都列出在討論它的文章。與 PTT 官方無關。" }}>
      <div className="wrap" style={{ paddingTop: 28, paddingBottom: 64 }}>
        <div className="titlebar inline">
          <div className="titlebar-head"><h1>PTT 轉貼排行</h1><span className="muted">{num(d.total)} 個連結</span></div>
          <div className="filters-bar">
            <RankTabs on="links" />
            <Dropdown label="排序" value={d.sort} options={SORTS.map(([k, l]) => ({ key: k, label: l, href: `/links${query(d, { sort: k })}` }))} />
            <Dropdown label="時間範圍" value={d.range} options={RANGES.map(([k, l]) => ({ key: k, label: l, href: `/links${query(d, { range: k })}` }))} />
          </div>
        </div>
        <nav className="chips-row meme-boards" aria-label="看板">
          <Link href={`/links${query(d, { board: null })}`} className={`chip${d.board ? "" : " on"}`}>全部看板</Link>
          {boards.map((b) => <Link key={b.name} href={`/links${query(d, { board: b.name })}`} className={`chip${d.board === b.name ? " on" : ""}`}>{b.title} <span className="muted">{b.n}</span></Link>)}
        </nav>
        <p className="muted meme-note">這段時間才開始有人貼的連結，依討論它的文章推文數合計排行。天天有人貼的常駐連結（行情表、賽程表）與例行文章不算。</p>
        {d.items.length === 0
          ? <div className="empty">這段時間還沒有夠熱的連結。<br />試試「一週內」{d.board ? "或其他看板" : ""}。</div>
          : <Wall key={self} data={d} />}
      </div>
    </Layout>
  );
}
