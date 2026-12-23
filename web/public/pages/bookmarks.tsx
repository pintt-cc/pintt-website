import Link from "next/link";
import { useRouter } from "next/router";
import { useEffect, useState } from "react";
import Simple from "@/components/Simple";
import { m, type MemberMe, MemberError } from "@/lib/member";
import { articleHref, fmtTime, memeHref, num, titleOf } from "@/lib/format";

type Bm = { id: number; saved_at: string; available: boolean; board: string | null; board_title: string | null; ptt_id: string | null; title: string | null; posted_ts: string | null; net: number | null };

type MemeBm = { page: number; saved_at: string; available: boolean; title: string | null; text: string | null; description: string | null; thumb: string | null; url: string | null };

/** 收藏列表存成 JSON 檔（在瀏覽器產生，不經過伺服器） */
function exportJson(items: Bm[]) {
  const origin = window.location.origin;
  const data = {
    exported_at: new Date().toISOString(),
    source: "PinTT",
    count: items.length,
    items: items.map((b) => b.available
      ? { title: b.title, board: b.board, ptt_id: b.ptt_id, posted_at: b.posted_ts, net_push: b.net, saved_at: b.saved_at,
          pintt_url: origin + articleHref(b.board!, b.ptt_id!), ptt_url: `https://www.ptt.cc/bbs/${b.board}/${b.ptt_id}.html` }
      : { removed: true, saved_at: b.saved_at }),
  };
  const url = URL.createObjectURL(new Blob([JSON.stringify(data, null, 2)], { type: "application/json" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = `pintt-bookmarks-${new Date().toISOString().slice(0, 10)}.json`;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function Tabs({ tab }: { tab: "articles" | "memes" }) {
  return (
    <nav className="seg bm-tabs" aria-label="收藏的種類">
      <Link href="/bookmarks" className={tab === "articles" ? "on" : ""}>文章</Link>
      <Link href="/bookmarks?tab=memes" className={tab === "memes" ? "on" : ""}>梗圖</Link>
    </nav>
  );
}

function MemeBookmarks() {
  const [items, setItems] = useState<MemeBm[] | null>(null);
  const [err, setErr] = useState("");
  const load = () => m<{ items: MemeBm[] }>("GET", "/meme-bookmarks")
    .then((r) => { setItems(r.items); setErr(""); })
    .catch((e) => { if (e instanceof MemberError && e.status === 401) window.location.href = "/login"; else setErr("收藏的梗圖暫時讀不到。"); });
  useEffect(() => { load(); }, []);
  const remove = async (id: number) => {
    try { await m("DELETE", `/meme-bookmarks/${id}`); setItems((v) => v && v.filter((x) => x.page !== id)); } catch (e: any) { setErr(e.message); }
  };
  return (
    <>
      <h1>收藏的梗圖{items && items.length > 0 && <span className="muted" style={{ fontWeight: 400, fontSize: 14 }}> · {num(items.length)} 張</span>}</h1>
      {err && <p className="error">{err} <button type="button" className="linkish" onClick={load}>再試一次</button></p>}
      {items === null ? (err ? null : <p className="muted">載入中…</p>) : items.length === 0 ? (
        <p className="muted">還沒有收藏。在<Link href="/memes">梗圖牆</Link>點開圖，按「收藏」就會出現在這裡。</p>
      ) : (
        <ul className="bm-memes">
          {items.map((b) => (
            <li key={b.page}>
              {b.available ? (
                <Link href={memeHref(b.page)} prefetch={false}>
                  {/* eslint-disable-next-line @next/next/no-img-element */}
                  <img src={b.thumb ?? b.url ?? ""} alt={b.text || b.description || ""} loading="lazy" referrerPolicy="no-referrer" />
                  <span className="t">{b.title || "PTT 梗圖"}</span>
                </Link>
              ) : <span className="gone muted">（這張已移除）</span>}
              <button type="button" className="linkish" onClick={() => remove(b.page)}>移除</button>
            </li>
          ))}
        </ul>
      )}
    </>
  );
}

export default function Bookmarks() {
  const { query, isReady } = useRouter();
  const tab = query.tab === "memes" ? "memes" as const : "articles" as const;
  return (
    <Simple title={tab === "memes" ? "收藏的梗圖" : "收藏的文章"}>
      <p><a href="/account" className="muted">‹ 我的帳戶</a></p>
      <Tabs tab={tab} />
      {isReady && (tab === "memes" ? <MemeBookmarks /> : <ArticleBookmarks />)}
    </Simple>
  );
}

function ArticleBookmarks() {
  const [err, setErr] = useState("");
  const [bms, setBms] = useState<Bm[] | null>(null);
  // 讀取失敗（不是「沒有收藏」）：顯示錯誤與重試，已經列出來的清單留著
  const [loadErr, setLoadErr] = useState(false);
  const loadBms = () =>
    m<{ items: Bm[] }>("GET", "/bookmarks")
      .then((r) => { setBms(r.items); setLoadErr(false); })
      .catch((e) => {
        if (e instanceof MemberError && e.status === 401) window.location.href = "/login";
        else setLoadErr(true);
      });
  useEffect(() => { loadBms(); }, []);
  const run = async (f: () => Promise<void>) => {
    setErr("");
    try { await f(); } catch (e: any) { setErr(e.message); }
  };
  return (
    <>
      {err && <p className="error">{err}</p>}
      <h1>收藏的文章{bms && bms.length > 0 && <span className="muted" style={{ fontWeight: 400, fontSize: 14 }}> · {num(bms.length)} 篇</span>}</h1>
      {loadErr && <p className="error">收藏清單暫時讀不到。<button type="button" className="linkish" onClick={() => loadBms()}>再試一次</button></p>}
      {bms === null ? (loadErr ? null : <p className="muted">載入中…</p>) : bms.length === 0 ? (
        <p className="muted">還沒有收藏。在文章卡片或文章頁按「收藏」就會出現在這裡。</p>
      ) : (
        <>
          <ul className="bm-list">
            {bms.map((b) => (
              <li key={b.id}>
                {b.available ? (
                  <a href={articleHref(b.board!, b.ptt_id!)}>
                    <span className="t">{titleOf(b.title)}</span>
                    <span className="s">{b.board_title} · 爆 {b.net} · 收藏於 {fmtTime(b.saved_at)}</span>
                  </a>
                ) : (
                  <span><span className="t muted">（這篇已應要求移除）</span><span className="s">收藏於 {fmtTime(b.saved_at)}</span></span>
                )}
                <button type="button" className="linkish" onClick={() => run(async () => { await m("DELETE", `/bookmarks/${b.id}`); await loadBms(); })}>移除</button>
              </li>
            ))}
          </ul>
          <button type="button" className="btn" onClick={() => exportJson(bms)}>匯出成 JSON 檔</button>
        </>
      )}
    </>
  );
}
