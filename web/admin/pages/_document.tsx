import { Head, Html, Main, NextScript } from "next/document";

// 圖示放在靜態 HTML 裡，未登入或載入中也看得到
export default function Document() {
  return (
    <Html lang="zh-Hant">
      <Head>
        <link rel="icon" href="/favicon.svg" type="image/svg+xml" />
      </Head>
      <body>
        <Main />
        <NextScript />
      </body>
    </Html>
  );
}
