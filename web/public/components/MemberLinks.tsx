// 頁首右上角：已登入顯示帳號，否則顯示登入／註冊
import Link from "next/link";
import { useEffect, useState } from "react";
import { m, type MemberMe } from "@/lib/member";

export default function MemberLinks() {
  const [me, setMe] = useState<MemberMe | null | undefined>(undefined);
  useEffect(() => {
    m<MemberMe>("GET", "/me").then(setMe).catch(() => setMe(null));
  }, []);
  if (me === undefined) return null;
  if (me) return <Link href="/account" className="btn">{me.username}</Link>;
  return <Link href="/login" className="muted" style={{ fontSize: 14, padding: "0 4px" }}>登入</Link>;
}
