import Link from "next/link";
import { useCallback, useEffect, useState } from "react";
import Simple from "@/components/Simple";
import Turnstile from "@/components/Turnstile";
import { m } from "@/lib/member";

export default function Join() {
  const [cfg, setCfg] = useState<{ signup_enabled: boolean; email_ready: boolean; turnstile_site_key: string } | null>(null);
  const [agree, setAgree] = useState(false);
  const [f, setF] = useState({ username: "", email: "", password: "", again: "" });
  const [token, setToken] = useState("");
  const [resetCount, setResetCount] = useState(0);
  const [err, setErr] = useState("");
  const [done, setDone] = useState(false);
  const [busy, setBusy] = useState(false);
  useEffect(() => { m("GET", "/config").then(setCfg).catch((e) => setErr(e.message)); }, []);
  const onToken = useCallback((t: string) => setToken(t), []);
  const set = (k: keyof typeof f) => (e: React.ChangeEvent<HTMLInputElement>) => setF({ ...f, [k]: e.target.value });

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    setErr("");
    if (f.password !== f.again) return setErr("兩次輸入的密碼不同");
    if (!agree) return setErr("請先閱讀並勾選同意服務條款與隱私權政策");
    setBusy(true);
    try {
      await m("POST", "/signup", { username: f.username, email: f.email, password: f.password, turnstile: token || null, agree });
      setDone(true);
    } catch (e: any) {
      setErr(e.message);
    } finally {
      setToken("");
      setResetCount((n) => n + 1);
      setBusy(false);
    }
  };

  if (done) {
    return (
      <Simple title="註冊">
        <h1>請到信箱收驗證信</h1>
        <p>我們寄了一封信到你填的 Email，點信裡的連結就完成驗證（24 小時內有效）。</p>
        <p className="muted">PinTT 不保存你的 Email 地址，只存一段無法還原的雜湊值，用來避免重複註冊。</p>
        <Link href="/login" className="btn primary">驗證完成後登入</Link>
      </Simple>
    );
  }
  return (
    <Simple title="註冊">
      <h1>註冊</h1>
      <p className="muted">註冊需要驗證一次 Email，登入一律使用兩步驟驗證（TOTP）。</p>
      {cfg && !cfg.signup_enabled ? <p className="error">目前暫停註冊{cfg.email_ready ? "" : "（驗證信服務尚未開放）"}，請之後再來。</p> : (
        <form onSubmit={submit}>
          <label>帳號（5～20 個字，小寫英文、數字或底線）<input value={f.username} onChange={set("username")} autoComplete="username" required minLength={5} maxLength={20} pattern="[A-Za-z0-9_]{5,20}" title="5～20 個字，只能用小寫英文、數字或底線" /></label>
          <label>Email（只用來寄驗證信，不會保存）<input type="email" value={f.email} onChange={set("email")} autoComplete="email" required /></label>
          <label>密碼（至少 12 字，建議用一句話）<input type="password" value={f.password} onChange={set("password")} autoComplete="new-password" required /></label>
          <label>再輸入一次密碼<input type="password" value={f.again} onChange={set("again")} autoComplete="new-password" required /></label>
          {cfg && <Turnstile siteKey={cfg.turnstile_site_key} onToken={onToken} resetCount={resetCount} />}
          <label className="agree">
            <input type="checkbox" checked={agree} onChange={(e) => setAgree(e.target.checked)} required />
            <span>我已閱讀並同意 <Link href="/about#terms" target="_blank">服務條款</Link> 與 <Link href="/about#privacy" target="_blank">隱私權政策</Link></span>
          </label>
          {err && <p className="error">{err}</p>}
          <button className="btn primary" disabled={busy || !agree || (!!cfg?.turnstile_site_key && !token)}>{busy ? "送出中…" : "註冊"}</button>
          <p className="muted small">已經有帳號？<Link href="/login" className="linkish">登入</Link></p>
        </form>
      )}
    </Simple>
  );
}
