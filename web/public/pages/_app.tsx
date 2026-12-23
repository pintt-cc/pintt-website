import type { AppProps } from "next/app";
import { useRouter } from "next/router";
import { useEffect } from "react";
import { watchInstall } from "@/lib/install";
import "@/styles/globals.css";

/** 頁面統計：送頁面路徑；進站的第一頁另外送來源網址（本站只記來源網域）。不記 IP、不用 Cookie */
function sendNav(path: string, first: boolean) {
  try {
    const body = JSON.stringify({ p: path.split(/[?#]/)[0], r: first ? document.referrer || null : null, f: first });
    fetch("/api/nav", { method: "POST", headers: { "content-type": "application/json" }, body, keepalive: true }).catch(() => {});
  } catch { /* 忽略 */ }
}

export default function App({ Component, pageProps }: AppProps) {
  const router = useRouter();
  useEffect(() => {
    sendNav(location.pathname, true);
    const done = (url: string) => sendNav(url, false);
    router.events.on("routeChangeComplete", done);
    return () => router.events.off("routeChangeComplete", done);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  useEffect(watchInstall, []);
  // 文章頁之間切換（上一篇／下一篇、討論串、側欄連結）時 Next 會沿用同一個元件，前一篇的狀態
  // （會員才看得到的內文、取回中／沒權限的訊息、推文篩選、備份圖）會留在下一篇的網址下。
  // 以文章的網址當 key：換一篇就整個重新掛載。其他頁面照舊。
  const key = router.pathname === "/a/[board]/[pid]" ? router.asPath.split(/[?#]/)[0] : undefined;
  return <Component key={key} {...pageProps} />;
}
