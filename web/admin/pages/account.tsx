import { useCallback, useEffect, useState } from "react";
import PasswordForm from "@/components/PasswordForm";
import { fmtTime, get, patch, post } from "@/lib/api";

const ROLE = { super: "超級管理員", reviewer: "審核員", observer: "觀察者" } as Record<string, string>;

export default function Account() {
  const [a, setA] = useState<any>(null);
  const [name, setName] = useState("");
  const [msg, setMsg] = useState("");
  const [err, setErr] = useState("");
  const [codes, setCodes] = useState<string[] | null>(null);

  const load = useCallback(() => {
    get("/account").then((r) => { setA(r); setName(r.display_name ?? ""); }).catch((e) => setErr(e.message));
  }, []);
  useEffect(load, [load]);

  const run = async (f: () => Promise<void>) => {
    setErr(""); setMsg("");
    try { await f(); } catch (e: any) { setErr(e.message); }
  };

  if (!a) return err ? <p className="error">{err}</p> : <p className="loading">載入中…</p>;

  return (
    <div>
      <h2>我的帳戶</h2>
      {msg && <p className="ok">{msg}</p>}
      {err && <p className="error">{err}</p>}

      <h3>基本資料</h3>
      <dl className="meta">
        <dt>帳號</dt><dd>{a.username}</dd>
        <dt>角色</dt><dd>{ROLE[a.role] ?? a.role}</dd>
        <dt>建立</dt><dd>{fmtTime(a.created_at)}</dd>
        <dt>上次登入</dt><dd>{fmtTime(a.last_login_at)}</dd>
      </dl>
      <form className="row narrow" onSubmit={(e) => { e.preventDefault(); run(async () => { await patch("/account", { display_name: name }); setMsg("顯示名稱已更新，重新整理後生效。"); load(); }); }}>
        <input placeholder="顯示名稱（可留空）" value={name} maxLength={32} onChange={(e) => setName(e.target.value)} />
        <button>儲存</button>
      </form>
      <p className="muted small">帳號名稱是登入用的，不能自己改；角色由超級管理員設定。</p>

      <h3>修改密碼</h3>
      <PasswordForm onDone={load} />

      <h3>復原碼</h3>
      <p>還有 <strong>{a.recovery_codes_left}</strong> 組可用（手機遺失時用來登入，每組只能用一次）。</p>
      <button className="secondary" onClick={() => {
        if (!window.confirm("重新產生 10 組復原碼？舊的會全部作廢。")) return;
        run(async () => { const r = await post("/account/recovery-codes"); setCodes(r.recovery_codes); load(); });
      }}>重新產生復原碼</button>
      {codes && (
        <div className="notice">
          <p><strong>請現在抄下或存到密碼管理器，離開這頁就看不到了：</strong></p>
          <ul className="codes">{codes.map((c) => <li key={c}><code>{c}</code></li>)}</ul>
        </div>
      )}

      <h3>登入中的裝置（{a.sessions.length}）</h3>
      <table>
        <thead><tr><th>IP</th><th>瀏覽器</th><th>登入</th><th>最後活動</th></tr></thead>
        <tbody>
          {a.sessions.map((s: any, i: number) => (
            <tr key={i}>
              <td className="nowrap">{s.ip ?? "—"}{s.current && <span className="badge">目前這台</span>}</td>
              <td className="small break">{s.user_agent ?? ""}</td>
              <td className="small nowrap">{fmtTime(s.created_at)}</td>
              <td className="small nowrap">{fmtTime(s.last_seen_at)}</td>
            </tr>
          ))}
        </tbody>
      </table>
      <div className="row">
        <button className="secondary" disabled={a.sessions.length < 2} onClick={() => run(async () => { const r = await post("/account/logout-others"); setMsg(`已登出 ${r.count} 個其他裝置。`); load(); })}>登出其他所有裝置</button>
      </div>
    </div>
  );
}
