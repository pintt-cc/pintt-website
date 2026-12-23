import { useCallback, useEffect, useState } from "react";
import { fmtBytes, fmtTime, get, post, put } from "@/lib/api";
import { can, useMe } from "@/lib/me";

type Status = { ok: boolean | null; detail: any; checked_at: string | null; requested_at: string | null } | null;

function Pill({ st, idle }: { st: Status; idle: string }) {
  if (!st || st.ok === null) return <span className="pill">{st?.detail?.message ?? idle}</span>;
  return <span className={`pill ${st.ok ? "good" : "bad"}`}>{st.ok ? "正常" : "失敗"}</span>;
}

function Choice({ name, value, current, disabled, onPick, title, desc }: {
  name: string; value: boolean; current: boolean; disabled?: boolean; onPick: (v: boolean) => void; title: string; desc: string;
}) {
  return (
    <label className={`choice${current === value ? " on" : ""}${disabled ? " off" : ""}`}>
      <input type="radio" name={name} checked={current === value} disabled={disabled} onChange={() => onPick(value)} />
      <span><strong>{title}</strong><span className="d">{desc}</span></span>
    </label>
  );
}


export default function Storage() {
  const me = useMe();
  const [d, setD] = useState<any>(null);
  const [host, setHost] = useState<any>(null);
  const [err, setErr] = useState("");
  const [msg, setMsg] = useState("");
  const [busy, setBusy] = useState("");
  const [acct, setAcct] = useState("");
  const [bucket, setBucket] = useState("");
  const [offUrl, setOffUrl] = useState("");
  const [offFolder, setOffFolder] = useState("");

  const load = useCallback(() => {
    get("/ops/storage").then((r) => {
      setD(r);
      setAcct((a) => a || r.settings.r2_account_id);
      setBucket((b) => b || r.settings.r2_bucket);
      setOffUrl((u) => u || r.settings.offsite_url);
      setOffFolder((f) => f || r.settings.offsite_folder);
    }).catch((e) => setErr(e.message));
    get("/ops/status").then((r) => setHost(r.host)).catch(() => {});
  }, []);
  useEffect(() => {
    load();
    const t = setInterval(load, 15000);
    return () => clearInterval(t);
  }, [load]);

  const run = async (label: string, f: () => Promise<unknown>, ok: string) => {
    setErr(""); setMsg(""); setBusy(label);
    try { await f(); setMsg(ok); } catch (e: any) { setErr(e.message); } finally { setBusy(""); load(); }
  };
  const setting = (key: string, value: unknown, ok: string) => run(key, () => put(`/settings/${key}`, { value }), ok);
  const secret = (k: string, label: string, exists: boolean) => {
    const t = window.prompt(`貼上 ${label}。存進去之後就看不到內容了${exists ? "（留空按確定＝刪除）" : ""}：`);
    if (t === null || (!t && !exists)) return;
    run(k, () => put(`/ops/secrets/${k}`, { token: t || null }), t ? `${label} 已更新` : `${label} 已刪除`);
  };

  const sup = can(me, "super");
  if (!d) return <div><h2>儲存與備份</h2>{err ? <p className="error">{err}</p> : <p className="muted">載入中…</p>}</div>;
  const s = d.settings;
  const keysOk = !!d.secrets["r2.access_key_id"] && !!d.secrets["r2.secret_access_key"];
  const r2Ready = keysOk && !!s.r2_account_id && !!s.r2_bucket;
  const r2Ok = r2Ready && d.r2?.ok === true;
  const local = d.by_storage.find((b: any) => b.storage === "local") ?? { count: 0, bytes: 0 };
  const remote = d.by_storage.find((b: any) => b.storage === "r2") ?? { count: 0, bytes: 0 };
  const cold = d.by_storage.find((b: any) => b.storage === "offsite") ?? { count: 0, bytes: 0 };
  const totalImgs = local.count + remote.count + cold.count || 1;
  const inTarget = s.images_r2 ? remote.count : local.count;
  const testing = d.r2?.requested_at && (!d.r2.checked_at || d.r2.requested_at > d.r2.checked_at);
  const backingUp = d.backup?.requested_at && (!d.backup.checked_at || d.backup.requested_at > d.backup.checked_at);
  const lastOk = d.backups.find((b: any) => b.finished_at && !b.error);
  const offKeys = !!d.secrets["offsite.username"] && !!d.secrets["offsite.password"];
  const offReady = offKeys && !!s.offsite_url && !!s.offsite_folder;
  const offTested = offReady && d.offsite?.checked_at && d.offsite?.ok === true;
  const offTesting = d.offsite?.requested_at && (!d.offsite.checked_at || d.offsite.requested_at > d.offsite.checked_at);
  const lastOff = d.backups.find((b: any) => b.offsite_at && !b.offsite_deleted_at);

  return (
    <div className="storage">
      <h2>儲存與備份</h2>
      {msg && <p className="ok">{msg}</p>}
      {err && <p className="error">{err}</p>}
      {!sup && <p className="notice">只有超級管理員可以修改這裡的設定。</p>}

      <div className="tiles">
        <div className="tile"><div className="label">本機磁碟剩餘</div><div className="value">{host ? fmtBytes(host.disk_free) : "—"}</div><div className="muted small">{host ? `共 ${fmtBytes(host.disk_total)}` : ""}</div></div>
        <div className="tile"><div className="label">資料庫大小</div><div className="value">{fmtBytes(d.db_bytes)}</div><div className="muted small">一律在本機</div></div>
        <div className="tile"><div className="label">圖片（本機）</div><div className="value">{fmtBytes(local.bytes)}</div><div className="muted small">{local.count.toLocaleString()} 張</div></div>
        <div className="tile"><div className="label">圖片（R2）</div><div className="value">{fmtBytes(remote.bytes)}</div><div className="muted small">{remote.count.toLocaleString()} 張</div></div>
        <div className="tile"><div className="label">圖片（只在冷儲存）</div><div className="value">{fmtBytes(cold.bytes)}</div><div className="muted small">{cold.count.toLocaleString()} 張</div></div>
      </div>

      <section className="panel">
        <header><h3>舊文冷儲存</h3>{d.archive.enabled ? <Pill st={d.archive.ok === null ? null : { ok: d.archive.ok, detail: d.archive.detail, checked_at: null, requested_at: null }} idle="等待第一次搬移" /> : <span className="pill">未開啟</span>}</header>
        <p className="muted small">
          {d.archive.keep_days > 0
            ? `發文超過 ${d.archive.keep_days} 天的一般文章與補回的舊文會搬到冷儲存。`
            : "一般文章保留在伺服器，補回的舊文會搬到冷儲存。"}
          會員要看時排隊取回（要等一下）。開關與天數在「網站設定 → 舊文冷儲存」。
        </p>
        <div className="tiles">
          <div className="tile"><div className="label">冷儲存的舊文</div><div className="value">{d.archive.records.toLocaleString()} 篇</div><div className="muted small">{d.archive.packs.toLocaleString()} 包 · {fmtBytes(d.archive.bytes)} · {d.archive.boards} 個看板</div></div>
          <div className="tile"><div className="label">排隊取回</div><div className="value">{d.archive.waiting}</div><div className="muted small">快取 {d.archive.cached.toLocaleString()} 筆 · {fmtBytes(d.archive.cache_bytes)}</div></div>
          <div className="tile"><div className="label">從冷儲存刪除</div><div className="value">{d.archive.gone_pending} 待處理</div><div className="muted small">已刪除 {d.archive.gone_done}</div></div>
        </div>
        {d.archive.detail?.message && <p className="small muted">{d.archive.detail.message}</p>}
        {sup && (
          <details>
            <summary>從冷儲存刪除一篇舊文（清除申請、法律要求）</summary>
            <p className="muted small">貼上 PTT 或 PinTT 的文章網址。立刻不再提供，冷儲存上的那一份會在處理後重寫刪除（14 天內）。需要重新驗證身分。</p>
            <form onSubmit={(e) => {
              e.preventDefault();
              const f = new FormData(e.currentTarget);
              const url = String(f.get("url") ?? "").trim();
              if (!url || !window.confirm(`確定從冷儲存刪除這篇？\n${url}\n刪除後無法復原。`)) return;
              run("archive-purge", () => post("/ops/storage/archive-purge", { url, note: String(f.get("note") ?? "") || null }), "已排入刪除");
            }}>
              <div className="fields">
                <label>文章網址<input name="url" placeholder="https://www.ptt.cc/bbs/…/M.….html" disabled={!!busy} /></label>
                <label>備註<input name="note" maxLength={200} disabled={!!busy} /></label>
              </div>
              <button type="submit" disabled={!!busy}>刪除</button>
            </form>
          </details>
        )}
      </section>

      <section className="panel">
        <header><h3>Cloudflare R2 連線</h3><Pill st={r2Ready ? d.r2 : null} idle={r2Ready ? "等待測試" : "尚未設定"} /></header>
        <ol className="steps">
          <li className={s.r2_account_id && s.r2_bucket ? "done" : ""}>
            <div className="step-title">帳號 ID 與 bucket</div>
            <div className="fields">
              <label>Account ID<input value={acct} onChange={(e) => setAcct(e.target.value.trim())} placeholder="R2 總覽頁右側的 Account ID（32 碼）" disabled={!sup} /></label>
              <label>Bucket 名稱<input value={bucket} onChange={(e) => setBucket(e.target.value.trim())} placeholder="例如 pintt-mirror" disabled={!sup} /></label>
            </div>
            {sup && (acct !== s.r2_account_id || bucket !== s.r2_bucket) && (
              <button disabled={!!busy} onClick={() => run("r2cfg", async () => {
                if (acct !== s.r2_account_id) await put("/settings/imager.r2.account_id", { value: acct });
                if (bucket !== s.r2_bucket) await put("/settings/imager.r2.bucket", { value: bucket });
              }, "已儲存，1 分鐘內會自動測試連線")}>儲存</button>
            )}
          </li>
          <li className={keysOk ? "done" : ""}>
            <div className="step-title">API 金鑰</div>
            <p className="muted small">R2 → Manage API Tokens → 權限選 Object Read &amp; Write、只限這個 bucket。建立後畫面會列出三串：<b>Token value 不用</b>，只要「S3 用戶端」下的 Access Key ID（32 碼）與 Secret Access Key（64 碼）。金鑰加密存放，存了之後讀不回來。</p>
            {[["r2.access_key_id", "Access Key ID（32 碼）"], ["r2.secret_access_key", "Secret Access Key（64 碼）"]].map(([k, label]) => (
              <div key={k} className="secret-row">
                <span>{label}</span>
                <span className="muted small">{d.secrets[k] ? `已設定 · ${d.secrets[k].updated_by ?? ""} · ${fmtTime(d.secrets[k].updated_at)}` : "未設定"}</span>
                {sup && <button className="secondary small" disabled={!!busy} onClick={() => secret(k, `R2 ${label}`, !!d.secrets[k])}>{d.secrets[k] ? "更換" : "設定"}</button>}
              </div>
            ))}
          </li>
          <li className={r2Ok ? "done" : ""}>
            <div className="step-title">連線測試</div>
            <p className={`small ${d.r2?.ok === false ? "error" : "muted"}`}>
              {r2Ready ? (d.r2?.checked_at ? `${d.r2.detail?.message ?? ""}（${fmtTime(d.r2.checked_at)}${d.r2.detail?.ms ? `，${d.r2.detail.ms} ms` : ""}）` : "等待第一次測試…") : "先完成上面兩步。"}
            </p>
            {r2Ready && <button className="secondary small" disabled={!!busy || testing} onClick={() => run("test", () => post("/ops/storage/r2-test"), "已要求重新測試，1 分鐘內更新")}>{testing ? "測試中…" : "重新測試"}</button>}
          </li>
        </ol>
      </section>

      <section className="panel">
        <header><h3>備份圖片存放位置</h3><span className="pill">{s.images_r2 ? "R2" : "本機"}</span></header>
        <div className="choices">
          <Choice name="img" value={false} current={s.images_r2} disabled={!sup || !!busy} onPick={(v) => setting("imager.r2.enabled", v, "新圖片改存本機")}
            title="本機" desc="存在這台主機的磁碟。磁碟剩餘空間不足時會暫停抓圖。" />
          <Choice name="img" value={true} current={s.images_r2} disabled={!sup || !!busy || !r2Ok} onPick={(v) => setting("imager.r2.enabled", v, "新圖片改存 R2")}
            title="Cloudflare R2" desc={r2Ok ? "存在 R2，不佔本機空間。每月 10 GB 免費，超過每 GB $0.015。" : "要先完成上面的 R2 連線，並測試成功。"} />
        </div>
        <label className="toggle">
          <input type="checkbox" checked={s.images_migrate} disabled={!sup || !!busy} onChange={(e) => setting("imager.r2.migrate_local", e.target.checked, e.target.checked ? "已開啟自動搬移" : "已關閉自動搬移")} />
          <span>自動把既有圖片搬到{s.images_r2 ? " R2" : "本機"}<span className="muted small">（空檔時逐批搬，確認寫入成功才刪原處的檔{s.images_r2 ? "" : `；本機剩不到 ${s.migrate_min_free_gb} GB 時暫停`}）</span></span>
        </label>
        <div className="progress">
          <div className="bar"><span style={{ width: `${(100 * inTarget) / totalImgs}%` }} /></div>
          <span className="small muted">{inTarget.toLocaleString()} / {(local.count + remote.count).toLocaleString()} 張已在{s.images_r2 ? " R2" : "本機"}</span>
        </div>
        <p className="muted small">兩邊的圖都讀得到，切換位置不會讓已存的圖消失。只想用冷儲存（不用 R2）時：選「本機」，並在下面的冷儲存設定本機保留天數。</p>
      </section>

      <section className="panel">
        <header><h3>資料庫備份</h3><Pill st={d.backup} idle="還沒有備份" /></header>
        <p className="muted small">資料庫本體一律在本機（R2 無法直接跑資料庫）；這裡設定的是每天的完整備份。備份檔以 <code>secrets/backup_key</code> 加密，<strong>請把這個檔另外抄一份離線保存</strong>，主機壞掉時才解得開。</p>
        <label className="toggle">
          <input type="checkbox" checked={s.backup_enabled} disabled={!sup || !!busy} onChange={(e) => setting("backup.enabled", e.target.checked, e.target.checked ? "已開啟每日備份" : "已關閉每日備份")} />
          <span>每天自動備份</span>
        </label>
        <div className="choices">
          <Choice name="bk" value={false} current={s.backup_r2} disabled={!sup || !!busy} onPick={(v) => setting("backup.r2", v, "備份改存本機")}
            title="本機" desc="主機磁碟壞掉時備份會一起不見，只適合暫時使用。" />
          <Choice name="bk" value={true} current={s.backup_r2} disabled={!sup || !!busy || !r2Ok} onPick={(v) => setting("backup.r2", v, "備份改存 R2")}
            title="Cloudflare R2（建議）" desc={r2Ok ? "存在 bucket 的 backups/ 底下，跟主機分開。" : "要先完成上面的 R2 連線，並測試成功。"} />
        </div>
        <div className="fields inline">
          <label>每天幾點（台灣時間）
            <select value={s.backup_hour} disabled={!sup || !!busy} onChange={(e) => setting("backup.hour", Number(e.target.value), "已更新備份時間")}>
              {Array.from({ length: 24 }, (_, h) => <option key={h} value={h}>{String(h).padStart(2, "0")}:00</option>)}
            </select>
          </label>
          <label>保留最近幾份
            <select value={s.backup_keep} disabled={!sup || !!busy} onChange={(e) => setting("backup.keep", Number(e.target.value), "已更新保留份數")}>
              {[3, 7, 14, 30, 60, 90].concat([s.backup_keep]).filter((v, i, a) => a.indexOf(v) === i).sort((a, b) => a - b).map((n) => <option key={n} value={n}>{n} 份</option>)}
            </select>
          </label>
          {sup && <button disabled={!!busy || backingUp} onClick={() => run("bk", () => post("/ops/storage/backup-now"), "已排入，30 秒內開始備份")}>{backingUp ? "備份中…" : "立即備份"}</button>}
        </div>
        <p className="small muted">{lastOk ? `最近一次成功：${fmtTime(lastOk.finished_at)}（${lastOk.target === "r2" ? "R2" : "本機"}，${fmtBytes(lastOk.bytes)}）` : "還沒有成功的備份。"}{d.backup?.ok === false && <span className="error"> {d.backup.detail?.message}</span>}</p>
        {d.backups.length > 0 && (
          <table>
            <thead><tr><th>名稱</th><th>位置</th><th>觸發</th><th>時間</th><th>大小</th><th>狀態</th><th>冷儲存</th></tr></thead>
            <tbody>
              {d.backups.slice(0, 10).map((b: any) => (
                <tr key={b.name} className={b.deleted_at ? "muted" : ""}>
                  <td><code>{b.name}</code></td>
                  <td>{b.target === "r2" ? "R2" : "本機"}</td>
                  <td>{b.trigger === "manual" ? "手動" : "排程"}</td>
                  <td className="small nowrap">{fmtTime(b.started_at)}</td>
                  <td>{b.bytes != null ? fmtBytes(b.bytes) : "—"}</td>
                  <td className="small">{b.error ? <span className="error">失敗：{b.error.slice(0, 120)}</span> : !b.finished_at ? "進行中…" : b.deleted_at ? "已刪除（超過保留份數）" : "完成"}</td>
                  <td className="small">{b.offsite_error ? <span className="error" title={b.offsite_error}>失敗</span> : b.offsite_deleted_at ? "已刪除" : b.offsite_at ? "✓" : "—"}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
        <details className="small">
          <summary>怎麼還原</summary>
          <pre className="body">{`# 備份兩種：完整備份（冷儲存，每天）、網站資料（不含文章推文；本機留最新一份＋冷儲存每小時一份）
# 已搬到冷儲存的文章本來就只在冷儲存的 archive/，不在這些備份裡；資料庫還原後就能照常取回
# pg_restore 會覆蓋現有資料，請先確認

# 一、資料庫壞了、硬碟還在：先用本機的網站資料讓網站回來（會員、設定、後台、冷儲存的索引紀錄；沒有近期文章）
docker compose run --rm -T backup decrypt pintt-site-<日期時間> > site.dump
docker compose exec -T db pg_restore -U pintt_owner -d pintt --clean --if-exists < site.dump

# 二、完整還原：冷儲存的最新一份完整備份
docker compose run --rm -T backup decrypt pintt-<日期時間> --offsite > pintt.dump
docker compose exec -T db pg_restore -U pintt_owner -d pintt --clean --if-exists < pintt.dump

# 舊文的索引段遺失或損毀時：重新讀每一包、重寫索引
docker compose run --rm -T backup rebuild-archive-index`}</pre>
        </details>
      </section>

      <section className="panel">
        <header><h3>冷儲存（WebDAV，例如 Koofr）</h3>{s.offsite_enabled ? <Pill st={d.offsite} idle="等待第一次同步" /> : <span className="pill">{offReady ? "未開啟" : "尚未設定"}</span>}</header>
        <p className="muted small">把資料庫備份與備份圖片<strong>在這台主機上先加密</strong>（同一把 <code>backup_key</code>）再上傳，WebDAV 那邊只看得到加密內容與打亂過的檔名。R2 或這台主機出事時，還有一份在別的地方。</p>
        <ol className="steps">
          <li className={s.offsite_url && s.offsite_folder ? "done" : ""}>
            <div className="step-title">WebDAV 網址與資料夾</div>
            <div className="fields">
              <label>WebDAV 網址<input value={offUrl} onChange={(e) => setOffUrl(e.target.value.trim())} placeholder="https://app.koofr.net/dav/Koofr" disabled={!sup} /></label>
              <label>資料夾<input value={offFolder} onChange={(e) => setOffFolder(e.target.value.trim())} placeholder="pintt-backup" disabled={!sup} /></label>
            </div>
            <p className="muted small">Koofr 用預設值即可。Nextcloud：<code>https://&lt;主機&gt;/remote.php/dav/files/&lt;帳號&gt;</code>。</p>
            {sup && (offUrl !== s.offsite_url || offFolder !== s.offsite_folder) && (
              <button disabled={!!busy} onClick={() => run("offcfg", async () => {
                if (offUrl !== s.offsite_url) await put("/settings/offsite.url", { value: offUrl });
                if (offFolder !== s.offsite_folder) await put("/settings/offsite.folder", { value: offFolder });
              }, "已儲存")}>儲存</button>
            )}
          </li>
          <li className={offKeys ? "done" : ""}>
            <div className="step-title">帳號與應用程式密碼</div>
            <p className="muted small">Koofr：網頁版 → 右上角頭像 → <b>Preferences</b> → 左邊 <b>Password</b> → 最下面 <b>App passwords</b>，輸入名稱（例如 pintt）按 Generate，複製產生的密碼（只會顯示一次）。帳號是 Koofr 登入用的 email。<b>登入密碼不能用。</b>加密存放，存了之後讀不回來。</p>
            {[["offsite.username", "帳號（Koofr 是登入 email）"], ["offsite.password", "應用程式密碼"]].map(([k, label]) => (
              <div key={k} className="secret-row">
                <span>{label}</span>
                <span className="muted small">{d.secrets[k] ? `已設定 · ${d.secrets[k].updated_by ?? ""} · ${fmtTime(d.secrets[k].updated_at)}` : "未設定"}</span>
                {sup && <button className="secondary small" disabled={!!busy} onClick={() => secret(k, `WebDAV ${label}`, !!d.secrets[k])}>{d.secrets[k] ? "更換" : "設定"}</button>}
              </div>
            ))}
          </li>
          <li className={offTested ? "done" : ""}>
            <div className="step-title">連線測試</div>
            <p className={`small ${d.offsite?.ok === false ? "error" : "muted"}`}>
              {offReady ? (d.offsite?.checked_at ? `${d.offsite.detail?.message ?? ""}（${fmtTime(d.offsite.checked_at)}${d.offsite.detail?.ms ? `，${d.offsite.detail.ms} ms` : ""}）` : "還沒測試。") : "先完成上面兩步。"}
            </p>
            {offReady && <button className="secondary small" disabled={!!busy || offTesting} onClick={() => run("offtest", () => post("/ops/storage/offsite-test"), "已要求測試，30 秒內更新")}>{offTesting ? "測試中…" : "測試連線"}</button>}
          </li>
          <li className={s.offsite_enabled ? "done" : ""}>
            <div className="step-title">開始使用冷儲存</div>
            <label className="toggle">
              <input type="checkbox" checked={s.offsite_enabled} disabled={!sup || !!busy || (!s.offsite_enabled && !offTested)} onChange={(e) => setting("offsite.enabled", e.target.checked, e.target.checked ? "已開啟冷儲存" : "已關閉冷儲存")} />
              <span>開啟冷儲存{!s.offsite_enabled && !offTested && <span className="muted small">（要先測試連線成功）</span>}</span>
            </label>
            <label className="toggle">
              <input type="checkbox" checked={s.offsite_images} disabled={!sup || !!busy} onChange={(e) => setting("offsite.images", e.target.checked, e.target.checked ? "冷儲存包含圖片" : "冷儲存不含圖片")} />
              <span>包含備份圖片<span className="muted small">（逐張加密上傳；圖片被刪除時冷儲存那份也刪除）</span></span>
            </label>
            <div className="fields inline">
              <label>冷儲存保留最近幾份資料庫備份
                <select value={s.offsite_keep} disabled={!sup || !!busy} onChange={(e) => setting("offsite.keep", Number(e.target.value), "已更新冷儲存保留份數")}>
                  {[3, 7, 14, 30, 60].concat([s.offsite_keep]).filter((v, i, a) => a.indexOf(v) === i).sort((a, b) => a - b).map((n) => <option key={n} value={n}>{n} 份</option>)}
                </select>
              </label>
            </div>
            {s.offsite_enabled && s.offsite_images && (
              <div className="progress">
                <div className="bar"><span style={{ width: `${Math.min(100, (100 * d.offsite_images.count) / totalImgs)}%` }} /></div>
                <span className="small muted">
                  {d.offsite_images.count.toLocaleString()} / {totalImgs.toLocaleString()} 張已備份（{fmtBytes(d.offsite_images.bytes)}）·
                  打包 {d.packs.count.toLocaleString()} 包、{fmtBytes(d.packs.bytes)}
                </span>
              </div>
            )}
            <p className="muted small">圖片逐張加密後約 48 MB 打成一包上傳（不會在雲端硬碟留下上百萬個小檔）；不滿一包的最晚 6 小時內上傳。圖片被刪除後 7 天內會從包裡拿掉。</p>
            <div className="fields inline">
              <label>本機（或 R2）只保留最近
                <select value={s.local_keep_days} disabled={!sup || !!busy} onChange={(e) => setting("imager.local_keep_days", Number(e.target.value), "已更新保留天數")}>
                  {[0, 3, 7, 14, 30, 90].concat([s.local_keep_days]).filter((v, i, a) => a.indexOf(v) === i).sort((a, b) => a - b).map((n) => <option key={n} value={n}>{n === 0 ? "全部保留（不刪）" : `${n} 天`}</option>)}
                </select>
              </label>
            </div>
            <p className="muted small">
              超過天數、而且已經打包上傳的圖，會從本機／R2 刪掉，只留冷儲存。有權限的會員在原圖失效時會看到「正在從冷儲存還原…」，取回後顯示（快取閒置 7 天後清掉）。
              {d.restores && ` 目前：等待取回 ${d.restores.waiting} 張、快取中 ${d.restores.cached} 張${d.restores.failed ? `、失敗 ${d.restores.failed} 張` : ""}。`}
            </p>
            <p className="small muted">{lastOff ? `最近一次冷儲存的資料庫備份：${lastOff.name}（${fmtTime(lastOff.offsite_at)}）` : s.offsite_enabled ? "資料庫備份會在下一次備份時一起上傳（也可以按上面的「立即備份」）。" : ""}</p>
          </li>
        </ol>
        <details className="small">
          <summary>主機整台不見時怎麼還原</summary>
          <pre className="body">{`# 需要：secrets/backup_key（請離線保存）＋ 從 WebDAV 下載回來的資料夾
# 資料夾結構：<資料夾>/db/<備份名稱>/、<資料夾>/archive/、<資料夾>/images/
# 1. 資料庫：解開最新一份完整備份（db/pintt-<日期時間>），pg_restore；之後舊文照常從冷儲存的 archive/ 取回
docker compose run --rm -T -v "$PWD/restore:/restore:ro" backup decrypt-dir /restore/db/<備份名稱> > pintt.dump
docker compose exec -T db pg_restore -U pintt_owner -d pintt --clean --if-exists < pintt.dump
#    舊文也可以不靠資料庫全部解開（每篇一行 JSON）
docker compose run --rm -T -v "$PWD/restore:/restore:ro" backup decrypt-archive /restore/archive/packs > articles.jsonl
# 2. 圖片：解開後依原本的路徑放好，之後可放回圖片 volume 或上傳到 R2
docker compose run --rm -v "$PWD/restore:/restore" backup decrypt-images /restore/images /restore/images-plain`}</pre>
        </details>
      </section>

    </div>
  );
}
