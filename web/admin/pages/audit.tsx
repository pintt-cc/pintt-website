import { useEffect, useState } from "react";
import { fmtTime, get } from "@/lib/api";

export default function Audit() {
  const [items, setItems] = useState<any[]>([]);
  const [verify, setVerify] = useState<any>(null);
  const [err, setErr] = useState("");
  const load = (before?: number) =>
    get(`/audit?limit=100${before ? `&before_id=${before}` : ""}`)
      .then((r) => setItems((old) => (before ? [...old, ...r.entries] : r.entries)))
      .catch((e) => setErr(e.message));
  useEffect(() => { load(); }, []);

  return (
    <div>
      <h2>稽核紀錄</h2>
      <div className="row">
        <button className="secondary" onClick={() => get("/audit/verify").then(setVerify).catch((e) => setErr(e.message))}>驗證整條紀錄</button>
        {verify && (verify.ok
          ? <span className="ok">完整：{verify.entries} 筆，最新雜湊 <code>{verify.head_hash?.slice(0, 16)}…</code></span>
          : <span className="error">第 {verify.first_bad_id} 筆起對不上，紀錄可能被竄改</span>)}
      </div>
      {err && <p className="error">{err}</p>}
      <table>
        <thead><tr><th>#</th><th>時間</th><th>誰</th><th>動作</th><th>對象</th><th>內容</th><th>IP</th></tr></thead>
        <tbody>
          {items.map((e) => (
            <tr key={e.id}>
              <td>{e.id}</td><td className="nowrap">{fmtTime(e.at)}</td><td>{e.actor_name ?? "—"}</td><td>{e.action}</td>
              <td>{e.target_type ? `${e.target_type} ${e.target_id ?? ""}` : ""}</td>
              <td className="small break">{e.detail && Object.keys(e.detail).length ? JSON.stringify(e.detail) : ""}</td>
              <td className="nowrap">{e.ip ?? ""}</td>
            </tr>
          ))}
        </tbody>
      </table>
      {items.length > 0 && items.length % 100 === 0 && (
        <button className="secondary" onClick={() => load(items[items.length - 1].id)}>載入更早的紀錄</button>
      )}
    </div>
  );
}
