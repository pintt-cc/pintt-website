import { useCallback, useEffect, useRef, useState } from "react";
import { fmtTime, get, post } from "@/lib/api";
import { shownFor, useLatest } from "@/lib/latest";
import { can, useMe } from "@/lib/me";

const KIND: Record<string, string> = { article: "刪除文章", pushes: "遮蔽本篇推文", user: "遮蔽全站文章與推文" };
const MODE: Record<string, string> = { instant: "立即處理", review: "審核處理" };
const RELATION: Record<string, string> = { author: "原作者", pusher: "推文者本人", mentioned: "文中提到的當事人", other: "其他" };
const REASON: Record<string, string> = {
  privacy: "個資或隱私外洩", defamation: "不實內容或誹謗", harassment: "騷擾、霸凌或人身攻擊",
  copyright: "侵害著作權或肖像權", self: "本人不希望被保存", other: "其他",
};
const STATUS: Record<string, string> = {
  unverified: "等待 Email 驗證", applied: "已生效・待確認", pending: "待審核",
  approved: "已通過", rejected: "已駁回", reverted: "已撤銷", expired: "驗證逾期",
};
const FILTERS: [string, string][] = [["open", "待處理"], ["all", "全部"], ["approved", "已通過"], ["rejected", "已駁回"], ["reverted", "已撤銷"], ["unverified", "等待驗證"], ["expired", "驗證逾期"]];

/** 套用了什麼（給管理員判斷駁回會還原什麼） */
function effect(c: any) {
  const a = c.applied;
  if (!c.applied_at) return "—";
  const out: string[] = [];
  if (c.kind === "article") out.push(a.hidden ? "已從公開站隱藏" : "文章原本就不在公開站（未變更）");
  if (a.rule_id) out.push(`${a.rule_created ? "新增規則" : "沿用既有規則"}，遮蔽 ${a.masked_count} 則推文`);
  if (a.hide_articles) out.push("隱藏此人全部文章");
  return out.join("；");
}

export default function Requests() {
  const me = useMe();
  const [status, setStatus] = useState("open");
  // 列表和它的查詢條件綁在一起：切換篩選或翻頁後，新資料回來之前不顯示上一個條件的列（那些列的操作已經不對了）
  const [list, setList] = useState<{ key: string; items: any[] } | null>(null);
  const [open, setOpen] = useState(0);
  const [offset, setOffset] = useState(0);
  const [err, setErr] = useState("");
  const [busy, setBusy] = useState<number | null>(null);

  const begin = useLatest();
  // 目前的篩選與頁次。load 一律讀這裡：送出動作後才回來的重新整理，要整理的是「現在」的畫面，
  // 不是按下按鈕當時的那一頁；比較晚回來的舊要求丟掉
  const view = useRef({ status, offset });
  view.current = { status, offset };
  const load = useCallback(() => {
    const { status, offset } = view.current;
    const key = `${status}@${offset}`;
    const fresh = begin();
    get(`/requests?status=${status}&offset=${offset}`)
      .then((r) => { if (fresh()) { setList({ key, items: r.items }); setOpen(r.open); setErr(""); } })
      // 失敗：這個條件下沒有可信的資料，連原本的列也不留（可能已經過時，不能再讓人操作）
      .catch((e) => { if (fresh()) { setList(null); setErr(e.message); } });
  }, [begin]);
  useEffect(() => { setErr(""); load(); }, [status, offset, load]);
  const items = shownFor(list, `${status}@${offset}`);

  const act = async (c: any, action: "approve" | "reject" | "revert") => {
    const label = { approve: "通過", reject: c.status === "applied" ? "駁回並還原" : "駁回", revert: "撤銷並還原" }[action];
    const note = window.prompt(`${label} #${c.id}？可填附註（只有後台看得到）`, "");
    if (note === null) return;
    setBusy(c.id);
    try { await post(`/requests/${c.id}/decide`, { action, note: note || null }); load(); }
    catch (e: any) { setErr(e.message); }
    finally { setBusy(null); }
  };

  const reviewer = can(me, "reviewer");
  return (
    <div>
      <h2>申請案件 {open > 0 && <span className="badge hot">{open} 件待處理</span>}</h2>
      <p className="muted">
        公開站「申請刪除／遮蔽」送來的案件。<strong>立即處理</strong>：申請人驗證 Email 後已先生效，通過＝維持，駁回＝還原。
        <strong>審核處理</strong>：通過才生效；申請人有留 Email 的會收到通過通知（後台看不到 Email）。
      </p>
      <div className="filters">
        {FILTERS.map(([k, l]) => (
          <button key={k} className={status === k ? "" : "secondary"} onClick={() => { setStatus(k); setOffset(0); }}>{l}</button>
        ))}
      </div>
      {err && <p className="error">{err}</p>}
      {items === null ? (!err && <p className="loading">載入中…</p>) : items.length === 0 ? <p className="muted">沒有案件。</p> : (
        <table>
          <thead><tr><th>#</th><th>申請</th><th>對象</th><th>原因與證明</th><th>狀態</th>{reviewer && <th></th>}</tr></thead>
          <tbody>
            {items.map((c) => (
              <tr key={c.id}>
                <td className="nowrap">{c.id}<br /><span className="small muted">{fmtTime(c.created_at)}</span></td>
                <td className="nowrap">{KIND[c.kind] ?? c.kind}<br /><span className="badge">{MODE[c.mode]}</span></td>
                <td>
                  {c.article_id && <a href={`/article/?id=${c.article_id}`}>{c.article ? `${c.article.board} · ${c.article.title ?? c.article.ptt_id}` : `#${c.article_id}`}</a>}
                  {c.article_id && c.ptt_user && <br />}
                  {c.ptt_user && <>ID：<strong>{c.ptt_user}</strong>{" "}<a className="small" href={`/masks/?user=${encodeURIComponent(c.ptt_user)}`}>規則</a></>}
                  {c.applied_at && <div className="small muted">{effect(c)}</div>}
                </td>
                <td className="small" style={{ maxWidth: 420, whiteSpace: "pre-wrap" }}>
                  <span className="badge">{RELATION[c.relation] ?? c.relation}</span>
                  {c.mode === "instant" ? (c.email_verified_at ? <span className="badge">Email 已驗證</span> : null) : c.has_email ? <span className="badge">有留 Email</span> : <span className="badge">未留 Email</span>}
                  <div><strong>{REASON[c.reason_code] ?? c.reason_code}</strong></div>
                  {c.reason && <div>{c.reason}</div>}
                  <div>
                    {c.proofs.length > 0
                      ? c.proofs.map((p: any) => (
                          <a key={p.n} href={`/api/requests/${c.id}/proofs/${p.n}`} target="_blank" rel="noopener noreferrer" style={{ marginRight: 8 }}>
                            證明 {p.n + 1}（{p.width}×{p.height}）
                          </a>
                        ))
                      : <span className="muted">{c.proofs_deleted_at ? `證明圖片已於 ${fmtTime(c.proofs_deleted_at)} 刪除` : "沒有證明圖片"}</span>}
                  </div>
                </td>
                <td className="small">
                  <strong>{STATUS[c.status] ?? c.status}</strong>
                  {c.decided_at && <div className="muted">{c.decided_by} · {fmtTime(c.decided_at)}</div>}
                  {c.decision_note && <div className="muted">附註：{c.decision_note}</div>}
                  {c.notify_pending && <div className="muted">通知信寄送中</div>}
                  {c.notified_at && <div className="muted">已寄通知 {fmtTime(c.notified_at)}</div>}
                </td>
                {reviewer && (
                  <td className="nowrap">
                    {(c.status === "pending" || c.status === "applied") && <>
                      <button disabled={busy === c.id} onClick={() => act(c, "approve")}>通過</button>{" "}
                      <button className="secondary" disabled={busy === c.id} onClick={() => act(c, "reject")}>{c.status === "applied" ? "駁回並還原" : "駁回"}</button>
                    </>}
                    {c.status === "approved" && <button className="secondary" disabled={busy === c.id} onClick={() => act(c, "revert")}>撤銷</button>}
                  </td>
                )}
              </tr>
            ))}
          </tbody>
        </table>
      )}
      <div className="filters">
        {offset > 0 && <button className="secondary" onClick={() => setOffset(Math.max(0, offset - 50))}>上一頁</button>}
        {items?.length === 50 && <button className="secondary" onClick={() => setOffset(offset + 50)}>下一頁</button>}
      </div>
    </div>
  );
}
