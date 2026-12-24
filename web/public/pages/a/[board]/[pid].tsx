// 文章頁（公開網站）：伺服器端取資料、設定搜尋引擎與分享用的資訊，畫面本身在 views/ArticleView.tsx（和 pintt-viewer 共用）
import type { GetServerSideProps } from "next";
import { useEffect, useMemo, useRef, useState } from "react";
import { mergePushes } from "@/lib/pushes";
import Layout from "@/components/Layout";
import Status from "@/components/Status";
import { api, bbsFromCookie } from "@/lib/api";
import { m, MemberError, loadMe } from "@/lib/member";
import { articleHref, directImage, URL_PATTERN, pushTimeWithYear, snippet, titleOf } from "@/lib/format";
import { ArticleAside, ArticleMain, ArticleProviders } from "@/views/ArticleView";
import type { ArticleData } from "@/lib/types";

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


export default function ArticlePage(p: Props) {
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
  // 合併同一人連續的推文：只在文章資料變了才重算（切換篩選、凸顯某人、圖表的滑鼠移動都不用重做）
  const merged = useMemo(() => (d ? mergePushes(d.pushes).map((x) => ({ ...x, op: !x.masked && !!x.op })) : []), [d]);
  if (notFound && !memberTried && !memberData) return <Status kind="loading" bbs={p.bbs} />;
  if (!d && restoreFailed) return <Status kind="error" bbs={p.bbs} message={restoreFailed} />;
  if (!d && restoring) return <Status kind="restoring" bbs={p.bbs} message={restoring.ahead > 0 ? `${restoring.message}（前面還有 ${restoring.ahead} 個）` : restoring.message} />;
  if (!d && locked?.kind === "unlock") return <Status kind="unlock" bbs={p.bbs} />;
  if (!d && locked && locked.kind !== "unlock") return <Status kind={locked.kind} bbs={p.bbs} message={locked.message} />;
  if (!d) return <Status kind={p.ok ? "error" : p.kind} bbs={p.bbs} message={p.ok ? undefined : p.message} endsAt={p.ok ? undefined : p.endsAt} />;
  const a = d.article;
  const bodyUrls: string[] = (a.body ?? "").match(new RegExp(URL_PATTERN, "g")) ?? [];
  const base = (d.site?.base_url ?? "").replace(/\/$/, "");
  const shareImage =
    bodyUrls.filter((u) => d.images.includes(u)).map((u) => directImage(u)).find((u): u is string => !!u && u.startsWith("https://"))
    ?? (base.startsWith("https://") ? (d.previews ?? []).filter((x) => x.img?.startsWith("/api/lp/") && bodyUrls.includes(x.url)).map((x) => base + x.img)[0] : undefined);
  const artPath = articleHref(a.board, a.ptt_id);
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
    <ArticleProviders d={d} backups={backups}>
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
              // 都沒有就用本站產生的分享圖卡（看板、標題、推噓數、鄉民摘要）
              image: shareImage ?? (base.startsWith("https://") ? `${base}/api/og/a/${a.board}/${a.ptt_id}.png` : undefined),
            }}
            rss={{ href: `/b/${a.board}/rss.xml`, title: `PinTT ${a.board_title}板熱門文章` }}>
      <div className="wrap layout">
        <ArticleMain d={d} bbs={p.bbs} />
        <ArticleAside d={d} />
      </div>
    </Layout>
    </ArticleProviders>
  );
}
