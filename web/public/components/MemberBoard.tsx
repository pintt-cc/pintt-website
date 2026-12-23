// 看板的「全部文章」：登入的會員依自己的權限看；沒登入顯示解鎖提示。
import Link from "next/link";
import { useEffect, useState } from "react";
import { knownMe, loadMe, useMemberList, type MemberMe } from "@/lib/member";
import ArticleRow, { useRowAnchor, type Row } from "./ArticleRow";
import Pager from "./Pager";

type BoardData = { board: string; board_title: string; items: Row[]; has_more: boolean; page: number; pages?: number; full_board: boolean };

/** 沒登入時：請註冊並登入以解鎖更多文章（已登入就不顯示） */
export function UnlockCard({ compact = false }: { compact?: boolean }) {
  const [me, setMe] = useState<MemberMe | null | undefined>(knownMe);
  useEffect(() => { loadMe().then(setMe); }, []);
  if (me !== null) return null;
  return (
    <div className={"unlock" + (compact ? " compact" : "")}>
      <span className="unlock-icon" aria-hidden="true">🔒</span>
      <div className="unlock-text">
        <strong>{compact ? <><span className="hide-sm">請註冊並</span>登入以解鎖更多文章</> : "請註冊並登入以解鎖更多文章"}</strong>
        {!compact && <span className="muted">登入後依帳號權限，可以看到更多看板文章與已過期的文章。</span>}
      </div>
      <div className="unlock-actions">
        <Link href="/join" className="btn primary">註冊</Link>
        <Link href="/login" className="btn">登入</Link>
      </div>
    </div>
  );
}

/** sort：new／hot；range：today／week／month／all；page 在網址上（回上一頁時回到同一頁） */
export default function MemberBoard({ board, sort, range, page, pageHref, fallback }: {
  board: string; sort: string; range: string; page: number; pageHref: (p: number) => string;
  /** 沒登入（或還不知道有沒有登入，例如伺服器端渲染）時顯示的內容：公開文章列表 */
  fallback?: React.ReactNode;
}) {
  const key = `/b/${encodeURIComponent(board)}?${new URLSearchParams({ page: String(page), sort, range })}`;
  const [me, setMe] = useState<MemberMe | null | undefined>(knownMe);
  const { data, error } = useMemberList<BoardData>(me, key);
  useRowAnchor(data?.items);
  const err = error?.status === 404 ? "找不到這個看板。" : error?.message;
  useEffect(() => { loadMe().then(setMe); }, []);

  // 沒登入、或還在確認登入狀態：先顯示公開文章（伺服器端已取好，搜尋引擎也看得到）
  if (me === undefined || me === null) return <>{fallback ?? <div className="empty">載入中…</div>}</>;
  if (err) return <div className="empty">{err}</div>;
  if (!data) return <>{fallback ?? <div className="empty">載入中…</div>}</>;
  return (
    <section className="mlist" aria-label="全部文章">
      {!data.full_board && <p className="muted small" style={{ margin: "0 4px" }}>你的帳號目前只能看這個看板的爆文。</p>}
      {data.items.length === 0 ? <div className="empty">這段時間沒有你可以看的文章。</div> : data.items.map((r) => <ArticleRow key={r.id} r={r} board={board} boardTitle={data.board_title} />)}
      <Pager page={data.page} pages={data.pages} hasMore={data.has_more} href={pageHref} />
    </section>
  );
}
