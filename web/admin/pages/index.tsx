import { useEffect, useState } from "react";
import { fmtBytes, fmtTime, get, STATE_LABEL } from "@/lib/api";

export default function Dashboard() {
  const [s, setS] = useState<any>(null);
  const [err, setErr] = useState("");
  useEffect(() => {
    const load = () => get("/stats").then(setS).catch((e) => setErr(e.message));
    load();
    const t = setInterval(load, 30_000);
    return () => clearInterval(t);
  }, []);
  if (err) return <p className="error">{err}</p>;
  if (!s) return <p className="loading">載入中…</p>;
  const total = s.articles.reduce((a: number, r: any) => a + r.count, 0);
  const imgStored = s.images.filter((r: any) => r.status === "stored").reduce((a: number, r: any) => a + r.count, 0);
  const imgPending = s.images.filter((r: any) => r.status === "pending").reduce((a: number, r: any) => a + r.count, 0);

  return (
    <div>
      <h2>總覽</h2>
      <div className="tiles">
        <div className="tile"><div className="label">文章總數</div><div className="value">{total.toLocaleString()}</div></div>
        <div className="tile"><div className="label">爆文</div><div className="value">{s.articles.reduce((a: number, r: any) => a + r.hot, 0)}</div></div>
        <div className="tile"><div className="label">過去一小時複查</div><div className="value">{s.crawl.checked_last_hour}</div></div>
        <div className="tile"><div className="label">逾期未複查</div><div className={"value" + (s.crawl.overdue > 50 ? " warn" : "")}>{s.crawl.overdue}</div></div>
        <div className="tile"><div className="label">圖片（已存／待抓）</div><div className="value">{imgStored} / {imgPending}</div></div>
        <div className="tile"><div className="label">圖片空間</div><div className="value">{fmtBytes(s.image_store.bytes)}</div></div>
        <div className="tile"><div className="label">合併重複圖片（省下）</div><div className="value">{s.image_store.merged} 張</div><div className="muted small">{fmtBytes(s.image_store.merged_bytes)}</div></div>
        <div className="tile"><div className="label">資料庫</div><div className="value">{fmtBytes(s.database_bytes)}</div></div>
      </div>

      <h3>看板</h3>
      <table>
        <thead><tr><th>看板</th><th>狀態</th><th>24 小時新文</th><th>累計</th><th>最後掃描</th><th>開始備份</th></tr></thead>
        <tbody>
          {s.boards.map((b: any) => (
            <tr key={b.name}>
              <td>{b.name}</td><td>{b.enabled ? "啟用" : "停用"}</td><td>{b.new_24h}</td><td>{b.total}</td>
              <td>{fmtTime(b.last_scan_at)}</td><td>{fmtTime(b.started_at)}</td>
            </tr>
          ))}
        </tbody>
      </table>

      <h3>文章狀態</h3>
      <table>
        <thead><tr><th>狀態</th><th>數量</th><th>其中爆文</th></tr></thead>
        <tbody>{s.articles.map((r: any) => <tr key={r.state}><td>{STATE_LABEL[r.state] ?? r.state}</td><td>{r.count}</td><td>{r.hot}</td></tr>)}</tbody>
      </table>

      <h3>圖片抓取</h3>
      <table>
        <thead><tr><th>版本</th><th>狀態</th><th>數量</th></tr></thead>
        <tbody>{s.images.map((r: any) => <tr key={r.variant + r.status}><td>{r.variant === "hq" ? "爆文高畫質" : "一般"}</td><td>{r.status}</td><td>{r.count}</td></tr>)}</tbody>
      </table>

      <p className="muted small">
        admin-api {s.version.admin_api}（{s.version.commit}，建置於 {s.version.built_at}）· 資料庫結構 {s.version.schema} · 更新於 {fmtTime(s.generated_at)}
      </p>
    </div>
  );
}
