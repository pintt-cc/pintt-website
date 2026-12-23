// 下拉式選單（排序、時間範圍）：自己畫的，不用瀏覽器原生的 select。選項是一般連結，可以用新分頁開。
// Safari 點按鈕不會給焦點，所以自己給，鍵盤才能接著操作
// 鍵盤：↓ 打開並移到選項、↑↓ Home End 移動、Esc 關閉；點外面或移開焦點也會關
import Link from "next/link";
import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react";

export type Option = { key: string; label: string; href: string };

export default function Dropdown({ label, value, options }: { label: string; value: string; options: Option[] }) {
  const [open, setOpen] = useState(false);
  const [right, setRight] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const btn = useRef<HTMLButtonElement>(null);
  const id = useId();
  const links = () => Array.from(box.current?.querySelectorAll<HTMLAnchorElement>(".dd-menu a") ?? []);
  const show = (focus = false) => {
    // 靠右邊的時候改成右緣對齊，不超出畫面
    const r = btn.current?.getBoundingClientRect();
    setRight(!!r && r.left + 168 > document.documentElement.clientWidth);
    setOpen(true);
    if (focus) requestAnimationFrame(() => { const l = links(); (l.find((a) => a.getAttribute("aria-current")) ?? l[0])?.focus(); });
  };
  useEffect(() => {
    if (!open) return;
    const out = (e: PointerEvent) => { if (!box.current?.contains(e.target as Node)) setOpen(false); };
    document.addEventListener("pointerdown", out);
    return () => document.removeEventListener("pointerdown", out);
  }, [open]);
  const onKey = (e: KeyboardEvent) => {
    if (e.key === "Escape" && open) { e.preventDefault(); setOpen(false); btn.current?.focus(); return; }
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(e.key)) return;
    e.preventDefault();
    if (!open) return show(true);
    const l = links(), at = l.indexOf(document.activeElement as HTMLAnchorElement);
    const to = e.key === "Home" ? 0 : e.key === "End" ? l.length - 1 : e.key === "ArrowDown" ? (at + 1) % l.length : (at <= 0 ? l.length : at) - 1;
    l[to]?.focus();
  };
  const now = options.find((o) => o.key === value) ?? options[0];
  return (
    <div className={"dd" + (open ? " open" : "")} ref={box} onKeyDown={onKey}
         onBlur={(e) => { if (e.relatedTarget && !box.current?.contains(e.relatedTarget as Node)) setOpen(false); }}>
      <button type="button" className="dd-btn" ref={btn} aria-expanded={open} aria-controls={id} aria-label={`${label}：${now.label}`} onClick={(e) => { e.currentTarget.focus(); if (open) setOpen(false); else show(); }}>
        {now.label}
        <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="3" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="m5 9 7 7 7-7" /></svg>
      </button>
      <nav className={"dd-menu" + (right ? " right" : "")} id={id} aria-label={label} hidden={!open}>
        {options.map((o) => (
          <Link key={o.key} href={o.href} aria-current={o.key === value ? "true" : undefined} onClick={() => { setOpen(false); btn.current?.focus(); }}>
            {o.label}
            {o.key === value && <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="m5 12.5 4.5 4.5L19 7.5" /></svg>}
          </Link>
        ))}
      </nav>
    </div>
  );
}
