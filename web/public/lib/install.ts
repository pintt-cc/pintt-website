// 加到主畫面（PWA）：支援的瀏覽器（Android／電腦版 Chrome、Edge）會給安裝事件，留著等使用者按頁尾的「加到主畫面」
type InstallEvent = Event & { prompt: () => Promise<unknown> };
let saved: InstallEvent | null = null;

/** 整個網站只掛一次（_app）；事件在每次整頁載入時最多來一次，換頁不會再來 */
export function watchInstall() {
  const keep = (e: Event) => { e.preventDefault(); saved = e as InstallEvent; };
  const done = () => { saved = null; };
  window.addEventListener("beforeinstallprompt", keep);
  window.addEventListener("appinstalled", done);
  return () => {
    window.removeEventListener("beforeinstallprompt", keep);
    window.removeEventListener("appinstalled", done);
  };
}

/** 叫出瀏覽器的安裝視窗；沒有事件可用時回 false（改看說明）。同一個事件只能用一次 */
export function promptInstall(): boolean {
  const e = saved;
  if (!e) return false;
  saved = null;
  e.prompt().catch(() => {});
  return true;
}
