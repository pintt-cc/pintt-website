// 縮網址（reurl.cc、bit.ly…）後面的「→ 目的網域」：本站伺服器先查好的實際網址，點了直接開實際網址。
import { createContext, useContext } from "react";
import { hostOf } from "./format";
import { PinttChip } from "./pttref";

/** 縮網址 → 實際網址（文章頁提供，內文與推文共用） */
export const ShortLinkContext = createContext<Map<string, string>>(new Map());

export function ShortDest({ url }: { url: string }) {
  const dest = useContext(ShortLinkContext).get(url);
  if (!dest) return null;
  const host = hostOf(dest).replace(/^www\./, "");
  return (
    <> <a className="short-dest" href={dest} target="_blank" rel="noopener noreferrer nofollow ugc" title={`縮網址實際指向：${dest}`}>→ {host}</a><PinttChip url={dest} /></>
  );
}
