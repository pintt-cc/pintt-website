// 固定網址的列表頁（搜尋引擎收錄用，每頁內容都是本站整理、別處沒有的）：
//   年／月／日爆文：/y/2025、/m/2026-12、/d/2026-12-20，以及看板版 /b/Gossiping/y/2025 …
//   看板分類：/b/Stock/t/標的（標題開頭是 [標的] 的公開文章）
//   討論串：/b/Gossiping/thread/M.123.A.ABC（同看板、同標題的原文與 Re: 回文，最早的在前；代碼是串裡最早那篇）
//   話題：/topic/柯文哲（Claude 標註、審核過的話題；預設「相關」：這個話題是主角的文章在前，只是提到的在後）
// 爆文頁用卡片；分類與話題頁列出全部公開文章（不只爆文），用精簡列表。
import type { GetServerSideProps } from "next";
import Link from "next/link";
import Card from "@/components/Card";
import Layout from "@/components/Layout";
import Pager from "@/components/Pager";
import PublicRows from "@/components/PublicRows";
import Status from "@/components/Status";
import { api, bbsFromCookie } from "@/lib/api";
import { articleHref, threadHref, titleOf, pageParam } from "@/lib/format";
import type { Home, TopicCount, TopicInfo } from "@/lib/types";

export type Kind = "day" | "month" | "year" | "cat" | "topic" | "thread";

type Props =
  | { ok: true; bbs: boolean; data: Home; kind: Kind; board: string | null; key_: string; page: number; sort: string; today: string }
  | { ok: false; bbs: boolean; kind: "maintenance" | "notfound" | "error"; message?: string; endsAt?: string | null };

const one = (v: string | string[] | undefined) => (Array.isArray(v) ? v[0] : v);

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

const PATTERN: Record<"day" | "month" | "year", RegExp> = { day: /^\d{4}-\d{2}-\d{2}$/, month: /^\d{4}-\d{2}$/, year: /^\d{4}$/ };

export function getListProps(kind: Kind): GetServerSideProps<Props> {
  return async ({ req, res, query, params }) => {
    const bbs = bbsFromCookie(req);
    const board = one(params?.board as string | undefined) ?? null;
    const key_ = (one(params?.key as string | undefined) ?? "").trim();
    const today = taipeiToday();
    const notFound = () => {
      res.statusCode = 404;
      return { props: { ok: false as const, bbs, kind: "notfound" as const } };
    };
    if (kind === "day" || kind === "month" || kind === "year") {
      if (!PATTERN[kind].test(key_) || key_ > today.slice(0, key_.length) || key_ < "2000") return notFound();
    } else if (!key_ || Array.from(key_).length > (kind === "topic" ? 80 : 24)) {
      return notFound();
    }
    const page = pageParam(query.page, 500);
    // 爆文頁依推文數；分類頁預設最新（可切最爆）；話題頁預設相關（可切最新、最爆）
    const isPeriod = kind === "day" || kind === "month" || kind === "year";
    const qsort = one(query.sort);
    const sort = isPeriod ? "hot" : qsort === "hot" ? "hot"
      : kind === "topic" ? (qsort === "new" ? "new" : "rel")
      : kind === "thread" ? (qsort === "new" ? "new" : "old")
      : "new";
    const qs = new URLSearchParams({ sort, page: String(page) });
    if (isPeriod) {
      qs.set("period", key_);
      // 月、年：列出那段期間推文最多的公開文章（不只爆文；舊的年份爆文很少）
      if (kind !== "day") qs.set("all", "1");
    }
    else {
      qs.set("all", "1");
      qs.set("range", "all");
      qs.set(kind === "cat" ? "cat" : kind === "thread" ? "thread" : "topic", key_);
    }
    if (board) qs.set("board", board);
    const r = await api<Home>(req, `/api/home?${qs}`);
    if (r.kind === "ok") {
      // 話題的別名或合併掉的舊名稱：永久轉址到正式名稱
      const canonical = (r.data as { redirect_topic?: string }).redirect_topic;
      if (kind === "topic" && canonical) {
        const rest = new URLSearchParams();
        if (page > 1) rest.set("page", String(page));
        if (qsort === "hot" || qsort === "new") rest.set("sort", qsort);
        return { redirect: { destination: topicHref(canonical) + (rest.toString() ? `?${rest}` : ""), permanent: true } };
      }
      // 討論串的網址用最早那篇的代碼：不是的話永久轉址過去
      const root = (r.data as { redirect_thread?: string }).redirect_thread;
      if (kind === "thread" && root && board) {
        return { redirect: { destination: threadHref(board, root), permanent: true } };
      }
      // 沒有文章就不做頁面（內容太少的頁面對收錄不利）
      if (r.data.items.length === 0) return notFound();
      return { props: { ok: true, bbs, data: r.data, kind, board, key_, page, sort, today } };
    }
    if (r.kind === "maintenance") {
      res.statusCode = 503;
      res.setHeader("Retry-After", "600");
      return { props: { ok: false, bbs, kind: "maintenance", message: r.message, endsAt: r.ends_at } };
    }
    if (r.kind === "notfound") return notFound();
    res.statusCode = 502;
    return { props: { ok: false, bbs, kind: "error" } };
  };
}

/** 舊名稱：單日爆文頁 */
export const getDayProps = getListProps("day");

export default function ListPage(p: Props) {
  if (!p.ok) return <Status kind={p.kind} bbs={p.bbs} message={p.message} endsAt={p.endsAt} />;
  const { data, kind, board, key_, page, sort, today } = p;
  const boardTitle = board ? data.board_title ?? board : null;
  const isPeriod = kind === "day" || kind === "month" || kind === "year";
  const where = boardTitle ? `${boardTitle}板` : "PTT ";
  const heading =
    isPeriod ? `${where}${boardTitle ? " " : ""}${dayLabel(key_)}${kind === "day" ? "爆文" : "熱門文章"}`
    : kind === "cat" ? `${boardTitle}板 [${key_}] 文章`
    : kind === "thread" ? `${data.thread?.title ?? ""} 討論串`
    : `「${key_}」PTT 相關文章`;
  const path = isPeriod ? periodHref(board, key_) : kind === "cat" ? catHref(board!, key_) : kind === "thread" ? threadHref(board!, key_) : topicHref(key_);
  const defaultSort = kind === "topic" ? "rel" : kind === "thread" ? "old" : "new";
  const href = (n: number, s = sort) => {
    const q = new URLSearchParams();
    if (!isPeriod && s !== defaultSort) q.set("sort", s);
    if (n > 1) q.set("page", String(n));
    const qs = q.toString();
    return qs ? `${path}?${qs}` : path;
  };
  const total = data.total ?? data.items.length;
  const top = data.items.slice(0, 3).map((it) => titleOf(it.title));
  const desc =
    isPeriod ? `PTT ${boardTitle ? `${boardTitle}板（${board}）` : "全站"}${dayLabel(key_)}的${kind === "day" ? "爆文" : "熱門文章"}整理，共 ${total} 篇，依推文數排序：${top.join("、")}。熱度曲線、推噓統計與推文整理。與 PTT 官方無關。`
    : kind === "cat" ? `PTT ${boardTitle}板（${board}）標題分類 [${key_}] 的文章整理，共 ${total} 篇：${top.join("、")}。與 PTT 官方無關。`
    : kind === "thread" ? `PTT ${boardTitle}板「${data.thread?.title ?? ""}」的原文與全部回文（Re:），共 ${total} 篇，依發文時間排列，附推噓統計與推文。與 PTT 官方無關。`
    : `PTT 上與「${key_}」有關的文章整理，共 ${total} 篇，跨看板收錄：${top.join("、")}。熱度、推噓統計與推文整理。與 PTT 官方無關。`;
  const siteBase = (data.site?.base_url ?? "").replace(/\/$/, "");
  const ldBase = /^https:\/\/[A-Za-z0-9.-]+$/.test(siteBase) ? siteBase : "https://pintt.cc";
  const crumbs: [string, string][] = [["PinTT", "/"]];
  if (board) crumbs.push([`${boardTitle} (${board})`, `/b/${board}`]);
  if (kind === "topic") crumbs.push(["話題", "/topics"]);
  if (kind === "month" || kind === "day") crumbs.push([dayLabel(key_.slice(0, 4)), periodHref(board, key_.slice(0, 4))]);
  if (kind === "day") crumbs.push([dayLabel(key_.slice(0, 7)), periodHref(board, key_.slice(0, 7))]);
  crumbs.push([isPeriod ? dayLabel(key_) : kind === "cat" ? `[${key_}]` : kind === "thread" ? `${data.thread?.title ?? ""} 討論串` : key_, path]);
  const jsonLd: Record<string, unknown>[] = [
    {
      "@context": "https://schema.org",
      "@type": "CollectionPage",
      name: heading,
      url: `${ldBase}${path}`,
      mainEntity: {
        "@type": "ItemList",
        numberOfItems: total,
        itemListElement: data.items.slice(0, 20).map((it, idx) => ({
          "@type": "ListItem", position: idx + 1, url: `${ldBase}${articleHref(it.board, it.ptt_id)}`, name: titleOf(it.title),
        })),
      },
    },
    {
      "@context": "https://schema.org",
      "@type": "BreadcrumbList",
      itemListElement: crumbs.map(([name, u], i) => ({ "@type": "ListItem", position: i + 1, name, item: `${ldBase}${u}` })),
    },
  ];

  // 前後一天／一月／一年
  let prev: string | null = null, next: string | null = null;
  if (kind === "day") { prev = shiftDay(key_, -1); next = shiftDay(key_, 1); if (next > today) next = null; }
  if (kind === "month") { prev = shiftMonth(key_, -1); next = shiftMonth(key_, 1); if (next > today.slice(0, 7)) next = null; }
  if (kind === "year") { prev = String(Number(key_) - 1); next = String(Number(key_) + 1); if (next > today.slice(0, 4)) next = null; }
  const short = (d: string) => (kind === "day" ? dayLabel(d).replace(/^\d+年/, "") : dayLabel(d));

  return (
    <Layout title={`${heading} · PinTT`} bbs={p.bbs} site={data.site} boards={data.boards} activeBoard={board} ticker={data.ticker}
            noindex={data.indexable === false || page > 1 || (!isPeriod && sort !== defaultSort)}
            jsonLd={jsonLd} meta={{ path: page > 1 ? href(page) : path, description: desc }}>
      <div className="wrap layout">
        <main className="main">
          <div className="titlebar">
            <div className="titlebar-head">
              <h1>{heading}</h1>
              {!isPeriod && <span className="muted">共 {total} 篇</span>}
            </div>
            {isPeriod ? (
              <nav className="seg" aria-label="期間">
                {prev && <Link href={periodHref(board, prev)} rel="prev">‹ {short(prev)}</Link>}
                {kind === "day" && <Link href={periodHref(board, key_.slice(0, 7))}>整月</Link>}
                {kind === "month" && <Link href={periodHref(board, key_.slice(0, 4))}>全年</Link>}
                {board ? <Link href={periodHref(null, key_)}>全站</Link> : <Link href="/">最新</Link>}
                {next && <Link href={periodHref(board, next)} rel="next">{short(next)} ›</Link>}
              </nav>
            ) : (
              <nav className="seg" aria-label="排序">
                {kind === "topic" && <Link href={href(1, "rel")} className={sort === "rel" ? "on" : ""}>相關</Link>}
                {kind === "thread" && <Link href={href(1, "old")} className={sort === "old" ? "on" : ""}>最早</Link>}
                <Link href={href(1, "hot")} className={sort === "hot" ? "on" : ""}>最爆</Link>
                <Link href={href(1, "new")} className={sort === "new" ? "on" : ""}>最新</Link>
              </nav>
            )}
          </div>
          {kind === "year" && <MonthLinks board={board} year={key_} today={today} />}
          {isPeriod ? (
            <>
              {data.items.map((a, i) => <Card key={a.id} a={a} index={i} />)}
              <Pager page={data.page} pages={data.pages} hasMore={data.has_more} href={(n) => href(n)} />
            </>
          ) : kind === "topic" && sort === "rel" ? (
            <TopicRows data={data} href={href} />
          ) : (
            <PublicRows items={data.items} page={data.page} pages={data.pages} hasMore={data.has_more} href={(n) => href(n)} />
          )}
        </main>
        <aside className="aside">
          {kind === "topic" && data.topic && <TopicPanel name={key_} info={data.topic} />}
          {board && (data.categories?.length ?? 0) > 0 && <CatsPanel board={board} boardTitle={boardTitle} cats={data.categories!} active={kind === "cat" ? key_ : null} />}
          <DaysPanel board={board} boardTitle={boardTitle} from={kind === "day" && key_ < today ? key_ : today} />
        </aside>
      </div>
    </Layout>
  );
}

/** 話題頁「相關」排序：主角是這個話題的文章在前，只是提到的另成一段 */
function TopicRows({ data, href }: { data: Home; href: (n: number) => string }) {
  const main = data.items.filter((a) => a.topic_main);
  const rest = data.items.filter((a) => !a.topic_main);
  return (
    <>
      {main.length > 0 && <PublicRows items={main} page={data.page} hasMore={false} href={href} pager={false} />}
      {rest.length > 0 && (
        <>
          <h2 className="list-sub">也有提到這個話題</h2>
          <PublicRows items={rest} page={data.page} hasMore={false} href={href} pager={false} />
        </>
      )}
      <Pager page={data.page} pages={data.pages} hasMore={data.has_more} href={href} />
    </>
  );
}

const KIND_LABEL: Record<string, string> = { person: "人物", name: "作品／團體／品牌", event: "事件", place: "地點", thing: "物品" };

/** 話題頁側欄：類別、討論期間、主要看板、相關話題 */
function TopicPanel({ name, info }: { name: string; info: TopicInfo }) {
  const d = (s: string | null) => (s ? dayLabel(taipeiToday(new Date(s))) : "");
  return (
    <section className="panel">
      <h2>關於「{name}」</h2>
      <dl className="topic-facts">
        <dt>類別</dt><dd>{KIND_LABEL[info.kind] ?? info.kind}</dd>
        <dt>文章</dt><dd>{info.n} 篇</dd>
        {info.first && <><dt>討論期間</dt><dd>{d(info.first) === d(info.last) ? d(info.first) : `${d(info.first)}～${d(info.last)}`}</dd></>}
        {info.boards.length > 0 && (
          <><dt>主要看板</dt><dd>{info.boards.map((b, i) => <span key={b.board}>{i > 0 && "、"}<Link href={`/b/${b.board}`}>{b.board_title}</Link> <span className="muted">{b.n}</span></span>)}</dd></>
        )}
      </dl>
      {info.related.length > 0 && (
        <>
          <h3 className="panel-sub">相關話題</h3>
          <div className="chips-row">
            {info.related.map(({ t }) => <Link key={t} href={topicHref(t)} className="chip small">{t}</Link>)}
          </div>
        </>
      )}
    </section>
  );
}

/** 側欄「本週熱門話題」：最近 7 天文章最多的話題（首頁） */
export function TrendingPanel({ topics }: { topics: TopicCount[] }) {
  return (
    <section className="panel">
      <h2>本週熱門話題</h2>
      <div className="chips-row">
        {topics.map(({ t, n }) => <Link key={t} href={topicHref(t)} className="chip small">{t} <span className="muted">{n}</span></Link>)}
      </div>
      <Link href="/topics" style={{ fontSize: 14 }}>全部話題 ›</Link>
    </section>
  );
}

/** 年度頁上方：12 個月的連結 */
function MonthLinks({ board, year, today }: { board: string | null; year: string; today: string }) {
  const months = Array.from({ length: 12 }, (_, i) => `${year}-${String(i + 1).padStart(2, "0")}`).filter((m) => m <= today.slice(0, 7));
  return (
    <nav className="chips-row" aria-label="月份">
      {months.map((m) => <Link key={m} href={periodHref(board, m)} className="chip">{Number(m.slice(5))}月</Link>)}
    </nav>
  );
}

/** 側欄：看板的文章分類 */
export function CatsPanel({ board, boardTitle, cats, active }: { board: string; boardTitle: string | null; cats: { c: string; n: number }[]; active?: string | null }) {
  return (
    <section className="panel">
      <h2>{boardTitle ?? board}板分類</h2>
      <div className="chips-row">
        {cats.map(({ c, n }) => (
          <Link key={c} href={catHref(board, c)} className={"chip" + (active === c ? " on" : "")}>[{c}] <span className="muted">{n}</span></Link>
        ))}
      </div>
    </section>
  );
}

/** 側欄「每日爆文」：最近 7 天，加上本月、今年（首頁、看板頁、列表頁共用，讓這些頁面互相連結） */
export function DaysPanel({ board, boardTitle, from }: { board: string | null; boardTitle: string | null; from: string }) {
  const days = Array.from({ length: 7 }, (_, i) => shiftDay(from, -i));
  return (
    <section className="panel days">
      <h2>{boardTitle ? `${boardTitle}板` : ""}每日爆文</h2>
      {days.map((d) => (
        <Link key={d} href={dayHref(board, d)}>{dayLabel(d)}</Link>
      ))}
      <Link href={periodHref(board, from.slice(0, 7))}>{dayLabel(from.slice(0, 7))}整月 ›</Link>
      <Link href={periodHref(board, from.slice(0, 4))}>{dayLabel(from.slice(0, 4))}全年 ›</Link>
      {!board && <Link href="/topics">熱門話題 ›</Link>}
    </section>
  );
}
