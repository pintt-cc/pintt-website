// 我的收藏：文章、梗圖、連結。不用登入：沒登入時清單存在這個瀏覽器，登入後存在帳戶（多裝置同步）。
// 沒登入的清單只有編號，標題與縮圖向 /api/app/bookmarks 查（只回目前公開看得到的）；會員收藏的連結也是。
import Link from "next/link";
import { useRouter } from "next/router";
import { useEffect, useState } from "react";
import Simple from "@/components/Simple";
import { bookmarkMode, type Kind, localBookmarks, removeBookmark } from "@/lib/bookmarks";
import { m } from "@/lib/member";
import { articleHref, fmtTime, hostOf, linkHref, memeHref, num, titleOf } from "@/lib/format";
import type { SharedLink } from "@/lib/types";

type Bm = { id: number; saved_at: string; available: boolean; board: string | null; board_title: string | null; ptt_id: string | null; title: string | null; posted_ts: string | null; net: number | null };
type MemeBm = { id: number; page: number; saved_at: string; available: boolean; title: string | null; text: string | null; description: string | null; thumb: string | null; url: string | null };
type LinkBm = { id: number; saved_at: string; available: boolean; link?: SharedLink };
type Mode = "member" | "local";
type Saved = { id: number; saved_at: string };

/** 一批編號目前公開看得到的內容 */
async function resolve<T>(kind: Kind, saved: Saved[]): Promise<T[]> {
  if (saved.length === 0) return [];
  const out: any[] = [];
  // 一次最多 500 個
  for (let i = 0; i < saved.length; i += 500) {
    const part = saved.slice(i, i + 500);
    const r = await fetch("/api/app/bookmarks", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ [kind]: part.map((x) => x.id) }) });
    if (!r.ok) throw new Error("收藏清單暫時讀不到。");
    const items = (await r.json())[kind] as any[];
    items.forEach((it, k) => out.push({ ...it, saved_at: part[k].saved_at }));
  }
  return out as T[];
}

async function loadList(kind: Kind, mode: Mode): Promise<any[]> {
  if (mode === "local") return resolve(kind, localBookmarks(kind));
  if (kind === "articles") return (await m<{ items: Bm[] }>("GET", "/bookmarks")).items;
  // 會員的梗圖清單沒有另外的編號：收藏的就是梗圖頁編號
  if (kind === "memes") return (await m<{ items: Omit<MemeBm, "id">[] }>("GET", "/meme-bookmarks")).items.map((x) => ({ ...x, id: x.page }));
  return resolve(kind, (await m<{ items: Saved[] }>("GET", "/link-bookmarks")).items);
}

/** 收藏列表存成 JSON 檔（在瀏覽器產生，不經過伺服器） */
function exportJson(items: Bm[]) {
  const origin = window.location.origin;
  const data = {
    exported_at: new Date().toISOString(),
    source: "PinTT",
    count: items.length,
    items: items.map((b) => b.available
      ? { title: b.title, board: b.board, ptt_id: b.ptt_id, posted_at: b.posted_ts, net_push: b.net, saved_at: b.saved_at,
          pintt_url: origin + articleHref(b.board!, b.ptt_id!), ptt_url: `https://www.ptt.cc/bbs/${b.board}/${b.ptt_id}.html` }
      : { removed: true, saved_at: b.saved_at }),
  };
  const url = URL.createObjectURL(new Blob([JSON.stringify(data, null, 2)], { type: "application/json" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = `pintt-bookmarks-${new Date().toISOString().slice(0, 10)}.json`;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

const TABS: [Kind, string, string][] = [["articles", "文章", "/bookmarks"], ["memes", "梗圖", "/bookmarks?tab=memes"], ["links", "連結", "/bookmarks?tab=links"]];
const UNIT: Record<Kind, string> = { articles: "篇", memes: "張", links: "個" };

function List({ kind, mode }: { kind: Kind; mode: Mode }) {
  const [items, setItems] = useState<any[] | null>(null);
  const [err, setErr] = useState("");
  const load = () => loadList(kind, mode).then((v) => { setItems(v); setErr(""); }).catch((e) => setErr(e?.message || "收藏清單暫時讀不到。"));
  useEffect(() => { load(); }, []); // eslint-disable-line react-hooks/exhaustive-deps
  const remove = async (id: number) => {
    try { await removeBookmark(kind, id); setItems((v) => v && v.filter((x) => x.id !== id)); setErr(""); } catch (e: any) { setErr(e.message); }
  };
  const Remove = ({ id }: { id: number }) => <button type="button" className="linkish" onClick={() => remove(id)}>移除</button>;
  const label = TABS.find((t) => t[0] === kind)![1];
  return (
    <>
      <h1>收藏的{label}{items && items.length > 0 && <span className="muted" style={{ fontWeight: 400, fontSize: 14 }}> · {num(items.length)} {UNIT[kind]}</span>}</h1>
      {err && <p className="error">{err} <button type="button" className="linkish" onClick={load}>再試一次</button></p>}
      {items === null ? (err ? null : <p className="muted">載入中…</p>) : items.length === 0 ? (
        kind === "articles" ? <p className="muted">還沒有收藏。在文章卡片或文章頁按「收藏」就會出現在這裡。</p>
        : kind === "memes" ? <p className="muted">還沒有收藏。在<Link href="/memes">梗圖牆</Link>點開圖，按「收藏」就會出現在這裡。</p>
        : <p className="muted">還沒有收藏。在<Link href="/links">轉貼排行</Link>點開連結，按「收藏」就會出現在這裡。</p>
      ) : kind === "articles" ? (
        <>
          <ul className="bm-list">
            {(items as Bm[]).map((b) => (
              <li key={b.id}>
                {b.available ? (
                  <a href={articleHref(b.board!, b.ptt_id!)}>
                    <span className="t">{titleOf(b.title)}</span>
                    <span className="s">{b.board_title} · 爆 {b.net} · 收藏於 {fmtTime(b.saved_at)}</span>
                  </a>
                ) : (
                  <span><span className="t muted">（這篇已移除或目前不公開）</span><span className="s">收藏於 {fmtTime(b.saved_at)}</span></span>
                )}
                <Remove id={b.id} />
              </li>
            ))}
          </ul>
          <button type="button" className="btn" onClick={() => exportJson(items as Bm[])}>匯出成 JSON 檔</button>
        </>
      ) : kind === "memes" ? (
        <ul className="bm-memes">
          {(items as MemeBm[]).map((b) => (
            <li key={b.id}>
              {b.available ? (
                <Link href={memeHref(b.page)} prefetch={false}>
                  {/* eslint-disable-next-line @next/next/no-img-element */}
                  <img src={b.thumb ?? b.url ?? ""} alt={b.text || b.description || ""} loading="lazy" referrerPolicy="no-referrer" />
                  <span className="t">{b.title || "PTT 梗圖"}</span>
                </Link>
              ) : <span className="gone muted">（這張已移除）</span>}
              <Remove id={b.id} />
            </li>
          ))}
        </ul>
      ) : (
        <ul className="bm-links">
          {(items as LinkBm[]).map((b) => (
            <li key={b.id}>
              {b.available && b.link ? (
                <Link href={linkHref(b.link.id)} prefetch={false}>
                  {/* eslint-disable-next-line @next/next/no-img-element */}
                  {b.link.img && <img src={b.link.img} alt="" loading="lazy" referrerPolicy="no-referrer" onError={(e) => { e.currentTarget.style.display = "none"; }} />}
                  <span className="x">
                    <span className="t">{b.link.title}</span>
                    <span className="s">{b.link.site || hostOf(b.link.url).replace(/^www\./, "")} · {num(b.link.n)} 篇文章 · 收藏於 {fmtTime(b.saved_at)}</span>
                  </span>
                </Link>
              ) : <span className="gone"><span className="x"><span className="t muted">（這個連結已移除或目前不公開）</span><span className="s">收藏於 {fmtTime(b.saved_at)}</span></span></span>}
              <Remove id={b.id} />
            </li>
          ))}
        </ul>
      )}
    </>
  );
}

export default function Bookmarks() {
  const { query, isReady } = useRouter();
  const tab: Kind = query.tab === "memes" ? "memes" : query.tab === "links" ? "links" : "articles";
  const [mode, setMode] = useState<Mode | null>(null);
  useEffect(() => { bookmarkMode().then(setMode); }, []);
  const label = TABS.find((t) => t[0] === tab)![1];
  return (
    <Simple title={`收藏的${label}`}>
      <p>{mode === "member" ? <a href="/account" className="muted">‹ 我的帳戶</a> : <Link href="/" className="muted">‹ 回首頁</Link>}</p>
      <nav className="seg bm-tabs" aria-label="收藏的種類">
        {TABS.map(([k, l, href]) => <Link key={k} href={href} className={tab === k ? "on" : ""}>{l}</Link>)}
      </nav>
      {mode === "local" && (
        <p className="muted bm-note">目前沒有登入：收藏只存在這個瀏覽器，清除網站資料或換裝置就看不到。<a href="/login">登入</a>後會自動匯入帳戶，在不同裝置同步。</p>
      )}
      {isReady && mode && <List key={`${tab}:${mode}`} kind={tab} mode={mode} />}
      {!mode && <p className="muted">載入中…</p>}
    </Simple>
  );
}
