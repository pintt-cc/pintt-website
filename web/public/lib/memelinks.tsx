// 圖片網址 → 梗圖頁編號（文章頁提供，內文與推文共用）；網址後面的「梗圖」標籤
import Link from "next/link";
import { createContext, useContext } from "react";
import { memeHref } from "./format";

export const MemeLinkContext = createContext<Map<string, number>>(new Map());

export function MemeChip({ url }: { url: string }) {
  const id = useContext(MemeLinkContext).get(url);
  return id ? <> <Link href={memeHref(id)} prefetch={false} className="pttref-chip" title="看這張梗圖的頁面：出處、其他圖床網址">梗圖</Link></> : null;
}
