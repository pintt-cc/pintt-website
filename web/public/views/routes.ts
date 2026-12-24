// 哪個網址用哪個頁面。pintt-viewer（瀏覽 App）與 /api/viewer/page 共用這張表：
// App 用它決定畫哪個頁面元件，API 用它決定呼叫哪個頁面的 getServerSideProps 取資料。
// 所以網站的頁面不用為 App 另外寫一份；新增頁面時在這裡加一行，App 就有。
// 不在表裡的頁面（會員、申請刪除等）App 會開一般網頁版。文章頁不走這裡（App 有自己的快取與預先載入）。
import type { ComponentType } from "react";
import * as Home from "@/pages/index";
import * as Board from "@/pages/b/[board]";
import * as BoardAll from "@/pages/b/[board]/all";
import * as BoardDay from "@/pages/b/[board]/d/[key]";
import * as BoardMonth from "@/pages/b/[board]/m/[key]";
import * as BoardYear from "@/pages/b/[board]/y/[key]";
import * as BoardCat from "@/pages/b/[board]/t/[key]";
import * as Thread from "@/pages/b/[board]/thread/[key]";
import * as Day from "@/pages/d/[key]";
import * as Month from "@/pages/m/[key]";
import * as Year from "@/pages/y/[key]";
import * as Topic from "@/pages/topic/[key]";
import * as Topics from "@/pages/topics";
import * as Boards from "@/pages/boards";
import * as Memes from "@/pages/memes";
import * as Links from "@/pages/links";
import * as LinkItem from "@/pages/link/[id]";
import * as Fastest from "@/pages/fastest";
import * as BoardStats from "@/pages/b/[board]/stats";
import * as Meme from "@/pages/meme/[id]";
import * as Search from "@/pages/search";

/* eslint-disable @typescript-eslint/no-explicit-any */
export type PageModule = { default: ComponentType<any>; getServerSideProps?: (ctx: any) => Promise<any> | any };

export const ROUTES: { pattern: string; mod: PageModule }[] = [
  { pattern: "/", mod: Home },
  { pattern: "/b/[board]", mod: Board },
  { pattern: "/b/[board]/all", mod: BoardAll },
  { pattern: "/b/[board]/d/[key]", mod: BoardDay },
  { pattern: "/b/[board]/m/[key]", mod: BoardMonth },
  { pattern: "/b/[board]/y/[key]", mod: BoardYear },
  { pattern: "/b/[board]/t/[key]", mod: BoardCat },
  { pattern: "/b/[board]/thread/[key]", mod: Thread },
  { pattern: "/d/[key]", mod: Day },
  { pattern: "/m/[key]", mod: Month },
  { pattern: "/y/[key]", mod: Year },
  { pattern: "/topic/[key]", mod: Topic },
  { pattern: "/topics", mod: Topics },
  { pattern: "/boards", mod: Boards },
  { pattern: "/memes", mod: Memes },
  { pattern: "/links", mod: Links },
  { pattern: "/link/[id]", mod: LinkItem },
  { pattern: "/fastest", mod: Fastest },
  { pattern: "/b/[board]/stats", mod: BoardStats },
  { pattern: "/meme/[id]", mod: Meme },
  { pattern: "/search", mod: Search },
];

/** path 是已解碼的路徑（不含 ?）。回傳頁面與網址裡的參數；沒有這種頁面回 null */
export function matchRoute(path: string): { pattern: string; mod: PageModule; params: Record<string, string> } | null {
  const parts = path.replace(/\/+$/, "").split("/").slice(1);
  for (const r of ROUTES) {
    const want = r.pattern === "/" ? [] : r.pattern.split("/").slice(1);
    if (want.length !== parts.length) continue;
    const params: Record<string, string> = {};
    let ok = true;
    for (let i = 0; i < want.length && ok; i++) {
      const m = /^\[(\w+)\]$/.exec(want[i]);
      if (m) { if (parts[i]) params[m[1]] = parts[i]; else ok = false; }
      else ok = want[i] === parts[i];
    }
    if (ok) return { pattern: r.pattern, mod: r.mod, params };
  }
  return null;
}
