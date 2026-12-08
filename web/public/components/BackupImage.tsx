// 本站備份的圖片（只有「看我們備份的圖片」權限的會員）：原圖載入失敗時改顯示備份。
// 圖片可能只在冷備份（異地），要先取回：會員 API 回 202 時顯示「正在從冷備份還原…」，每 10 秒再問一次。
import { createContext, useContext, useEffect, useState } from "react";

/** 原圖網址 → 備份圖片 ID；null = 沒有權限或還沒載入 */
export const BackupContext = createContext<Map<string, string> | null>(null);

export function useBackupId(url: string): string | null {
  return useContext(BackupContext)?.get(url) ?? null;
}

const POLL_MS = 10_000;
const MAX_POLLS = 60; // 最多等 10 分鐘

export default function BackupImage({ id, small = false }: { id: string; small?: boolean }) {
  const [state, setState] = useState<"loading" | "restoring" | "ready" | "failed">("loading");
  useEffect(() => {
    let stop = false;
    let n = 0;
    const check = async () => {
      try {
        const res = await fetch(`/api/m/img/${id}`, { method: "GET", credentials: "same-origin", cache: "no-store" });
        if (stop) return;
        if (res.status === 200) return setState("ready");
        if (res.status === 202 && ++n < MAX_POLLS) {
          setState("restoring");
          setTimeout(check, POLL_MS);
          return;
        }
        setState("failed");
      } catch {
        if (!stop) setState("failed");
      }
    };
    check();
    return () => { stop = true; };
  }, [id]);

  if (state === "failed") return null;
  if (state !== "ready") {
    return (
      <span className={"backup-wait" + (small ? " small" : "")} role="status">
        {state === "restoring" ? "正在從冷備份還原圖片…" : "載入備份圖片…"}
      </span>
    );
  }
  return (
    <span className={"backup-img" + (small ? " small" : "")}>
      {/* eslint-disable-next-line @next/next/no-img-element */}
      <img src={`/api/m/img/${id}`} alt="" loading="lazy" decoding="async" />
      {!small && <span className="backup-note">原圖已失效，顯示本站備份</span>}
    </span>
  );
}
