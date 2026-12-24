// 看板數據：近 30 天的公開文章（爆文或推文超過 5 則的）統計。只有看板層級的數字，不做個人排行。
import type { GetServerSideProps } from "next";
import Link from "next/link";
import Bars from "@/components/Bars";
import Layout from "@/components/Layout";
import Status from "@/components/Status";
import { api, bbsFromCookie } from "@/lib/api";
import { catHref, topicHref } from "@/lib/dates";
import { articleHref, hostOf, num, span, titleOf } from "@/lib/format";
import type { BoardStats } from "@/lib/types";

type Props = { ok: true; bbs: boolean; data: BoardStats } | { ok: false; bbs: boolean; kind: "maintenance" | "error" | "notfound" };

export const getServerSideProps: GetServerSideProps<Props> = async ({ req, res, params }) => {
  const bbs = bbsFromCookie(req);
  const board = String(Array.isArray(params?.board) ? params?.board[0] : params?.board ?? "");
  const r = /^[A-Za-z0-9_-]{1,32}$/.test(board) ? await api<BoardStats>(req, `/api/board-stats/${board}`) : { kind: "notfound" as const };
  if (r.kind === "ok") return { props: { ok: true, bbs, data: r.data } };
  const kind = r.kind === "maintenance" ? "maintenance" as const : r.kind === "notfound" ? "notfound" as const : "error" as const;
  res.statusCode = kind === "maintenance" ? 503 : kind === "notfound" ? 404 : 502;
  return { props: { ok: false, bbs, kind } };
};

const md = (d: string) => `${Number(d.slice(5, 7))}/${Number(d.slice(8, 10))}`;

export default function BoardStatsPage(p: Props) {
  if (!p.ok) return <Status kind={p.kind} bbs={p.bbs} />;
  const d = p.data;
  const name = `${d.board_title}板`;
  const peak = d.hours.indexOf(Math.max(...d.hours));
  const busiest = d.days.reduce((m, x) => (x.n > m.n ? x : m), d.days[0]);
  const one = (v: number) => v.toLocaleString("en-US", { maximumFractionDigits: 1 });
  const base = (d.site?.base_url ?? "").replace(/\/$/, "");
  const ldBase = base.startsWith("https://") ? base : "https://pintt.cc";
  return (
    <Layout title={`${name}數據：發文量、爆文數與活躍時段 · PinTT`} bbs={p.bbs} site={d.site} boards={d.nav_boards} activeBoard={d.board}
            noindex={!d.indexable}
            jsonLd={{
              "@context": "https://schema.org", "@type": "BreadcrumbList",
              itemListElement: [
                { "@type": "ListItem", position: 1, name: "PinTT", item: `${ldBase}/` },
                { "@type": "ListItem", position: 2, name: `${d.board_title} (${d.board})`, item: `${ldBase}/b/${d.board}` },
                { "@type": "ListItem", position: 3, name: "看板數據", item: `${ldBase}/b/${d.board}/stats` },
              ],
            }}
            meta={{ path: `/b/${d.board}/stats`, description: `PTT ${name}（${d.board}）近 ${d.days_span} 天的數據：${num(d.total)} 篇公開文章、${num(d.hot)} 篇爆文，每日發文量、發文時段、熱門分類與話題、最快爆的文章。與 PTT 官方無關。` }}>
      <div className="wrap" style={{ paddingTop: 28, paddingBottom: 64 }}>
        <div className="titlebar inline">
          <div className="titlebar-head"><h1>{name}數據</h1><span className="muted">{md(d.from)}～{md(d.to)}・近 {d.days_span} 天</span></div>
          <div className="filters-bar">
            <nav className="seg" aria-label="顯示">
              <Link href={`/b/${d.board}`}>熱門</Link>
              <Link href={`/b/${d.board}/all`}>全部</Link>
              <Link href={`/b/${d.board}/stats`} className="on">數據</Link>
            </nav>
          </div>
        </div>
        <p className="muted meme-note">統計的是 PinTT 公開的文章（爆文，或推文超過 5 則的），不是看板上的全部文章。時間都是台北時間。</p>
        {d.total === 0 ? <div className="empty">這段時間沒有公開的文章。</div> : (
          <>
            <div className="stat-tiles">
              <div><b>{num(d.total)}</b><span>公開文章</span></div>
              <div><b>{num(d.hot)}</b><span>爆文</span></div>
              <div><b>{one(d.avg_net)}</b><span>平均淨推文</span></div>
              <div><b>{num(d.median_net)}</b><span>淨推文中位數</span></div>
              <div><b>{one(d.avg_pushes)}</b><span>平均推文則數</span></div>
            </div>
            <section className="panel stat-panel">
              <h2>每天的文章數</h2>
              <p className="muted stat-sub">最多的一天是 {md(busiest.d)}，{num(busiest.n)} 篇。</p>
              <div className="legend" aria-hidden="true"><span><i className="sw s1" />其他公開文章</span><span><i className="sw s2" />爆文</span></div>
              <Bars label={`${name}每天的公開文章數與爆文數`} every={5} data={d.days.map((x) => ({ label: md(x.d), a: x.n, b: x.hot, tip: `${md(x.d)}：${x.n} 篇，其中爆文 ${x.hot} 篇` }))} />
              <details className="stat-table">
                <summary>看數字</summary>
                <table><thead><tr><th>日期</th><th>公開文章</th><th>爆文</th></tr></thead>
                  <tbody>{d.days.map((x) => <tr key={x.d}><td>{md(x.d)}</td><td>{x.n}</td><td>{x.hot}</td></tr>)}</tbody></table>
              </details>
            </section>
            <section className="panel stat-panel">
              <h2>幾點發的文章最多</h2>
              <p className="muted stat-sub">最多的是 {peak} 點到 {(peak + 1) % 24} 點，{num(d.hours[peak])} 篇。</p>
              <Bars label={`${name}各個小時的發文數`} every={3} h={160} data={d.hours.map((n, h) => ({ label: `${h}`, a: n, tip: `${h}:00～${h}:59：${n} 篇` }))} />
              <details className="stat-table">
                <summary>看數字</summary>
                <table><thead><tr><th>時段</th><th>文章</th></tr></thead>
                  <tbody>{d.hours.map((n, h) => <tr key={h}><td>{h}:00～{h}:59</td><td>{n}</td></tr>)}</tbody></table>
              </details>
            </section>
            <div className="stat-cols">
              {d.fastest.length > 0 && (
                <section className="panel stat-panel">
                  <h2>爆得最快的文章</h2>
                  <ul className="stat-list">
                    {d.fastest.map((a) => (
                      <li key={a.id}><Link href={articleHref(a.board, a.ptt_id)}>{titleOf(a.title)}</Link><span className="muted">{span(a.mins)}就爆・現在推 {num(a.up)}</span></li>
                    ))}
                  </ul>
                  <Link className="more" href={`/fastest?range=month&board=${d.board}`} rel="nofollow">看更多 ›</Link>
                </section>
              )}
              {d.links.length > 0 && (
                <section className="panel stat-panel">
                  <h2>討論最熱的連結</h2>
                  <ul className="stat-list">
                    {d.links.map((l) => (
                      <li key={l.id}>
                        <a href={l.url} target="_blank" rel="noopener noreferrer nofollow ugc">{l.title}</a>
                        <span className="muted">{l.site || hostOf(l.url).replace(/^www\./, "")}・{num(l.heat)} 推・<Link href={articleHref(l.articles[0].board, l.articles[0].ptt_id)}>看討論</Link></span>
                      </li>
                    ))}
                  </ul>
                  <Link className="more" href={`/links?range=month&board=${d.board}`} rel="nofollow">看更多 ›</Link>
                </section>
              )}
            </div>
            {(d.categories.length > 0 || d.topics.length > 0) && (
              <section className="panel stat-panel">
                {d.categories.length > 0 && (<>
                  <h2>文章分類</h2>
                  <div className="chips-row">{d.categories.map(({ c, n }) => <Link key={c} href={catHref(d.board, c)} className="chip">[{c}] <span className="muted">{n}</span></Link>)}</div>
                </>)}
                {d.topics.length > 0 && (<>
                  <h2 style={{ marginTop: d.categories.length > 0 ? 8 : 0 }}>常談的話題</h2>
                  <div className="chips-row">{d.topics.map(({ t, n }) => <Link key={t} href={topicHref(t)} className="chip">{t} <span className="muted">{n}</span></Link>)}</div>
                </>)}
              </section>
            )}
          </>
        )}
      </div>
    </Layout>
  );
}
