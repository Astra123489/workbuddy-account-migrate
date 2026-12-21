#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Unit tests for daily credit balances and check-in (gui_app/utils/credits.py).

Called from ``tests/run_tests.py`` via ``credits_tests(check, ROOT)``.  All
tests are offline: network sessions and the at-rest key provider are fakes,
and credentials are generated in temporary directories.
"""

import base64
import json
import os
import re
import sys
import tempfile
from pathlib import Path

_CJK_RE = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff]")


def _has_cjk(value):
    try:
        text = json.dumps(value, ensure_ascii=False, default=str)
    except Exception:
        text = str(value)
    return bool(_CJK_RE.search(text))


def _make_envelope(token, key, key_id, suite=1, extra_fields=None, tamper=False):
    """Build a ``$wbEncrypted`` field envelope using the client's AAD layout."""
    from Cryptodome.Cipher import AES
    from gui_app.utils import credits as cr

    nonce = os.urandom(12)
    cipher = AES.new(key, AES.MODE_GCM, nonce=nonce, mac_len=16)
    cipher.update(cr._field_aad(suite, key_id))
    ciphertext, tag = cipher.encrypt_and_digest(token.encode("utf-8"))
    if tamper:
        tag = bytes([tag[0] ^ 0xFF]) + tag[1:]
    env = {
        "suite": suite,
        "keyId": key_id,
        "nonce": base64.b64encode(nonce).decode("ascii"),
        "ciphertext": base64.b64encode(ciphertext).decode("ascii"),
        "authTag": base64.b64encode(tag).decode("ascii"),
    }
    if extra_fields:
        env.update(extra_fields)
    raw = json.dumps(env, separators=(",", ":")).encode("utf-8")
    return {
        "$wbEncrypted": True,
        "envelope": base64.b64encode(raw).decode("ascii"),
    }


def _write_info(directory, uid, token_field, email="", domain="",
                enterprise="", nickname=""):
    account = {"uid": uid, "nickname": nickname or email or uid}
    if enterprise:
        account["enterpriseId"] = enterprise
    auth = {"accessToken": token_field}
    if domain:
        auth["domain"] = domain
    path = Path(directory) / "{}.info".format(uid)
    path.write_text(json.dumps({"account": account, "auth": auth}), encoding="utf-8")
    return {
        "uid": uid,
        "email": email or uid,
        "file": str(path),
    }


class FakeResponse:
    def __init__(self, status_code, body):
        self.status_code = status_code
        self._body = body

    def json(self):
        if self._body is None:
            raise ValueError("not json")
        return self._body


class FakeSession:
    def __init__(self, calls, handler):
        self.calls = calls
        self.handler = handler
        self.closed = False

    def post(self, url, json=None, headers=None, timeout=None):
        record = {
            "url": url,
            "json": json,
            "headers": dict(headers or {}),
            "timeout": timeout,
        }
        self.calls.append(record)
        result = self.handler(url, record["json"], record["headers"])
        if isinstance(result, FakeResponse):
            return result
        status, body = result
        return FakeResponse(status, body)

    def close(self):
        self.closed = True


def credits_tests(check, root):
    print("\n[19] Daily credit check-in and balances (credits)")

    root = Path(root)
    if str(root) not in sys.path:
        sys.path.insert(0, str(root))
    for m in ("gui_app.utils.credits",):
        sys.modules.pop(m, None)
    from gui_app.utils import credits as cr

    # --- 1) formatting and message sanitizing ---
    check("credit amount trims trailing zeros",
          cr.format_credit_amount("12.3400") == "12.34")
    check("credit amount rounds half up to two decimals",
          cr.format_credit_amount("12.345") == "12.35")
    check("credit amount shows zero as 0", cr.format_credit_amount(0) == "0")
    check("credit amount rejects NaN", _raises(cr.CreditsError,
                                               lambda: cr.format_credit_amount("NaN")))
    check("credit amount rejects bool", _raises(cr.CreditsError,
                                                lambda: cr.format_credit_amount(True)))
    msg = cr._safe_message("  额度不足 please retry  ", "fallback")
    check("CJK server messages are replaced by fallback",
          msg == "fallback" and not _has_cjk(msg))
    check("English server messages are kept and whitespace collapsed",
          cr._safe_message("  already   checked  ", "fallback") == "already checked")

    # --- 2) key derivation and field envelope ---
    secret_b64 = base64.b64encode(bytes(range(32))).decode("ascii")
    key, key_id = cr.derive_key_material(secret_b64)
    check("key derivation is deterministic SHA-256 of the secret string",
          key == __import__("hashlib").sha256(secret_b64.encode("utf-8")).digest()
          and key_id == __import__("hashlib").sha256(key).hexdigest()[:16])
    check("wrong-length secret is rejected",
          _raises(cr.CreditsError,
                  lambda: cr.derive_key_material(base64.b64encode(b"short").decode())))
    check("non-canonical base64 secret is rejected",
          _raises(cr.CreditsError,
                  lambda: cr.derive_key_material("!!!!")))

    wrapper = _make_envelope("secret-token-value", key, key_id)
    check("envelope key id is parsed", cr.envelope_key_id(wrapper) == key_id)
    check("invalid envelope key id returns None",
          cr.envelope_key_id({"envelope": "not-base64!!"}) is None)
    check("encrypted field decrypts to the original token",
          cr.decode_encrypted_field(wrapper, key, key_id) == "secret-token-value")
    check("tampered envelope authentication fails",
          _raises(cr.CredentialKeyMismatch,
                  lambda: cr.decode_encrypted_field(
                      _make_envelope("x", key, key_id, tamper=True), key, key_id)))
    check("wrong key id is reported as mismatch",
          _raises(cr.CredentialKeyMismatch,
                  lambda: cr.decode_encrypted_field(wrapper, key, "0" * 16)))
    check("unsupported suite is rejected",
          _raises(cr.CreditsError,
                  lambda: cr.decode_encrypted_field(
                      _make_envelope("x", key, key_id, suite=2), key, key_id)))
    check("unexpected envelope fields are rejected",
          _raises(cr.CreditsError,
                  lambda: cr.decode_encrypted_field(
                      _make_envelope("x", key, key_id,
                                     extra_fields={"purpose": "x"}),
                      key, key_id)))

    # --- 3) response parsers ---
    status = cr.parse_checkin_status({
        "code": 0,
        "data": {
            "active": True,
            "today_checked_in": False,
            "daily_credit": "50.00",
            "today_credit": 0,
            "streak_days": "4",
            "cumulative_days": 9,
            "total_credits": 120,
        },
    })
    check("check-in status maps all fields",
          status["active"] is True
          and status["today_checked_in"] is False
          and status["daily_credit"] == "50"
          and status["today_credit"] == "0"
          and status["streak_days"] == 4
          and status["cumulative_days"] == 9
          and status["total_credits"] == 120)
    err = _capture_error(cr.CreditsError,
                         lambda: cr.parse_checkin_status(
                             {"code": 1001, "msg": "额度不足"}))
    check("check-in status API error is English-only and keeps the code",
          err is not None and not _has_cjk(err)
          and "1001" in err, err)
    check("check-in status without data raises",
          _raises(cr.CreditsError,
                  lambda: cr.parse_checkin_status({"code": 0, "data": None})))

    summary = cr.parse_resource_summary({
        "code": 0,
        "data": {
            "TotalCredits": "123.40",
            "IsPaidUser": True,
            "SubscriptionPackageName": "Pro",
        },
    })
    check("resource summary parses TotalCredits and plan",
          summary == {"balance": "123.4", "is_paid": True,
                      "subscription": "Pro"}, str(summary))
    fallback = cr.parse_resource_summary({
        "code": 0,
        "data": {
            "Packages": [
                {"PackageCode": "p1", "CycleRemainCapacity": 10},
                {"PackageCode": "p2", "CycleRemainCapacity": "2.5"},
            ],
            "CreditGroups": [
                {"PackageCode": "g1", "CycleRemainCapacity": 4},
            ],
        },
    })
    check("resource summary sums cycle remain capacities when TotalCredits is absent",
          fallback["balance"] == "16.5", str(fallback))
    bad_total = cr.parse_resource_summary({
        "code": 0,
        "data": {
            "TotalCredits": "",
            "Packages": [{"CycleRemainCapacity": 7}],
        },
    })
    check("resource summary falls back when TotalCredits is unreadable",
          bad_total["balance"] == "7", str(bad_total))
    err = _capture_error(cr.CreditsError,
                         lambda: cr.parse_resource_summary(
                             {"code": 403, "msg": "没有权限"}))
    check("resource summary API errors are English-only",
          err is not None and not _has_cjk(err), err)

    claimed = cr.parse_claim_response({
        "code": 0,
        "data": {"credit": 100, "streak_days": 3, "credit_delayed": False},
    })
    check("claim success reports credited points and streak",
          claimed["state"] == "claimed"
          and claimed["credit"] == "100"
          and claimed["streak_days"] == 3
          and claimed["checked_in_today"] is True
          and claimed["message"] == "Checked in (+100 credits).", str(claimed))
    zero_credit = cr.parse_claim_response({"code": 0, "data": {"credit": 0}})
    check("zero-credit claim is still reported as checked in",
          zero_credit["state"] == "claimed"
          and zero_credit["credit"] == ""
          and zero_credit["message"] == "Checked in.", str(zero_credit))
    delayed = cr.parse_claim_response({
        "code": 0,
        "data": {"credit": 50, "credit_delayed": True, "message": "Delayed."},
    })
    check("delayed credit claim keeps the delayed state",
          delayed["state"] == "claimed_delayed"
          and delayed["message"] == "Delayed."
          and delayed["checked_in_today"] is True, str(delayed))
    delayed_cjk = cr.parse_claim_response({
        "code": 0,
        "data": {"credit": 50, "credit_delayed": True, "message": "稍后到账"},
    })
    check("delayed credit message is sanitized",
          delayed_cjk["state"] == "claimed_delayed"
          and not _has_cjk(delayed_cjk)
          and "delayed" in delayed_cjk["message"].lower(), str(delayed_cjk))

    already = cr.parse_claim_response({"code": 1001, "msg": "今日已签到"})
    check("already-checked-in code uses English default when server is Chinese",
          already["state"] == "already_checked_in"
          and already["message"] == "Already checked in today."
          and already["checked_in_today"] is True, str(already))
    already_en = cr.parse_claim_response({"code": 1001, "msg": "Done already."})
    check("already-checked-in code keeps English server message",
          already_en["message"] == "Done already.")
    check("not-eligible code maps",
          cr.parse_claim_response({"code": 1002})["state"] == "not_eligible")
    check("event-ended code maps",
          cr.parse_claim_response({"code": 1003})["state"] == "event_ended")
    unknown = cr.parse_claim_response({"code": 9999, "msg": "故障"})
    check("unknown claim business code fails safely in English",
          unknown["state"] == "failed"
          and "9999" in unknown["message"]
          and not _has_cjk(unknown), str(unknown))
    check("non-object claim response is rejected",
          _raises(cr.CreditsError,
                  lambda: cr.parse_claim_response(["not", "a", "dict"])))

    # --- 4) credentials headers and API routing (offline fake session) ---
    tmp = tempfile.TemporaryDirectory()
    try:
        tok_a = "token-alpha"
        acc_a = _write_info(tmp.name, "uid-a", _make_envelope(tok_a, key, key_id),
                            email="alpha@example.com", domain="workbuddy.ai",
                            enterprise="ent-123")
        acc_b = _write_info(tmp.name, "uid-b", _make_envelope("token-b", key, key_id),
                            email="beta@example.com")
        acc_c = _write_info(tmp.name, "uid-c", _make_envelope("token-c", key, key_id),
                            email="gamma@example.com")
        acc_d = _write_info(tmp.name, "uid-d", _make_envelope("token-d", key, key_id),
                            email="delta@example.com")
        acc_plain = _write_info(tmp.name, "uid-plain", "plain-token",
                                email="plain@example.com")

        key_calls = []

        def key_provider(expected_key_id, force):
            key_calls.append((expected_key_id, force))
            return key, key_id

        calls = []

        def handler(url, payload, headers):
            uid = headers.get("X-User-Id")
            path = url.split("workbuddy.ai", 1)[-1]
            if path.endswith("/checkin-activity-status"):
                if uid == "uid-a":
                    return 200, {"code": 0, "data": {
                        "active": True, "today_checked_in": False,
                        "daily_credit": 100, "streak_days": 2,
                    }}
                if uid == "uid-b":
                    return 200, {"code": 0, "data": {
                        "active": True, "today_checked_in": True,
                        "daily_credit": 100, "streak_days": 5,
                    }}
                if uid == "uid-c":
                    return 200, {"code": 0, "data": {
                        "active": False, "today_checked_in": False,
                    }}
                if uid == "uid-d":
                    return 200, {"code": 0, "data": {
                        "active": True, "today_checked_in": False,
                    }}
                if uid == "uid-plain":
                    return 200, {"code": 0, "data": {
                        "active": True, "today_checked_in": True,
                    }}
                return 200, {"code": 0, "data": {"active": True,
                                                 "today_checked_in": True}}
            if path.endswith("/daily-checkin"):
                if uid == "uid-a":
                    return 200, {"code": 0, "data": {
                        "credit": 100, "streak_days": 3,
                    }}
                if uid == "uid-d":
                    return 200, {"code": 1001, "msg": "今日已签到"}
                return 200, {"code": 9999, "msg": "unexpected claim"}
            if path.endswith("/get-user-resource-summary"):
                if uid == "uid-c":
                    return 500, {"code": 500, "msg": "server error"}
                return 200, {"code": 0, "data": {
                    "TotalCredits": "250.50",
                    "IsPaidUser": uid == "uid-a",
                    "SubscriptionPackageName": "Free" if uid != "uid-a" else "Pro",
                }}
            return 404, {"code": 404, "msg": "not found"}

        saved = {
            "uid-a": acc_a,
            "uid-b": acc_b,
            "uid-c": acc_c,
            "uid-d": acc_d,
            "uid-plain": acc_plain,
        }
        client = cr.CreditsClient(
            base_url="https://www.workbuddy.ai",
            max_workers=1,
            key_provider=key_provider,
            session_factory=lambda: FakeSession(calls, handler),
        )
        results = {r["uid"]: r for r in client.checkin_all(saved)}

        a_calls = [c for c in calls if c["headers"].get("X-User-Id") == "uid-a"]
        a_urls = [c["url"] for c in a_calls]
        check("check-in calls status, claim and summary with verified endpoints",
              a_urls == [
                  "https://www.workbuddy.ai/v2/billing/meter/checkin-activity-status",
                  "https://www.workbuddy.ai/v2/billing/meter/daily-checkin",
                  "https://www.workbuddy.ai/billing/meter/get-user-resource-summary",
              ], str(a_urls))
        h = a_calls[0]["headers"]
        check("request headers carry decrypted bearer token and account id",
              h.get("Authorization") == "Bearer " + tok_a
              and h.get("X-User-Id") == "uid-a"
              and h.get("Accept") == "application/json"
              and h.get("Content-Type") == "application/json"
              and h.get("User-Agent") == cr.CLIENT_USER_AGENT, str(h))
        check("request headers include domain and enterprise/tenant headers",
              h.get("X-Domain") == "workbuddy.ai"
              and h.get("X-Enterprise-Id") == "ent-123"
              and h.get("X-Tenant-Id") == "ent-123", str(h))
        check("all POST bodies are empty JSON objects",
              all(c["json"] == {} for c in calls))
        check("billing timeout is forwarded",
              all(c["timeout"] == 20.0 for c in calls))

        ra, rb, rc, rd = (results["uid-a"], results["uid-b"],
                          results["uid-c"], results["uid-d"])
        check("account needing check-in is claimed and balance refreshed",
              ra["checkin_state"] == "claimed"
              and ra["checkin_credit"] == "100"
              and ra["balance_ok"] is True
              and ra["balance"] == "250.5"
              and ra["is_paid"] is True
              and ra["subscription"] == "Pro", str(ra))
        check("already-checked-in account is not claimed again",
              rb["checkin_state"] == "already_checked_in"
              and rb["streak_days"] == 5
              and rb["balance_ok"] is True
              and not any(
                  c["headers"].get("X-User-Id") == "uid-b"
                  and c["url"].endswith("/daily-checkin") for c in calls),
              str(rb))
        check("inactive account skips claim and still loads balance",
              rc["checkin_state"] == "inactive"
              and not any(
                  c["headers"].get("X-User-Id") == "uid-c"
                  and c["url"].endswith("/daily-checkin") for c in calls),
              str(rc))
        check("balance failure is isolated from a successful balance on another account",
              rc["balance_ok"] is False
              and ("server error" in rc["balance_error"]
                   or "HTTP 500" in rc["balance_error"]),
              str(rc))
        check("server already-checked-in code is handled as success",
              rd["checkin_state"] == "already_checked_in"
              and rd["checkin_message"] == "Already checked in today."
              and rd["checked_in_today"] is True
              and rd["balance"] == "250.5", str(rd))
        check("plaintext saved token is accepted",
              results["uid-plain"]["checkin_state"] == "already_checked_in"
              and results["uid-plain"]["balance"] == "250.5",
              str(results["uid-plain"]))
        check("no token leaks into the result dictionaries",
              tok_a not in json.dumps(results)
              and "token-b" not in json.dumps(results)
              and "plain-token" not in json.dumps(results))
        check("all user-facing result strings are Chinese-free",
              not _has_cjk(results))

        # balance-only refresh must not call check-in endpoints
        calls.clear()
        balances = {r["uid"]: r for r in client.fetch_balances(saved)}
        paths = {c["url"].split("workbuddy.ai", 1)[-1] for c in calls}
        check("balance refresh calls only the resource summary endpoint",
              paths == {"/billing/meter/get-user-resource-summary"}, str(paths))
        check("balance refresh leaves check-in state untouched",
              balances["uid-a"]["checkin_state"] == "not_run"
              and balances["uid-a"]["balance"] == "250.5"
              and balances["uid-c"]["balance_ok"] is False,
              str(balances))

        # --- 5) per-account isolation and key failure handling ---
        calls.clear()
        key_fail_calls = []

        def failing_key_provider(expected_key_id, force):
            key_fail_calls.append((expected_key_id, force))
            raise cr.CreditsError("WorkBuddy credential key unavailable.")

        client_fail = cr.CreditsClient(
            key_provider=failing_key_provider,
            max_workers=1,
            session_factory=lambda: FakeSession(calls, handler),
        )
        failed_results = {r["uid"]: r for r in
                          client_fail.fetch_balances({"uid-a": acc_a,
                                                      "uid-plain": acc_plain})}
        check("key failure isolates encrypted accounts but keeps plaintext ones working",
              failed_results["uid-a"]["balance_ok"] is False
              and failed_results["uid-a"]["balance_error"]
              == "WorkBuddy credential key unavailable."
              and failed_results["uid-plain"]["balance_ok"] is True,
              str(failed_results))
        check("key failure does not rescan once per encrypted account",
              len(key_fail_calls) == 1
              and [c["headers"]["X-User-Id"] for c in calls] == ["uid-plain"],
              "{} {}".format(key_fail_calls, [c["headers"].get("X-User-Id") for c in calls]))

        # missing credentials file: one bad account does not stop the other
        missing = {"uid-missing": {"uid": "uid-missing", "email": "missing@example.com",
                                   "file": str(Path(tmp.name) / "missing.info")}}
        calls.clear()
        mixed = {r["uid"]: r for r in client_fail.checkin_all(
            {"uid-missing": missing["uid-missing"],
             "uid-plain": acc_plain})}
        check("missing credentials file is isolated to its account",
              mixed["uid-missing"]["checkin_state"] == "failed"
              and mixed["uid-missing"]["balance_ok"] is False
              and mixed["uid-missing"]["balance_error"]
              and mixed["uid-plain"]["checkin_state"] == "already_checked_in"
              and mixed["uid-plain"]["balance_ok"] is True,
              str(mixed))

        # key provider returning stale key first is retried with force=True
        attempt_state = {"calls": 0}

        def rotating_key_provider(expected_key_id, force):
            attempt_state["calls"] += 1
            if force:
                return key, key_id
            wrong = bytes([7]) * 32
            return wrong, __import__("hashlib").sha256(wrong).hexdigest()[:16]

        retry_client = cr.CreditsClient(
            key_provider=rotating_key_provider,
            session_factory=lambda: FakeSession([], handler),
        )
        headers, _ = retry_client._build_headers(acc_a)
        check("stale key is retried with a forced refresh",
              headers.get("Authorization") == "Bearer " + tok_a
              and attempt_state["calls"] >= 2,
              str(attempt_state))

        # domestic edition base URL
        domestic = cr.CreditsClient(edition="domestic", key_provider=key_provider)
        check("domestic edition uses the domestic billing host",
              domestic.base_url == "https://www.workbuddy.cn",
              domestic.base_url)
        intl = cr.CreditsClient(edition="intl", key_provider=key_provider)
        check("international edition uses the international billing host",
              intl.base_url == "https://www.workbuddy.ai", intl.base_url)
    finally:
        tmp.cleanup()


def _raises(exc_type, fn):
    try:
        fn()
    except exc_type:
        return True
    except Exception:
        return False
    return False


def _capture_error(exc_type, fn):
    try:
        fn()
    except exc_type as exc:
        return str(exc)
    except Exception:
        return None
    return None


if __name__ == "__main__":
    _pass, _fail = [], []

    def _check(name, cond, detail=""):
        if cond:
            _pass.append(name)
        else:
            _fail.append(name)
            print("FAIL:", name, "|", detail)

    credits_tests(_check, Path(__file__).resolve().parent.parent)
    print("CREDITS TESTS: pass {} fail {}".format(len(_pass), len(_fail)))
    sys.exit(1 if _fail else 0)
