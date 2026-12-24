// 直條圖（純 SVG，伺服器端就畫好）。一個或兩個數列：兩個時疊在一起（下面是 b，上面是 a − b），圖例由呼叫端放。
// 條寬最多 24、資料端圓角、條與條之間留空隙；格線與座標軸用淡色，文字一律用文字色（不跟著資料顏色）。
// 滑鼠停在某一條上顯示數值（<title>）；完整數字在下方可展開的表格裡。
export type Bar = { label: string; a: number; b?: number; tip: string };

/** 座標軸的上限與刻度：取整到 1、2、5 × 10ⁿ */
function scale(max: number): { top: number; ticks: number[] } {
  if (max <= 0) return { top: 1, ticks: [0, 1] };
  const raw = max / 3, pow = Math.pow(10, Math.floor(Math.log10(raw)));
  const step = Math.max(1, [1, 2, 5, 10].map((m) => m * pow).find((s) => s >= raw) ?? 10 * pow);
  const top = Math.ceil(max / step) * step;
  return { top, ticks: Array.from({ length: Math.round(top / step) + 1 }, (_, i) => i * step) };
}

export default function Bars({ data, every, label, h = 180 }: { data: Bar[]; every: number; label: string; h?: number }) {
  const W = 720, L = 40, R = 8, T = 10, B = 24;
  const { top, ticks } = scale(Math.max(0, ...data.map((d) => d.a)));
  const slot = (W - L - R) / Math.max(1, data.length);
  // 圖在寬螢幕上會放大約 1.5 倍：這裡的 16 大約是畫面上的 24px
  const bw = Math.min(16, Math.max(2, slot - 2));
  const y = (v: number) => T + (h - T - B) * (1 - v / top);
  // 上端圓角、底端貼齊基線的長條
  const bar = (x: number, v0: number, v1: number, round: boolean) => {
    const y1 = y(v1), y0 = y(v0), r = round ? Math.min(4, bw / 2, Math.max(0, y0 - y1)) : 0;
    return `M${x},${y0}V${y1 + r}Q${x},${y1} ${x + r},${y1}H${x + bw - r}Q${x + bw},${y1} ${x + bw},${y1 + r}V${y0}Z`;
  };
  return (
    <svg className="bars" viewBox={`0 0 ${W} ${h}`} role="img" aria-label={label} preserveAspectRatio="xMidYMid meet">
      {ticks.map((t) => (
        <g key={t}>
          <line x1={L} x2={W - R} y1={y(t)} y2={y(t)} className={t === 0 ? "axis" : "grid"} />
          <text x={L - 6} y={y(t) + 4} textAnchor="end" className="tick">{t.toLocaleString("en-US")}</text>
        </g>
      ))}
      {data.map((d, i) => {
        const x = L + i * slot + (slot - bw) / 2, b = Math.min(d.b ?? 0, d.a);
        // 兩段之間留 2px 的空隙（用畫面座標算）
        const gap = b > 0 && d.a > b ? (2 * top) / (h - T - B) : 0;
        return (
          <g key={i} className="bar">
            <title>{d.tip}</title>
            {/* 整個欄位都能感應滑鼠，不只是那一條 */}
            <rect x={L + i * slot} y={T} width={slot} height={h - T - B} fill="transparent" />
            {b > 0 && <path d={bar(x, 0, b, d.a <= b)} className="s2" />}
            {d.a > b && d.a - b > gap && <path d={bar(x, b + gap, d.a, true)} className="s1" />}
            {i % every === 0 && <text x={x + bw / 2} y={h - 6} textAnchor="middle" className="tick">{d.label}</text>}
          </g>
        );
      })}
    </svg>
  );
}
