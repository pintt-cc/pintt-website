// RSS 2.0：/rss.xml（全站）、/b/<看板>/rss.xml、/topic/<話題>/rss.xml。
// 全站：上過首頁「即時熱門」的文章，剛上榜的在前（時間是第一次上榜的時間），不論是不是爆文。
// 看板、話題：最新的 30 篇「有收錄價值」的公開文章（爆文或有鄉民摘要的）。每篇只給標題、連結、時間、看板與一小段摘要，不給全文。
import type { GetServerSideProps } from "next";
import { api } from "@/lib/api";
import { articleHref, snippet, titleOf } from "@/lib/format";
import { topicHref } from "@/lib/dates";
import type { Site } from "@/lib/types";

type Feed = {
  site: Site; board: string | null; board_title: string | null; topic: string | null;
  items: { board: string; board_title: string; ptt_id: string; title: string | null; posted_ts: string; seen_at?: string | null; hot: boolean; net: number; summary: string | null; head: string | null }[];
};

// XML 1.0 不能有的控制字元拿掉（PTT 內文偶爾有），再跳脫
const x = (s: string) => s.replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f￾￿]/g, "").replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");

export function rssXml(d: Feed, base: string, self: string): string {
  const page = d.board ? `/b/${d.board}` : d.topic ? topicHref(d.topic) : "/";
  const title = d.board ? `PinTT ${d.board_title ?? d.board}板熱門文章` : d.topic ? `PinTT「${d.topic}」相關文章` : "PinTT：PTT 熱門文章";
  const desc = d.board ? `PTT ${d.board_title ?? d.board}板（${d.board}）最新的熱門文章。與 PTT 官方無關。` : d.topic ? `PTT 上和「${d.topic}」有關的最新熱門文章。與 PTT 官方無關。` : "剛登上 PinTT 首頁即時熱門的 PTT 文章與鄉民推文重點。與 PTT 官方無關。";
  const items = d.items.map((a) => {
    const link = base + articleHref(a.board, a.ptt_id);
    const text = (a.summary ?? "").trim() || snippet(a.head, 160);
    return [
      "<item>",
      `<title>${x(titleOf(a.title))}</title>`,
      `<link>${x(link)}</link>`,
      `<guid isPermaLink="true">${x(link)}</guid>`,
      `<pubDate>${new Date(a.seen_at ?? a.posted_ts).toUTCString()}</pubDate>`,
      `<category>${x(a.board_title || a.board)}</category>`,
      `<description>${x(`${text}${text ? "｜" : ""}${a.board_title || a.board}板${a.hot ? "爆文" : ""}・淨推 ${a.net}`)}</description>`,
      "</item>",
    ].join("");
  });
  return [
    `<?xml version="1.0" encoding="UTF-8"?>`,
    `<rss version="2.0" xmlns:atom="http://www.w3.org/2005/Atom"><channel>`,
    `<title>${x(title)}</title>`,
    `<link>${x(base + page)}</link>`,
    `<description>${x(desc)}</description>`,
    `<language>zh-TW</language>`,
    `<atom:link href="${x(base + self)}" rel="self" type="application/rss+xml"/>`,
    d.items[0] ? `<lastBuildDate>${new Date(d.items[0].seen_at ?? d.items[0].posted_ts).toUTCString()}</lastBuildDate>` : "",
    `<ttl>10</ttl>`,
    ...items,
    `</channel></rss>`,
  ].join("\n");
}

export function rssProps(kind: "site" | "board" | "topic"): GetServerSideProps {
  return async ({ req, res, params }) => {
    const one = (v: string | string[] | undefined) => (Array.isArray(v) ? v[0] : v) ?? "";
    const board = kind === "board" ? one(params?.board) : "";
    const key = kind === "topic" ? one(params?.key).trim() : "";
    if ((kind === "board" && !/^[A-Za-z0-9_-]{1,32}$/.test(board)) || (kind === "topic" && (!key || key.length > 60))) return { notFound: true };
    const q = new URLSearchParams(kind === "board" ? { board } : kind === "topic" ? { topic: key } : {});
    const r = await api<Feed>(req, `/api/feed?${q}`);
    if (r.kind === "notfound") return { notFound: true };
    if (r.kind !== "ok") {
      res.statusCode = r.kind === "maintenance" ? 503 : 502;
      res.setHeader("Retry-After", "300");
      res.setHeader("Cache-Control", "no-store");
      res.end();
      return { props: {} };
    }
    const d = r.data;
    // 話題的別名、舊名稱：轉到正式名稱的那一份
    if (kind === "topic" && d.topic && d.topic !== key) return { redirect: { destination: `${topicHref(d.topic)}/rss.xml`, permanent: true } };
    // 正式網址來自網站設定（不用請求的 Host 標頭）
    const base = /^https:\/\/[A-Za-z0-9.-]+$/.test((d.site?.base_url ?? "").replace(/\/$/, "")) ? d.site.base_url!.replace(/\/$/, "") : "https://pintt.cc";
    const self = kind === "board" ? `/b/${board}/rss.xml` : kind === "topic" ? `${topicHref(d.topic ?? key)}/rss.xml` : "/rss.xml";
    res.setHeader("Content-Type", "application/rss+xml; charset=utf-8");
    res.setHeader("Cache-Control", "public, max-age=600");
    // 訂閱來源本身不用被搜尋引擎當成網頁收錄
    res.setHeader("X-Robots-Tag", "noindex, follow");
    res.end(rssXml(d, base, self));
    return { props: {} };
  };
}
