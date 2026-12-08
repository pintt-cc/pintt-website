import { Head, Html, Main, NextScript } from "next/document";

export default function Document() {
  return (
    <Html lang="zh-Hant">
      <Head>
        {/* 同步載入的小腳本（CSP 不允許行內腳本）：關閉過的置頂公告列不要閃出來 */}
        {/* eslint-disable-next-line @next/next/no-sync-scripts */}
        <script src="/nb.js" />
      </Head>
      <body>
        <Main />
        <NextScript />
      </body>
    </Html>
  );
}
