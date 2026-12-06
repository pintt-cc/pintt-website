// 熱度曲線：快照記錄的淨推文數（發文後 24 小時內）
export default function Sparkline({ points, w = 86, h = 30 }: { points: [string, number][]; w?: number; h?: number }) {
  const vals = [0, ...points.map((p) => p[1])];
  const max = Math.max(1, ...vals);
  const min = Math.min(0, ...vals);
  const xy = vals.map((v, i) => {
    const x = vals.length === 1 ? w / 2 : 1 + (i * (w - 2)) / (vals.length - 1);
    const y = h - 2 - ((v - min) / (max - min)) * (h - 6);
    return `${x.toFixed(1)},${y.toFixed(1)}`;
  });
  const last = vals[vals.length - 1];
  return (
    <svg width={w} height={h} viewBox={`0 0 ${w} ${h}`} role="img" aria-label={`熱度：淨推文 0 → ${last}`}>
      <polyline points={`1,${h} ${xy.join(" ")} ${w - 1},${h}`} fill="var(--spark-fill)" stroke="none" />
      <polyline points={xy.join(" ")} fill="none" stroke="var(--hot)" strokeWidth="1.8" strokeLinejoin="round" strokeLinecap="round" />
    </svg>
  );
}
