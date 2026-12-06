import { useEffect, useState } from "react";
import { fmtTime, get, patch, post } from "@/lib/api";
import { useMe } from "@/lib/me";

const ROLE: Record<string, string> = { super: "超級管理員", reviewer: "審核員", observer: "觀察者" };

export default function Admins() {
  const me = useMe();
  const [items, setItems] = useState<any[]>([]);
  const [username, setUsername] = useState("");
  const [role, setRole] = useState("reviewer");
  const [secret, setSecret] = useState<{ who: string; pw: string } | null>(null);
  const [err, setErr] = useState("");
  const load = () => get("/admins").then((r) => setItems(r.items)).catch((e) => setErr(e.message));
  useEffect(() => { load(); }, []);
  const act = async (f: () => Promise<any>) => {
    setErr("");
    try { const r = await f(); load(); return r; } catch (e: any) { setErr(e.message); }
  };

  return (
    <div>
      <h2>管理員</h2>
      {secret && (
        <div className="notice">
          <strong>{secret.who}</strong> 的初始密碼（只顯示這一次，請用安全管道交給本人）：<code>{secret.pw}</code>
          <button className="link" onClick={() => setSecret(null)}>我已記下</button>
        </div>
      )}
      {err && <p className="error">{err}</p>}
      <table>
        <thead><tr><th>帳號</th><th>角色</th><th>狀態</th><th>TOTP</th><th>剩餘復原碼</th><th>最後登入</th><th></th></tr></thead>
        <tbody>
          {items.map((u) => (
            <tr key={u.id}>
              <td>{u.username}</td>
              <td>
                {u.id === me?.id ? ROLE[u.role] : (
                  <select value={u.role} onChange={(e) => act(() => patch(`/admins/${u.id}`, { role: e.target.value }))}>
                    {Object.entries(ROLE).map(([k, v]) => <option key={k} value={k}>{v}</option>)}
                  </select>
                )}
              </td>
              <td>{u.disabled ? "停用" : u.locked_until && new Date(u.locked_until) > new Date() ? "暫時鎖定" : "啟用"}{u.must_change_password && "・待改密碼"}</td>
              <td>{u.has_totp ? "已設定" : "未設定"}</td>
              <td>{u.recovery_codes_left}</td>
              <td className="nowrap">{fmtTime(u.last_login_at)}</td>
              <td>
                {u.id !== me?.id && (
                  <>
                    <button className="link" onClick={() => act(() => patch(`/admins/${u.id}`, { disabled: !u.disabled }))}>{u.disabled ? "啟用" : "停用"}</button>
                    <button className="link" onClick={async () => {
                      if (!window.confirm(`重設 ${u.username}？會產生新的初始密碼、清除 TOTP，並登出所有裝置。`)) return;
                      const r = await act(() => post(`/admins/${u.id}/reset`));
                      if (r) setSecret({ who: u.username, pw: r.temporary_password });
                    }}>重設</button>
                  </>
                )}
              </td>
            </tr>
          ))}
        </tbody>
      </table>

      <h3>新增管理員</h3>
      <form className="filters" onSubmit={async (e) => {
        e.preventDefault();
        const r = await act(() => post("/admins", { username, role }));
        if (r) { setSecret({ who: r.username, pw: r.temporary_password }); setUsername(""); }
      }}>
        <input placeholder="帳號（小寫英數字、底線）" value={username} onChange={(e) => setUsername(e.target.value.toLowerCase())} />
        <select value={role} onChange={(e) => setRole(e.target.value)}>
          {Object.entries(ROLE).map(([k, v]) => <option key={k} value={k}>{v}</option>)}
        </select>
        <button disabled={username.length < 3}>新增</button>
      </form>
    </div>
  );
}
