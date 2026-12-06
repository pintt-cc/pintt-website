import { useState } from "react";
import { post } from "@/lib/api";

export default function PasswordForm({ onDone }: { onDone?: () => void }) {
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [again, setAgain] = useState("");
  const [msg, setMsg] = useState("");
  const [err, setErr] = useState("");

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    setErr("");
    setMsg("");
    if (next !== again) return setErr("兩次輸入的新密碼不同");
    try {
      await post("/auth/password", { current, new: next });
      setMsg("已更新，其他裝置的登入都已失效。");
      setCurrent(""); setNext(""); setAgain("");
      onDone?.();
    } catch (e: any) {
      setErr(e.message);
    }
  };

  return (
    <form onSubmit={submit} className="narrow">
      <label>目前密碼<input type="password" autoComplete="current-password" value={current} onChange={(e) => setCurrent(e.target.value)} /></label>
      <label>新密碼（至少 12 字，建議用一句話）<input type="password" autoComplete="new-password" value={next} onChange={(e) => setNext(e.target.value)} /></label>
      <label>再輸入一次<input type="password" autoComplete="new-password" value={again} onChange={(e) => setAgain(e.target.value)} /></label>
      <button disabled={!current || next.length < 12}>更新密碼</button>
      {msg && <p className="ok">{msg}</p>}
      {err && <p className="error">{err}</p>}
    </form>
  );
}
