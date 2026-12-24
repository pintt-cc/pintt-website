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

      <Traffic rows={s.traffic ?? []} visitors={s.visitors ?? []} />

      {(s.backfill ?? []).length > 0 && <Backfill rows={s.backfill} totals={s.backfill_totals} stages={s.backfill_stages} />}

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

const PAGE_LABEL: Record<string, string> = {
  home: "首頁", board: "看板", article: "文章", search: "搜尋", boards: "看板列表", about: "關於", memes: "梗圖牆",
  bookmarks: "收藏", account: "帳號", login: "登入／註冊", request: "申請", other: "其他",
  // 2026-12-22 起分出來的（之前算在「其他」；看板的「全部文章」之前也算「其他」，現在併入「看板」）
  thread: "討論串", topic: "話題", topics: "話題列表", period: "年／月／日爆文", category: "看板分類",
};
const PAGE_ORDER = ["home", "board", "article", "thread", "topic", "topics", "memes", "period", "category", "search", "boards", "about", "login", "account", "bookmarks", "request", "other"];

/** 網站流量：頁面統計（只記數字）＋文章頁不重複訪客 */
function Traffic({ rows, visitors }: { rows: [string, string, string, number][]; visitors: [string, number, number][] }) {
  const days = Array.from(new Set([...rows.map((r) => r[0]), ...visitors.map((v) => v[0])])).sort().reverse();
  const get = (day: string, kind: string, key: string) => rows.find((r) => r[0] === day && r[1] === kind && r[2] === key)?.[3] ?? 0;
  const sum = (kind: string, day?: string) => rows.filter((r) => r[1] === kind && (!day || r[0] === day)).reduce((a, r) => a + r[3], 0);
  const top = (kind: string, n: number) => {
    const m = new Map<string, number>();
    rows.filter((r) => r[1] === kind).forEach((r) => m.set(r[2], (m.get(r[2]) ?? 0) + r[3]));
    return [...m.entries()].sort((a, b) => b[1] - a[1]).slice(0, n);
  };
  const pages = PAGE_ORDER.filter((k) => rows.some((r) => r[1] === "page" && r[2] === k));
  const total = sum("page");
  const mobile = top("device", 2).find(([k]) => k === "mobile")?.[1] ?? 0;
  const devices = sum("device");
  return (
    <>
      <h3>網站流量（最近 14 天）</h3>
      {days.length === 0 ? <p className="muted">還沒有資料。</p> : (
        <>
          <table>
            <thead><tr><th>日期</th><th>文章頁訪客</th><th>進站</th>{pages.map((k) => <th key={k}>{PAGE_LABEL[k] ?? k}</th>)}<th>合計</th><th className="muted">機器</th></tr></thead>
            <tbody>
              {days.map((d) => (
                <tr key={d}>
                  <td className="nowrap">{d.slice(5).replace("-", "/")}</td>
                  <td>{visitors.find((v) => v[0] === d)?.[1] ?? ""}</td>
                  <td>{sum("device", d) || ""}</td>
                  {pages.map((k) => <td key={k}>{get(d, "page", k) || ""}</td>)}
                  <td><b>{sum("page", d) || ""}</b></td>
                  <td className="muted">{sum("bot", d) || ""}</td>
                </tr>
              ))}
            </tbody>
          </table>
          <p className="muted small">
            「文章頁訪客」是文章頁瀏覽紀錄的不重複 IP（排除機器）；「進站」是從外部進入本站的次數；各頁面欄是瀏覽次數。
            頁面統計只記數字，不記 IP。{devices > 0 && `進站裝置：手機 ${Math.round((100 * mobile) / devices)}%。`}
          </p>
          <div className="tiles">
            <div className="tile"><div className="label">來源網站（進站）</div>
              {top("ref", 10).map(([k, n]) => <div key={k} className="small">{k === "direct" ? "直接輸入／書籤" : k}：{n}</div>)}
            </div>
            <div className="tile"><div className="label">看板（瀏覽）</div>
              {top("board", 10).map(([k, n]) => <div key={k} className="small">{k}：{n}</div>)}
            </div>
            <div className="tile"><div className="label">合計</div><div className="value">{total.toLocaleString()}</div>
              <div className="muted small">機器 {sum("bot").toLocaleString()}</div></div>
          </div>
        </>
      )}
    </>
  );
}

function BackfillStages({ s }: { s: any }) {
  const f = (n: number) => n.toLocaleString();
  const tier = (i: number) => `已找到 ${f(s.found[i])} 篇，已排入 ${f(s.queued[i])} 篇`;
  const left = ([boards, articles]: number[]) => boards ? `剩 ${f(boards)} 個看板、最多 ${f(articles)} 篇` : "完成";
  return (
    <>
      <p className="muted small">看板 {f(s.boards)} 個，已補完 {f(s.boards_done)} 個。大板的列表只翻一次：{left(s.big)}還沒翻。</p>
      <table>
        <thead><tr><th>階段</th><th>範圍</th><th>進度</th></tr></thead>
        <tbody>
          <tr><td>1</td><td>小板全部</td><td>{left(s.small)}</td></tr>
          <tr><td>2</td><td>大板 50 推以上</td><td>{tier(0)}</td></tr>
          <tr><td>3</td><td>大板 30～49 推</td><td>{tier(1)}</td></tr>
          <tr><td>4</td><td>大板 10～29 推</td><td>{tier(2)}</td></tr>
          <tr><td>5</td><td>大板其餘</td><td>{tier(3)}</td></tr>
          <tr><td>6</td><td>買賣、徵求類看板</td><td>{left(s.last)}</td></tr>
        </tbody>
      </table>
    </>
  );
}

function Backfill({ rows, totals, stages }: { rows: any[]; totals?: any; stages?: any }) {
  const sum = (k: string) => rows.reduce((a, r) => a + (r[k] ?? 0), 0);
  return (
    <>
      <h3>補舊文（讀 pttweb 列表由新往舊；文章從 pttweb 與 PTT 分流抓）</h3>
      <p className="muted small">
        已補 {sum("done").toLocaleString()} 篇 · 待抓 {sum("pending").toLocaleString()} 篇 · 列表已讀 {sum("pages_read").toLocaleString()} 頁。
        {totals && <>來源 pttweb {totals.pttweb.toLocaleString()}、PTT {totals.ptt.toLocaleString()} 篇（PTT 上還在的在爬蟲空閒時從 PTT 抓，推文多的優先；已刪文、已回收的只能從 pttweb 抓）；
        推文不完整 {totals.partial.toLocaleString()} · 已回收（過期）{totals.recycled.toLocaleString()} · 已刪文 {totals.deleted.toLocaleString()}。</>}
        設定在「網站設定 → 補舊文」。看板表格列出進度最多的 30 個。
      </p>
      {stages && <BackfillStages s={stages} />}
      <table>
        <thead><tr><th>看板</th><th>列表進度</th><th>排入</th><th>已補</th><th>待抓</th><th>已不在 PTT</th><th>最後動作</th></tr></thead>
        <tbody>
          {rows.map((r) => {
            // next_page 是 pttweb 的 n（從最舊算起的篇數），每頁 25 篇
            const total = r.pages_read + Math.ceil((r.next_page ?? 0) / 25);
            const pct = r.done_at ? 100 : total > 0 ? Math.floor((r.pages_read / total) * 100) : 0;
            return (
              <tr key={r.board}>
                <td>{r.board}</td>
                <td>{r.done_at ? "已翻完" : r.next_page == null ? "尚未開始" : `${pct}%（剩 ${Math.ceil(r.next_page / 25).toLocaleString()} 頁）`}</td>
                <td>{r.queued.toLocaleString()}</td><td>{r.done.toLocaleString()}</td><td>{r.pending.toLocaleString()}</td><td>{r.gone}</td>
                <td>{fmtTime(r.done_at ?? r.updated_at)}</td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </>
  );
}
