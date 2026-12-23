import Link from "next/link";
import { useCallback, useEffect, useState } from "react";
import { get } from "@/lib/api";
import SecretKeys, { SecretStatus } from "@/components/SecretKeys";
import { Item, SettingsTable } from "@/components/SettingsTable";
import { can, useMe } from "@/lib/me";

// 分類的顯示順序（同一個服務的設定與金鑰放在同一區）。沒列到的分類排在最後。
const ORDER = [
  "網站", "會員", "會員權限預設", "防機器人（Turnstile）", "寄信（Resend）", "線上申請", "客服信箱",
  "爬蟲", "補舊文", "舊文冷儲存", "圖片", "連結預覽", "隱私", "後台登入",
];
// 這些分類在別的頁面，和相關的狀態、操作放在一起
const ELSEWHERE: Record<string, { href: string; page: string }> = {
  "通知": { href: "/ops/", page: "維運" },
  "異常偵測": { href: "/ops/", page: "維運" },
  "備份": { href: "/storage/", page: "儲存與備份" },
  "圖片存放": { href: "/storage/", page: "儲存與備份" },
};

export default function Settings() {
  const me = useMe();
  const [items, setItems] = useState<Item[]>([]);
  const [secrets, setSecrets] = useState<SecretStatus>(null);
  const [err, setErr] = useState("");
  const load = useCallback(() => {
    get("/settings").then((r) => setItems(r.items)).catch((e) => setErr(e.message));
    get("/ops/storage").then((r) => setSecrets(r.secrets)).catch(() => {});
  }, []);
  useEffect(() => { load(); }, [load]);
  const editable = can(me, "super");
  const all = [...new Set(items.map((i) => i.category))].filter((c) => !ELSEWHERE[c]);
  const rank = (c: string) => (ORDER.indexOf(c) < 0 ? ORDER.length : ORDER.indexOf(c));
  const cats = all.sort((a, b) => rank(a) - rank(b));

  return (
    <div>
      <h2>網站設定</h2>
      <p className="muted">修改需要超級管理員並重新輸入驗證碼；每次修改都記錄在稽核紀錄與設定歷史。範圍上下限是資安與禮貌底線，無法超出。</p>
      <p className="muted small">
        ntfy 通知與異常偵測在 <Link href="/ops/">維運</Link>；圖片存放位置（R2）、資料庫備份、冷儲存在 <Link href="/storage/">儲存與備份</Link>。
      </p>
      {err && <p className="error">{err}</p>}
      <nav className="toc">
        {cats.map((c) => <a key={c} href={`#cat-${c}`}>{c}</a>)}
      </nav>
      {cats.map((c) => (
        <section key={c} id={`cat-${c}`}>
          <h3>{c}</h3>
          <SecretKeys category={c} secrets={secrets} editable={editable} reload={load} />
          <SettingsTable items={items.filter((i) => i.category === c)} editable={editable} reload={load} />
        </section>
      ))}
    </div>
  );
}
