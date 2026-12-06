// 側欄的迷你 PTT 原文頁預覽：仿 www.ptt.cc 文章頁的樣子（頂端列、作者／標題／時間欄、本文、推文），
// 整塊是連到原文的連結。只取開頭幾行，不求完整。
import type { Push } from "@/lib/types";

const TZ = "Asia/Taipei";

/** PTT 文章頁的時間格式：「Sun Dec  6 21:32:57 2026」 */
function pttTime(iso: string) {
  const parts = Object.fromEntries(
    new Intl.DateTimeFormat("en-US", {
      timeZone: TZ, weekday: "short", month: "short", day: "numeric",
      hour: "2-digit", minute: "2-digit", second: "2-digit", year: "numeric", hour12: false,
    }).formatToParts(new Date(iso)).map((p) => [p.type, p.value]),
  );
  const hour = parts.hour === "24" ? "00" : parts.hour;
  return `${parts.weekday} ${parts.month} ${String(parts.day).padStart(2, " ")} ${hour}:${parts.minute}:${parts.second} ${parts.year}`;
}

const BODY_LINES = 16;
const PUSH_LINES = 8;

export default function PttPreview({ board, title, author, postedTs, body, pushes, href }: {
  board: string; title: string; author: string; postedTs: string; body: string | null; pushes: Push[]; href: string;
}) {
  // 本文：到簽名檔／系統行之前，去掉開頭空行
  const main = (body ?? "").split("\n--\n")[0].replace(/^\n+/, "");
  const lines = main.split("\n").slice(0, BODY_LINES);
  const shown = pushes.filter((p) => !p.masked && p.user).slice(0, PUSH_LINES);
  return (
    <a className="pttp" href={href} target="_blank" rel="noopener noreferrer nofollow" aria-label="在 PTT 開啟原文">
      <div className="pttp-top">
        <span className="pttp-brand">批踢踢實業坊</span>
        <span className="pttp-sep">›</span>
        <span className="pttp-small">看板</span>
        <span className="pttp-board">{board}</span>
        <span className="pttp-links">聯絡資訊　關於我們</span>
      </div>
      <div className="pttp-page">
        <div className="pttp-meta">
          <div className="pttp-row">
            <span className="pttp-tag">作者</span><span className="pttp-val">{author}</span>
            <span className="pttp-tag pttp-right">看板</span><span className="pttp-val pttp-rv">{board}</span>
          </div>
          <div className="pttp-row"><span className="pttp-tag">標題</span><span className="pttp-val">{title}</span></div>
          <div className="pttp-row"><span className="pttp-tag">時間</span><span className="pttp-val">{pttTime(postedTs)}</span></div>
        </div>
        <div className="pttp-body">{lines.join("\n")}</div>
        <div className="pttp-pushes">
          {shown.map((p, i) => (
            <div key={i} className="pttp-push">
              <span className={p.tag === "推" ? "pttp-up" : "pttp-dn"}>{p.tag} </span>
              <span className="pttp-uid">{p.user}</span>
              <span className="pttp-txt">: {p.content}</span>
              <span className="pttp-tm">{p.time}</span>
            </div>
          ))}
        </div>
        <div className="pttp-fade" />
      </div>
      <div className="pttp-cta">前往原文 ptt.cc ↗</div>
    </a>
  );
}
