import Link from "next/link";
import { useEffect, useState } from "react";
import { get } from "@/lib/api";
import SecretKeys from "@/components/SecretKeys";
import { Item, SettingsTable } from "@/components/SettingsTable";
import { can, useMe } from "@/lib/me";

const OPS_CATEGORY = "通知";

export default function Settings() {
  const me = useMe();
  const [items, setItems] = useState<Item[]>([]);
  const [err, setErr] = useState("");
  const load = () => get("/settings").then((r) => setItems(r.items)).catch((e) => setErr(e.message));
  useEffect(() => { load(); }, []);
  const editable = can(me, "super");
  // 「通知」（ntfy）的設定放在維運頁，和 token、測試通知在一起
  const cats = [...new Set(items.map((i) => i.category))].filter((c) => c !== OPS_CATEGORY);

  return (
    <div>
      <h2>網站設定</h2>
      <p className="muted">修改需要超級管理員並重新輸入驗證碼；每次修改都記錄在稽核紀錄與設定歷史。範圍上下限是資安與禮貌底線，無法超出。</p>
      {err && <p className="error">{err}</p>}
      <p className="muted small">ntfy 通知（伺服器、主題、token、要通知哪些事件）在 <Link href="/ops/">維運</Link> 頁。</p>
      <SecretKeys editable={editable} />
      {cats.map((c) => (
        <section key={c}>
          <h3>{c}</h3>
          <SettingsTable items={items.filter((i) => i.category === c)} editable={editable} reload={load} />
        </section>
      ))}
    </div>
  );
}
