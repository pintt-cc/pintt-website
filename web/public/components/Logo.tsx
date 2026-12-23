// PinTT 像素 Logo：BBS「▀」半格方塊拼字，「i」是一根圖釘（Pin＝釘住保存）。
import type { CSSProperties } from "react";

const G: Record<string, string[]> = {
  P: ["11110", "10001", "10001", "11110", "10000", "10000", "10000"],
  pin: ["0hhh0", "hwhhh", "hhhhh", "0hhh0", "00g00", "00g00", "00g00"],
  n: ["00000", "00000", "11110", "10001", "10001", "10001", "10001"],
  T: ["ttttt", "00t00", "00t00", "00t00", "00t00", "00t00", "00t00"],
};

function layout(word: string[]) {
  const rows: string[] = Array(7).fill("");
  word.forEach((g, i) => {
    for (let r = 0; r < 7; r++) rows[r] += G[g][r] + (i < word.length - 1 ? "0" : "");
  });
  return rows;
}

const WORD = layout(["P", "pin", "n", "T", "T"]);
const ICON = layout(["pin"]);

export default function Logo({ cell = 4, icon = false, label = "PinTT" }: { cell?: number; icon?: boolean; label?: string }) {
  const rows = icon ? ICON : WORD;
  const cols = rows[0].length;
  const off = Math.max(1, Math.round(cell / 3));
  const style = {
    "--c": `${cell}px`,
    "--cols": cols,
    "--off": `${off}px`,
    width: "calc(var(--cols) * var(--c) + var(--off))",
    height: "calc(7 * var(--c) + var(--off))",
  } as CSSProperties;
  const cells = rows.join("").split("");
  return (
    <span className="logo" role="img" aria-label={label} style={style}>
      <span className="logo-grid logo-shadow" aria-hidden="true">
        {cells.map((ch, i) => <i key={i} className={ch === "0" ? "" : "on"} />)}
      </span>
      <span className="logo-grid" aria-hidden="true">
        {cells.map((ch, i) => <i key={i} className={ch === "0" ? "" : `c-${ch}`} />)}
      </span>
    </span>
  );
}
