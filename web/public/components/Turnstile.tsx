// Cloudflare Turnstile（擋機器人註冊）。site key 沒設定時不顯示（內網測試）。
import { useEffect, useRef } from "react";

declare global {
  interface Window {
    turnstile?: { render: (el: HTMLElement, opts: Record<string, unknown>) => string; reset: (id: string) => void; remove: (id: string) => void };
  }
}

let script: Promise<void> | undefined;

function loadScript(): Promise<void> {
  if (window.turnstile) return Promise.resolve();
  script ??= new Promise<void>((resolve, reject) => {
    const tag = document.createElement("script");
    tag.src = "https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit";
    tag.async = true;
    tag.onload = () => resolve();
    tag.onerror = () => {
      tag.remove();
      reject(new Error("無法載入驗證"));
    };
    document.head.appendChild(tag);
  }).catch((error) => { script = undefined; throw error; });
  return script;
}

export default function Turnstile({ siteKey, onToken, resetCount }: {
  siteKey: string; onToken: (t: string) => void; resetCount: number;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const widget = useRef<string | undefined>(undefined);
  const lastReset = useRef(resetCount);
  useEffect(() => {
    if (!siteKey || !ref.current) return;
    const el = ref.current;
    let active = true;
    const setToken = (token: string) => { if (active) onToken(token); };
    const reset = () => {
      setToken("");
      if (active && widget.current !== undefined) window.turnstile?.reset(widget.current);
    };
    loadScript().then(() => {
      if (!active) return;
      widget.current = window.turnstile?.render(el, {
        sitekey: siteKey, callback: setToken, "expired-callback": reset,
        "error-callback": () => setToken(""),
      });
    }).catch(() => setToken(""));
    return () => {
      active = false;
      if (widget.current !== undefined) window.turnstile?.remove(widget.current);
      widget.current = undefined;
    };
  }, [siteKey, onToken]);

  useEffect(() => {
    if (lastReset.current === resetCount) return;
    lastReset.current = resetCount;
    onToken("");
    if (widget.current !== undefined) window.turnstile?.reset(widget.current);
  }, [onToken, resetCount]);

  return siteKey ? <div ref={ref} style={{ minHeight: 65 }} /> : null;
}
