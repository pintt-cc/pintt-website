/** 伺服器端渲染（讓搜尋引擎看得到內容）；資料一律從 public-api 取得，前端沒有資料庫權限。 */
const config = {
  output: "standalone",
  poweredByHeader: false,
  reactStrictMode: true,
  images: { unoptimized: true },
};
export default config;
