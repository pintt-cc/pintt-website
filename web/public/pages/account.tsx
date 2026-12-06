import { useEffect, useState } from "react";
import Simple from "@/components/Simple";
import { m, type MemberMe, PERM_LABELS } from "@/lib/member";
import { articleHref, fmtTime, num } from "@/lib/format";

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

export default function Account() {
  const [me, setMe] = useState<MemberMe | null | undefined>(undefined);
  const [pw, setPw] = useState({ current: "", next: "", again: "" });
  const [code, setCode] = useState("");
  const [codes, setCodes] = useState<string[] | null>(null);
  const [msg, setMsg] = useState("");
  const [err, setErr] = useState("");
  const [bms, setBms] = useState<Bm[] | null>(null);
  const loadBms = () => m<{ items: Bm[] }>("GET", "/bookmarks").then((r) => setBms(r.items)).catch(() => setBms([]));
  useEffect(() => {
    m<MemberMe>("GET", "/me").then((x) => { setMe(x); loadBms(); }).catch(() => { window.location.href = "/login"; });
  }, []);
  const run = async (f: () => Promise<void>) => {
    setErr(""); setMsg("");
    try { await f(); } catch (e: any) { setErr(e.message); }
  };
  if (!me) return <Simple title="我的帳戶"><p>載入中…</p></Simple>;
  return (
    <Simple title="我的帳戶">
      <h1>{me.username}</h1>
      <p className="muted">加入於 {fmtTime(me.created_at)}</p>
      {msg && <p className="ok-text">{msg}</p>}
      {err && <p className="error">{err}</p>}

      <h2>收藏的文章{bms && bms.length > 0 && <span className="muted" style={{ fontWeight: 400, fontSize: 14 }}> · {num(bms.length)} 篇</span>}</h2>
      {bms === null ? <p className="muted">載入中…</p> : bms.length === 0 ? (
        <p className="muted">還沒有收藏。在文章卡片或文章頁按「收藏」就會出現在這裡。</p>
      ) : (
        <>
          <ul className="bm-list">
            {bms.map((b) => (
              <li key={b.id}>
                {b.available ? (
                  <a href={articleHref(b.board!, b.ptt_id!)}>
                    <span className="t">{b.title}</span>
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

      <h2>可以瀏覽的內容</h2>
      <ul className="perm-list">
        {PERM_LABELS.map(([k, label]) => <li key={k} className={me.perms[k] ? "on" : "off"}>{me.perms[k] ? "✓" : "✕"} {label}</li>)}
      </ul>
      <p className="muted small">應原作者或當事人要求移除的文章、遮蔽的推文，任何人都看不到。</p>

      <h2>修改密碼</h2>
      <form onSubmit={(e) => { e.preventDefault(); if (pw.next !== pw.again) { setErr("兩次輸入的新密碼不同"); return; } run(async () => { await m("POST", "/password", { current: pw.current, new: pw.next }); setPw({ current: "", next: "", again: "" }); setMsg("密碼已更新，其他裝置已登出。"); }); }}>
        <label>目前密碼<input type="password" value={pw.current} onChange={(e) => setPw({ ...pw, current: e.target.value })} autoComplete="current-password" required /></label>
        <label>新密碼（至少 12 字）<input type="password" value={pw.next} onChange={(e) => setPw({ ...pw, next: e.target.value })} autoComplete="new-password" required /></label>
        <label>再輸入一次<input type="password" value={pw.again} onChange={(e) => setPw({ ...pw, again: e.target.value })} autoComplete="new-password" required /></label>
        <button className="btn">更新密碼</button>
      </form>

      <h2>復原碼</h2>
      <p>還有 <strong>{me.recovery_codes_left}</strong> 組可用。</p>
      <form className="row-form" onSubmit={(e) => { e.preventDefault(); run(async () => { const r = await m<{ recovery_codes: string[] }>("POST", "/recovery-codes", { code }); setCodes(r.recovery_codes); setCode(""); }); }}>
        <input placeholder="目前的 6 位驗證碼" value={code} onChange={(e) => setCode(e.target.value)} inputMode="numeric" required />
        <button className="btn">重新產生</button>
      </form>
      {codes && <ul className="codes">{codes.map((c) => <li key={c}><code>{c}</code></li>)}</ul>}

      <h2>登出</h2>
      <button className="btn" onClick={() => run(async () => { await m("POST", "/logout"); window.location.href = "/"; })}>登出</button>
    </Simple>
  );
}
