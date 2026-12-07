import Link from "next/link";
import Layout from "./Layout";
import Logo from "./Logo";
import { UnlockCard } from "./MemberBoard";

/** 維護中、找不到、暫時錯誤共用的畫面 */
export default function Status({ kind, bbs, message, endsAt }: { kind: "maintenance" | "notfound" | "expired" | "error" | "loading"; bbs: boolean; message?: string; endsAt?: string | null }) {
  const title = kind === "loading" ? "載入中" : kind === "maintenance" ? "維護中" : kind === "notfound" ? "找不到這篇" : kind === "expired" ? "已超過公開期間" : "暫時無法顯示";
  return (
    <Layout title={`${title} · PinTT`} bbs={bbs} noindex>
      <div className="center-box">
        <span className="logo-chip"><Logo cell={8} /></span>
        <h1 style={{ margin: 0 }}>{title}</h1>
        <p className="muted" style={{ margin: 0, lineHeight: 1.8 }}>
          {kind === "maintenance" && (message || "系統維護中，請稍後再來。")}
          {kind === "maintenance" && endsAt && <><br />預計 {new Date(endsAt).toLocaleString("zh-TW", { timeZone: "Asia/Taipei", hour12: false })} 恢復</>}
          {kind === "notfound" && "可能還沒成為爆文、還沒到公開時間，或已應要求移除。"}
          {kind === "expired" && "PinTT 只展示近期的熱門文章，這篇已超過展示期間。歡迎到 PTT 原站閱讀。"}
          {kind === "error" && "請稍後再試。"}
        </p>
        {(kind === "notfound" || kind === "expired") && <UnlockCard />}
        {kind !== "maintenance" && kind !== "loading" && <Link href="/" className="btn">回首頁</Link>}
      </div>
    </Layout>
  );
}
