import { useEffect, useState } from "react";
import Simple from "@/components/Simple";
import { m, type MemberMe } from "@/lib/member";
import { articleHref, fmtTime, num, titleOf } from "@/lib/format";

type Bm = { id: number; saved_at: string; available: boolean; board: string | null; board_title: string | null; ptt_id: string | null; title: string | null; posted_ts: string | null; net: number | null };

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

export default function Bookmarks() {
  const [err, setErr] = useState("");
  const [bms, setBms] = useState<Bm[] | null>(null);
  const loadBms = () => m<{ items: Bm[] }>("GET", "/bookmarks").then((r) => setBms(r.items)).catch(() => setBms([]));
  useEffect(() => {
    m<MemberMe>("GET", "/me").then(() => loadBms()).catch(() => { window.location.href = "/login"; });
  }, []);
  const run = async (f: () => Promise<void>) => {
    setErr("");
    try { await f(); } catch (e: any) { setErr(e.message); }
  };
  return (
    <Simple title="收藏的文章">
      <p><a href="/account" className="muted">‹ 我的帳戶</a></p>
      {err && <p className="error">{err}</p>}
      <h1>收藏的文章{bms && bms.length > 0 && <span className="muted" style={{ fontWeight: 400, fontSize: 14 }}> · {num(bms.length)} 篇</span>}</h1>
      {bms === null ? <p className="muted">載入中…</p> : bms.length === 0 ? (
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

    </Simple>
  );
}
