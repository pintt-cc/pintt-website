import Link from "next/link";
import { useCallback, useEffect, useRef, useState } from "react";
import { fmtBytes, fmtTime, get, post, put } from "@/lib/api";
import { can, useMe } from "@/lib/me";
import { Item, SettingsTable } from "@/components/SettingsTable";

const NOTIFY_CATEGORY = "通知";
const ALERT_CATEGORY = "異常偵測";

const ALERT_LABEL: Record<string, string> = {
  crawler_stale: "爬蟲停擺",
  crawl_backlog: "複查落後",
  login_failures: "後台登入失敗暴增",
  audit_chain: "稽核紀錄完整性",
  agent_unreachable: "維運代理",
  disk_low: "磁碟空間",
  mem_low: "記憶體",
  load_high: "主機負載",
  container_down: "服務狀態",
};

function fmtUptime(s: number) {
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  return d ? `${d} 天 ${h} 小時` : `${h} 小時 ${Math.floor((s % 3600) / 60)} 分`;
}

function pct(used: number, total: number) {
  return total ? Math.round((100 * used) / total) : 0;
}

export default function Ops() {
  const me = useMe();
  const [st, setSt] = useState<any>(null);
  const [notes, setNotes] = useState<any>(null);
  const [notifySettings, setNotifySettings] = useState<Item[]>([]);
  const [alertSettings, setAlertSettings] = useState<Item[]>([]);
  const [err, setErr] = useState("");
  const [msg, setMsg] = useState("");
  const [logSvc, setLogSvc] = useState("");
  const [logLines, setLogLines] = useState(200);
  const [logText, setLogText] = useState("");
  const [busy, setBusy] = useState("");
  const logRef = useRef<HTMLPreElement>(null);

  const load = useCallback(() => {
    get("/ops/status").then(setSt).catch((e) => setErr(e.message));
    get("/ops/notifications?limit=50").then(setNotes).catch(() => {});
  }, []);
  const loadSettings = useCallback(() => {
    get("/settings").then((r) => {
      setNotifySettings(r.items.filter((i: Item) => i.category === NOTIFY_CATEGORY));
      setAlertSettings(r.items.filter((i: Item) => i.category === ALERT_CATEGORY));
    }).catch(() => {});
  }, []);
  useEffect(() => { loadSettings(); }, [loadSettings]);
  useEffect(() => {
    load();
    const t = setInterval(load, 30000);
    return () => clearInterval(t);
  }, [load]);

  // 日誌請求的序號：先點 A 再點 B、A 比較晚回來時，不能把 A 的內容顯示在「日誌：B」底下
  // （換服務、換行數、重新整理、關閉都會讓舊的請求作廢）
  const logSeq = useRef(0);
  const showLogs = useCallback((svc: string, lines = logLines) => {
    const seq = ++logSeq.current;
    setLogSvc(svc);
    setLogText("載入中…");
    get(`/ops/logs?service=${encodeURIComponent(svc)}&lines=${lines}`)
      .then((r) => {
        if (logSeq.current !== seq) return;
        setLogText(r.text || "（沒有日誌）");
        setTimeout(() => logRef.current?.scrollTo(0, logRef.current.scrollHeight), 0);
      })
      .catch((e) => { if (logSeq.current === seq) setLogText("讀取失敗：" + e.message); });
  }, [logLines]);
  const closeLogs = () => { logSeq.current++; setLogSvc(""); };

  const run = async (label: string, f: () => Promise<unknown>, ok: string) => {
    setErr(""); setMsg(""); setBusy(label);
    try { await f(); setMsg(ok); } catch (e: any) { setErr(e.message); } finally { setBusy(""); load(); }
  };

  const superAdmin = can(me, "super");
  const reviewer = can(me, "reviewer");
  const h = st?.host;
  const firing = (st?.alerts ?? []).filter((a: any) => a.firing);

  return (
    <div>
      <h2>維運</h2>
      {msg && <p className="ok">{msg}</p>}
      {err && <p className="error">{err}</p>}
      {st?.errors?.length > 0 && <div className="notice">維運代理有問題：{st.errors.join("；")}</div>}

      <h3>異常偵測 {firing.length > 0 ? <span className="badge hot">{firing.length} 項異常</span> : <span className="badge">正常</span>}</h3>
      {st?.alerts?.length === 0 && <p className="muted">通知服務啟動約一分鐘後開始檢查。</p>}
      {st?.alerts?.length > 0 && (
        <table>
          <thead><tr><th>項目</th><th>狀態</th><th>說明</th><th>自</th><th>上次檢查</th></tr></thead>
          <tbody>
            {st.alerts.map((a: any) => (
              <tr key={a.key} className={a.firing ? "alert-row" : ""}>
                <td>{ALERT_LABEL[a.key] ?? a.key}</td>
                <td className="nowrap">{a.firing ? "⚠️ 異常" : "✅ 正常"}</td>
                <td className="small">{a.detail}</td>
                <td className="small nowrap">{fmtTime(a.since)}</td>
                <td className="small nowrap">{fmtTime(a.checked_at)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {alertSettings.length > 0 && (
        <details>
          <summary>異常偵測的門檻</summary>
          <SettingsTable items={alertSettings} editable={superAdmin} reload={loadSettings} />
        </details>
      )}

      <h3>主機</h3>
      {!h ? <p className="muted">{st ? "取不到主機狀態" : "載入中…"}</p> : (
        <div className="tiles">
          <div className="tile"><div className="label">CPU（{h.cpus} 核）</div><div className={"value" + (h.cpu_percent > 85 ? " warn" : "")}>{h.cpu_percent}%</div></div>
          <div className="tile"><div className="label">負載 1／5／15 分</div><div className={"value" + (h.load[2] > h.cpus * 2 ? " warn" : "")}>{h.load.map((x: number) => x.toFixed(2)).join(" ／ ")}</div></div>
          <div className="tile">
            <div className="label">記憶體（可用 {fmtBytes(h.mem_available)}）</div>
            <div className={"value" + (pct(h.mem_total - h.mem_available, h.mem_total) > 90 ? " warn" : "")}>{pct(h.mem_total - h.mem_available, h.mem_total)}%</div>
            <div className="bar"><span style={{ width: `${pct(h.mem_total - h.mem_available, h.mem_total)}%` }} /></div>
          </div>
          <div className="tile">
            <div className="label">Swap（共 {fmtBytes(h.swap_total)}）</div>
            <div className="value">{h.swap_total ? pct(h.swap_total - h.swap_free, h.swap_total) + "%" : "—"}</div>
          </div>
          <div className="tile">
            <div className="label">磁碟（剩 {fmtBytes(h.disk_free)}／{fmtBytes(h.disk_total)}）</div>
            <div className={"value" + (pct(h.disk_total - h.disk_free, h.disk_total) > 85 ? " warn" : "")}>{pct(h.disk_total - h.disk_free, h.disk_total)}%</div>
            <div className="bar"><span style={{ width: `${pct(h.disk_total - h.disk_free, h.disk_total)}%` }} /></div>
          </div>
          <div className="tile"><div className="label">開機時間</div><div className="value small-value">{fmtUptime(h.uptime_secs)}</div></div>
        </div>
      )}
      <p className="muted small">整台主機（含其他服務）的數字。每 30 秒自動更新，上次 {fmtTime(st?.generated_at)}。</p>

      <h3>PinTT 服務</h3>
      {st?.problems?.length > 0 && <p className="error">服務異常：{st.problems.join("、")}</p>}
      {st?.incomplete?.length > 0 && <p className="muted small">{st.incomplete.join("、")} 的細節（健康狀態、記憶體）讀取逾時，狀態以容器清單為準。</p>}
      {st?.containers && (
        <table>
          <thead><tr><th>服務</th><th>狀態</th><th>啟動於</th><th>重啟次數</th><th>記憶體</th><th></th></tr></thead>
          <tbody>
            {st.containers.map((c: any) => {
              const okOneShot = c.service === "migrate" && c.state === "exited" && c.exit_code === 0;
              const bad = !okOneShot && (c.state !== "running" || c.health === "unhealthy");
              return (
                <tr key={c.name} className={bad ? "alert-row" : ""}>
                  <td><strong>{c.service}</strong><div className="muted small">{c.image}</div></td>
                  <td className="small">{okOneShot ? "已完成（一次性）" : c.status}{c.health && c.health !== "healthy" ? `（${c.health}）` : ""}</td>
                  <td className="small nowrap">{fmtTime(c.started_at)}</td>
                  <td>{c.restart_count}</td>
                  <td className="small nowrap">{c.mem_usage != null ? `${fmtBytes(c.mem_usage)}${c.mem_limit && c.mem_limit < 1e12 ? " / " + fmtBytes(c.mem_limit) : ""}` : "—"}</td>
                  <td className="nowrap">
                    {reviewer && <button className="link" onClick={() => showLogs(c.service)}>日誌</button>}
                    {superAdmin && c.restartable && (
                      <button className="link" disabled={!!busy} onClick={() => {
                        if (!window.confirm(`重啟 ${c.service}？${c.service === "admin-api" || c.service === "admin-web" ? "\n後台會中斷幾秒鐘。" : ""}`)) return;
                        run(c.service, () => post("/ops/restart", { service: c.service }), `已重啟 ${c.service}`);
                      }}>{busy === c.service ? "重啟中…" : "重啟"}</button>
                    )}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}
      <p className="muted small">只能重啟 PinTT 自己的服務（資料庫與維運代理除外）；不能更新系統套件或重開機，這些要在主機上處理。</p>

      {logSvc && (
        <>
          <h3>日誌：{logSvc}</h3>
          <div className="row">
            <select value={logLines} onChange={(e) => { const n = Number(e.target.value); setLogLines(n); showLogs(logSvc, n); }}>
              {[100, 200, 500, 1000, 2000].map((n) => <option key={n} value={n}>最後 {n} 行</option>)}
            </select>
            <button className="secondary small" onClick={() => showLogs(logSvc)}>重新整理</button>
            <button className="secondary small" onClick={closeLogs}>關閉</button>
          </div>
          <pre className="body logs" ref={logRef}>{logText}</pre>
        </>
      )}

      <h3>儲存與金鑰</h3>
      <p className="muted small">圖片存放位置、Cloudflare R2、資料庫備份、冷儲存在 <Link href="/storage/">儲存與備份</Link>；Turnstile、Resend、客服信箱的金鑰在 <Link href="/settings/">網站設定</Link> 各自的分類裡。</p>

      <h3>ntfy 通知</h3>
      <div className="row wrap">
        <span>Access token：{notes?.ntfy_token ? `已設定（${notes.ntfy_token.updated_by ?? ""}，${fmtTime(notes.ntfy_token.updated_at)}）` : "未設定"}</span>
        {superAdmin && (
          <>
            <button className="secondary small" onClick={() => {
              const t = window.prompt("貼上 ntfy access token（tk_ 開頭）。存進去之後就看不到內容了：");
              if (t) run("token", () => put("/ops/ntfy-token", { token: t }), "token 已更新");
            }}>{notes?.ntfy_token ? "更換" : "設定"}</button>
            {notes?.ntfy_token && (
              <button className="secondary small" onClick={() => {
                if (window.confirm("移除 ntfy token？")) run("token", () => put("/ops/ntfy-token", { token: null }), "token 已移除");
              }}>移除</button>
            )}
          </>
        )}
        {reviewer && <button className="small" onClick={() => run("test", () => post("/ops/notifications/test"), "已排入測試通知，約 15 秒內送出")}>送測試通知</button>}
      </div>

      {notifySettings.length > 0 && (
        <>
          <h4>設定</h4>
          <p className="muted small">修改需要超級管理員並重新輸入驗證碼，記錄在稽核紀錄與設定歷史。</p>
          <SettingsTable items={notifySettings} editable={superAdmin} reload={loadSettings} />
        </>
      )}

      <h4>最近的通知</h4>
      {notes?.items?.length === 0 ? <p className="muted">還沒有通知。</p> : (
        <table>
          <thead><tr><th>時間</th><th>標題</th><th>內容</th><th>狀態</th></tr></thead>
          <tbody>
            {notes?.items?.map((n: any) => (
              <tr key={n.id}>
                <td className="small nowrap">{fmtTime(n.created_at)}</td>
                <td>{n.title}</td>
                <td className="small" style={{ whiteSpace: "pre-wrap" }}>{n.message}</td>
                <td className="small">
                  {n.sent_at ? <span className="ok">已送出</span> : n.gave_up ? <span className="error">未送出</span> : "等待中"}
                  {n.last_error && <div className="muted">{n.last_error}</div>}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </div>
  );
}
