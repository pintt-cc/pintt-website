-- 0057：補舊文全自動三階段狀態（第 1 階段小板全收 → 第 2 階段大板高推文 → 第 3 階段補集收尾）
--
-- stage2_start_page：大板進入第 2 階段時的頁碼起點；第 2 階段翻完後 next_page 回到這裡，
--                    第 3 階段只補 nrec < stage2_min_push 的補集文章，避免重抓已進冷儲存的舊文。
-- high_done_at     ：第 2 階段（高推文）已翻到最舊的時間。
ALTER TABLE archive.backfill_boards
  ADD COLUMN IF NOT EXISTS stage2_start_page integer CHECK (stage2_start_page >= 0),
  ADD COLUMN IF NOT EXISTS high_done_at timestamp with time zone;
