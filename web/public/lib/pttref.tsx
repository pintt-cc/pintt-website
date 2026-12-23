// PTT 文章代碼（AID，例如 #1h5uvh1m）→ 本站文章頁連結。
// AID 是文章檔名（M.1796705899.A.070）的另一種寫法：8 個字元、每個字元 6 bit（0-9A-Za-z-_），
// 高位是發文時間（秒）、最低 12 bit 是檔名最後的 3 位十六進位。
// 認得的寫法：
//   - 「NBA 看板 #1h5uvh1m」（轉錄文開頭的「※ [本文轉錄自 NBA 看板 #1h5uvh1m ]」）
//   - 「#1h5uvh1m (NBA)」（PTT 的「文章代碼(AID): #1h5uvh1m (NBA)」）
//   - 只有「#1h5uvh1m」：當成目前這個看板的文章
// PTT 的文章網址（www.ptt.cc/bbs/看板/M….html）在後面加一個連到本站同一篇的小連結。
import Link from "next/link";
import { useRouter } from "next/router";
import { createContext, Fragment, useContext, type ReactNode } from "react";
import { articleHref } from "./format";

/** 目前文章所在的看板（只有「#AID」沒寫看板時用） */
export const BoardContext = createContext<string>("");

const ALPHA = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz-_";
const FIRST = Date.UTC(2005, 0, 1) / 1000;

/** AID → 文章檔名；不像真的文章（時間不合理）回 null */
export function aidToPid(aid: string): string | null {
  if (!/^[0-9A-Za-z_-]{8}$/.test(aid)) return null;
  let v = 0n;
  for (const c of aid) v = v * 64n + BigInt(ALPHA.indexOf(c));
  const t = Number(v >> 12n);
  if (t < FIRST || t > Date.now() / 1000 + 86400) return null;
  return `M.${t}.A.${(v & 0xfffn).toString(16).toUpperCase().padStart(3, "0")}`;
}

const BOARD = "[A-Za-z0-9_-]{2,15}";
const AID = "[0-9A-Za-z_-]{8}";
// 1. 「看板 看板 #AID」 2. 「#AID (看板)」 3. 「#AID」（前後不能緊接英數字，避免截到一般的 hashtag）
const REF_RE = new RegExp(
  `(${BOARD}) ?看板 ?#(${AID})(?![0-9A-Za-z_-])|#(${AID}) ?[(（](${BOARD})[)）]|(?<![0-9A-Za-z_&#])#(${AID})(?![0-9A-Za-z_-])`,
  "g",
);

/** 純文字（不含網址）裡的文章代碼變成本站連結 */
export function RefText({ text }: { text: string }) {
  const current = useContext(BoardContext);
  if (!text.includes("#")) return <>{text}</>;
  const out: ReactNode[] = [];
  let last = 0;
  for (const m of text.matchAll(REF_RE)) {
    const board = m[1] ?? m[4] ?? current;
    const pid = aidToPid(m[2] ?? m[3] ?? m[5]);
    if (!board || !pid) continue;
    out.push(<Fragment key={last}>{text.slice(last, m.index)}</Fragment>);
    out.push(<Link key={`r${m.index}`} href={articleHref(board, pid)} className="pttref" title={`在 PinTT 開啟 ${board} 看板的這篇文章`}>{m[0]}</Link>);
    last = m.index! + m[0].length;
  }
  if (last === 0) return <>{text}</>;
  out.push(<Fragment key={last}>{text.slice(last)}</Fragment>);
  return <>{out}</>;
}

/** PTT 文章網址 → 本站同一篇的路徑；不是文章網址回 null */
export function pttArticlePath(url: string): string | null {
  const m = /^https?:\/\/(?:www\.)?ptt\.cc\/bbs\/([A-Za-z0-9_-]{1,32})\/(M\.\d+\.A\.[0-9A-F]{3})\.html(?:[?#].*)?$/.exec(url);
  return m ? articleHref(m[1], m[2]) : null;
}

/** 網址後面的「PinTT」小連結（PTT 文章網址才有；連到目前這篇自己的就不加） */
export function PinttChip({ url }: { url: string }) {
  const { asPath } = useRouter();
  const path = pttArticlePath(url);
  return path && path !== asPath.split(/[?#]/)[0] ? <> <Link href={path} className="pttref-chip" title="在 PinTT 開啟這篇文章">PinTT</Link></> : null;
}
