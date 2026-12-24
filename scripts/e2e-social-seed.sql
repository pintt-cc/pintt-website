-- e2e-social.sh 的假資料：三個看板、幾篇爆文與「鄉民怎麼說」
INSERT INTO archive.boards (name, title) VALUES ('Stock', '股票'), ('HatePolitics', '政黑'), ('NBA', 'NBA') ON CONFLICT (name) DO UPDATE SET title = EXCLUDED.title;
INSERT INTO archive.articles (board_id, ptt_id, index_title, index_author, posted_ts, captured_at, last_fetched_at, latest_body, hot_at, state, net_push, push_up, push_down, push_arrow)
SELECT b.id, 'M.' || (1798000000 + x.n) || '.A.00' || x.n, x.title, 'author' || x.n, now() - interval '3 hours', now(), now(),
       E'作者: author (測試) 看板: ' || b.name || E'\n\n這是測試文章的內文。\n\n--\n※ 發信站: 批踢踢實業坊(ptt.cc)', now() - interval '2 hours', 'public', x.net, x.net + 5, 5, 3
  FROM (VALUES (1, 'Stock', '[新聞] 台積電法說會 營收創新高', 300), (2, 'HatePolitics', '[討論] 選舉的事', 290), (3, 'NBA', '[新聞] 交易截止日前的大交易', 180)) AS x(n, board, title, net)
  JOIN archive.boards b ON b.name = x.board;
INSERT INTO seo.push_digests (article_id, digest, model, pushes)
SELECT id, jsonb_build_object('summary', '多數人覺得這次的數字比預期好，也有人提醒明年的資本支出才是重點。', 'views', '[]'::jsonb), 'test', 60 FROM archive.articles;
