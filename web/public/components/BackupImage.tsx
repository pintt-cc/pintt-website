// 本站備份的圖片（只有「看我們備份的圖片」權限的會員、而且這張圖有備份）：
// - 圖旁邊有「看本站備份／看原圖」切換，隨時可以手動切（原圖被換成「已移除」之類的替代圖時，網頁分辨不出來）
// - 原圖載入失敗時，原位置顯示「原圖已失效 · 顯示本站備份」按鈕，按了才載入（不自動替換原圖）
// 圖片可能只在冷儲存（WebDAV），要先取回：會員 API 回 202 時顯示「正在從冷儲存還原…」，每 10 秒再問一次。
import { createContext, useContext, useEffect, useState } from "react";

/** 原圖網址 → 備份圖片網址；null = 沒有權限或還沒載入 */
export const BackupContext = createContext<Map<string, string> | null>(null);

export function useBackupUrl(url: string): string | null {
  return useContext(BackupContext)?.get(url) ?? null;
}

const POLL_MS = 10_000;
const MAX_POLLS = 60; // 最多等 10 分鐘

/**
 * start = 一出現就載入（使用者已經按了切換）；否則先顯示按鈕。
 * 每一輪只送一個請求：202（還在從冷儲存取回）才排下一輪（每 10 秒，最多 60 次）；200 把回應內容直接拿來顯示（Blob），
 * 圖片本體只下載一次。內容壞掉、解不出來不會自動重抓，顯示錯誤與「再試一次」。
 * 換一張圖或元件拿掉時：取消進行中的請求與排定的重試，釋放用過的 Blob 網址。
 */
export default function BackupImage({ url: endpoint, small = false, start = false }: { url: string; small?: boolean; start?: boolean }) {
  const [started, setStarted] = useState(start);
  const [state, setState] = useState<"loading" | "restoring" | "ready" | "failed">("loading");
  const [src, setSrc] = useState<string | null>(null);
  // 按「再試一次」換一個數字，重新跑一輪
  const [round, setRound] = useState(0);
  useEffect(() => {
    if (!started) return;
    const ctl = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    let url: string | null = null;
    let n = 0;
    setState("loading");
    setSrc(null);
    const check = async () => {
      try {
        const res = await fetch(endpoint, { method: "GET", credentials: "same-origin", cache: "no-store", signal: ctl.signal });
        if (res.status === 202) {
          res.body?.cancel().catch(() => {});
          if (++n >= MAX_POLLS) return setState("failed");
          setState("restoring");
          timer = setTimeout(check, POLL_MS);
          return;
        }
        if (res.status !== 200) return setState("failed");
        const blob = await res.blob();
        if (ctl.signal.aborted) return;
        url = URL.createObjectURL(blob);
        setSrc(url);
        setState("ready");
      } catch {
        if (!ctl.signal.aborted) setState("failed");
      }
    };
    check();
    return () => {
      ctl.abort();
      if (timer) clearTimeout(timer);
      if (url) URL.revokeObjectURL(url);
    };
  }, [endpoint, started, round]);

  if (!started) {
    return (
      <button type="button" className={"backup-wait backup-btn" + (small ? " small" : "")} onClick={() => setStarted(true)}>
        原圖已失效 · 顯示本站備份
      </button>
    );
  }
  if (state === "failed") {
    return (
      <span className={"backup-wait" + (small ? " small" : "")} role="status">
        備份圖片讀不到 <button type="button" className="linkish" onClick={() => setRound((x) => x + 1)}>再試一次</button>
      </span>
    );
  }
  if (state !== "ready" || !src) {
    return (
      <span className={"backup-wait" + (small ? " small" : "")} role="status">
        {state === "restoring" ? "正在從冷儲存還原圖片…" : "載入備份圖片…"}
      </span>
    );
  }
  return (
    <span className={"backup-img" + (small ? " small" : "")}>
      {/* 內容解不出來（壞圖）：不自動重抓，讓使用者決定要不要再試 */}
      {/* eslint-disable-next-line @next/next/no-img-element */}
      <img src={src} alt="" decoding="async" onError={() => setState("failed")} />
      {!small && <span className="backup-note">{start ? "本站備份" : "原圖已失效，顯示本站備份"}</span>}
    </span>
  );
}

/** 原圖／本站備份切換（只在有權限、而且這張圖有備份時顯示） */
export function BackupToggle({ on, onClick }: { on: boolean; onClick: () => void }) {
  return (
    <button type="button" className="bk-toggle" onClick={onClick} aria-pressed={on}>
      {on ? "看原圖" : "看本站備份"}
    </button>
  );
}
