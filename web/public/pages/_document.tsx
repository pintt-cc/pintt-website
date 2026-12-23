import { Head, Html, Main, NextScript } from "next/document";

export default function Document() {
  return (
    <Html lang="zh-Hant">
      <Head>
        {/* 非阻塞載入小腳本（CSP 不允許行內腳本）：關閉過的置頂公告列套用 nb-off */}
        <script src="/nb.js" defer />
        {/* 文章的圖多半在 imgur：先建立連線，第一張圖比較快出來 */}
        <link rel="preconnect" href="https://i.imgur.com" />
      </Head>
      <body>
        <Main />
        <NextScript />
      </body>
    </Html>
  );
}
