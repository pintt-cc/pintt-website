// 看板的「全部文章」：登入的會員依自己的權限看；沒登入顯示解鎖提示。
import Link from "next/link";
import { useEffect, useState } from "react";
import { m, MemberError, type MemberMe } from "@/lib/member";
import { articleHref, fmtTime, num, titleOf } from "@/lib/format";

type Row = {
  id: number; ptt_id: string; title: string | null; author: string; posted_ts: string; hot: boolean;
  net: number; up: number; down: number; arrow: number; category: string; deleted_on_ptt: boolean;
};
type BoardData = { board: string; board_title: string; items: Row[]; has_more: boolean; page: number; full_board: boolean };

const CATEGORY: Record<string, string> = {
  alive_new: "未滿 3 天",
  del_expired: "已被 PTT 過期清除",
  del_self: "作者已刪除",
  del_mod: "板主已刪除",
  del_unknown: "已消失",
};

/** 沒登入時：請註冊並登入以解鎖更多文章（已登入就不顯示） */
export function UnlockCard({ compact = false }: { compact?: boolean }) {
  const [me, setMe] = useState<MemberMe | null | undefined>(undefined);
  useEffect(() => {
    m<MemberMe>("GET", "/me").then(setMe).catch(() => setMe(null));
  }, []);
  if (me !== null) return null;
  return (
    <div className={"unlock" + (compact ? " compact" : "")}>
      <span className="unlock-icon" aria-hidden="true">🔒</span>
      <div className="unlock-text">
        <strong>請註冊並登入以解鎖更多文章</strong>
        {!compact && <span className="muted">登入後依帳號權限，可以看到更多看板文章與已刪除的文章。</span>}
      </div>
      <div className="unlock-actions">
        <Link href="/join" className="btn primary">註冊</Link>
        <Link href="/login" className="btn">登入</Link>
      </div>
    </div>
  );
}

export default function MemberBoard({ board }: { board: string }) {
  const [me, setMe] = useState<MemberMe | null | undefined>(undefined);
  const [page, setPage] = useState(1);
  const [data, setData] = useState<BoardData | null>(null);
  const [err, setErr] = useState("");
  useEffect(() => {
    m<MemberMe>("GET", "/me").then(setMe).catch(() => setMe(null));
  }, []);
  useEffect(() => {
    if (!me) return;
    setErr("");
    m<BoardData>("GET", `/b/${encodeURIComponent(board)}?page=${page}`)
      .then((d) => { setData(d); window.scrollTo({ top: 0 }); })
      .catch((e: MemberError) => setErr(e.status === 404 ? "找不到這個看板。" : e.message));
  }, [me, board, page]);

  if (me === undefined) return <div className="empty">載入中…</div>;
  if (me === null) return <UnlockCard />;
  if (err) return <div className="empty">{err}</div>;
  if (!data) return <div className="empty">載入中…</div>;
  return (
    <section className="mlist" aria-label="全部文章">
      {!data.full_board && <p className="muted small" style={{ margin: "0 4px" }}>你的帳號目前只能看這個看板的爆文。</p>}
      {data.items.length === 0 ? <div className="empty">目前沒有你可以看的文章。</div> : data.items.map((r) => {
        const total = r.up + r.down + r.arrow || 1;
        return (
          <Link key={r.id} href={articleHref(board, r.ptt_id)} className="mrow">
            <span className={"mnet" + (r.hot ? " hot" : "")}>{r.hot ? "爆" : r.net > 0 ? num(r.net) : r.net < 0 ? "X" : ""}</span>
            <span className="mmain">
              <span className="mtitle">{titleOf(r.title)}</span>
              <span className="mmeta">
                {r.author} · {fmtTime(r.posted_ts)}
                {CATEGORY[r.category] && <span className={"mtag" + (r.category.startsWith("del") ? " del" : "")}>{CATEGORY[r.category]}</span>}
              </span>
              <span className="ratio" aria-hidden="true">
                <span className="u" style={{ width: `${(100 * r.up) / total}%` }} />
                <span className="d" style={{ width: `${(100 * r.down) / total}%` }} />
              </span>
            </span>
            <span className="mcounts"><span className="up">推 {num(r.up)}</span><span className="down">噓 {num(r.down)}</span></span>
          </Link>
        );
      })}
      {(data.page > 1 || data.has_more) && (
        <div className="pager">
          {data.page > 1 && <button type="button" className="btn" onClick={() => setPage(data.page - 1)}>‹ 上一頁</button>}
          {data.has_more && <button type="button" className="btn" onClick={() => setPage(data.page + 1)}>下一頁 ›</button>}
        </div>
      )}
    </section>
  );
}
