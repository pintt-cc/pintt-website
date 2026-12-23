import { useCallback, useEffect, useRef, useState } from "react";
import { fmtTime, get, patch } from "@/lib/api";
import { shownFor, useLatest } from "@/lib/latest";
import { can, useMe } from "@/lib/me";

const PERMS: [string, string][] = [
  ["alive_new", "還在 PTT、未滿 3 天"],
  ["alive_old", "還在 PTT、滿 3 天"],
  ["del_expired", "已刪：過期"],
  ["del_self", "已刪：作者自刪"],
  ["del_mod", "已刪：板主刪除"],
  ["del_unknown", "已刪：原因不明"],
  ["images", "備份圖片"],
  ["board", "整個看板"],
];
const STATUS: Record<string, string> = { pending: "待啟用", active: "正常", blocked: "已封鎖" };
const EVENT: Record<string, string> = {
  signup: "註冊", signup_dup_email: "重複 Email 註冊", email_verified: "Email 驗證", totp_enrolled: "設定 TOTP",
  login: "登入", login_failed: "登入失敗", login_blocked: "封鎖中嘗試登入", password_changed: "改密碼",
  recovery_codes_regenerated: "重發復原碼", admin_update: "後台修改",
};

export default function Members() {
  const me = useMe();
  const [q, setQ] = useState("");
  const [status, setStatus] = useState("");
  const [data, setData] = useState<any>(null);
  // 列表和它的查詢條件綁在一起（見 requests.tsx）；applied = 已經送出的搜尋字
  const [list, setList] = useState<{ key: string; items: any[] } | null>(null);
  const [applied, setApplied] = useState("");
  const [tick, setTick] = useState(0);
  const [sel, setSel] = useState<any>(null);
  const [err, setErr] = useState("");
  const reviewer = can(me, "reviewer");

  const beginList = useLatest();
  const beginDetail = useLatest();
  // 使用者最後點的是哪個會員（詳情區只跟著它走）
  const wanted = useRef<number | null>(null);
  // 目前的搜尋條件：動作完成後重新整理列表時用當下的條件，不是送出動作那時候的
  const view = useRef({ q: applied, status });
  view.current = { q: applied, status };

  const load = useCallback(() => {
    const { q, status } = view.current;
    const p = new URLSearchParams();
    if (q.trim()) p.set("q", q.trim());
    if (status) p.set("status", status);
    const key = `${status}@${q}`;
    const fresh = beginList();
    get(`/members?${p}`)
      .then((d) => { if (fresh()) { setData(d); setList({ key, items: d.items }); } })
      .catch((e) => { if (fresh()) { setList(null); setErr(e.message); } });
  }, [beginList]);
  useEffect(() => { setErr(""); load(); }, [status, applied, tick, load]);
  const items = shownFor(list, `${status}@${applied}`);

  // 點開一個會員：最後點的決定詳情區顯示誰。換人時先清掉上一位（不然載入期間的操作會落在上一位身上），
  // 比較晚回來的舊要求丟掉
  const open = (id: number) => {
    wanted.current = id;
    const fresh = beginDetail();
    setSel((cur: any) => (cur && cur.id === id ? cur : null));
    return get(`/members/${id}`).then((m) => { if (fresh()) setSel(m); }).catch((e) => { if (fresh()) setErr(e.message); });
  };
  const update = async (body: any) => {
    const target: number = sel.id;
    setErr("");
    try {
      await patch(`/members/${target}`, body);
      // 等待期間使用者已經點了別的會員：不要把詳情區搶回來，只更新列表
      if (wanted.current === target) await open(target);
      load();
    } catch (e: any) {
      setErr(`${e.message}（會員 #${target}）`);
    }
  };

  return (
    <div>
      <h2>會員</h2>
      {data && (
        <div className="tiles" style={{ marginBottom: 16 }}>
          <div className="tile"><div className="label">全部</div><div className="value">{data.stats.total}</div></div>
          <div className="tile"><div className="label">正常</div><div className="value">{data.stats.active}</div></div>
          <div className="tile"><div className="label">已封鎖</div><div className="value">{data.stats.blocked}</div></div>
          <div className="tile"><div className="label">24 小時內註冊</div><div className="value">{data.stats.new_24h}</div></div>
        </div>
      )}
      <form className="filters" onSubmit={(e) => { e.preventDefault(); setApplied(q); setTick((t) => t + 1); }}>
        <input placeholder="帳號" value={q} onChange={(e) => setQ(e.target.value)} />
        <select value={status} onChange={(e) => setStatus(e.target.value)}>
          <option value="">所有狀態</option>
          {Object.entries(STATUS).map(([k, v]) => <option key={k} value={k}>{v}</option>)}
        </select>
        <button>搜尋</button>
      </form>
      {err && <p className="error">{err}</p>}
      <p className="muted small">我們不保存會員的 Email（只存雜湊），後台也看不到密碼與 TOTP。「同 IP 帳號」是用註冊時 IP 的雜湊比對，可用來找分身。</p>
      <table>
        <thead><tr><th>帳號</th><th>狀態</th><th>註冊</th><th>上次登入</th><th>同 IP 帳號</th></tr></thead>
        <tbody>
          {items === null && !err && <tr><td colSpan={5} className="loading">載入中…</td></tr>}
          {(items ?? []).map((m: any) => (
            <tr key={m.id}>
              <td><button className="link" onClick={() => open(m.id)}>{m.username}</button></td>
              <td>{STATUS[m.status] ?? m.status}{!m.email_verified && <span className="badge">未驗證</span>}</td>
              <td className="small nowrap">{fmtTime(m.created_at)}</td>
              <td className="small nowrap">{fmtTime(m.last_login_at)}</td>
              <td>{m.same_ip_accounts > 0 ? <span className="badge hot">{m.same_ip_accounts}</span> : "0"}</td>
            </tr>
          ))}
        </tbody>
      </table>

      {sel && (
        <section style={{ marginTop: 24 }}>
          <h3>{sel.username} <span className="muted small">#{sel.id} · {STATUS[sel.status]}{sel.blocked_reason ? `（${sel.blocked_reason}）` : ""}</span></h3>
          <dl className="meta">
            <dt>註冊</dt><dd>{fmtTime(sel.created_at)}</dd>
            <dt>上次登入</dt><dd>{fmtTime(sel.last_login_at)}</dd>
            <dt>Email 驗證</dt><dd>{sel.email_verified ? "已驗證" : "未驗證"}</dd>
            <dt>登入中的裝置</dt><dd>{sel.sessions}</dd>
            <dt>同 IP 註冊</dt><dd>{sel.same_ip.length === 0 ? "無" : sel.same_ip.map((b: any) => `${b.username}（${STATUS[b.status]}）`).join("、")}</dd>
          </dl>
          <h4>權限</h4>
          <div className="row wrap">
            {PERMS.map(([k, label]) => (
              <label key={k} className="check" style={{ margin: "4px 14px 4px 0" }}>
                <input type="checkbox" checked={!!sel.perms[k]} disabled={!reviewer} onChange={(e) => update({ perms: { [k]: e.target.checked } })} />{label}
              </label>
            ))}
          </div>
          {reviewer && (
            <div className="actions">
              {sel.status !== "blocked" ? (
                <button className="danger" onClick={() => { const r = window.prompt("封鎖原因（必填）"); if (r) update({ status: "blocked", reason: r }); }}>封鎖</button>
              ) : (
                <button onClick={() => { const r = window.prompt("解除封鎖的原因（可留空）") ?? null; if (r !== null) update({ status: "active", reason: r || null }); }}>解除封鎖</button>
              )}
            </div>
          )}
          <h4>最近事件</h4>
          <table>
            <thead><tr><th>時間</th><th>事件</th><th>IP 代號</th><th>內容</th></tr></thead>
            <tbody>
              {sel.events.map((e: any, i: number) => (
                <tr key={i}>
                  <td className="small nowrap">{fmtTime(e.at)}</td>
                  <td>{EVENT[e.kind] ?? e.kind}</td>
                  <td className="small"><code>{e.ip_tag ?? ""}</code></td>
                  <td className="small break">{Object.keys(e.detail || {}).length ? JSON.stringify(e.detail) : ""}</td>
                </tr>
              ))}
            </tbody>
          </table>
          <p className="muted small">IP 代號是 IP 雜湊的前 8 碼，只能用來比對是不是同一個來源，看不出原始 IP。</p>
        </section>
      )}
    </div>
  );
}
