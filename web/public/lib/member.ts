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
