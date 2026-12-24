import { useCallback, useEffect, useRef, useState } from "react";
import Link from "next/link";
import { fmtTime, get, post } from "@/lib/api";
import { can, useMe } from "@/lib/me";

// 社群：每天的貼文素材（手動貼到 Threads／IG／FB）與頻道推播（Telegram／Discord）的狀態。
// 後台不會代發任何貼文：這裡只準備文字和圖，「已發」是你自己的紀錄。
const PLATFORMS: [string, string][] = [["threads", "Threads"], ["instagram", "Instagram"], ["facebook", "Facebook"]];
const KIND: Record<string, string> = { article: "文章", meme: "梗圖", link: "連結" };
const FEED: [string, string][] = [["telegram", "Telegram"], ["discord", "Discord"]];
const STATE: Record<string, string> = { sent: "已送出", retry: "等待重試", failed: "沒送出", dropped: "略過" };

function Item({ it, reviewer, busy, act }: { it: any; reviewer: boolean; busy: boolean; act: (action: string, platform?: string) => void }) {
  const [tab, setTab] = useState("threads");
  const [copied, setCopied] = useState("");
  const text: string | null = it.texts?.[tab] ?? null;
  const copy = async () => {
    if (!text) return;
    try { await navigator.clipboard.writeText(text); setCopied(tab); setTimeout(() => setCopied(""), 1500); }
    catch { window.prompt("瀏覽器不允許自動複製，請手動複製：", text); }
  };
  return (
    <div className="social-item">
      <div className="social-media">
        {it.image?.preview
          // eslint-disable-next-line @next/next/no-img-element
          ? <img src={it.image.preview} alt="" loading="lazy" />
          : <div className="social-noimg muted small">{it.image?.url ? "外部圖片（不在這裡顯示）" : "沒有圖片"}</div>}
        <div className="social-media-actions">
          {it.image?.preview && <a className="button secondary small" href={it.image.preview} download>下載圖片</a>}
          {it.image?.url && <a className="button secondary small" href={it.image.url} target="_blank" rel="noopener noreferrer">開啟圖片</a>}
        </div>
      </div>
      <div className="social-body">
        <p className="social-title">
          <span className="badge">{KIND[it.kind] ?? it.kind}</span>
          {it.board && <span className="badge">{it.board}</span>}
          {it.net_push != null && <span className="badge">{it.kind === "link" ? `合計 ${it.net_push} 推` : `${it.net_push} 推`}</span>}
          {" "}<a href={it.url} target="_blank" rel="noopener noreferrer"><strong>{it.title}</strong></a>
        </p>
        {!it.ready ? (
          <p className={it.error ? "error small" : "muted small"}>
            {it.regenerating ? "文案產生中，約一分鐘…" : it.error ? `文案沒寫成：${it.error}${it.fails >= 3 ? "（已停止重試，可以按「重新產生文案」）" : "（會自動再試）"}` : "文案產生中，約一分鐘…"}
          </p>
        ) : (
          <>
            <div className="filters social-tabs">
              {PLATFORMS.map(([k, l]) => (
                <button key={k} className={tab === k ? "small" : "secondary small"} onClick={() => setTab(k)}>
                  {l}{it.posted?.[k] ? " ✓" : ""}
                </button>
              ))}
            </div>
            <textarea className="social-text" readOnly value={text ?? ""} rows={Math.min(12, Math.max(4, (text ?? "").split("\n").length + 2))} onFocus={(e) => e.currentTarget.select()} />
            <div className="social-actions">
              <button className="small" onClick={copy} disabled={!text}>{copied === tab ? "已複製 ✓" : "複製文案"}</button>
              {reviewer && (it.posted?.[tab]
                ? <button className="secondary small" disabled={busy} onClick={() => act("unposted", tab)}>取消「已發」</button>
                : <button className="secondary small" disabled={busy} onClick={() => act("posted", tab)}>已發到 {PLATFORMS.find((p) => p[0] === tab)?.[1]}</button>)}
              {it.posted?.[tab] && <span className="muted small">{fmtTime(it.posted[tab].at)}{it.posted[tab].by ? ` · ${it.posted[tab].by}` : ""}</span>}
              {tab === "instagram" && <span className="muted small">Instagram 要自己上傳圖片；連結放在個人檔案</span>}
            </div>
          </>
        )}
        {reviewer && (
          <div className="social-actions">
            <button className="secondary small" disabled={busy || it.regenerating || it.regen_left <= 0} onClick={() => act("regenerate")}
                    title="請 AI 重寫這一則的三個文案（每次都會花一點費用）">
              {it.regenerating ? "重新產生中…" : `重新產生文案${it.regen_left <= 2 ? `（剩 ${it.regen_left} 次）` : ""}`}
            </button>
            <button className="secondary small" disabled={busy} onClick={() => act(it.skipped ? "unskip" : "skip")}>{it.skipped ? "取消略過" : "略過"}</button>
          </div>
        )}
      </div>
    </div>
  );
}

function Material() {
  const me = useMe();
  const reviewer = can(me, "reviewer");
  const [day, setDay] = useState<string | null>(null);
  const [data, setData] = useState<any>(null);
  const [err, setErr] = useState("");
  const [msg, setMsg] = useState("");
  const [busy, setBusy] = useState<number | null>(null);
  const [showAll, setShowAll] = useState(false);
  const view = useRef(day);
  view.current = day;
  const load = useCallback(() => {
    const d = view.current;
    get(`/social${d ? `?day=${d}` : ""}`).then((r) => { if (view.current === d) { setData(r); setErr(""); } }).catch((e) => { if (view.current === d) setErr(e.message); });
  }, []);
  useEffect(() => { setData(null); load(); }, [day, load]);
  // 文案產生中的時候每 20 秒看一次
  const waiting = !!data && (data.items.some((i: any) => !i.ready && i.fails < 3 || i.regenerating) || (data.run?.requested_at && !data.run?.finished_at && data.day === data.today));
  useEffect(() => {
    if (!waiting) return;
    const t = setInterval(load, 20000);
    return () => clearInterval(t);
  }, [waiting, load]);

  const act = async (id: number, action: string, platform?: string) => {
    setBusy(id); setMsg("");
    try { await post(`/social/items/${id}`, { action, platform }); load(); }
    catch (e: any) { setErr(e.message); }
    finally { setBusy(null); }
  };
  const generate = async () => {
    setMsg(""); setErr("");
    try { await post("/social/generate"); setMsg("已排入，約一兩分鐘後素材會出現在這裡。"); load(); }
    catch (e: any) { setErr(e.message); }
  };

  if (!data) return err ? <p className="error">{err}</p> : <p className="loading">載入中…</p>;
  const isToday = data.day === data.today;
  const open = data.items.filter((i: any) => !i.skipped && !i.sensitive);
  const confirm = data.items.filter((i: any) => !i.skipped && i.sensitive);
  const skipped = data.items.filter((i: any) => i.skipped);
  return (
    <section>
      <h3>每日素材 <span className="muted small">{data.day}{isToday ? "（今天）" : ""}</span></h3>
      <p className="muted">
        每天挑幾則有「鄉民怎麼說」的爆文，加上當天的梗圖與最熱的連結，AI 寫好三個平台的文案。複製文案、下載圖片，到各平台自己貼；後台不會代發。
        Threads 和 Facebook 的連結帶有來源標記；Instagram 的連結不能點，文案會請讀者到個人檔案。
        開關與每天幾則在 <Link href="/settings/#cat-社群素材">網站設定 → 社群素材</Link>。
      </p>
      {!data.enabled && <p className="error">社群素材還沒開啟。到「網站設定 → 社群素材」開啟後，每天 {data.generate_hour} 點會自動準備。</p>}
      {err && <p className="error">{err}</p>}
      {msg && <p className="ok">{msg}</p>}
      <div className="filters">
        {data.days.slice(0, 14).map((d: any) => (
          <button key={d.day} className={d.day === data.day ? "small" : "secondary small"} onClick={() => setDay(d.day === data.today ? null : d.day)}>
            {d.day.slice(5)} <span className="small">{d.posted > 0 ? `已貼 ${d.posted}` : `${d.items} 則`}</span>
          </button>
        ))}
        {!isToday && <button className="secondary small" onClick={() => setDay(null)}>回到今天</button>}
        {isToday && reviewer && data.enabled && !data.run?.finished_at && (
          <button className="small" onClick={generate} disabled={!!data.run?.requested_at && !data.run?.error}>{data.run?.requested_at && !data.run?.error ? "準備中…" : "現在產生今天的素材"}</button>
        )}
      </div>
      <p className="muted small">
        已發紀錄：{PLATFORMS.map(([k, l]) => `${l} ${data.counts?.[k]?.recent ?? 0} 則（近 30 天）／共 ${data.counts?.[k]?.total ?? 0} 則`).join("　")}
      </p>
      {data.run?.error && <p className="error small">最近一次準備沒有完成：{data.run.error}</p>}
      {data.items.length === 0 && <p className="muted">{isToday ? (data.enabled ? `今天的素材還沒準備（每天 ${data.generate_hour} 點之後自動準備）。` : "沒有素材。") : "這一天沒有素材。"}</p>}
      {open.map((it: any) => <Item key={it.id} it={it} reviewer={reviewer} busy={busy === it.id} act={(a, p) => act(it.id, a, p)} />)}
      {confirm.length > 0 && (
        <details className="social-confirm" open={showAll} onToggle={(e) => setShowAll((e.target as HTMLDetailsElement).open)}>
          <summary><strong>需確認 {confirm.length} 則</strong> <span className="muted small">政治看板，或 AI 覺得敏感（社會案件、涉及個人、訴訟…）。先看過再決定要不要貼</span></summary>
          {confirm.map((it: any) => (
            <div key={it.id}>
              <p className="badge warn">需確認：{it.reason || "敏感內容"}</p>
              <Item it={it} reviewer={reviewer} busy={busy === it.id} act={(a, p) => act(it.id, a, p)} />
            </div>
          ))}
        </details>
      )}
      {skipped.length > 0 && (
        <details className="social-confirm">
          <summary>已略過 {skipped.length} 則</summary>
          {skipped.map((it: any) => <Item key={it.id} it={it} reviewer={reviewer} busy={busy === it.id} act={(a, p) => act(it.id, a, p)} />)}
        </details>
      )}
    </section>
  );
}

function Feed() {
  const me = useMe();
  const reviewer = can(me, "reviewer");
  const [data, setData] = useState<any>(null);
  const [err, setErr] = useState("");
  const [testing, setTesting] = useState("");
  const load = useCallback(() => { get("/feed").then((r) => { setData(r); setErr(""); }).catch((e) => setErr(e.message)); }, []);
  useEffect(() => { load(); }, [load]);
  // 測試訊息送出後等結果
  useEffect(() => {
    if (!testing) return;
    const t = setInterval(load, 5000);
    const stop = setTimeout(() => setTesting(""), 60000);
    return () => { clearInterval(t); clearTimeout(stop); };
  }, [testing, load]);
  useEffect(() => { if (testing && data?.dests?.[testing]?.test?.done_at) setTesting(""); }, [data, testing]);

  const test = async (dest: string) => {
    setErr("");
    try { await post("/feed/test", { dest }); setTesting(dest); load(); }
    catch (e: any) { setErr(e.message); }
  };
  if (!data) return err ? <p className="error">{err}</p> : <p className="loading">載入中…</p>;
  return (
    <section>
      <h3>頻道推播</h3>
      <p className="muted">
        文章上到首頁「即時熱門」第一頁時（不論是不是爆文），自動發一則到 Telegram 頻道與 Discord 頻道；全站 RSS 也是同一批文章。
        每個頻道每小時最多 {data.max_per_hour} 則（保險用，平常不會碰到）。補回的舊文和排除的看板不發；文章下架後會把訊息刪掉。開關、門檻和憑證在 <Link href="/settings/#cat-頻道推播">網站設定 → 頻道推播</Link>。
      </p>
      {err && <p className="error">{err}</p>}
      <table>
        <thead><tr><th>頻道</th><th>狀態</th><th>近 24 小時</th><th>上次送出</th><th>測試</th></tr></thead>
        <tbody>
          {FEED.map(([k, l]) => {
            const d = data.dests[k];
            return (
              <tr key={k}>
                <td><strong>{l}</strong></td>
                <td>
                  {d.enabled ? <span className="badge hot">已開啟</span> : <span className="badge">未開啟</span>}
                  {!d.configured && <span className="badge warn">憑證還沒設定</span>}
                  {d.last_error && <div className="error small">最近的錯誤（{fmtTime(d.last_error.at)}）：{d.last_error.error}</div>}
                </td>
                <td>送出 {d.sent_24h}・略過 {d.dropped_24h}{d.failed_24h > 0 ? `・沒送出 ${d.failed_24h}` : ""}</td>
                <td>{fmtTime(d.last_sent_at)}</td>
                <td>
                  {reviewer && <button className="secondary small" disabled={!d.configured || testing === k} onClick={() => test(k)}>{testing === k ? "送出中…" : "傳送測試訊息"}</button>}
                  {d.test && (
                    <div className={d.test.done_at ? (d.test.ok ? "ok small" : "error small") : "muted small"}>
                      {d.test.done_at ? (d.test.ok ? `測試成功（${fmtTime(d.test.done_at)}）` : `測試失敗：${d.test.error ?? ""}`) : "測試訊息排入中，約 15 秒…"}
                    </div>
                  )}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
      <h4>最近的紀錄</h4>
      {data.recent.length === 0 ? <p className="muted">還沒有紀錄。</p> : (
        <table>
          <thead><tr><th>時間</th><th>頻道</th><th>文章</th><th>推</th><th>結果</th></tr></thead>
          <tbody>
            {data.recent.map((r: any) => (
              <tr key={`${r.article_id}-${r.dest}`}>
                <td className="small">{fmtTime(r.created_at)}</td>
                <td>{FEED.find((f) => f[0] === r.dest)?.[1] ?? r.dest}</td>
                <td><Link href={`/article/?id=${r.article_id}`}>{r.title}</Link> <span className="muted small">{r.board}</span></td>
                <td>{r.net_push}</td>
                <td>
                  {STATE[r.state] ?? r.state}
                  {r.error && <span className="muted small">（{r.error}）</span>}
                  {r.removed_at && <span className="badge">文章下架，訊息已刪</span>}
                  {r.remove_error && <span className="badge warn">訊息刪不掉：{r.remove_error}</span>}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </section>
  );
}

export default function Social() {
  return (
    <div>
      <h2>社群</h2>
      <Material />
      <Feed />
    </div>
  );
}
