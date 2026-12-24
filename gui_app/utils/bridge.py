"""Data bridge between the WorkBuddy migration scripts and the GUI.
Provides thread-safe queries, data extraction, and runner methods.
"""

import os
import sys
import json
import sqlite3
import shutil
import re
import io
import time
import threading
from pathlib import Path
from datetime import datetime, timedelta, timezone
from typing import Dict, List, Optional, Any, Callable, Tuple

# ---------------------------------------------------------------------------
# Quota evidence
#
# ``storage/.../model-rate-limit-cap`` alone is NOT proof that an account is
# out of quota.  The client also rewrites that file from the conversation state
# when a conversation is opened, so an account that just received a handed-off
# conversation inherits the *previous* account's "used up" timestamp.  Only a
# real 429 quota response from the model endpoint is trusted, and it is matched
# against the cap file by both time and reset instant.
# ---------------------------------------------------------------------------
_QUOTA_LOG_TS_RE = re.compile(
    r"^\[(\d{1,2}/\d{1,2}/\d{4}, \d{1,2}:\d{2}:\d{2}) ([AP]M)(?:\.(\d{1,3}))?"
)
_QUOTA_ISO_TS_RE = re.compile(r"^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2})(?:\.\d+)?Z?")
_QUOTA_429_RE = re.compile(r'"error_category"\s*:\s*"quota"')
_QUOTA_MODEL_RE = re.compile(r'"model"\s*:\s*"([^"]+)"')
_QUOTA_SUBCATEGORY_RE = re.compile(r'"error_subcategory"\s*:\s*"([^"]*)"')
_QUOTA_CONVERSATION_RE = re.compile(r'"conversation_id"\s*:\s*"([^"]+)"')
_QUOTA_RESET_RE = re.compile(
    r"usage will reset at (\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}) UTC([+-]\d{1,2})"
)
# A genuine cap file is written by the client immediately (about one second)
# after the 429 is logged.  The 45 s allowance used to let a cap rewritten
# when the next account opened a handed-off conversation match the previous
# account's 429, so keep the window tight; activation-time attribution in the
# router guards the remaining case.
CAP_EVENT_WINDOW_MS = 10_000
RESET_MATCH_WINDOW_MS = 60_000
# path -> parsed state; see Bridge._scan_log_file
_QUOTA_FILE_CACHE: Dict[str, Dict[str, Any]] = {}
# The GUI thread and the router monitor both read the cache.
_QUOTA_CACHE_LOCK = threading.Lock()

# Account labels are rediscovered from recent client logs; the monitor and the
# GUI refresh timer call this often, so keep a short-lived per-profile cache.
_LABELS_CACHE: Dict[str, Tuple[float, int, Dict[str, str]]] = {}
_LABELS_CACHE_LOCK = threading.Lock()
_LABELS_CACHE_TTL = 15.0
_LABELS_TAIL_BYTES = 256 * 1024
# Bytes of a log file's head/tail fingerprinted to tell an in-place rewrite
# from a busy file that merely grew while it was being read.
_LOG_FINGERPRINT_BYTES = 2048

# Ensure scripts directory is in sys.path
PROJECT_ROOT = Path(__file__).resolve().parent.parent.parent
SCRIPTS_DIR = PROJECT_ROOT / "scripts"
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

try:
    import migrate as legacy_migrate
except ImportError:
    legacy_migrate = None

try:
    import migrate_session as legacy_session
except ImportError:
    legacy_session = None


class OutputInterceptor(io.TextIOBase):
    """Intercepts stream writes and dispatches to a log callback."""

    def __init__(self, original_stream, log_cb: Optional[Callable[[str], None]] = None):
        super().__init__()
        self.original_stream = original_stream
        self.log_cb = log_cb
        self._buffer = ""

    def write(self, s: str):
        if self.original_stream:
            try:
                self.original_stream.write(s)
                self.original_stream.flush()
            except Exception:
                pass

        if self.log_cb:
            self._buffer += s
            if "\n" in self._buffer:
                lines = self._buffer.split("\n")
                for line in lines[:-1]:
                    self.log_cb(line)
                self._buffer = lines[-1]
        return len(s)

    def flush(self):
        if self.original_stream:
            try:
                self.original_stream.flush()
            except Exception:
                pass
        if self._buffer and self.log_cb:
            self.log_cb(self._buffer)
            self._buffer = ""


class Bridge:
    """Core interface for accessing WorkBuddy data and executing operations."""

    LABELS_FILE = PROJECT_ROOT / "account_labels.json"
    SAVED_ACCOUNTS_DIR = PROJECT_ROOT / "saved_accounts"

    @classmethod
    def get_auth_dir(cls) -> Path:
        """Legacy platform directory where WorkBuddy <= 5.12 stores credentials."""
        if sys.platform == "darwin":
            return Path.home() / "Library" / "Application Support" / "CodeBuddyExtension" / "Data" / "Public" / "auth"
        elif sys.platform == "win32":
            local = os.environ.get("LOCALAPPDATA", "")
            base = Path(local) if local else Path.home() / "AppData" / "Local"
            return base / "CodeBuddyExtension" / "Data" / "Public" / "auth"
        else:
            return Path.home() / ".local" / "share" / "CodeBuddyExtension" / "Data" / "Public" / "auth"

    @classmethod
    def _auth_dir_override(cls) -> Optional[Path]:
        override = (os.environ.get("WORKBUDDY_AUTH_DIR") or "").strip()
        return Path(override) if override else None

    @classmethod
    def get_relocated_auth_dirs(cls, edition: str = "intl", custom_dir: Optional[str] = None) -> List[Path]:
        """WorkBuddy 5.13+ credential directories (data dir's auth/ folder)."""
        override = cls._auth_dir_override()
        if override is not None:
            return [override]
        dirs: List[Path] = []

        def add(path: Path) -> None:
            if path not in dirs:
                dirs.append(path)

        if custom_dir and Path(custom_dir).exists():
            add(Path(custom_dir).resolve() / "auth")
        home = cls.get_home()
        if edition == "domestic":
            add(home / ".workbuddy" / "auth")
            add(home / ".workbuddy-ai" / "auth")
        else:
            add(home / ".workbuddy-ai" / "auth")
            add(home / ".workbuddy" / "auth")
        return dirs

    @classmethod
    def get_auth_dirs(cls, edition: str = "intl", custom_dir: Optional[str] = None) -> List[Path]:
        """All directories that may hold saved login files, newest layout first."""
        override = cls._auth_dir_override()
        if override is not None:
            return [override]
        dirs = cls.get_relocated_auth_dirs(edition, custom_dir)
        legacy = cls.get_auth_dir()
        if legacy not in dirs:
            dirs.append(legacy)
        return dirs

    @classmethod
    def get_active_auth_dir(cls, edition: str = "intl", custom_dir: Optional[str] = None) -> Path:
        """Directory WorkBuddy currently reads/writes credentials from for an edition."""
        override = cls._auth_dir_override()
        if override is not None:
            return override
        auth_filename = "workbuddy-desktop-ai.info" if edition == "intl" else "workbuddy-desktop.info"
        for directory in cls.get_relocated_auth_dirs(edition, custom_dir):
            if (
                (directory / auth_filename).exists()
                or (directory / f"{auth_filename}.logged-out").exists()
                or (directory / f"{auth_filename}.migrated").exists()
            ):
                return directory
        return cls.get_auth_dir()

    @classmethod
    def get_saved_accounts(cls, edition: str = "intl", custom_dir: Optional[str] = None) -> Dict[str, Dict[str, Any]]:
        """Discover, archive, and sync all saved account credentials."""
        cls.SAVED_ACCOUNTS_DIR.mkdir(parents=True, exist_ok=True)
        labels = cls.get_account_labels(edition, custom_dir)
        auth_dirs = cls.get_auth_dirs(edition, custom_dir)

        saved: Dict[str, Dict[str, Any]] = {}

        # 1. Read existing from SAVED_ACCOUNTS_DIR
        for f in cls.SAVED_ACCOUNTS_DIR.glob("*.info"):
            try:
                data = json.loads(f.read_text(encoding="utf-8"))
                acc = data.get("account", {})
                uid = acc.get("uid")
                if uid:
                    saved[uid] = {
                        "uid": uid,
                        "email": labels.get(uid, acc.get("nickname", "")),
                        "uin": acc.get("uin", ""),
                        "mtime": f.stat().st_mtime,
                        "file": str(f),
                    }
            except Exception:
                pass

        # 2. Sync from every auth directory (WorkBuddy 5.13+ relocated dirs and
        # the legacy CodeBuddyExtension directory).
        for auth_dir in auth_dirs:
            if not auth_dir.exists():
                continue
            for f in auth_dir.glob("*.info"):
                try:
                    data = json.loads(f.read_text(encoding="utf-8"))
                    acc = data.get("account", {})
                    uid = acc.get("uid")
                    if uid:
                        mtime = f.stat().st_mtime
                        if uid not in saved or mtime >= saved[uid]["mtime"]:
                            target_f = cls.SAVED_ACCOUNTS_DIR / f"{uid}.info"
                            shutil.copy2(f, target_f)
                            saved[uid] = {
                                "uid": uid,
                                "email": labels.get(uid, acc.get("nickname", "")),
                                "uin": acc.get("uin", ""),
                                "mtime": mtime,
                                "file": str(target_f),
                            }
                except Exception:
                    pass

        # Sort by most recently used first
        sorted_saved = dict(sorted(saved.items(), key=lambda item: item[1].get("mtime", 0), reverse=True))

        # Save index.json
        try:
            (cls.SAVED_ACCOUNTS_DIR / "index.json").write_text(
                json.dumps(sorted_saved, indent=2, ensure_ascii=False), encoding="utf-8"
            )
        except Exception:
            pass

        return sorted_saved

    @staticmethod
    def format_last_used(ts: float, is_current: bool = False) -> str:
        """Format timestamp into a user-friendly 'Last Used' string."""
        if not ts or ts <= 0:
            return "Never"
        try:
            dt = datetime.fromtimestamp(ts)
            if is_current:
                return f"Active Now ({dt.strftime('%H:%M')})"
            now = datetime.now()
            diff = now - dt
            if dt.date() == now.date():
                return f"Today, {dt.strftime('%H:%M')}"
            elif dt.date() == (now.date() - timedelta(days=1)):
                return f"Yesterday, {dt.strftime('%H:%M')}"
            elif diff.days < 7:
                return f"{dt.strftime('%a, %b %d')} ({dt.strftime('%H:%M')})"
            else:
                return dt.strftime("%Y-%m-%d %H:%M")
        except Exception:
            return "Never"

    # Fallback only.  The live list of free models and their paid-credit
    # mappings is discovered from the WorkBuddy app's own product config
    # (``ModelRateLimitCap.lines``).  These entries keep the router usable
    # when no product config has been written yet (fresh install / CLI only).
    TRACKED_FREE_MODELS = {
        "deepseek-v4.1-flash": "DeepSeek-V4.1-Flash",
        "hy4-flash-free": "HY4-Flash (Free)",
        "hy4-flash": "HY4-Flash",
        "glm-5.3-flash": "GLM-5.3-Flash",
        "gemini-3.5-flash": "Gemini-3.5-Flash",
    }
    PAID_MODEL_FALLBACKS = {
        "deepseek-v4.1-flash": "deepseek-v4.1-flash-sg",
        "hy4-flash-free": "hy4flash",
        "hy4-flash": "hy4flash",
    }
    PAID_MODEL_NAMES = {
        "deepseek-v4.1-flash-sg": "DeepSeek-V4.1-Flash (Credits)",
        "hy4flash": "Hy4 flash (Credits)",
    }
    QUOTA_KIND_FREE = "free_quota"
    QUOTA_KIND_CREDIT = "credit"
    _MODEL_REGISTRY_CACHE: Dict[str, Tuple[Any, List[Dict[str, Any]]]] = {}

    @staticmethod
    def _normalize_free_key(free_id: str) -> str:
        """Canonical key for a WorkBuddy free-model id.

        Preserves the historical HY4 / GLM / Gemini keys so saved router
        configs keep working, while new models (Kimi, future releases) use the
        exact ``freeId`` from the client product config.
        """
        low = (free_id or "").strip().lower()
        if low in ("hy4flash-free", "hy4-flash-free", "hunyuan-flash-free"):
            return "hy4-flash-free"
        if low in ("hy4flash", "hy4-flash", "hunyuan-flash"):
            return "hy4-flash"
        if (low.startswith("glm-") or low.startswith("gemini-")) and low.endswith("-free"):
            return low[:-5]
        return low

    @staticmethod
    def _unwrap_product_config(data: Any) -> Tuple[Optional[Dict[str, Any]], Any]:
        if not isinstance(data, dict):
            return None, None
        snapshot = data.get("product-config-snapshot")
        if isinstance(snapshot, dict) and isinstance(snapshot.get("data"), dict):
            return snapshot["data"], snapshot.get("savedAt")
        return data, None

    @staticmethod
    def _config_timestamp(root: Dict[str, Any], saved_at: Any, path: Path) -> float:
        candidates: List[float] = []
        for raw in (saved_at, root.get("date")):
            if isinstance(raw, (int, float)) and not isinstance(raw, bool) and raw > 0:
                candidates.append(float(raw) / 1000.0 if raw > 1e11 else float(raw))
            elif isinstance(raw, str) and raw.strip():
                try:
                    text = raw.strip().replace("Z", "+00:00")
                    dt = datetime.fromisoformat(text)
                    if dt.tzinfo is None:
                        dt = dt.replace(tzinfo=timezone.utc)
                    candidates.append(dt.timestamp())
                except ValueError:
                    pass
        if candidates:
            return max(candidates)
        try:
            return path.stat().st_mtime
        except OSError:
            return 0.0

    @classmethod
    def _product_config_paths(cls, workbuddy_dir: Path) -> List[Path]:
        paths: List[Path] = []
        storage_dir = workbuddy_dir / "storage"
        if storage_dir.is_dir():
            try:
                users = [
                    d for d in os.scandir(storage_dir)
                    if d.is_dir() and d.name.startswith("user-")
                ]
            except OSError:
                users = []
            for user in users:
                user_path = Path(user.path)
                direct = user_path / "wb-product-config.json"
                if direct.is_file():
                    paths.append(direct)
                scoped_dir = user_path / "scoped"
                if scoped_dir.is_dir():
                    try:
                        scopes = [s for s in os.scandir(scoped_dir) if s.is_dir()]
                    except OSError:
                        scopes = []
                    for scope in scopes:
                        candidate = Path(scope.path) / "wb-product-config.json"
                        if candidate.is_file():
                            paths.append(candidate)
        snap_dir = workbuddy_dir / "product-snapshots"
        if snap_dir.is_dir():
            try:
                paths.extend(
                    p for p in snap_dir.glob("acc-product-config-v3-*.json") if p.is_file()
                )
            except OSError:
                pass
        if not paths:
            cache_dir = workbuddy_dir / "cache"
            if cache_dir.is_dir():
                try:
                    paths.extend(
                        p for p in cache_dir.glob("acc-product-config-v3-*.json") if p.is_file()
                    )
                except OSError:
                    pass
        return list(dict.fromkeys(paths))

    @classmethod
    def model_registry(
        cls,
        edition: str = "intl",
        custom_dir: Optional[str] = None,
    ) -> List[Dict[str, Any]]:
        """Return the free-model registry discovered from WorkBuddy config.

        Each entry is ``{"key", "name", "paid_id", "paid_name", "free_id"}``.
        WorkBuddy writes the current mapping to
        ``storage/user-*/scoped/*/wb-product-config.json`` and full snapshots
        to ``product-snapshots/acc-product-config-v3-*.json``.  Newer configs
        win when the same model is listed more than once; entries only present
        in older configs (e.g. another signed-in account's snapshot) are kept.
        """
        workbuddy_dir = cls.resolve_workbuddy_dir(edition, custom_dir)
        paths = cls._product_config_paths(workbuddy_dir)
        signature: List[Tuple[str, int, int]] = []
        for path in paths:
            try:
                st = path.stat()
                signature.append((str(path), int(st.st_mtime_ns), int(st.st_size)))
            except OSError:
                continue
        cache_key = str(workbuddy_dir)
        cached = cls._MODEL_REGISTRY_CACHE.get(cache_key)
        if cached is not None and cached[0] == signature:
            return [dict(item) for item in cached[1]]

        configs: List[Tuple[float, Dict[str, Any]]] = []
        for path in paths:
            try:
                data = json.loads(path.read_text(encoding="utf-8"))
            except Exception:
                continue
            root, saved_at = cls._unwrap_product_config(data)
            if root is None:
                continue
            features = root.get("productFeaturesConfig") or {}
            cap = features.get("ModelRateLimitCap") if isinstance(features, dict) else None
            lines = cap.get("lines") if isinstance(cap, dict) else None
            if not isinstance(lines, list) or not lines:
                continue
            configs.append((cls._config_timestamp(root, saved_at, path), root))
        configs.sort(key=lambda item: item[0], reverse=True)
        if configs:
            # Only the newest product config defines the live free-model list;
            # older per-account copies and cache files are stale.
            newest_ts = configs[0][0]
            configs = [item for item in configs if abs(item[0] - newest_ts) < 0.001]

        entries: List[Dict[str, Any]] = []
        seen: set = set()
        for _ts, root in configs:
            model_names: Dict[str, str] = {}
            models = root.get("models")
            if isinstance(models, list):
                for item in models:
                    if not isinstance(item, dict):
                        continue
                    mid = str(item.get("id") or "").strip()
                    mname = str(item.get("name") or "").strip()
                    if mid and mname:
                        model_names[mid.lower()] = mname
            features = root.get("productFeaturesConfig") or {}
            cap = features.get("ModelRateLimitCap") if isinstance(features, dict) else None
            lines = cap.get("lines") if isinstance(cap, dict) else []
            if not isinstance(lines, list):
                continue
            for line in lines:
                if not isinstance(line, dict):
                    continue
                free_id_raw = str(line.get("freeId") or "").strip()
                if not free_id_raw:
                    continue
                key = cls._normalize_free_key(free_id_raw)
                if not key or key in seen:
                    continue
                name = str(line.get("displayName") or "").strip()
                if not name:
                    name = (
                        model_names.get(free_id_raw.lower())
                        or model_names.get(key)
                        or cls.TRACKED_FREE_MODELS.get(key)
                        or key
                    )
                paid_id = ""
                allow = line.get("allowPaidSwitch")
                if allow is not False:
                    paid_id = str(line.get("paidId") or "").strip()
                paid_name = f"{name} (Credits)" if paid_id else ""
                seen.add(key)
                entries.append({
                    "key": key,
                    "free_id": free_id_raw,
                    "name": name,
                    "paid_id": paid_id or None,
                    "paid_name": paid_name or None,
                })

        if not entries:
            for key, name in cls.TRACKED_FREE_MODELS.items():
                paid_id = cls.PAID_MODEL_FALLBACKS.get(key)
                entries.append({
                    "key": key,
                    "free_id": key,
                    "name": name,
                    "paid_id": paid_id,
                    "paid_name": (
                        cls.PAID_MODEL_NAMES.get(paid_id, f"{name} (Credits)")
                        if paid_id else None
                    ),
                })

        cls._MODEL_REGISTRY_CACHE[cache_key] = (signature, entries)
        return [dict(item) for item in entries]

    @classmethod
    def free_model_choices(
        cls,
        edition: str = "intl",
        custom_dir: Optional[str] = None,
    ) -> Dict[str, str]:
        """Mapping of available free-model ids to display names."""
        return {
            entry["key"]: entry["name"]
            for entry in cls.model_registry(edition, custom_dir)
        }

    @classmethod
    def model_entry(
        cls,
        free_key: str,
        edition: str = "intl",
        custom_dir: Optional[str] = None,
    ) -> Optional[Dict[str, Any]]:
        key = cls._normalize_free_key(free_key)
        for entry in cls.model_registry(edition, custom_dir):
            if entry["key"] == key:
                return entry
        return None

    @classmethod
    def model_display_name(
        cls,
        model_id: str,
        edition: str = "intl",
        custom_dir: Optional[str] = None,
    ) -> str:
        raw = (model_id or "").strip()
        low = raw.lower()
        for entry in cls.model_registry(edition, custom_dir):
            if low in (entry["key"].lower(), (entry.get("free_id") or "").lower()):
                return entry["name"]
            if entry.get("paid_id") and low == entry["paid_id"].lower():
                return entry.get("paid_name") or f"{entry['name']} (Credits)"
        if raw in cls.PAID_MODEL_NAMES:
            return cls.PAID_MODEL_NAMES[raw]
        if raw in cls.TRACKED_FREE_MODELS:
            return cls.TRACKED_FREE_MODELS[raw]
        return raw or model_id

    @classmethod
    def paid_model_id(
        cls,
        free_key: str,
        edition: str = "intl",
        custom_dir: Optional[str] = None,
    ) -> Optional[str]:
        """Resolve the paid-credit model mapped from a free model."""
        key = cls._normalize_free_key(free_key)
        for entry in cls.model_registry(edition, custom_dir):
            if entry["key"] == key:
                return entry.get("paid_id") or None
        return cls.PAID_MODEL_FALLBACKS.get(key)

    @classmethod
    def classify_quota_kind(cls, line: str, subcategory: str = "") -> str:
        """Classify a real HTTP 429 quota record as free-quota or credit."""
        sub = (subcategory or "").lower()
        if "balance" in sub or "credit" in sub:
            return cls.QUOTA_KIND_CREDIT
        low = (line or "").lower()
        if "credits exhausted" in low or "credit balance exhausted" in low:
            return cls.QUOTA_KIND_CREDIT
        return cls.QUOTA_KIND_FREE

    @classmethod
    def _free_model_key(
        cls,
        model_id: str,
        edition: str = "intl",
        custom_dir: Optional[str] = None,
    ) -> Optional[str]:
        """Map a WorkBuddy rate-limit model id onto a discovered free model.

        Handles both the current product-config ids and the older aliases the
        client has written to ``model-rate-limit-cap.json`` (e.g. hy4-flash /
        hy-4-flash / hunyuan-flash).  Paid ids and their ``-sg`` / ``-paid``
        variants never collapse into a free bucket.
        """
        raw = (model_id or "").strip().lower()
        if not raw:
            return None
        registry = cls.model_registry(edition, custom_dir)
        norm = cls._normalize_free_key(raw)
        for entry in registry:
            key = entry["key"]
            free_id = (entry.get("free_id") or "").lower()
            if raw in (key, free_id) or norm == key:
                return key
            compact = re.sub(r"[^a-z0-9]", "", raw)
            if compact and compact == re.sub(r"[^a-z0-9]", "", key):
                return key
        paid_ids = {str(e.get("paid_id") or "").lower() for e in registry if e.get("paid_id")}
        if raw in paid_ids or raw.endswith("-paid") or "-sg" in raw or raw.endswith("-credits"):
            return None

        keys = [entry["key"] for entry in registry]
        keys_set = set(keys)
        norm_no_free = re.sub(r"[-_]?free$", "", norm)
        for key in keys:
            if norm_no_free == key:
                return key

        if "deepseek" in raw and "flash" in raw:
            for key in keys:
                if "deepseek" in key and "flash" in key:
                    return key
            return "deepseek-v4.1-flash" if "deepseek-v4.1-flash" in keys_set else None
        if "kimi" in raw and "flash" in raw:
            for key in keys:
                if "kimi" in key and "flash" in key:
                    return key
            return "kimi-k3.2-flash" if "kimi-k3.2-flash" in keys_set else None
        if "hy4" in raw or "hunyuan" in raw or (raw.startswith("hy") and "flash" in raw):
            candidates = [
                key for key in keys
                if "hy4" in key or "hunyuan" in key or key.startswith("hy")
            ]
            if "free" in raw:
                for key in candidates:
                    if "free" in key:
                        return key
            if "hy4-flash" in keys_set:
                return "hy4-flash"
            for key in candidates:
                if "free" in key:
                    return key
            return None
        if "glm" in raw:
            for key in keys:
                if "glm" in key and ("flash" in key) == ("flash" in raw):
                    return key
            return "glm-5.3-flash" if "glm-5.3-flash" in keys_set else None
        if "gemini" in raw:
            for key in keys:
                if "gemini" in key and ("flash" in key) == ("flash" in raw):
                    return key
            return "gemini-3.5-flash" if "gemini-3.5-flash" in keys_set else None
        return None

    @staticmethod
    def _iter_cap_entries(data: Any):
        """Yield ``(model_id, bucket)`` from a ``model-rate-limit-cap`` payload.

        Two layouts exist in the wild:

        * legacy localStorage: ``{accountKey: {modelId: {resetAt, optedIn}}}``
        * current per-user storage: ``{modelId: {resetAt, optedIn}}``

        A bucket itself is a dict containing ``resetAt`` / ``optedIn`` /
        ``remaining``; anything else is treated as another nesting level.
        """
        if not isinstance(data, dict):
            return

        def is_bucket(value: Any) -> bool:
            return isinstance(value, dict) and any(
                k in value for k in ("resetAt", "optedIn", "remaining", "remain")
            )

        for key, value in data.items():
            if is_bucket(value):
                yield str(key), value
            elif isinstance(value, dict):
                for m_id, m_data in value.items():
                    if is_bucket(m_data):
                        yield str(m_id), m_data

    # ------------------------------------------------------------ quota logs
    @staticmethod
    def friendly_reset(reset_ms: Optional[float]) -> Optional[str]:
        """Format an epoch-millisecond reset time in the local timezone."""
        if not reset_ms:
            return None
        try:
            reset_dt = datetime.fromtimestamp(reset_ms / 1000)
        except (TypeError, ValueError, OSError):
            return None
        today = datetime.now().date()
        if reset_dt.date() == today:
            return f"Today, {reset_dt.strftime('%H:%M')}"
        if reset_dt.date() == today + timedelta(days=1):
            return f"Tomorrow, {reset_dt.strftime('%H:%M')}"
        if reset_dt.date() == today - timedelta(days=1):
            return f"Yesterday, {reset_dt.strftime('%H:%M')}"
        return reset_dt.strftime("%Y-%m-%d %H:%M")

    @staticmethod
    def _quota_log_ts_ms(line: str) -> Optional[float]:
        """Parse the timestamp prefix of a client log line.

        The app logs use ``[MM/DD/YYYY, H:MM:SS AM]``; the ``sdk`` logs use an
        ISO-8601 ``YYYY-MM-DDTHH:MM:SS.sssZ`` prefix.
        """
        match = _QUOTA_LOG_TS_RE.match(line)
        if match:
            try:
                base = datetime.strptime(
                    f"{match.group(1)} {match.group(2)}", "%m/%d/%Y, %I:%M:%S %p"
                ).timestamp()
            except ValueError:
                return None
            # Client log lines carry milliseconds *after* the AM/PM marker:
            # ``[12/19/2026, 10:17:14 PM.019]``.
            ms = 0
            if match.group(3):
                try:
                    ms = int(match.group(3).ljust(3, "0")[:3])
                except ValueError:
                    ms = 0
            return base * 1000 + ms
        match = _QUOTA_ISO_TS_RE.match(line)
        if match:
            try:
                return datetime.strptime(
                    match.group(1), "%Y-%m-%dT%H:%M:%S"
                ).replace(tzinfo=timezone.utc).timestamp() * 1000
            except ValueError:
                return None
        return None

    @staticmethod
    def _quota_log_reset_ms(line: str) -> Optional[float]:
        """Parse ``... your usage will reset at YYYY-MM-DD HH:MM:SS UTC+8``."""
        match = _QUOTA_RESET_RE.search(line)
        if not match:
            return None
        try:
            local = datetime.strptime(match.group(1), "%Y-%m-%d %H:%M:%S")
            offset = int(match.group(2))
        except ValueError:
            return None
        aware = local.replace(tzinfo=timezone(timedelta(hours=offset)))
        return aware.timestamp() * 1000

    @classmethod
    def _scan_log_file(cls, path: Path) -> Tuple[List[Dict[str, Any]], List[Tuple[float, float]]]:
        """Thread-safe wrapper around the incremental log parser."""
        with _QUOTA_CACHE_LOCK:
            return cls._scan_log_file_unlocked(path)

    @classmethod
    def _scan_log_file_unlocked(
        cls, path: Path
    ) -> Tuple[List[Dict[str, Any]], List[Tuple[float, float]]]:
        """Parse one client log file into quota events and reset markers.

        The scan is incremental: the number of bytes already consumed is
        cached per file, so a growing log is only read from where it stopped.
        Reading only the tail would silently miss errors in large logs (some
        are multi-megabyte), which is why the whole file is consumed on first
        run.

        The cache tracks the logical read position separately from the last
        observed ``stat`` size.  A busy log can grow between ``stat`` and
        ``read``; guessing "rewritten in place" from a size/mtime mismatch
        then re-parsed the whole multi-megabyte file on the next tick, which
        delayed noticing the 429 that mattered.  Rotation/replacement is
        detected by the file identity (inode) or by truncation instead.

        Returns ``(events, markers)`` where an event is
        ``{"ts_ms", "model_id", "conversation_id", "file"}`` and a marker is
        ``(ts_ms, reset_ms)`` extracted from ``usage will reset at ...``.
        """
        key = str(path)
        entry = _QUOTA_FILE_CACHE.get(key)
        try:
            stat = path.stat()
            size = stat.st_size
            mtime_ns = stat.st_mtime_ns
            ino = getattr(stat, "st_ino", 0) or 0
        except OSError:
            return [], []

        if entry is not None and (
            size < entry["pos"]
            or (ino and entry.get("ino") and ino != entry["ino"])
        ):
            # Rotated, replaced or truncated: parse the new content from 0.
            entry = None
        elif (
            entry is not None
            and size == entry["pos"]
            and size > 0
            and mtime_ns != entry["mtime_ns"]
        ):
            # Same size but a new mtime: either the log grew while it was
            # being read (already consumed; normal for busy logs) or it was
            # rewritten in place.  Only a content change means a rewrite.
            try:
                with open(path, "rb") as fh:
                    head_now = fh.read(min(size, _LOG_FINGERPRINT_BYTES))
                    tail_start = max(0, size - _LOG_FINGERPRINT_BYTES)
                    fh.seek(tail_start)
                    tail_now = fh.read(size - tail_start)
                changed = (
                    head_now != entry.get("head", b"")
                    or tail_now != entry.get("tail", b"")
                )
            except OSError:
                changed = False
            if changed:
                entry = None

        if (
            entry is not None
            and entry["pos"] >= size
            and size == entry["stat_size"]
            and mtime_ns == entry["mtime_ns"]
        ):
            return entry["events"], entry["markers"]

        if entry is None:
            entry = {
                "pos": 0,
                "pending": b"",
                "events": [],
                "markers": [],
                "stat_size": size,
                "mtime_ns": mtime_ns,
                "ino": ino,
                "head": b"",
                "tail": b"",
            }

        try:
            with open(path, "rb") as fh:
                fh.seek(entry["pos"])
                raw = fh.read()
        except OSError:
            return entry["events"], entry["markers"]

        entry["stat_size"], entry["mtime_ns"] = size, mtime_ns
        entry["ino"] = ino or entry.get("ino") or 0
        _QUOTA_FILE_CACHE[key] = entry
        if not raw:
            return entry["events"], entry["markers"]
        old_pos = entry["pos"]
        entry["pos"] += len(raw)
        if old_pos < _LOG_FINGERPRINT_BYTES:
            entry["head"] = (entry.get("head", b"") + raw)[:_LOG_FINGERPRINT_BYTES]
        entry["tail"] = (entry.get("tail", b"") + raw)[-_LOG_FINGERPRINT_BYTES:]

        data = entry["pending"] + raw
        parts = data.split(b"\n")
        # ``parts[-1]`` is whatever follows the last newline: either b"" (the
        # file ends on a line boundary) or a line still being written.
        entry["pending"] = parts[-1]

        for chunk in parts[:-1]:
            line = chunk.decode("utf-8", errors="ignore")
            if (
                "429" in line
                and '"error_category"' in line
                and "quota" in line
                and _QUOTA_429_RE.search(line)
            ):
                model_match = _QUOTA_MODEL_RE.search(line)
                ts_ms = cls._quota_log_ts_ms(line)
                if model_match and ts_ms is not None:
                    conversation_match = _QUOTA_CONVERSATION_RE.search(line)
                    sub_match = _QUOTA_SUBCATEGORY_RE.search(line)
                    subcategory = (
                        sub_match.group(1) if sub_match and sub_match.group(1).strip() else None
                    )
                    entry["events"].append({
                        "ts_ms": ts_ms,
                        "model_id": model_match.group(1),
                        "kind": cls.classify_quota_kind(line, subcategory or ""),
                        "subcategory": subcategory,
                        "conversation_id": (
                            conversation_match.group(1) if conversation_match else ""
                        ),
                        "file": key,
                    })
                continue
            if "usage will reset at" not in line:
                continue
            reset_ms = cls._quota_log_reset_ms(line)
            if reset_ms is not None:
                ts_ms = cls._quota_log_ts_ms(line)
                if ts_ms is not None:
                    entry["markers"].append((ts_ms, reset_ms))

        return entry["events"], entry["markers"]

    @classmethod
    def _collect_log_events(
        cls,
        edition: str = "intl",
        custom_dir: Optional[str] = None,
        days: int = 2,
    ) -> Tuple[List[Dict[str, Any]], List[Tuple[float, float]]]:
        """Scan recent client log days once; return raw 429 events + markers."""
        workbuddy_dir = cls.resolve_workbuddy_dir(edition, custom_dir)
        logs_dir = workbuddy_dir / "logs"
        if not logs_dir.is_dir():
            return [], []

        day_dirs = sorted(
            (d for d in logs_dir.iterdir()
             if d.is_dir() and re.fullmatch(r"\d{4}-\d{2}-\d{2}", d.name)),
            key=lambda d: d.name,
            reverse=True,
        )[: max(1, days)]

        files: List[Path] = []
        for day_dir in day_dirs:
            files.extend(sorted(p for p in day_dir.glob("*.log") if p.is_file()))

        # Drop cached parses of logs that rolled out of the window.
        alive = {str(p) for p in files}
        with _QUOTA_CACHE_LOCK:
            for stale in [k for k in _QUOTA_FILE_CACHE if k not in alive]:
                _QUOTA_FILE_CACHE.pop(stale, None)
        if not files:
            return [], []

        raw_events: List[Dict[str, Any]] = []
        markers: List[Tuple[float, float]] = []
        for path in files:
            try:
                file_events, file_markers = cls._scan_log_file(path)
            except Exception:
                continue
            raw_events.extend(file_events)
            markers.extend(file_markers)
        markers.sort(key=lambda m: m[0])
        return raw_events, markers

    @classmethod
    def get_quota_events(
        cls,
        model: str,
        edition: str = "intl",
        custom_dir: Optional[str] = None,
        days: int = 2,
    ) -> List[Dict[str, Any]]:
        """Return real free-quota (HTTP 429) events for ``model``.

        The client writes a structured ``agent.model_call.completed`` record
        with ``error_category="quota"`` whenever the model endpoint rejects a
        request.  Those records are the only trustworthy exhaustion signal; a
        ``model-rate-limit-cap`` file on its own is not (see the module-level
        comment).

        The reset instant is not part of that record, so it is taken from the
        nearby ``usage will reset at ...`` line and attached to the closest
        event.
        """
        raw_events, markers = cls._collect_log_events(edition, custom_dir, days)
        events: List[Dict[str, Any]] = []
        seen = set()
        for raw_event in raw_events:
            if raw_event.get("kind", cls.QUOTA_KIND_FREE) != cls.QUOTA_KIND_FREE:
                continue
            if cls._free_model_key(raw_event["model_id"], edition, custom_dir) != model:
                continue
            ts_ms = raw_event["ts_ms"]
            # Log lines may be duplicated across files; keep one per event.
            # Two different conversations can hit 429 within the same second,
            # so the conversation id is part of the identity.
            dedupe_key = (
                round(ts_ms),
                model,
                raw_event.get("conversation_id") or "",
            )
            if dedupe_key in seen:
                continue
            seen.add(dedupe_key)
            reset_at = None
            best_delta = None
            for marker_ts, marker_reset in markers:
                delta = abs(marker_ts - ts_ms)
                if delta > 15_000:
                    continue
                if best_delta is None or delta < best_delta:
                    best_delta, reset_at = delta, marker_reset
            events.append({
                "ts_ms": ts_ms,
                "model": model,
                "model_id": raw_event["model_id"],
                "kind": cls.QUOTA_KIND_FREE,
                "subcategory": raw_event.get("subcategory"),
                "conversation_id": raw_event.get("conversation_id") or "",
                "reset_at": reset_at,
                "reset_friendly": cls.friendly_reset(reset_at),
                "file": raw_event["file"],
            })

        events.sort(key=lambda event: event.get("ts_ms") or 0)
        return events

    @classmethod
    def get_credit_events(
        cls,
        free_model: str,
        edition: str = "intl",
        custom_dir: Optional[str] = None,
        days: int = 2,
    ) -> List[Dict[str, Any]]:
        """Return paid-credit exhaustion (HTTP 429) events for a free model.

        The client logs credit exhaustion with ``error_subcategory =
        quota_balance_exhausted`` and may report the free model id even when
        the paid model was used, so classification is by subcategory/message.
        """
        raw_events, markers = cls._collect_log_events(edition, custom_dir, days)
        paid_id = cls.paid_model_id(free_model, edition, custom_dir)
        paid_low = (paid_id or "").lower()
        free_low = (free_model or "").lower()
        events: List[Dict[str, Any]] = []
        seen = set()
        for raw_event in raw_events:
            if raw_event.get("kind") != cls.QUOTA_KIND_CREDIT:
                continue
            raw_low = (raw_event.get("model_id") or "").lower()
            matches = (
                cls._free_model_key(raw_event.get("model_id") or "", edition, custom_dir) == free_model
                or raw_low == free_low
                or (paid_low and raw_low == paid_low)
            )
            if not matches:
                continue
            ts_ms = raw_event["ts_ms"]
            dedupe_key = (
                round(ts_ms),
                free_model,
                raw_event.get("conversation_id") or "",
            )
            if dedupe_key in seen:
                continue
            seen.add(dedupe_key)
            reset_at = None
            best_delta = None
            for marker_ts, marker_reset in markers:
                delta = abs(marker_ts - ts_ms)
                if delta > 15_000:
                    continue
                if best_delta is None or delta < best_delta:
                    best_delta, reset_at = delta, marker_reset
            events.append({
                "ts_ms": ts_ms,
                "model": free_model,
                "model_id": raw_event["model_id"],
                "kind": cls.QUOTA_KIND_CREDIT,
                "subcategory": raw_event.get("subcategory"),
                "conversation_id": raw_event.get("conversation_id") or "",
                "reset_at": reset_at,
                "reset_friendly": cls.friendly_reset(reset_at),
                "file": raw_event["file"],
            })

        events.sort(key=lambda event: event.get("ts_ms") or 0)
        return events

    @staticmethod
    def match_cap_event(
        events: List[Dict[str, Any]],
        cap_mtime_ms: Optional[float],
        reset_at: Optional[float] = None,
    ) -> Optional[Dict[str, Any]]:
        """Find the 429 that produced this cap file.

        A genuine cap is written within a second of the 429; a cap inherited
        from a handed-off conversation is written much later and therefore has
        no nearby error.  The reset instant must also agree, which rejects a
        coincidental error from another account.
        """
        if not events or not cap_mtime_ms:
            return None
        best: Optional[Dict[str, Any]] = None
        best_delta: Optional[float] = None
        for event in events:
            event_ts = event.get("ts_ms")
            if not event_ts:
                continue
            delta = abs(event_ts - cap_mtime_ms)
            if delta > CAP_EVENT_WINDOW_MS:
                continue
            event_reset = event.get("reset_at")
            if reset_at and event_reset and abs(event_reset - reset_at) > RESET_MATCH_WINDOW_MS:
                continue
            if best_delta is None or delta < best_delta:
                best, best_delta = event, delta
        if best is not None:
            return best
        # The client can rewrite the cap file later (for example when the
        # account is signed in again), moving the file mtime minutes away from
        # the 429 that produced it while ``resetAt`` still points at the same
        # reset instant.  Fall back to the newest event from that reset window
        # that happened before the cap file was last written.
        if not reset_at:
            return None
        fallback: Optional[Dict[str, Any]] = None
        for event in events:
            event_ts = event.get("ts_ms")
            if not event_ts or event_ts > cap_mtime_ms + CAP_EVENT_WINDOW_MS:
                continue
            event_reset = event.get("reset_at")
            if not event_reset or abs(event_reset - reset_at) > RESET_MATCH_WINDOW_MS:
                continue
            if fallback is None or event_ts > (fallback.get("ts_ms") or 0):
                fallback = event
        return fallback

    @classmethod
    def get_account_quota(
        cls,
        uid: str,
        edition: str = "intl",
        custom_dir: Optional[str] = None,
        model_events: Optional[Dict[str, List[Dict[str, Any]]]] = None,
    ) -> Dict[str, Any]:
        """Inspect and parse free model daily quota and rate limit status for an account.

        ``model_events`` may carry already-scanned ``get_quota_events`` results
        keyed by canonical model id (the router evaluates many accounts at
        once and must not rescan the logs for each of them).
        """
        workbuddy_dir = cls.resolve_workbuddy_dir(edition, custom_dir)
        storage_dir = workbuddy_dir / "storage"
        now_ms = time.time() * 1000

        # The renderer stores the cap under the scoped storage key
        # ``model-rate-limit-cap``; older builds may append ``.json``.
        cap_files: List[Path] = []
        if storage_dir.is_dir():
            cap_names = ("model-rate-limit-cap.json", "model-rate-limit-cap")
            try:
                user_dirs = [
                    d for d in os.scandir(storage_dir)
                    if d.is_dir() and d.name.startswith(f"user-{uid}-")
                ]
            except OSError:
                user_dirs = []
            for user_dir in user_dirs:
                scoped_dir = Path(user_dir.path) / "scoped"
                if scoped_dir.is_dir():
                    try:
                        scopes = [s for s in os.scandir(scoped_dir) if s.is_dir()]
                    except OSError:
                        scopes = []
                    for scope in scopes:
                        for name in cap_names:
                            candidate = Path(scope.path) / name
                            if candidate.is_file():
                                cap_files.append(candidate)
                for name in cap_names:
                    candidate = Path(user_dir.path) / name
                    if candidate.is_file():
                        cap_files.append(candidate)
        cap_files = list(dict.fromkeys(cap_files))

        registry = cls.model_registry(edition, custom_dir)
        tracked_models: Dict[str, Dict[str, Any]] = {
            entry["key"]: {
                "name": entry["name"],
                "is_capped": False,
                "status": "available",
                "status_str": "Available",
                "remaining": None,
                "reset_at": None,
                "reset_friendly": None,
                "reset_dt_str": None,
                "cap_present": False,
                "cap_mtime_ms": None,
                "evidence": "none",
                "evidence_ts_ms": None,
            }
            for entry in registry
        }

        if cap_files:
            for cf in cap_files:
                try:
                    data = json.loads(cf.read_text(encoding="utf-8"))
                except Exception:
                    continue
                try:
                    cap_mtime_ms = cf.stat().st_mtime * 1000
                except OSError:
                    cap_mtime_ms = 0.0

                for m_id, m_data in cls._iter_cap_entries(data):
                    canonical_key = cls._free_model_key(m_id, edition, custom_dir)
                    if not canonical_key:
                        continue  # ignore untracked/retired models (e.g. paid DeepSeek-SG)
                    if canonical_key not in tracked_models:
                        tracked_models[canonical_key] = {
                            "name": cls.model_display_name(canonical_key, edition, custom_dir),
                            "is_capped": False,
                            "status": "available",
                            "status_str": "Available",
                            "remaining": None,
                            "reset_at": None,
                            "reset_friendly": None,
                            "reset_dt_str": None,
                            "cap_present": False,
                            "cap_mtime_ms": None,
                            "evidence": "none",
                            "evidence_ts_ms": None,
                        }

                    reset_at = m_data.get("resetAt")
                    has_reset = isinstance(reset_at, (int, float)) and reset_at > 0

                    # The current client only persists ``resetAt``; newer
                    # payloads may also carry a remaining count. Keep it
                    # optional so the router can use it when present.
                    remaining = m_data.get("remaining", m_data.get("remain"))
                    try:
                        remaining = int(remaining) if remaining is not None else None
                    except (TypeError, ValueError):
                        remaining = None

                    if not has_reset and remaining is None:
                        continue

                    evidence = "none"
                    evidence_ts_ms = None
                    is_capped = False
                    if remaining is not None:
                        evidence = "remaining"
                        is_capped = remaining <= 0
                    else:
                        # A cap with a future ``resetAt`` is only exhaustion
                        # when a real 429 was logged at the same moment.  Caps
                        # inherited from a handed-off conversation have no such
                        # event and must be ignored.
                        if model_events is not None and canonical_key in model_events:
                            events = model_events[canonical_key]
                        else:
                            events = cls.get_quota_events(canonical_key, edition, custom_dir)
                        match = cls.match_cap_event(
                            events, cap_mtime_ms, reset_at if has_reset else None
                        )
                        if match is not None:
                            evidence = "quota-error"
                            evidence_ts_ms = match.get("ts_ms")
                            if match.get("reset_at"):
                                reset_at = match["reset_at"]
                                has_reset = True
                            is_capped = bool(has_reset and now_ms < reset_at)

                    reset_dt = datetime.fromtimestamp(reset_at / 1000) if has_reset else None
                    reset_friendly = None
                    if reset_dt and (is_capped or remaining is not None):
                        reset_friendly = cls.friendly_reset(reset_at)

                    if is_capped:
                        status = "exhausted"
                        status_str = (
                            f"🔴 Exhausted (resets {reset_dt.strftime('%H:%M')})"
                            if reset_dt else "🔴 Exhausted"
                        )
                    else:
                        status = "available"
                        status_str = (
                            f"🟢 Available ({remaining} left)"
                            if remaining is not None else "🟢 Available"
                        )

                    tracked_models[canonical_key] = {
                        "name": tracked_models[canonical_key]["name"],
                        "is_capped": is_capped,
                        "status": status,
                        "status_str": status_str,
                        "remaining": remaining,
                        "reset_at": reset_at if has_reset else None,
                        "reset_friendly": reset_friendly,
                        "reset_dt_str": (
                            reset_dt.strftime("%Y-%m-%d %H:%M:%S") if reset_dt else None
                        ),
                        "cap_present": True,
                        "cap_mtime_ms": cap_mtime_ms or None,
                        "evidence": evidence,
                        "evidence_ts_ms": evidence_ts_ms,
                    }

        hy = tracked_models.get("hy4-flash", {})
        return {
            "uid": uid,
            "is_capped": hy.get("is_capped", False),
            "status": hy.get("status", "available"),
            "status_str": hy.get("status_str", "🟢 Available"),
            "reset_friendly": hy.get("reset_friendly"),
            "reset_dt_str": hy.get("reset_dt_str"),
            "models": tracked_models,
            "credit_exhausted": False,
            "credit_evidence_ts_ms": None,
        }

    @classmethod
    def set_session_model(
        cls,
        session_id: str,
        to_model_id: str,
        to_model_name: str = "",
        edition: str = "intl",
        custom_dir: Optional[str] = None,
    ) -> Tuple[bool, str]:
        """Switch the model stored on one conversation row.

        The client persists a conversation's model in ``sessions.model`` and
        keeps an audit trail in ``session_model_switch_events``.  The caller
        must close the client first.
        """
        import uuid

        if not session_id:
            return False, "Session id is empty."
        if not (to_model_id or "").strip():
            return False, "Target model id is empty."
        db_path = cls.resolve_workbuddy_dir(edition, custom_dir) / "workbuddy.db"
        if not db_path.exists():
            return False, f"WorkBuddy database not found: {db_path}"

        conn = None
        try:
            conn = sqlite3.connect(str(db_path))
            conn.row_factory = sqlite3.Row
            row = conn.execute(
                "SELECT id, user_id, model FROM sessions WHERE id = ?",
                (session_id,),
            ).fetchone()
            if row is None:
                return False, f"Session {session_id} not found."
            sid = row["id"] or session_id
            uid = row["user_id"] or ""
            from_model = row["model"] or ""
            if from_model == to_model_id:
                return True, (
                    f"Session {sid[:8]}… already uses "
                    f"{cls.model_display_name(to_model_id)}."
                )
            conn.execute(
                "UPDATE sessions SET model = ? WHERE id = ?",
                (to_model_id, sid),
            )
            verified = conn.execute(
                "SELECT model FROM sessions WHERE id = ?", (sid,)
            ).fetchone()
            if verified is None or verified[0] != to_model_id:
                conn.rollback()
                return False, f"Model update verification failed for session {sid[:8]}…."
            has_events = conn.execute(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' "
                "AND name = 'session_model_switch_events'"
            ).fetchone()
            if has_events:
                from_id = from_model or to_model_id
                to_name = (to_model_name or "").strip() or cls.model_display_name(to_model_id)
                try:
                    conn.execute(
                        "INSERT OR IGNORE INTO session_model_switch_events "
                        "(id, session_id, user_id, anchor_request_id, created_at, "
                        " from_model_id, from_model_name, to_model_id, to_model_name) "
                        "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                        (
                            str(uuid.uuid4()),
                            sid,
                            uid,
                            "",
                            int(time.time() * 1000),
                            from_id,
                            cls.model_display_name(from_id),
                            to_model_id,
                            to_name,
                        ),
                    )
                except Exception:
                    pass
            conn.commit()
            try:
                conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
            except Exception:
                pass
        except Exception as e:
            try:
                if conn is not None:
                    conn.rollback()
            except Exception:
                pass
            return False, f"Failed to update model for session {session_id[:8]}…: {e}"
        finally:
            if conn is not None:
                conn.close()

        from_display = cls.model_display_name(from_model) if from_model else "-"
        return True, (
            f"Switched session {session_id[:8]}… model {from_display} -> "
            f"{cls.model_display_name(to_model_id)}."
        )

    @classmethod
    def activate_account_files(
        cls,
        target_uid: str,
        edition: str = "intl",
        custom_dir: Optional[str] = None,
    ) -> Tuple[bool, str, str]:
        """Write target credentials and the account snapshot into the active profile.

        The caller must ensure WorkBuddy is **not running** (the client holds
        these files open). Returns ``(ok, message, email)``.
        """
        import time

        saved = cls.get_saved_accounts(edition, custom_dir)
        if target_uid not in saved:
            return False, f"Account credentials for {target_uid} not found in saved accounts.", ""

        target_info_file = Path(saved[target_uid]["file"])
        if not target_info_file.exists():
            return False, f"Credentials file {target_info_file} is missing.", ""

        try:
            target_data = json.loads(target_info_file.read_text(encoding="utf-8"))
        except Exception as e:
            return False, f"Failed to parse credentials for {target_uid}: {e}", ""

        target_acc = target_data.get("account", {})
        labels = cls.get_account_labels(edition, custom_dir)
        target_email = labels.get(target_uid, target_acc.get("nickname", target_uid))

        # Determine auth filename and active auth directory (WorkBuddy 5.13+
        # relocated auth dir or legacy CodeBuddyExtension dir).
        auth_dir = cls.get_active_auth_dir(edition, custom_dir)
        auth_dir.mkdir(parents=True, exist_ok=True)
        auth_filename = "workbuddy-desktop-ai.info" if edition == "intl" else "workbuddy-desktop.info"
        active_auth_file = auth_dir / auth_filename

        cls.SAVED_ACCOUNTS_DIR.mkdir(parents=True, exist_ok=True)

        # Save current active session into saved_accounts before overwriting
        if active_auth_file.exists():
            try:
                curr_data = json.loads(active_auth_file.read_text(encoding="utf-8"))
                curr_uid = curr_data.get("account", {}).get("uid")
                if curr_uid:
                    shutil.copy2(active_auth_file, cls.SAVED_ACCOUNTS_DIR / f"{curr_uid}.info")
            except Exception:
                pass

        # Write target credentials to active auth file
        shutil.copy2(target_info_file, active_auth_file)

        # Remove any logged-out marker
        logout_marker = auth_dir / f"{auth_filename}.logged-out"
        if logout_marker.exists():
            try:
                logout_marker.unlink()
            except Exception:
                pass

        # Update account-snapshot.json in WorkBuddy data directory
        workbuddy_dir = cls.resolve_workbuddy_dir(edition, custom_dir)
        skel_dir = workbuddy_dir / "storage" / "skeleton"
        skel_dir.mkdir(parents=True, exist_ok=True)
        snapshot_file = skel_dir / "account-snapshot.json"

        snapshot_content = {
            "primary": {
                "version": 1,
                "uid": target_uid,
                "nickname": target_email,
                "type": target_acc.get("type", "personal"),
                "editionType": target_acc.get("editionType", "free"),
                "isPro": target_acc.get("isPro", False),
                "isAdmin": target_acc.get("isAdmin", False),
                "oneidAccountId": target_acc.get("oneidAccountId", ""),
                "enableArdotDesign": target_acc.get("enableArdotDesign", False),
                "savedAt": int(time.time() * 1000),
            }
        }
        try:
            snapshot_file.write_text(json.dumps(snapshot_content, indent=2, ensure_ascii=False), encoding="utf-8")
        except Exception as e:
            return False, f"Failed to update account-snapshot.json: {e}", ""

        # Update last_used mtime for target_uid in saved_accounts
        try:
            now_ts = time.time()
            if target_uid in saved:
                saved[target_uid]["mtime"] = now_ts
            idx_file = cls.SAVED_ACCOUNTS_DIR / "index.json"
            sorted_saved = dict(sorted(saved.items(), key=lambda item: item[1].get("mtime", 0), reverse=True))
            idx_file.write_text(json.dumps(sorted_saved, indent=2, ensure_ascii=False), encoding="utf-8")
        except Exception:
            pass

        return True, f"Activated credentials for {target_email}.", target_email

    @classmethod
    def switch_active_account(
        cls,
        target_uid: str,
        edition: str = "intl",
        custom_dir: Optional[str] = None,
        restart_app: bool = True,
    ) -> Tuple[bool, str]:
        """Switch the signed-in account in WorkBuddy to target_uid without manual login."""
        from gui_app.utils.process_helper import kill_workbuddy_processes, launch_workbuddy
        import time

        # Validate before killing the client.
        saved = cls.get_saved_accounts(edition, custom_dir)
        if target_uid not in saved:
            return False, f"Account credentials for {target_uid} not found in saved accounts."

        # 1. Close running WorkBuddy processes to avoid file locks
        kill_workbuddy_processes()
        time.sleep(1.2)

        # 2-6. Write credentials + snapshot while the client is closed
        ok, msg, target_email = cls.activate_account_files(target_uid, edition, custom_dir)
        if not ok:
            return False, msg

        # 7. Re-launch WorkBuddy if requested
        if restart_app:
            ok, launch_msg = launch_workbuddy()
            if ok:
                return True, f"Successfully switched WorkBuddy login to {target_email} and restarted WorkBuddy."
            else:
                return True, f"Switched login to {target_email}. Please launch WorkBuddy manually ({launch_msg})."

        return True, f"Successfully switched WorkBuddy login to {target_email}."

    @classmethod
    def get_account_labels(cls, edition: str = "intl", custom_dir: Optional[str] = None) -> Dict[str, str]:
        """Load and auto-discover account labels (Gmails / nicknames) for each user_id."""
        labels_path = cls.LABELS_FILE
        try:
            labels_mtime = labels_path.stat().st_mtime_ns
        except OSError:
            labels_mtime = 0
        workbuddy_dir = cls.resolve_workbuddy_dir(edition, custom_dir)
        cache_key = str(workbuddy_dir)
        now = time.monotonic()
        with _LABELS_CACHE_LOCK:
            cached = _LABELS_CACHE.get(cache_key)
        if (
            cached is not None
            and cached[0] == labels_mtime
            and (now - cached[1]) < _LABELS_CACHE_TTL
        ):
            return dict(cached[2])

        labels: Dict[str, str] = {}
        if labels_mtime:
            try:
                with open(labels_path, "r", encoding="utf-8") as f:
                    labels = json.load(f)
            except Exception:
                labels = {}
        original = dict(labels)

        # 1. Check account-snapshot.json
        snap = workbuddy_dir / "storage" / "skeleton" / "account-snapshot.json"
        if snap.exists():
            try:
                p = json.loads(snap.read_text(encoding="utf-8")).get("primary", {})
                if p.get("uid") and p.get("nickname"):
                    labels[p["uid"]] = p["nickname"]
            except Exception:
                pass

        # 2. Fast scan of the recent tail of targeted log files.  Scanning
        # whole multi-megabyte logs on every status refresh made the router's
        # hot path needlessly slow; the tail still carries the latest login.
        log_dir = workbuddy_dir / "logs"
        if log_dir.is_dir():
            u_re = re.compile(r'\\?\"?userId\\?\"?\s*:\s*\\?\"?([0-9a-fA-F-]{36})\\?\"?')
            m_re = re.compile(r'\\?\"?user(?:name|Nickname)\\?\"?\s*:\s*\\?\"?([a-zA-Z0-9_.+-]+@[a-zA-Z0-9-]+\.[a-zA-Z0-9-.]+)\\?\"?')
            targets: List[Path] = []
            try:
                root_entries = list(os.scandir(log_dir))
            except OSError:
                root_entries = []
            for entry in root_entries:
                low = entry.name.lower()
                try:
                    if entry.is_file():
                        if low.startswith("main") and low.endswith(".log"):
                            targets.append(Path(entry.path))
                        continue
                    if not entry.is_dir():
                        continue
                    try:
                        children = list(os.scandir(entry.path))
                    except OSError:
                        children = []
                    for child in children:
                        clow = child.name.lower()
                        try:
                            if not child.is_file() or not clow.endswith(".log"):
                                continue
                        except OSError:
                            continue
                        if (
                            "macrowheel" in clow
                            or "unknown-workspace" in clow
                            or "workbuddyMainThread".lower() in clow
                            or clow.startswith("workbuddyai")
                        ):
                            targets.append(Path(child.path))
                except OSError:
                    continue
            for f in targets:
                try:
                    size = f.stat().st_size
                    with open(f, "rb") as fp:
                        if size > _LABELS_TAIL_BYTES:
                            fp.seek(size - _LABELS_TAIL_BYTES)
                        chunk = fp.read()
                    text = chunk.decode("utf-8", errors="ignore")
                except Exception:
                    continue
                for line in text.splitlines():
                    if "userId" in line and "@" in line:
                        u = u_re.search(line)
                        m = m_re.search(line)
                        if u and m:
                            uid = u.group(1)
                            mail = m.group(1)
                            if uid not in labels:
                                labels[uid] = mail

        # Save merged cache only when it actually changed (keeps the cache
        # valid and avoids touching the file on every status poll).
        if labels != original:
            try:
                with open(labels_path, "w", encoding="utf-8") as f:
                    json.dump(labels, f, indent=2, ensure_ascii=False)
            except Exception:
                pass
        try:
            labels_mtime = labels_path.stat().st_mtime_ns
        except OSError:
            pass
        with _LABELS_CACHE_LOCK:
            _LABELS_CACHE[cache_key] = (labels_mtime, time.monotonic(), dict(labels))
        return labels

    @classmethod
    def set_account_label(cls, uid: str, label: str):
        """Save a custom Gmail or label for a user_id."""
        labels = {}
        if cls.LABELS_FILE.exists():
            try:
                with open(cls.LABELS_FILE, "r", encoding="utf-8") as f:
                    labels = json.load(f)
            except Exception:
                labels = {}
        labels[uid] = label.strip()
        try:
            with open(cls.LABELS_FILE, "w", encoding="utf-8") as f:
                json.dump(labels, f, indent=2, ensure_ascii=False)
        except Exception:
            pass
        with _LABELS_CACHE_LOCK:
            _LABELS_CACHE.clear()

    @staticmethod
    def get_home() -> Path:
        env = os.environ.get("WORKBUDDY_MIGRATE_HOME")
        return Path(env) if env else Path.home()

    @classmethod
    def resolve_workbuddy_dir(cls, edition: str = "intl", custom_dir: Optional[str] = None) -> Path:
        """Resolve the root directory for a given edition or custom path."""
        if custom_dir and Path(custom_dir).exists():
            return Path(custom_dir).resolve()
        home = cls.get_home()
        if edition == "domestic":
            return home / ".workbuddy"
        else:
            return home / ".workbuddy-ai"

    @classmethod
    def get_diagnose_info(cls, edition: str = "intl", custom_dir: Optional[str] = None) -> Dict[str, Any]:
        """Collect diagnostic and account distribution information."""
        workbuddy_dir = cls.resolve_workbuddy_dir(edition, custom_dir)
        db_path = workbuddy_dir / "workbuddy.db"
        memory_dir = workbuddy_dir / "memory"
        connectors_dir = workbuddy_dir / "connectors"
        account_snapshot = workbuddy_dir / "storage" / "skeleton" / "account-snapshot.json"

        client_login_uid = ""
        client_nickname = ""
        if account_snapshot.exists():
            try:
                with open(account_snapshot, encoding="utf-8") as f:
                    snap_data = json.load(f)
                primary = snap_data.get("primary") or {}
                client_login_uid = primary.get("uid", "") or ""
                client_nickname = primary.get("nickname", "") or ""
            except Exception:
                pass

        storage_json_uid = ""
        storage_candidates = []
        home = cls.get_home()
        if sys.platform == "darwin":
            storage_candidates.append(home / "Library" / "Application Support" / "WorkBuddy" / "User" / "globalStorage" / "storage.json")
        elif sys.platform == "win32":
            appdata = os.environ.get("APPDATA", "")
            base = Path(appdata) if appdata else home / "AppData" / "Roaming"
            storage_candidates.append(base / "WorkBuddy" / "User" / "globalStorage" / "storage.json")
        else:
            config_home = os.environ.get("XDG_CONFIG_HOME", str(home / ".config"))
            storage_candidates.append(Path(config_home) / "WorkBuddy" / "User" / "globalStorage" / "storage.json")

        for p in storage_candidates:
            if p.exists():
                try:
                    with open(p, encoding="utf-8") as f:
                        storage_json_uid = json.load(f).get("genie.userId", "") or ""
                    break
                except Exception:
                    pass

        daemon_uid = ""
        daemon_log = workbuddy_dir / "logs" / "daemon.log"
        if daemon_log.exists():
            try:
                with open(daemon_log, "rb") as f:
                    f.seek(0, os.SEEK_END)
                    size = f.tell()
                    f.seek(max(0, size - 200_000))
                    tail = f.read().decode("utf-8", "ignore")
                    for line in tail.splitlines():
                        if "listSessions" in line:
                            m = re.search(r'\\?"userId\\?"\s*:\s*\\?"([0-9a-fA-F-]{36})', line)
                            if m:
                                daemon_uid = m.group(1)
            except Exception:
                pass

        all_uids = set()
        session_counts: Dict[str, int] = {}
        space_counts: Dict[str, int] = {}
        db_space_ts: Dict[str, float] = {}

        db_session_ts: Dict[str, float] = {}
        if db_path.exists():
            try:
                conn = sqlite3.connect(f"{db_path.as_uri()}?mode=ro", uri=True)
                cur = conn.cursor()
                cur.execute("SELECT user_id, COUNT(*) FROM sessions WHERE user_id IS NOT NULL GROUP BY user_id")
                for uid, count in cur.fetchall():
                    if uid:
                        all_uids.add(uid)
                        session_counts[uid] = count
                try:
                    cur.execute("SELECT user_id, MAX(COALESCE(last_activity_at, updated_at, created_at)) FROM sessions WHERE user_id IS NOT NULL GROUP BY user_id")
                    for uid, max_ts in cur.fetchall():
                        if uid and max_ts:
                            db_session_ts[uid] = float(max_ts) / 1000.0 if float(max_ts) > 1e11 else float(max_ts)
                except Exception:
                    pass
                # Groups are scoped by user_id too; when a session moves but its group
        # stays with the old account, this keeps the empty-group account visible.
                try:
                    cur.execute("SELECT user_id, COUNT(*) FROM spaces WHERE user_id IS NOT NULL GROUP BY user_id")
                    for uid, count in cur.fetchall():
                        if uid:
                            all_uids.add(uid)
                            space_counts[uid] = count
                    cur.execute("SELECT user_id, MAX(updated_at) FROM spaces WHERE user_id IS NOT NULL GROUP BY user_id")
                    for uid, max_ts in cur.fetchall():
                        if uid and max_ts:
                            db_space_ts[uid] = float(max_ts) / 1000.0 if float(max_ts) > 1e11 else float(max_ts)
                except Exception:
                    pass
                conn.close()
            except Exception:
                pass

        memory_sizes: Dict[str, int] = {}
        memory_mtimes: Dict[str, float] = {}
        if memory_dir.exists():
            for f in memory_dir.glob("*_memory.md"):
                uid = f.stem.replace("_memory", "")
                all_uids.add(uid)
                try:
                    memory_sizes[uid] = f.stat().st_size
                    memory_mtimes[uid] = f.stat().st_mtime
                except Exception:
                    memory_sizes[uid] = 0

        connector_info: Dict[str, Dict[str, int]] = {}
        if connectors_dir.exists():
            for d in connectors_dir.iterdir():
                if d.is_dir() and d.name not in ("default", "skills") and not d.name.startswith("."):
                    uid = d.name
                    all_uids.add(uid)
                    mcp_file = d / "mcp.json"
                    states_file = d / "connector-states.json"
                    mcps = 0
                    conns = 0
                    if mcp_file.exists():
                        try:
                            with open(mcp_file, encoding="utf-8") as f:
                                mcps = len(json.load(f).get("mcpServers", {}))
                        except Exception:
                            pass
                    if states_file.exists():
                        try:
                            with open(states_file, encoding="utf-8") as f:
                                st = json.load(f)
                                conns = len(st) if isinstance(st, dict) else 0
                        except Exception:
                            pass
                    connector_info[uid] = {"mcp": mcps, "conn": conns}

        if client_login_uid:
            all_uids.add(client_login_uid)
        if storage_json_uid:
            all_uids.add(storage_json_uid)

        labels = cls.get_account_labels(edition, custom_dir)
        saved_accounts = cls.get_saved_accounts(edition, custom_dir)

        accounts = []
        for uid in sorted(all_uids):
            mem_b = memory_sizes.get(uid, 0)
            conn_d = connector_info.get(uid, {"mcp": 0, "conn": 0})
            is_curr = (uid == client_login_uid) if client_login_uid else (uid == storage_json_uid)
            email = labels.get(uid, "")
            has_login = uid in saved_accounts

            candidates = []
            if has_login and "mtime" in saved_accounts[uid]:
                candidates.append(saved_accounts[uid]["mtime"])
            if uid in db_session_ts:
                candidates.append(db_session_ts[uid])
            if uid in db_space_ts:
                candidates.append(db_space_ts[uid])
            if uid in memory_mtimes:
                candidates.append(memory_mtimes[uid])
            if is_curr:
                candidates.append(time.time())

            last_used_ts = max(candidates) if candidates else 0.0
            last_used_str = cls.format_last_used(last_used_ts, is_curr)

            quota_info = cls.get_account_quota(uid, edition, custom_dir)

            accounts.append({
                "user_id": uid,
                "email": email,
                "has_saved_login": has_login,
                "last_used_ts": last_used_ts,
                "last_used_str": last_used_str,
                "hy4_quota_str": quota_info["status_str"],
                "hy4_is_capped": quota_info["is_capped"],
                "quota_info": quota_info,
                "sessions_count": session_counts.get(uid, 0),
                "groups_count": space_counts.get(uid, 0),
                "memory_size": mem_b,
                "memory_str": f"{mem_b / 1024:.1f} KB" if mem_b > 0 else "-",
                "mcp_count": conn_d["mcp"],
                "conn_count": conn_d["conn"],
                "conn_str": f"{conn_d['mcp']} mcp / {conn_d['conn']} conn",
                "is_current": is_curr,
            })

        # Sort accounts by last used (current login pinned first, then most recently used descending)
        accounts.sort(key=lambda a: (not a["is_current"], -a.get("last_used_ts", 0), -a["sessions_count"], -a.get("groups_count", 0)))

        return {
            "workbuddy_dir": str(workbuddy_dir),
            "edition": edition,
            "db_exists": db_path.exists(),
            "client_login_uid": client_login_uid,
            "client_nickname": client_nickname or labels.get(client_login_uid, ""),
            "storage_json_uid": storage_json_uid,
            "daemon_uid": daemon_uid,
            "has_mismatch": bool(client_login_uid and storage_json_uid and client_login_uid != storage_json_uid),
            "accounts": accounts,
            "saved_accounts": saved_accounts,
            "total_accounts": len(accounts),
        }

    @classmethod
    def get_sessions(cls, edition: str = "intl", custom_dir: Optional[str] = None, query: str = "") -> List[Dict[str, Any]]:
        """List sessions in the selected database."""
        workbuddy_dir = cls.resolve_workbuddy_dir(edition, custom_dir)
        db_path = workbuddy_dir / "workbuddy.db"
        if not db_path.exists():
            return []

        labels = cls.get_account_labels(edition, custom_dir)

        sessions = []
        try:
            conn = sqlite3.connect(f"{db_path.as_uri()}?mode=ro", uri=True)
            conn.row_factory = sqlite3.Row
            cur = conn.cursor()
            cur.execute("SELECT * FROM sessions ORDER BY last_activity_at DESC")
            rows = [dict(r) for r in cur.fetchall()]
            conn.close()
        except Exception:
            return []

        q = (query or "").lower().strip()
        for r in rows:
            sid = r.get("id", "")
            title = r.get("title", "") or "(Untitled session)"
            cwd = r.get("cwd", "") or ""
            uid = r.get("user_id", "") or ""
            u_email = labels.get(uid, "")

            if q:
                if q not in sid.lower() and q not in title.lower() and q not in cwd.lower() and q not in uid.lower() and q not in u_email.lower():
                    continue

            last_ts = r.get("last_activity_at") or r.get("updated_at") or 0
            last_time_str = "-"
            if last_ts:
                try:
                    last_time_str = datetime.fromtimestamp(int(last_ts) / 1000).strftime("%Y-%m-%d %H:%M")
                except Exception:
                    last_time_str = str(last_ts)

            created_ts = r.get("created_at") or 0
            created_time_str = "-"
            if created_ts:
                try:
                    created_time_str = datetime.fromtimestamp(int(created_ts) / 1000).strftime("%Y-%m-%d %H:%M")
                except Exception:
                    created_time_str = str(created_ts)

            sessions.append({
                "id": sid,
                "title": title,
                "user_id": uid,
                "user_email": u_email,
                "status": r.get("status", ""),
                "cwd": cwd,
                "created_at": created_time_str,
                "last_activity_at": last_time_str,
                "raw_last_activity": int(last_ts or 0),
            })

        return sessions

    @classmethod
    def get_session_details(cls, edition: str, session_id: str, custom_dir: Optional[str] = None) -> Optional[Dict[str, Any]]:
        """Get details of a single session."""
        workbuddy_dir = cls.resolve_workbuddy_dir(edition, custom_dir)
        db_path = workbuddy_dir / "workbuddy.db"
        if not db_path.exists():
            return None

        row = None
        try:
            conn = sqlite3.connect(f"{db_path.as_uri()}?mode=ro", uri=True)
            conn.row_factory = sqlite3.Row
            row = conn.execute("SELECT * FROM sessions WHERE id = ?", (session_id,)).fetchone()
            conn.close()
        except Exception:
            return None

        if not row:
            return None

        data = dict(row)
        # Format times
        last_ts = data.get("last_activity_at") or data.get("updated_at") or 0
        if last_ts:
            try:
                data["last_activity_at"] = datetime.fromtimestamp(int(last_ts) / 1000).strftime("%Y-%m-%d %H:%M")
            except Exception:
                pass

        # Check tasks / todos
        tasks_exist = (workbuddy_dir / "tasks" / session_id).exists()
        todos_exist = (workbuddy_dir / "todos" / f"{session_id}.json").exists()
        data["has_tasks"] = tasks_exist or todos_exist
        return data

    @classmethod
    def get_backups(cls, edition: Optional[str] = None, custom_dir: Optional[str] = None) -> List[Dict[str, Any]]:
        """Scan and retrieve all backups."""
        backups = []
        dirs_to_scan = []

        if custom_dir:
            dirs_to_scan.append(Path(custom_dir) / "migrate_backups")
        else:
            home = cls.get_home()
            dirs_to_scan.append(home / ".workbuddy" / "migrate_backups")
            dirs_to_scan.append(home / ".workbuddy-ai" / "migrate_backups")

        labels = cls.get_account_labels(edition or "intl", custom_dir)

        seen_tags = set()
        for b_dir in dirs_to_scan:
            if not b_dir.exists():
                continue
            for item in sorted(b_dir.iterdir(), reverse=True):
                if not item.is_dir() or item.name in seen_tags:
                    continue
                seen_tags.add(item.name)
                meta_file = item / "meta.json"
                meta = {}
                if meta_file.exists():
                    try:
                        with open(meta_file, encoding="utf-8") as f:
                            meta = json.load(f)
                    except Exception:
                        pass

                tag = item.name
                created_at = meta.get("created_at") or meta.get("timestamp") or "-"
                kind = meta.get("kind", "account" if "target_uid" in meta else "session")
                source_uid = meta.get("source_uid", "")
                target_uid = meta.get("target_uid", "")
                session_id = meta.get("session_id", "")

                has_db = (item / "workbuddy.db").exists() or (item / "snapshot_src.db").exists()
                has_mem = any(item.glob("*_memory.md"))
                has_conn = any(d.is_dir() and d.name not in ("files", "edge-sync") for d in item.iterdir())
                has_edge = (item / "edge-sync").exists()

                backups.append({
                    "tag": tag,
                    "path": str(item),
                    "created_at": created_at,
                    "kind": kind,
                    "kind_label": "Single Session" if kind.startswith("session") else "Full Account Merge",
                    "source_uid": source_uid,
                    "source_email": labels.get(source_uid, ""),
                    "target_uid": target_uid,
                    "target_email": labels.get(target_uid, ""),
                    "session_id": session_id,
                    "has_db": has_db,
                    "has_mem": has_mem,
                    "has_conn": has_conn,
                    "has_edge": has_edge,
                    "meta": meta,
                })

        return backups

    @classmethod
    def get_tasks(cls, edition: str = "intl", custom_dir: Optional[str] = None) -> List[Dict[str, Any]]:
        """List historical tasks and todos."""
        workbuddy_dir = cls.resolve_workbuddy_dir(edition, custom_dir)
        tasks_dir = workbuddy_dir / "tasks"
        todos_dir = workbuddy_dir / "todos"
        db_path = workbuddy_dir / "workbuddy.db"

        titles: Dict[str, str] = {}
        if db_path.exists():
            try:
                conn = sqlite3.connect(f"{db_path.as_uri()}?mode=ro", uri=True)
                cur = conn.cursor()
                for sid, title in cur.execute("SELECT id, title FROM sessions"):
                    titles[sid] = title or "(Untitled session)"
                conn.close()
            except Exception:
                pass

        results = []
        found_sids = set()

        if tasks_dir.exists():
            for d in tasks_dir.iterdir():
                if d.is_dir():
                    sid = d.name
                    found_sids.add(sid)
                    count = len(list(d.glob("*.json")))
                    results.append({
                        "session_id": sid,
                        "session_title": titles.get(sid, "(Unknown session)"),
                        "type": "tasks",
                        "count": count,
                        "path": str(d),
                    })

        if todos_dir.exists():
            for f in todos_dir.glob("*.json"):
                sid = f.stem
                if sid not in found_sids:
                    results.append({
                        "session_id": sid,
                        "session_title": titles.get(sid, "(Unknown session)"),
                        "type": "todos",
                        "count": 1,
                        "path": str(f),
                    })

        return results

    # ================= Runners =================

    @classmethod
    def run_account_migration(
        cls,
        edition: str,
        source_uid: str,
        target_uid: str,
        reset_mapping: bool = True,
        custom_dir: Optional[str] = None,
        log_cb: Optional[Callable[[str], None]] = None,
    ) -> bool:
        """Run full account data migration."""
        if not legacy_migrate:
            if log_cb:
                log_cb("❌ Module migrate.py not found")
            return False

        old_stdout = sys.stdout
        old_stderr = sys.stderr
        interceptor = OutputInterceptor(old_stdout, log_cb)
        sys.stdout = interceptor
        sys.stderr = interceptor

        try:
            target_path = cls.resolve_workbuddy_dir(edition, custom_dir)
            legacy_migrate._set_workbuddy_dir(target_path)

            if log_cb:
                log_cb("🚀 Starting full account data merge...")
                log_cb(f"   Data Directory: {target_path}")
                log_cb(f"   Source Account: {source_uid}")
                log_cb(f"   Target Account: {target_uid}")
                log_cb(f"   Reset Cloud Mapping: {'Yes' if reset_mapping else 'No'}\n")

            legacy_migrate.migrate(
                source_uid=source_uid,
                target_uid=target_uid,
                skip_confirm=True,
                target_is_manual=True,
                reset_mapping=reset_mapping,
            )
            interceptor.flush()
            if log_cb:
                log_cb("\n✨ Full account merge completed successfully!")
            return True
        except Exception as e:
            if log_cb:
                log_cb(f"\n❌ Execution failed: {e}")
            return False
        finally:
            sys.stdout = old_stdout
            sys.stderr = old_stderr

    @classmethod
    def run_repair_groups(
        cls,
        edition: str,
        target_uid: str,
        custom_dir: Optional[str] = None,
        log_cb: Optional[Callable[[str], None]] = None,
    ) -> bool:
        """Re-adopt Groups left behind by older migrations (sessions already moved)."""
        if not legacy_migrate:
            if log_cb:
                log_cb("❌ Module migrate.py not found")
            return False

        old_stdout = sys.stdout
        old_stderr = sys.stderr
        interceptor = OutputInterceptor(old_stdout, log_cb)
        sys.stdout = interceptor
        sys.stderr = interceptor

        try:
            target_path = cls.resolve_workbuddy_dir(edition, custom_dir)
            legacy_migrate._set_workbuddy_dir(target_path)

            if log_cb:
                log_cb("🧩 Repairing and merging Groups...")
                log_cb(f"   Data Directory: {target_path}")
                log_cb(f"   Target Account: {target_uid}\n")

            legacy_migrate.repair_groups(target_uid)
            interceptor.flush()
            if log_cb:
                log_cb("\n✨ Group repair and merge completed!")
            return True
        except Exception as e:
            if log_cb:
                log_cb(f"\n❌ Execution failed: {e}")
            return False
        finally:
            sys.stdout = old_stdout
            sys.stderr = old_stderr

    @classmethod
    def run_session_migration(
        cls,
        from_edition: str,
        to_edition: str,
        session_id: str,
        mode: str = "copy",
        on_conflict: str = "overwrite",
        dry_run: bool = False,
        target_uid: Optional[str] = None,
        log_cb: Optional[Callable[[str], None]] = None,
    ) -> bool:
        """Run single session migration."""
        if not legacy_session:
            if log_cb:
                log_cb("❌ Module migrate_session.py not found")
            return False

        old_stdout = sys.stdout
        old_stderr = sys.stderr
        interceptor = OutputInterceptor(old_stdout, log_cb)
        sys.stdout = interceptor
        sys.stderr = interceptor

        try:
            src_ep = legacy_session.resolve_edition(from_edition)
            dst_ep = legacy_session.resolve_edition(to_edition)

            if log_cb:
                log_cb("🚀 Starting single session migration...")
                log_cb(f"   Source Edition: {src_ep.label} ({src_ep.root})")
                log_cb(f"   Target Edition: {dst_ep.label} ({dst_ep.root})")
                log_cb(f"   Session ID:     {session_id}")
                log_cb(f"   Mode:           {mode} ({'Keep source session' if mode == 'copy' else 'Delete from source'})")
                log_cb(f"   Conflict Action: {on_conflict}\n")

            legacy_session.do_migrate(
                src_ep=src_ep,
                dst_ep=dst_ep,
                sid=session_id,
                mode=mode,
                on_conflict=on_conflict,
                dry_run=dry_run,
                assume_yes=True,
                target_uid=target_uid,
            )
            interceptor.flush()
            if log_cb:
                log_cb("\n✨ Single session migration operation completed!")
            return True
        except Exception as e:
            if log_cb:
                log_cb(f"\n❌ Execution failed: {e}")
            return False
        finally:
            sys.stdout = old_stdout
            sys.stderr = old_stderr

    @classmethod
    def run_rollback(
        cls,
        backup_tag: str,
        kind: str = "account",
        custom_dir: Optional[str] = None,
        log_cb: Optional[Callable[[str], None]] = None,
    ) -> bool:
        """Run rollback to a specific backup tag."""
        old_stdout = sys.stdout
        old_stderr = sys.stderr
        interceptor = OutputInterceptor(old_stdout, log_cb)
        sys.stdout = interceptor
        sys.stderr = interceptor

        try:
            if log_cb:
                log_cb(f"🔙 Starting rollback for backup: {backup_tag}...")

            if kind.startswith("session") and legacy_session:
                bp = legacy_session.load_backup(backup_tag)
                if not bp:
                    if log_cb:
                        log_cb(f"❌ Backup not found: {backup_tag}")
                    return False
                legacy_session.do_rollback(bp, assume_yes=True)
            elif legacy_migrate:
                if custom_dir:
                    legacy_migrate._set_workbuddy_dir(custom_dir)
                legacy_migrate.rollback(backup_tag, skip_confirm=True)
            else:
                if log_cb:
                    log_cb("❌ Module not available for rollback.")
                return False

            interceptor.flush()
            if log_cb:
                log_cb(f"\n✅ Successfully rolled back to backup {backup_tag}!")
            return True
        except Exception as e:
            if log_cb:
                log_cb(f"\n❌ Rollback failed: {e}")
            return False
        finally:
            sys.stdout = old_stdout
            sys.stderr = old_stderr

    @classmethod
    def run_restore_tasks(
        cls,
        edition: str,
        target_session_id: Optional[str] = None,
        custom_dir: Optional[str] = None,
        log_cb: Optional[Callable[[str], None]] = None,
    ) -> bool:
        """Restore historical tasks to a session."""
        if not legacy_migrate:
            return False

        old_stdout = sys.stdout
        old_stderr = sys.stderr
        interceptor = OutputInterceptor(old_stdout, log_cb)
        sys.stdout = interceptor
        sys.stderr = interceptor

        try:
            target_path = cls.resolve_workbuddy_dir(edition, custom_dir)
            legacy_migrate._set_workbuddy_dir(target_path)
            if log_cb:
                log_cb(f"📋 Restoring tasks to Session: {target_session_id or 'all'}...")

            legacy_migrate.restore_tasks(target_session_id=target_session_id, skip_confirm=True)
            interceptor.flush()
            if log_cb:
                log_cb("\n✅ Tasks restoration completed!")
            return True
        except Exception as e:
            if log_cb:
                log_cb(f"\n❌ Tasks restoration failed: {e}")
            return False
        finally:
            sys.stdout = old_stdout
            sys.stderr = old_stderr
