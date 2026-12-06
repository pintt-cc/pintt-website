"""會員 API 端對端測試（由 scripts/e2e-member.sh 啟動）。"""
import base64, glob, hashlib, hmac, json, os, re, struct, subprocess, sys, time, urllib.error, urllib.request

BASE, MAILDIR, DB = sys.argv[1], sys.argv[2], sys.argv[3]
cookie = None
failures = 0

def totp(secret_b32, step=None):
    key = base64.b32decode(secret_b32 + "=" * (-len(secret_b32) % 8))
    step = int(time.time()) // 30 if step is None else step
    h = hmac.new(key, struct.pack(">Q", step), hashlib.sha1).digest()
    o = h[-1] & 15
    return "%06d" % ((struct.unpack(">I", h[o:o + 4])[0] & 0x7FFFFFFF) % 1000000)

def call(method, path, body=None, csrf=True, origin=None, ip=None):
    global cookie
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(BASE + "/api/m" + path, data=data, method=method)
    if data: req.add_header("Content-Type", "application/json")
    if csrf: req.add_header("X-PinTT-CSRF", "1")
    if origin: req.add_header("Origin", origin)
    if ip: req.add_header("X-Real-IP", ip)
    if cookie: req.add_header("Cookie", cookie)
    try:
        res = urllib.request.urlopen(req)
        status, raw, headers = res.status, res.read(), res.headers
    except urllib.error.HTTPError as e:
        status, raw, headers = e.code, e.read(), e.headers
    sc = headers.get("Set-Cookie")
    if sc:
        kv = sc.split(";")[0]
        cookie = None if kv.endswith("=") else kv
    try: return status, json.loads(raw)
    except Exception: return status, raw.decode(errors="replace")

def check(name, cond, detail=""):
    global failures
    print(("  ok   " if cond else "  FAIL ") + name + ("" if cond else f"  ← {detail}"))
    failures += 0 if cond else 1

def last_mail():
    files = sorted(glob.glob(MAILDIR + "/*.txt"))
    return open(files[-1]).read() if files else ""

def sql(q):
    return subprocess.run(["docker", "exec", "-i", DB, "psql", "-U", "pintt_owner", "-d", "pintt", "-Atq"], input=q,
                          capture_output=True, text=True, check=True).stdout.strip()

PW = "correct horse battery staple"
print("註冊")
s, b = call("GET", "/config")
check("設定（沒設 Turnstile）", s == 200 and b["signup_enabled"] and b["email_ready"] and b["turnstile_site_key"] == "", (s, b))
s, b = call("POST", "/signup", {"username": "alice_1", "password": PW, "email": "alice@example.com"})
check("沒勾同意條款 → 400", s == 400 and "同意" in b.get("message", ""), (s, b))
s, b = call("POST", "/signup", {"username": "alice_1", "password": PW, "email": "Alice@Example.com", "agree": True}, csrf=False)
check("沒有 CSRF 標頭 → 403", s == 403, (s, b))
s, b = call("POST", "/signup", {"username": "alice_1", "password": PW, "email": "a@b.c", "agree": True}, origin="https://evil.example")
check("錯誤來源 → 403", s == 403, (s, b))
s, b = call("POST", "/signup", {"username": "alice_1", "password": "short", "email": "alice@example.com", "agree": True})
check("密碼太短 → 400", s == 400, (s, b))
s, b = call("POST", "/signup", {"username": "Bad Name", "password": PW, "email": "alice@example.com", "agree": True})
check("帳號格式錯誤 → 400", s == 400, (s, b))
s, b = call("POST", "/signup", {"username": "alice_1", "password": PW, "email": "Alice@Example.com", "agree": True})
check("註冊成功", s == 200, (s, b))
mail = last_mail()
m = re.search(r"https://test\.invalid/verify\?token=([A-Za-z0-9_-]+)", mail)
check("寄出驗證信（含連結）", m is not None and "To: alice@example.com" in mail, mail[:200])
token = m.group(1) if m else ""
check("資料庫不存 Email 原文", "example.com" not in sql("SELECT row_to_json(a)::text FROM members.accounts a"), "")
n_mail = len(glob.glob(MAILDIR + "/*.txt"))
s, b = call("POST", "/signup", {"username": "alice_2", "password": PW, "email": "alice@EXAMPLE.com", "agree": True})
check("同一個 Email 再註冊：回應相同、但不寄信不建帳號", s == 200 and len(glob.glob(MAILDIR + "/*.txt")) == n_mail
      and sql("SELECT count(*) FROM members.accounts") == "1", (s, b))
s, b = call("POST", "/signup", {"username": "alice_1", "password": PW, "email": "other@example.com", "agree": True})
check("帳號已被使用 → 409", s == 409, (s, b))
perms = sql("SELECT perm_alive_new, perm_alive_old, perm_del_expired, perm_del_self, perm_images, perm_board FROM members.accounts")
check("預設權限（未滿3天關、滿3天開、過期開、自刪關、圖片關、看板開）", perms == "f|t|t|f|f|t", perms)

print("Email 驗證")
s, b = call("POST", "/login", {"username": "alice_1", "password": PW})
check("驗證前不能登入", s == 403, (s, b))
s, b = call("POST", "/verify", {"token": "bogus"})
check("錯誤的 token → 400", s == 400, (s, b))
s, b = call("POST", "/verify", {"token": token})
check("驗證成功", s == 200, (s, b))
s, b = call("POST", "/verify", {"token": token})
check("同一個連結不能用第二次", s == 400, (s, b))

print("登入與 TOTP")
s, b = call("POST", "/login", {"username": "alice_1", "password": "wrong password here"})
check("錯誤密碼 → 401", s == 401, (s, b))
s, b = call("POST", "/login", {"username": "ALICE_1", "password": PW})
check("登入（大小寫不拘）→ 要求設定 TOTP", s == 200 and b.get("next") == "totp_enroll", (s, b))
s, b = call("GET", "/me")
check("還沒設定 TOTP 不算登入", s == 401, (s, b))
s, b = call("GET", "/totp/enroll")
secret = b.get("secret", "") if s == 200 else ""
check("取得 TOTP 設定", s == 200 and b["otpauth_uri"].startswith("otpauth://totp/PinTT:alice_1?"), (s, b))
s, b = call("POST", "/totp/enroll", {"code": totp(secret)})
codes = b.get("recovery_codes", []) if s == 200 else []
check("設定完成、拿到 10 組復原碼", s == 200 and len(codes) == 10, (s, b))
check("帳號啟用", sql("SELECT status FROM members.accounts") == "active", "")
s, b = call("GET", "/me")
check("取得會員資料與權限", s == 200 and b["username"] == "alice_1" and b["perms"]["alive_old"] and not b["perms"]["images"], (s, b))
s, b = call("POST", "/logout")
check("登出", s == 200 and cookie is None, (s, b))
call("POST", "/login", {"username": "alice_1", "password": PW})
s, b = call("POST", "/totp", {"code": totp(secret)})
check("重用同一組 TOTP → 401（防重放）", s == 401, (s, b))
s, b = call("POST", "/totp", {"recovery_code": codes[0].upper()})
check("復原碼登入", s == 200, (s, b))
s, b = call("POST", "/password", {"current": PW, "new": "another long passphrase 42"})
check("改密碼", s == 200, (s, b))
time.sleep(31 - int(time.time()) % 30)
s, b = call("POST", "/recovery-codes", {"code": totp(secret)})
check("重發復原碼（要 TOTP）", s == 200 and len(b.get("recovery_codes", [])) == 10, (s, b))

print("線上申請")
def sql_member(q):
    return subprocess.run(["docker", "exec", "-i", DB, "sh", "-c",
                           "PGPASSWORD=$(cat /run/secrets/db_member_pw) psql -h 127.0.0.1 -U pintt_member -d pintt -Atq -v ON_ERROR_STOP=1"],
                          input=q, capture_output=True, text=True)
board = sql("SELECT name FROM archive.boards WHERE id = 1")
art = sql(r"""
INSERT INTO archive.articles (board_id, ptt_id, index_title, index_author, posted_ts, captured_at, last_fetched_at, latest_body, hot_at, state)
VALUES (1, 'M.1700000000.A.ABC', 'req', 'tester', now(), now(), now(), 'body', now(), 'public'),
       (1, 'M.1700000001.A.DEF', 'req2', 'Writer', now(), now(), now(), 'body', now(), 'public') RETURNING id;
""").splitlines()
art1, art2 = art[0], art[1]
sql(f"""
INSERT INTO archive.pushes (article_id, push_hash, occurrence, ord, tag, user_id, content, time_text, first_seen_at, last_seen_at)
VALUES ({art1}, sha256('a'), 1, 0, '推', 'Spammer', 'x', '01/01 00:00', now(), now()),
       ({art1}, sha256('b'), 1, 1, '推', 'Spammer', 'y', '01/01 00:01', now(), now()),
       ({art1}, sha256('c'), 1, 2, '噓', 'normal', 'z', '01/01 00:02', now(), now()),
       ({art2}, sha256('d'), 1, 0, '推', 'Spammer', 'w', '01/01 00:03', now(), now());
""")
url1 = f"https://www.ptt.cc/bbs/{board}/M.1700000000.A.ABC.html"
n_ip = [0]
def req(body):
    n_ip[0] += 1
    return call("POST", "/requests", body, ip=f"203.0.113.{n_ip[0]}")
import zlib
def png(w=32, h=32):
    raw = b"".join(b"\x00" + b"\x80" * w * 3 for _ in range(h))
    chunk = lambda t, d: struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xffffffff)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw)) \
        + chunk(b"tEXt", b"Comment\x00SECRET-META") + chunk(b"IEND", b"")
PROOF = base64.b64encode(png()).decode()
base = {"relation": "author", "reason_code": "privacy", "reason": "e2e", "proofs": [PROOF]}
s, b = req({**base, "kind": "article", "mode": "review", "url": url1, "proofs": []})
check("沒附證明圖片 → 400", s == 400 and "證明" in b.get("message", ""), (s, b))
s, b = req({**base, "kind": "article", "mode": "review", "url": url1, "proofs": [base64.b64encode(b"<svg/>").decode()]})
check("證明不是圖片 → 400", s == 400, (s, b))
s, b = req({**base, "kind": "article", "mode": "review", "url": url1, "proofs": [PROOF] * 4})
check("證明超過 3 張 → 400", s == 400, (s, b))
s, b = req({**base, "kind": "article", "mode": "review", "url": url1, "reason_code": "bogus"})
check("沒選原因 → 400", s == 400, (s, b))
s, b = req({**base, "kind": "article", "mode": "review", "url": url1, "reason_code": "other", "reason": " "})
check("選「其他」沒說明 → 400", s == 400, (s, b))
check("被拒絕的申請沒有留下資料", sql("SELECT count(*) FROM requests.cases") == "0", "")
s, b = call("GET", "/requests/config")
check("申請設定", s == 200 and b["instant_enabled"] and b["review_enabled"], (s, b))
s, b = req({**base, "kind": "article", "mode": "instant", "url": url1})
check("立即處理沒填 Email → 400", s == 400, (s, b))
s, b = req({**base, "kind": "article", "mode": "instant", "url": "https://www.ptt.cc/bbs/x/index.html", "email": "r@example.com"})
check("網址格式錯誤 → 400", s == 400, (s, b))
s, b = req({**base, "kind": "article", "mode": "instant", "url": f"https://pintt.cc/a/{board}/M.1700000009.A.000", "email": "r@example.com"})
check("沒收錄的文章 → 400", s == 400 and "沒有收錄" in b.get("message", ""), (s, b))
s, b = req({**base, "kind": "article", "mode": "instant", "url": url1, "email": "R@Example.com"})
check("刪文（立即處理）送出 → 等待驗證", s == 200 and b.get("status") == "unverified", (s, b))
case1 = b.get("id")
mail = last_mail()
m = re.search(r"https://test\.invalid/request/verify\?token=([A-Za-z0-9_-]+)", mail)
check("寄出確認信", m is not None and "To: r@example.com" in mail, mail[:300])
check("證明圖片已加密存放、中繼資料已移除", sql(f"SELECT count(*), bool_and(mime = 'image/png' AND width = 32) FROM requests.proofs WHERE case_id = {case1}") == "1|t"
      and "SECRET-META" not in sql(f"SELECT encode(data_enc, 'escape') FROM requests.proofs WHERE case_id = {case1}"), "")
check("還沒驗證：文章仍公開", sql(f"SELECT public_hidden FROM archive.articles WHERE id = {art1}") == "f", "")
check("Email 加密存放（沒有原文）", "example.com" not in sql(f"SELECT row_to_json(c)::text FROM requests.cases c WHERE id = {case1}")
      and sql(f"SELECT email_enc IS NOT NULL FROM requests.cases WHERE id = {case1}") == "t", "")
r = sql_member(f"SELECT requests.apply({case1}, NULL)")
check("會員服務不能套用未驗證的案件", r.returncode != 0, r.stdout)
s, b = call("POST", "/requests/verify", {"token": m.group(1) if m else ""})
check("點確認連結 → 立即生效", s == 200 and b.get("kind") == "article", (s, b))
check("文章已從公開站隱藏", sql(f"SELECT public_hidden FROM archive.articles WHERE id = {art1}") == "t", "")
check("案件 applied、Email 已清除", sql(f"SELECT status, email_enc IS NULL, applied_hidden FROM requests.cases WHERE id = {case1}") == "applied|t|t", "")
s, b = call("POST", "/requests/verify", {"token": m.group(1) if m else ""})
check("確認連結不能重複使用", s == 400, (s, b))

s, b = req({**base, "kind": "pushes", "mode": "instant", "url": url1, "ptt_user": "nobody", "email": "p@example.com"})
check("這篇沒有這個 ID 的推文 → 400", s == 400, (s, b))
s, b = req({**base, "kind": "pushes", "mode": "instant", "url": url1, "ptt_user": "spammer", "email": "p@example.com"})
case2 = b.get("id")
tok = re.search(r"token=([A-Za-z0-9_-]+)", last_mail()).group(1)
s, b = call("POST", "/requests/verify", {"token": tok})
check("遮蔽本篇推文（ID 大小寫自動校正）", s == 200 and sql(f"SELECT user_id, article_id FROM archive.mask_rules WHERE id = (SELECT applied_rule_id FROM requests.cases WHERE id = {case2})") == f"Spammer|{art1}", (s, b))
check("只遮本篇的 2 則", sql("SELECT count(*) FROM archive.pushes WHERE masked_at IS NOT NULL") == "2", "")

visible = lambda: sql(f"SELECT count(*) FROM pub.articles WHERE id = {art2}")
check("Writer 的文章原本公開", visible() == "1", "")
s, b = req({**base, "kind": "user", "mode": "review", "ptt_user": "writer"})
check("全站遮蔽（審核處理、不留 Email）→ 待審核", s == 200 and b.get("status") == "pending", (s, b))
case3 = b.get("id")
check("審核前不生效", visible() == "1", "")
r = sql_member(f"SELECT requests.apply({case3}, NULL)")
check("會員服務不能套用審核處理的案件", r.returncode != 0, r.stdout)
s, b = req({**base, "kind": "user", "mode": "review", "ptt_user": "spammer", "email": "u@example.com"})
case4 = b.get("id")
check("全站遮蔽（審核處理、留 Email）→ 待審核、沒有寄信", s == 200 and b.get("status") == "pending" and "u@example.com" not in last_mail(), (s, b))
# 模擬後台通過（後台 API 另有端對端測試）
sql(f"SELECT requests.apply({case3}, NULL); UPDATE requests.cases SET status = 'approved' WHERE id = {case3};")
check("通過後 Writer 的文章不再公開", visible() == "0", "")
sql(f"SELECT requests.apply({case4}, NULL); UPDATE requests.cases SET status = 'approved', notify_pending = true WHERE id = {case4};")
check("全站遮蔽 Spammer：沿用本篇規則以外再遮 1 則", sql("SELECT count(*) FROM archive.pushes WHERE masked_at IS NOT NULL") == "3", "")
sql(f"SELECT requests.revert({case2})")
check("還原本篇規則後，全站規則接手（仍遮 3 則）", sql("SELECT count(*) FROM archive.pushes WHERE masked_at IS NOT NULL") == "3"
      and sql(f"SELECT count(*) FROM archive.mask_rules WHERE article_id = {art1}") == "0", "")
sql(f"SELECT requests.revert({case3})")
check("撤銷後 Writer 的文章恢復公開", visible() == "1", "")
for _ in range(70):
    if "u@example.com" in last_mail(): break
    time.sleep(1)
mail = last_mail()
check("審核通過寄通知信", "u@example.com" in mail and f"#{case4}" in mail and "已審核通過" in mail, mail[:300])
time.sleep(1)
sql("UPDATE requests.cases SET decided_at = now() - interval '100 days' WHERE status IN ('approved', 'rejected', 'reverted')")
sql("INSERT INTO requests.cases (kind, mode, status, ptt_user, relation, reason_code, reason) VALUES ('user', 'review', 'expired', 'x', 'other', 'other', 'x')")
time.sleep(62)
check("結案超過保存期限的證明圖片已刪除", sql(f"SELECT count(*) FROM requests.proofs WHERE case_id IN ({case3}, {case4})") == "0"
      and sql(f"SELECT proofs_deleted_at IS NOT NULL FROM requests.cases WHERE id = {case4}") == "t", "")
check("待處理案件的證明圖片保留", sql(f"SELECT count(*) FROM requests.proofs WHERE case_id = {case1}") == "1", "")
check("寄出後 Email 清除", sql(f"SELECT notify_pending, notified_at IS NOT NULL, email_enc IS NULL FROM requests.cases WHERE id = {case4}") == "f|t|t", "")

print("收藏")
s, b = call("GET", "/me")
check("仍在登入狀態", s == 200, (s, b))
s, b = call("PUT", f"/bookmarks/{art2}")
check("收藏公開文章", s == 200, (s, b))
s, b = call("PUT", f"/bookmarks/{art2}")
check("重複收藏不出錯", s == 200, (s, b))
s, b = call("PUT", "/bookmarks/99999999")
check("收藏不存在的文章 → 404", s == 404, (s, b))
s, b = call("PUT", f"/bookmarks/{art2}", csrf=False)
check("收藏沒有 CSRF 標頭 → 403", s == 403, (s, b))
s, b = call("GET", "/bookmarks/ids")
check("收藏 id 列表", s == 200 and b["ids"] == [int(art2)], (s, b))
s, b = call("GET", "/bookmarks")
check("收藏列表含標題", s == 200 and len(b["items"]) == 1 and b["items"][0]["title"] == "req2" and b["items"][0]["available"], (s, b))
sql(f"UPDATE archive.articles SET state = 'taken_down' WHERE id = {art2}")
s, b = call("GET", "/bookmarks")
check("下架後列表只留「已移除」、不回傳標題", s == 200 and not b["items"][0]["available"] and b["items"][0]["title"] is None, (s, b))
sql(f"UPDATE archive.articles SET state = 'public' WHERE id = {art2}")
s, b = call("DELETE", f"/bookmarks/{art2}")
s2, b2 = call("GET", "/bookmarks/ids")
check("取消收藏", s == 200 and b2["ids"] == [], (s, b, b2))
r = sql_member("SELECT count(*) FROM archive.articles")
check("會員資料庫角色不能直接讀 archive", r.returncode != 0, r.stdout)

print("寄信額度")
sent = int(sql("SELECT count(*) FROM members.mail_sent"))
check("每寄一封記一筆（不記收件人）", sent >= 3 and sql("SELECT count(*) FROM information_schema.columns WHERE table_name = 'mail_sent' AND column_name ~ 'to|email'") == "0", sent)
sql(f"INSERT INTO config.settings (key, value) VALUES ('member.email.daily_limit', '{sent}') ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value")
time.sleep(62)
s, b = call("GET", "/config")
check("額度用完：暫停註冊", s == 200 and not b["signup_enabled"] and not b["email_ready"], (s, b))
s, b = call("GET", "/requests/config")
check("額度用完：不能立即處理", s == 200 and not b["instant_enabled"] and b["review_enabled"], (s, b))
s, b = call("POST", "/signup", {"username": "quota_1", "password": PW, "email": "q@example.com", "agree": True}, ip="198.51.100.9")
check("額度用完：註冊被拒", s == 403, (s, b))
sql("DELETE FROM config.settings WHERE key = 'member.email.daily_limit'")

print("封鎖")
sql("UPDATE members.accounts SET status = 'blocked'")
s, b = call("GET", "/me")
check("被封鎖後 Session 立刻失效", s == 401, (s, b))
s, b = call("POST", "/login", {"username": "alice_1", "password": "another long passphrase 42"})
check("被封鎖不能登入", s == 403, (s, b))
ev = sql("SELECT string_agg(DISTINCT kind, ',') FROM members.events")
for k in ["signup", "signup_dup_email", "email_verified", "totp_enrolled", "login", "login_failed", "password_changed", "login_blocked"]:
    check(f"事件 {k}", k in ev, ev)

print()
print("全部通過" if failures == 0 else f"{failures} 項失敗")
sys.exit(1 if failures else 0)
