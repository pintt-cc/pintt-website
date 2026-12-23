import type { GetServerSideProps } from "next";
import Link from "next/link";
import { useEffect, useMemo, useRef, useState } from "react";
import Body from "@/components/Body";
import Bookmark from "@/components/Bookmark";
import Danmaku from "@/components/Danmaku";
import PushText from "@/components/PushText";
import PttPreview from "@/components/PttPreview";
import Logo from "@/components/Logo";
import { mergePushes } from "@/lib/pushes";
import { dayLabel, periodHref, taipeiToday, topicHref } from "@/lib/day";
import { minutesAfter } from "@/lib/danmaku";
import Layout from "@/components/Layout";
import Status from "@/components/Status";
import { BackupContext } from "@/components/BackupImage";
import { BoardContext } from "@/lib/pttref";
import { ShortLinkContext } from "@/lib/shortlinks";
import { MemeLinkContext } from "@/lib/memelinks";
import { api, bbsFromCookie } from "@/lib/api";
import { m, MemberError, loadMe } from "@/lib/member";
import { articleHref, directImage, fmtShort, fmtTime, URL_PATTERN, num, pushTimeWithYear, snippet, threadHref, titleOf } from "@/lib/format";
import type { ArticleData, Brief, Push } from "@/lib/types";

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

// 分佈圖用的精確時間：1 小時 30 分、2 天 3 小時
const fmtSpan = (m: number) => {
  if (m < 60) return `${m} 分`;
  if (m < 1440) return m % 60 ? `${Math.floor(m / 60)} 小時 ${m % 60} 分` : `${m / 60} 小時`;
  const h = Math.round((m % 1440) / 60);
  return h ? `${Math.floor(m / 1440)} 天 ${h} 小時` : `${m / 1440} 天`;
};
const fmtDur = (m: number) => (m < 60 ? `${m} 分鐘` : m < 1440 ? `${Math.round(m / 60)} 小時` : `${Math.round(m / 1440)} 天`);

/**
 * 推文時間分佈圖。滑鼠所在的長條是這個元件自己的狀態：
 * 移動滑鼠只重畫這張圖，不會讓整個文章頁（幾千則推文的合併、篩選）跟著重算。
 */
function PushHistogram({ hist }: { hist: NonNullable<ReturnType<typeof histogram>> }) {
  const [hover, setHover] = useState<{ i: number; x: number; y: number; w: number } | null>(null);
  return (
    <div>
      <span className="muted" style={{ fontSize: 12 }}>推文時間分佈（每 {hist.bucket >= 60 ? `${hist.bucket / 60} 小時` : `${hist.bucket} 分鐘`}）</span>
      {/* 滑鼠移到長條上：小浮動視窗跟著游標顯示該時段的推文數（鍵盤聚焦、手機點一下時顯示在長條上方） */}
      <div className="hist" onMouseLeave={() => setHover(null)} onBlur={() => setHover(null)}>
        {hist.counts.map((c: number, i: number) => {
          const label = `發文後 ${fmtSpan(i * hist.bucket)}～${fmtSpan((i + 1) * hist.bucket)}：${num(c)} 則推文`;
          const at = (e: React.SyntheticEvent<HTMLElement>, x?: number, y?: number) => {
            const box = e.currentTarget.parentElement!.getBoundingClientRect();
            const bar = e.currentTarget.getBoundingClientRect();
            setHover({ i, x: (x ?? bar.left + bar.width / 2) - box.left, y: (y ?? bar.top) - box.top, w: box.width });
          };
          return (
            <span key={i} className={i === hist.peak ? "peak" : ""} aria-label={label} tabIndex={0}
                  onMouseMove={(e) => at(e, e.clientX, e.clientY)} onFocus={(e) => at(e)} onClick={(e) => at(e, e.clientX, e.clientY)}
                  style={{ height: `${Math.max(2, (100 * c) / hist.max)}%`, animationDelay: `${i * 20}ms` }} />
          );
        })}
        {hover !== null && hover.i < hist.n && (
          <div className="hist-tip" role="tooltip"
               style={{ left: hover.x, top: hover.y, transform: `translate(${hover.x > hover.w / 2 ? "calc(-100% - 10px)" : "10px"}, calc(-100% - 8px))` }}>
            發文後 {fmtSpan(hover.i * hist.bucket)}～{fmtSpan((hover.i + 1) * hist.bucket)}<br /><b>{num(hist.counts[hover.i])}</b> 則推文
          </div>
        )}
      </div>
      <div className="hist-axis"><span>發文</span><span>+{fmtDur(Math.round((hist.n * hist.bucket) / 2))}</span><span>+{fmtDur(hist.n * hist.bucket)}</span></div>
    </div>
  );
}

const FILTERS: [string, string][] = [["all", "全部"], ["推", "推"], ["噓", "噓"], ["op", "原PO"]];

export default function ArticlePage(p: Props) {
  const [filter, setFilter] = useState("all");
  const [showAll, setShowAll] = useState(false);
  // 點推文：凸顯同一人的推文，其餘變淡；再點一次（或點「取消」）恢復
  const [focusUser, setFocusUser] = useState<string | null>(null);
  // 公開站沒有的文章（例如未滿 3 天、已刪除、不是爆文）：登入的會員依權限向會員 API 取
  const [memberData, setMemberData] = useState<ArticleData | null>(null);
  const [memberTried, setMemberTried] = useState(false);
  // 會員 API 看不到時的原因：未登入 → 請註冊登入；登入但沒權限 → 說明原因（例如發文滿 3 天後才能看）
  const [locked, setLocked] = useState<{ kind: "unlock" } | { kind: "locked" | "removed"; message: string } | null>(null);
  const notFound = !p.ok && (p.kind === "notfound" || p.kind === "expired") && !!p.board && !!p.pid;
  // 舊文在冷儲存：會員 API 回 202（排隊取回中），每 10 秒再問一次
  const [restoring, setRestoring] = useState<{ message: string; ahead: number } | null>(null);
  const [retry, setRetry] = useState(0);
  const failures = useRef(0);
  const [restoreFailed, setRestoreFailed] = useState("");
  useEffect(() => {
    if (!notFound || p.ok) return;
    let stop = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    m<any>("GET", `/a/${encodeURIComponent(p.board!)}/${encodeURIComponent(p.pid!)}`)
      .then((r) => {
        if (stop) return;
        failures.current = 0;
        if (r?.status === "restoring") {
          setRestoring({ message: r.message, ahead: r.ahead ?? 0 });
          timer = setTimeout(() => setRetry((n) => n + 1), 10_000);
        } else {
          setRestoring(null);
          setMemberData(r as ArticleData);
        }
      })
      .catch((e) => {
        if (stop) return;
        if (e instanceof MemberError && e.data?.error === "archive_unavailable") {
          setRestoreFailed(e.message);
          return;
        }
        if (!(e instanceof MemberError) || e.status === 429 || e.status >= 500) {
          // 暫時性失敗不代表文章消失，維持還原畫面並有限次退避。
          if (++failures.current > 5) {
            setRestoreFailed("暫時無法取得文章，請稍後重新整理。");
          } else {
            setRestoring(prev => prev ?? { message: "暫時無法取得文章，稍後自動重試…", ahead: 0 });
            timer = setTimeout(() => setRetry(n => n + 1), Math.min(60000, 10000 * failures.current));
          }
          return;
        }
        setRestoring(null);
        if (e.status === 401) setLocked({ kind: "unlock" });
        else if (e.status === 403 && e.data?.error === "locked") setLocked({ kind: e.data.reason === "removed" ? "removed" : "locked", message: e.message });
      })
      .finally(() => { if (!stop) setMemberTried(true); });
    return () => { stop = true; if (timer) clearTimeout(timer); };
  }, [notFound, p, retry]);
  const d = p.ok ? p.data : memberData;
  // 有「看備份圖片」權限的會員：取得這篇的原圖網址 → 備份圖片 ID（原圖失效時可以按按鈕改看備份）
  const [backups, setBackups] = useState<Map<string, string> | null>(null);
  const artKey = d ? `${encodeURIComponent(d.article.board)}/${encodeURIComponent(d.article.ptt_id)}` : "";
  useEffect(() => {
    setBackups(null);
    if (!artKey) return;
    let stop = false;
    loadMe()
      .then((me) => (me?.perms?.images ? m<{ items: { url: string; id: string }[]; scoped?: boolean }>("GET", `/a/${artKey}/images`) : null))
      .then((r) => {
        if (stop || !r) return;
        const prefix = r.scoped ? `/api/m/a/${artKey}/img/` : "/api/m/img/";
        setBackups(new Map(r.items.map((x) => [x.url, prefix + encodeURIComponent(x.id)])));
      })
      .catch(() => {});
    return () => { stop = true; };
  }, [artKey]);
  const hist = useMemo(() => (d ? histogram(new Date(d.article.posted_ts), d.pushes) : null), [d]);
  // 合併同一人連續的推文：只在文章資料變了才重算（切換篩選、凸顯某人、圖表的滑鼠移動都不用重做）
  const merged = useMemo(() => (d ? mergePushes(d.pushes).map((x) => ({ ...x, op: !x.masked && !!x.op })) : []), [d]);
  if (notFound && !memberTried && !memberData) return <Status kind="loading" bbs={p.bbs} />;
  if (!d && restoreFailed) return <Status kind="error" bbs={p.bbs} message={restoreFailed} />;
  if (!d && restoring) return <Status kind="restoring" bbs={p.bbs} message={restoring.ahead > 0 ? `${restoring.message}（前面還有 ${restoring.ahead} 個）` : restoring.message} />;
  if (!d && locked?.kind === "unlock") return <Status kind="unlock" bbs={p.bbs} />;
  if (!d && locked && locked.kind !== "unlock") return <Status kind={locked.kind} bbs={p.bbs} message={locked.message} />;
  if (!d) return <Status kind={p.ok ? "error" : p.kind} bbs={p.bbs} message={p.ok ? undefined : p.message} endsAt={p.ok ? undefined : p.endsAt} />;
  const a = d.article;
  // 會員檢視（公開站沒有的文章）沒有公開的圖片清單：用有備份的圖（先試原圖，失敗再看備份）
  const images = new Set(d.images.length > 0 ? d.images : [...(backups?.keys() ?? [])]);
  const videos = new Set(d.videos ?? []);
  const list = merged.filter((x) => filter === "all" || (filter === "op" ? x.op : x.tag === filter));
  // 作者在推文之間補的文字：依位置插回推文列表（只在「全部」「原PO」顯示）
  type Row = { k: number; x?: (typeof list)[number]; r?: { after: number; text: string } };
  const rows: Row[] = [
    ...list.map((x) => ({ k: x.floor, x })),
    ...(filter === "all" || filter === "op" ? (d.article.replies ?? []).map((r) => ({ k: r.after + 0.5, r })) : []),
  ].sort((p1, p2) => p1.k - p2.k);
  // 先顯示前 100 則（頁面比較輕），其餘按了才展開
  const FIRST = 100;
  const visible = showAll ? rows : rows.slice(0, FIRST);
  const total = a.up + a.down + a.arrow || 1;
  const upPct = (100 * a.up) / total;
  const downPct = (100 * a.down) / total;
  const hotMin = a.hot_at ? Math.round((new Date(a.hot_at).getTime() - new Date(a.posted_ts).getTime()) / 60000) : null;
  const bodyUrls: string[] = (a.body ?? "").match(new RegExp(URL_PATTERN, "g")) ?? [];
  const base = (d.site?.base_url ?? "").replace(/\/$/, "");
  const shareImage =
    bodyUrls.filter((u) => d.images.includes(u)).map((u) => directImage(u)).find((u): u is string => !!u && u.startsWith("https://"))
    ?? (base.startsWith("https://") ? (d.previews ?? []).filter((x) => x.img?.startsWith("/api/lp/") && bodyUrls.includes(x.url)).map((x) => base + x.img)[0] : undefined);
  const shorts = new Map((d.shortlinks ?? []).map((x) => [x.url, x.final]));
  const memeLinks = new Map(Object.entries(d.memes ?? {}));
  const artPath = articleHref(a.board, a.ptt_id);
  // 發文那天（台灣時間）
  const postedDay = taipeiToday(new Date(a.posted_ts));
  const ldBase = base.startsWith("https://") ? base : "https://pintt.cc";
  const artUrl = `${ldBase}${artPath}`;
  const cleanTitle = titleOf(a.title);
  const cleanText = snippet(a.body, 500);
  // 搜尋結果的描述：內文開頭在前（新聞不帶「1.媒體來源」這些欄位名稱），看板與推噓數在後
  const lead = snippet(a.body, 110);
  const stats = `${a.board_title}板${a.hot_at ? "爆文" : ""}・推 ${a.up} 噓 ${a.down}`;
  const description = lead ? `${lead}｜${stats}` : `${cleanTitle}｜${stats}`;
  const articleLd: Record<string, unknown>[] = [
    {
      "@context": "https://schema.org",
      "@type": "DiscussionForumPosting",
      headline: cleanTitle,
      text: cleanText,
      url: artUrl,
      mainEntityOfPage: artUrl,
      datePublished: a.posted_ts,
      inLanguage: "zh-Hant-TW",
      articleSection: a.board_title,
      isPartOf: { "@type": "WebPage", name: `PTT ${a.board_title}板`, url: `${ldBase}/b/${a.board}` },
      author: { "@type": "Person", name: a.author },
      ...(shareImage ? { image: shareImage } : {}),
      interactionStatistic: [
        { "@type": "InteractionCounter", interactionType: "https://schema.org/LikeAction", userInteractionCount: a.up },
        { "@type": "InteractionCounter", interactionType: "https://schema.org/DislikeAction", userInteractionCount: a.down },
        { "@type": "InteractionCounter", interactionType: "https://schema.org/CommentAction", userInteractionCount: a.up + a.down + a.arrow },
      ],
      commentCount: d.pushes.length,
      // 推文當作討論串的回覆（Google 搜尋的「討論與論壇」結果用）：前 30 則，ID 已遮蔽，被要求遮蔽的不放
      comment: merged
        .filter((x) => !x.masked && x.user && x.content)
        .slice(0, 30)
        .map((x) => {
          const t = /^(\d{4})\/(\d{2})\/(\d{2})\s+(\d{2}):(\d{2})/.exec(pushTimeWithYear(a.posted_ts, x.time).trim());
          return {
            "@type": "Comment",
            text: x.content,
            author: { "@type": "Person", name: x.user },
            ...(t ? { datePublished: `${t[1]}-${t[2]}-${t[3]}T${t[4]}:${t[5]}:00+08:00` } : {}),
          };
        }),
    },
    {
      "@context": "https://schema.org",
      "@type": "BreadcrumbList",
      itemListElement: [
        { "@type": "ListItem", position: 1, name: "PinTT", item: `${ldBase}/` },
        { "@type": "ListItem", position: 2, name: `${a.board_title} (${a.board})`, item: `${ldBase}/b/${a.board}` },
        { "@type": "ListItem", position: 3, name: cleanTitle, item: artUrl },
      ],
    },
  ];

  return (
    <BackupContext.Provider value={backups}>
    <BoardContext.Provider value={a.board}>
    <ShortLinkContext.Provider value={shorts}>
    <MemeLinkContext.Provider value={memeLinks}>
    <Layout title={`${cleanTitle} · ${a.board_title} · PinTT`} bbs={p.bbs} site={d.site} activeBoard={a.board} boards={d.boards} ticker={d.ticker}
            noindex={p.ok && d.indexable === false}
            jsonLd={articleLd}
            meta={{
              type: "article",
              path: artPath,
              publishedTime: a.posted_ts,
              modifiedTime: a.last_fetched_at,
              section: a.board_title,
              // 分享預覽：看板、推噓數、內文開頭（不含網址）；有圖就用第一張圖
              description,
              // 分享預覽的圖：本文裡的第一張圖（推文裡的圖常是梗圖，不用）；本文沒有圖就用新聞連結的預覽縮圖
              image: shareImage,
            }}>
      <div className="wrap layout">
        <main className="main">
          <article className="art">
            <div className="art-head">
              <div className="art-top-row">
                <div className="art-badges">
                  <Link href={`/b/${encodeURIComponent(a.board)}/all`} className="chip" title={`${a.board_title}板全部文章`}>{a.board_title}</Link>
                  {a.hot_at ? <span className="chip" style={{ background: "var(--hot-bg)", color: "var(--hot)" }}>爆 {a.net}</span> : <span className="chip">推文 {a.net}</span>}
                  <span className="art-author">{a.author} · {fmtTime(a.posted_ts)}</span>
                </div>
                {/* 推文彈幕在收藏鈕左邊（收藏鈕只有會員看得到） */}
                <span className="art-actions">
                  <Danmaku postedTs={a.posted_ts} pushes={d.pushes} bbs={p.bbs} />
                  <Bookmark id={a.id} />
                </span>
              </div>
              <h1>{titleOf(a.title)}</h1>
              {(d.topics?.length ?? 0) > 0 && (
                <nav className="chips-row art-topics" aria-label="相關話題">
                  {d.topics!.map(({ t }) => <Link key={t} href={topicHref(t)} className="chip small"># {t}</Link>)}
                </nav>
              )}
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
            <div className="art-body">{a.body ? <Body text={a.body} images={images} videos={videos} previews={d.previews} direct={d.image_direct} alt={cleanTitle} /> : "（沒有內容）"}</div>
          </article>

          {d.digest && (
            <section className="digest" aria-label="鄉民怎麼說">
              <div className="digest-head">
                <h2>鄉民怎麼說</h2>
                <span className="muted">AI 整理自 {num(d.pushes.length)} 則推文，僅供參考</span>
              </div>
              <p className="digest-sum">{d.digest.summary}</p>
              {d.digest.views.length > 0 && (
                <ul className="digest-views">
                  {d.digest.views.map((v, i) => (
                    <li key={i}><span className="chip small">{v.label}</span><span className="muted digest-share">{v.share}</span><span>{v.text}</span></li>
                  ))}
                </ul>
              )}
            </section>
          )}

          {d.thread && (
            <section className="thread-box" aria-label="討論串">
              <div className="digest-head">
                <h2>討論串</h2>
                <Link href={threadHref(a.board, d.thread.root)} className="muted">原文與回文共 {num(d.thread.n)} 篇 ›</Link>
              </div>
              <ol className="thread-list">
                {d.thread.items.map((t) => (
                  <li key={t.ptt_id} className={t.ptt_id === a.ptt_id ? "cur" : ""}>
                    {t.ptt_id === a.ptt_id
                      ? <span className="t">{titleOf(t.title)}<span className="muted">（本篇）</span></span>
                      : <Link href={articleHref(t.board, t.ptt_id)} className="t">{titleOf(t.title)}</Link>}
                    <span className="s">{t.hot ? <span className="g">爆 {t.net}</span> : <span>推文 {t.net}</span>}{t.posted_ts && <span>{fmtShort(t.posted_ts)}</span>}</span>
                  </li>
                ))}
              </ol>
              {d.thread.n > d.thread.items.length && <Link href={threadHref(a.board, d.thread.root)} className="muted">看全部 {num(d.thread.n)} 篇 ›</Link>}
            </section>
          )}

          <section className="pushes-panel" aria-label="推文">
            <div className="titlebar">
              <h2>推文 <span className="muted" style={{ fontWeight: 500, fontSize: 15 }}>{num(d.pushes.length)} 則</span></h2>
              <div className="seg" role="group" aria-label="篩選推文">
                {FILTERS.map(([k, label]) => (
                  <a key={k} href="#" role="button" aria-pressed={filter === k} className={filter === k ? "on" : ""}
                     onClick={(e) => { e.preventDefault(); setFilter(k); }}>{label}</a>
                ))}
              </div>
            </div>
            {hist && <PushHistogram hist={hist} />}
            {visible.length === 0 ? <p className="muted">沒有符合的推文。</p> : (
              <div className={"plist" + (focusUser ? " focusing" : "")}>
                {visible.map(({ x, r, k }) => r ? (
                  <div className={"prow reply" + (/^※ 編輯/.test(r.text) ? " sys-edit" : "") + (focusUser && list.some((y) => y.op && (y.uk ?? y.user) === focusUser) ? " hl" : "")} key={`r${k}`}>
                    <PushText text={r.text} images={images} videos={videos} />
                  </div>
                ) : x && (
                  <div className={"prow" + (!x.masked && focusUser && (x.uk ?? x.user) === focusUser ? " hl" : "")} key={x.floor}
                       onClick={(e) => {
                         // 點連結、或正在選取文字時不切換
                         if ((e.target as HTMLElement).closest("a, button, video") || (window.getSelection()?.toString() ?? "") !== "") return;
                         if (x.masked) return;
                         const key = x.uk ?? x.user;
                         setFocusUser((cur) => (cur === key ? null : key));
                       }}>
                    <span className="fl">{x.floor}F</span>
                    <span className={"ptag " + (x.tag === "推" ? "up" : x.tag === "噓" ? "down" : "arr")}>{x.tag}</span>
                    {x.masked ? <span className="mk">此推文已應要求遮蔽</span> : (
                      <>
                        <span className="pid"><span className="uid">{x.user}</span>{x.op && <span className="op">原PO</span>}</span>
                        <span className="pt"><PushText text={x.content ?? ""} images={images} videos={videos} /></span>
                      </>
                    )}
                    <span className="tm">{pushTimeWithYear(a.posted_ts, x.time)}</span>
                  </div>
                ))}
              </div>
            )}
            {/* 浮在畫面底部，不佔版面：開關時推文不會跳動 */}
            {focusUser && (() => {
              const mine = list.filter((y) => !y.masked && (y.uk ?? y.user) === focusUser);
              return (
                <div className="pfocus" role="status">
                  <span>凸顯 <b>{mine[0]?.user ?? ""}</b> 的 {num(mine.length)} 則推文</span>
                  <button type="button" onClick={() => setFocusUser(null)}>取消</button>
                </div>
              );
            })()}
            {!showAll && rows.length > FIRST && (
              <button type="button" className="btn" style={{ alignSelf: "center" }} onClick={() => setShowAll(true)}>顯示全部推文（還有 {num(rows.length - FIRST)} 則）</button>
            )}
            <p className="sync-note">
              本頁面並非與 PTT 原文即時同步，最新版請 <a href={a.source_url} target="_blank" rel="noopener noreferrer nofollow">前往原文 ptt.cc ↗</a>
            </p>
          </section>

          {(d.prev || d.next) && (
            <nav className="art-nav" aria-label={`${a.board_title}板上一篇、下一篇`}>
              {d.prev ? <Link href={articleHref(d.prev.board, d.prev.ptt_id)} rel="prev"><span className="muted">‹ {a.board_title}板上一篇</span><span className="t">{titleOf(d.prev.title)}</span></Link> : <span />}
              {d.next ? <Link href={articleHref(d.next.board, d.next.ptt_id)} rel="next" className="r"><span className="muted">{a.board_title}板下一篇 ›</span><span className="t">{titleOf(d.next.title)}</span></Link> : <span />}
            </nav>
          )}
        </main>

        <aside className="aside aside-art">
          <section className="panel stats">
            <h2>推噓統計</h2>
            <div className="donut-row">
              <svg width="60" height="60" viewBox="0 0 36 36" role="img" aria-label={`推 ${a.up}、噓 ${a.down}、箭頭 ${a.arrow}`}>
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
              <div className="muted stats-note">
                發文後 <strong style={{ color: "var(--text)" }}>{fmtDur(Math.max(1, hotMin))}</strong> 達到爆文
                {hist && hist.max > 1 && <>，推文最密集在發文後約 {fmtDur(hist.peak * hist.bucket)}</>}。
              </div>
            )}
          </section>
          <section className="panel mine">
            <span>你的文章或推文？</span>
            <Link href={`/request?board=${encodeURIComponent(a.board)}&pid=${encodeURIComponent(a.ptt_id)}`} rel="nofollow">申請刪除／遮蔽 ›</Link>
          </section>
          <div className="pttp-box">
            <PttPreview board={a.board} title={titleOf(a.title)} author={a.author} postedTs={a.posted_ts} body={a.body} pushes={d.pushes} href={a.source_url} />
            <Link href="/" className="pintt-home" aria-label="回 PinTT 首頁">
              <Logo cell={3} />
              <span className="hint">回首頁</span>
            </Link>
          </div>
          <div className="aside-sticky">
            {(d.rising?.length ?? 0) > 0 && (
              <section className="panel rising">
                <h2><svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="var(--hot)" strokeWidth="2.2" aria-hidden="true"><path d="m3 17 6-6 4 4 8-8M15 7h6v6" /></svg>爬升最快</h2>
                {d.rising!.map((r) => (
                  <Link key={`${r.board}/${r.ptt_id}`} href={articleHref(r.board, r.ptt_id)}>
                    <span className="t">{titleOf(r.title)}</span>
                    <span className="s">{r.board_title} · <span className="g">▲ {r.gain}／小時</span> · {r.hot ? "爆" : "推文"} {r.net}</span>
                  </Link>
                ))}
              </section>
            )}
            {d.same_topic && (
              <section className="panel rising">
                <h2><Link href={topicHref(d.same_topic.t)}>「{d.same_topic.t}」的其他文章</Link></h2>
                {d.same_topic.items.map((r) => <BriefRow key={`${r.board}/${r.ptt_id}`} r={r} showBoard />)}
                <Link href={topicHref(d.same_topic.t)} className="muted more">看這個話題的全部文章 ›</Link>
              </section>
            )}
            {d.related.length > 0 && (
              <section className="panel rising">
                <h2>{a.board_title}板近期熱門</h2>
                {d.related.map((r) => <BriefRow key={r.ptt_id} r={r} />)}
              </section>
            )}
            {(d.headlines?.length ?? 0) > 0 && (
              <section className="panel rising">
                <h2>PTT 頭條</h2>
                {d.headlines!.map((r) => <BriefRow key={`${r.board}/${r.ptt_id}`} r={r} showBoard />)}
              </section>
            )}
            <section className="panel days">
              <h2>同一天的文章</h2>
              <Link href={periodHref(a.board, postedDay)}>{a.board_title}板 {dayLabel(postedDay)}爆文</Link>
              <Link href={periodHref(null, postedDay)}>全站 {dayLabel(postedDay)}爆文</Link>
              <Link href={`/b/${encodeURIComponent(a.board)}/all`}>{a.board_title}板全部文章</Link>
            </section>
          </div>
        </aside>
      </div>
    </Layout>
    </MemeLinkContext.Provider>
    </ShortLinkContext.Provider>
    </BoardContext.Provider>
    </BackupContext.Provider>
  );
}

/** 側欄文章列（近期熱門、PTT 頭條）：標題、看板、爆文的「爆 N」、推噓箭頭、紅綠條 */
function BriefRow({ r, showBoard = false }: { r: Brief; showBoard?: boolean }) {
  const t = (r.up ?? 0) + (r.down ?? 0) + (r.arrow ?? 0) || 1;
  return (
    <Link href={articleHref(r.board, r.ptt_id)}>
      <span className="t">{titleOf(r.title)}</span>
      <span className="s">
        {showBoard && <span className="muted">{r.board_title ?? r.board}</span>}
        {r.hot !== false && <span className="g">爆 {r.net}</span>}
        {r.up !== undefined && <>
          <span className="up">推 {num(r.up)}</span>
          <span className="down">噓 {num(r.down ?? 0)}</span>
          <span className="muted">→ {num(r.arrow ?? 0)}</span>
        </>}
      </span>
      {r.up !== undefined && (
        <span className="ratio" aria-hidden="true">
          <span className="u" style={{ width: `${(100 * r.up) / t}%` }} />
          <span className="d" style={{ width: `${(100 * (r.down ?? 0)) / t}%` }} />
        </span>
      )}
    </Link>
  );
}
