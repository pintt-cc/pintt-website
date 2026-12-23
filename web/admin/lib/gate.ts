/**
 * 只採用「最後一次送出的要求」的結果。
 *
 * 切換篩選、翻頁、連點兩筆資料時，先送出的要求可能比較晚回來；直接把回應塞進畫面，
 * 就會出現「選的是 B、顯示的卻是 A」。用法：
 *
 *   const fresh = begin();              // 每次送出要求前呼叫
 *   get(url).then((r) => { if (fresh()) setData(r); });
 *
 * 之後又呼叫過 begin() 的話，舊的 fresh() 會回 false，那個回應（成功或失敗）就丟掉。
 */
export function latestGate(): () => () => boolean {
  let seq = 0;
  return () => {
    const mine = ++seq;
    return () => mine === seq;
  };
}

/**
 * 列表結果要和「它是用哪個查詢條件拿到的」綁在一起：條件和目前畫面不同就當成還沒有資料。
 *
 * 只擋晚回來的回應不夠——切換篩選後、新資料回來之前（或新的要求失敗時），畫面上還留著上一個條件的列，
 * 列上的操作按鈕卻已經是新條件的動作，按下去會對錯的資料動手。
 */
export function shownFor<T>(list: { key: string; items: T[] } | null, key: string): T[] | null {
  return list && list.key === key ? list.items : null;
}
