-- 公開 API 只能登記 sitemap 更新結果，逾時通知由既有通知服務送出。
CREATE FUNCTION ops.report_sitemap_refresh(p_ok boolean) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER STRICT
SET search_path = pg_catalog
AS $$
DECLARE
    details jsonb;
BEGIN
    INSERT INTO ops.status AS previous (component, ok, detail, checked_at)
    VALUES (
        'sitemap', p_ok,
        CASE WHEN p_ok THEN '{}'::jsonb ELSE jsonb_build_object('failed_since', now(), 'alerted', false) END,
        now()
    )
    ON CONFLICT (component) DO UPDATE
       SET ok = EXCLUDED.ok,
           checked_at = EXCLUDED.checked_at,
           detail = CASE
               WHEN NOT p_ok AND previous.ok IS FALSE
                 AND previous.checked_at >= now() - interval '15 minutes'
               THEN previous.detail
               ELSE EXCLUDED.detail
           END
    RETURNING detail INTO details;

    IF NOT p_ok
       AND (details->>'failed_since')::timestamptz <= now() - interval '1 hour'
       AND NOT (details->>'alerted')::boolean THEN
        INSERT INTO ops.notifications (source, kind, title, message, priority, tags)
        VALUES ('alert', 'sitemap.refresh_failed', '網站地圖連續更新失敗',
                '網站地圖已超過一小時無法更新。服務會持續重試，已有的清單會暫時保留。', 4, ARRAY['warning']);
        UPDATE ops.status
           SET detail = jsonb_set(detail, '{alerted}', 'true')
         WHERE component = 'sitemap';
    END IF;
END
$$;

REVOKE ALL ON FUNCTION ops.report_sitemap_refresh(boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION ops.report_sitemap_refresh(boolean) TO pintt_public;
