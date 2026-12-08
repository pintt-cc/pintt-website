import type { GetServerSideProps } from "next";
import Link from "next/link";
import { useEffect, useMemo, useState } from "react";
import Body from "@/components/Body";
import Bookmark from "@/components/Bookmark";
import PushText from "@/components/PushText";
import PttPreview from "@/components/PttPreview";
import Logo from "@/components/Logo";
import { mergePushes } from "@/lib/pushes";
import Layout from "@/components/Layout";
import Status from "@/components/Status";
import { BackupContext } from "@/components/BackupImage";
import { api, bbsFromCookie } from "@/lib/api";
import { m, MemberError } from "@/lib/member";
import { articleHref, directImage, fmtTime, num, titleOf } from "@/lib/format";
import type { ArticleData, Push } from "@/lib/types";

type Props =
  | { ok: true; bbs: boolean; data: ArticleData }
  | { ok: false; bbs: boolean; kind: "maintenance" | "notfound" | "expired" | "error"; message?: string; endsAt?: string | null; board?: string; pid?: string };

export const getServerSideProps: GetServerSideProps<Props> = async ({ req, res, params }) => {
  const bbs = bbsFromCookie(req);
  const board = String(params?.board ?? "");
  const pid = String(params?.pid ?? "");
  const r = await api<ArticleData>(req, `/api/a/${encodeURIComponent(board)}/${encodeURIComponent(pid)}`);
  if (r.kind === "ok") return { props: { ok: true, bbs, data: r.data } };
  if (r.kind === "maintenance") {
    res.statusCode = 503;
    return { props: { ok: false, bbs, kind: "maintenance", message: r.message, endsAt: r.ends_at } };
  }
  if (r.kind === "expired") {
    res.statusCode = 410;
    return { props: { ok: false, bbs, kind: "expired", board, pid } };
  }
  res.statusCode = r.kind === "notfound" ? 404 : 502;
  return { props: { ok: false, bbs, kind: r.kind === "notfound" ? "notfound" : "error", board, pid } };
};

/** 推文時間（"MM/DD HH:MM"）→ 發文後第幾分鐘 */
function minutesAfter(posted: Date, timeText: string): number | null {
  const m = /(\d{1,2})\/(\d{1,2})\s+(\d{1,2}):(\d{2})/.exec(timeText);
  if (!m) return null;
  // 推文時間是台灣時間
  const year = Number(posted.toLocaleString("en-US", { timeZone: "Asia/Taipei", year: "numeric" }));
  let t = Date.UTC(year, Number(m[1]) - 1, Number(m[2]), Number(m[3]) - 8, Number(m[4]));
  if (t < posted.getTime() - 86400000) t = Date.UTC(year + 1, Number(m[1]) - 1, Number(m[2]), Number(m[3]) - 8, Number(m[4]));
  return Math.max(0, (t - posted.getTime()) / 60000);
}

function histogram(posted: Date, pushes: Push[]) {
  const mins = pushes.map((p) => minutesAfter(posted, p.time)).filter((x): x is number => x !== null);
  if (mins.length === 0) return null;
  const span = Math.max(...mins, 60);
  const bucket = Math.max(30, Math.ceil(span / 24 / 30) * 30);
  const n = Math.min(48, Math.floor(span / bucket) + 1);
  const counts = Array(n).fill(0);
  for (const m of mins) counts[Math.min(n - 1, Math.floor(m / bucket))]++;
  const max = Math.max(...counts);
  const peak = counts.indexOf(max);
  return { counts, max, peak, bucket, n };
}

const FILTERS: [string, string][] = [["all", "全部"], ["推", "推"], ["噓", "噓"], ["op", "原PO"]];

export default function ArticlePage(p: Props) {
  const [filter, setFilter] = useState("all");
  const [showAll, setShowAll] = useState(false);
  // 公開站沒有的文章（例如未滿 3 天、已刪除、不是爆文）：登入的會員依權限向會員 API 取
  const [memberData, setMemberData] = useState<ArticleData | null>(null);
  const [memberTried, setMemberTried] = useState(false);
  // 會員 API 看不到時的原因：未登入 → 請註冊登入；登入但沒權限 → 說明原因（例如發文滿 3 天後才能看）
  const [locked, setLocked] = useState<{ kind: "unlock" } | { kind: "locked"; message: string; availableAt: string | null } | null>(null);
  const notFound = !p.ok && (p.kind === "notfound" || p.kind === "expired") && !!p.board && !!p.pid;
  useEffect(() => {
    if (!notFound || p.ok) return;
    m<ArticleData>("GET", `/a/${encodeURIComponent(p.board!)}/${encodeURIComponent(p.pid!)}`)
      .then(setMemberData)
      .catch((e) => {
        if (!(e instanceof MemberError)) return;
        if (e.status === 401) setLocked({ kind: "unlock" });
        else if (e.status === 403 && e.data?.error === "locked") setLocked({ kind: "locked", message: e.message, availableAt: e.data.available_at ?? null });
      })
      .finally(() => setMemberTried(true));
  }, [notFound, p]);
  const d = p.ok ? p.data : memberData;
  // 有「看備份圖片」權限的會員：取得這篇的原圖網址 → 備份圖片 ID（原圖失效時改顯示備份）
  const [backups, setBackups] = useState<Map<string, string> | null>(null);
  const artKey = d ? `${d.article.board}/${d.article.ptt_id}` : "";
  useEffect(() => {
    if (!artKey) return;
    let stop = false;
    m<{ perms: Record<string, boolean> }>("GET", "/me")
      .then((me) => (me.perms?.images ? m<{ items: { url: string; id: string }[] }>("GET", `/a/${artKey}/images`) : null))
      .then((r) => { if (!stop && r) setBackups(new Map(r.items.map((x) => [x.url, x.id]))); })
      .catch(() => {});
    return () => { stop = true; };
  }, [artKey]);
  const hist = useMemo(() => (d ? histogram(new Date(d.article.posted_ts), d.pushes) : null), [d]);
  if (notFound && !memberTried && !memberData) return <Status kind="loading" bbs={p.bbs} />;
  if (!d && locked?.kind === "unlock") return <Status kind="unlock" bbs={p.bbs} />;
  if (!d && locked?.kind === "locked") return <Status kind="locked" bbs={p.bbs} message={locked.message} availableAt={locked.availableAt} />;
  if (!d) return <Status kind={p.ok ? "error" : p.kind} bbs={p.bbs} message={p.ok ? undefined : p.message} endsAt={p.ok ? undefined : p.endsAt} />;
  const a = d.article;
  // 會員檢視（公開站沒有的文章）沒有公開的圖片清單：用有備份的圖（先試原圖，失敗再看備份）
  const images = new Set(d.images.length > 0 ? d.images : [...(backups?.keys() ?? [])]);
  const list = mergePushes(d.pushes)
    .map((x) => ({ ...x, op: !x.masked && !!x.op }))
    .filter((x) => filter === "all" || (filter === "op" ? x.op : x.tag === filter));
  // 作者在推文之間補的文字：依位置插回推文列表（只在「全部」「原PO」顯示）
  type Row = { k: number; x?: (typeof list)[number]; r?: { after: number; text: string } };
  const rows: Row[] = [
    ...list.map((x) => ({ k: x.floor, x })),
    ...(filter === "all" || filter === "op" ? (d.article.replies ?? []).map((r) => ({ k: r.after + 0.5, r })) : []),
  ].sort((p1, p2) => p1.k - p2.k);
  const visible = showAll ? rows : rows.slice(0, 300);
  const total = a.up + a.down + a.arrow || 1;
  const upPct = (100 * a.up) / total;
  const downPct = (100 * a.down) / total;
  const hotMin = a.hot_at ? Math.round((new Date(a.hot_at).getTime() - new Date(a.posted_ts).getTime()) / 60000) : null;
  const fmtDur = (m: number) => (m < 60 ? `${m} 分鐘` : m < 1440 ? `${Math.round(m / 60)} 小時` : `${Math.round(m / 1440)} 天`);

  return (
    <BackupContext.Provider value={backups}>
    <Layout title={`${titleOf(a.title)} · ${a.board_title} · PinTT`} bbs={p.bbs} site={d.site} activeBoard={a.board} boards={d.boards} ticker={d.ticker}
            meta={{
              type: "article",
              path: articleHref(a.board, a.ptt_id),
              // 分享預覽：看板、推噓數、內文開頭（不含網址）；有圖就用第一張圖
              description: `${a.board_title}板・推 ${a.up}・噓 ${a.down}｜${(a.body ?? "").replace(/https?:\/\/\S+/g, "").replace(/\s+/g, " ").trim().slice(0, 120)}`,
              image: d.images.map((u) => directImage(u)).find((u): u is string => !!u && u.startsWith("https://")),
            }}>
      <div className="wrap layout">
        <main className="main">
          <nav className="meta" aria-label="麵包屑"><Link href="/">熱門</Link><span aria-hidden="true">›</span><Link href={`/b/${a.board}`}>{a.board_title} {a.board}</Link></nav>
          <article className="art">
            <div className="art-head">
              <div className="meta">
                <span className="chip">{a.board_title}</span>
                {a.hot_at ? <span className="chip" style={{ background: "var(--hot-bg)", color: "var(--hot)" }}>爆 {a.net}</span> : <span className="chip">推文 {a.net}</span>}
                <span>{a.author} · {fmtTime(a.posted_ts)}</span>
                <Bookmark id={a.id} className="push-right" />
              </div>
              <h1>{titleOf(a.title)}</h1>
              <div className="source">
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true"><path d="M10 14 21 3M15 3h6v6M21 14v5a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5" /></svg>
                <span>
                  備份自 PTT {a.board_title}板，版權屬原作者。
                  {a.last_fetched_at && <>最後更新 {fmtTime(a.last_fetched_at)}（已記錄 {d.snapshots} 次快照）。</>}
                  {a.deleted_on_ptt && <strong> 原文已在 PTT 刪除。</strong>}
                </span>
                <a href={a.source_url} target="_blank" rel="noopener noreferrer nofollow">前往原文 ptt.cc ↗</a>
              </div>
            </div>
            <div className="art-body">{a.body ? <Body text={a.body} images={images} /> : "（沒有內容）"}</div>
          </article>

          <section className="pushes-panel" aria-label="推文">
            <div className="titlebar">
              <h2>推文 <span className="muted" style={{ fontWeight: 500, fontSize: 15 }}>{num(d.pushes.length)} 則{list.length < d.pushes.length && filter === "all" ? `（合併斷行後 ${num(list.length)} 則）` : ""}</span></h2>
              <div className="seg" role="group" aria-label="篩選推文">
                {FILTERS.map(([k, label]) => (
                  <a key={k} href="#" role="button" aria-pressed={filter === k} className={filter === k ? "on" : ""}
                     onClick={(e) => { e.preventDefault(); setFilter(k); }}>{label}</a>
                ))}
              </div>
            </div>
            {hist && (
              <div>
                <span className="muted" style={{ fontSize: 12 }}>推文時間分佈（每 {hist.bucket >= 60 ? `${hist.bucket / 60} 小時` : `${hist.bucket} 分鐘`}）</span>
                <div className="hist" aria-hidden="true">
                  {hist.counts.map((c, i) => (
                    <span key={i} className={i === hist.peak ? "peak" : ""} style={{ height: `${Math.max(2, (100 * c) / hist.max)}%`, animationDelay: `${i * 20}ms` }} />
                  ))}
                </div>
                <div className="hist-axis"><span>發文</span><span>+{fmtDur(Math.round((hist.n * hist.bucket) / 2))}</span><span>+{fmtDur(hist.n * hist.bucket)}</span></div>
              </div>
            )}
            {visible.length === 0 ? <p className="muted">沒有符合的推文。</p> : (
              <div className="plist">
                {visible.map(({ x, r, k }) => r ? (
                  <div className={"prow reply" + (/^※ 編輯/.test(r.text) ? " sys-edit" : "")} key={`r${k}`}>
                    <PushText text={r.text} images={images} />
                  </div>
                ) : x && (
                  <div className="prow" key={x.floor}>
                    <span className="fl">{x.floor}F</span>
                    <span className={x.tag === "推" ? "up" : "down"}>{x.tag}</span>
                    {x.masked ? <span className="mk">此推文已應要求遮蔽</span> : (
                      <>
                        <span className="pid"><span>{x.user}</span>{x.op && <span className="op">原PO</span>}</span>
                        <span className="pt"><PushText text={x.content ?? ""} images={images} /></span>
                      </>
                    )}
                    <span className="tm">{x.time}</span>
                  </div>
                ))}
              </div>
            )}
            {!showAll && rows.length > 300 && (
              <button type="button" className="btn" style={{ alignSelf: "center" }} onClick={() => setShowAll(true)}>顯示全部推文（還有 {num(rows.length - 300)} 則）</button>
            )}
            <p className="sync-note">
              本頁面並非與 PTT 原文即時同步，最新版請 <a href={a.source_url} target="_blank" rel="noopener noreferrer nofollow">前往原文 ptt.cc ↗</a>
            </p>
          </section>
        </main>

        <aside className="aside aside-art">
          <section className="panel">
            <h2>推噓統計</h2>
            <div className="donut-row">
              <svg width="96" height="96" viewBox="0 0 36 36" role="img" aria-label={`推 ${a.up}、噓 ${a.down}、箭頭 ${a.arrow}`}>
                <circle cx="18" cy="18" r="15.9" fill="none" stroke="var(--input)" strokeWidth="4" />
                <circle cx="18" cy="18" r="15.9" fill="none" stroke="var(--push)" strokeWidth="4" strokeDasharray={`${upPct} ${100 - upPct}`} strokeDashoffset="25" />
                <circle cx="18" cy="18" r="15.9" fill="none" stroke="var(--boo)" strokeWidth="4" strokeDasharray={`${downPct} ${100 - downPct}`} strokeDashoffset={25 - upPct} />
              </svg>
              <div>
                <span><span className="up">推</span> {num(a.up)}</span>
                <span><span className="down">噓</span> {num(a.down)}</span>
                <span><span className="muted">→</span> {num(a.arrow)}</span>
              </div>
            </div>
            {hotMin !== null && (
              <div className="muted" style={{ fontSize: 13, lineHeight: 1.6 }}>
                發文後 <strong style={{ color: "var(--text)" }}>{fmtDur(Math.max(1, hotMin))}</strong> 達到爆文
                {hist && hist.max > 1 && <>，推文最密集在發文後約 {fmtDur(hist.peak * hist.bucket)}</>}。
              </div>
            )}
          </section>
          {d.related.length > 0 && (
            <section className="panel rising">
              <h2>{a.board_title}板近期爆文</h2>
              {d.related.map((r) => (
                <Link key={r.ptt_id} href={articleHref(r.board, r.ptt_id)}>
                  <span className="t">{titleOf(r.title)}</span>
                  <span className="s">
                    <span className="g">爆 {r.net}</span>
                    {r.up !== undefined && <>
                      <span className="up">推 {num(r.up)}</span>
                      <span className="down">噓 {num(r.down ?? 0)}</span>
                      <span className="muted">→ {num(r.arrow ?? 0)}</span>
                    </>}
                  </span>
                  {r.up !== undefined && (() => {
                    const t = r.up + (r.down ?? 0) + (r.arrow ?? 0) || 1;
                    return (
                      <span className="ratio" aria-hidden="true">
                        <span className="u" style={{ width: `${(100 * r.up) / t}%` }} />
                        <span className="d" style={{ width: `${(100 * (r.down ?? 0)) / t}%` }} />
                      </span>
                    );
                  })()}
                </Link>
              ))}
            </section>
          )}
          <section className="panel">
            <h2>這是你的文章或推文？</h2>
            <p className="muted" style={{ margin: 0, fontSize: 14, lineHeight: 1.7 }}>可以線上申請刪除這篇、遮蔽你在這篇的推文，或遮蔽你在全站的文章與推文。</p>
            <Link href={`/request?board=${encodeURIComponent(a.board)}&pid=${encodeURIComponent(a.ptt_id)}`} rel="nofollow" style={{ color: "var(--hot)", fontWeight: 700, fontSize: 14 }}>申請刪除／遮蔽 ›</Link>
          </section>
          <div className="pttp-sticky">
            <PttPreview board={a.board} title={titleOf(a.title)} author={a.author} postedTs={a.posted_ts} body={a.body} pushes={d.pushes} href={a.source_url} />
            <Link href="/" className="pintt-home" aria-label="回 PinTT 首頁">
              <Logo cell={3} />
              <span className="hint">回首頁</span>
            </Link>
          </div>
        </aside>
      </div>
    </Layout>
    </BackupContext.Provider>
  );
}
