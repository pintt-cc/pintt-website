import type { AppProps } from "next/app";
import Head from "next/head";
import Link from "next/link";
import { useRouter } from "next/router";
import { useEffect, useState } from "react";
import ReauthDialog from "@/components/ReauthDialog";
import { get, post } from "@/lib/api";
import { can, Me, MeContext } from "@/lib/me";
import "@/styles/globals.css";

const PUBLIC_PAGES = ["/login"];

export default function App({ Component, pageProps }: AppProps) {
  const router = useRouter();
  const [me, setMe] = useState<Me | null>(null);
  const isPublic = PUBLIC_PAGES.includes(router.pathname);

  useEffect(() => {
    if (isPublic) return;
    get<Me>("/me").then((m) => {
      setMe(m);
      if (m.must_change_password && router.pathname !== "/password") router.replace("/password/");
    });
  }, [isPublic, router.pathname]);

  const head = <Head><title>PinTT 後台</title></Head>;
  if (isPublic) return <>{head}<Component {...pageProps} /></>;
  if (!me) return <div className="loading">載入中…</div>;

  const nav = [
    { href: "/", label: "總覽" },
    { href: "/articles/", label: "文章" },
    { href: "/requests/", label: "申請案件" },
    ...(can(me, "reviewer") ? [{ href: "/mail/", label: "信箱" }] : []),
    { href: "/masks/", label: "使用者遮蔽" },
    { href: "/members/", label: "會員" },
    { href: "/topics/", label: "話題" },
    { href: "/memes/", label: "梗圖" },
    { href: "/social/", label: "社群" },
    { href: "/storage/", label: "儲存與備份" },
    { href: "/ops/", label: "維運" },
    { href: "/audit/", label: "稽核紀錄" },
    { href: "/settings/", label: "網站設定" },
    ...(can(me, "super") ? [{ href: "/admins/", label: "管理員" }] : []),
  ];
  const logout = async () => {
    await post("/auth/logout");
    window.location.href = "/login/";
  };

  return (
    <MeContext.Provider value={me}>
      {head}
      <header className="topbar">
        <span className="brand">PinTT 後台</span>
        {!me.must_change_password && (
          <nav>
            {nav.map((n) => (
              <Link key={n.href} href={n.href} className={router.asPath === n.href || (n.href !== "/" && router.asPath.startsWith(n.href)) ? "active" : ""}>
                {n.label}
              </Link>
            ))}
          </nav>
        )}
        <span className="spacer" />
        {me.must_change_password
          ? <span className="muted">{me.username}</span>
          : <Link href="/account/" className={router.asPath.startsWith("/account") ? "active" : ""}>
              {me.display_name || me.username}（{{ super: "超級管理員", reviewer: "審核員", observer: "觀察者" }[me.role]}）
            </Link>}
        <button className="link" onClick={logout}>登出</button>
      </header>
      <main>
        <Component {...pageProps} />
      </main>
      <ReauthDialog />
    </MeContext.Provider>
  );
}
