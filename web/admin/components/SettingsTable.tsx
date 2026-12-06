import { useEffect, useState } from "react";
import { del, fmtTime, put } from "@/lib/api";

export type Item = {
  key: string; category: string; label: string; help: string;
  kind: { type: string; min?: number; max?: number; max_len?: number; max_items?: number };
  default: any; value: any; is_default: boolean; updated_at?: string; updated_by?: string;
};

function toText(kind: Item["kind"], v: any): string {
  if (kind.type === "int_list" || kind.type === "ip_list") return (v ?? []).join(", ");
  if (kind.type === "opt_time") return v ?? "";
  return v == null ? "" : String(v);
}

function fromText(kind: Item["kind"], t: string): any {
  switch (kind.type) {
    case "int": return Number(t);
    case "bool": return t === "true";
    case "int_list": return t.split(",").map((x) => x.trim()).filter(Boolean).map(Number);
    case "ip_list": return t.split(",").map((x) => x.trim()).filter(Boolean);
    case "opt_time": return t.trim() ? t.trim() : null;
    default: return t;
  }
}

export function SettingRow({ it, editable, reload }: { it: Item; editable: boolean; reload: () => void }) {
  const [text, setText] = useState(toText(it.kind, it.value));
  const [err, setErr] = useState("");
  const [ok, setOk] = useState("");
  useEffect(() => setText(toText(it.kind, it.value)), [it.value]);
  const dirty = text !== toText(it.kind, it.value);

  const save = async () => {
    setErr(""); setOk("");
    try {
      await put(`/settings/${it.key}`, { value: fromText(it.kind, text) });
      setOk("已儲存，1 分鐘內生效");
      reload();
    } catch (e: any) { setErr(e.message); }
  };
  const reset = async () => {
    setErr(""); setOk("");
    try { await del(`/settings/${it.key}`); setOk("已還原預設"); reload(); } catch (e: any) { setErr(e.message); }
  };
  const range = it.kind.min != null ? `${it.kind.min}～${it.kind.max}` : it.kind.max_len ? `最多 ${it.kind.max_len} 字` : "";

  return (
    <tr>
      <td>
        <div>{it.label}</div>
        <div className="muted small">{it.help} {range && `（${range}）`}</div>
        <div className="muted small"><code>{it.key}</code></div>
      </td>
      <td>
        {it.kind.type === "bool" ? (
          <select disabled={!editable} value={text} onChange={(e) => setText(e.target.value)}>
            <option value="true">開啟</option><option value="false">關閉</option>
          </select>
        ) : it.kind.type === "text" && (it.kind.max_len ?? 0) > 100 ? (
          <textarea disabled={!editable} value={text} onChange={(e) => setText(e.target.value)} />
        ) : (
          <input disabled={!editable} value={text} placeholder={it.kind.type === "opt_time" ? "2026-12-31T23:00:00+08:00" : ""} onChange={(e) => setText(e.target.value)} />
        )}
        {err && <div className="error small">{err}</div>}
        {ok && <div className="ok small">{ok}</div>}
      </td>
      <td className="small muted">
        {it.is_default ? "預設值" : <>已修改<br />{it.updated_by} · {fmtTime(it.updated_at)}</>}
        <br />預設：{toText(it.kind, it.default) || "（空）"}
      </td>
      <td>
        {editable && <button disabled={!dirty} onClick={save}>儲存</button>}
        {editable && !it.is_default && <button className="link" onClick={reset}>還原預設</button>}
      </td>
    </tr>
  );
}

/** 一個分類的設定表格（網站設定頁與維運頁共用） */
export function SettingsTable({ items, editable, reload }: { items: Item[]; editable: boolean; reload: () => void }) {
  return (
    <table className="settings">
      <tbody>{items.map((i) => <SettingRow key={i.key} it={i} editable={editable} reload={reload} />)}</tbody>
    </table>
  );
}
