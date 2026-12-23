// 倒序回應的測試（審查 P2-26、P2-27、P2-28）。沒有測試框架，用 Node 內建的 assert 直接跑：
//   docker run --rm -v "$PWD/web/admin":/w -w /w node:26.14.0-bookworm-slim node tests/latest.test.mjs
// 用假的 API（可以指定每個要求多久後回、成功或失敗）驅動和頁面相同的流程：送出前 begin()，回來時 fresh() 才採用。
import assert from "node:assert/strict";
import { latestGate, shownFor } from "../lib/gate.ts";

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
/** 假 API：ms 毫秒後回 value；fail = 回錯誤 */
const api = async (value, ms, fail = false) => {
  await sleep(ms);
  if (fail) throw new Error(`${value} 失敗`);
  return value;
};

/** 和頁面一樣的載入流程：畫面狀態只在 fresh() 時更新 */
function screen() {
  const begin = latestGate();
  const state = { shown: null, error: "" };
  const load = (value, ms, fail = false) => {
    const fresh = begin();
    state.shown = null; // 切換時先清掉舊的
    return api(value, ms, fail).then(
      (v) => { if (fresh()) { state.shown = v; state.error = ""; } },
      (e) => { if (fresh()) state.error = e.message; },
    );
  };
  return { state, load };
}

// 先選 A 再選 B，A 比較晚回來：畫面是 B
{
  const { state, load } = screen();
  await Promise.all([load("A", 60), load("B", 10)]);
  assert.equal(state.shown, "B", "晚回來的 A 不能蓋掉 B");
}
// 正常順序
{
  const { state, load } = screen();
  await load("A", 5);
  await load("B", 5);
  assert.equal(state.shown, "B");
}
// 先選 A 再選 B，B 失敗、A 之後才回來：不能顯示 A，而且看得到 B 的錯誤
{
  const { state, load } = screen();
  await Promise.all([load("A", 60), load("B", 10, true)]);
  assert.equal(state.shown, null, "B 失敗時不能留著或補上 A 的內容");
  assert.equal(state.error, "B 失敗");
}
// 舊要求的失敗不能蓋掉新畫面
{
  const { state, load } = screen();
  await Promise.all([load("A", 60, true), load("B", 10)]);
  assert.equal(state.shown, "B");
  assert.equal(state.error, "");
}
// 選了時間點之後切回「最新版」（不送要求，但要讓進行中的那個作廢）
{
  const begin = latestGate();
  let shown = null;
  const fresh = begin();
  const pending = api("舊時間點", 30).then((v) => { if (fresh()) shown = v; });
  begin(); // 切回最新版
  await pending;
  assert.equal(shown, null, "切回最新版之後，舊時間點的回應不能再出現");
}
// 會員頁：修改 A 之後等 PATCH，期間點了 B；A 的更新完成後不能把詳情搶回 A
{
  const begin = latestGate();
  let wanted = null;
  let detail = null;
  const open = (id, ms) => {
    wanted = id;
    const fresh = begin();
    detail = null;
    return sleep(ms).then(() => { if (fresh()) detail = id; });
  };
  const update = async (target, patchMs) => {
    await sleep(patchMs);
    if (wanted === target) await open(target, 5);
  };
  await open(1, 5);
  const saving = update(1, 50); // A 的 PATCH 慢回
  await sleep(10);
  await open(2, 5); // 這時候點了 B
  await saving;
  assert.equal(detail, 2, "最後點的是 B，詳情區要留在 B");
  // 沒有切換的話，更新完會重新載入同一位
  await update(2, 5);
  assert.equal(detail, 2);
  // 連點 A、B，A 比較晚回來
  await Promise.all([open(1, 40), open(2, 5)]);
  assert.equal(detail, 2);
}
// 列表頁：POST 等待期間翻了頁，完成後重新整理的是「現在」的頁，而且舊頁的回應不會蓋上來
{
  const begin = latestGate();
  const view = { status: "open", offset: 0 };
  let shown = "";
  const load = (ms) => {
    const key = `${view.status}@${view.offset}`;
    const fresh = begin();
    return sleep(ms).then(() => { if (fresh()) shown = key; });
  };
  const first = load(60); // 第一頁的 GET 很慢
  view.offset = 50;
  await load(5); // 翻到第二頁
  await first;
  assert.equal(shown, "open@50", "兩次 GET 倒序：畫面是後來選的那一頁");
  const act = async () => { await sleep(30); await load(5); }; // 送出動作，完成後重新整理
  const acting = act();
  view.status = "approved"; view.offset = 0;
  await load(5); // 等待期間切了篩選
  await acting;
  assert.equal(shown, "approved@0", "動作完成後整理的是目前的篩選，不是按下按鈕當時的");
}
// 複查 04j：A 載入成功 → 切到 B，等待中 → B 回 503。等待中與失敗後都不能看到（也就不能操作）A 的列
{
  const begin = latestGate();
  const view = { status: "pending", offset: 0 };
  const keyOf = () => `${view.status}@${view.offset}`;
  let list = null;
  let error = "";
  const load = (ms, fail = false) => {
    const key = keyOf();
    const fresh = begin();
    error = "";
    return api(`ROW${view.status}`, ms, fail).then(
      (row) => { if (fresh()) list = { key, items: [row] }; },
      (e) => { if (fresh()) { list = null; error = e.message; } },
    );
  };
  const rows = () => shownFor(list, keyOf());

  await load(5);
  assert.deepEqual(rows(), ["ROWpending"], "A 載入成功");
  view.status = "active"; // 切到「已啟用」
  const pending = load(40, true); // 新的 GET 很慢，最後 503
  assert.equal(rows(), null, "切換的當下舊列就不能再顯示");
  await sleep(10);
  assert.equal(rows(), null, "等待中仍然沒有舊列");
  await pending;
  assert.equal(rows(), null, "失敗後也沒有舊列可以操作");
  assert.equal(error, "ROWactive 失敗");
  // 切回原本的條件：重新載入前同樣不顯示（上一份可能已經過時）；載入後才出現
  view.status = "pending";
  assert.equal(rows(), null);
  await load(5);
  assert.deepEqual(rows(), ["ROWpending"]);
  // 同一個條件下重新整理失敗（例如送出動作後）：原本的列也拿掉
  await load(5, true);
  assert.equal(rows(), null, "重新整理失敗時舊列不能留著");
  // 翻頁也是條件的一部分
  await load(5);
  view.offset = 50;
  assert.equal(rows(), null);
}
console.log("latest.test.mjs：全部通過");
