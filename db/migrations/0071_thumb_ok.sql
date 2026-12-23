-- 0071：卡片縮圖的「可不可以給」檢查改快（原本每次要掃過全部公開文章，約 1.5 秒；首頁最大的那張圖就卡在這裡）
-- 從縮圖的雜湊往回找：縮圖 → 圖片來源 → 文章連結 → 公開文章。規則同 pub.image_thumbs（只給公開文章用到、已備份的圖）。
CREATE VIEW pub.thumb_ok WITH (security_barrier = true) AS
SELECT t.sha256
  FROM archive.image_thumbs t
 WHERE EXISTS (SELECT 1
                 FROM archive.image_sources s
                 JOIN archive.article_links l ON l.url = s.url
                WHERE s.image_sha256 = t.sha256 AND s.variant = 'std' AND s.status = 'stored'
                  AND EXISTS (SELECT 1 FROM pub.articles a WHERE a.id = l.article_id));
GRANT SELECT ON pub.thumb_ok TO pintt_public;
