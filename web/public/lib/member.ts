import { useEffect, useState } from "react";
// 瀏覽器端呼叫會員 API（/api/m/*，由 Caddy 轉給 member-api）。改變狀態的請求一律帶 X-PinTT-CSRF。
export class MemberError extends Error {
  constructor(public status: number, message: string, public data: any = null) {
    super(message);
  }
}

export async function m<T = any>(method: string, path: string, body?: unknown): Promise<T> {
  const headers: Record<string, string> = { "X-PinTT-CSRF": "1" };
  if (body !== undefined) headers["Content-Type"] = "application/json";
  const res = await fetch("/api/m" + path, {
    method,
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
    credentials: "same-origin",
    cache: "no-store",
  });
  let data: any = null;
  try {
    data = await res.json();
  } catch {
    /* 非 JSON */
  }
  if (res.ok) return data as T;
  throw new MemberError(res.status, data?.message ?? (res.status === 429 ? "請稍後再試" : `發生錯誤（${res.status}）`), data);
}

// 同一個分頁裡換頁時沿用上次的結果：回上一頁時列表能馬上畫出來，才捲得回原本的位置。
// 只存在記憶體（重新整理就沒了），畫面先用舊的，背景再向伺服器確認。
let lastMe: MemberMe | null | undefined;
export const knownMe = () => lastMe;
let meLoading: Promise<MemberMe | null> | null = null;
/**
 * 目前登入的會員（沒登入是 null）。同一時間只送一個 /me：頁首、列表、文章頁同時要時共用同一個進行中的請求。
 * 暫時失敗（網路、5xx）不會把「已知有登入」改成沒登入，下一次呼叫會再問一次。
 */
export function loadMe(): Promise<MemberMe | null> {
  if (meLoading) return meLoading;
  const p = m<MemberMe>("GET", "/me")
    .then((x) => (lastMe = x))
    .catch((e) => {
      // 401 = 確定沒登入；其他錯誤沿用上次知道的狀態
      if (e instanceof MemberError && e.status === 401) { memo.clear(); lastMe = null; }
      return lastMe ?? null;
    })
    .finally(() => { if (meLoading === p) meLoading = null; });
  meLoading = p;
  return p;
}
/** 登入、登出後：丟掉記住的狀態，下次 loadMe 重新問 */
export function forgetMe() {
  memo.clear();
  lastMe = undefined;
  meLoading = null;
  forgetListeners.forEach((f) => f());
}
/** 登入狀態改變時要跟著重來的（收藏：登入前存在瀏覽器，登入後存在帳戶） */
export const forgetListeners = new Set<() => void>();
const memo = new Map<string, { t: number; v: unknown }>();
/** 最近（maxAge 毫秒內）取過的結果 */
function cached<T>(key: string, maxAge = 10 * 60_000): T | undefined {
  const e = memo.get(key);
  return e && Date.now() - e.t < maxAge ? (e.v as T) : undefined;
}
function remember(key: string, v: unknown) {
  memo.delete(key);
  memo.set(key, { t: Date.now(), v });
  if (memo.size > 40) memo.delete(memo.keys().next().value!);
}

export type MemberMe = {
  username: string;
  created_at: string;
  recovery_codes_left: number;
  perms: Record<string, boolean>;
};

export const PERM_LABELS: [string, string][] = [
  ["alive_new", "還在 PTT 上、未滿 3 天的文章"],
  ["alive_old", "還在 PTT 上、滿 3 天的文章"],
  ["del_expired", "已被 PTT 過期清除的文章"],
  ["del_self", "作者自己刪除的文章"],
  ["del_mod", "板主刪除的文章"],
  ["del_unknown", "原因不明消失的文章"],
  ["images", "PinTT 備份的圖片"],
  ["board", "整個看板（不只爆文）"],
];

/** Next Pages Router 每次 push 都會產生新的 history key，返回／前進才沿用原本的 key。
 * 只在同一筆歷史、會員與權限都相同時還原列表，避免捲動還原後又被新文章推走。
 * 重新整理會清空記憶體；沒有 key 的瀏覽器照常讀取，不跨頁共用。 */
export function useMemberList<T>(me: MemberMe | null | undefined, path: string) {
  const entry = typeof window === "undefined" ? null : window.history.state?.key;
  const key = me && path ? JSON.stringify([entry, me.username, me.created_at, Object.keys(me.perms).filter(k => me.perms[k]).sort(), path]) : "";
  const [result, setResult] = useState<{ key: string; data?: T; error?: MemberError } | null>(null);
  const current = result?.key === key ? result : null;
  // 在第一次 render 就還原完整列表，讓 Next 可以捲到原本的位置。
  const data = current?.data ?? (entry && key ? cached<T>(key, Infinity) : undefined);
  useEffect(() => {
    if (!key || (entry && cached<T>(key, Infinity))) return;
    let live = true;
    setResult(null);
    m<T>("GET", path).then((d) => {
      if (!live) return;
      if (entry) remember(key, d);
      setResult({ key, data: d });
    }).catch((error: MemberError) => { if (live) setResult({ key, error }); });
    return () => { live = false; };
  }, [entry, key, path]);
  return { data, error: current?.error };
}
