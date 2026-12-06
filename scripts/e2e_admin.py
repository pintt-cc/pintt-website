"""後台 API 端對端測試（由 e2e-admin.sh 呼叫）。只用標準函式庫。"""

import base64
import hashlib
import hmac
import json
import struct
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

BASE, PW = sys.argv[1], sys.argv[2]
cookie = None
failures = 0


def totp(secret_b32, step=None):
    key = base64.b32decode(secret_b32 + "=" * (-len(secret_b32) % 8))
    step = int(time.time()) // 30 if step is None else step
    d = hmac.new(key, struct.pack(">Q", step), hashlib.sha1).digest()
    o = d[-1] & 0x0F
    return "%06d" % ((struct.unpack(">I", d[o : o + 4])[0] & 0x7FFFFFFF) % 1_000_000)


def call(method, path, body=None, csrf=True, use_cookie=True):
    global cookie
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(BASE + path, data=data, method=method)
    if data is not None:
        req.add_header("Content-Type", "application/json")
    if csrf:
        req.add_header("X-Pintt-CSRF", "1")
    if cookie and use_cookie:
        req.add_header("Cookie", cookie)
    try:
        with urllib.request.urlopen(req) as r:
            status, raw, headers = r.status, r.read(), r.headers
    except urllib.error.HTTPError as e:
        status, raw, headers = e.code, e.read(), e.headers
    sc = headers.get("Set-Cookie")
    if sc:
        cookie = sc.split(";")[0]
        if cookie.endswith("="):
            cookie = None
    try:
        return status, json.loads(raw)
    except ValueError:
        return status, raw.decode(errors="replace")


def check(name, cond, detail=""):
    global failures
    print(("  ok   " if cond else "  FAIL ") + name + ("" if cond else f"  ← {detail}"))
    if not cond:
        failures += 1


print("登入流程")
s, b = call("POST", "/api/auth/login", {"username": "e2e_admin", "password": "wrong"})
check("錯誤密碼 → 401", s == 401, (s, b))
s, b = call("POST", "/api/auth/login", {"username": "nobody", "password": "x"})
check("不存在的帳號 → 401（同樣訊息）", s == 401 and b.get("message", "").startswith("帳號或密碼錯誤"), (s, b))
s, b = call("POST", "/api/auth/login", {"username": "e2e_admin", "password": PW}, csrf=False)
check("沒有 CSRF 標頭 → 403", s == 403, (s, b))
s, b = call("POST", "/api/auth/login", {"username": "E2E_Admin", "password": PW})
check("正確帳密（大小寫不拘）→ 要求設定 TOTP", s == 200 and b.get("next") == "totp_enroll", (s, b))
s, b = call("GET", "/api/me")
check("還沒過 TOTP 不算登入", s == 401, (s, b))

s, b = call("GET", "/api/auth/totp/enroll")
secret = b.get("secret", "")
check("取得 TOTP 設定", s == 200 and b.get("otpauth_uri", "").startswith("otpauth://totp/PinTT:e2e_admin?"), (s, b))
s, b = call("POST", "/api/auth/totp/enroll", {"code": "000000"})
check("錯誤驗證碼 → 401", s == 401, (s, b))
step = int(time.time()) // 30
s, b = call("POST", "/api/auth/totp/enroll", {"code": totp(secret, step)})
codes = b.get("recovery_codes", []) if isinstance(b, dict) else []
check("設定完成並拿到 10 組復原碼", s == 200 and len(codes) == 10, (s, b))

s, b = call("GET", "/api/me")
check("完整登入、必須改密碼", s == 200 and b.get("must_change_password") is True and b.get("role") == "super", (s, b))
s, b = call("GET", "/api/articles")
check("改密碼前不能操作", s == 403 and b.get("message") == "must_change_password", (s, b))
s, b = call("POST", "/api/auth/password", {"current": PW, "new": "short"})
check("太短的新密碼 → 400", s == 400, (s, b))
NEWPW = "e2e correct horse battery staple"
s, b = call("POST", "/api/auth/password", {"current": PW, "new": NEWPW})
check("改密碼成功", s == 200, (s, b))
s, b = call("GET", "/api/articles?q=test%25_")
check("搜尋文章", s == 200 and "items" in b, (s, b))

print("敏感操作")
s, b = call("POST", "/api/admins", {"username": "e2e_reviewer", "role": "reviewer"})
check("沒重新驗證 → 403 reauth_required", s == 403 and b.get("message") == "reauth_required", (s, b))
s, b = call("POST", "/api/auth/reauth", {"code": totp(secret, step)})
check("重用同一組 TOTP → 401（防重放）", s == 401, (s, b))
s, b = call("POST", "/api/auth/reauth", {"code": totp(secret, step + 1)})
check("下一組 TOTP 重新驗證成功", s == 200, (s, b))
s, b = call("POST", "/api/admins", {"username": "e2e_reviewer", "role": "reviewer"})
check("新增審核員，拿到初始密碼", s == 200 and len(b.get("temporary_password", "")) == 20, (s, b))
s, b = call("PATCH", "/api/admins/1", {"disabled": True})
check("不能停用自己", s == 400, (s, b))
s, b = call("POST", "/api/articles/999999/purge", {"confirm_ptt_id": "x"})
check("清除不存在的文章 → 404", s == 404, (s, b))

print("網站設定")
s, b = call("GET", "/api/settings")
keys = {i["key"]: i for i in b.get("items", [])} if s == 200 else {}
check("列出設定", "crawler.hot_threshold" in keys and keys["crawler.hot_threshold"]["is_default"], (s, str(b)[:200]))
s, b = call("PUT", "/api/settings/crawler.hot_threshold", {"value": 50})
check("修改設定（已重新驗證）", s == 200, (s, b))
s, b = call("PUT", "/api/settings/crawler.request_gap_ms", {"value": 200})
check("低於禮貌底線 → 400", s == 400, (s, b))
s, b = call("PUT", "/api/settings/crawler.publish_after_hours", {"value": 2000})
check("與複查時程不一致 → 400", s == 400 and "公開時間" in b.get("message", ""), (s, b))
s, b = call("PUT", "/api/settings/no.such.key", {"value": 1})
check("未知設定 → 404", s == 404, (s, b))
s, b = call("GET", "/api/settings")
v = {i["key"]: i for i in b.get("items", [])}.get("crawler.hot_threshold", {})
check("新值生效", v.get("value") == 50 and v.get("updated_by") == "e2e_admin", v)
s, b = call("DELETE", "/api/settings/crawler.hot_threshold")
check("還原預設", s == 200, (s, b))
s, b = call("GET", "/api/settings/history?key=crawler.hot_threshold")
h = b.get("items", []) if s == 200 else []
check("設定歷史記錄兩次變更與操作者", len(h) == 2 and h[0]["new_value"] is None and h[1]["new_value"] == 50
      and all(x["changed_by"] == "e2e_admin" for x in h), h)
s, b = call("GET", "/api/version")
check("版本資訊含資料庫結構版本", s == 200 and b.get("schema", "").startswith("0022"), (s, b))

print("快照、停止觀察、使用者遮蔽")
DB = sys.argv[3]
def sql(q):
    out = subprocess.run(["docker", "exec", "-i", DB, "psql", "-U", "pintt_owner", "-d", "pintt", "-Atq", "-v", "ON_ERROR_STOP=1"],
                         input=q, capture_output=True, text=True, check=True)
    return out.stdout.strip()
art = sql(r"""
INSERT INTO archive.articles (board_id, ptt_id, index_title, index_author, posted_ts, captured_at, last_fetched_at,
                              next_check_at, latest_body, first_seen_at)
VALUES (1, 'M.1700000000.A.ABC', 'e2e', 'tester', now() - interval '2 hours', now() - interval '2 hours', now(),
        now() + interval '1 hour', 'body', now() - interval '2 hours') RETURNING id;
""").splitlines()[0]
sql(f"""
INSERT INTO archive.pushes (article_id, push_hash, occurrence, ord, tag, user_id, content, time_text, first_seen_at, last_seen_at)
VALUES ({art}, sha256('a'), 1, 0, '推', 'spammer', 'x', '01/01 00:00', now() - interval '2 hours', now()),
       ({art}, sha256('b'), 1, 1, '推', 'spammer', 'y', '01/01 00:01', now() - interval '1 hour', now()),
       ({art}, sha256('c'), 1, 2, '噓', 'normal', 'z', '01/01 00:02', now() - interval '1 hour', now());
INSERT INTO archive.snapshots (article_id, taken_at, body_seq, push_count, pushes_added)
SELECT {art}, first_seen_at, 0, 0, 0 FROM archive.pushes WHERE article_id = {art} GROUP BY first_seen_at;
""")
s, b = call("GET", f"/api/articles/{art}")
check("文章含快照列表", s == 200 and len(b.get("snapshots", [])) == 2, (s, str(b)[:300]))
first = b["snapshots"][0]["taken_at"] if s == 200 else ""
s, b = call("GET", f"/api/articles/{art}/snapshot?at={urllib.parse.quote(first)}")
check("第一個快照只有當時的 1 則推文", s == 200 and len(b.get("pushes", [])) == 1 and b.get("body") == "body", (s, b))
s, b = call("POST", "/api/mask-rules", {"user_id": "spammer", "article_id": None, "note": "e2e"})
check("全站遮蔽使用者 → 遮掉 2 則", s == 200 and b.get("masked") == 2, (s, b))
rule = b.get("id")
s, b = call("POST", "/api/mask-rules", {"user_id": "spammer", "article_id": None})
check("重複規則 → 409", s == 409, (s, b))
s, b = call("POST", "/api/mask-rules", {"user_id": "bad id!", "article_id": None})
check("ID 格式錯誤 → 400", s == 400, (s, b))
sql(f"""INSERT INTO archive.pushes (article_id, push_hash, occurrence, ord, tag, user_id, content, time_text)
        VALUES ({art}, sha256('d'), 1, 3, '推', 'spammer', 'later', '01/01 00:03');""")
masked = sql(f"SELECT count(*) FROM archive.pushes WHERE article_id = {art} AND masked_at IS NOT NULL AND mask_rule_id = {rule}")
check("之後新抓到的推文自動遮蔽", masked == "3", masked)
s, b = call("POST", "/api/mask-rules", {"user_id": "spammer", "article_id": int(art)})
check("同一人再加本篇規則", s == 200 and b.get("masked") == 0, (s, b))
s, b = call("DELETE", f"/api/mask-rules/{rule}")
check("解除全站規則 → 由本篇規則接手（仍遮蔽）", s == 200 and b.get("unmasked") == 0, (s, b))
s, b = call("GET", f"/api/articles/{art}")
check("文章頁列出遮蔽規則", s == 200 and len(b.get("mask_rules", [])) == 1
      and sum(1 for p in b["pushes"] if p["masked_at"]) == 3, (s, str(b)[:300]))
s, b = call("GET", "/api/mask-rules?user=spam")
check("依 ID 搜尋規則", s == 200 and len(b.get("items", [])) == 1, (s, b))
s, b = call("POST", f"/api/articles/{art}/watch", {"stopped": True, "note": None})
check("停止觀察", s == 200, (s, b))
st = sql(f"SELECT next_check_at IS NULL AND watch_stopped_at IS NOT NULL FROM archive.articles WHERE id = {art}")
check("停止後不再排程", st == "t", st)
s, b = call("POST", f"/api/articles/{art}/watch", {"stopped": True, "note": None})
check("重複停止 → 409", s == 409, (s, b))
s, b = call("POST", f"/api/articles/{art}/watch", {"stopped": False, "note": None})
check("恢復觀察", s == 200, (s, b))

print("線上申請案件")
c1 = sql(f"""INSERT INTO requests.cases (kind, mode, status, article_id, target, relation, reason_code, reason, email_hash)
             VALUES ('article', 'review', 'pending', {art}, 'x', 'author', 'privacy', 'e2e', '\\x00') RETURNING id;""").splitlines()[0]
s, b = call("GET", "/api/requests")
check("待處理列表", s == 200 and b.get("open") == 1 and b["items"][0]["id"] == int(c1) and b["items"][0]["has_email"], (s, str(b)[:300]))
s, b = call("GET", f"/api/requests/{c1}/proofs/0")
check("沒有的證明圖片 → 404", s == 404, (s, b))
s, b = call("POST", f"/api/requests/{c1}/decide", {"action": "revert"})
check("待審核不能撤銷 → 409", s == 409, (s, b))
s, b = call("POST", f"/api/requests/{c1}/decide", {"action": "approve", "note": "ok"})
check("通過 → 文章隱藏、排入通知", s == 200 and sql(f"SELECT public_hidden FROM archive.articles WHERE id = {art}") == "t"
      and sql(f"SELECT status, notify_pending FROM requests.cases WHERE id = {c1}") == "approved|t", (s, b))
s, b = call("POST", f"/api/requests/{c1}/decide", {"action": "revert"})
check("撤銷 → 恢復公開", s == 200 and sql(f"SELECT public_hidden FROM archive.articles WHERE id = {art}") == "f", (s, b))
c2 = sql(f"""INSERT INTO requests.cases (kind, mode, status, article_id, target, relation, reason_code, reason)
             VALUES ('article', 'review', 'pending', {art}, 'x', 'other', 'other', 'e2e') RETURNING id;""").splitlines()[0]
s, b = call("POST", f"/api/requests/{c2}/decide", {"action": "reject"})
check("駁回待審核 → 不變更文章", s == 200 and sql(f"SELECT public_hidden FROM archive.articles WHERE id = {art}") == "f", (s, b))

print("帳戶")
s, b = call("PATCH", "/api/account", {"display_name": "測試員"})
check("改顯示名稱", s == 200, (s, b))
s, b = call("GET", "/api/account")
check("帳戶資料", s == 200 and b.get("display_name") == "測試員" and b.get("recovery_codes_left") == 10
      and len(b.get("sessions", [])) == 1 and b["sessions"][0]["current"], (s, b))
s, b = call("PATCH", "/api/account", {"display_name": "x" * 33})
check("顯示名稱太長 → 400", s == 400, (s, b))
s, b = call("POST", "/api/account/recovery-codes")
check("重發復原碼（已重新驗證）", s == 200 and len(b.get("recovery_codes", [])) == 10, (s, b))
old_codes, codes = codes, b.get("recovery_codes", codes)
s, b = call("POST", "/api/account/logout-others")
check("登出其他裝置", s == 200, (s, b))

print("維運與通知")
s, b = call("GET", "/api/ops/status")
check("維運狀態（測試環境沒有代理 → 回報錯誤但不失敗）", s == 200 and b.get("host") is None and len(b.get("errors", [])) == 2, (s, b))
s, b = call("POST", "/api/ops/restart", {"service": "../db"})
check("服務名稱不合法 → 400", s == 400, (s, b))
s, b = call("POST", "/api/ops/restart", {"service": "crawler"})
check("代理不在時重啟失敗 → 400", s == 400, (s, b))
s, b = call("PUT", "/api/ops/ntfy-token", {"token": "tk_e2etesttoken123"})
check("設定 ntfy token", s == 200, (s, b))
enc = sql("SELECT length(value_enc) > 40 AND position(convert_to('tk_e2e', 'UTF8') in value_enc) = 0 FROM config.secrets WHERE key = 'notify.ntfy.token'")
check("token 加密存放", enc == "t", enc)
admin_read = subprocess.run(["docker", "exec", DB, "sh", "-c",
                             "PGPASSWORD=$(cat /run/secrets/db_admin_pw) psql -U pintt_admin -h 127.0.0.1 -d pintt -Atc "
                             "'SELECT value_enc FROM config.secrets'"], capture_output=True, text=True)
check("後台資料庫角色讀不到 token 密文", admin_read.returncode != 0 and "permission denied" in admin_read.stderr, admin_read.stderr[-200:])
admin_meta = subprocess.run(["docker", "exec", DB, "sh", "-c",
                             "PGPASSWORD=$(cat /run/secrets/db_admin_pw) psql -U pintt_admin -h 127.0.0.1 -d pintt -Atc "
                             "'SELECT key FROM config.secrets'"], capture_output=True, text=True)
check("（但看得到有哪些 key）", admin_meta.returncode == 0 and "notify.ntfy.token" in admin_meta.stdout, admin_meta.stderr[-200:])
s, b = call("POST", "/api/ops/notifications/test")
check("排入測試通知", s == 200, (s, b))
s, b = call("GET", "/api/ops/notifications")
check("通知列表（不含 token 內容）", s == 200 and b.get("ntfy_token") and "tk_" not in json.dumps(b)
      and any(n["source"] == "test" for n in b.get("items", [])), (s, b))
kinds = sql("SELECT string_agg(DISTINCT kind, ',') FROM ops.notifications")
check("登入事件有排入通知", "event.admin_login" in kinds, kinds)
s, b = call("PUT", "/api/ops/ntfy-token", {"token": None})
check("移除 token", s == 200 and sql("SELECT count(*) FROM config.secrets") == "0", (s, b))

print("稽核紀錄")
s, b = call("GET", "/api/audit/verify")
check("雜湊鏈完整", s == 200 and b.get("ok") is True and b.get("entries", 0) >= 8, (s, b))
s, b = call("GET", "/api/audit?limit=100")
actions = [e["action"] for e in b.get("entries", [])] if s == 200 else []
for a in ["admin_bootstrap", "login_failed", "totp_enrolled", "login", "password_changed", "reauth", "admin_created",
          "setting_changed", "setting_reset", "mask_rule_created", "mask_rule_deleted", "watch_stopped",
          "watch_resumed", "request_approve", "request_revert", "request_reject", "snapshot_viewed", "account_updated", "recovery_codes_regenerated", "service_restart",
          "service_restart_failed", "secret_set", "secret_deleted"]:
    check(f"有 {a}", a in actions, actions)

print("登出與復原碼")
s, b = call("POST", "/api/auth/logout")
check("登出", s == 200 and cookie is None, (s, b, cookie))
s, b = call("GET", "/api/me")
check("登出後 → 401", s == 401, (s, b))
s, b = call("POST", "/api/auth/login", {"username": "e2e_admin", "password": NEWPW})
check("再次登入 → 要求 TOTP", s == 200 and b.get("next") == "totp", (s, b))
s, b = call("POST", "/api/auth/totp", {"recovery_code": codes[0].upper()})
check("復原碼可用（不分大小寫）", s == 200, (s, b))
saved = cookie
call("POST", "/api/auth/logout")
call("POST", "/api/auth/login", {"username": "e2e_admin", "password": NEWPW})
s, b = call("POST", "/api/auth/totp", {"recovery_code": codes[0]})
check("同一組復原碼不能用第二次", s == 401, (s, b))
cookie = saved
s, b = call("GET", "/api/me")
check("登出過的舊 Session 不能再用", s == 401, (s, b))

print("帳號鎖定")
cookie = None
for _ in range(4):
    call("POST", "/api/auth/login", {"username": "e2e_reviewer", "password": "wrong"})
s, b = call("POST", "/api/auth/login", {"username": "e2e_reviewer", "password": "wrong"})
check("連續 5 次錯誤", s in (401, 429), (s, b))
s, b = call("POST", "/api/auth/login", {"username": "e2e_reviewer", "password": "x" * 20})
check("鎖定中或被限流（不洩漏原因）", s in (401, 429), (s, b))

print()
print("全部通過" if failures == 0 else f"{failures} 項失敗")
sys.exit(1 if failures else 0)
