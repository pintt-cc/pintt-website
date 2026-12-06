import { useState } from "react";
import { post } from "@/lib/api";

/** 以使用者為單位遮蔽：本篇或全站。全站規則會套用到之後新抓到的推文。 */
export default function MaskUserDialog({
  userId,
  articleId,
  onClose,
  onDone,
}: {
  userId?: string;
  articleId?: number;
  onClose: () => void;
  onDone: (masked: number) => void;
}) {
  const [uid, setUid] = useState(userId ?? "");
  const [scope, setScope] = useState<"article" | "global">(articleId ? "article" : "global");
  const [note, setNote] = useState("");
  const [err, setErr] = useState("");
  const [busy, setBusy] = useState(false);

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setErr("");
    try {
      const r = await post("/mask-rules", {
        user_id: uid.trim(),
        article_id: scope === "article" ? articleId : null,
        note: note.trim() || null,
      });
      onDone(r.masked);
    } catch (e: any) {
      setErr(e.message);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <form className="modal" onClick={(e) => e.stopPropagation()} onSubmit={submit}>
        <h3>遮蔽使用者的推文</h3>
        <label>PTT ID<input value={uid} onChange={(e) => setUid(e.target.value)} readOnly={!!userId} autoFocus={!userId} /></label>
        {articleId && (
          <label className="check"><input type="radio" checked={scope === "article"} onChange={() => setScope("article")} />只限這篇文章</label>
        )}
        <label className="check"><input type="radio" checked={scope === "global"} onChange={() => setScope("global")} />全站（所有文章，包含之後新抓到的）</label>
        <label>附註（例如申請單號，可留空）<input value={note} onChange={(e) => setNote(e.target.value)} maxLength={1000} /></label>
        {err && <p className="error">{err}</p>}
        <div className="row">
          <button disabled={busy || !uid.trim()}>遮蔽</button>
          <button type="button" className="secondary" onClick={onClose}>取消</button>
        </div>
      </form>
    </div>
  );
}
