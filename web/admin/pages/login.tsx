import { useEffect, useState } from "react";
import QRCode from "qrcode";
import { get, post } from "@/lib/api";

type Step = "password" | "enroll" | "codes" | "totp";

export default function Login() {
  const [step, setStep] = useState<Step>("password");
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [code, setCode] = useState("");
  const [useRecovery, setUseRecovery] = useState(false);
  const [qr, setQr] = useState("");
  const [secret, setSecret] = useState("");
  const [codes, setCodes] = useState<string[]>([]);
  const [saved, setSaved] = useState(false);
  const [err, setErr] = useState("");
  const [busy, setBusy] = useState(false);

  const run = async (f: () => Promise<void>) => {
    setErr("");
    setBusy(true);
    try {
      await f();
    } catch (e: any) {
      setErr(e.message);
    } finally {
      setBusy(false);
    }
  };

  const submitPassword = (e: React.FormEvent) => {
    e.preventDefault();
    run(async () => {
      const r = await post<{ next: string }>("/auth/login", { username, password });
      setPassword("");
      setStep(r.next === "totp_enroll" ? "enroll" : "totp");
    });
  };

  useEffect(() => {
    if (step !== "enroll") return;
    run(async () => {
      const r = await get<{ otpauth_uri: string; secret: string }>("/auth/totp/enroll");
      setSecret(r.secret);
      // QR Code 在瀏覽器本機產生，金鑰不會送到任何外部服務
      setQr(await QRCode.toDataURL(r.otpauth_uri, { margin: 1, width: 220 }));
    });
  }, [step]);

  const submitEnroll = (e: React.FormEvent) => {
    e.preventDefault();
    run(async () => {
      const r = await post<{ recovery_codes: string[] }>("/auth/totp/enroll", { code });
      setCodes(r.recovery_codes);
      setSecret("");
      setQr("");
      setStep("codes");
    });
  };

  const submitTotp = (e: React.FormEvent) => {
    e.preventDefault();
    run(async () => {
      await post("/auth/totp", useRecovery ? { recovery_code: code } : { code });
      window.location.href = "/";
    });
  };

  return (
    <div className="login">
      <h1>PinTT 後台</h1>
      {step === "password" && (
        <form onSubmit={submitPassword}>
          <label>帳號<input autoFocus autoComplete="username" value={username} onChange={(e) => setUsername(e.target.value)} /></label>
          <label>密碼<input type="password" autoComplete="current-password" value={password} onChange={(e) => setPassword(e.target.value)} /></label>
          <button disabled={busy || !username || !password}>下一步</button>
        </form>
      )}
      {step === "enroll" && (
        <form onSubmit={submitEnroll}>
          <p>第一次登入：請用驗證器 App（Google Authenticator、1Password、Aegis 等）掃描 QR Code。</p>
          {qr && <img className="qr" src={qr} alt="TOTP QR Code" />}
          {secret && <p className="muted small">無法掃描時手動輸入：<code className="break">{secret}</code></p>}
          <label>App 上顯示的 6 位數
            <input inputMode="numeric" autoComplete="one-time-code" maxLength={6} value={code} onChange={(e) => setCode(e.target.value.replace(/\D/g, ""))} />
          </label>
          <button disabled={busy || code.length !== 6}>完成設定</button>
        </form>
      )}
      {step === "codes" && (
        <div>
          <p><strong>復原碼</strong>：手機遺失時，每組可以代替驗證碼登入一次。這些碼只顯示這一次，請存到密碼管理器或印出來。</p>
          <ol className="codes">{codes.map((c) => <li key={c}><code>{c}</code></li>)}</ol>
          <label className="check"><input type="checkbox" checked={saved} onChange={(e) => setSaved(e.target.checked)} />我已經妥善保存</label>
          <button disabled={!saved} onClick={() => (window.location.href = "/password/")}>繼續</button>
        </div>
      )}
      {step === "totp" && (
        <form onSubmit={submitTotp}>
          <label>{useRecovery ? "復原碼" : "驗證器 App 上的 6 位數"}
            <input
              autoFocus
              inputMode={useRecovery ? "text" : "numeric"}
              autoComplete="one-time-code"
              maxLength={useRecovery ? 19 : 6}
              value={code}
              onChange={(e) => setCode(useRecovery ? e.target.value : e.target.value.replace(/\D/g, ""))}
            />
          </label>
          <button disabled={busy || (!useRecovery && code.length !== 6) || (useRecovery && code.length < 16)}>登入</button>
          <button type="button" className="link" onClick={() => { setUseRecovery(!useRecovery); setCode(""); }}>
            {useRecovery ? "改用驗證碼" : "手機不在身邊？用復原碼"}
          </button>
        </form>
      )}
      {err && <p className="error">{err}</p>}
    </div>
  );
}
