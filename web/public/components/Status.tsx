import { fmtTime as fmt } from "@/lib/format";
import Link from "next/link";
import Layout from "./Layout";
import Logo from "./Logo";
import { UnlockCard } from "./MemberBoard";

type Kind = "maintenance" | "notfound" | "expired" | "error" | "loading" | "unlock" | "locked" | "removed" | "restoring";

const TITLE: Record<Kind, string> = {
  loading: "載入中",
  maintenance: "維護中",
  notfound: "找不到這篇",
  expired: "已超過公開期間",
  error: "暫時無法顯示",
  unlock: "請註冊並登入以解鎖更多文章",
  locked: "目前還不能檢視",
  removed: "此文章已在 PTT 上移除",
  restoring: "正在從冷儲存還原",
};


/** 維護中、找不到、需要登入、沒有權限、暫時錯誤共用的畫面 */
export default function Status({ kind, bbs, message, endsAt }: {
  kind: Kind; bbs: boolean; message?: string; endsAt?: string | null;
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
            {kind === "notfound" && "可能推文還沒超過 5 則、作者已在定案前刪文，或已應要求移除。"}
            {kind === "expired" && "PinTT 只展示近期的熱門文章，這篇已超過展示期間。歡迎到 PTT 原站閱讀。"}
            {kind === "locked" && message}
            {kind === "restoring" && (message || "這篇是舊文，正在從冷儲存還原…")}
            {kind === "restoring" && <><br />舊文排隊取回，完成後這頁會自動顯示，請稍候。</>}
            {kind === "error" && "請稍後再試。"}
          </p>
        )}
        {(kind === "unlock" || kind === "notfound" || kind === "expired") && <UnlockCard />}
        {kind !== "maintenance" && kind !== "loading" && <Link href="/" className="btn">回首頁</Link>}
      </div>
    </Layout>
  );
}
