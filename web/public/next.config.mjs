/** 伺服器端渲染（讓搜尋引擎看得到內容）；資料一律從 public-api 取得，前端沒有資料庫權限。 */
const config = {
  output: "standalone",
  poweredByHeader: false,
  reactStrictMode: true,
  images: { unoptimized: true },
  // 回上一頁時捲回原本的位置（列表點進文章再返回，停在剛才看的地方）
  experimental: { scrollRestoration: true },
  // public/ 裡的小檔（公告列腳本、圖示）很少變：讓瀏覽器快取一週（預設不帶快取期限，CDN 只給 4 小時）
  async headers() {
    return [
      { source: "/:file(nb\\.js|favicon\\.ico|favicon\\.svg|icon-192\\.png|icon-512\\.png|icon-maskable-512\\.png|apple-touch-icon\\.png)", headers: [{ key: "Cache-Control", value: "public, max-age=604800" }] },
      { source: "/manifest.webmanifest", headers: [{ key: "Cache-Control", value: "public, max-age=3600" }] },
    ];
  },
};
export default config;
