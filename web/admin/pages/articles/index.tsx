import Link from "next/link";
import { useRouter } from "next/router";
import { useEffect, useState } from "react";
import { fmtTime, get, LIST_KEY, STATE_LABEL } from "@/lib/api";

const PAGE = 50;
type Filters = { q: string; board: string; state: string; hot: string; page: number };
const EMPTY: Filters = { q: "", board: "", state: "", hot: "", page: 1 };

function toQuery(f: Filters) {
  const p = new URLSearchParams();
  if (f.q.trim()) p.set("q", f.q.trim());
  if (f.board) p.set("board", f.board);
  if (f.state) p.set("state", f.state);
  if (f.hot) p.set("hot", f.hot);
  if (f.page > 1) p.set("page", String(f.page));
  return p;
}

function fromQuery(p: URLSearchParams): Filters {
  return {
    q: p.get("q") ?? "",
    board: p.get("board") ?? "",
    state: p.get("state") ?? "",
    hot: p.get("hot") ?? "",
    page: Math.max(1, Number(p.get("page")) || 1),
  };
}

export default function Articles() {
  const router = useRouter();
  const [form, setForm] = useState<Filters>(EMPTY);
  const [cur, setCur] = useState<Filters | null>(null);
  const [items, setItems] = useState<any[]>([]);
  const [jump, setJump] = useState("");
  const [err, setErr] = useState("");

  // 進頁面：網址有條件就用網址的；沒有就回到這個分頁上一次看的那一頁
  useEffect(() => {
    if (!router.isReady) return;
    let p = new URLSearchParams(window.location.search);
    if ([...p.keys()].length === 0) {
      try {
        const saved = sessionStorage.getItem(LIST_KEY);
        if (saved) p = new URLSearchParams(saved.split("?")[1] ?? "");
      } catch { /* 無法使用 sessionStorage 就從第一頁開始 */ }
    }
    const f = fromQuery(p);
    setForm(f);
    setCur(f);
  }, [router.isReady]);

  useEffect(() => {
    if (!cur) return;
    const qs = toQuery(cur).toString();
    const href = "/articles/" + (qs ? "?" + qs : "");
    router.replace(href, undefined, { shallow: true, scroll: false });
    try { sessionStorage.setItem(LIST_KEY, href); } catch { /* 略過 */ }
    const p = new URLSearchParams({ limit: String(PAGE), offset: String((cur.page - 1) * PAGE) });
    for (const k of ["q", "board", "state", "hot"] as const) if (cur[k].trim()) p.set(k, cur[k].trim());
    get(`/articles?${p}`).then((r) => { setItems(r.items); setErr(""); }).catch((e) => setErr(e.message));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [cur]);

  const goPage = (n: number) => { if (cur) { setCur({ ...cur, page: Math.max(1, n) }); window.scrollTo(0, 0); } };
  const set = (k: keyof Filters) => (e: React.ChangeEvent<HTMLInputElement | HTMLSelectElement>) => setForm({ ...form, [k]: e.target.value });

  return (
    <div>
      <h2>文章（含已刪除）</h2>
      <form className="filters" onSubmit={(e) => { e.preventDefault(); setCur({ ...form, page: 1 }); }}>
        <input placeholder="標題或作者" value={form.q} onChange={set("q")} />
        <select value={form.board} onChange={set("board")}>
          <option value="">所有看板</option><option>Stock</option><option>Gossiping</option><option>C_Chat</option>
        </select>
        <select value={form.state} onChange={set("state")}>
          <option value="">所有狀態</option>
          {Object.entries(STATE_LABEL).map(([k, v]) => <option key={k} value={k}>{v}</option>)}
        </select>
        <select value={form.hot} onChange={set("hot")}>
          <option value="">爆文不限</option><option value="true">只看爆文</option><option value="false">非爆文</option>
        </select>
        <button>搜尋</button>
        <button type="button" className="secondary" onClick={() => { setForm(EMPTY); setCur(EMPTY); }}>清除</button>
      </form>
      {err && <p className="error">{err}</p>}
      <table>
        <thead><tr><th>看板</th><th>標題</th><th>作者</th><th>發文</th><th>狀態</th><th>推文</th></tr></thead>
        <tbody>
          {items.map((a) => (
            <tr key={a.id}>
              <td>{a.board}</td>
              <td>
                <Link href={`/article/?id=${a.id}`}>{a.title || "（無標題）"}</Link>
                {a.hot_at && <span className="badge hot">爆</span>}
                {a.ptt_deleted_at && <span className="badge">PTT 已刪</span>}
                {a.public_hidden && <span className="badge">不公開</span>}
                {a.watch_stopped_at && <span className="badge">停止觀察</span>}
              </td>
              <td>{a.author}</td>
              <td className="nowrap">{fmtTime(a.posted_ts)}</td>
              <td className="nowrap">{STATE_LABEL[a.state] ?? a.state}</td>
              <td>{a.net_push}</td>
            </tr>
          ))}
        </tbody>
      </table>
      {cur && (
        <div className="pager">
          <button className="secondary" disabled={cur.page === 1} onClick={() => goPage(cur.page - 1)}>上一頁</button>
          <span>第 {cur.page} 頁</span>
          <button className="secondary" disabled={items.length < PAGE} onClick={() => goPage(cur.page + 1)}>下一頁</button>
          <form className="row" onSubmit={(e) => { e.preventDefault(); const n = Number(jump); if (n >= 1) goPage(n); setJump(""); }}>
            <input inputMode="numeric" placeholder="頁數" value={jump} onChange={(e) => setJump(e.target.value.replace(/\D/g, ""))} />
            <button className="secondary">跳頁</button>
          </form>
        </div>
      )}
    </div>
  );
}
