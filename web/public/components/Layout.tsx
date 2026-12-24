import Head from "next/head";
import Link from "next/link";
import { useRouter } from "next/router";
import { useEffect, useRef, useState, type ReactNode } from "react";
import LightboxHost from "./Lightbox";
import Logo from "./Logo";
import MemberLinks from "./MemberLinks";
import type { Board, Brief, Site } from "@/lib/types";
import { articleHref, titleOf } from "@/lib/format";
import { promptInstall } from "@/lib/install";

export const FALLBACK_BOARDS: Board[] = [
  { name: "Gossiping", title: "八卦" },
  { name: "Stock", title: "股票" },
  { name: "C_Chat", title: "希洽" },
];

export default function Layout({
  title, bbs: initialBbs, site, boards, activeBoard, ticker, children, noindex, meta, jsonLd, rss,
}: {
  title: string; bbs: boolean; site?: Site; boards?: Board[]; activeBoard?: string | null; ticker?: Brief[];
  children: ReactNode; noindex?: boolean;
  /** 分享預覽（Discord、LINE、Facebook、X 等讀 Open Graph 標籤）：說明、圖片（絕對網址）、這頁的路徑 */
  meta?: {
    description?: string;
    image?: string;
    path?: string;
    type?: "website" | "article";
    publishedTime?: string;
    modifiedTime?: string | null;
    section?: string;
  };
  /** 結構化資料（JSON-LD，例如 DiscussionForumPosting / BreadcrumbList） */
  jsonLd?: Record<string, unknown> | Record<string, unknown>[];
  /** 這一頁對應的 RSS（看板、話題；沒給就是全站的） */
  rss?: { href: string; title: string };
}) {
  const [bbs, setBbs] = useState(initialBbs);
  const toggle = () => {
    const next = !bbs;
    setBbs(next);
    document.cookie = `bbs=${next ? 1 : 0}; path=/; max-age=31536000; samesite=lax`;
  };
  // 看板列：頁面有帶就用；沒帶的頁面（關於、會員、申請…）向 API 取同一份，全站一致。
  // 取得前先用上一頁記下的（sessionStorage），都沒有才用預設三個板
  const [fetched, setFetched] = useState<Board[] | null>(null);
  useEffect(() => {
    if (boards && boards.length) {
      try { sessionStorage.setItem("pintt_boards", JSON.stringify(boards)); } catch { /* 無痕模式等 */ }
      return;
    }
    try {
      const c = sessionStorage.getItem("pintt_boards");
      if (c) setFetched(JSON.parse(c));
    } catch { /* 忽略 */ }
  }, [boards]);
  const list = boards && boards.length ? boards : fetched && fetched.length ? fetched : FALLBACK_BOARDS;
  // 看板列可以左右捲動：目前所在的看板捲進畫面
  const navRef = useRef<HTMLElement>(null);
  useEffect(() => {
    navRef.current?.querySelector<HTMLElement>("a.on")?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [activeBoard]);
  // 原始碼連結：有伺服器端資料就用，沒有（會員頁等）就向 API 取
  const [src, setSrc] = useState(site?.source_url ?? "");
  const needBoards = !(boards && boards.length);
  useEffect(() => {
    if (site && !needBoards) return;
    fetch("/api/site").then((r) => (r.ok ? r.json() : null)).then((d) => {
      if (!site && d?.source_url) setSrc(d.source_url);
      if (needBoards && Array.isArray(d?.boards) && d.boards.length) {
        setFetched(d.boards);
        try { sessionStorage.setItem("pintt_boards", JSON.stringify(d.boards)); } catch { /* 忽略 */ }
      }
    }).catch(() => {});
  }, [site, needBoards]);
  const base = site?.base_url && /^https:\/\/[a-z0-9.-]+(:\d+)?$/i.test(site.base_url.replace(/\/$/, "")) ? site.base_url.replace(/\/$/, "") : "";
  const desc = (meta?.description ?? "PTT 熱門文章整理：熱度曲線、推噓統計、推文整理、BBS 風格。與 PTT 官方無關。").slice(0, 200);
  // 首頁的網站名稱（Google 搜尋結果顯示「PinTT」而不是網域）
  const { pathname } = useRouter();
  const siteLd = pathname === "/" && base
    ? JSON.stringify({ "@context": "https://schema.org", "@type": "WebSite", name: "PinTT", alternateName: ["pintt.cc"], url: `${base}/` }).replace(/</g, "\\u003c")
    : null;
  const extraLd = (Array.isArray(jsonLd) ? jsonLd : jsonLd ? [jsonLd] : []).map((obj) =>
    JSON.stringify(obj).replace(/</g, "\\u003c")
  );
  const canonicalPath = meta?.path ?? (pathname === "/" || pathname === "/boards" || pathname === "/about" ? pathname : undefined);
  const ogImage = meta?.image && /^https:\/\//.test(meta.image) ? meta.image : base ? `${base}/og-logo.png` : "";
  return (
    <div className={"app" + (bbs ? " bbs" : "")}>
      <Head>
        <title>{title}</title>
        <meta name="viewport" content="width=device-width, initial-scale=1" />
        {/* 搜尋引擎多半要點陣圖（48 的倍數）：.ico 與 PNG 都給，支援的瀏覽器用 SVG */}
        <link rel="icon" href="/favicon.ico" sizes="48x48" />
        <link rel="icon" href="/favicon.svg" type="image/svg+xml" />
        <link rel="icon" href="/icon-192.png" type="image/png" sizes="192x192" />
        <link rel="apple-touch-icon" href="/apple-touch-icon.png" />
        {/* 加到主畫面後以獨立視窗開啟 */}
        <link rel="manifest" href="/manifest.webmanifest" />
        <link rel="alternate" type="application/rss+xml" title={rss?.title ?? "PinTT：PTT 熱門文章"} href={rss?.href ?? "/rss.xml"} />
        <meta name="apple-mobile-web-app-title" content="PinTT" />
        {base && !noindex && canonicalPath && <link rel="canonical" href={base + canonicalPath} />}
        {siteLd && <script type="application/ld+json" dangerouslySetInnerHTML={{ __html: siteLd }} />}
        {extraLd.map((s, i) => (
          <script key={i} type="application/ld+json" dangerouslySetInnerHTML={{ __html: s }} />
        ))}
        {(noindex || !site?.indexable)
          ? <meta name="robots" content={site?.indexable ? "noindex, follow" : "noindex, nofollow"} />
          : <meta name="robots" content="index, follow, max-image-preview:large, max-snippet:-1, max-video-preview:-1" />}
        {/* 分享預覽：網址一律用設定的正式網址（不信任請求的 Host） */}
        <meta property="og:site_name" content="PinTT" />
        <meta property="og:title" content={title.replace(/ · PinTT$/, "")} />
        <meta property="og:type" content={meta?.type ?? "website"} />
        <meta property="og:locale" content="zh_TW" />
        <meta name="description" content={desc} />
        <meta property="og:description" content={desc} />
        {base && <meta property="og:url" content={base + (meta?.path ?? "/")} />}
        {ogImage && <meta property="og:image" content={ogImage} />}
        {meta?.publishedTime && <meta property="article:published_time" content={meta.publishedTime} />}
        {meta?.modifiedTime && <meta property="article:modified_time" content={meta.modifiedTime} />}
        {meta?.section && <meta property="article:section" content={meta.section} />}
        <meta name="twitter:card" content={meta?.image ? "summary_large_image" : "summary"} />
        <meta name="theme-color" content="#d70000" />
      </Head>
      <a href="#content" className="sr-only">跳到主要內容</a>
      <header className="header">
        <div className="wrap">
          <Link href="/" className="logo-chip" aria-label="PinTT 首頁"><Logo cell={4} /></Link>
          <nav className="nav" aria-label="看板" ref={navRef}>
            <Link href="/" className={!activeBoard && !/^\/(memes?|links?|fastest)(\/|$)/.test(pathname) ? "on" : ""}>熱門</Link>
            {site?.memes && <Link href="/memes" className={/^\/memes?(\/|$)/.test(pathname) ? "on" : ""}>梗圖</Link>}
            {/* 排行：爆文排行、轉貼排行（頁面裡可以互相切換），連結頁也算在這一區 */}
            <Link href={site?.links ? "/links" : "/fastest"} className={/^\/(links?|fastest)(\/|$)/.test(pathname) ? "on" : ""}>排行</Link>
            {list.map((b) => (
              <Link key={b.name} href={`/b/${b.name}`} className={activeBoard === b.name ? "on" : ""}>{b.title}</Link>
            ))}
          </nav>
          <div className="header-right">
            <Link href={activeBoard ? `/search?board=${encodeURIComponent(activeBoard)}` : "/search"} rel="nofollow" className="btn icon-btn" aria-label="搜尋文章" title="搜尋文章">
              <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" aria-hidden="true"><circle cx="11" cy="11" r="7" /><path d="m20 20-4-4" /></svg>
              <span className="hide-sm">搜尋</span>
            </Link>
            <Link href="/boards" className="btn icon-btn" aria-label="所有看板" title="所有看板">
              <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true"><rect x="3" y="3" width="7" height="7" rx="1.5" /><rect x="14" y="3" width="7" height="7" rx="1.5" /><rect x="3" y="14" width="7" height="7" rx="1.5" /><rect x="14" y="14" width="7" height="7" rx="1.5" /></svg>
              <span className="hide-sm">所有看板</span>
            </Link>
            <button type="button" className="btn bbs-btn" onClick={toggle} aria-pressed={bbs}>
              <span className="switch" aria-hidden="true" /><span>BBS<span className="hide-sm"> 風格</span></span>
            </button>
            {/* 收藏不用登入（存在瀏覽器；登入後存在帳戶） */}
            <Link href="/bookmarks" rel="nofollow" prefetch={false} className="btn icon-btn hdr-bm" aria-label="我的收藏" title="我的收藏">
              <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinejoin="round" aria-hidden="true"><path d="M6 3h12a1 1 0 0 1 1 1v17l-7-4.5L5 21V4a1 1 0 0 1 1-1z" /></svg>
              <span className="hide-sm">收藏</span>
            </Link>
            <MemberLinks />
          </div>
        </div>
      </header>
      {ticker && ticker.length > 0 && (
        <div className="ticker" aria-label="動態看板">
          <div className="ticker-track">
            {[...ticker, ...ticker].map((k, i) => (
              <Link key={i} href={articleHref(k.board, k.ptt_id)} tabIndex={i < ticker.length ? 0 : -1} aria-hidden={i >= ticker.length}>
                <span className="star">★</span> [{k.board_title ?? k.board}] {titleOf(k.title)} <span className="net">爆{k.net}</span>
              </Link>
            ))}
          </div>
        </div>
      )}
      <div id="content">{children}</div>
      <LightboxHost />
      <footer className="footer">
        <div className="wrap">
          <span>PinTT · pintt.cc · 文章內容版權屬原作者</span>
          <span className="sp" />
          {/* 瀏覽器能直接安裝就跳出安裝視窗，不能的話看說明；已經從主畫面開啟時不顯示 */}
          <Link href="/about#install" className="install-link" onClick={(e) => { if (promptInstall()) e.preventDefault(); }}>加到主畫面</Link>
          <Link href="/fastest">爆文排行</Link>
          {/* 訂閱來源是 XML，不是頁面：用一般連結 */}
          <a href={rss?.href ?? "/rss.xml"}>RSS</a>
          <Link href="/about">關於</Link>
          <Link href="/about#terms">服務條款</Link>
          <Link href="/request" rel="nofollow">申請刪除</Link>
          <Link href="/about#privacy">隱私權政策</Link>
          {site?.source_url && /^https:\/\//.test(site.source_url) && <a href={site.source_url} rel="noopener noreferrer">原始碼</a>}
          <SupportMail />
        </div>
      </footer>
    </div>
  );
}

/**
 * 客服信箱連結。email_off：請 Cloudflare 不要改寫這個信箱；它的「電子郵件位址混淆」會在頁面多載一支解碼程式
 * （首頁的關鍵載入路徑因此多等約 1 秒）
 */
export function SupportMail() {
  return <span dangerouslySetInnerHTML={{ __html: '<!--email_off--><a href="mailto:support@pintt.cc">support@pintt.cc</a><!--/email_off-->' }} />;
}
