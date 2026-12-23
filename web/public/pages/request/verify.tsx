import Link from "next/link";
import { useRouter } from "next/router";
import { useEffect, useRef, useState } from "react";
import Simple from "@/components/Simple";
import { m } from "@/lib/member";

const DONE: Record<string, string> = {
  article: "這篇文章已從 PinTT 公開頁面移除。",
  pushes: "這篇文章裡該 ID 的推文已遮蔽。",
  user: "該 ID 在 PinTT 的文章與推文已全部隱藏。",
};

export default function RequestVerify() {
  const router = useRouter();
  const [state, setState] = useState<"wait" | "ok" | "fail">("wait");
  const [res, setRes] = useState<{ id: number; kind: string; already_verified?: boolean; active?: boolean } | null>(null);
  const [msg, setMsg] = useState("");
  const sent = useRef(false);
  useEffect(() => {
    if (!router.isReady || sent.current) return;
    sent.current = true;
    m("POST", "/requests/verify", { token: String(router.query.token ?? "") })
      .then((r) => { setRes(r); setState("ok"); })
      .catch((e) => { setState("fail"); setMsg(e.message); });
  }, [router.isReady, router.query.token]);
  return (
    <Simple title="確認申請">
      {state === "wait" && <p>確認中…</p>}
      {state === "ok" && res && (<>
        <h1>申請 #{res.id} {res.already_verified ? "已確認" : "已生效"}</h1>
        <p>{res.active === false ? "此申請已完成確認，目前未生效。" : DONE[res.kind] ?? "已處理。"}</p>
        {res.active !== false && <p className="muted">網頁快取可能需要幾分鐘才會更新。</p>}
        <Link href="/" className="btn">回首頁</Link>
      </>)}
      {state === "fail" && (<>
        <h1>確認失敗</h1>
        <p className="error">{msg}</p>
        <p className="muted">確認連結只能用一次，而且有時效。可以重新送出申請。</p>
        <Link href="/request" className="btn">重新申請</Link>
      </>)}
    </Simple>
  );
}
