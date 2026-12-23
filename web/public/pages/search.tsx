// 搜尋文章（標題，預設也搜內文，可勾選搜推文）。沒登入：搜公開文章；登入：依會員權限搜看得到的所有文章。
// 多個關鍵字用空白分開，全部都要出現在同一個欄位裡。搜尋結果頁不給搜尋引擎收錄。
import type { GetServerSideProps } from "next";
import { pageParam } from "@/lib/format";
import Link from "next/link";
import { useRouter } from "next/router";
import { useEffect, useState } from "react";
import ArticleRow, { useRowAnchor, type Row } from "@/components/ArticleRow";
import Layout from "@/components/Layout";
import Pager from "@/components/Pager";
import { UnlockCard } from "@/components/MemberBoard";
import { api, bbsFromCookie } from "@/lib/api";
import { knownMe, loadMe, m, useMemberList, type MemberMe } from "@/lib/member";
import { topicHref } from "@/lib/day";
import type { Board, Brief, Site } from "@/lib/types";

type Result = { items: Row[]; page: number; has_more: boolean; pages?: number; total?: number };
type PubItem = Omit<Row, "hot"> & { hot_at: string | null };
type Props = {
  bbs: boolean; q: string; board: string; page: number; pushes: boolean; body: boolean; pub: Result | null; error: string;
  /** 搜尋詞剛好是某個話題（或它的別名） */
  topic: { t: string; n: number } | null;
  site: Site | null; boards: Board[]; ticker: Brief[];
};

const one = (v: string | string[] | undefined) => (Array.isArray(v) ? v[0] : v) ?? "";
const validBoard = (b: string) => /^[A-Za-z0-9_-]{1,32}$/.test(b);

export const getServerSideProps: GetServerSideProps<Props> = async ({ req, query }) => {
  const bbs = bbsFromCookie(req);
  const q = one(query.q).trim().slice(0, 50);
  const board = validBoard(one(query.board)) ? one(query.board) : "";
  const page = pageParam(query.page, 50);
  const pushes = one(query.pushes) === "1";
  // 內文預設要搜；網址帶 body=0 才不搜
  const body = one(query.body) !== "0";
  // 看板列、跑馬燈（和其他頁面一樣）與搜尋結果同時取
  const siteP = api<{ site: Site; boards: Board[]; ticker?: Brief[] }>(req, "/api/site?ticker=1");
  const qs = new URLSearchParams({ q, page: String(page) });
  if (board) qs.set("board", board);
  if (pushes) qs.set("pushes", "1");
  if (body) qs.set("body", "1");
  const [sr, r] = await Promise.all([
    siteP,
    q ? api<{ items: PubItem[]; page: number; has_more: boolean; pages?: number; total?: number; topic?: { t: string; n: number } | null }>(req, `/api/search?${qs}`) : Promise.resolve(null),
  ]);
  const common = sr.kind === "ok"
    ? { site: sr.data.site, boards: sr.data.boards, ticker: sr.data.ticker ?? [] }
    : { site: null, boards: [], ticker: [] };
  if (!r) return { props: { bbs, q, board, page, pushes, body, pub: null, error: "", topic: null, ...common } };
  if (r.kind !== "ok") {
    const error = r.kind === "maintenance" ? "網站維護中，請稍後再試。"
      : r.kind === "error" && r.status === 504 ? "搜尋時間過長，請指定看板、縮小範圍或取消推文搜尋。"
      : r.kind === "error" && r.status === 429 ? "搜尋忙碌中，請稍後再試。"
      : "搜尋失敗，請稍後再試。";
    return { props: { bbs, q, board, page, pushes, body, pub: null, error, topic: null, ...common } };
  }
  const { topic = null, ...rest } = r.data;
  const pub: Result = { ...rest, items: rest.items.map(({ hot_at, ...x }) => ({ ...x, hot: hot_at !== null })) };
  return { props: { bbs, q, board, page, pushes, body, pub, error: "", topic, ...common } };
};

export default function Search({ bbs, q, board, page, pushes, body, pub, error, topic, site, boards, ticker }: Props) {
  const router = useRouter();
  const [text, setText] = useState(q);
  const [me, setMe] = useState<MemberMe | null | undefined>(knownMe);
  const memKey = `/search?${new URLSearchParams({ q, page: String(page), ...(board ? { board } : {}), ...(pushes ? { pushes: "1" } : {}), ...(body ? { body: "1" } : {}) })}`;
  const { data: mem, error: memberError } = useMemberList<Result>(me, q ? memKey : "");
  useRowAnchor(mem?.items);
  const memErr = memberError?.message ?? "";
  useEffect(() => setText(q), [q]);
  useEffect(() => { loadMe().then(setMe); }, []);

  const res = me ? mem : pub;
  const href = (p: number) => {
    const s = new URLSearchParams({ q });
    if (board) s.set("board", board);
    if (pushes) s.set("pushes", "1");
    if (!body) s.set("body", "0");
    if (p > 1) s.set("page", String(p));
    return `/search?${s}`;
  };
  // 搜尋範圍：全站，或指定一個看板（換範圍時，已輸入的關鍵字直接用新範圍再搜一次）
  const go = (b: string, withPushes = pushes, withBody = body) => {
    const s = new URLSearchParams();
    if (text.trim()) s.set("q", text.trim());
    if (b) s.set("board", b);
    if (withPushes) s.set("pushes", "1");
    if (!withBody) s.set("body", "0");
    const qs = s.toString();
    router.push(qs ? `/search?${qs}` : "/search");
  };
  const submit = (e: React.FormEvent) => {
    e.preventDefault();
    if (text.trim()) go(board);
  };
  // 下拉選單的看板：導覽列的看板，加上目前指定、但不在導覽列裡的看板
  const options = board && !boards.some((b) => b.name === board) ? [...boards, { name: board, title: board }] : boards;
  const [pick, setPick] = useState(board || options[0]?.name || "");
  useEffect(() => { if (board) setPick(board); }, [board]);
  const boardTitle = options.find((b) => b.name === board)?.title ?? board;
  const where = board ? `${boardTitle}板` : "全站";
  // 搜尋的欄位：標題一定搜；內文、推文看勾選
  const fields = ["標題", ...(body ? ["內文"] : []), ...(pushes ? ["推文"] : [])];
  return (
    <Layout title={q ? `搜尋「${q}」 · PinTT` : "搜尋文章 · PinTT"} bbs={bbs} site={site ?? undefined} boards={boards} ticker={ticker}
            activeBoard={board || null} noindex>
      <div className="wrap search-page">
        <section className="panel search-box">
          <h1>搜尋文章</h1>
          <div className="search-scope">
            <span className="muted small">搜尋範圍</span>
            <div className="seg" role="radiogroup" aria-label="搜尋範圍">
              <button type="button" role="radio" aria-checked={!board} className={!board ? "on" : ""} onClick={() => board && go("")}>全站</button>
              <button type="button" role="radio" aria-checked={!!board} className={board ? "on" : ""} onClick={() => !board && pick && go(pick)}>指定看板</button>
            </div>
            {/* 全站時不顯示看板選單（按「指定看板」才出現） */}
            {board && options.length > 0 && (
              <select className="search-board" value={board} aria-label="看板（選了就只搜這個看板）"
                      onChange={(e) => { setPick(e.target.value); go(e.target.value); }}>
                {options.map((b) => <option key={b.name} value={b.name}>{b.title}（{b.name}）</option>)}
              </select>
            )}
            <div className="search-opts">
              <label className="search-opt">
                <input type="checkbox" checked={body} onChange={(e) => go(board, pushes, e.target.checked)} />
                也搜尋文章內容
              </label>
              <label className="search-opt">
                <input type="checkbox" checked={pushes} onChange={(e) => go(board, e.target.checked)} />
                也搜尋推文內容
              </label>
            </div>
          </div>
          <form onSubmit={submit} role="search" className="search-form">
            <label className="bsearch">
              <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" aria-hidden="true"><circle cx="11" cy="11" r="7" /><path d="m20 20-4-4" /></svg>
              <input value={text} onChange={(e) => setText(e.target.value)} maxLength={50} autoFocus={!q} enterKeyHint="search"
                     placeholder={`在${where}搜尋${fields.join("、")}`} aria-label="搜尋關鍵字" />
            </label>
            <button type="submit" className="btn primary">搜尋</button>
          </form>
          <p className="muted small" style={{ margin: 0 }}>
            搜尋{fields.join("、")}；多個關鍵字用空白分開，全部都要出現{pushes && "（推文是同一則裡全部出現）"}，例如「台積電 美國」。
            {me === null && " 目前只搜尋公開文章（爆文與推文超過 5 則的文章）；登入後依帳號權限可以搜到更多文章。"}
          </p>
        </section>
        {topic && page === 1 && (
          <Link href={topicHref(topic.t)} className="panel topic-hit">
            <span className="muted small">話題</span>
            <strong>{topic.t}</strong>
            <span className="muted small">整理了 {topic.n} 篇跨看板的相關文章 ›</span>
          </Link>
        )}
        {me === null && q && <UnlockCard compact />}
        {!me && error && <div className="empty">{error}</div>}
        {memErr && <div className="empty">{memErr}</div>}
        {q && (me || !error) && !memErr && (!res ? <div className="empty">搜尋中…</div> : (
          <section className="mlist" aria-label="搜尋結果">
            <div className="search-head muted small">在{where}的{fields.join("、")}搜尋「{q}」{res.total ? `，共 ${res.total} 篇` : ""}{res.items.length > 0 && `，第 ${res.page} 頁`}</div>
            {res.items.length === 0
              ? <div className="empty">{where}找不到{fields.join("、")}含「{q}」的文章。{board && <> <a href="#" onClick={(e) => { e.preventDefault(); go(""); }}>改搜全站</a></>}</div>
              : res.items.map((r) => <ArticleRow key={r.id} r={r} board={r.board ?? board} boardTitle={boardTitle} />)}
            <Pager page={res.page} pages={res.pages} hasMore={res.has_more} href={href} />
          </section>
        ))}
        {board && me && <OldSearch board={board} boardTitle={boardTitle} q={q} />}
      </div>
    </Layout>
  );
}

type OldItem = { board: string; ptt_id: string; title: string; author: string; posted_ts: string; net: number; hot: boolean };

/** 舊文搜尋（會員）：搜尋已搬到冷儲存的文章；指定看板與年份，第一次要排隊取回那一年的文章清單 */
function OldSearch({ board, boardTitle, q }: { board: string; boardTitle: string; q: string }) {
  const thisYear = new Date().getFullYear();
  const [year, setYear] = useState(thisYear - 1);
  const [text, setText] = useState(q);
  const [run, setRun] = useState<{ year: number; q: string; n: number } | null>(null);
  const [state, setState] = useState<{ wait?: string; items?: OldItem[]; total?: number; months?: number; err?: string } | null>(null);
  useEffect(() => {
    if (!run) return;
    let stop = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    setState((s) => (s?.wait ? s : { wait: "搜尋中…" }));
    m<any>("GET", `/archive-search?${new URLSearchParams({ board, year: String(run.year), q: run.q })}`)
      .then((r) => {
        if (stop) return;
        if (r?.status === "restoring") {
          // 最多等 10 分鐘（60 次）；還沒好就停下來，讓使用者自己再按一次搜尋
          if (run.n >= 60) {
            setState({ err: "取回的時間比預期久，請稍後再按一次搜尋。" });
            return;
          }
          setState({ wait: `${r.message}${r.ahead > 0 ? `（前面還有 ${r.ahead} 個）` : ""}` });
          timer = setTimeout(() => setRun((x) => (x ? { ...x, n: x.n + 1 } : x)), 10_000);
        } else if (r?.too_large) {
          setState({ err: r.message });
        } else {
          setState({ items: r.items, total: r.total, months: r.months });
        }
      })
      .catch((e) => { if (!stop) setState({ err: e.message }); });
    return () => { stop = true; if (timer) clearTimeout(timer); };
  }, [run, board]);
  const years = Array.from({ length: thisYear - 2004 }, (_, i) => thisYear - i);
  return (
    <section className="panel search-box old-search" aria-label="舊文搜尋">
      <div className="muted small">冷儲存舊文搜尋，只能在一個看板的一個年份裡找標題與作者；第一次要排隊取回，請稍候。</div>
      <form className="search-form" onSubmit={(e) => { e.preventDefault(); setRun({ year, q: text.trim(), n: 0 }); }}>
        <select value={year} onChange={(e) => setYear(Number(e.target.value))} aria-label="年份">
          {years.map((y) => <option key={y} value={y}>{y} 年</option>)}
        </select>
        <label className="bsearch">
          <input value={text} onChange={(e) => setText(e.target.value)} maxLength={50} placeholder={`在${boardTitle}板的舊文找標題或作者（空白 = 列出全部）`} />
        </label>
        <button type="submit">搜尋舊文</button>
      </form>
      {state?.wait && <div className="empty">{state.wait}</div>}
      {state?.err && <div className="empty">{state.err}</div>}
      {state?.items && (state.months === 0
        ? <div className="empty">{run?.year} 年{boardTitle}板沒有存在冷儲存的舊文。</div>
        : state.items.length === 0
          ? <div className="empty">找不到符合的舊文。</div>
          : <ul className="old-results">
              <li className="muted small">共 {state.total} 篇{(state.total ?? 0) > state.items.length && `，顯示最新的 ${state.items.length} 篇`}</li>
              {state.items.map((it) => (
                <li key={it.ptt_id}>
                  <Link href={`/a/${encodeURIComponent(it.board)}/${encodeURIComponent(it.ptt_id)}`}>{it.title || "（無標題）"}</Link>
                  <span className="muted small"> · {it.author} · {it.posted_ts?.slice(0, 10)} · {it.hot ? "爆" : it.net}</span>
                </li>
              ))}
            </ul>)}
    </section>
  );
}
