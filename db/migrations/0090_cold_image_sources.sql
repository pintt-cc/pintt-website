-- 用已通過冷文章閱讀授權的連結反查圖片，不依賴會隨熱區文章移除的 article_links。
CREATE VIEW mem.stored_image_urls WITH (security_barrier = true) AS
SELECT DISTINCT ON (url) url, image_sha256 AS sha256
  FROM archive.image_sources WHERE status = 'stored' AND image_sha256 IS NOT NULL
 ORDER BY url, (variant = 'hq') DESC;
GRANT SELECT ON mem.stored_image_urls TO pintt_member;
-- 若冷區快取殘留但文章已回熱區，只走熱區權限檢查。
CREATE VIEW mem.hot_article_keys WITH (security_barrier = true) AS
SELECT b.name AS board, a.ptt_id FROM archive.articles a JOIN archive.boards b ON b.id = a.board_id;
GRANT SELECT ON mem.hot_article_keys TO pintt_member;
