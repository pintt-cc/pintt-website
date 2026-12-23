import Link from "next/link";
import { useEffect } from "react";
import { useRouter } from "next/router";
import Bookmark from "./Bookmark";
import Sparkline from "./Sparkline";
import Thumbs from "./Thumbs";
import { articleHref, fmtShort, num, titleOf } from "@/lib/format";
import type { Item } from "@/lib/types";
import { mergePushes } from "@/lib/pushes";

/** 卡片的進場動畫只在第一次載入頁面時播。之後站內換頁（例如看完文章回到列表）卡片會重新掛載，
 *  再播一次就變成整排卡片從透明依序淡入，看起來像閃一下 */
let entered = false;

export default function Card({ a, index }: { a: Item; index: number }) {
  useEffect(() => {
    entered = true;
  }, []);
  const router = useRouter();
  const total = a.up + a.down + a.arrow || 1;
  const href = articleHref(a.board, a.ptt_id);
  // 整張卡片都能點進文章；圖片（放大檢視）、原文連結、收藏等自己的按鈕與連結照舊，正在選取文字時不跳頁
  const go = (e: React.MouseEvent) => {
    if ((e.target as HTMLElement).closest("a, button, input, label") || (window.getSelection()?.toString() ?? "") !== "") return;
    if (e.ctrlKey || e.metaKey || e.button === 1) window.open(href, "_blank", "noopener");
    else router.push(href);
  };
  const top = mergePushes(a.top.map((p) => ({ tag: p.tag, user: p.user_id, content: p.content, time: p.time_text ?? "", masked: p.masked }))).slice(0, 3);
  return (
    <article className={entered ? "card no-rise" : "card"} style={entered ? undefined : { animationDelay: `${Math.min(index, 10) * 50}ms` }}
             onClick={go} onAuxClick={(e) => { if (e.button === 1) go(e); }}>
      <div className="card-head">
        <div className="card-title">
          <Link href={`/b/${encodeURIComponent(a.board)}/all`} className="chip heat-board" title={`${a.board_title}板全部文章`}>{a.board_title}</Link>{" "}
          <Link href={href}>{titleOf(a.title)}</Link>
        </div>
        {a.hot_at && (
          <div className="heat">
            <div className="badge-hot"><small>爆</small><b>{a.net}</b></div>
            <Sparkline points={a.heat} />
          </div>
        )}
        <Bookmark id={a.id} className="card-bookmark" />
      </div>
      <div className="card-body">
        <div className="meta">
          <span>{a.author}</span>
          <span>{fmtShort(a.posted_ts)}</span>
          {a.deleted_on_ptt && <span className="tag">原文已刪除</span>}
          <a href={a.source_url} target="_blank" rel="noopener noreferrer nofollow">原文 ptt.cc ↗</a>
        </div>
        <div className="counts-bar">
          <div className="counts">
            {(a.gain ?? 0) > 0 && <span className="gain" title="最近一小時增加的推文">▲ +{a.gain}／小時</span>}
            <span className="up">推 {num(a.up)}</span>
            <span className="down">噓 {num(a.down)}</span>
            <span className="muted">→ {num(a.arrow)}</span>
          </div>
          <div className="ratio" aria-hidden="true">
            <span className="u" style={{ width: `${(100 * a.up) / total}%` }} />
            <span className="d" style={{ width: `${(100 * a.down) / total}%` }} />
          </div>
        </div>
        {a.excerpt && <Link href={href} className="excerpt" tabIndex={-1}>{a.excerpt}</Link>}
        {top.length > 0 && (
          <div className="top">
            {top.map((p, i) => (
              <div key={i}>
                <span className={p.tag === "推" ? "up" : p.tag === "噓" ? "down" : "arr"}>{p.tag}</span>
                {p.masked ? <span className="masked">此推文已應要求遮蔽</span> : (<><span className="id">{p.user}:</span><span className="txt">{p.content}</span></>)}
              </div>
            ))}
          </div>
        )}
      </div>
      {(a.images.length > 0 || (a.previews?.length ?? 0) > 0) && (
        <Thumbs images={a.images} thumbs={a.thumbs} ratios={a.ratios} count={a.image_count} extra={a.previews} eager={index < 2} title={titleOf(a.title)}
                // 只有一張圖、而且是直圖或接近方形：電腦版放右側（用到文字旁的空白）；橫圖或多張圖放下方齊行排列
                side={a.images.length + (a.previews?.length ?? 0) === 1 && (a.ratios?.[0] ?? 0) > 0 && a.ratios![0] < 1.3} />
      )}
    </article>
  );
}
