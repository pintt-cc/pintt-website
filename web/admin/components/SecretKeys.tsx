import { useEffect, useState } from "react";
import { fmtTime, get, put } from "@/lib/api";

// 第三方服務金鑰：加密存放，存了之後讀不回來（R2 金鑰在「儲存與備份」頁）
const SECRETS: [string, string, string][] = [
  ["resend.api_key", "Resend API Key", "寄會員驗證信、線上申請的確認信與通知信"],
  ["turnstile.secret_key", "Turnstile Secret Key", "註冊與線上申請的防機器人驗證（site key 在下方「會員」）"],
  ["mail.password", "客服信箱密碼", "Lark 的應用程式密碼（IMAP／SMTP 用，不是登入密碼）；信箱設定在下方「信箱」"],
];

export default function SecretKeys({ editable }: { editable: boolean }) {
  const [secrets, setSecrets] = useState<Record<string, { updated_at: string }> | null>(null);
  const [err, setErr] = useState("");
  const [msg, setMsg] = useState("");
  const [busy, setBusy] = useState(false);
  const load = () => get("/ops/storage").then((r) => setSecrets(r.secrets)).catch((e) => setErr(e.message));
  useEffect(() => { load(); }, []);

  const set = async (k: string, label: string, exists: boolean) => {
    const t = window.prompt(`貼上 ${label}。存進去之後就看不到內容了${exists ? "（留空按確定＝刪除）" : ""}：`);
    if (t === null || (!t && !exists)) return;
    setErr(""); setMsg(""); setBusy(true);
    try { await put(`/ops/secrets/${k}`, { token: t || null }); setMsg(t ? `${label} 已更新` : `${label} 已刪除`); }
    catch (e: any) { setErr(e.message); }
    finally { setBusy(false); load(); }
  };

  return (
    <section>
      <h3>服務金鑰</h3>
      <p className="muted small">加密存放，存了之後讀不回來。R2 金鑰在「儲存與備份」頁，ntfy token 在「維運」頁。</p>
      {err && <p className="error small">{err}</p>}
      {msg && <p className="ok small">{msg}</p>}
      <div className="secrets">
        {SECRETS.map(([k, label, desc]) => {
          const s = secrets?.[k];
          return (
            <div key={k} className="secret-row">
              <span><strong>{label}</strong><br /><span className="muted small">{desc}</span></span>
              <span className="muted small">{secrets == null ? "…" : s ? `已設定 · ${fmtTime(s.updated_at)}` : "未設定"}</span>
              {editable && <button className="secondary small" disabled={busy || secrets == null} onClick={() => set(k, label, !!s)}>{s ? "更換" : "設定"}</button>}
            </div>
          );
        })}
      </div>
    </section>
  );
}
