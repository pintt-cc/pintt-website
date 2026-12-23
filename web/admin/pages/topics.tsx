import { useCallback, useEffect, useRef, useState } from "react";
import { fmtTime, get, post } from "@/lib/api";
import { shownFor, useLatest } from "@/lib/latest";
import { can, useMe } from "@/lib/me";

// Claude 標註的話題字典：Haiku 逐篇標註 → Opus 審核（啟用／合併／拒絕）→ 這裡可以推翻。
// 管理員處理過的話題會鎖定，審核模型不再更動。
const KIND: Record<string, string> = { person: "人名", name: "名稱", event: "事件", place: "地點", thing: "物品" };
const STATUS: [string, string][] = [["pending", "待審"], ["active", "已啟用"], ["rejected", "已拒絕"], ["merged", "已合併"]];
const PURPOSE: Record<string, string> = { tag: "逐篇標註", review: "話題審核", quality: "品質抽查", trial: "試跑", digest: "推文重點" };
// 批次的狀態：卡住＝結果一直拿不到可用的內容；逾時＝送出超過兩天還沒匯入。這兩種要人處理，其餘是正常流程
const batchState = (b: any): [string, string] =>
  b.status === "abandoned" ? ["已結案（人工）", "muted"]
  : b.status === "partial" ? ["已匯入（部分）", ""]
  : b.imported_at ? ["已匯入", "muted"]
  : b.status === "stuck" ? ["卡住，需要處理", "error"]
  : b.can_abandon ? ["逾時未匯入，需要處理", "error"]
  : b.import_fails > 0 ? [`結果不完整，自動重試中（${b.import_fails} 次）`, ""]
  : ["處理中", ""];

const usd = (n: number) => `US$${n.toFixed(n < 1 ? 3 : 2)}`;
const who = (s?: string | null) => (!s ? "" : s.startsWith("admin:") ? s.slice(6) : s.startsWith("claude:") ? s.slice(7) : s);

export default function Topics() {
  const me = useMe();
  const reviewer = can(me, "reviewer");
  const [ov, setOv] = useState<any>(null);
  const [status, setStatus] = useState("pending");
  const [q, setQ] = useState("");
  const [offset, setOffset] = useState(0);
  // 列表和它的查詢條件綁在一起（見 requests.tsx）；applied = 已經送出的搜尋字（輸入框裡還在打的不算）
  const [list, setList] = useState<{ key: string; items: any[] } | null>(null);
  const [applied, setApplied] = useState("");
  const [tick, setTick] = useState(0);
  const [err, setErr] = useState("");
  const [busy, setBusy] = useState<number | null>(null);
  const [closing, setClosing] = useState<string | null>(null);
  const [batchErr, setBatchErr] = useState("");

  const begin = useLatest();
  // 目前的篩選、頁次與搜尋字。load 一律讀這裡（見 requests.tsx 同樣的做法）；比較晚回來的舊要求丟掉
  const view = useRef({ status, offset, q: applied });
  view.current = { status, offset, q: applied };
  const load = useCallback(() => {
    const { status, offset, q } = view.current;
    const p = new URLSearchParams({ status, offset: String(offset) });
    if (q.trim()) p.set("q", q.trim());
    const key = `${status}@${offset}@${q}`;
    const fresh = begin();
    get(`/seo/topics?${p}`)
      .then((r) => { if (fresh()) { setList({ key, items: r.items }); setErr(""); } })
      .catch((e) => { if (fresh()) { setList(null); setErr(e.message); } });
  }, [begin]);
  useEffect(() => { setErr(""); load(); }, [status, offset, applied, tick, load]);
  const items = shownFor(list, `${status}@${offset}@${applied}`);
  const loadOv = useCallback(() => get("/seo/overview").then(setOv).catch((e) => setErr(e.message)), []);
  useEffect(() => { loadOv(); }, [loadOv]);

  const abandon = async (b: any) => {
    const ok = window.confirm(
      `結案批次 ${b.id}（${PURPOSE[b.kind] ?? b.kind}，${b.requests} 筆）？\n\n` +
      `・以預留的估計費用 ${usd(b.reserved)} 入帳，不再等這一批的結果。\n` +
      `・這一批的內容之後會自動再送一次（再付一次費用）。\n・結案後不能復原。`,
    );
    if (!ok) return;
    setClosing(b.id); setBatchErr("");
    try { await post(`/seo/batches/${encodeURIComponent(b.id)}/abandon`, {}); }
    catch (e: any) { setBatchErr(e.message); }
    finally { setClosing(null); loadOv(); }
  };

  const act = async (t: any, action: string) => {
    let body: any = { action };
    if (action === "rename") {
      const name = window.prompt(`「${t.name}」改名為：`, t.name);
      if (!name || name === t.name) return;
      body.name = name;
    } else if (action === "merge") {
      const into = window.prompt(`把「${t.name}」合併到哪個話題？（輸入話題名稱或別名）`);
      if (!into) return;
      body.into = into;
    } else if (action === "reject") {
      const note = window.prompt(`拒絕「${t.name}」的原因（可留空）`, "");
      if (note === null) return;
      body.note = note || null;
    }
    setBusy(t.id);
    try { await post(`/seo/topics/${t.id}/decide`, body); load(); }
    catch (e: any) { setErr(e.message); }
    finally { setBusy(null); }
  };

  const spent = ov?.month?.reduce((s: number, m: any) => s + m.cost, 0) ?? 0;
  const count = (st: string) => ov?.counts?.find((c: any) => c.status === st)?.n ?? 0;
  const open: any[] = (ov?.batches ?? []).filter((b: any) => !b.imported_at);
  const needs = open.filter((b: any) => b.can_abandon);

  return (
    <div>
      <h2>話題</h2>
      <p className="muted small">
        公開文章由 Claude Haiku 標註人名、名稱、事件、地點、物品；新話題達到門檻後由審核模型（Opus）決定啟用、合併或拒絕。
        你在這裡做的決定會鎖定，審核模型不再更動。開關、模型、門檻和每月費用上限在「網站設定 → SEO」。
      </p>
      {ov && (
        <div className="tiles" style={{ marginBottom: 16 }}>
          <div className="tile"><div className="label">已標註文章</div><div className="value">{ov.tagged}</div>{ov.failed > 0 && <div className="small muted">失敗 {ov.failed}（隔天自動重試）</div>}</div>
          <div className="tile"><div className="label">已啟用話題</div><div className="value">{count("active")}</div></div>
          <div className="tile"><div className="label">待審話題</div><div className="value">{count("pending")}</div><div className="small muted">文章數達門檻才送審</div></div>
          <div className="tile"><div className="label">本月費用（估算）</div><div className="value">{usd(spent)}</div></div>
          <div className="tile"><div className="label">SEO 批次</div><div className="value small">{open.length === 0 ? "無進行中" : `處理中 ${open.length - needs.length} 批`}</div>{needs.length > 0 && <div className="small error">{needs.length} 批需要處理（見下方）</div>}</div>
        </div>
      )}
      {ov?.month?.length > 0 && (
        <table style={{ marginBottom: 16 }}>
          <thead><tr><th>本月用途</th><th>請求</th><th>輸入 token</th><th>輸出 token</th><th>費用</th></tr></thead>
          <tbody>
            {ov.month.map((m: any) => (
              <tr key={m.purpose}><td>{PURPOSE[m.purpose] ?? m.purpose}</td><td>{m.requests}</td><td>{m.input.toLocaleString()}</td><td>{m.output.toLocaleString()}</td><td>{usd(m.cost)}</td></tr>
            ))}
          </tbody>
        </table>
      )}

      {ov?.batches?.length > 0 && (
        <>
          <h3>SEO 批次</h3>
          {needs.length > 0 && (
            <p className="small">
              <strong className="error">有 {needs.length} 批需要處理。</strong>
              卡住的批次在 Anthropic 已經跑完，但結果一直拿不到可用的內容；系統每一輪仍會再下載一次，拿到就自動匯入。
              在結案之前，同一種工作不會再送新批次，預留的費用也不會釋放。確定等不到時按「結案」：以預留的估計費用入帳，這一批的內容之後會自動再送一次。
              {!can(me, "super") && " 結案需要最高管理員權限。"}
            </p>
          )}
          {batchErr && <p className="error">{batchErr}</p>}
          <table style={{ marginBottom: 16 }}>
            <thead><tr><th>送出時間</th><th>用途</th><th>筆數</th><th>狀態</th><th>預留費用</th><th></th></tr></thead>
            <tbody>
              {ov.batches.map((b: any) => {
                const [label, cls] = batchState(b);
                return (
                  <tr key={b.id}>
                    <td className="nowrap small">{fmtTime(b.created_at)}<div className="muted">{b.id}</div></td>
                    <td className="nowrap">{PURPOSE[b.kind] ?? b.kind}</td>
                    <td>{b.requests}</td>
                    <td className="small">
                      <span className={cls}>{label}</span>
                      {b.imported_at && <span className="muted"> · {fmtTime(b.imported_at)}{b.closed_by ? ` · ${who(b.closed_by)}` : ""}</span>}
                      {!b.imported_at && b.import_error && <div className="muted break">最近一次：{b.import_error}（已試 {b.import_fails} 次）</div>}
                    </td>
                    <td className="nowrap">{b.imported_at ? "" : usd(b.reserved)}</td>
                    <td className="nowrap">
                      {b.can_abandon && can(me, "super") && <button className="small danger" disabled={closing !== null} onClick={() => abandon(b)}>結案</button>}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </>
      )}

      <div className="filters">
        {STATUS.map(([k, v]) => (
          <button key={k} className={status === k ? "" : "secondary"} onClick={() => { setStatus(k); setOffset(0); }}>{v}{ov ? ` ${count(k)}` : ""}</button>
        ))}
      </div>
      <form className="filters" onSubmit={(e) => { e.preventDefault(); setApplied(q); setOffset(0); setTick((t) => t + 1); }}>
        <input placeholder="搜尋名稱或別名" value={q} onChange={(e) => setQ(e.target.value)} />
        <button>搜尋</button>
      </form>
      {err && <p className="error">{err}</p>}
      <table>
        <thead><tr><th>話題</th><th>類別</th><th>文章</th><th>別名</th><th>決定</th>{reviewer && <th></th>}</tr></thead>
        <tbody>
          {items === null && !err && <tr><td colSpan={reviewer ? 6 : 5} className="loading">載入中…</td></tr>}
          {(items ?? []).map((t) => (
            <tr key={t.id}>
              <td>
                {status === "active" ? <a href={`https://pintt.cc/topic/${encodeURIComponent(t.name)}`} target="_blank" rel="noreferrer">{t.name}</a> : t.name}
                {t.locked && <span className="badge" title="管理員處理過，審核模型不再更動">鎖定</span>}
                {t.merged_name && <div className="small muted">→ {t.merged_name}</div>}
              </td>
              <td className="nowrap">{KIND[t.kind] ?? t.kind}</td>
              <td>{t.n}</td>
              <td className="small break">{t.aliases.join("、")}</td>
              <td className="small">
                {t.decided_by && <div className="nowrap">{who(t.decided_by)} · {fmtTime(t.decided_at)}</div>}
                {t.note && <div className="muted">{t.note}</div>}
              </td>
              {reviewer && (
                <td className="nowrap">
                  {status !== "merged" && (
                    <>
                      {status !== "active" && <button className="small" disabled={busy === t.id} onClick={() => act(t, "accept")}>啟用</button>}{" "}
                      {status !== "rejected" && <button className="small danger" disabled={busy === t.id} onClick={() => act(t, "reject")}>拒絕</button>}{" "}
                      <button className="small secondary" disabled={busy === t.id} onClick={() => act(t, "merge")}>合併到…</button>{" "}
                      <button className="small secondary" disabled={busy === t.id} onClick={() => act(t, "rename")}>改名</button>
                      {status !== "pending" && <>{" "}<button className="small secondary" disabled={busy === t.id} onClick={() => act(t, "pending")}>退回待審</button></>}
                    </>
                  )}
                </td>
              )}
            </tr>
          ))}
          {items?.length === 0 && <tr><td colSpan={reviewer ? 6 : 5} className="muted">沒有話題</td></tr>}
        </tbody>
      </table>
      <div className="actions">
        {offset > 0 && <button className="secondary" onClick={() => setOffset(Math.max(0, offset - 100))}>上一頁</button>}
        {items?.length === 100 && <button className="secondary" onClick={() => setOffset(offset + 100)}>下一頁</button>}
      </div>

      <h3 style={{ marginTop: 28 }}>每週品質抽查</h3>
      {!ov?.quality ? (
        <p className="muted small">還沒有抽查紀錄。開啟自動標註後，每週會由審核模型抽 30 篇近期標註評分。</p>
      ) : (
        <>
          <p className="small">{fmtTime(ov.quality.run_at)} · 抽查 {ov.quality.n} 篇 · 平均 <strong>{ov.quality.avg.toFixed(2)}</strong> / 5（5 完全正確、4 小瑕疵、3 有漏標或多標）。3 分以下的文章會自動改用審核模型建議的話題。</p>
          {ov.quality.low.length > 0 && (
            <table>
              <thead><tr><th>文章</th><th>分數</th><th>Haiku 標註</th><th>問題</th><th>建議</th></tr></thead>
              <tbody>
                {ov.quality.low.map((x: any) => (
                  <tr key={x.article_id}>
                    <td className="small"><a href={`https://pintt.cc/a/${x.board}/${x.ptt_id}`} target="_blank" rel="noreferrer">{x.title ?? x.ptt_id}</a><div className="muted">{x.board}</div></td>
                    <td>{x.score}</td>
                    <td className="small">{(x.result?.entities ?? []).map((e: any) => e.name).join("、")}</td>
                    <td className="small break">{x.problems}</td>
                    <td className="small">{(x.suggested ?? []).map((e: any) => e.name).join("、")}{x.applied && <div className="muted">已自動改用建議</div>}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </>
      )}
    </div>
  );
}
