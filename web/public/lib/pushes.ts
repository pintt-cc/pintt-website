// PTT 會把長推文切成好幾行（第一行「推／噓」、後面接「→」），中間還可能夾著別人的推文。
// 公開頁把「同一個 ID、同一分鐘」的接續推文合併回一則顯示（後台維持原樣）。
export type RawPush = { tag: string; user: string | null; content: string | null; time: string; masked: boolean; op?: boolean; uk?: string | null };
export type MergedPush = RawPush & { floor: number; parts: number };

// 網址只收 ASCII（見 format.ts 的 URL_PATTERN）：結尾是中文的就不是「被切斷的網址」
const URL_TAIL = /https?:\/\/[!-~]*$/;
const URL_CHARS = /^[A-Za-z0-9\-._~:/?#[\]@!$&'()*+,;=%]/;

// 網址已經完整（以圖片、影片、網頁副檔名結尾）
const URL_COMPLETE = /\.(jpe?g|png|gif|webp|bmp|svg|mp4|webm|gifv|html?)$/i;

function join(a: string, b: string) {
  // 下一行是另一個網址：一定要分開，不能接成一個網址
  if (/^https?:\/\//i.test(b)) return `${a} ${b}`;
  const tail = URL_TAIL.exec(a)?.[0];
  // 網址被切成兩行：直接接回去，不能補空白（網址已經完整的就不接）
  if (tail && URL_CHARS.test(b) && !URL_COMPLETE.test(tail)) return a + b;
  if (tail) return `${a} ${b}`;
  // 中文直接接；英數字之間補一個空白，避免黏在一起
  return /[A-Za-z0-9]$/.test(a) && /^[A-Za-z0-9]/.test(b) ? `${a} ${b}` : a + b;
}

export function mergePushes(list: RawPush[]): MergedPush[] {
  const out: MergedPush[] = [];
  const open = new Map<string, number>();
  list.forEach((p, i) => {
    if (!p.masked && p.user) {
      const key = `${p.uk ?? p.user}\u0000${p.time.trim()}`;
      const j = open.get(key);
      if (j !== undefined && (p.tag === "→" || p.tag === out[j].tag)) {
        out[j] = { ...out[j], content: join(out[j].content ?? "", (p.content ?? "").trim()), parts: out[j].parts + 1 };
        return;
      }
      open.set(key, out.length);
    }
    out.push({ ...p, content: p.content?.trim() ?? null, floor: i + 1, parts: 1 });
  });
  return out;
}
