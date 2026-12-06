import Link from "next/link";
import { useRouter } from "next/router";
import { useEffect, useRef, useState } from "react";
import Simple from "@/components/Simple";
import { m } from "@/lib/member";

export default function Verify() {
  const router = useRouter();
  const [state, setState] = useState<"wait" | "ok" | "fail">("wait");
  const [msg, setMsg] = useState("");
  const sent = useRef(false);
  useEffect(() => {
    if (!router.isReady || sent.current) return;
    sent.current = true;
    const token = String(router.query.token ?? "");
    m("POST", "/verify", { token })
      .then(() => setState("ok"))
      .catch((e) => { setState("fail"); setMsg(e.message); });
  }, [router.isReady, router.query.token]);
  return (
    <Simple title="Email 驗證">
      {state === "wait" && <p>驗證中…</p>}
      {state === "ok" && (<><h1>Email 驗證完成</h1><p>接下來登入，設定兩步驟驗證（TOTP）就可以開始使用。</p><Link href="/login" className="btn primary">登入</Link></>)}
      {state === "fail" && (<><h1>驗證失敗</h1><p className="error">{msg}</p><p className="muted">連結 24 小時內有效、只能用一次。可以到登入頁重新申請驗證信。</p><Link href="/login" className="btn">回登入頁</Link></>)}
    </Simple>
  );
}
