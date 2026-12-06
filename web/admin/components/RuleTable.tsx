import { del, fmtTime } from "@/lib/api";

/** 使用者遮蔽規則列表 */
export default function RuleTable({ rules, canEdit, onChanged, onError, showArticle }: {
  rules: any[];
  canEdit: boolean;
  onChanged: () => void;
  onError: (m: string) => void;
  showArticle?: boolean;
}) {
  if (rules.length === 0) return <p className="muted">沒有規則。</p>;
  return (
    <table>
      <thead>
        <tr><th>PTT ID</th><th>範圍</th><th>已遮蔽</th><th>附註</th><th>建立</th>{canEdit && <th></th>}</tr>
      </thead>
      <tbody>
        {rules.map((r) => (
          <tr key={r.id}>
            <td>{r.user_id}</td>
            <td>
              {r.article_id == null ? <><strong>全站</strong>{r.hide_articles && <span className="badge hot">含文章</span>}</> : showArticle
                ? <a href={`/article/?id=${r.article_id}`}>{r.board} · {r.title || `#${r.article_id}`}</a>
                : "本篇"}
            </td>
            <td>{r.masked_count} 則</td>
            <td className="small">{r.note ?? ""}</td>
            <td className="small nowrap">{r.created_by ?? ""}<br />{fmtTime(r.created_at)}</td>
            {canEdit && (
              <td>
                <button className="link" onClick={async () => {
                  if (!window.confirm(`解除 ${r.user_id} 的${r.article_id == null ? "全站" : "本篇"}遮蔽？`)) return;
                  try { await del(`/mask-rules/${r.id}`); onChanged(); } catch (e: any) { onError(e.message); }
                }}>解除</button>
              </td>
            )}
          </tr>
        ))}
      </tbody>
    </table>
  );
}
