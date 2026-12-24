// 網址上的代號：梗圖頁 /meme/<代號>、連結頁 /link/<代號>。
// 資料庫的編號是流水號；這裡把它打散成 8 個字（小寫英文與數字，沒有 l、o、0、1），同一個編號永遠是同一個代號，也換得回來。
// 和 crates/common/src/slug.rs 是同一套算法（固定常數的四輪 Feistel 置換，40 位元），兩邊的測試用同一組對照值。
// 這不是加密，目的只是網址不要是流水號。
const ALPHABET = "abcdefghijkmnpqrstuvwxyz23456789";
const KEYS = {
  meme: [0x6d656d65, 0x1b873593, 0xcc9e2d51, 0x27d4eb2f],
  link: [0x6c696e6b, 0x165667b1, 0xd3a2646c, 0xfd7046c5],
} as const;
export type SlugKind = keyof typeof KEYS;
const MAX = 2 ** 40 - 1;
const HALF = 2 ** 20;

function f(x: number, k: number): number {
  let v = Math.imul((x + k) | 0, 0x9e3779b1) >>> 0;
  v = (v ^ (v >>> 15)) >>> 0;
  v = Math.imul(v, 0x85ebca77) >>> 0;
  v = (v ^ (v >>> 13)) >>> 0;
  return v & 0xfffff;
}

/** 編號 → 代號（編號要是 1 到 2^40 − 1 的整數，否則回 null） */
export function slugOf(kind: SlugKind, id: number): string | null {
  if (!Number.isInteger(id) || id < 1 || id > MAX) return null;
  let l = Math.floor(id / HALF), r = id % HALF;
  for (const k of KEYS[kind]) [l, r] = [r, (l ^ f(r, k)) >>> 0];
  let out = "";
  for (const half of [l, r]) for (const shift of [15, 10, 5, 0]) out += ALPHABET[(half >>> shift) & 31];
  return out;
}

/** 代號 → 編號；不是合法代號回 null */
export function idOf(kind: SlugKind, slug: string): number | null {
  if (slug.length !== 8) return null;
  const halves = [0, 0];
  for (let i = 0; i < 8; i++) {
    const v = ALPHABET.indexOf(slug[i]);
    if (v < 0) return null;
    halves[i >> 2] = halves[i >> 2] * 32 + v;
  }
  let [l, r] = halves;
  for (const k of [...KEYS[kind]].reverse()) [l, r] = [(r ^ f(l, k)) >>> 0, l];
  const id = l * HALF + r;
  return id >= 1 && id <= MAX ? id : null;
}

/** 舊網址上的流水號（最多 7 位數字；8 個字的一律當代號） */
export function legacyNumber(s: string): number | null {
  return /^[1-9]\d{0,6}$/.test(s) ? Number(s) : null;
}
