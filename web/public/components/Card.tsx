import Link from "next/link";
import Bookmark from "./Bookmark";
import Sparkline from "./Sparkline";
import Thumbs from "./Thumbs";
import { articleHref, fmtShort, num, titleOf } from "@/lib/format";
import type { Item } from "@/lib/types";
import { mergePushes } from "@/lib/pushes";

export default function Card({ a, index }: { a: Item; index: number }) {
  const total = a.up + a.down + a.arrow || 1;
  const href = articleHref(a.board, a.ptt_id);
  const top = mergePushes(a.top.map((p) => ({ tag: p.tag, user: p.user_id, content: p.content, time: p.time_text ?? "", masked: p.masked }))).slice(0, 3);
  return (
    <article className="card" style={{ animationDelay: `${Math.min(index, 10) * 50}ms` }}>
      <div className="heat">
        <div className="badge-hot"><small>爆</small><b>{a.net}</b></div>
        <Sparkline points={a.heat} />
        <span className="cap">24 小時熱度</span>
      </div>
      <div className="card-body">
        <div className="card-head">
          <span className="chip">{a.board_title}</span>
          <Link href={href} className="card-title">{titleOf(a.title)}</Link>
          <Bookmark id={a.id} className="push-right" />
        </div>
        <div className="meta">
          <span>{a.author}</span>
          <span>{fmtShort(a.posted_ts)}</span>
          {a.deleted_on_ptt && <span className="tag">原文已刪除</span>}
          <a href={a.source_url} target="_blank" rel="noopener noreferrer nofollow">原文 ptt.cc ↗</a>
        </div>
        <div>
          <div className="counts">
            <span className="up">推 {num(a.up)}</span>
            <span className="down">噓 {num(a.down)}</span>
            <span className="muted">→ {num(a.arrow)}</span>
            <span className="muted">共 {num(a.up + a.down + a.arrow)} 則</span>
          </div>
          <div className="ratio" aria-hidden="true" style={{ marginTop: 5 }}>
            <span className="u" style={{ width: `${(100 * a.up) / total}%` }} />
            <span className="d" style={{ width: `${(100 * a.down) / total}%` }} />
          </div>
        </div>
        {top.length > 0 && (
          <div className="top">
            {top.map((p, i) => (
              <div key={i}>
                <span className={p.tag === "推" ? "up" : "down"}>{p.tag}</span>
                {p.masked ? <span className="masked">此推文已應要求遮蔽</span> : (<><span className="id">{p.user}:</span><span className="txt">{p.content}</span></>)}
              </div>
            ))}
          </div>
        )}
      </div>
      {a.images.length > 0 && <Thumbs images={a.images} count={a.image_count} />}
    </article>
  );
}
