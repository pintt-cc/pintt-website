import Head from "next/head";
import Link from "next/link";
import { useEffect, useRef, useState, type ReactNode } from "react";
import LightboxHost from "./Lightbox";
import Logo from "./Logo";
import MemberLinks from "./MemberLinks";
import type { Board, Brief, Site } from "@/lib/types";
import { articleHref, titleOf } from "@/lib/format";

export const FALLBACK_BOARDS: Board[] = [
  { name: "Gossiping", title: "八卦" },
  { name: "Stock", title: "股票" },
  { name: "C_Chat", title: "希洽" },
];

export default function Layout({
  title, bbs: initialBbs, site, boards, activeBoard, ticker, children, noindex, meta,
}: {
  title: string; bbs: boolean; site?: Site; boards?: Board[]; activeBoard?: string | null; ticker?: Brief[];
  children: ReactNode; noindex?: boolean;
  /** 分享預覽（Discord、LINE、Facebook、X 等讀 Open Graph 標籤）：說明、圖片（絕對網址）、這頁的路徑 */
  meta?: { description?: string; image?: string; path?: string; type?: "website" | "article" };
}) {
  const [bbs, setBbs] = useState(initialBbs);
  const toggle = () => {
    const next = !bbs;
    setBbs(next);
    document.cookie = `bbs=${next ? 1 : 0}; path=/; max-age=31536000; samesite=lax`;
  };
  // 置頂公告列可以關閉，記在 cookie（一年）；完整說明仍在「關於」頁
  const closeNotice = () => {
    document.cookie = "nb=0; path=/; max-age=31536000; samesite=lax";
    document.documentElement.classList.add("nb-off");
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
  const srcOk = /^https:\/\//.test(src);
  const base = site?.base_url && /^https:\/\/[a-z0-9.-]+(:\d+)?$/i.test(site.base_url.replace(/\/$/, "")) ? site.base_url.replace(/\/$/, "") : "";
  const desc = (meta?.description ?? "PTT 熱門文章整理：熱度曲線、推噓統計、推文整理、BBS 風格。與 PTT 官方無關。").slice(0, 200);
  const ogImage = meta?.image && /^https:\/\//.test(meta.image) ? meta.image : base ? `${base}/og-logo.png` : "";
  return (
    <div className={"app" + (bbs ? " bbs" : "")}>
      <Head>
        <title>{title}</title>
        <meta name="viewport" content="width=device-width, initial-scale=1" />
        <link rel="icon" href="/favicon.svg" type="image/svg+xml" />
        {(noindex || !site?.indexable) && <meta name="robots" content="noindex, nofollow" />}
        {/* 分享預覽：網址一律用設定的正式網址（不信任請求的 Host） */}
        <meta property="og:site_name" content="PinTT" />
        <meta property="og:title" content={title.replace(/ · PinTT$/, "")} />
        <meta property="og:type" content={meta?.type ?? "website"} />
        <meta property="og:locale" content="zh_TW" />
        <meta name="description" content={desc} />
        <meta property="og:description" content={desc} />
        {base && <meta property="og:url" content={base + (meta?.path ?? "/")} />}
        {ogImage && <meta property="og:image" content={ogImage} />}
        <meta name="twitter:card" content={meta?.image ? "summary_large_image" : "summary"} />
        <meta name="theme-color" content="#d70000" />
      </Head>
      <a href="#content" className="sr-only">跳到主要內容</a>
      <div className="notice-bar" role="note">
        <div className="wrap">
          <span>PinTT 是非營利、無廣告的學習、測試用專案{srcOk && <>，程式碼公開在 <a href={src} rel="noopener noreferrer">GitHub</a></>}</span>
          <span className="nb-hide">本站公開頁面只收錄 30 天內的 PTT 熱門文章</span>
          <span>ID 經過匿名處理，文章與推文著作權屬原作者，可<Link href="/request" rel="nofollow">申請刪除或遮蔽</Link></span>
        </div>
        <button type="button" className="nb-close" aria-label="關閉這則說明" title="關閉（之後不再顯示，完整說明在「關於」頁）" onClick={closeNotice}>×</button>
      </div>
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
      <header className="header">
        <div className="wrap">
          <Link href="/" className="logo-chip" aria-label="PinTT 首頁"><Logo cell={4} /></Link>
          <nav className="nav" aria-label="看板" ref={navRef}>
            <Link href="/" className={!activeBoard ? "on" : ""}>熱門</Link>
            {list.map((b) => (
              <Link key={b.name} href={`/b/${b.name}`} className={activeBoard === b.name ? "on" : ""}>{b.title}</Link>
            ))}
          </nav>
          <div className="header-right">
            <Link href="/boards" className="btn" aria-label="所有看板">
              <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true"><rect x="3" y="3" width="7" height="7" rx="1.5" /><rect x="14" y="3" width="7" height="7" rx="1.5" /><rect x="3" y="14" width="7" height="7" rx="1.5" /><rect x="14" y="14" width="7" height="7" rx="1.5" /></svg>
              <span className="hide-sm">所有看板</span>
            </Link>
            <button type="button" className="btn" onClick={toggle} aria-pressed={bbs}>
              <span className="switch" aria-hidden="true" />BBS 風格
            </button>
            <MemberLinks />
          </div>
        </div>
      </header>
      <div id="content">{children}</div>
      <LightboxHost />
      <footer className="footer">
        <div className="wrap">
          <span>PinTT · pintt.cc · 文章內容版權屬原作者</span>
          <span className="sp" />
          <Link href="/about">關於</Link>
          <Link href="/about#terms">服務條款</Link>
          <Link href="/request" rel="nofollow">申請刪除</Link>
          <Link href="/about#privacy">隱私權政策</Link>
          {site?.source_url && /^https:\/\//.test(site.source_url) && <a href={site.source_url} rel="noopener noreferrer">原始碼</a>}
          <a href="mailto:support@pintt.cc">support@pintt.cc</a>
        </div>
      </footer>
    </div>
  );
}
