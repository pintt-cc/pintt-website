import Link from "next/link";
import QRCode from "qrcode";
import { useCallback, useState } from "react";
import Simple from "@/components/Simple";
import Turnstile from "@/components/Turnstile";
import { m, MemberError } from "@/lib/member";

type Step = "password" | "totp" | "enroll" | "codes" | "resend";

export default function Login() {
  const [step, setStep] = useState<Step>("password");
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [code, setCode] = useState("");
  const [useRecovery, setUseRecovery] = useState(false);
  const [enroll, setEnroll] = useState<{ secret: string; qr: string } | null>(null);
  const [codes, setCodes] = useState<string[]>([]);
  const [email, setEmail] = useState("");
  const [token, setToken] = useState("");
  const [resetCount, setResetCount] = useState(0);
  const [siteKey, setSiteKey] = useState("");
  const [err, setErr] = useState("");
  const [msg, setMsg] = useState("");
  const [busy, setBusy] = useState(false);
  const onToken = useCallback((t: string) => setToken(t), []);

  const backToPassword = () => {
    setStep("password");
    setPassword("");
    setCode("");
    setUseRecovery(false);
    setEnroll(null);
    setErr("");
  };

  const run = async (f: () => Promise<void>) => {
    setErr(""); setMsg(""); setBusy(true);
    try {
      await f();
    } catch (e) {
      if (e instanceof MemberError && e.data?.error === "login_step_expired") backToPassword();
      setErr(e instanceof Error ? e.message : "登入暫時失敗，請稍後再試。");
    } finally {
      setBusy(false);
    }
  };

  const login = (e: React.FormEvent) => {
    e.preventDefault();
    run(async () => {
      const r = await m<{ next: string }>("POST", "/login", { username, password });
      if (r.next === "totp_enroll") {
        const g = await m<{ otpauth_uri: string; secret: string }>("GET", "/totp/enroll");
        setEnroll({ secret: g.secret, qr: await QRCode.toDataURL(g.otpauth_uri, { margin: 1, width: 220 }) });
        setStep("enroll");
      } else {
        setStep("totp");
      }
    });
  };
  const verify = (e: React.FormEvent) => {
    e.preventDefault();
    run(async () => {
      await m("POST", "/totp", useRecovery ? { recovery_code: code } : { code });
      window.location.href = "/";
    });
  };
  const finishEnroll = (e: React.FormEvent) => {
    e.preventDefault();
    run(async () => {
      const r = await m<{ recovery_codes: string[] }>("POST", "/totp/enroll", { code });
      setCodes(r.recovery_codes);
      setStep("codes");
    });
  };
  const openResend = () => {
    setToken("");
    setStep("resend");
    m<{ turnstile_site_key: string }>("GET", "/config").then((c) => setSiteKey(c.turnstile_site_key)).catch(() => {});
  };
  const resend = (e: React.FormEvent) => {
    e.preventDefault();
    run(async () => {
      try {
        await m("POST", "/verify/resend", { username, email, turnstile: token || null });
      } finally {
        setToken("");
        setResetCount((n) => n + 1);
      }
      setMsg("如果帳號與 Email 相符、且還沒驗證，我們已重新寄出驗證信。");
    });
  };

  return (
    <Simple title="登入">
      {step === "password" && (
        <form onSubmit={login}>
          <h1>登入</h1>
          <label>帳號<input value={username} onChange={(e) => setUsername(e.target.value)} autoComplete="username" required /></label>
          <label>密碼<input type="password" value={password} onChange={(e) => setPassword(e.target.value)} autoComplete="current-password" required /></label>
          {err && <p className="error">{err}</p>}
          <button className="btn primary" disabled={busy}>下一步</button>
          <p className="muted small">還沒有帳號？<Link href="/join" className="linkish">註冊</Link> · <button type="button" className="linkish" onClick={openResend}>沒收到驗證信</button></p>
        </form>
      )}
      {step === "totp" && (
        <form onSubmit={verify}>
          <h1>兩步驟驗證</h1>
          <label>{useRecovery ? "復原碼" : "驗證器 App 上的 6 位數字"}
            <input value={code} onChange={(e) => setCode(e.target.value)} autoComplete="one-time-code" inputMode={useRecovery ? "text" : "numeric"} autoFocus required />
          </label>
          {err && <p className="error">{err}</p>}
          <button className="btn primary" disabled={busy}>登入</button>
          <p className="muted small"><button type="button" className="linkish" onClick={() => { setUseRecovery(!useRecovery); setCode(""); }}>{useRecovery ? "改用驗證碼" : "手機不在身邊？改用復原碼"}</button></p>
          <button type="button" className="linkish" disabled={busy} onClick={backToPassword}>回登入</button>
        </form>
      )}
      {step === "enroll" && enroll && (
        <form onSubmit={finishEnroll}>
          <h1>設定兩步驟驗證</h1>
          <p>用驗證器 App（Google Authenticator、1Password、Authy 等）掃描 QR Code：</p>
          <img src={enroll.qr} alt="TOTP 設定 QR Code" width={220} height={220} className="qr" />
          <p className="muted small">無法掃描時手動輸入：<code>{enroll.secret}</code></p>
          <label>輸入 App 顯示的 6 位數字<input value={code} onChange={(e) => setCode(e.target.value)} inputMode="numeric" autoComplete="one-time-code" required /></label>
          {err && <p className="error">{err}</p>}
          <button className="btn primary" disabled={busy}>完成設定</button>
          <button type="button" className="linkish" disabled={busy} onClick={backToPassword}>回登入</button>
        </form>
      )}
      {step === "codes" && (
        <div>
          <h1>請保存復原碼</h1>
          <p>手機遺失時，可以用這些復原碼登入（每組只能用一次）。<strong>離開這頁就看不到了</strong>，請抄下或存進密碼管理器。</p>
          <ul className="codes">{codes.map((c) => <li key={c}><code>{c}</code></li>)}</ul>
          <button className="btn primary" onClick={() => { window.location.href = "/"; }}>我已保存，開始使用</button>
        </div>
      )}
      {step === "resend" && (
        <form onSubmit={resend}>
          <h1>重新寄送驗證信</h1>
          <p className="muted">我們沒有保存你的 Email，所以請輸入註冊時的帳號與 Email。</p>
          <label>帳號<input value={username} onChange={(e) => setUsername(e.target.value)} required /></label>
          <label>Email<input type="email" value={email} onChange={(e) => setEmail(e.target.value)} required /></label>
          <Turnstile siteKey={siteKey} onToken={onToken} resetCount={resetCount} />
          {msg && <p className="ok-text">{msg}</p>}
          {err && <p className="error">{err}</p>}
          <button className="btn primary" disabled={busy || (!!siteKey && !token)}>重新寄送</button>
          <p className="muted small"><button type="button" className="linkish" onClick={() => setStep("password")}>回登入</button></p>
        </form>
      )}
    </Simple>
  );
}
