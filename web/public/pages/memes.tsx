// 梗圖牆：鄉民在推文裡反覆使用的圖，瀑布流排列。點圖看出處（用在哪些文章、當時的推文），每張都有自己的梗圖頁。
// 排版只用 CSS（grid 的列高跟著欄寬縮放，每張圖依比例佔幾列）：伺服器端就排好，載入後不會跳動。
import type { GetServerSideProps } from "next";
import Link from "next/link";
import { useState } from "react";
import Dropdown from "@/components/Dropdown";
import Layout from "@/components/Layout";
import { openLightbox } from "@/components/Lightbox";
import { memeLb, MemeTile } from "@/components/MemeView";
import Status from "@/components/Status";
import { api, bbsFromCookie } from "@/lib/api";
import { num } from "@/lib/format";
import type { Meme, Memes } from "@/lib/types";

type Props = { ok: true; bbs: boolean; data: Memes } | { ok: false; bbs: boolean; kind: "maintenance" | "error" | "notfound" };

const RANGES: [string, string][] = [["today", "今日"], ["week", "一週內"], ["month", "一個月內"], ["all", "不限時間"]];
const SORTS: [string, string][] = [["hot", "最多人用"], ["new", "最新"]];

function query(d: { range: string; sort: string; board: string | null; q: string }, over: Partial<{ range: string; sort: string; board: string | null; q: string; page: number }> = {}) {
  const v = { page: 1, ...d, ...over };
  const p = new URLSearchParams();
  if (v.range !== "week") p.set("range", v.range);
  if (v.sort !== "hot") p.set("sort", v.sort);
  if (v.board) p.set("board", v.board);
  if (v.q) p.set("q", v.q);
  if (v.page > 1) p.set("page", String(v.page));
  const s = p.toString();
  return s ? `?${s}` : "";
}

export const getServerSideProps: GetServerSideProps<Props> = async ({ req, res, query: q }) => {
  const bbs = bbsFromCookie(req);
  const p = new URLSearchParams();
  for (const k of ["range", "sort", "board", "q", "page"]) if (typeof q[k] === "string") p.set(k, q[k] as string);
  // 頁碼不是數字時 API 會拒絕整個請求：當成第一頁
  if (!/^\d{1,3}$/.test(p.get("page") ?? "")) p.delete("page");
  const r = await api<Memes>(req, `/api/memes?${p}`);
  if (r.kind === "ok") return { props: { ok: true, bbs, data: r.data } };
  const kind = r.kind === "maintenance" ? "maintenance" as const : r.kind === "notfound" ? "notfound" as const : "error" as const;
  res.statusCode = kind === "maintenance" ? 503 : kind === "notfound" ? 404 : 502;
  return { props: { ok: false, bbs, kind } };
};

function Wall({ data }: { data: Memes }) {
  const [items, setItems] = useState(data.items);
  const [page, setPage] = useState(data.page);
  const [more, setMore] = useState(data.has_more);
  const [state, setState] = useState<"" | "busy" | "fail">("");
  const load = async () => {
    setState("busy");
    try {
      const r = await fetch(`/api/app/memes?${new URLSearchParams({ range: data.range, sort: data.sort, ...(data.board ? { board: data.board } : {}), ...(data.q ? { q: data.q } : {}), page: String(page + 1) })}`);
      if (!r.ok) throw new Error();
      const d = (await r.json()) as { items: Meme[]; has_more: boolean };
      // 排名在兩次載入之間可能變動：已經有的不重複放
      setItems((v) => { const has = new Set(v.map((x) => x.id)); return [...v, ...d.items.filter((x) => !has.has(x.id))]; });
      setPage(page + 1); setMore(d.has_more); setState("");
    } catch { setState("fail"); }
  };
  if (items.length === 0 && data.q) return (
    <div className="empty">找不到「{data.q}」的梗圖。<br />換個說法，或 <Link href={`/memes${query(data, { q: "", board: null })}`}>清除搜尋</Link>。</div>
  );
  if (items.length === 0) return <div className="empty">這段時間還沒有常被使用的梗圖。<br />試試「一個月內」{data.board ? "或其他看板" : ""}。</div>;
  return (
    <>
      <div className="meme-wrap"><div className="meme-wall">{items.map((m) => <MemeTile key={m.id} m={m} onOpen={() => openLightbox([memeLb(m)])} />)}</div></div>
      {more && (
        <div className="meme-more">
          {/* 沒有 JavaScript 或搜尋引擎：一般的下一頁連結 */}
          <a className="btn" href={`/memes${query(data, { page: page + 1 })}`} onClick={(e) => { e.preventDefault(); if (state !== "busy") load(); }}>
            {state === "busy" ? "載入中…" : state === "fail" ? "載入失敗，再試一次" : "看更多梗圖"}
          </a>
        </div>
      )}
    </>
  );
}

export default function MemesPage(p: Props) {
  if (!p.ok) return <Status kind={p.kind} bbs={p.bbs} />;
  const d = p.data;
  const self = query(d, { page: d.page });
  // 選了看板但這段時間它沒有圖：照樣列出來，才看得出目前選的是什麼
  const boards = d.board && !d.boards.some((b) => b.name === d.board) ? [...d.boards, { name: d.board, title: d.board, n: 0 }] : d.boards;
  return (
    <Layout title="PTT 梗圖牆 · PinTT" bbs={p.bbs} site={d.site} boards={d.nav_boards} noindex={self !== "" || d.items.length === 0}
            meta={{ path: `/memes${self}`, description: "PTT 鄉民最近最常用的梗圖：依多少人用過排行，點圖就能看出現在哪些文章、當時的推文。與 PTT 官方無關。" }}>
      <div className="wrap" style={{ paddingTop: 28, paddingBottom: 64 }}>
        <div className="titlebar inline">
          <div className="titlebar-head"><h1>PTT 梗圖牆</h1><span className="muted">{num(d.total)} 張</span></div>
          <div className="filters-bar">
            <Dropdown label="排序" value={d.sort} options={SORTS.map(([k, l]) => ({ key: k, label: l, href: `/memes${query(d, { sort: k })}` }))} />
            <Dropdown label="時間範圍" value={d.range} options={RANGES.map(([k, l]) => ({ key: k, label: l, href: `/memes${query(d, { range: k })}` }))} />
          </div>
        </div>
        {/* 搜圖上的文字、標題、標籤；搜尋時從全部時間找 */}
        <form className="meme-search" action="/memes" role="search">
          <input type="hidden" name="range" value="all" />
          {d.sort !== "hot" && <input type="hidden" name="sort" value={d.sort} />}
          {d.board && <input type="hidden" name="board" value={d.board} />}
          <input type="search" name="q" defaultValue={d.q} key={d.q} maxLength={50} placeholder="搜尋梗圖上的文字，例如：這只是剛開始" aria-label="搜尋梗圖" />
          <button type="submit" className="btn">搜尋</button>
          {d.q && <Link href={`/memes${query(d, { q: "" })}`}>清除</Link>}
        </form>
        <nav className="chips-row meme-boards" aria-label="看板">
          <Link href={`/memes${query(d, { board: null })}`} className={`chip${d.board ? "" : " on"}`}>全部看板</Link>
          {boards.map((b) => <Link key={b.name} href={`/memes${query(d, { board: b.name })}`} className={`chip${d.board === b.name ? " on" : ""}`}>{b.title} <span className="muted">{b.n}</span></Link>)}
        </nav>
        <p className="muted meme-note">鄉民在推文裡貼過的圖，至少出現在 {d.min_articles} 篇文章、{d.min_users} 個人用過才會上牆。</p>
        {/* 換條件就重新開始（已載入的下一頁不沿用） */}
        <Wall key={self} data={d} />
      </div>
    </Layout>
  );
}
