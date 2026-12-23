import Link from "next/link";
import { useRouter } from "next/router";
import { useCallback, useEffect, useRef, useState } from "react";
import Simple from "@/components/Simple";
import { SupportMail } from "@/components/Layout";
import Turnstile from "@/components/Turnstile";
import { m } from "@/lib/member";

type Cfg = { instant_enabled: boolean; review_enabled: boolean; email_ready: boolean; turnstile_site_key: string; verify_hours: number };
type Kind = "article" | "pushes" | "user";
type Mode = "instant" | "review";

const KINDS: [Kind, string, string][] = [
  ["article", "刪除整篇文章", "從 PinTT 公開頁面移除這篇文章。"],
  ["pushes", "遮蔽這篇文章裡某個 ID 的推文", "推文保留位置，ID 與內容不再顯示。"],
  ["user", "遮蔽某個 ID 在全站的文章與推文", "這個 ID 發的文章不再公開，所有推文都遮蔽，之後新抓到的也一樣。"],
];
const RELATIONS: [string, string][] = [
  ["author", "我是原作者"],
  ["pusher", "我是推文的人"],
  ["mentioned", "我是文中提到的當事人"],
  ["other", "其他"],
];

const REASONS: [string, string][] = [
  ["privacy", "個資或隱私外洩"],
  ["defamation", "不實內容或誹謗"],
  ["harassment", "騷擾、霸凌或人身攻擊"],
  ["copyright", "侵害著作權或肖像權"],
  ["self", "本人不希望被保存"],
  ["other", "其他（請在下面說明）"],
];
const MAX_PROOFS = 3;
const MAX_BYTES = 5 * 1024 * 1024;
const ACCEPT = ["image/png", "image/jpeg", "image/webp", "image/gif"];
type ProofFile = { name: string; url: string; b64: string };

function readProof(file: File): Promise<ProofFile> {
  return new Promise((resolve, reject) => {
    const r = new FileReader();
    r.onload = () => {
      const url = String(r.result);
      resolve({ name: file.name, url, b64: url.slice(url.indexOf(",") + 1) });
    };
    r.onerror = () => reject(new Error("讀取圖片失敗"));
    r.readAsDataURL(file);
  });
}

/** 上傳證明圖片的視窗：點一下選檔案、拖曳圖片進來，或直接貼上剪貼簿裡的截圖（Ctrl+V／⌘V，或按「從剪貼簿貼上」） */
function ProofDialog({ left, onFiles, onClose }: { left: number; onFiles: (f: File[]) => Promise<string>; onClose: () => void }) {
  const input = useRef<HTMLInputElement>(null);
  const box = useRef<HTMLDivElement>(null);
  const [drag, setDrag] = useState(false);
  const [msg, setMsg] = useState("");
  const take = useCallback(async (files: File[]) => {
    const imgs = files.filter((f) => f.type.startsWith("image/"));
    if (imgs.length === 0) return setMsg("沒有找到圖片。請先截圖或複製一張圖片，再貼上。");
    setMsg("");
    const e = await onFiles(imgs);
    if (e) setMsg(e); else onClose();
  }, [onFiles, onClose]);
  useEffect(() => {
    box.current?.focus();
    const onPaste = (e: ClipboardEvent) => {
      const files = Array.from(e.clipboardData?.files ?? []);
      e.preventDefault();
      take(files);
    };
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") onClose(); };
    window.addEventListener("paste", onPaste);
    window.addEventListener("keydown", onKey);
    return () => { window.removeEventListener("paste", onPaste); window.removeEventListener("keydown", onKey); };
  }, [take, onClose]);
  const canRead = typeof navigator !== "undefined" && !!navigator.clipboard && "read" in navigator.clipboard;
  const readClipboard = async () => {
    setMsg("");
    try {
      const items = await navigator.clipboard.read();
      const files: File[] = [];
      for (const it of items) {
        const type = it.types.find((t) => t.startsWith("image/"));
        if (type) {
          const blob = await it.getType(type);
          files.push(new File([blob], `貼上的圖片.${type.split("/")[1]}`, { type }));
        }
      }
      take(files);
    } catch {
      setMsg("瀏覽器不允許讀取剪貼簿，請改按 Ctrl+V（Mac 是 ⌘V）貼上，或點上面選擇檔案。");
    }
  };
  return (
    <div className="dlg-back" onMouseDown={(e) => { if (e.target === e.currentTarget) onClose(); }}>
      <div className="dlg" role="dialog" aria-modal="true" aria-label="上傳證明圖片" ref={box} tabIndex={-1}>
        <div className="dlg-head">
          <strong>上傳證明圖片</strong>
          <span className="muted small">還可以加 {left} 張</span>
          <button type="button" className="nb-close" aria-label="關閉" onClick={onClose}>×</button>
        </div>
        <button type="button" className={"drop" + (drag ? " on" : "")} onClick={() => input.current?.click()}
                onDragOver={(e) => { e.preventDefault(); setDrag(true); }} onDragLeave={() => setDrag(false)}
                onDrop={(e) => { e.preventDefault(); setDrag(false); take(Array.from(e.dataTransfer.files)); }}>
          <svg width="34" height="34" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><rect x="3" y="3" width="18" height="18" rx="3" /><circle cx="9" cy="9" r="2" /><path d="m21 15-5-5L5 21" /></svg>
          <strong>點這裡選擇圖片</strong>
          <span className="muted small">也可以把圖片拖曳進來，或直接按 Ctrl+V（Mac 是 ⌘V）貼上剪貼簿裡的截圖</span>
        </button>
        <input ref={input} type="file" accept={ACCEPT.join(",")} multiple style={{ display: "none" }}
               onChange={(e) => { const f = Array.from(e.target.files ?? []); e.target.value = ""; take(f); }} />
        {canRead && <button type="button" className="btn" onClick={readClipboard}>📋 從剪貼簿貼上</button>}
        {msg && <p className="error" role="alert" style={{ margin: 0 }}>{msg}</p>}
      </div>
    </div>
  );
}

function Choice({ on, onPick, title, desc, name }: { on: boolean; onPick: () => void; title: string; desc: string; name: string }) {
  return (
    <label className={`choice${on ? " on" : ""}`}>
      <input type="radio" name={name} checked={on} onChange={onPick} />
      <span><strong>{title}</strong><span className="d">{desc}</span></span>
    </label>
  );
}

export default function RequestPage() {
  const router = useRouter();
  const [cfg, setCfg] = useState<Cfg | null>(null);
  const [kind, setKind] = useState<Kind>("article");
  const [mode, setMode] = useState<Mode>("instant");
  const [f, setF] = useState({ url: "", ptt_user: "", relation: "", reason_code: "", reason: "", email: "" });
  const [proofs, setProofs] = useState<ProofFile[]>([]);
  const [token, setToken] = useState("");
  const [resetCount, setResetCount] = useState(0);
  const [err, setErr] = useState("");
  const [busy, setBusy] = useState(false);
  const [done, setDone] = useState<{ id: number; status: string } | null>(null);

  useEffect(() => {
    m<Cfg>("GET", "/requests/config")
      .then((c) => { setCfg(c); if (!c.instant_enabled) setMode("review"); })
      .catch((e) => setErr(e.message));
  }, []);
  // 從文章頁點進來：帶入文章網址
  useEffect(() => {
    if (!router.isReady) return;
    const b = String(router.query.board ?? ""), p = String(router.query.pid ?? "");
    if (/^[A-Za-z0-9_-]{1,20}$/.test(b) && /^M\.\d+\.A\.[0-9A-F]{3}$/.test(p)) {
      setF((x) => ({ ...x, url: `https://www.ptt.cc/bbs/${b}/${p}.html` }));
    }
  }, [router.isReady, router.query.board, router.query.pid]);
  const onToken = useCallback((t: string) => setToken(t), []);
  const set = (k: keyof typeof f) => (e: React.ChangeEvent<HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement>) => setF({ ...f, [k]: e.target.value });

  const [picking, setPicking] = useState(false);
  // 加入證明圖片；回傳錯誤訊息（空字串表示成功，視窗就關掉），錯誤顯示在視窗裡
  const addProofs = useCallback(async (files: File[]): Promise<string> => {
    if (proofs.length + files.length > MAX_PROOFS) return `證明圖片最多 ${MAX_PROOFS} 張，還可以加 ${MAX_PROOFS - proofs.length} 張`;
    const bad = files.find((x) => !ACCEPT.includes(x.type));
    if (bad) return `「${bad.name}」不是 PNG、JPEG、WebP 或 GIF 圖片`;
    const big = files.find((x) => x.size > MAX_BYTES);
    if (big) return `「${big.name}」超過 5 MB`;
    try {
      const read = await Promise.all(files.map(readProof));
      setProofs((p) => [...p, ...read].slice(0, MAX_PROOFS));
    } catch (e: any) {
      return e.message;
    }
    return "";
  }, [proofs.length]);
  const closePicker = useCallback(() => setPicking(false), []);

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    setErr("");
    if (proofs.length === 0) return setErr("請附上至少 1 張證明圖片");
    if (f.reason_code === "other" && !f.reason.trim()) return setErr("選擇「其他」時請填寫說明");
    setBusy(true);
    try {
      const r = await m<{ id: number; status: string }>("POST", "/requests", {
        kind, mode,
        url: kind === "user" ? null : f.url,
        ptt_user: kind === "article" ? null : f.ptt_user,
        relation: f.relation, reason_code: f.reason_code, reason: f.reason.trim() || null,
        proofs: proofs.map((p) => p.b64),
        email: f.email.trim() || null,
        turnstile: token || null,
      });
      setDone(r);
    } catch (e: any) {
      setErr(e.message);
    } finally {
      setToken("");
      setResetCount((n) => n + 1);
      setBusy(false);
    }
  };

  if (done) {
    return (
      <Simple title="申請刪除／遮蔽">
        {done.status === "unverified" ? (<>
          <h1>請到信箱確認</h1>
          <p>我們寄了一封確認信到你填的 Email。點信裡的連結後，申請 <strong>#{done.id}</strong> 會立即生效（{cfg?.verify_hours ?? 24} 小時內有效）。</p>
          <p className="muted">沒收到的話，請檢查垃圾郵件匣。</p>
        </>) : (<>
          <h1>已收到申請 #{done.id}</h1>
          <p>我們會以人工審核。{f.email.trim() ? "審核通過後會寄信通知你。" : ""}</p>
        </>)}
        <Link href="/" className="btn">回首頁</Link>
      </Simple>
    );
  }

  const instantOk = !!cfg?.instant_enabled, reviewOk = !!cfg?.review_enabled;
  return (
    <Simple title="申請刪除／遮蔽">
      <h1>申請刪除／遮蔽</h1>
      <p className="muted">原作者或當事人可以申請把內容從 PinTT 移除。PinTT 只是 PTT 的閱讀介面，PTT 上的原文不受影響。</p>
      {cfg && !instantOk && !reviewOk ? <p className="error">線上申請暫停中，請寄信到 <SupportMail />。</p> : (
        <form onSubmit={submit}>
          <h2>要申請什麼？</h2>
          <div className="choices">
            {KINDS.map(([k, t, d]) => <Choice key={k} name="kind" on={kind === k} onPick={() => setKind(k)} title={t} desc={d} />)}
          </div>
          {kind !== "user" && (
            <label>文章網址（PTT 或 PinTT 的都可以）
              <input value={f.url} onChange={set("url")} placeholder="https://www.ptt.cc/bbs/看板/M.xxxxxxxxxx.A.xxx.html" inputMode="url" required />
            </label>
          )}
          {kind !== "article" && (
            <label>PTT ID{kind === "pushes" ? "（要遮蔽誰的推文）" : ""}
              <input value={f.ptt_user} onChange={set("ptt_user")} maxLength={16} pattern="[A-Za-z0-9]{1,16}" autoCapitalize="off" autoCorrect="off" spellCheck={false} required />
            </label>
          )}
          <label>你與這些內容的關係
            <select value={f.relation} onChange={set("relation")} required>
              <option value="" disabled>請選擇</option>
              {RELATIONS.map(([v, l]) => <option key={v} value={v}>{l}</option>)}
            </select>
          </label>
          <label>申請原因
            <select value={f.reason_code} onChange={set("reason_code")} required>
              <option value="" disabled>請選擇</option>
              {REASONS.map(([v, l]) => <option key={v} value={v}>{l}</option>)}
            </select>
          </label>
          <label>補充說明{f.reason_code === "other" ? "" : "（選填）"}
            <textarea value={f.reason} onChange={set("reason")} maxLength={2000} required={f.reason_code === "other"} />
          </label>

          <h2>證明圖片（必附，1～{MAX_PROOFS} 張）</h2>
          <p className="muted small" style={{ marginTop: 0 }}>
            例如：登入 PTT 後看得到你 ID 的畫面截圖（證明你是本人），或能說明申請原因的截圖。
            每張最大 5 MB，接受 PNG、JPEG、WebP、GIF；上傳後會移除照片裡的拍攝位置等資訊，只有管理員看得到，結案後一段時間刪除。
          </p>
          {proofs.length > 0 && (
            <div className="proofs">
              {proofs.map((p, i) => (
                <figure key={i}>
                  {/* eslint-disable-next-line @next/next/no-img-element */}
                  <img src={p.url} alt={`證明 ${i + 1}`} />
                  <button type="button" className="linkish" onClick={() => setProofs(proofs.filter((_, j) => j !== i))}>移除</button>
                </figure>
              ))}
            </div>
          )}
          {proofs.length < MAX_PROOFS && (
            <button type="button" className="btn" style={{ alignSelf: "flex-start" }} onClick={() => setPicking(true)}>＋ 上傳圖片</button>
          )}
          {picking && <ProofDialog left={MAX_PROOFS - proofs.length} onFiles={addProofs} onClose={closePicker} />}

          <h2>處理方式</h2>
          <div className="choices">
            {instantOk && <Choice name="mode" on={mode === "instant"} onPick={() => setMode("instant")} title="立即處理"
              desc="需要驗證 Email。點確認信的連結後立刻生效，之後由我們確認。" />}
            {cfg && !instantOk && reviewOk && <p className="muted small" style={{ margin: 0 }}>「立即處理」需要寄 Email 確認信，目前暫停，請先選審核處理。</p>}
            {reviewOk && <Choice name="mode" on={mode === "review"} onPick={() => setMode("review")} title="審核處理"
              desc={`不需要驗證 Email，由我們人工審核後生效。${cfg?.email_ready ? "留下 Email 的話，審核通過會通知你。" : ""}`} />}
          </div>
          {(mode === "instant" || cfg?.email_ready) && (<>
            <label>Email{mode === "instant" ? "" : "（選填）"}
              <input type="email" value={f.email} onChange={set("email")} autoComplete="email" required={mode === "instant"} />
            </label>
            <p className="muted small" style={{ marginTop: -6 }}>Email 只用來寄確認信或審核結果，寄出後就刪除。</p>
          </>)}
          {cfg && <Turnstile siteKey={cfg.turnstile_site_key} onToken={onToken} resetCount={resetCount} />}
          {err && <p className="error">{err}</p>}
          <button className="btn primary" disabled={busy || !cfg || proofs.length === 0 || (!!cfg.turnstile_site_key && !token)}>{busy ? "送出中…" : "送出申請"}</button>
          <p className="muted small">也可以寄信到 <SupportMail />，附上文章連結與申請原因。</p>
        </form>
      )}
    </Simple>
  );
}
