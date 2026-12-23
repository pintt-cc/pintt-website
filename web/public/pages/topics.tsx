// 話題總覽：Claude 標註、審核過的人物、作品、事件、地點等話題，每個連到 /topic/名稱；上方是本週熱門話題
import type { GetServerSideProps } from "next";
import Link from "next/link";
import Layout from "@/components/Layout";
import Status from "@/components/Status";
import { api, bbsFromCookie } from "@/lib/api";
import { topicHref } from "@/lib/day";
import type { Site } from "@/lib/types";

type T = { t: string; n: number };
type Props = { ok: true; bbs: boolean; site: Site; topics: T[]; trending: T[] } | { ok: false; bbs: boolean };

export const getServerSideProps: GetServerSideProps<Props> = async ({ req, res }) => {
  const bbs = bbsFromCookie(req);
  const r = await api<{ site: Site; topics: T[]; trending?: T[] }>(req, "/api/topics");
  if (r.kind !== "ok") {
    res.statusCode = 502;
    return { props: { ok: false, bbs } };
  }
  return { props: { ok: true, bbs, site: r.data.site, topics: r.data.topics, trending: r.data.trending ?? [] } };
};

export default function Topics(p: Props) {
  if (!p.ok) return <Status kind="error" bbs={p.bbs} />;
  const big = p.topics.slice(0, 60);
  const rest = p.topics.slice(60);
  return (
    <Layout title="PTT 熱門話題 · PinTT" bbs={p.bbs} site={p.site}
            meta={{ path: "/topics", description: `PTT 熱門話題整理：${big.slice(0, 12).map((x) => x.t).join("、")} 等 ${p.topics.length} 個話題，每個話題整理跨看板的相關文章。與 PTT 官方無關。` }}>
      <div className="wrap" style={{ paddingTop: 28, paddingBottom: 64 }}>
        <div className="titlebar"><div className="titlebar-head"><h1>PTT 熱門話題</h1><span className="muted">共 {p.topics.length} 個</span></div></div>
        <p className="muted">從公開文章整理出常被討論的人物、作品、事件與地點，點進去看跨看板的相關文章。</p>
        {p.trending.length > 0 && (
          <>
            <h2 style={{ fontSize: 17, margin: "20px 0 10px" }}>本週熱門</h2>
            <nav className="chips-row topics-big" aria-label="本週熱門話題">
              {p.trending.slice(0, 24).map(({ t, n }) => <Link key={t} href={topicHref(t)} className="chip">{t} <span className="muted">{n}</span></Link>)}
            </nav>
            <h2 style={{ fontSize: 17, margin: "28px 0 10px" }}>文章最多</h2>
          </>
        )}
        <nav className="chips-row topics-big" aria-label="熱門話題">
          {big.map(({ t, n }) => <Link key={t} href={topicHref(t)} className="chip">{t} <span className="muted">{n}</span></Link>)}
        </nav>
        <h2 style={{ fontSize: 17, margin: "28px 0 10px" }}>更多話題</h2>
        <nav className="chips-row" aria-label="更多話題">
          {rest.map(({ t, n }) => <Link key={t} href={topicHref(t)} className="chip small">{t} <span className="muted">{n}</span></Link>)}
        </nav>
      </div>
    </Layout>
  );
}
