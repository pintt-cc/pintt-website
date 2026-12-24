import { useEffect, useState } from "react";
import Simple from "@/components/Simple";
import { m, MemberError, type MemberMe, PERM_LABELS } from "@/lib/member";
import { fmtTime, num } from "@/lib/format";

export default function Account() {
  const [me, setMe] = useState<MemberMe | null | undefined>(undefined);
  const [pw, setPw] = useState({ current: "", next: "", again: "" });
  const [code, setCode] = useState("");
  const [codes, setCodes] = useState<string[] | null>(null);
  const [msg, setMsg] = useState("");
  const [err, setErr] = useState("");
  const [bms, setBms] = useState<{ id: number }[] | null>(null);
  const loadBms = () => m<{ ids: number[] }>("GET", "/bookmarks/ids").then((r) => setBms(r.ids.map((id) => ({ id })))).catch(() => setBms(null));
  useEffect(() => {
    m<MemberMe>("GET", "/me").then((x) => { setMe(x); loadBms(); }).catch((e) => {
      if (e instanceof MemberError && e.status === 401) window.location.href = "/login";
      else setErr("帳戶資料暫時無法載入，請稍後重新整理。");
    });
  }, []);
  const run = async (f: () => Promise<void>) => {
    setErr(""); setMsg("");
    try { await f(); } catch (e: any) { setErr(e.message); }
  };
  if (!me) return <Simple title="我的帳戶"><p>{err || "載入中…"}</p></Simple>;
  return (
    <Simple title="我的帳戶">
      <h1>{me.username}</h1>
      <p className="muted">加入於 {fmtTime(me.created_at)}</p>
      {msg && <p className="ok-text">{msg}</p>}
      {err && <p className="error">{err}</p>}

      <h2>收藏</h2>
      <p><a href="/bookmarks" className="btn">查看收藏的文章{bms !== null && ` · ${num(bms.length)} 篇`} ›</a>{" "}<a href="/bookmarks?tab=memes" className="btn">查看收藏的梗圖 ›</a>{" "}<a href="/bookmarks?tab=links" className="btn">查看收藏的連結 ›</a></p>

      <h2>可以瀏覽的內容</h2>
      <ul className="perm-list">
        {PERM_LABELS.filter(([k]) => me.perms[k]).map(([k, label]) => <li key={k} className="on">✓ {label}</li>)}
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
