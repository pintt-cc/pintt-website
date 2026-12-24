"""後台「社群」頁與頻道推播的端對端測試（由 e2e-social.sh 呼叫）。只用標準函式庫。

整個環境在沒有對外連線的 Docker 網路裡。這裡不會設定任何真的憑證；測試訊息只在「還沒設定憑證」的狀態下送，
設定（假的）憑證之前先把 notifier 停掉。
"""

import base64
import hashlib
import hmac
import json
import ssl
import struct
import subprocess
import sys
import time
import urllib.error
import urllib.request

BASE, PW, ID = sys.argv[1], sys.argv[2], sys.argv[3]
CTX = ssl._create_unverified_context()  # 測試環境是自簽憑證，而且只連 127.0.0.1
cookie = None
failures = 0


def totp(secret_b32, step=None):
    key = base64.b32decode(secret_b32 + "=" * (-len(secret_b32) % 8))
    step = int(time.time()) // 30 if step is None else step
    d = hmac.new(key, struct.pack(">Q", step), hashlib.sha1).digest()
    o = d[-1] & 0x0F
    return "%06d" % ((struct.unpack(">I", d[o : o + 4])[0] & 0x7FFFFFFF) % 1_000_000)


def call(method, path, body=None, raw=False):
    global cookie
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(BASE + path, data=data, method=method)
    if data is not None:
        req.add_header("Content-Type", "application/json")
    req.add_header("X-Pintt-CSRF", "1")
    if cookie:
        req.add_header("Cookie", cookie)
    try:
        with urllib.request.urlopen(req, context=CTX) as r:
            status, out, headers = r.status, r.read(), r.headers
    except urllib.error.HTTPError as e:
        status, out, headers = e.code, e.read(), e.headers
    sc = headers.get("Set-Cookie")
    if sc:
        cookie = sc.split(";")[0]
        if cookie.endswith("="):
            cookie = None
    if raw:
        return status, out, headers
    try:
        return status, json.loads(out)
    except ValueError:
        return status, out.decode(errors="replace")


def check(name, cond, detail=""):
    global failures
    print(("  ok   " if cond else "  FAIL ") + name + ("" if cond else f"  ← {detail}"))
    if not cond:
        failures += 1


def sql(q):
    r = subprocess.run(["docker", "exec", "-i", f"{ID}-db", "psql", "-U", "pintt_owner", "-d", "pintt", "-h", "127.0.0.1", "-qAt", "-v", "ON_ERROR_STOP=1"],
                       input=q, capture_output=True, text=True)
    if r.returncode != 0:
        raise RuntimeError(r.stderr)
    return r.stdout.strip()


def wait(what, fn, seconds=100):
    end = time.time() + seconds
    while time.time() < end:
        v = fn()
        if v:
            return v
        time.sleep(3)
    check(what, False, "等不到")
    return None


print("登入")
s, b = call("POST", "/api/auth/login", {"username": "e2e_admin", "password": PW})
check("帳密正確 → 要求設定 TOTP", s == 200 and b.get("next") == "totp_enroll", (s, b))
s, b = call("GET", "/api/auth/totp/enroll")
secret = b.get("secret", "")
step = int(time.time()) // 30
s, b = call("POST", "/api/auth/totp/enroll", {"code": totp(secret, step)})
check("TOTP 設定完成", s == 200, (s, b))
NEWPW = "e2e correct horse battery staple"
s, b = call("POST", "/api/auth/password", {"current": PW, "new": NEWPW})
check("改密碼", s == 200, (s, b))
s, b = call("POST", "/api/auth/reauth", {"code": totp(secret, step + 1)})
check("重新驗證（改設定、存憑證要用）", s == 200, (s, b))

print("每日素材：還沒開啟")
s, b = call("GET", "/api/social")
check("列表可讀、顯示未開啟", s == 200 and b.get("enabled") is False and b.get("items") == [], (s, b))
s, b = call("POST", "/api/social/generate")
check("沒開啟不能按「現在產生」", s == 400 and "開啟" in b.get("message", ""), (s, b))
s, b = call("GET", "/api/settings")
keys = {i["key"]: i for i in b.get("items", [])} if s == 200 else {}
check("新設定都登記了、預設關閉", all(k in keys for k in ["social.enabled", "social.daily_count", "social.generate_hour", "social.include_memes", "social.include_links",
                                                          "feed.telegram.enabled", "feed.discord.enabled", "feed.max_per_hour", "feed.exclude_boards"])
      and "feed.min_push" not in keys and keys["feed.max_per_hour"]["value"] == 12
      and keys["social.enabled"]["value"] is False and keys["feed.telegram.enabled"]["value"] is False and keys["feed.discord.enabled"]["value"] is False, list(keys)[:5])

print("每日素材：開啟後（seo 服務沒有 API 金鑰）")
s, b = call("PUT", "/api/settings/social.enabled", {"value": True})
check("開啟 social.enabled", s == 200, (s, b))
ok = wait("設定生效後可以按「現在產生」", lambda: call("POST", "/api/social/generate")[0] == 200, 90)
check("「現在產生」排入", bool(ok))
run = wait("seo 服務回報沒有金鑰", lambda: (call("GET", "/api/social")[1].get("run") or {}).get("error"), 150)
check("沒有 Anthropic 金鑰時寫明原因、沒有挑任何素材", run is not None and "Anthropic" in run and call("GET", "/api/social")[1]["items"] == [], run)
check("沒有金鑰就沒有任何 AI 用量", sql("SELECT count(*) FROM seo.usage WHERE purpose = 'social'") == "0")

print("每日素材：有素材時（假資料直接寫進資料庫）")
sql("""
INSERT INTO seo.social_items (day, kind, ref, article_id, path, image, title, board, net_push, source, captions, sensitive, reason, model, generated_at)
SELECT (now() AT TIME ZONE 'Asia/Taipei')::date, 'article', b.name || '/' || a.ptt_id, a.id, '/a/' || b.name || '/' || a.ptt_id, '/api/og/a/' || b.name || '/' || a.ptt_id || '.png',
       a.index_title, b.name, a.net_push, '{}',
       jsonb_build_object('threads', '今天股板都在聊這件事，討論蠻熱烈的 👀', 'facebook', '這件事今天討論度很高。多數人覺得合理，也有人認為還要再觀察。',
                          'instagram', '今天討論度很高的一則，你怎麼看？', 'hashtags', jsonb_build_array('PTT', '熱門')),
       b.name = 'HatePolitics', CASE WHEN b.name = 'HatePolitics' THEN '政治或爭議看板' ELSE '' END, 'test', now()
  FROM archive.articles a JOIN archive.boards b ON b.id = a.board_id WHERE b.name IN ('Stock', 'HatePolitics');
INSERT INTO seo.social_items (day, kind, ref, article_id, path, image, title, board, net_push, source, fails, error)
SELECT (now() AT TIME ZONE 'Asia/Taipei')::date, 'article', b.name || '/' || a.ptt_id, a.id, '/a/' || b.name || '/' || a.ptt_id, '/api/og/a/' || b.name || '/' || a.ptt_id || '.png',
       a.index_title, b.name, a.net_push, '{}', 3, 'threads 出現網址或網域（.com）'
  FROM archive.articles a JOIN archive.boards b ON b.id = a.board_id WHERE b.name = 'NBA';
INSERT INTO seo.social_items (day, kind, ref, path, image, title, net_push, source, captions, model, generated_at)
VALUES ((now() AT TIME ZONE 'Asia/Taipei')::date, 'link', '77', '/links', 'https://img.example/news.jpg', '美媒查台灣、中國 900 萬頁文件', 512, '{}',
        '{"threads": "今天最多人轉的一則新聞，底下吵成一片", "facebook": "今天 PTT 轉貼最多的新聞是這一則。有人覺得誇張，也有人說早就知道了。", "instagram": "今天最多人轉的新聞", "hashtags": ["PTT"]}', 'test', now());
""")
s, b = call("GET", "/api/social")
items = {i["title"]: i for i in b.get("items", [])} if s == 200 else {}
stock = items.get("[新聞] 台積電法說會 營收創新高", {})
check("四則素材", len(items) == 4, list(items))
check("Threads 文案最後是帶來源標記的連結", stock.get("texts", {}).get("threads", "").endswith("/a/Stock/M.1798000001.A.001?utm_source=threads&utm_medium=social"), stock.get("texts"))
check("Facebook 連結標 facebook", "utm_source=facebook&utm_medium=social" in stock.get("texts", {}).get("facebook", ""), stock.get("texts"))
ig = stock.get("texts", {}).get("instagram", "")
check("Instagram 不放網址、寫連結在個人檔案、附標籤", "http" not in ig and "連結在個人檔案" in ig and ig.endswith("#PTT #熱門"), ig)
check("圖卡走後台自己的 /pubimg", stock.get("image", {}).get("preview") == "/pubimg/api/og/a/Stock/M.1798000001.A.001.png", stock.get("image"))
hp = items.get("[討論] 選舉的事", {})
check("政黑的標成需確認、沒有被藏起來", hp.get("sensitive") is True and hp.get("reason") == "政治或爭議看板", hp)
nba = items.get("[新聞] 交易截止日前的大交易", {})
check("文案沒寫成的看得到原因", nba.get("ready") is False and "網址" in (nba.get("error") or "") and nba.get("texts", {}).get("threads") is None, nba)
link = items.get("美媒查台灣、中國 900 萬頁文件", {})
check("外部圖片只給連結、連結類導到轉貼排行", link.get("image") == {"preview": None, "url": "https://img.example/news.jpg"} and "/links?utm_source=threads" in link.get("texts", {}).get("threads", ""), link)

sid = stock.get("id")
s, b = call("POST", f"/api/social/items/{sid}", {"action": "posted", "platform": "threads"})
check("標記已發到 Threads", s == 200, (s, b))
s, b = call("POST", f"/api/social/items/{sid}", {"action": "posted", "platform": "threads"})
check("重複標記不出錯", s == 200, (s, b))
s, b = call("POST", f"/api/social/items/{sid}", {"action": "posted", "platform": "instagram"})
s, b = call("GET", "/api/social")
st = next(i for i in b["items"] if i["id"] == sid)
check("已發紀錄與各平台則數", set(st["posted"]) == {"threads", "instagram"} and st["posted"]["threads"]["by"] == "e2e_admin"
      and b["counts"].get("threads", {}).get("total") == 1 and b["counts"].get("instagram", {}).get("recent") == 1 and "facebook" not in b["counts"], (st["posted"], b["counts"]))
check("歷史列出今天：4 則、已貼 2", b["days"] and b["days"][0]["items"] == 4 and b["days"][0]["posted"] == 2, b["days"])
s, b = call("POST", f"/api/social/items/{sid}", {"action": "unposted", "platform": "instagram"})
check("取消已發", s == 200 and "instagram" not in next(i for i in call("GET", "/api/social")[1]["items"] if i["id"] == sid)["posted"], (s, b))
s, b = call("POST", f"/api/social/items/{nba['id']}", {"action": "posted", "platform": "threads"})
check("文案沒寫好不能標已發", s == 400, (s, b))
s, b = call("POST", f"/api/social/items/{sid}", {"action": "posted", "platform": "twitter"})
check("不認得的平台 → 400", s == 400, (s, b))
s, b = call("POST", "/api/social/items/999999", {"action": "skip"})
check("不存在的素材 → 404", s == 404, (s, b))
s, b = call("POST", f"/api/social/items/{link['id']}", {"action": "skip"})
check("略過", s == 200 and next(i for i in call("GET", "/api/social")[1]["items"] if i["id"] == link["id"])["skipped"] is True, (s, b))
s, b = call("POST", f"/api/social/items/{link['id']}", {"action": "unskip"})
check("取消略過", s == 200 and next(i for i in call("GET", "/api/social")[1]["items"] if i["id"] == link["id"])["skipped"] is False, (s, b))
s, b = call("POST", f"/api/social/items/{nba['id']}", {"action": "regenerate"})
check("重新產生排入", s == 200 and next(i for i in call("GET", "/api/social")[1]["items"] if i["id"] == nba["id"])["regenerating"] is True, (s, b))
s, b = call("POST", f"/api/social/items/{nba['id']}", {"action": "regenerate"})
check("已經在排的再按一次不出錯、也不多算一次", s == 200, (s, b))
codes = []
for _ in range(8):
    sql("UPDATE seo.social_items SET regen_requested_at = NULL")
    codes.append(call("POST", f"/api/social/items/{sid}", {"action": "regenerate"})[0])
check("重新產生有次數限制（10 分鐘 6 次）", codes == [200] * 5 + [429] * 3, codes)
sql("UPDATE seo.social_items SET regen_count = 5, regen_requested_at = NULL")
s, b = call("POST", f"/api/social/items/{sid}", {"action": "regenerate"})
check("同一則重新產生滿 5 次就不再接受", s == 400, (s, b))
audit = sql("SELECT count(*) FROM admin.audit_log WHERE action IN ('social_item', 'social_generate')")
check("動作都有稽核紀錄", int(audit) >= 8, audit)

print("圖片同源轉接（/pubimg）")
s, out, h = call("GET", "/pubimg/api/og/a/Stock/M.1798000001.A.001.png", raw=True)
check("分享圖卡經後台入口拿得到", s == 200 and h.get("Content-Type", "").startswith("image/png") and out[:4] == b"\x89PNG", (s, h.get("Content-Type"), len(out)))
for bad in ["/pubimg/api/site", "/pubimg/api/a/Stock/M.1798000001.A.001", "/pubimg/a/Stock/M.1798000001.A.001", "/pubimg/api/og/a/Stock/x.png?x=/../../api/site", "/pubimg/api/og/a/..%2F..%2Fsite.png"]:
    s, out, h = call("GET", bad, raw=True)
    # 沒轉接的話拿到的是後台自己的「找不到」頁面；轉到公開站才會出現 JSON、圖片或文章標題
    leaked = h.get("Content-Type", "").startswith(("application/json", "image/")) or "台積電".encode() in out or b"pintt.cc" in out
    check(f"其他路徑不轉接：{bad}", not leaked, (s, h.get("Content-Type"), out[:80]))
s, out, h = call("GET", "/social/", raw=True)
csp = h.get("Content-Security-Policy", "")
check("後台的圖片來源仍然只有自己", s == 200 and "img-src 'self' data:;" in csp, csp)

print("頻道推播：沒有憑證")
s, b = call("GET", "/api/feed")
d = b.get("dests", {}) if s == 200 else {}
check("兩個頻道都未開啟、未設定", all(d.get(k, {}).get("enabled") is False and d.get(k, {}).get("configured") is False for k in ("telegram", "discord")), (s, b))
s, b = call("POST", "/api/feed/test", {"dest": "sms"})
check("不認得的頻道 → 400", s == 400, (s, b))
s, b = call("POST", "/api/feed/test", {"dest": "telegram"})
check("排入測試訊息", s == 200, (s, b))
t = wait("notifier 回報測試結果", lambda: (call("GET", "/api/feed")[1]["dests"]["telegram"].get("test") or {}).get("done_at") and call("GET", "/api/feed")[1]["dests"]["telegram"]["test"], 60)
check("沒有憑證時測試失敗並說明原因", t is not None and t.get("ok") is False and "憑證" in (t.get("error") or ""), t)

print("頻道推播：憑證格式（先停掉 notifier，之後存的都是假憑證，不會有人拿去用）")
subprocess.run(["docker", "stop", f"{ID}-notifier"], capture_output=True)
for key, bad, why in [("feed.telegram.bot_token", "AAFakeFakeFakeFakeFakeFakeFakeFakeFake", "token"),
                      ("feed.telegram.chat_id", "pintt", "頻道"),
                      ("feed.discord.webhook_url", "https://example.com/api/webhooks/1/abcdefghijklmnopqrstuvwxyz", "Webhook"),
                      ("feed.discord.webhook_url", "https://discord.com/api/webhooks/123/abcdefghijklmnopqrstuvwxyz?wait=true", "Webhook")]:
    s, b = call("PUT", f"/api/ops/secrets/{key}", {"token": bad})
    check(f"格式不對的 {key} 被擋下並說明", s == 400 and why in b.get("message", ""), (s, b))
for key, good in [("feed.telegram.bot_token", "123456789:AAFakeFakeFakeFakeFakeFakeFakeFake_-1"), ("feed.telegram.chat_id", "@pintt_e2e"),
                  ("feed.discord.webhook_url", "https://discord.com/api/webhooks/123456789012345678/abcDEF_ghi-jklMNOpqrstUVWxyz0123456789")]:
    s, b = call("PUT", f"/api/ops/secrets/{key}", {"token": good})
    check(f"存入 {key}", s == 200, (s, b))
s, b = call("GET", "/api/feed")
check("兩個頻道顯示已設定", b["dests"]["telegram"]["configured"] is True and b["dests"]["discord"]["configured"] is True, b["dests"])
dump = json.dumps(call("GET", "/api/feed")[1]) + json.dumps(call("GET", "/api/settings")[1]) + json.dumps(call("GET", "/api/ops/storage")[1])
check("憑證存了就讀不回來", "AAFake" not in dump and "abcDEF_ghi" not in dump and "pintt_e2e" not in dump)
check("憑證是加密存的", sql("SELECT count(*) FROM config.secrets WHERE key LIKE 'feed.%' AND position('AAFake' in encode(value_enc, 'escape')) = 0") == "3")
sql("""INSERT INTO ops.feed_posts (article_id, dest, board, ptt_id, title, net_push, state, message_id, sent_at, error, removed_at)
       SELECT a.id, d.dest, b.name, a.ptt_id, a.index_title, a.net_push, d.state, '1', CASE WHEN d.state = 'sent' THEN now() END, d.error, d.removed
         FROM archive.articles a JOIN archive.boards b ON b.id = a.board_id
         JOIN (VALUES ('Stock', 'telegram', 'sent', NULL, NULL::timestamptz), ('Stock', 'discord', 'failed', 'Discord 回應 404：Unknown Webhook', NULL),
                      ('NBA', 'telegram', 'dropped', '超過每小時上限', NULL), ('HatePolitics', 'telegram', 'sent', NULL, now())) AS d(board, dest, state, error, removed) ON d.board = b.name""")
s, b = call("GET", "/api/feed")
check("紀錄與 24 小時統計", s == 200 and len(b["recent"]) == 4 and b["dests"]["telegram"]["sent_24h"] == 2 and b["dests"]["telegram"]["dropped_24h"] == 1
      and b["dests"]["discord"]["failed_24h"] == 1 and "Unknown Webhook" in b["dests"]["discord"]["last_error"]["error"], (s, b.get("dests")))

print("\n失敗：%d" % failures if failures else "\n全部通過")
print("COOKIE " + (cookie or ""))
sys.exit(1 if failures else 0)
