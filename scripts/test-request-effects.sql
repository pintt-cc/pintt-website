-- 在隔離測試庫執行：psql -X -v ON_ERROR_STOP=1 -f scripts/test-request-effects.sql
BEGIN;
DO $$BEGIN
  IF to_regclass('meta.test_database') IS NULL THEN
    RAISE EXCEPTION '只接受隔離的測試資料庫';
  END IF;
END $$;
DO $$
DECLARE b smallint; a bigint; c1 bigint; c2 bigint; k text; n int; manual_rule bigint; user_name text;
BEGIN
  INSERT INTO archive.boards(name) VALUES ('TestReq6') RETURNING id INTO b;
  INSERT INTO archive.articles(board_id,ptt_id,index_title,index_author,posted_ts,captured_at,latest_body,state)
  VALUES (b,'M.1797922512.A.0FD','req test','actor6',now(),now(),'body','watching') RETURNING id INTO a;
  INSERT INTO archive.pushes(article_id,push_hash,occurrence,ord,tag,user_id,content,time_text)
  VALUES (a, decode(repeat('ab',32),'hex'),1,0,'推','actor6','測試推文','12/22 10:00');
  FOREACH k IN ARRAY ARRAY['article','pushes','user'] LOOP
    FOR n IN 1..2 LOOP
      user_name:=CASE WHEN k='article' THEN NULL ELSE 'actor6' END;
      INSERT INTO requests.cases(kind,mode,status,article_id,ptt_user,relation,reason_code,reason)
      VALUES (k,'review','pending',a,user_name,'other','privacy','fixture') RETURNING id INTO c1;
      INSERT INTO requests.cases(kind,mode,status,article_id,ptt_user,relation,reason_code,reason)
      VALUES (k,'review','pending',a,user_name,'other','privacy','fixture') RETURNING id INTO c2;
      PERFORM requests.apply(c1,NULL);
      PERFORM requests.apply(c2,NULL);
      PERFORM requests.revert(CASE WHEN n=1 THEN c1 ELSE c2 END);
      IF k='article' THEN
        ASSERT (SELECT public_hidden FROM archive.articles WHERE id=a);
      ELSE
        ASSERT EXISTS(SELECT FROM archive.mask_rules WHERE user_id='actor6');
        ASSERT (SELECT masked_at IS NOT NULL FROM archive.pushes WHERE article_id=a);
      END IF;
      PERFORM requests.revert(CASE WHEN n=1 THEN c2 ELSE c1 END);
      ASSERT NOT (SELECT public_hidden FROM archive.articles WHERE id=a);
      ASSERT NOT EXISTS(SELECT FROM archive.mask_rules WHERE user_id='actor6');
      ASSERT (SELECT masked_at IS NULL FROM archive.pushes WHERE article_id=a);
    END LOOP;
  END LOOP;
  INSERT INTO requests.cases(kind,mode,status,article_id,relation,reason_code,reason)
    VALUES ('article','review','pending',a,'other','privacy','fixture') RETURNING id INTO c1;
  PERFORM requests.set_manual_hidden(a,true);
  PERFORM requests.apply(c1,NULL);
  PERFORM requests.revert(c1);
  ASSERT (SELECT public_hidden FROM archive.articles WHERE id=a);
  PERFORM requests.set_manual_hidden(a,false);
  PERFORM requests.apply(c1,NULL);
  PERFORM requests.set_manual_hidden(a,true);
  PERFORM requests.revert(c1);
  ASSERT (SELECT public_hidden FROM archive.articles WHERE id=a);
  INSERT INTO archive.mask_rules(user_id,article_id,note,hide_articles)
    VALUES ('actor6',NULL,'manual',false) RETURNING id INTO manual_rule;
  INSERT INTO requests.cases(kind,mode,status,article_id,ptt_user,relation,reason_code,reason)
    VALUES ('user','review','pending',a,'actor6','other','privacy','fixture') RETURNING id INTO c1;
  PERFORM requests.apply(c1,NULL);
  ASSERT (SELECT hide_articles FROM archive.mask_rules WHERE id=manual_rule);
  PERFORM requests.revert(c1);
  ASSERT EXISTS(SELECT FROM archive.mask_rules WHERE id=manual_rule AND NOT hide_articles);
END $$;
SELECT 'six cancellation orders plus three manual provenance cases passed';
ROLLBACK;
