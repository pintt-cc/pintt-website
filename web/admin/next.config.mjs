/** 靜態輸出：沒有 Node 伺服器、沒有 Server Actions；所有權限檢查都在 Rust 後端。 */
const config = {
  output: "export",
  trailingSlash: true,
  poweredByHeader: false,
  reactStrictMode: true,
  images: { unoptimized: true },
};
export default config;
