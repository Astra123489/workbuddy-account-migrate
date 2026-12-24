"""Daily credit check-in and credit balances for saved WorkBuddy accounts.

Saved ``*.info`` files store the OAuth tokens in WorkBuddy's at-rest field
envelopes.  The client derives the field key from its build-time at-rest key
payload, which is only available inside the running client process, so the key
is read from that process's memory on demand and kept in memory only.  Plain
tokens and keys are never logged or written to disk.
"""

from __future__ import annotations

import base64
import binascii
import hashlib
import json
import os
import re
import struct
import sys
import threading
from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal, InvalidOperation, ROUND_HALF_UP
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Tuple


INTL_BASE_URL = "https://www.workbuddy.ai"
DOMESTIC_BASE_URL = "https://www.workbuddy.cn"
DEFAULT_BASE_URLS = {
    "intl": INTL_BASE_URL,
    "domestic": DOMESTIC_BASE_URL,
}
CHECKIN_STATUS_PATH = "/v2/billing/meter/checkin-activity-status"
CHECKIN_CLAIM_PATH = "/v2/billing/meter/daily-checkin"
RESOURCE_SUMMARY_PATH = "/billing/meter/get-user-resource-summary"
CLIENT_USER_AGENT = "WorkBuddyAI/5.12.5"

_CLAIM_STATE_BY_CODE = {
    1001: "already_checked_in",
    1002: "not_eligible",
    1003: "event_ended",
}
_CJK_RE = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff]")
_KEY_PAYLOAD_RE = re.compile(rb'"atRestSecretKey"\s*:\s*"([A-Za-z0-9+/]{43}=)"')
_KEY_ID_RE = re.compile(r"^[0-9a-f]{16}$")

_KEY_CACHE_LOCK = threading.Lock()
_KEY_CACHE: Optional[Tuple[bytes, str]] = None


class CreditsError(RuntimeError):
    """Safe, user-facing error for credit lookups/check-ins."""


class CredentialsUnavailableError(CreditsError):
    """The local saved token could not be decrypted."""


class CredentialKeyMismatch(CreditsError):
    """The available at-rest key does not match a credential envelope."""


def _safe_message(value: Any, fallback: str = "Request rejected by WorkBuddy.") -> str:
    """Return a short English-only message (never echo CJK server text)."""
    if not isinstance(value, str):
        return fallback
    text = " ".join(value.split())
    if not text:
        return fallback
    if _CJK_RE.search(text):
        return fallback
    return text[:200]


def _optional_safe_message(value: Any) -> str:
    """Return a sanitized server message, or an empty string if unusable."""
    return _safe_message(value, "")


def _safe_error(exc: BaseException) -> str:
    if isinstance(exc, CreditsError):
        return str(exc)
    return "Request failed ({}).".format(type(exc).__name__)


def format_credit_amount(value: Any) -> str:
    """Format a credit value with at most two decimals, trimming zeros."""
    if isinstance(value, bool):
        raise CreditsError("WorkBuddy returned an invalid credit balance.")
    try:
        dec = Decimal(str(value))
    except (InvalidOperation, ValueError, TypeError):
        raise CreditsError("WorkBuddy returned an invalid credit balance.") from None
    if not dec.is_finite():
        raise CreditsError("WorkBuddy returned an invalid credit balance.")
    dec = dec.quantize(Decimal("0.01"), rounding=ROUND_HALF_UP)
    if dec == 0:
        return "0"
    text = format(dec, "f")
    if "." in text:
        text = text.rstrip("0").rstrip(".")
    return text


def _decode_canonical_base64(value: Any, label: str) -> bytes:
    if not isinstance(value, str) or not value:
        raise CreditsError("Invalid {} in saved credentials.".format(label))
    try:
        raw = base64.b64decode(value.encode("ascii"), validate=True)
    except (ValueError, UnicodeEncodeError, binascii.Error):
        raise CreditsError("Invalid {} in saved credentials.".format(label)) from None
    if base64.b64encode(raw).decode("ascii") != value:
        raise CreditsError("Invalid {} in saved credentials.".format(label))
    return raw


def _length_prefixed(value: str) -> bytes:
    raw = value.encode("utf-8")
    return struct.pack(">I", len(raw)) + raw


def _field_aad(suite: int, key_id: str) -> bytes:
    # Matches the client's authenticated-context AAD for sym-v1 fields.
    return (
        b"WB-AAD\x00"
        + b"\x01"
        + _length_prefixed("WBEV1")
        + _length_prefixed("sym-v1")
        + struct.pack(">I", suite)
        + _length_prefixed(key_id)
        + b"\x02"
        + b"\x00"
        + b"\x00"
    )


def derive_key_material(secret_b64: str) -> Tuple[bytes, str]:
    """Derive the AES-256 field key and key id from the build payload."""
    raw_secret = _decode_canonical_base64(secret_b64, "at-rest key")
    if len(raw_secret) != 32 or not any(raw_secret):
        raise CreditsError("Invalid at-rest key payload.")
    key = hashlib.sha256(secret_b64.encode("utf-8")).digest()
    key_id = hashlib.sha256(key).hexdigest()[:16]
    return key, key_id


def envelope_key_id(wrapper: Any) -> Optional[str]:
    if not isinstance(wrapper, dict):
        return None
    envelope = wrapper.get("envelope")
    if not isinstance(envelope, str) or not envelope:
        return None
    try:
        env = json.loads(base64.b64decode(envelope).decode("utf-8"))
    except Exception:
        return None
    key_id = env.get("keyId") if isinstance(env, dict) else None
    return key_id if isinstance(key_id, str) and _KEY_ID_RE.match(key_id) else None


def decode_encrypted_field(wrapper: Dict[str, Any], key: bytes, key_id: str) -> str:
    """Decrypt a ``$wbEncrypted`` field envelope."""
    if len(key) != 32:
        raise CreditsError("Invalid at-rest key length.")
    if not isinstance(wrapper, dict) or not isinstance(wrapper.get("envelope"), str):
        raise CreditsError("Saved credentials are not in the expected format.")
    try:
        env = json.loads(base64.b64decode(wrapper["envelope"]).decode("utf-8"))
    except Exception:
        raise CreditsError("Saved credential envelope is unreadable.") from None
    if not isinstance(env, dict):
        raise CreditsError("Saved credential envelope is unreadable.")
    if env.get("keyId") != key_id:
        raise CredentialKeyMismatch("Saved credential key id does not match.")

    suite = env.get("suite")
    if suite != 1:
        raise CreditsError("Unsupported saved credential encryption suite.")
    expected_fields = {"authTag", "ciphertext", "keyId", "nonce", "suite"}
    if set(env.keys()) != expected_fields:
        raise CreditsError("Saved credential envelope has unexpected fields.")
    nonce = _decode_canonical_base64(env.get("nonce"), "nonce")
    tag = _decode_canonical_base64(env.get("authTag"), "authentication tag")
    ciphertext = (
        b"" if env.get("ciphertext") == ""
        else _decode_canonical_base64(env.get("ciphertext"), "ciphertext")
    )
    if len(nonce) != 12 or len(tag) != 16:
        raise CreditsError("Saved credential envelope has invalid lengths.")

    try:
        from Cryptodome.Cipher import AES
    except Exception:
        raise CreditsError(
            "AES-GCM support (pycryptodomex) is required to read saved credentials."
        ) from None

    try:
        cipher = AES.new(key, AES.MODE_GCM, nonce=nonce, mac_len=16)
        cipher.update(_field_aad(suite, key_id))
        plaintext = cipher.decrypt_and_verify(ciphertext, tag)
    except ValueError:
        raise CredentialKeyMismatch("Saved credential authentication failed.") from None
    try:
        return plaintext.decode("utf-8")
    except UnicodeDecodeError:
        raise CreditsError("Saved credential payload is not valid text.") from None


# ---------------------------------------------------------------------------
# Build-time at-rest key lookup (Windows client process, read-only)
# ---------------------------------------------------------------------------
def _find_client_main_pids() -> List[int]:
    try:
        import psutil
    except Exception:
        raise CreditsError("psutil is required to locate the WorkBuddy client.") from None
    from gui_app.utils.process_helper import is_client_process_name

    own_pid = os.getpid()
    pids: List[int] = []
    for proc in psutil.process_iter(["pid", "name", "cmdline"]):
        try:
            info = proc.info
            pid = int(info["pid"])
            name = info.get("name") or ""
            low = name.lower()
            if pid == own_pid or not is_client_process_name(name):
                continue
            if "workbuddy" not in low or not low.endswith(".exe"):
                continue
            cmdline = info.get("cmdline") or []
            joined = " ".join(cmdline).lower()
            if "--type=" in joined or "daemon-app-server-entry" in joined:
                continue
            pids.append(pid)
        except Exception:
            continue
    return pids


def _iter_at_rest_secrets(pid: int):
    """Yield candidate atRestSecretKey strings found in readable memory."""
    if sys.platform != "win32":
        raise CreditsError("Reading saved credentials is only supported on Windows.")
    import ctypes
    from ctypes import wintypes

    k32 = ctypes.WinDLL("kernel32", use_last_error=True)
    k32.OpenProcess.restype = wintypes.HANDLE
    k32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    k32.VirtualQueryEx.restype = ctypes.c_size_t
    k32.VirtualQueryEx.argtypes = [
        wintypes.HANDLE, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_size_t
    ]
    k32.ReadProcessMemory.restype = wintypes.BOOL
    k32.ReadProcessMemory.argtypes = [
        wintypes.HANDLE, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_size_t,
        ctypes.POINTER(ctypes.c_size_t),
    ]
    k32.CloseHandle.argtypes = [wintypes.HANDLE]

    class MEMORY_BASIC_INFORMATION(ctypes.Structure):
        _fields_ = [
            ("BaseAddress", ctypes.c_ulonglong),
            ("AllocationBase", ctypes.c_ulonglong),
            ("AllocationProtect", wintypes.DWORD),
            ("PartitionId", wintypes.WORD),
            ("RegionSize", ctypes.c_ulonglong),
            ("State", wintypes.DWORD),
            ("Protect", wintypes.DWORD),
            ("Type", wintypes.DWORD),
        ]

    readable = {0x02, 0x04, 0x08, 0x20, 0x40, 0x80}
    mem_commit = 0x1000
    process_vm_read = 0x0010
    process_query_info = 0x0400
    max_region = 64 * 1024 * 1024

    handle = k32.OpenProcess(process_vm_read | process_query_info, False, pid)
    if not handle:
        raise CreditsError("Could not read the running WorkBuddy process.")
    address = 0
    mbi = MEMORY_BASIC_INFORMATION()
    try:
        while address < 0x7FFFFFFFFFFF:
            if not k32.VirtualQueryEx(
                handle, ctypes.c_void_p(address), ctypes.byref(mbi), ctypes.sizeof(mbi)
            ):
                break
            base = mbi.BaseAddress
            size = mbi.RegionSize
            if (
                mbi.State == mem_commit
                and size > 0
                and size <= max_region
                and (mbi.Protect & 0xFF) in readable
            ):
                buffer = ctypes.create_string_buffer(size)
                got = ctypes.c_size_t(0)
                ok = k32.ReadProcessMemory(
                    handle, ctypes.c_void_p(base), buffer, size, ctypes.byref(got)
                )
                if ok and got.value:
                    data = buffer.raw[: got.value]
                    for match in _KEY_PAYLOAD_RE.finditer(data):
                        yield match.group(1).decode("ascii")
            if size == 0:
                break
            address = base + size
    finally:
        k32.CloseHandle(handle)


def clear_at_rest_key_cache() -> None:
    global _KEY_CACHE
    with _KEY_CACHE_LOCK:
        _KEY_CACHE = None


def get_at_rest_key_material(
    expected_key_id: Optional[str] = None,
    force_refresh: bool = False,
) -> Tuple[bytes, str]:
    """Return ``(key_bytes, key_id)`` from the running client, in memory only."""
    global _KEY_CACHE
    with _KEY_CACHE_LOCK:
        if (
            not force_refresh
            and _KEY_CACHE is not None
            and (expected_key_id is None or _KEY_CACHE[1] == expected_key_id)
        ):
            return _KEY_CACHE

        if force_refresh and _KEY_CACHE is not None and (
            expected_key_id is None or _KEY_CACHE[1] == expected_key_id
        ):
            # Same key id already available; no need to rescan.
            return _KEY_CACHE

        if expected_key_id and _KEY_CACHE is not None and _KEY_CACHE[1] != expected_key_id:
            _KEY_CACHE = None

        pids = _find_client_main_pids()
        if not pids:
            raise CreditsError(
                "WorkBuddy is not running. Start it, then refresh credit balances."
            )
        for pid in pids:
            try:
                for secret_b64 in _iter_at_rest_secrets(pid):
                    try:
                        key, key_id = derive_key_material(secret_b64)
                    except CreditsError:
                        continue
                    if expected_key_id and key_id != expected_key_id:
                        continue
                    _KEY_CACHE = (key, key_id)
                    return _KEY_CACHE
            except CreditsError:
                continue
            except Exception:
                continue
        raise CreditsError(
            "Could not read the WorkBuddy credential key. "
            "Make sure WorkBuddy is fully started, then try again."
        )


# ---------------------------------------------------------------------------
# API response parsers
# ---------------------------------------------------------------------------
def _require_success_body(body: Any) -> Dict[str, Any]:
    if not isinstance(body, dict):
        raise CreditsError("WorkBuddy returned an unexpected response.")
    code = body.get("code")
    if code != 0:
        msg = _safe_message(
            body.get("msg") or body.get("message"),
            "WorkBuddy rejected the request (code {}).".format(code),
        )
        raise CreditsError(msg)
    data = body.get("data")
    if not isinstance(data, dict):
        raise CreditsError("WorkBuddy returned no data.")
    return data


def _safe_int(value: Any) -> int:
    try:
        return int(value or 0)
    except (TypeError, ValueError):
        return 0


def parse_checkin_status(body: Any) -> Dict[str, Any]:
    data = _require_success_body(body)
    daily = data.get("daily_credit", 0)
    today = data.get("today_credit", 0)
    try:
        daily_num = format_credit_amount(daily)
    except CreditsError:
        daily_num = "0"
    try:
        today_num = format_credit_amount(today)
    except CreditsError:
        today_num = "0"
    return {
        "active": bool(data.get("active", False)),
        "today_checked_in": bool(data.get("today_checked_in", False)),
        "daily_credit": daily_num,
        "today_credit": today_num,
        "streak_days": _safe_int(data.get("streak_days")),
        "cumulative_days": _safe_int(data.get("cumulative_days")),
        "total_credits": data.get("total_credits", 0),
    }


def _sum_resource_balances(data: Dict[str, Any]) -> str:
    total = Decimal("0")
    for group_key in ("Packages", "CreditGroups"):
        items = data.get(group_key) or []
        if isinstance(items, list):
            for item in items:
                if not isinstance(item, dict):
                    continue
                value = item.get("CycleRemainCapacity")
                if value is None:
                    continue
                try:
                    total += Decimal(str(value))
                except InvalidOperation:
                    continue
    return format_credit_amount(total)


def parse_resource_summary(body: Any) -> Dict[str, Any]:
    data = _require_success_body(body)
    raw_total = data.get("TotalCredits")
    balance = ""
    if raw_total is not None:
        try:
            balance = format_credit_amount(raw_total)
        except CreditsError:
            balance = ""
    if not balance:
        balance = _sum_resource_balances(data)
    subscription = data.get("SubscriptionPackageName") or ""
    if not isinstance(subscription, str):
        subscription = ""
    return {
        "balance": balance,
        "is_paid": bool(data.get("IsPaidUser", False)),
        "subscription": subscription,
    }


def parse_claim_response(body: Any) -> Dict[str, Any]:
    if not isinstance(body, dict):
        raise CreditsError("WorkBuddy returned an unexpected response.")
    code = body.get("code")
    data = body.get("data")
    payload = data if isinstance(data, dict) else body
    raw_msg = (
        payload.get("message") or payload.get("msg")
        or body.get("message") or body.get("msg")
    )
    msg = _optional_safe_message(raw_msg)

    if code == 0:
        credit_raw = payload.get("credit")
        credit = ""
        if credit_raw is not None:
            try:
                formatted = format_credit_amount(credit_raw)
                if formatted != "0":
                    credit = formatted
            except CreditsError:
                credit = ""
        delayed = bool(payload.get("credit_delayed"))
        if delayed:
            state = "claimed_delayed"
            message = msg or "Check-in accepted; credit delivery is delayed."
        else:
            state = "claimed"
            if credit:
                message = "Checked in (+{} credits).".format(credit)
            else:
                message = "Checked in."
        streak = payload.get("streak_days")
        try:
            streak_days = int(streak) if streak is not None else None
        except (TypeError, ValueError):
            streak_days = None
        return {
            "state": state,
            "message": message,
            "credit": credit,
            "streak_days": streak_days,
            "checked_in_today": True if state == "claimed" or delayed else None,
        }

    if code in _CLAIM_STATE_BY_CODE:
        state = _CLAIM_STATE_BY_CODE[code]
        defaults = {
            "already_checked_in": "Already checked in today.",
            "not_eligible": "This account is not eligible for check-in.",
            "event_ended": "The check-in event has ended.",
        }
        return {
            "state": state,
            "message": msg or defaults[state],
            "credit": "",
            "streak_days": None,
            "checked_in_today": True if state == "already_checked_in" else None,
        }

    return {
        "state": "failed",
        "message": msg or "Check-in failed (code {}).".format(code),
        "credit": "",
        "streak_days": None,
        "checked_in_today": None,
    }


# ---------------------------------------------------------------------------
# Client
# ---------------------------------------------------------------------------
class CreditsClient:
    """Fetch balances and claim daily check-ins for saved accounts."""

    def __init__(
        self,
        edition: str = "intl",
        custom_dir: Optional[str] = None,
        base_url: Optional[str] = None,
        timeout: float = 20.0,
        max_workers: int = 6,
        key_provider: Optional[Callable[[Optional[str], bool], Tuple[bytes, str]]] = None,
        session_factory: Optional[Callable[[], Any]] = None,
    ) -> None:
        self.edition = edition
        self.custom_dir = custom_dir
        env_url = os.environ.get("WORKBUDDY_CREDITS_BASE_URL", "").strip()
        self.base_url = (
            base_url or env_url
            or DEFAULT_BASE_URLS.get(edition, INTL_BASE_URL)
        ).rstrip("/")
        self.timeout = timeout
        self.max_workers = max(1, int(max_workers))
        self._key_provider = key_provider
        self._session_factory = session_factory
        self._preflight_failure = ""

    # ------------------------------------------------------------- credentials
    def _read_info(self, account: Dict[str, Any]) -> Dict[str, Any]:
        file_path = account.get("file")
        if not file_path:
            raise CreditsError("Saved credentials file is missing.")
        try:
            return json.loads(Path(file_path).read_text(encoding="utf-8"))
        except Exception:
            raise CreditsError("Saved credentials file could not be read.") from None

    def _resolve_key(self, expected_key_id: Optional[str], force: bool = False) -> Tuple[bytes, str]:
        if self._key_provider is not None:
            return self._key_provider(expected_key_id, force)
        return get_at_rest_key_material(expected_key_id, force_refresh=force)

    def _build_headers(self, account: Dict[str, Any]) -> Tuple[Dict[str, str], Dict[str, Any]]:
        data = self._read_info(account)
        auth = data.get("auth") or {}
        acc = data.get("account") or {}
        token_field = auth.get("accessToken")
        if isinstance(token_field, str) and token_field:
            token = token_field
        elif isinstance(token_field, dict):
            if self._preflight_failure:
                raise CredentialsUnavailableError(self._preflight_failure)
            expected_key_id = envelope_key_id(token_field)
            token = None
            last_exc: Optional[BaseException] = None
            for attempt in (0, 1):
                try:
                    key, key_id = self._resolve_key(expected_key_id, attempt == 1)
                    token = decode_encrypted_field(token_field, key, key_id)
                    break
                except CredentialKeyMismatch as exc:
                    last_exc = exc
                    if self._key_provider is None:
                        clear_at_rest_key_cache()
                    continue
            if token is None:
                raise CredentialsUnavailableError(
                    "Could not decrypt saved credentials for this account."
                ) from last_exc
        else:
            raise CredentialsUnavailableError(
                "Saved credentials do not contain an access token."
            )

        uid = acc.get("uid") or account.get("uid") or ""
        headers = {
            "Accept": "application/json",
            "Authorization": "Bearer " + token,
            "Content-Type": "application/json",
            "X-User-Id": uid,
            "User-Agent": CLIENT_USER_AGENT,
        }
        domain = auth.get("domain")
        if isinstance(domain, str) and domain:
            headers["X-Domain"] = domain
        enterprise = acc.get("enterpriseId") or acc.get("enterprise_id")
        if isinstance(enterprise, str) and enterprise:
            headers["X-Enterprise-Id"] = enterprise
            headers["X-Tenant-Id"] = enterprise
        return headers, data

    def _preflight_key(self, accounts: List[Dict[str, Any]]) -> None:
        """Resolve the build key once up front so key errors are not repeated."""
        first_error: Optional[str] = None
        saw_encrypted = False
        attempted: set = set()
        for account in accounts:
            try:
                data = self._read_info(account)
            except CreditsError:
                continue
            token_field = (data.get("auth") or {}).get("accessToken")
            if not isinstance(token_field, dict):
                continue
            saw_encrypted = True
            expected = envelope_key_id(token_field)
            if expected in attempted:
                continue
            attempted.add(expected)
            try:
                self._resolve_key(expected, False)
                return
            except Exception as exc:
                if first_error is None:
                    first_error = _safe_error(exc)
        if saw_encrypted:
            raise CreditsError(first_error or "Could not read saved credentials.")

    # ----------------------------------------------------------------- requests
    def _new_session(self):
        if self._session_factory is not None:
            return self._session_factory()
        try:
            import requests
        except Exception:
            raise CreditsError("The requests package is required for credit lookup.") from None
        session = requests.Session()
        # Match the client's direct connection; environment proxy variables are
        # common on developer machines and are not how WorkBuddy reaches billing.
        session.trust_env = False
        return session

    def _post_json(
        self,
        session: Any,
        headers: Dict[str, str],
        path: str,
        payload: Optional[Dict[str, Any]] = None,
    ) -> Dict[str, Any]:
        url = self.base_url + path
        try:
            response = session.post(
                url, json=payload or {}, headers=headers, timeout=self.timeout
            )
        except Exception as exc:
            raise CreditsError(
                "Network error contacting WorkBuddy ({}).".format(type(exc).__name__)
            ) from None
        try:
            body = response.json()
        except Exception:
            body = None
        status = getattr(response, "status_code", 0)
        if status != 200:
            msg = ""
            if isinstance(body, dict):
                msg = _safe_message(body.get("msg") or body.get("message"), "")
            if not msg:
                msg = "HTTP {}".format(status)
            raise CreditsError("WorkBuddy API request failed: {}".format(msg))
        if not isinstance(body, dict):
            raise CreditsError("WorkBuddy returned an unreadable response.")
        return body

    def _fetch_status(self, session: Any, headers: Dict[str, str]) -> Dict[str, Any]:
        body = self._post_json(session, headers, CHECKIN_STATUS_PATH)
        return parse_checkin_status(body)

    def _claim(self, session: Any, headers: Dict[str, str]) -> Dict[str, Any]:
        body = self._post_json(session, headers, CHECKIN_CLAIM_PATH)
        return parse_claim_response(body)

    def _fetch_balance(self, session: Any, headers: Dict[str, str]) -> Dict[str, Any]:
        body = self._post_json(session, headers, RESOURCE_SUMMARY_PATH)
        return parse_resource_summary(body)

    # ----------------------------------------------------------- account flow
    @staticmethod
    def _base_result(account: Dict[str, Any]) -> Dict[str, Any]:
        uid = account.get("uid", "")
        email = account.get("email") or uid
        return {
            "uid": uid,
            "email": email,
            "balance": "",
            "balance_ok": False,
            "balance_error": "",
            "is_paid": None,
            "subscription": "",
            "checked_in_today": None,
            "checkin_active": None,
            "checkin_state": "not_run",
            "checkin_message": "",
            "checkin_credit": "",
            "streak_days": None,
            "daily_credit": None,
        }

    def _process_account(
        self,
        account: Dict[str, Any],
        session: Any,
        do_checkin: bool,
    ) -> Dict[str, Any]:
        result = self._base_result(account)
        try:
            headers, _data = self._build_headers(account)
        except Exception as exc:
            err = _safe_error(exc)
            result["balance_error"] = err
            if do_checkin:
                result["checkin_state"] = "failed"
                result["checkin_message"] = err
            return result

        if do_checkin:
            try:
                status = self._fetch_status(session, headers)
                result["checked_in_today"] = status["today_checked_in"]
                result["checkin_active"] = status["active"]
                result["streak_days"] = status["streak_days"]
                result["daily_credit"] = status["daily_credit"]
                if not status["active"]:
                    result["checkin_state"] = "inactive"
                    result["checkin_message"] = "Check-in is not active for this account."
                elif status["today_checked_in"]:
                    result["checkin_state"] = "already_checked_in"
                    result["checkin_message"] = "Already checked in today."
                else:
                    claim = self._claim(session, headers)
                    result["checkin_state"] = claim["state"]
                    result["checkin_message"] = claim["message"]
                    result["checkin_credit"] = claim.get("credit") or ""
                    if claim.get("checked_in_today") is not None:
                        result["checked_in_today"] = claim["checked_in_today"]
                    if claim.get("streak_days") is not None:
                        result["streak_days"] = claim["streak_days"]
            except Exception as exc:
                result["checkin_state"] = "failed"
                result["checkin_message"] = _safe_error(exc)

        try:
            summary = self._fetch_balance(session, headers)
            result["balance"] = summary["balance"]
            result["balance_ok"] = True
            result["is_paid"] = summary["is_paid"]
            result["subscription"] = summary["subscription"]
        except Exception as exc:
            result["balance_ok"] = False
            result["balance_error"] = _safe_error(exc)
        return result

    def _prepare_accounts(self, saved_accounts: Dict[str, Dict[str, Any]]) -> List[Dict[str, Any]]:
        accounts: List[Dict[str, Any]] = []
        for uid, info in (saved_accounts or {}).items():
            info = info or {}
            accounts.append({
                "uid": uid,
                "email": info.get("email") or uid,
                "file": info.get("file") or "",
            })
        return accounts

    def _run(self, accounts: List[Dict[str, Any]], do_checkin: bool) -> List[Dict[str, Any]]:
        if not accounts:
            return []
        self._preflight_failure = ""
        try:
            self._preflight_key(accounts)
        except Exception as exc:
            # Isolate key problems to encrypted accounts; plaintext credentials
            # (if any) and per-account error reporting still work.
            self._preflight_failure = _safe_error(exc)

        def worker(account: Dict[str, Any]) -> Dict[str, Any]:
            session = None
            try:
                session = self._new_session()
                return self._process_account(account, session, do_checkin)
            except Exception as exc:
                result = self._base_result(account)
                err = _safe_error(exc)
                result["balance_error"] = err
                if do_checkin:
                    result["checkin_state"] = "failed"
                    result["checkin_message"] = err
                return result
            finally:
                if session is not None:
                    try:
                        close = getattr(session, "close", None)
                        if callable(close):
                            close()
                    except Exception:
                        pass

        workers = min(self.max_workers, len(accounts))
        if workers <= 1:
            return [worker(account) for account in accounts]
        with ThreadPoolExecutor(max_workers=workers) as pool:
            futures = [pool.submit(worker, account) for account in accounts]
            return [future.result() for future in futures]

    def fetch_balances(self, saved_accounts: Dict[str, Dict[str, Any]]) -> List[Dict[str, Any]]:
        """Fetch the current credit balance for every saved account."""
        return self._run(self._prepare_accounts(saved_accounts), do_checkin=False)

    def checkin_all(self, saved_accounts: Dict[str, Dict[str, Any]]) -> List[Dict[str, Any]]:
        """Claim today's check-in where needed, then refresh every balance."""
        return self._run(self._prepare_accounts(saved_accounts), do_checkin=True)
