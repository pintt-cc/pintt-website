// 後台 API 呼叫。所有改變狀態的請求都帶 X-Pintt-CSRF（後端要求）。

export class ApiError extends Error {
  constructor(public status: number, public code: string, message: string) {
    super(message);
  }
}

type ReauthHandler = () => Promise<boolean>;
let reauthHandler: ReauthHandler | null = null;
/** 由版面元件註冊：遇到 reauth_required 時跳出輸入 TOTP 的視窗 */
export function setReauthHandler(h: ReauthHandler | null) {
  reauthHandler = h;
}

export async function api<T = any>(method: string, path: string, body?: unknown, retried = false): Promise<T> {
  const headers: Record<string, string> = { "X-Pintt-CSRF": "1" };
  if (body !== undefined) headers["Content-Type"] = "application/json";
  const res = await fetch("/api" + path, {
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
  const code = data?.error ?? "error";
  const message = data?.message ?? `HTTP ${res.status}`;
  if (res.status === 403 && message === "reauth_required" && !retried && reauthHandler) {
    if (await reauthHandler()) return api<T>(method, path, body, true);
  }
  if (res.status === 401 && typeof window !== "undefined" && !path.startsWith("/auth/")) {
    window.location.href = "/login/";
  }
  if (res.status === 403 && message === "must_change_password" && typeof window !== "undefined") {
    window.location.href = "/password/";
  }
  throw new ApiError(res.status, code, message);
}

export const get = <T = any>(p: string) => api<T>("GET", p);
export const post = <T = any>(p: string, b: unknown = {}) => api<T>("POST", p, b);
export const put = <T = any>(p: string, b: unknown) => api<T>("PUT", p, b);
export const patch = <T = any>(p: string, b: unknown) => api<T>("PATCH", p, b);
export const del = <T = any>(p: string) => api<T>("DELETE", p);

export function fmtTime(s?: string | null) {
  if (!s) return "—";
  return new Date(s).toLocaleString("zh-TW", { hour12: false });
}

export function fmtBytes(n?: number | null) {
  if (n == null) return "—";
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  let v = n;
  while (v >= 1024 && i < u.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v.toFixed(i ? 1 : 0)} ${u[i]}`;
}

export const STATE_LABEL: Record<string, string> = {
  watching: "觀察中",
  public: "已公開",
  deleted: "已刪除（私有）",
  taken_down: "已撤下",
  purged: "已清除",
};

/** 文章列表最後一次的網址（含篩選與頁數），讓「回文章列表」回到原本那一頁 */
export const LIST_KEY = "pintt.articles.href";
export function listBackHref() {
  try {
    return sessionStorage.getItem(LIST_KEY) || "/articles/";
  } catch {
    return "/articles/";
  }
}
