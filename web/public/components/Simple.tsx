// 會員頁面共用的外框（不用伺服器端資料）
import type { ReactNode } from "react";
import Layout from "./Layout";

export default function Simple({ title, children }: { title: string; children: ReactNode }) {
  return (
    <Layout title={`${title} · PinTT`} bbs={false} noindex>
      <div className="wrap"><div className="form-box">{children}</div></div>
    </Layout>
  );
}
