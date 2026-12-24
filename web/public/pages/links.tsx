// 轉貼排行：這段時間 PTT 上被轉貼、討論最熱的外部連結。每張卡片是連結的預覽，下面列出在討論它的文章。
// 卡片牆只用 CSS（多欄），伺服器端就排好；分頁是一般連結，沒有 JavaScript 也能翻。
import type { GetServerSideProps } from "next";
import Link from "next/link";
import { useEffect, useRef, useState } from "react";
import Dropdown from "@/components/Dropdown";
import Layout from "@/components/Layout";
import RankTabs from "@/components/RankTabs";
import Status from "@/components/Status";
import { api, bbsFromCookie } from "@/lib/api";
import { articleHref, fmtShort, hostOf, num, titleOf } from "@/lib/format";
import type { SharedLink, SharedLinks } from "@/lib/types";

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

function Card({ l, rank }: { l: SharedLink; rank: number }) {
  const [bad, setBad] = useState(false);
  const image = useRef<HTMLImageElement>(null);
  // 圖在 React 接手前就載入失敗的話收不到 onError：接手後補看一次
  useEffect(() => { const img = image.current; setBad(Boolean(img?.complete && !img.naturalWidth)); }, [l.img]);
  // X 的貼文：API 已經把貼文內容放到標題、帳號放到來源
  const site = l.site || hostOf(l.url).replace(/^www\./, "");
  return (
    <article className="lk-card">
      <a className="lk-main" href={l.url} target="_blank" rel="noopener noreferrer nofollow ugc">
        {l.img && !bad && (
          // eslint-disable-next-line @next/next/no-img-element
          <img ref={image} className="lk-img" src={l.img} alt="" loading={rank > 6 ? "lazy" : undefined} width={l.w ?? undefined} height={l.h ?? undefined}
               referrerPolicy={l.ext ? "no-referrer" : undefined} onError={() => setBad(true)} />
        )}
        <span className="lk-site"><b className="lk-rank">{rank}</b>{site}</span>
        <strong className="lk-title">{l.title}</strong>
        {l.description && <span className="lk-desc">{l.description}</span>}
      </a>
      <div className="lk-stat">
        <span className="hot-num">{num(l.heat)} 推</span>
        <span className="muted">{l.n > 1 ? `${l.n} 篇文章轉貼` : "1 篇文章"}{l.boards > 1 ? `・${l.boards} 個看板` : ""}</span>
      </div>
      <ul className="lk-arts">
        {l.articles.map((a) => (
          <li key={`${a.board}/${a.ptt_id}`}>
            <Link href={articleHref(a.board, a.ptt_id)}>{titleOf(a.title)}</Link>
            <span className="muted">{a.board_title || a.board}・{a.net > 0 ? `${a.net} 推・` : ""}{fmtShort(a.posted_ts)}</span>
          </li>
        ))}
        {l.n > l.articles.length && <li className="muted">還有 {l.n - l.articles.length} 篇</li>}
      </ul>
    </article>
  );
}

export default function LinksPage(p: Props) {
  if (!p.ok) return <Status kind={p.kind} bbs={p.bbs} />;
  const d = p.data;
  const self = query(d, { page: d.page });
  // 選了看板但這段時間它沒有連結：照樣列出來，才看得出目前選的是什麼
  const boards = d.board && !d.boards.some((b) => b.name === d.board) ? [...d.boards, { name: d.board, title: d.board, n: 0 }] : d.boards;
  const start = (d.page - 1) * 30;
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
          : <div className="lk-wall">{d.items.map((l, i) => <Card key={l.id} l={l} rank={start + i + 1} />)}</div>}
        {(d.page > 1 || d.has_more) && (
          <nav className="pager" aria-label="分頁" style={{ marginTop: 20 }}>
            {d.page > 1 && <Link className="btn pg" href={`/links${query(d, { page: d.page - 1 })}`} rel="prev">上一頁</Link>}
            {d.has_more && <Link className="btn pg" href={`/links${query(d, { page: d.page + 1 })}`} rel="next">下一頁</Link>}
          </nav>
        )}
      </div>
    </Layout>
  );
}
