// 推文彈幕：按「彈幕」開始播放，變成「暫停」；每輪 1 分鐘，循環播放。編排方式見 lib/danmaku.ts。
// 彈幕浮在畫面上半部（頁首下方，固定定位：文章外層都沒有 transform，不會被框住），不擋點擊；捲動頁面時跟著畫面走。
// 播放中頁面右下角有小控制列（捲到看不到上方按鈕時也能暫停、關閉）。
import { useEffect, useMemo, useRef, useState } from "react";
import { LOOP_MS, place, timeline, type Placed } from "@/lib/danmaku";
import type { Push } from "@/lib/types";

type Phase = "idle" | "playing" | "paused";

type Engine = {
  layer: HTMLDivElement;
  plan: Placed[];
  next: number;
  clock: number; // 這一輪播到第幾毫秒
  last: number | null; // 上一個畫面的時間（performance.now）
  raf: number;
  anims: Set<Animation>;
  lineH: number;
  width: number;
  stale: boolean; // 視窗大小變了：下一輪重新分軌道
};

function geometry(bbs: boolean) {
  const header = document.querySelector(".header");
  const top = Math.max(0, header?.getBoundingClientRect().bottom ?? 0);
  const width = window.innerWidth;
  const height = Math.max(120, (window.innerHeight - top) * 0.55);
  const size = width < 720 ? 15 : 18;
  const lineH = Math.round(size * 1.55);
  const lanes = Math.max(3, Math.floor((height - 8) / lineH));
  const family = getComputedStyle(document.querySelector(".app") ?? document.body).fontFamily;
  const ctx = document.createElement("canvas").getContext("2d");
  const font = `700 ${size}px ${family}`;
  if (ctx) ctx.font = font;
  const measure = (s: string) => Math.ceil((ctx ? ctx.measureText(s).width : s.length * size) + (bbs ? 4 : 2));
  // 橫越整個畫面約 8 秒；窄螢幕不要慢到看不完、寬螢幕不要快到眼花
  const speed = Math.min(260, Math.max(110, width / 8));
  return { top, width, height, size, lineH, lanes, measure, speed, family };
}

export default function Danmaku({ postedTs, pushes, bbs }: { postedTs: string; pushes: Push[]; bbs: boolean }) {
  const bullets = useMemo(() => timeline(postedTs, pushes), [postedTs, pushes]);
  const [phase, setPhase] = useState<Phase>("idle");
  const [sec, setSec] = useState(0);
  const [box, setBox] = useState<{ top: number; height: number; size: number; family: string } | null>(null);
  const layerRef = useRef<HTMLDivElement | null>(null);
  const eng = useRef<Engine | null>(null);
  const phaseRef = useRef<Phase>("idle");
  phaseRef.current = phase;

  const layout = (e: Engine) => {
    const g = geometry(bbs);
    e.plan = place(bullets, g.measure, g.lanes, g.width, g.speed);
    e.lineH = g.lineH;
    e.width = g.width;
    e.stale = false;
    setBox({ top: g.top, height: g.height, size: g.size, family: g.family });
  };

  const spawn = (e: Engine, b: Placed) => {
    const el = document.createElement("span");
    el.className = `dm-b ${b.tag === "推" ? "dm-up" : b.tag === "噓" ? "dm-down" : "dm-arrow"}${b.op ? " dm-op" : ""}`;
    el.textContent = b.label;
    el.style.top = `${4 + b.lane * e.lineH}px`;
    el.style.left = `${e.width}px`;
    e.layer.appendChild(el);
    const anim = el.animate([{ transform: "translateX(0)" }, { transform: `translateX(${-(e.width + b.w)}px)` }], { duration: b.dur, easing: "linear" });
    // 畫面更新晚了幾毫秒：從應有的位置開始，不要整批擠在一起
    anim.currentTime = Math.min(b.dur, Math.max(0, e.clock - b.start));
    e.anims.add(anim);
    anim.onfinish = () => { e.anims.delete(anim); el.remove(); };
  };

  const tick = (now: number) => {
    const e = eng.current;
    if (!e) return;
    if (phaseRef.current === "playing" && !document.hidden) {
      // 切到別的分頁回來：最多補 0.1 秒，不一次噴出累積的彈幕
      const dt = e.last === null ? 0 : Math.min(100, now - e.last);
      e.clock += dt;
      if (e.clock >= LOOP_MS) {
        e.clock -= LOOP_MS;
        e.next = 0;
        if (e.stale) layout(e);
      }
      while (e.next < e.plan.length && e.plan[e.next].start <= e.clock) spawn(e, e.plan[e.next++]);
      setSec(Math.floor(e.clock / 1000));
    }
    e.last = now;
    e.raf = requestAnimationFrame(tick);
  };

  const stop = () => {
    const e = eng.current;
    if (!e) return;
    cancelAnimationFrame(e.raf);
    e.anims.forEach((a) => a.cancel());
    e.layer.replaceChildren();
    eng.current = null;
  };

  // 換文章、離開頁面：收掉
  useEffect(() => () => stop(), [bullets]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => { if (phase === "idle") setBox(null); }, [phase]);

  // 開始：等浮層掛上去（box 設好、portal 畫出來）再啟動
  useEffect(() => {
    if (phase !== "playing" || eng.current || !layerRef.current) return;
    const e: Engine = { layer: layerRef.current, plan: [], next: 0, clock: 0, last: null, raf: 0, anims: new Set(), lineH: 0, width: 0, stale: false };
    layout(e);
    eng.current = e;
    e.raf = requestAnimationFrame(tick);
  }); // eslint-disable-line react-hooks/exhaustive-deps

  // 暫停／繼續：飛行中的彈幕一起停、一起走；分頁切到背景時也先停住
  useEffect(() => {
    const sync = () => {
      const e = eng.current;
      if (!e) return;
      const run = phaseRef.current === "playing" && !document.hidden;
      e.anims.forEach((a) => (run ? a.play() : a.pause()));
      if (!run) e.last = null;
    };
    sync();
    document.addEventListener("visibilitychange", sync);
    return () => document.removeEventListener("visibilitychange", sync);
  }, [phase]);

  useEffect(() => {
    if (phase === "idle") return;
    const onResize = () => { if (eng.current) eng.current.stale = true; };
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, [phase]);

  if (bullets.length === 0) return null;

  const start = () => {
    if (phase === "idle") setBox(geometry(bbs));
    setPhase("playing");
  };
  const pause = () => setPhase("paused");
  const close = () => { stop(); setSec(0); setPhase("idle"); };
  const playing = phase === "playing";
  const icon = playing ? (
    <svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><rect x="6" y="4" width="4" height="16" rx="1" /><rect x="14" y="4" width="4" height="16" rx="1" /></svg>
  ) : (
    <svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M7 4.5v15a1 1 0 0 0 1.5.86l12-7.5a1 1 0 0 0 0-1.72l-12-7.5A1 1 0 0 0 7 4.5z" /></svg>
  );
  const label = playing ? "暫停" : phase === "paused" ? "繼續" : <><span className="hide-sm">推文</span>彈幕</>;
  const title = playing ? "暫停推文彈幕" : phase === "paused" ? "繼續播放推文彈幕" : "播放推文彈幕（每輪 1 分鐘，循環播放）";

  return (
    <>
      <button type="button" className={`bm dm-btn${phase !== "idle" ? " on" : ""}`} aria-pressed={playing} title={title} aria-label={title}
              onClick={(ev) => { ev.preventDefault(); (playing ? pause : start)(); }}>
        {icon}<span>{label}</span>
      </button>
      {box && (
        <>
          <div ref={layerRef} className="dm-layer" aria-hidden="true"
               style={{ top: box.top, height: box.height, fontSize: box.size, fontFamily: box.family }} />
          <div className="dm-ctl" role="group" aria-label="推文彈幕">
            <button type="button" onClick={playing ? pause : start} aria-label={title} title={title}>{icon}</button>
            <span className="dm-time">0:{String(sec).padStart(2, "0")} / 1:00</span>
            <button type="button" onClick={close} aria-label="關閉推文彈幕" title="關閉推文彈幕">
              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.5" strokeLinecap="round" aria-hidden="true"><path d="M6 6l12 12M18 6L6 18" /></svg>
            </button>
          </div>
        </>
      )}
    </>
  );
}
