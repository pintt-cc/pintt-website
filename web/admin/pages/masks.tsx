import { useCallback, useEffect, useState } from "react";
import MaskUserDialog from "@/components/MaskUserDialog";
import RuleTable from "@/components/RuleTable";
import { get } from "@/lib/api";
import { can, useMe } from "@/lib/me";

export default function Masks() {
  const me = useMe();
  const [q, setQ] = useState("");
  const [items, setItems] = useState<any[]>([]);
  const [err, setErr] = useState("");
  const [adding, setAdding] = useState(false);

  const load = useCallback((user = "") => {
    get(`/mask-rules${user.trim() ? "?user=" + encodeURIComponent(user.trim()) : ""}`)
      .then((r) => { setItems(r.items); setErr(""); })
      .catch((e) => setErr(e.message));
  }, []);
  useEffect(() => {
    const u = new URLSearchParams(window.location.search).get("user") ?? "";
    setQ(u);
    load(u);
  }, [load]);

  const reviewer = can(me, "reviewer");
  return (
    <div>
      <h2>使用者遮蔽</h2>
      <p className="muted">以 PTT ID 為單位遮蔽推文：全站規則涵蓋所有文章，包含之後新抓到的推文；本篇規則只限單一文章（在文章頁設定）。解除規則只會解除這條規則遮的推文。</p>
      <form className="filters" onSubmit={(e) => { e.preventDefault(); load(q); }}>
        <input placeholder="PTT ID" value={q} onChange={(e) => setQ(e.target.value)} />
        <button>搜尋</button>
        {reviewer && <button type="button" className="secondary" onClick={() => setAdding(true)}>＋ 新增全站遮蔽</button>}
      </form>
      {err && <p className="error">{err}</p>}
      <RuleTable rules={items} canEdit={reviewer} onChanged={() => load(q)} onError={setErr} showArticle />
      {adding && (
        <MaskUserDialog
          onClose={() => setAdding(false)}
          onDone={(n) => { setAdding(false); window.alert(`已遮蔽 ${n} 則推文`); load(q); }}
        />
      )}
    </div>
  );
}
