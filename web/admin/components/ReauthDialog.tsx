import { useEffect, useRef, useState } from "react";
import { post, setReauthHandler } from "@/lib/api";

/** 敏感操作前要求重新輸入 TOTP；API 回 reauth_required 時自動跳出，驗證後重送原請求。 */
export default function ReauthDialog() {
  const [open, setOpen] = useState(false);
  const [code, setCode] = useState("");
  const [err, setErr] = useState("");
  const resolver = useRef<((ok: boolean) => void) | null>(null);

  useEffect(() => {
    setReauthHandler(
      () =>
        new Promise<boolean>((resolve) => {
          resolver.current = resolve;
          setCode("");
          setErr("");
          setOpen(true);
        }),
    );
    return () => setReauthHandler(null);
  }, []);

  const finish = (ok: boolean) => {
    setOpen(false);
    resolver.current?.(ok);
    resolver.current = null;
  };

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    try {
      await post("/auth/reauth", { code });
      finish(true);
    } catch (e: any) {
      setErr(e.message);
    }
  };

  if (!open) return null;
  return (
    <div className="modal-backdrop">
      <form className="modal" onSubmit={submit}>
        <h3>需要重新驗證</h3>
        <p className="muted">這是敏感操作，請輸入驗證器 App 上目前的 6 位數驗證碼。</p>
        <input
          autoFocus
          inputMode="numeric"
          autoComplete="one-time-code"
          maxLength={6}
          value={code}
          onChange={(e) => setCode(e.target.value.replace(/\D/g, ""))}
        />
        {err && <p className="error">{err}</p>}
        <div className="row">
          <button type="submit" disabled={code.length !== 6}>確認</button>
          <button type="button" className="secondary" onClick={() => finish(false)}>取消</button>
        </div>
      </form>
    </div>
  );
}
