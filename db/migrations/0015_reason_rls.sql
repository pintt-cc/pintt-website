-- 0015：已刪除（私有）的文章也要能記錄刪除原因。
-- 原本的 RLS 只讓爬蟲更新觀察中／已公開的文章；這裡只放寬「已刪除」的列，欄位仍受欄位權限限制
-- （爬蟲只能改刪除原因等擷取欄位，改不了狀態以外的後台欄位）。
CREATE POLICY crawler_update_deleted ON archive.articles FOR UPDATE TO pintt_crawler
    USING (state = 'deleted') WITH CHECK (state = 'deleted');
