import { useCallback, useEffect, useState } from "react";
import { fmtTime, get, post } from "@/lib/api";

type Addr = { name?: string | null; address?: string | null } | null;
const who = (a: Addr) => (a ? (a.name ? `${a.name} <${a.address ?? ""}>` : a.address ?? "") : "（不明）");

/** 客服信箱：左邊列表、右邊內容與回覆。信件只顯示純文字（不載入 HTML、圖片，避免追蹤與惡意內容）。 */
export default function Mail() {
  const [list, setList] = useState<any>(null);
  const [page, setPage] = useState(1);
  const [sel, setSel] = useState<number | null>(null);
  const [msg, setMsg] = useState<any>(null);
  const [reply, setReply] = useState("");
  const [err, setErr] = useState("");
  const [ok, setOk] = useState("");
  const [busy, setBusy] = useState(false);

  const loadList = useCallback(() => {
    get(`/mail?page=${page}`).then(setList).catch((e) => setErr(e.message));
  }, [page]);
  useEffect(() => {
    loadList();
    const t = setInterval(loadList, 60000);
    return () => clearInterval(t);
  }, [loadList]);
  const open = useCallback((id: number) => {
    setSel(id); setMsg(null); setReply(""); setErr(""); setOk("");
    get(`/mail/${id}`).then((m) => { setMsg(m); loadList(); }).catch((e) => setErr(e.message));
  }, [loadList]);

  const send = async () => {
    if (!sel || !reply.trim()) return;
    if (!window.confirm("寄出這封回覆？")) return;
    setBusy(true); setErr(""); setOk("");
    try {
      await post(`/mail/${sel}/reply`, { text: reply });
      setReply("");
      setOk("已排入寄送，約 15 秒內寄出");
      open(sel);
    } catch (e: any) { setErr(e.message); } finally { setBusy(false); }
  };
  const markUnread = async () => {
    if (!sel) return;
    await post(`/mail/${sel}/seen`, { seen: false }).catch(() => {});
    setSel(null); setMsg(null); loadList();
  };
  const quoteText = () => {
    if (!msg) return;
    const m = msg.message;
    const q = String(m.text ?? "").split("\n").map((l: string) => `> ${l}`).join("\n");
    setReply((r) => `${r}\n\n${fmtTime(msg.received_at)}，${who(m.from?.[0] ?? null)} 寫道：\n${q}`);
  };

  return (
    <div>
      <h2>信箱 {list && <span className="muted small">{list.address}{list.unread > 0 && ` · ${list.unread} 封未讀`}</span>}</h2>
      {list && !list.enabled && <div className="notice">客服信箱還沒啟用：到「網站設定」的「信箱」打開 <code>mail.enabled</code>，並在「服務金鑰」輸入客服信箱密碼（Lark 應用程式密碼）。</div>}
      {err && <p className="error">{err}</p>}
      {ok && <p className="ok">{ok}</p>}
      <div className="mailbox">
        <div className="mail-list">
          {list?.items?.length === 0 && <p className="muted">還沒有信件。</p>}
          {list?.items?.map((m: any) => (
            <button key={m.id} type="button" className={"mail-item" + (m.seen ? "" : " unread") + (sel === m.id ? " on" : "")} onClick={() => open(m.id)}>
              <span className="mi-top"><span className="mi-from">{who(m.from)}</span><span className="mi-time">{fmtTime(m.received_at)}</span></span>
              <span className="mi-subject">{m.junk && <span className="badge warn" title="信箱伺服器判定為垃圾信">垃圾信</span>}{m.replied_at && <span className="badge">已回覆</span>} {m.subject || "（無主旨）"}{m.attachments > 0 && " 📎"}</span>
              <span className="mi-snippet">{m.snippet}</span>
            </button>
          ))}
          {list && (list.page > 1 || list.has_more) && (
            <div className="row">
              {list.page > 1 && <button className="secondary small" onClick={() => setPage(page - 1)}>‹ 較新</button>}
              {list.has_more && <button className="secondary small" onClick={() => setPage(page + 1)}>較舊 ›</button>}
            </div>
          )}
        </div>
        <div className="mail-view">
          {!sel && <p className="muted">選一封信來看。</p>}
          {sel && !msg && <p className="muted">載入中…</p>}
          {msg && (
            <>
              <h3 style={{ marginTop: 0 }}>{msg.message.subject || "（無主旨）"}</h3>
              <dl className="mail-head">
                <dt>寄件人</dt><dd>{(msg.message.from ?? []).map(who).join("、")}</dd>
                {msg.message.reply_to?.length > 0 && <><dt>回覆給</dt><dd>{msg.message.reply_to.map(who).join("、")}</dd></>}
                <dt>收件人</dt><dd>{(msg.message.to ?? []).map(who).join("、")}</dd>
                {msg.message.cc?.length > 0 && <><dt>副本</dt><dd>{msg.message.cc.map(who).join("、")}</dd></>}
                <dt>時間</dt><dd>{fmtTime(msg.received_at)}</dd>
                {msg.message.attachments?.length > 0 && <><dt>附件</dt><dd>{msg.message.attachments.join("、")}<span className="muted small">（附件不下載，請到 Lark 信箱查看）</span></dd></>}
              </dl>
              <pre className="body mail-text">{msg.message.text || "（沒有文字內容）"}</pre>
              <button className="secondary small" onClick={markUnread}>標成未讀</button>

              {msg.replies.length > 0 && <h4>已回覆</h4>}
              {msg.replies.map((r: any) => (
                <div key={r.id} className="mail-reply">
                  <div className="small muted">
                    {r.by ?? "?"} · {fmtTime(r.created_at)} · 給 {r.to} ·{" "}
                    {r.sent_at ? <span className="ok">已寄出 {fmtTime(r.sent_at)}</span> : r.gave_up ? <span className="error">寄送失敗</span> : "等待寄出"}
                    {r.last_error && <span className="error"> · {r.last_error}</span>}
                  </div>
                  <pre className="body mail-text">{r.text}</pre>
                </div>
              ))}

              <h4>回覆</h4>
              <textarea className="mail-compose" value={reply} onChange={(e) => setReply(e.target.value)} rows={10} placeholder="回覆內容（純文字）" />
              <div className="row">
                <button onClick={send} disabled={busy || !reply.trim()}>寄出回覆</button>
                <button className="secondary" onClick={quoteText}>引用原信</button>
              </div>
            </>
          )}
        </div>
      </div>
    </div>
  );
}
