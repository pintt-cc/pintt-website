import Link from "next/link";
import Layout from "./Layout";
import Logo from "./Logo";
import { UnlockCard } from "./MemberBoard";

type Kind = "maintenance" | "notfound" | "expired" | "error" | "loading" | "unlock" | "locked";

const TITLE: Record<Kind, string> = {
  loading: "載入中",
  maintenance: "維護中",
  notfound: "找不到這篇",
  expired: "已超過公開期間",
  error: "暫時無法顯示",
  unlock: "請註冊並登入以解鎖更多文章",
  locked: "目前還不能檢視",
};

const fmt = (iso: string) => new Date(iso).toLocaleString("zh-TW", { timeZone: "Asia/Taipei", hour12: false, month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit" });

/** 維護中、找不到、需要登入、沒有權限、暫時錯誤共用的畫面 */
export default function Status({ kind, bbs, message, endsAt, availableAt }: {
  kind: Kind; bbs: boolean; message?: string; endsAt?: string | null; availableAt?: string | null;
}) {
  const title = TITLE[kind];
  return (
    <Layout title={`${title} · PinTT`} bbs={bbs} noindex>
      <div className="center-box">
        <span className="logo-chip"><Logo cell={8} /></span>
        {/* 「請註冊並登入」只顯示解鎖卡片，不再重複標題 */}
        {kind !== "unlock" && <h1 style={{ margin: 0 }}>{title}</h1>}
        {kind !== "unlock" && (
          <p className="muted" style={{ margin: 0, lineHeight: 1.8 }}>
            {kind === "maintenance" && (message || "系統維護中，請稍後再來。")}
            {kind === "maintenance" && endsAt && <><br />預計 {fmt(endsAt)} 恢復</>}
            {kind === "notfound" && "可能還沒成為爆文、還沒到公開時間，或已應要求移除。"}
            {kind === "expired" && "PinTT 只展示近期的熱門文章，這篇已超過展示期間。歡迎到 PTT 原站閱讀。"}
            {kind === "locked" && message}
            {kind === "locked" && availableAt && <><br />預計 {fmt(availableAt)} 起可以檢視。</>}
            {kind === "error" && "請稍後再試。"}
          </p>
        )}
        {(kind === "unlock" || kind === "notfound" || kind === "expired") && <UnlockCard />}
        {kind !== "maintenance" && kind !== "loading" && <Link href="/" className="btn">回首頁</Link>}
      </div>
    </Layout>
  );
}
