import { useCallback, useEffect, useRef, useState } from "react";
import { fmtTime, get, post } from "@/lib/api";
import { shownFor, useLatest } from "@/lib/latest";
import { can, useMe } from "@/lib/me";

// 梗圖：處理檢舉、拿掉或放回去、改標題與文字、拆開併錯的圖。只影響梗圖牆與梗圖頁，文章頁不受影響。
const REASON: Record<string, string> = { sexual: "色情或裸露", privacy: "個人隱私", copyright: "著作權", other: "其他" };
const FLAG: Record<string, string> = { sexual: "裸露或性暗示", private: "可能有個資或私人照片", gore: "血腥", hate: "歧視言論" };
const FILTERS: [string, string][] = [["reported", "待處理檢舉"], ["flagged", "AI 覺得有疑慮"], ["shown", "牆上的圖"], ["hidden", "已拿掉"]];

export default function Memes() {
  const me = useMe();
  const reviewer = can(me, "reviewer");
  const [status, setStatus] = useState("reported");
  const [offset, setOffset] = useState(0);
  const [list, setList] = useState<{ key: string; items: any[] } | null>(null);
  const [open, setOpen] = useState(0);
  const [err, setErr] = useState("");
  const [busy, setBusy] = useState<number | null>(null);
  const begin = useLatest();
  // 送出動作後的重新整理，要整理「現在」的畫面（見 requests.tsx）
  const view = useRef({ status, offset });
  view.current = { status, offset };
  const load = useCallback(() => {
    const { status, offset } = view.current;
    const key = `${status}@${offset}`;
    const fresh = begin();
    get(`/memes?status=${status}&offset=${offset}`)
      .then((r) => { if (fresh()) { setList({ key, items: r.items }); setOpen(r.open); setErr(""); } })
      .catch((e) => { if (fresh()) { setList(null); setErr(e.message); } });
  }, [begin]);
  useEffect(() => { setErr(""); load(); }, [status, offset, load]);
  const items = shownFor(list, `${status}@${offset}`);

  const act = async (m: any, action: "hide" | "show" | "dismiss" | "clear" | "edit" | "detach", more: object = {}) => {
    setBusy(m.id);
    try { await post(`/memes/${m.id}/decide`, { action, ...more }); load(); }
    catch (e: any) { setErr(e.message); }
    finally { setBusy(null); }
  };

  const edit = (m: any) => {
    const title = window.prompt("標題", m.title ?? "");
    if (title === null) return;
    const text = window.prompt("圖上的文字（沒有就留空）", m.text ?? "");
    if (text !== null) act(m, "edit", { title, text });
  };

  return (
    <div>
      <h2>梗圖 {open > 0 && <span className="badge hot">{open} 張被檢舉</span>}</h2>
      <p className="muted">
        公開站「梗圖牆」與梗圖頁的圖，由推文自動整理；不同圖床的同一張圖會併成一組。「拿掉」是整組移除（最多約 1 分鐘生效），不影響文章頁；要處理文章請到「文章」。「AI 覺得有疑慮」的不給搜尋引擎收錄。
        門檻與排除的看板在「網站設定 → 梗圖牆」。
      </p>
      <div className="filters">
        {FILTERS.map(([k, l]) => <button key={k} className={status === k ? "" : "secondary"} onClick={() => { setStatus(k); setOffset(0); }}>{l}</button>)}
      </div>
      {err && <p className="error">{err}</p>}
      {items === null ? (!err && <p className="loading">載入中…</p>) : items.length === 0 ? <p className="muted">沒有圖片。</p> : (
        <div className="meme-grid">
          {items.map((m) => (
            <div key={m.id} className="meme-card">
              {m.shas[0]
                // eslint-disable-next-line @next/next/no-img-element
                ? <img src={`/api/memes/${m.shas[0]}/thumb`} alt="" loading="lazy" />
                : <div className="meme-none muted small">還沒有縮圖</div>}
              <div><strong>{m.title ?? (m.read_error ? "辨識失敗" : "還沒辨識")}</strong></div>
              {m.text && m.text !== m.title && <div className="small muted">{m.text}</div>}
              {m.flag !== "none" && <div className="small error">AI：{FLAG[m.flag] ?? m.flag}</div>}
              {m.shas.length > 1 && (
                <details className="small">
                  <summary>{m.shas.length} 張併成一組</summary>
                  {m.shas.slice(1).map((s: string) => (
                    <div key={s}>
                      {/* eslint-disable-next-line @next/next/no-img-element */}
                      <img src={`/api/memes/${s}/thumb`} alt="" loading="lazy" style={{ height: 90 }} />
                      {reviewer && <button className="secondary" disabled={busy === m.id} onClick={() => { if (window.confirm("把這張拆出去，成為自己的梗圖頁？之後不會再自動併回來。")) act(m, "detach", { sha: s }); }}>不是同一張，拆開</button>}
                    </div>
                  ))}
                </details>
              )}
              <div className="small">
                <a href={`https://pintt.cc/meme/${m.id}`} target="_blank" rel="noopener noreferrer" style={{ marginRight: 6 }}>梗圖頁</a>
                {m.users} 人・{m.articles} 篇
                {m.article_ids.map((id: number, i: number) => <a key={id} href={`/article/?id=${id}`} style={{ marginLeft: 6 }}>文章{i + 1}</a>)}
                {m.url && <a href={m.url} target="_blank" rel="noopener noreferrer" style={{ marginLeft: 6 }}>原圖</a>}
              </div>
              {m.reports > 0 && <div className="small error">檢舉 {m.reports} 次：{m.reasons.map((r: string) => REASON[r] ?? r).join("、")}</div>}
              {m.hidden_at && <div className="small muted">已拿掉：{m.hidden_by ?? "—"} · {fmtTime(m.hidden_at)}</div>}
              {reviewer && (
                <div>
                  {m.hidden_at
                    ? <button className="secondary" disabled={busy === m.id} onClick={() => act(m, "show")}>放回去</button>
                    : <button disabled={busy === m.id} onClick={() => act(m, "hide")}>拿掉</button>}{" "}
                  <button className="secondary" disabled={busy === m.id} onClick={() => edit(m)}>改文字</button>{" "}
                  {m.flag !== "none" && <button className="secondary" disabled={busy === m.id} onClick={() => act(m, "clear")}>沒問題</button>}{" "}
                  {m.reports > 0 && <button className="secondary" disabled={busy === m.id} onClick={() => act(m, "dismiss")}>檢舉不成立</button>}
                </div>
              )}
            </div>
          ))}
        </div>
      )}
      <div className="filters">
        {offset > 0 && <button className="secondary" onClick={() => setOffset(Math.max(0, offset - 60))}>上一頁</button>}
        {items?.length === 60 && <button className="secondary" onClick={() => setOffset(offset + 60)}>下一頁</button>}
      </div>
    </div>
  );
}
