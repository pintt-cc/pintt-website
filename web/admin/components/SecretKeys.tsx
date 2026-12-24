import { useState } from "react";
import { fmtTime, put } from "@/lib/api";

// 第三方服務金鑰：加密存放，存了之後讀不回來。
// 每把金鑰顯示在它所屬的設定分類裡（和同一個服務的其他設定放在一起）。
// R2、WebDAV 的金鑰在「儲存與備份」頁，ntfy token 在「維運」頁。
export const SECRETS: { key: string; category: string; label: string; desc: string }[] = [
  { key: "turnstile.secret_key", category: "防機器人（Turnstile）", label: "Turnstile Secret Key", desc: "Cloudflare Turnstile 的 secret key（不公開的那一把）" },
  { key: "resend.api_key", category: "寄信（Resend）", label: "Resend API Key", desc: "寄會員驗證信、線上申請的確認信與通知信" },
  { key: "anthropic.api_key", category: "SEO", label: "Anthropic API Key", desc: "主題標註用（Claude Haiku）；在 console.anthropic.com 建立，建議另開一把只給這裡用並設定用量上限" },
  { key: "feed.telegram.bot_token", category: "頻道推播", label: "Telegram 機器人 token", desc: "向 @BotFather 建立機器人後拿到的那一整串（數字:英數字）。機器人要加為頻道的管理員" },
  { key: "feed.telegram.chat_id", category: "頻道推播", label: "Telegram 頻道 ID", desc: "公開頻道填 @頻道名稱；私人頻道填 -100 開頭的數字 ID" },
  { key: "feed.discord.webhook_url", category: "頻道推播", label: "Discord Webhook 網址", desc: "頻道設定 → 整合 → Webhook → 複製網址（https://discord.com/api/webhooks/…）" },
  { key: "mail.password", category: "客服信箱", label: "信箱的應用程式密碼", desc: "IMAP／SMTP 用（例如 Lark 的應用程式密碼），不是登入密碼" },
];

export type SecretStatus = Record<string, { updated_at: string; updated_by?: string }> | null;

/** 某個分類的金鑰列（沒有就不顯示） */
export default function SecretKeys({ category, secrets, editable, reload }: {
  category: string; secrets: SecretStatus; editable: boolean; reload: () => void;
}) {
  const [err, setErr] = useState("");
  const [msg, setMsg] = useState("");
  const [busy, setBusy] = useState(false);
  const list = SECRETS.filter((s) => s.category === category);
  if (list.length === 0) return null;

  const set = async (k: string, label: string, exists: boolean) => {
    const t = window.prompt(`貼上 ${label}。存進去之後就看不到內容了${exists ? "（留空按確定＝刪除）" : ""}：`);
    if (t === null || (!t && !exists)) return;
    setErr(""); setMsg(""); setBusy(true);
    try { await put(`/ops/secrets/${k}`, { token: t || null }); setMsg(t ? `${label} 已更新` : `${label} 已刪除`); }
    catch (e: any) { setErr(e.message); }
    finally { setBusy(false); reload(); }
  };

  return (
    <div className="secrets">
      {err && <p className="error small">{err}</p>}
      {msg && <p className="ok small">{msg}</p>}
      {list.map(({ key, label, desc }) => {
        const s = secrets?.[key];
        return (
          <div key={key} className="secret-row">
            <span><strong>🔑 {label}</strong><br /><span className="muted small">{desc}；加密存放，存了之後讀不回來</span></span>
            <span className="muted small">{secrets == null ? "…" : s ? `已設定 · ${fmtTime(s.updated_at)}` : "未設定"}</span>
            {editable && <button className="secondary small" disabled={busy || secrets == null} onClick={() => set(key, label, !!s)}>{s ? "更換" : "設定"}</button>}
          </div>
        );
      })}
    </div>
  );
}
