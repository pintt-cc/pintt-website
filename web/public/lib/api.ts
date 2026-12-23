// 伺服器端呼叫 public-api。把 Caddy 給的用戶端 IP 與瀏覽器資訊轉交（流量限制、維護模式、瀏覽紀錄用）。
import type { IncomingMessage } from "http";

const BASE = process.env.PUBLIC_API ?? "http://public-api:8082";

export type ApiResult<T> =
  | { kind: "ok"; data: T }
  | { kind: "maintenance"; message: string; ends_at: string | null }
  | { kind: "notfound" }
  | { kind: "expired" }
  | { kind: "error"; status: number };

export async function api<T>(req: IncomingMessage, path: string): Promise<ApiResult<T>> {
  const headers: Record<string, string> = {};
  const ip = req.headers["x-real-ip"];
  if (typeof ip === "string") headers["x-real-ip"] = ip;
  const ua = req.headers["user-agent"];
  if (typeof ua === "string") headers["user-agent"] = ua.slice(0, 300);
  const search = path.startsWith("/api/search?");
  try {
    const res = await fetch(BASE + path, { headers, cache: "no-store", signal: AbortSignal.timeout(search ? 25000 : 10000) });
    if (res.ok) return { kind: "ok", data: (await res.json()) as T };
    if (res.status === 503) {
      const b = await res.json().catch(() => null);
      if (b?.maintenance) return { kind: "maintenance", message: b.maintenance.message, ends_at: b.maintenance.ends_at };
    }
    if (res.status === 404) return { kind: "notfound" };
    if (res.status === 410) return { kind: "expired" };
    return { kind: "error", status: res.status };
  } catch (e) {
    return { kind: "error", status: search && e instanceof Error && e.name === "TimeoutError" ? 504 : 502 };
  }
}

export function bbsFromCookie(req: IncomingMessage): boolean {
  return /(?:^|;\s*)bbs=1(?:;|$)/.test(req.headers.cookie ?? "");
}
