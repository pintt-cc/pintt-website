// 所有看板：含沒有爆文的看板，可以用中文或英文搜尋。
// 版面仿 PTT 的看板列表（編號、板名、中文名、人氣），熱門的看板依近 30 天爆文數顯示熱度。
import type { GetServerSideProps } from "next";
import Link from "next/link";
import { useEffect, useMemo, useRef, useState } from "react";
import { useRouter } from "next/router";
import Layout from "@/components/Layout";
import { bbsFromCookie } from "@/lib/api";
import { num } from "@/lib/format";

type B = { name: string; title: string; hot: number };

export const getServerSideProps: GetServerSideProps<{ bbs: boolean }> = async ({ req }) => ({ props: { bbs: bbsFromCookie(req) } });

/** 熱度：依近 30 天爆文數分級（仿 PTT 人氣的顏色） */
function heat(n: number) {
  if (n >= 100) return { cls: "h4", label: "爆!" };
  if (n >= 30) return { cls: "h3", label: "HOT" };
  if (n >= 5) return { cls: "h2", label: num(n) };
  if (n > 0) return { cls: "h1", label: num(n) };
  return { cls: "h0", label: "" };
}

function Hl({ text, q }: { text: string; q: string }) {
  if (!q) return <>{text}</>;
  const i = text.toLowerCase().indexOf(q.toLowerCase());
  if (i < 0) return <>{text}</>;
  return <>{text.slice(0, i)}<mark>{text.slice(i, i + q.length)}</mark>{text.slice(i + q.length)}</>;
}

export default function Boards({ bbs }: { bbs: boolean }) {
  const router = useRouter();
  const [all, setAll] = useState<B[] | null>(null);
  const [q, setQ] = useState("");
  const [err, setErr] = useState("");
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    fetch("/api/m/boards", { credentials: "same-origin" })
      .then((r) => (r.ok ? r.json() : Promise.reject(new Error(String(r.status)))))
      .then((d) => setAll(d.items))
      .catch(() => setErr("看板列表暫時載入失敗，請稍後再試。"));
  }, []);
  // 「/」直接跳到搜尋框（和很多網站一樣）
  useEffect(() => {
    const on = (e: KeyboardEvent) => {
      if (e.key === "/" && document.activeElement !== input.current) { e.preventDefault(); input.current?.focus(); }
    };
    window.addEventListener("keydown", on);
    return () => window.removeEventListener("keydown", on);
  }, []);
  const term = q.trim();
  const list = useMemo(() => {
    if (!all) return [];
    const t = term.toLowerCase();
    return t ? all.filter((b) => b.name.toLowerCase().includes(t) || b.title.toLowerCase().includes(t)) : all;
  }, [all, term]);
  const hot = list.filter((b) => b.hot > 0);
  const rest = list.filter((b) => b.hot === 0).sort((a, b) => a.name.localeCompare(b.name, "en", { sensitivity: "base" }));
  const href = (b: B) => (b.hot > 0 ? `/b/${b.name}` : `/b/${b.name}?view=all`);
  const random = () => {
    if (!all || all.length === 0) return;
    const b = all[Math.floor(Math.random() * all.length)];
    router.push(href(b));
  };
  const Row = ({ b, i }: { b: B; i: number }) => {
    const h = heat(b.hot);
    return (
      <Link href={href(b)} className="brow">
        <span className="bno">{i + 1}</span>
        <span className="bname"><Hl text={b.name} q={term} /></span>
        <span className="btitle"><Hl text={b.title === b.name ? "" : b.title} q={term} /></span>
        <span className={"bheat " + h.cls} title={b.hot > 0 ? `近 30 天 ${b.hot} 篇爆文` : "近 30 天沒有爆文"}>{h.label}</span>
      </Link>
    );
  };
  return (
    <Layout title="所有看板 · PinTT" bbs={bbs}>
      <div className="wrap boards-page">
        <div className="boards-head">
          <div>
            <h1>所有看板</h1>
            <p className="muted">{all ? <>共 {num(all.length)} 個看板，其中 {num(all.filter((b) => b.hot > 0).length)} 個近 30 天有爆文。</> : "載入中…"}</p>
          </div>
          <div className="boards-tools">
            <label className="bsearch">
              <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true"><circle cx="11" cy="11" r="7" /><path d="m20 20-3.5-3.5" /></svg>
              <input ref={input} value={q} onChange={(e) => setQ(e.target.value)} placeholder="搜尋看板（中文或英文）" aria-label="搜尋看板"
                     onKeyDown={(e) => { if (e.key === "Enter" && list.length > 0) router.push(href(hot[0] ?? rest[0])); if (e.key === "Escape") setQ(""); }} />
              <kbd>/</kbd>
            </label>
            <button type="button" className="btn" onClick={random} title="隨便挑一個看板">🎲 隨機看板</button>
          </div>
        </div>
        {err && <div className="empty">{err}</div>}
        {all && list.length === 0 && <div className="empty">找不到「{term}」相關的看板。</div>}
        {hot.length > 0 && (
          <section className="bgroup">
            <h2>熱門看板 <span className="muted">依近 30 天爆文數</span></h2>
            <div className="btable">{hot.map((b, i) => <Row key={b.name} b={b} i={i} />)}</div>
          </section>
        )}
        {rest.length > 0 && (
          <section className="bgroup">
            <h2>其他看板 <span className="muted">依板名排序</span></h2>
            <div className="btable">{rest.map((b, i) => <Row key={b.name} b={b} i={hot.length + i} />)}</div>
          </section>
        )}
      </div>
    </Layout>
  );
}
