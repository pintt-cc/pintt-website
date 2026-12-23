// 頁首右上角：已登入顯示帳號，否則顯示登入／註冊
import Link from "next/link";
import { useEffect, useState } from "react";
import { knownMe, loadMe, type MemberMe } from "@/lib/member";

export default function MemberLinks() {
  const [me, setMe] = useState<MemberMe | null | undefined>(knownMe);
  useEffect(() => { loadMe().then(setMe); }, []);
  if (me) return <Link href="/account" className="btn hdr-acct">{me.username}</Link>;
  return <Link href="/login" className="hdr-login">登入</Link>;
}
