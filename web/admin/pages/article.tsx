import { useRouter } from "next/router";
import { useCallback, useEffect, useState } from "react";
import MaskUserDialog from "@/components/MaskUserDialog";
import RuleTable from "@/components/RuleTable";
import { fmtTime, get, listBackHref, post, STATE_LABEL } from "@/lib/api";
import { can, useMe } from "@/lib/me";

const LATEST = "latest";

/** 瀏覽紀錄（公開站文章頁）：審核員以上可看統計與雜湊；超級管理員可解密 IP（寫稽核紀錄） */
function Pageviews({ id, canIps }: { id: number; canIps: boolean }) {
  const [pv, setPv] = useState<any>(null);
  const [err, setErr] = useState("");
  const load = (ips: boolean) => get(`/articles/${id}/pageviews${ips ? "?ips=1" : ""}`).then(setPv).catch((e) => setErr(e.message));
  if (err) return <p className="error">{err}</p>;
  if (!pv) return <button className="secondary small" onClick={() => load(false)}>載入瀏覽紀錄</button>;
  const max = Math.max(1, ...pv.days.map((d: any) => d.views));
  return (
    <>
      <p>共 <strong>{pv.total}</strong> 次瀏覽、<strong>{pv.visitors}</strong> 個不同訪客
        {pv.first_at && <span className="muted small">（{fmtTime(pv.first_at)} ～ {fmtTime(pv.last_at)}）</span>}</p>
      {pv.days.length > 0 && (
        <table>
          <thead><tr><th>日期</th><th>瀏覽</th><th>訪客</th><th></th></tr></thead>
          <tbody>
            {pv.days.map((d: any) => (
              <tr key={d.day}><td className="nowrap">{d.day}</td><td>{d.views}</td><td>{d.visitors}</td>
                <td style={{ width: "50%" }}><span style={{ display: "block", height: 8, borderRadius: 4, background: "var(--accent, #3b4ab8)", width: `${(100 * d.views) / max}%` }} /></td></tr>
            ))}
          </tbody>
        </table>
      )}
      <h4>最近 {pv.recent.length} 筆{!pv.ips_shown && canIps && <button className="secondary small" style={{ marginLeft: 8 }} onClick={() => { if (window.confirm("解密顯示 IP？這個動作會寫入稽核紀錄。")) load(true); }}>顯示 IP</button>}</h4>
      <table>
        <thead><tr><th>時間</th><th>{pv.ips_shown ? "IP" : "訪客（雜湊）"}</th><th>瀏覽器</th></tr></thead>
        <tbody>
          {pv.recent.map((r: any, i: number) => (
            <tr key={i}><td className="nowrap small">{fmtTime(r.at)}</td><td className="small"><code>{pv.ips_shown ? r.ip ?? "—" : r.visitor ?? "—"}</code></td>
              <td className="small break">{r.user_agent ?? ""}</td></tr>
          ))}
        </tbody>
      </table>
      <p className="muted small">瀏覽紀錄只用於自保與防止濫用，保留天數見網站設定 privacy.pageview_retention_days。</p>
    </>
  );
}

export default function Article() {
  const router = useRouter();
  const me = useMe();
  const id = Number(router.query.id);
  const [a, setA] = useState<any>(null);
  const [err, setErr] = useState("");
  const [at, setAt] = useState<string>(LATEST);
  const [snap, setSnap] = useState<any>(null);
  const [showGone, setShowGone] = useState(false);
  const [maskUser, setMaskUser] = useState<string | null | undefined>(undefined);
  const [back, setBack] = useState("/articles/");

  useEffect(() => setBack(listBackHref()), []);

  const load = useCallback(() => {
    if (!id) return;
    get(`/articles/${id}`).then(setA).catch((e) => setErr(e.message));
  }, [id]);
  useEffect(load, [load]);

  const loadSnap = useCallback(() => {
    if (!id || at === LATEST) { setSnap(null); return; }
    get(`/articles/${id}/snapshot?at=${encodeURIComponent(at)}`).then(setSnap).catch((e) => setErr(e.message));
  }, [id, at]);
  useEffect(loadSnap, [loadSnap]);

  const reload = () => { load(); loadSnap(); };
  const act = async (f: () => Promise<unknown>) => {
    setErr("");
    try {
      await f();
      reload();
    } catch (e: any) {
      setErr(e.message);
    }
  };
  const note = (q: string) => window.prompt(q + "（附註，可留空）") ?? null;

  if (!id) return null;
  if (!a) return err ? <p className="error">{err}</p> : <p className="loading">載入中…</p>;

  const reviewer = can(me, "reviewer");
  const snaps: any[] = [...a.snapshots].reverse(); // 新到舊
  const idx = at === LATEST ? -1 : snaps.findIndex((s) => s.taken_at === at);
  const go = (i: number) => setAt(i < 0 ? LATEST : snaps[i].taken_at);
  const viewing = at === LATEST ? null : snap;
  const body = at === LATEST ? a.body : snap?.body;
  const pushes: any[] = at === LATEST ? a.pushes.filter((p: any) => showGone || p.still_present) : snap?.pushes ?? [];
  const masked: any[] = a.pushes.filter((p: any) => p.masked_at);
  const watching = ["watching", "public"].includes(a.state);

  return (
    <div>
      <p><a href={back}>← 回文章列表</a></p>
      <h2>{a.title ?? a.index_title} {a.hot_at && <span className="badge hot">爆</span>}</h2>
      <dl className="meta">
        <dt>看板</dt><dd>{a.board}</dd>
        <dt>作者</dt><dd>{a.author ?? a.index_author}</dd>
        <dt>原文</dt><dd><a href={a.source_url} target="_blank" rel="noopener noreferrer nofollow">{a.ptt_id}</a></dd>
        <dt>狀態</dt><dd>{STATE_LABEL[a.state] ?? a.state}{a.state_before_takedown && `（撤下前：${STATE_LABEL[a.state_before_takedown]}）`}</dd>
        <dt>發文</dt><dd>{fmtTime(a.posted_ts)}</dd>
        <dt>第一次抓到</dt><dd>{fmtTime(a.first_seen_at)}</dd>
        <dt>觀察</dt>
        <dd>
          {a.watch_level && <span className="badge">等級 {a.watch_level}／5</span>} 已複查 {a.checks_done} 次 ·{" "}
          {a.watch_stopped_at
            ? <span className="warn-text">已手動停止（{a.watch_stopped_by ?? ""}，{fmtTime(a.watch_stopped_at)}）</span>
            : a.next_check_at ? `下次 ${fmtTime(a.next_check_at)}` : "已結束"}
        </dd>
        <dt>公開</dt><dd>{fmtTime(a.published_at)}{a.public_hidden && "（後台設為不公開）"}</dd>
        <dt>淨推文數</dt><dd>{a.net_push}{a.hot_at && ` · ${fmtTime(a.hot_at)} 爆`}</dd>
        {a.ptt_deleted_at && <><dt>PTT 刪除</dt><dd>{fmtTime(a.ptt_deleted_at)}（{({ self: "作者自刪", moderator: `板主刪除：${a.ptt_delete_detail ?? ""}`, expired: "過期（看板文章數上限）", vanished: "原因不明" } as Record<string, string>)[a.ptt_delete_reason] ?? "查詢中"}）</dd></>}
        {a.purged_at && <><dt>永久清除</dt><dd>{fmtTime(a.purged_at)}</dd></>}
      </dl>

      {reviewer && a.state !== "purged" && (
        <div className="actions">
          {watching && !a.watch_stopped_at && (
            <button className="secondary" onClick={() => {
              const n = note(a.state === "watching"
                ? "停止觀察？之後不再記錄這篇的任何變化（爆文照樣公開展示）"
                : "停止觀察？之後不再抓這篇的新推文與修改");
              if (n !== null) act(() => post(`/articles/${id}/watch`, { stopped: true, note: n || null }));
            }}>停止觀察</button>
          )}
          {a.watch_stopped_at && (
            <button className="secondary" onClick={() => { const n = note("恢復觀察？會立刻複查一次"); if (n !== null) act(() => post(`/articles/${id}/watch`, { stopped: false, note: n || null })); }}>恢復觀察</button>
          )}
          {["watching", "public", "deleted"].includes(a.state) && (
            <button className="danger" onClick={() => { const n = note("撤下這篇文章？"); if (n !== null) act(() => post(`/articles/${id}/takedown`, { note: n || null })); }}>撤下</button>
          )}
          {a.state === "taken_down" && (
            <button onClick={() => { const n = note("恢復這篇文章？"); if (n !== null) act(() => post(`/articles/${id}/restore`, { note: n || null })); }}>恢復</button>
          )}
          <button className="secondary" onClick={() => { const n = note(a.public_hidden ? "放回公開層？" : "從公開層撤下（會員仍搜得到）？"); if (n !== null) act(() => post(`/articles/${id}/public-hidden`, { hidden: !a.public_hidden, note: n || null })); }}>
            {a.public_hidden ? "允許公開" : "不公開"}
          </button>
          {can(me, "super") && (
            <button className="danger" onClick={() => {
              const c = window.prompt(`永久清除會刪掉內容、所有快照與推文，無法復原。\n請輸入文章代碼 ${a.ptt_id} 確認：`);
              if (c) { const n = note("清除原因"); act(() => post(`/articles/${id}/purge`, { confirm_ptt_id: c, note: n || null })); }
            }}>永久清除</button>
          )}
        </div>
      )}
      {err && <p className="error">{err}</p>}

      <div className="snapbar">
        <strong>快照</strong>
        <select value={at} onChange={(e) => setAt(e.target.value)}>
          <option value={LATEST}>最新（{fmtTime(a.last_fetched_at)}）</option>
          {snaps.map((s, i) => (
            <option key={s.taken_at} value={s.taken_at}>
              {snaps.length - i}. {fmtTime(s.taken_at)}
              {i === snaps.length - 1 ? " · 第一次擷取" : ""}
              {s.body_changed ? " · 內文修改" : ""}
              {s.pushes_added ? ` · +${s.pushes_added} 推文` : ""}
              {s.pushes_removed ? ` · −${s.pushes_removed} 推文` : ""}
              {s.estimated ? " · 推算" : ""}
            </option>
          ))}
        </select>
        <button className="secondary small" disabled={idx >= snaps.length - 1} onClick={() => go(idx + 1)}>← 較舊</button>
        <button className="secondary small" disabled={idx < 0} onClick={() => go(idx - 1)}>較新 →</button>
        <span className="muted small">共 {snaps.length} 個（只在有變化時記錄）</span>
      </div>
      {viewing && (
        <p className="muted small">
          {fmtTime(viewing.taken_at)} 的樣子：內文第 {viewing.body_seq + 1} 版{viewing.body_changed && "（這次有修改）"}，
          推文 {viewing.pushes.length} 則{viewing.pushes_added > 0 && `，新增 ${viewing.pushes_added} 則（標示 ＋）`}
          {viewing.pushes_removed > 0 && `，消失 ${viewing.pushes_removed} 則`}。
          遮蔽狀態一律以目前為準。{viewing.estimated && "這個時間點是從舊資料推算的。"}
        </p>
      )}

      <h3>內文{at === LATEST ? "（最新版，含 IP）" : ""}</h3>
      <pre className={"body" + (at === LATEST ? "" : " old")}>{body ?? (at === LATEST ? "（無內容）" : "載入中…")}</pre>

      <h3>推文（{pushes.length}）</h3>
      {at === LATEST && (
        <label className="check"><input type="checkbox" checked={showGone} onChange={(e) => setShowGone(e.target.checked)} />也顯示已從 PTT 消失的推文（共 {a.pushes.length} 則）</label>
      )}
      <table className="pushes">
        <thead><tr><th>#</th><th></th><th>ID</th><th>內容</th><th>時間</th><th>IP</th><th>狀態</th>{reviewer && <th></th>}</tr></thead>
        <tbody>
          {pushes.map((p: any, i: number) => (
            <tr key={p.push_hash + p.occurrence} className={(p.masked_at ? "masked " : "") + (at === LATEST && !p.still_present ? "gone " : "") + (p.new_in_snapshot ? "new" : "")}>
              <td>{p.new_in_snapshot ? "＋" : ""}{i + 1}</td><td>{p.tag}</td><td>{p.user_id}</td><td>{p.content}</td>
              <td className="nowrap">{p.time_text}</td><td className="nowrap">{p.ip ?? ""}</td>
              <td className="small">
                {at === LATEST && !p.still_present && "已消失 "}
                {p.masked_at && `已遮蔽${p.mask_rule_id ? "（使用者規則）" : ""}（${p.masked_by ?? ""}${p.mask_note ? "：" + p.mask_note : ""}）`}
              </td>
              {reviewer && (
                <td className="nowrap">
                  <button className="link" onClick={() => {
                    const n = p.masked_at ? "" : note("遮蔽這則推文？");
                    if (n !== null) act(() => post(`/articles/${id}/pushes/mask`, { push_hash: p.push_hash, occurrence: p.occurrence, masked: !p.masked_at, note: n || null }));
                  }}>{p.masked_at ? "取消遮蔽" : "遮蔽"}</button>
                  <button className="link" onClick={() => setMaskUser(p.user_id)}>遮蔽此人</button>
                </td>
              )}
            </tr>
          ))}
        </tbody>
      </table>

      <h3>遮蔽列表</h3>
      <h4>使用者規則</h4>
      <p className="muted small">本篇的規則，以及在本篇有推文的人的全站規則。規則存在期間，之後新抓到的推文也會自動遮蔽。</p>
      {reviewer && <div className="row"><button className="secondary small" onClick={() => setMaskUser(null)}>＋ 依 PTT ID 遮蔽</button></div>}
      <RuleTable rules={a.mask_rules} canEdit={reviewer} onChanged={reload} onError={setErr} />
      <h4>被遮蔽的推文（{masked.length}）</h4>
      {masked.length === 0 ? <p className="muted">沒有。</p> : (
        <table className="pushes">
          <thead><tr><th>ID</th><th>內容</th><th>來源</th><th>時間</th></tr></thead>
          <tbody>
            {masked.map((p: any) => (
              <tr key={p.push_hash + p.occurrence} className="masked">
                <td>{p.user_id}</td><td>{p.content}</td>
                <td className="small">{p.mask_rule_id ? "使用者規則" : "單則"}{p.mask_note ? `：${p.mask_note}` : ""}</td>
                <td className="small nowrap">{p.masked_by ?? ""} {fmtTime(p.masked_at)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}

      <h3>圖片（{a.images.length}）</h3>
      <table>
        <thead><tr><th>網址</th><th>版本</th><th>狀態</th><th>格式</th><th>尺寸</th></tr></thead>
        <tbody>
          {a.images.map((i: any) => (
            <tr key={i.url + i.variant}>
              <td className="break"><a href={i.url} target="_blank" rel="noopener noreferrer nofollow">{i.url}</a></td>
              <td>{i.variant === "hq" ? "高畫質" : "一般"}</td><td>{i.status}</td><td>{i.mime ?? ""}</td>
              <td>{i.width ? `${i.width}×${i.height}` : ""}</td>
            </tr>
          ))}
        </tbody>
      </table>

      {can(me, "reviewer") && (
        <>
          <h3>瀏覽紀錄</h3>
          <Pageviews id={id} canIps={can(me, "super")} />
        </>
      )}

      {maskUser !== undefined && (
        <MaskUserDialog
          userId={maskUser ?? undefined}
          articleId={id}
          onClose={() => setMaskUser(undefined)}
          onDone={(n) => { setMaskUser(undefined); window.alert(`已遮蔽 ${n} 則推文`); reload(); }}
        />
      )}
    </div>
  );
}
