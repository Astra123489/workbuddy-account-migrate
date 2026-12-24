"""Automatic WorkBuddy account router.

The router watches the free-model daily quota of the signed-in account.  When
the configured free model is used up, it picks another saved account that
still has quota, hands the current conversation over to that account, switches
the credentials and restarts WorkBuddy.

Why the session has to be handed over
-------------------------------------
WorkBuddy isolates the left-hand conversation list by ``sessions.user_id`` and
the Groups block by ``spaces.user_id``.  Switching credentials alone therefore
makes the in-progress conversation disappear.  ``handoff_session`` moves the
row (and, when safe, its group) to the target uid *before* the restart so the
conversation is at the top of the list under the new account and can be
continued where it stopped.

Quota source
------------
The only trustworthy exhaustion signal is a real HTTP 429 quota error in the
client's own log (``logs/<date>/*.log``: ``"error_category": "quota"`` with a
``"http_status_code": 429`` for the configured model).  Such an error carries
the reset instant and is matched against the account's
``storage/user-<uid>-*/scoped/*/model-rate-limit-cap`` file.

The monitor reacts to those records as soon as they are written: the log
files are polled every 100 ms with an incremental parser (only new bytes are
read) and a new matching record triggers an immediate check.  The configured
interval is only a safety net for changes that do not produce a new log line
(for example a cap file rewritten after a restart).  Evidence that arrives
while a check is already running is kept for the next tick instead of being
swallowed.

The cap file on its own is *not* used as evidence: the client also rewrites it
from the conversation state when a conversation is opened, so a freshly
activated account inherits the previous account's "used up" timestamp from a
handed-off conversation.  Treating that as exhaustion caused the router to
switch away from perfectly usable accounts.

If a numeric ``remaining`` field ever appears in the client state it is
honoured directly, enabling proactive switching via ``safety_margin``.

Resuming the task
-----------------
The router restarts the client with the edition's ``chat/<id>`` deep link
(``workbuddy-ai://`` for the international client, ``workbuddy://`` for the
domestic one) so the exact conversation that hit the quota error is reopened.
When ``auto_continue`` is enabled the client is also started with a local
debugging port; after the window is ready the router verifies that chat is
open, fills the composer and submits a "continue from where you left off"
message.  Both steps are visible in the router log and can be disabled in the
GUI.

The module is GUI-agnostic and can be driven from the CLI:
``python scripts/auto_router.py --once``.
"""

from __future__ import annotations

import json
import math
import sqlite3
import sys
import threading
import time
from dataclasses import asdict, dataclass, field
from datetime import datetime
from decimal import Decimal, InvalidOperation
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Tuple

# ``gui_app.utils.bridge`` is safe to import without PySide6; it also puts
# ``scripts/`` on sys.path so ``migrate_session`` becomes importable.
from gui_app.utils.bridge import Bridge


PROJECT_ROOT = Path(__file__).resolve().parent.parent.parent
SCRIPTS_DIR = PROJECT_ROOT / "scripts"
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

try:
    import migrate_session as legacy_session
except Exception:  # pragma: no cover - only when scripts/ is unavailable
    legacy_session = None

CONFIG_FILE = PROJECT_ROOT / "auto_router_config.json"
STATE_FILE = PROJECT_ROOT / "auto_router_state.json"
LOG_DIR = PROJECT_ROOT / "auto_router_logs"

# Backward-compatible snapshot of the built-in fallback list.  Runtime code
# resolves the live choices from WorkBuddy's product config via
# ``Bridge.free_model_choices(edition, custom_dir)``.
FREE_MODEL_CHOICES: Dict[str, str] = dict(Bridge.TRACKED_FREE_MODELS)

# A switch is useful, not free: it restarts the client and interrupts the
# current AI turn.  The interval below is only a fallback; real 429 errors are
# picked up within ~0.1 s by the log watcher.
DEFAULT_POLL_SEC = 60
DEFAULT_COOLDOWN_SEC = 300
# 0 disables the optional calendar-day switch cap.  Real 429s plus the
# cooldown already prevent thrashing, and a fixed cap can strand a long task
# even though saved accounts still have quota.
DEFAULT_MAX_SWITCHES_PER_DAY = 0
# The watcher polls this often.  Event detection must beat the client's
# leftover-prompt queue: after a terminal 429 the renderer dispatches the next
# queued prompt about 10 ms after its own error handling, so the monitor has
# only a few hundred milliseconds to notice the 429 and close the client.
WATCH_TICK_SEC = 0.1
CONTINUE_WINDOW_MIN = 20

MODE_FREE_QUOTA = "free_quota"
MODE_CREDIT = "credit"
ROUTER_MODES = (MODE_FREE_QUOTA, MODE_CREDIT)
# Accounts known to hold fewer credits than this are ignored for paid-credit
# routing and for the free → paid fallback.
DEFAULT_MIN_CREDIT_BALANCE = 10.0


def _now_ms() -> float:
    return time.time() * 1000


def _friendly_ts(ms: Optional[float]) -> str:
    if not ms:
        return "-"
    try:
        return datetime.fromtimestamp(ms / 1000).strftime("%Y-%m-%d %H:%M")
    except Exception:
        return str(ms)


@dataclass
class RouterConfig:
    """Persisted router settings (``auto_router_config.json``)."""

    edition: str = "intl"
    custom_dir: str = ""
    model: str = "deepseek-v4.1-flash"
    poll_interval_sec: int = DEFAULT_POLL_SEC
    # Watch the client log for new quota errors and react within ~1 s instead
    # of waiting for the fallback interval.
    instant_trigger: bool = True
    # Switch when the numeric remaining count is <= this value.  With the
    # current client the count is unknown, so switching happens on cap.
    safety_margin: int = 0
    resume_session: bool = True
    restart_app: bool = True
    # Reopen the conversation that hit the quota error after the restart.
    restore_chat: bool = True
    # Send a follow-up message so an interrupted task resumes by itself.
    auto_continue: bool = True
    continue_prompt: str = ""
    debug_port: int = 9333
    dry_run: bool = False
    cooldown_sec: int = DEFAULT_COOLDOWN_SEC
    # Optional safety cap for switches per local calendar day; 0 = unlimited.
    max_switches_per_day: int = DEFAULT_MAX_SWITCHES_PER_DAY
    # Remember whether the monitor was running so a GUI restart resumes it.
    resume_monitor: bool = False
    # Routing trigger: ``free_quota`` (rotate on free quota exhaustion) or
    # ``credit`` (rotate on paid-credit exhaustion).
    mode: str = MODE_FREE_QUOTA
    # Account UIDs allowed to fall back to paid credits after their free quota
    # is exhausted (free_quota mode).
    credit_uids: List[str] = field(default_factory=list)
    # Minimum credit balance an account must have to be used for the paid
    # model. Accounts known to hold fewer credits are skipped.
    min_credit_balance: float = DEFAULT_MIN_CREDIT_BALANCE

    @classmethod
    def from_dict(cls, data: Dict[str, Any]) -> "RouterConfig":
        defaults = cls()
        values: Dict[str, Any] = {}
        for f in cls.__dataclass_fields__:  # type: ignore[attr-defined]
            if f in data:
                values[f] = data[f]
        # Clamp obviously wrong values instead of trusting the file blindly.
        cfg = cls(**{**asdict(defaults), **values})
        cfg.poll_interval_sec = max(10, int(cfg.poll_interval_sec or DEFAULT_POLL_SEC))
        cfg.cooldown_sec = max(0, int(cfg.cooldown_sec or 0))
        cfg.safety_margin = max(0, int(cfg.safety_margin or 0))
        cfg.max_switches_per_day = max(0, int(cfg.max_switches_per_day or 0))
        cfg.debug_port = min(65535, max(1024, int(cfg.debug_port or 9333)))
        if not isinstance(cfg.continue_prompt, str):
            cfg.continue_prompt = ""
        if cfg.edition not in ("intl", "domestic"):
            cfg.edition = "intl"
        choices = Bridge.free_model_choices(cfg.edition, cfg.custom_dir or None)
        if cfg.model not in choices:
            cfg.model = (
                "deepseek-v4.1-flash"
                if "deepseek-v4.1-flash" in choices
                else (next(iter(choices), "deepseek-v4.1-flash"))
            )
        if cfg.mode not in ROUTER_MODES:
            cfg.mode = MODE_FREE_QUOTA
        cleaned_uids: List[str] = []
        raw_uids = cfg.credit_uids if isinstance(cfg.credit_uids, list) else []
        for uid in raw_uids:
            text = str(uid or "").strip()
            if text and text not in cleaned_uids:
                cleaned_uids.append(text)
        cfg.credit_uids = cleaned_uids
        try:
            min_credit = float(cfg.min_credit_balance)
        except (TypeError, ValueError):
            min_credit = DEFAULT_MIN_CREDIT_BALANCE
        if not math.isfinite(min_credit) or min_credit < 0:
            min_credit = DEFAULT_MIN_CREDIT_BALANCE
        cfg.min_credit_balance = min_credit
        return cfg

    def mode_is_credit(self) -> bool:
        return self.mode == MODE_CREDIT

    def uses_credits_for(self, uid: str) -> bool:
        return bool(uid) and uid in self.credit_uids

    def mode_label(self) -> str:
        return "Auto router on credit" if self.mode_is_credit() else "Auto router on free quota"

    @classmethod
    def load(cls, path: Path = CONFIG_FILE) -> "RouterConfig":
        try:
            if path.exists():
                return cls.from_dict(json.loads(path.read_text(encoding="utf-8")))
        except Exception:
            pass
        return cls()

    def save(self, path: Path = CONFIG_FILE) -> None:
        try:
            path.write_text(json.dumps(asdict(self), indent=2, ensure_ascii=False), encoding="utf-8")
        except Exception:
            pass



def resolve_edition_paths(edition: str, custom_dir: str = ""):
    """Return the ``migrate_session.EditionPaths`` for an edition / custom dir."""
    if legacy_session is None:
        return None
    ep = legacy_session.resolve_edition(edition)
    if custom_dir and Path(custom_dir).exists():
        from dataclasses import replace

        root = Path(custom_dir).resolve()
        ep = replace(
            ep,
            root=root,
            db=root / "workbuddy.db",
            memory_dir=root / "memory",
            connectors_dir=root / "connectors",
            tasks_dir=root / "tasks",
            projects_dir=root / "projects",
            sessions_dir=root / "sessions",
            backup_dir=root / "migrate_backups",
            account_snapshot=root / "storage" / "skeleton" / "account-snapshot.json",
        )
    return ep


def select_session_for_handoff(
    uid: str,
    edition: str = "intl",
    custom_dir: str = "",
) -> Optional[Dict[str, Any]]:
    """Pick the conversation that should follow the account switch.

    Prefer the most recent *titled* conversation: the newest untitled rows are
    usually hidden/placeholder sessions, while the user's real task has a
    title.  Fall back to the newest row if no titled session exists.
    """
    ep = resolve_edition_paths(edition, custom_dir)
    if ep is None or not ep.db.exists() or not uid:
        return None
    try:
        conn = sqlite3.connect(f"{ep.db.as_uri()}?mode=ro", uri=True)
        conn.row_factory = sqlite3.Row
        row = conn.execute(
            """
            SELECT id,
                   COALESCE(custom_title, title, '') AS title,
                   COALESCE(last_activity_at, updated_at, created_at, 0) AS ts
            FROM sessions
            WHERE user_id = ?
              AND (deleted_at IS NULL OR deleted_at < 0)
            ORDER BY CASE WHEN TRIM(COALESCE(custom_title, title, '')) = '' THEN 1 ELSE 0 END,
                     COALESCE(last_activity_at, updated_at, created_at, 0) DESC
            LIMIT 1
            """,
            (uid,),
        ).fetchone()
        conn.close()
        return dict(row) if row else None
    except Exception:
        return None


def fetch_session(
    session_id: str,
    uid: str = "",
    edition: str = "intl",
    custom_dir: str = "",
) -> Optional[Dict[str, Any]]:
    """Return one conversation row (id, title, timestamp) if it still exists."""
    ep = resolve_edition_paths(edition, custom_dir)
    if ep is None or not ep.db.exists() or not session_id:
        return None
    try:
        conn = sqlite3.connect(f"{ep.db.as_uri()}?mode=ro", uri=True)
        conn.row_factory = sqlite3.Row
        sql = (
            "SELECT id, user_id, "
            "       COALESCE(custom_title, title, '') AS title, "
            "       COALESCE(last_activity_at, updated_at, created_at, 0) AS ts "
            "FROM sessions WHERE id = ? AND (deleted_at IS NULL OR deleted_at < 0)"
        )
        params: Tuple[Any, ...] = (session_id,)
        if uid:
            sql += " AND user_id = ?"
            params = (session_id, uid)
        row = conn.execute(sql, params).fetchone()
        conn.close()
        return dict(row) if row else None
    except Exception:
        return None


def build_launch_plan(
    config: "RouterConfig",
    session_id: str,
    interrupted_session_id: str = "",
    recently_active: bool = True,
) -> Tuple[List[str], Dict[str, str], bool]:
    """Return ``(args, env, auto_continue)`` for the client restart.

    ``args`` carries the deep link that reopens the exact conversation and
    ``env`` enables the local debugging port used for the continue message.
    Keeping this pure makes the restart behaviour easy to test.
    """
    from gui_app.utils import client_control

    args: List[str] = []
    env: Dict[str, str] = {}
    if session_id and config.restore_chat:
        args.append(client_control.chat_deep_link(session_id, config.edition))
    same_conversation = (
        not interrupted_session_id or interrupted_session_id == session_id
    )
    continue_ok = bool(
        session_id
        and config.restore_chat
        and config.auto_continue
        and same_conversation
        and recently_active
    )
    if continue_ok:
        env.update(client_control.debug_env(config.debug_port))
    return args, env, continue_ok


def handoff_session(
    session_id: str,
    target_uid: str,
    edition: str = "intl",
    custom_dir: str = "",
    log: Optional[Callable[[str], None]] = None,
) -> Tuple[bool, str]:
    """Move one conversation (and safely its group) to ``target_uid``.

    WorkBuddy must be closed.  A normal single-session backup is written first
    so the change can be rolled back with ``migrate_session.py --rollback``.
    """
    def _log(msg: str) -> None:
        if log:
            try:
                log(msg)
            except Exception:
                pass

    if legacy_session is None:
        return False, "migrate_session module is unavailable."

    ep = resolve_edition_paths(edition, custom_dir)
    if ep is None or not ep.db.exists():
        return False, f"WorkBuddy database not found: {getattr(ep, 'db', '-')}"

    row = legacy_session.fetch_session_row(ep, session_id)
    if not row:
        return False, f"Session {session_id} not found."

    sid = row.get("id", session_id)
    old_uid = row.get("user_id") or ""
    if old_uid == target_uid:
        return True, f"Session {sid[:8]}… already belongs to the target account."

    try:
        bp = legacy_session.create_backup(ep, ep, row, None, sid, "intra", ep.backup_dir)
        meta_file = bp / "meta.json"
        meta = json.loads(meta_file.read_text(encoding="utf-8"))
        meta["kind"] = "session_intra"
        meta["source_user_id"] = old_uid
        meta["target_user_id"] = target_uid
        meta_file.write_text(json.dumps(meta, ensure_ascii=False, indent=2), encoding="utf-8")
    except Exception as e:
        return False, f"Failed to back up session {sid[:8]}…: {e}"

    conn = None
    try:
        conn = legacy_session.connect_rw(ep.db)
        conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")

        space_id = row.get("space_id")
        new_space_id = space_id
        space_moved = False
        space_owner_before = old_uid
        if space_id:
            # A group shared with sessions that stay on the old account must
            # not be stolen; ungroup the moved session instead.
            owner_row = conn.execute(
                "SELECT user_id FROM spaces WHERE id = ?", (space_id,)
            ).fetchone()
            if owner_row:
                space_owner_before = owner_row[0]
            remaining = conn.execute(
                """
                SELECT COUNT(*) FROM sessions
                WHERE space_id = ? AND user_id = ? AND id <> ?
                  AND (deleted_at IS NULL OR deleted_at < 0)
                """,
                (space_id, old_uid, sid),
            ).fetchone()[0]
            if remaining == 0:
                conn.execute(
                    "UPDATE spaces SET user_id = ? WHERE id = ? AND user_id = ?",
                    (target_uid, space_id, old_uid),
                )
                space_moved = True
            else:
                new_space_id = None
                _log(f"Group {space_id[:8]}… is shared; leaving session ungrouped.")

        conn.execute(
            "UPDATE sessions SET user_id = ?, space_id = ? WHERE id = ?",
            (target_uid, new_space_id, sid),
        )
        conn.commit()
        conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        verified = conn.execute(
            "SELECT COUNT(*) FROM sessions WHERE id = ? AND user_id = ?",
            (sid, target_uid),
        ).fetchone()[0]
    except Exception as e:
        return False, f"Failed to hand off session {sid[:8]}…: {e}"
    finally:
        if conn is not None:
            conn.close()

    if verified != 1:
        return False, f"Handoff verification failed for session {sid[:8]}…."

    # Record group ownership so ``--rollback`` can put the conversation (and,
    # when it was moved, the group) back exactly where it was.
    if space_id:
        try:
            meta = json.loads(meta_file.read_text(encoding="utf-8"))
            meta["space_handoff"] = {
                "space_id": space_id,
                "space_owner_before": space_owner_before,
                "space_owner_after": target_uid if space_moved else space_owner_before,
                "space_moved": space_moved,
                "session_space_id_before": space_id,
                "session_space_id_after": new_space_id,
            }
            meta_file.write_text(
                json.dumps(meta, ensure_ascii=False, indent=2), encoding="utf-8"
            )
        except Exception as e:
            _log(f"⚠️ Could not record group info in backup: {e}")

    _log(f"Handoff {sid[:8]}… → {target_uid[:8]}… (backup {bp.name}).")
    return True, f"Handed off session {sid[:8]}… and backed it up to {bp.name}."


@dataclass
class RouterState:
    """Small runtime state kept outside the config (cooldowns, history)."""

    last_switch: Dict[str, float] = field(default_factory=dict)
    history: List[Dict[str, Any]] = field(default_factory=list)
    # UID -> epoch seconds when its conversation was moved to paid credits.
    using_credit: Dict[str, float] = field(default_factory=dict)
    # UID -> epoch seconds when its paid credits were reported exhausted.
    credit_exhausted: Dict[str, float] = field(default_factory=dict)
    # UID -> epoch seconds when its conversation was moved back to the free
    # model because no saved account had enough credits left.
    using_free: Dict[str, float] = field(default_factory=dict)

    @classmethod
    def load(cls, path: Path = STATE_FILE) -> "RouterState":
        try:
            if path.exists():
                data = json.loads(path.read_text(encoding="utf-8"))
                using_credit: Dict[str, float] = {}
                for k, v in (data.get("using_credit") or {}).items():
                    try:
                        ts = float(v)
                    except (TypeError, ValueError):
                        continue
                    if ts > 0:
                        using_credit[str(k)] = ts
                credit_exhausted: Dict[str, float] = {}
                for k, v in (data.get("credit_exhausted") or {}).items():
                    try:
                        ts = float(v)
                    except (TypeError, ValueError):
                        continue
                    if ts > 0:
                        credit_exhausted[str(k)] = ts
                using_free: Dict[str, float] = {}
                for k, v in (data.get("using_free") or {}).items():
                    try:
                        ts = float(v)
                    except (TypeError, ValueError):
                        continue
                    if ts > 0:
                        using_free[str(k)] = ts
                return cls(
                    last_switch={str(k): float(v) for k, v in (data.get("last_switch") or {}).items()},
                    history=list(data.get("history") or []),
                    using_credit=using_credit,
                    credit_exhausted=credit_exhausted,
                    using_free=using_free,
                )
        except Exception:
            pass
        return cls()

    def save(self, path: Path = STATE_FILE) -> None:
        try:
            path.write_text(
                json.dumps({
                    "last_switch": self.last_switch,
                    "history": self.history[-200:],
                    "using_credit": self.using_credit,
                    "credit_exhausted": self.credit_exhausted,
                    "using_free": self.using_free,
                }, indent=2, ensure_ascii=False),
                encoding="utf-8",
            )
        except Exception:
            pass

    def switch_count_today(self, now: Optional[float] = None) -> int:
        """Number of switches since local midnight (a real daily count)."""
        now = now or time.time()
        midnight = datetime.fromtimestamp(now).replace(
            hour=0, minute=0, second=0, microsecond=0
        ).timestamp()
        return sum(
            1 for item in self.history
            if item.get("to") and float(item.get("ts", 0)) >= midnight
        )

    def switch_count_last_day(self, now: Optional[float] = None) -> int:
        """Backward-compatible alias for :meth:`switch_count_today`."""
        return self.switch_count_today(now)


class AccountRouter:
    """Quota watcher and account switcher."""

    # How long one router instance reuses a live credit-balance snapshot.
    CREDIT_BALANCE_TTL_SEC = 45.0

    def __init__(
        self,
        config: Optional[RouterConfig] = None,
        log_cb: Optional[Callable[[str], None]] = None,
    ) -> None:
        self.config = config or RouterConfig.load()
        self.log_cb = log_cb
        self.state = RouterState.load()
        self._stop_event = threading.Event()
        self._thread: Optional[threading.Thread] = None
        self._lock = threading.Lock()
        self._run_lock = threading.Lock()
        self._continue_thread: Optional[threading.Thread] = None
        self._last_events: List[Dict[str, Any]] = []
        self._last_credit_events: List[Dict[str, Any]] = []
        self._last_activation_ms: float = 0.0
        self._credit_provider: Optional[
            Callable[[Dict[str, Dict[str, Any]]], List[Dict[str, Any]]]
        ] = None
        self._credit_cache: Optional[Tuple[float, Dict[str, Dict[str, Any]]]] = None

    # ------------------------------------------------------------------ logging
    def log(self, message: str) -> None:
        line = f"[{datetime.now().strftime('%Y-%m-%d %H:%M:%S')}] {message}"
        if self.log_cb:
            try:
                self.log_cb(line)
            except Exception:
                pass
        try:
            LOG_DIR.mkdir(parents=True, exist_ok=True)
            with open(LOG_DIR / f"{datetime.now().strftime('%Y-%m-%d')}.log", "a", encoding="utf-8") as f:
                f.write(line + "\n")
        except Exception:
            pass

    # ------------------------------------------------------------------ queries
    def current_account(self) -> Tuple[str, str]:
        """Return ``(uid, nickname)`` from the client's account snapshot."""
        workbuddy_dir = Bridge.resolve_workbuddy_dir(self.config.edition, self.config.custom_dir or None)
        snap = workbuddy_dir / "storage" / "skeleton" / "account-snapshot.json"
        try:
            primary = json.loads(snap.read_text(encoding="utf-8")).get("primary") or {}
            return primary.get("uid", "") or "", primary.get("nickname", "") or ""
        except Exception:
            return "", ""

    def _account_activation_ms(self) -> float:
        """Best-effort epoch-ms when the signed-in account became active.

        ``account-snapshot.json`` is written both by this app and by the client
        on login, and ``last_switch`` records router-driven switches.  Taking
        the newest value means a 429 that happened under the previous account
        is never attributed to the new one.
        """
        candidates: List[float] = []
        workbuddy_dir = Bridge.resolve_workbuddy_dir(
            self.config.edition, self.config.custom_dir or None
        )
        try:
            candidates.append(
                (workbuddy_dir / "storage" / "skeleton" / "account-snapshot.json")
                .stat().st_mtime * 1000
            )
        except OSError:
            pass
        current_uid, _ = self.current_account()
        last_switch = self.state.last_switch.get(current_uid, 0)
        if last_switch:
            candidates.append(float(last_switch) * 1000)
        return max(candidates) if candidates else 0.0

    def _apply_live_quota_error(
        self,
        quota: Dict[str, Any],
        events: List[Dict[str, Any]],
        now_ms: float,
        activation_ms: float,
    ) -> None:
        """Mark the active account exhausted if it hit a 429 after activation."""
        state = (quota.get("models") or {}).get(self.config.model) or {}
        if not state:
            return
        event = self._latest_live_event(events, now_ms, activation_ms)
        if not event:
            return
        reset_at = event.get("reset_at")
        if reset_at is not None and reset_at <= now_ms:
            return  # the quota window already rolled over
        # A fresh 429 overrides any earlier evidence (including a stale cap
        # inherited from a handed-off conversation) so it cannot be demoted.
        state["is_capped"] = True
        state["status"] = "exhausted"
        state["evidence"] = "live-quota-error"
        state["evidence_ts_ms"] = event.get("ts_ms")
        state["reset_at"] = reset_at
        state["reset_friendly"] = Bridge.friendly_reset(reset_at)
        state["reset_dt_str"] = (
            datetime.fromtimestamp(reset_at / 1000).strftime("%Y-%m-%d %H:%M:%S")
            if reset_at else None
        )
        state["status_str"] = (
            f"🔴 Exhausted (resets {state['reset_friendly']})"
            if state.get("reset_friendly") else "🔴 Exhausted"
        )

    @staticmethod
    def _latest_live_event(
        events: List[Dict[str, Any]],
        now_ms: float,
        activation_ms: float,
    ) -> Optional[Dict[str, Any]]:
        """Newest 429 that happened under the current account and window."""
        floor = max(activation_ms, now_ms - 15 * 60 * 1000)
        live = [event for event in events if (event.get("ts_ms") or 0) >= floor]
        return live[-1] if live else None

    def _apply_live_credit_error(
        self,
        quota: Dict[str, Any],
        credit_events: List[Dict[str, Any]],
        now_ms: float,
        activation_ms: float,
    ) -> None:
        """Mark the active account credit-exhausted after a paid-model 429."""
        uid = quota.get("uid", "")
        using_ms = float(self.state.using_credit.get(uid, 0) or 0) * 1000
        floor = max(activation_ms, using_ms)
        event = self._latest_live_event(credit_events, now_ms, floor)
        if event and event.get("kind") == Bridge.QUOTA_KIND_CREDIT:
            quota["credit_exhausted"] = True
            quota["credit_evidence_ts_ms"] = event.get("ts_ms")

    def _latest_live_credit_event(self, now_ms: float) -> Optional[Dict[str, Any]]:
        uid, _ = self.current_account()
        using_ms = float(self.state.using_credit.get(uid, 0) or 0) * 1000
        floor = max(self._last_activation_ms, using_ms)
        event = self._latest_live_event(self._last_credit_events, now_ms, floor)
        if event and event.get("kind") == Bridge.QUOTA_KIND_CREDIT:
            return event
        return None

    # ------------------------------------------------------- live credit balance
    def invalidate_credit_cache(self) -> None:
        """Drop the cached balance snapshot so the next decision refetches it."""
        self._credit_cache = None

    @staticmethod
    def _balance_value(result: Optional[Dict[str, Any]]) -> Optional[Decimal]:
        if not result or not result.get("balance_ok"):
            return None
        text = str(result.get("balance") or "").strip()
        if not text:
            return None
        try:
            return Decimal(text)
        except (InvalidOperation, ValueError):
            return None

    @classmethod
    def _balance_is_zero(cls, result: Optional[Dict[str, Any]]) -> bool:
        value = cls._balance_value(result)
        return value is not None and value <= 0

    @classmethod
    def _balance_is_positive(cls, result: Optional[Dict[str, Any]]) -> bool:
        value = cls._balance_value(result)
        return value is not None and value > 0

    @classmethod
    def _balance_below_minimum(
        cls, result: Optional[Dict[str, Any]], minimum: float
    ) -> bool:
        """True when the account is known to hold fewer than ``minimum`` credits.

        Unknown balances (failed lookups) are never treated as low.
        """
        value = cls._balance_value(result)
        if value is None:
            return False
        return value <= 0 or value < Decimal(str(minimum))

    @staticmethod
    def _format_credit_threshold(value: float) -> str:
        try:
            number = float(value)
        except (TypeError, ValueError):
            number = DEFAULT_MIN_CREDIT_BALANCE
        return str(int(number)) if number == int(number) else f"{number:g}"

    def _live_credit_balances(self) -> Dict[str, Dict[str, Any]]:
        """Fetch (and briefly cache) live credit balances keyed by uid.

        Failed lookups stay out of the result so an unreachable billing API is
        never mistaken for a zero balance.
        """
        now = time.time()
        cached = self._credit_cache
        if cached and now - cached[0] < self.CREDIT_BALANCE_TTL_SEC:
            return dict(cached[1])
        results: List[Dict[str, Any]] = []
        try:
            if self._credit_provider is not None:
                saved = Bridge.get_saved_accounts(
                    self.config.edition, self.config.custom_dir or None
                )
                results = self._credit_provider(saved) or []
            else:
                saved = Bridge.get_saved_accounts(
                    self.config.edition, self.config.custom_dir or None
                )
                if saved:
                    from gui_app.utils.credits import CreditsClient

                    results = CreditsClient(
                        edition=self.config.edition,
                        custom_dir=self.config.custom_dir or None,
                    ).fetch_balances(saved)
        except Exception:
            results = []
        mapping = {
            str(item.get("uid") or ""): item
            for item in results
            if item.get("uid")
        }
        self._credit_cache = (now, mapping)
        return dict(mapping)

    def _drop_inherited_caps(self, accounts: List[Dict[str, Any]], model: str) -> None:
        """Ignore caps that were copied in by a handed-off conversation.

        When an account opens a conversation that was handed over, the client
        rewrites that account's cap file with the *previous* account's reset
        instant.  Reset instants are shared by every account in the same
        rate-limit window, so the reset instant does not identify an account
        and two genuinely exhausted accounts can have the same one.

        The reliable distinction is the ordering around activation: an
        inherited cap is written after the account became active and points at
        its matched 429 from before that activation.  A genuine cap was
        written for a 429 that happened after the account became active (or
        was already on disk before a later activation and is left untouched).
        """
        for acc in accounts:
            state = self._model_state(acc, model)
            if state.get("evidence") != "quota-error":
                continue
            event_ts = state.get("evidence_ts_ms")
            cap_ms = state.get("cap_mtime_ms") or 0
            last_switch = self.state.last_switch.get(acc.get("uid", ""), 0)
            if not event_ts or not cap_ms or not last_switch:
                continue
            activation_ms = float(last_switch) * 1000
            if event_ts < activation_ms <= cap_ms:
                state["is_capped"] = False
                state["status"] = "available"
                state["status_str"] = "🟢 Available"
                state["evidence"] = "inherited-cap"
                state["reset_friendly"] = None
                state["reset_dt_str"] = None

    def accounts(self) -> List[Dict[str, Any]]:
        """Saved accounts with their current quota snapshot."""
        saved = Bridge.get_saved_accounts(self.config.edition, self.config.custom_dir or None)
        labels = Bridge.get_account_labels(self.config.edition, self.config.custom_dir or None)
        current_uid, _ = self.current_account()
        events = Bridge.get_quota_events(
            self.config.model, self.config.edition, self.config.custom_dir or None
        )
        credit_events = Bridge.get_credit_events(
            self.config.model, self.config.edition, self.config.custom_dir or None
        )
        now_ms = time.time() * 1000
        activation_ms = self._account_activation_ms()
        self._last_events = events
        self._last_credit_events = credit_events
        self._last_activation_ms = activation_ms

        result: List[Dict[str, Any]] = []
        model_events = {self.config.model: events}
        for uid, info in saved.items():
            quota = Bridge.get_account_quota(
                uid,
                self.config.edition,
                self.config.custom_dir or None,
                model_events=model_events,
            )
            if uid == current_uid:
                self._apply_live_quota_error(quota, events, now_ms, activation_ms)
                self._apply_live_credit_error(
                    quota, credit_events, now_ms, activation_ms
                )
            result.append({
                "uid": uid,
                "email": info.get("email") or labels.get(uid, uid),
                "mtime": info.get("mtime", 0),
                "is_current": uid == current_uid,
                "quota": quota,
            })
        self._drop_inherited_caps(result, self.config.model)
        return result

    def _model_state(self, account: Dict[str, Any], model: Optional[str] = None) -> Dict[str, Any]:
        model = model or self.config.model
        return (account.get("quota", {}).get("models") or {}).get(model, {})

    def _cooldown_ok(self, uid: str) -> bool:
        last = self.state.last_switch.get(uid, 0)
        return (time.time() - last) >= max(0, self.config.cooldown_sec)

    # ---------------------------------------------------------------- decisions
    def evaluate(self) -> Dict[str, Any]:
        """Decide what to do next without changing accounts or conversations."""
        model = self.config.model
        edition = self.config.edition
        custom = self.config.custom_dir or None
        model_name = Bridge.model_display_name(model, edition, custom)
        paid_id = Bridge.paid_model_id(model, edition, custom)
        paid_name = (
            Bridge.model_display_name(paid_id, edition, custom) if paid_id else None
        )
        credit_mode = self.config.mode_is_credit()
        min_credit = float(
            getattr(self.config, "min_credit_balance", DEFAULT_MIN_CREDIT_BALANCE)
        )
        min_credit_text = self._format_credit_threshold(min_credit)
        current_uid, current_nick = self.current_account()
        accounts = self.accounts()
        now_ms = time.time() * 1000
        current = next((a for a in accounts if a["uid"] == current_uid), None)
        current_state = self._model_state(current, model) if current else {}

        capped = bool(current_state.get("is_capped"))
        remaining = current_state.get("remaining")
        safety = max(0, self.config.safety_margin)
        free_needs_switch = capped or (
            remaining is not None and remaining <= safety
        )
        current_credit_exhausted = bool(
            (current or {}).get("quota", {}).get("credit_exhausted")
        )

        # In free-quota routing a credit fallback is only meaningful while the
        # free quota is still exhausted; once it resets, allow a future
        # fallback.  In credit routing the mark means the account runs the
        # paid model, so keep it until the balance recovers or another account
        # takes over.
        if (
            not credit_mode
            and current_uid in self.state.using_credit
            and not free_needs_switch
        ):
            self.state.using_credit.pop(current_uid, None)
            self.state.save()
        using_credit = current_uid in self.state.using_credit

        # Other accounts that still have free quota (cheap: cap files only).
        free_candidates: List[Dict[str, Any]] = []
        free_skipped: List[str] = []
        for acc in accounts:
            if acc["uid"] == current_uid:
                continue
            state = self._model_state(acc, model)
            rem = state.get("remaining")
            if state.get("is_capped"):
                free_skipped.append(f"{acc['email']} (used up)")
                continue
            if rem is not None and rem <= safety:
                free_skipped.append(f"{acc['email']} (only {rem} left)")
                continue
            if not self._cooldown_ok(acc["uid"]):
                free_skipped.append(f"{acc['email']} (cooldown)")
                continue
            free_candidates.append(acc)

        # Live credit balances are consulted only when credits decide the
        # outcome: credit routing, an active paid-credit fallback, an opted-in
        # fallback, a free quota that is exhausted on every account, or a
        # credit-exhausted 429 on the tracked model.
        wants_credit_balance = bool(
            credit_mode
            or using_credit
            or (
                paid_id
                and (
                    current_credit_exhausted
                    or (
                        free_needs_switch
                        and (
                            self.config.uses_credits_for(current_uid)
                            or not free_candidates
                        )
                    )
                )
            )
        )
        live_balances: Dict[str, Dict[str, Any]] = {}
        if wants_credit_balance and current_uid:
            live_balances = self._live_credit_balances()
        # Credits that came back (for example from a daily check-in) clear a
        # stale exhaustion mark so the account can be chosen again.
        marks_changed = False
        for uid, result in live_balances.items():
            if uid in self.state.credit_exhausted and self._balance_is_positive(result):
                self.state.credit_exhausted.pop(uid, None)
                marks_changed = True
        if marks_changed:
            self.state.save()
        live_zero = {
            uid for uid, result in live_balances.items()
            if self._balance_is_zero(result)
        }
        # Accounts known to hold fewer than ``min_credit`` credits.
        below_min = {
            uid for uid, result in live_balances.items()
            if self._balance_below_minimum(result, min_credit)
        }
        current_balance_zero = current_uid in live_zero
        current_below_min = current_uid in below_min
        # Exact live balance of the current account when it is known to be
        # below the usable minimum (used in the decision reason).
        current_balance_text: Optional[str] = None
        if current_uid in live_balances and self._balance_below_minimum(
            live_balances[current_uid], min_credit
        ):
            current_balance_text = str(
                live_balances[current_uid].get("balance") or ""
            ).strip()
        credit_marked = current_uid in self.state.credit_exhausted

        # An account holding fewer credits than the configured minimum is not
        # usable for the paid model, exactly like one that hit a credit 429.
        credit_exhausted = bool(
            current_credit_exhausted
            or current_below_min
            or (credit_mode and credit_marked)
            or (using_credit and credit_marked and free_needs_switch)
        )
        if (
            credit_exhausted
            and current_uid
            and current_uid not in self.state.credit_exhausted
        ):
            self.state.credit_exhausted[current_uid] = time.time()
            self.state.save()

        # "Moved back to free" only lasts while credits are still exhausted.
        if current_uid in self.state.using_free and not credit_exhausted:
            self.state.using_free.pop(current_uid, None)
            self.state.save()
        using_free = current_uid in self.state.using_free

        current_email = (
            ((current or {}).get("email") or "") or current_nick
        )

        # Other accounts that can run the paid model: not marked exhausted, no
        # live credit-exhaustion evidence and not known to hold fewer than
        # ``min_credit`` credits.
        credit_candidates: List[Dict[str, Any]] = []
        credit_skipped: List[str] = []
        for acc in accounts:
            if acc["uid"] == current_uid:
                continue
            if (
                acc["uid"] in self.state.credit_exhausted
                or acc.get("quota", {}).get("credit_exhausted")
                or acc["uid"] in live_zero
            ):
                credit_skipped.append(f"{acc['email']} (credits exhausted)")
                continue
            if acc["uid"] in below_min:
                credit_skipped.append(
                    f"{acc['email']} (fewer than {min_credit_text} credits)"
                )
                continue
            if not self._cooldown_ok(acc["uid"]):
                credit_skipped.append(f"{acc['email']} (cooldown)")
                continue
            credit_candidates.append(acc)

        base: Dict[str, Any] = {
            "model": model,
            "model_name": model_name,
            "mode": self.config.mode,
            "mode_label": self.config.mode_label(),
            "paid_model": paid_id,
            "paid_model_name": paid_name,
            "current_uid": current_uid,
            "current_email": current_email,
            "current_quota": current_state,
            "credit_exhausted": credit_exhausted,
            "credit_balance_zero": current_balance_zero,
            "min_credit_balance": min_credit,
            "using_credit": using_credit,
            "using_free": using_free,
            "candidates": [],
        }

        if not current_uid:
            return {**base, "action": "stay", "reason": "No signed-in account detected."}
        if not current:
            return {**base, "action": "stay", "reason": "Current account is not in saved_accounts."}

        def _exhausted_reason(pname: str) -> str:
            if not current_credit_exhausted and not credit_marked and current_balance_text:
                return (
                    f"Credits exhausted for {pname} on {current_email} "
                    f"(balance {current_balance_text}, minimum {min_credit_text})."
                )
            return f"Credits exhausted for {pname} on {current_email}."

        credit_trigger_event: Optional[Dict[str, Any]] = None
        trigger = "free_quota"
        reason = ""
        target_model_id = model
        target_model_name = model_name
        credit_target = False
        candidates: List[Dict[str, Any]] = []
        skipped: List[str] = []

        if credit_mode:
            if not paid_id:
                return {
                    **base,
                    "action": "stay",
                    "reason": (
                        f"No paid credit model is mapped for {model_name}; "
                        "credit routing is unavailable."
                    ),
                }
            pname = paid_name or Bridge.model_display_name(paid_id, edition, custom)
            if not credit_exhausted:
                who = current_email or "the current account"
                return {
                    **base,
                    "action": "stay",
                    "reason": f"No credit exhaustion reported for {pname} on {who}.",
                }
            if using_free and not free_needs_switch:
                return {
                    **base,
                    "action": "stay",
                    "reason": (
                        f"Paid credits are exhausted; {current_email} is already "
                        f"using {model_name} free quota."
                    ),
                }
            if credit_candidates:
                trigger = "credit"
                reason = _exhausted_reason(pname)
                target_model_id = paid_id
                target_model_name = pname
                credit_target = True
                candidates = credit_candidates
                skipped = credit_skipped
                credit_trigger_event = self._latest_live_credit_event(now_ms)
            else:
                # Every account is short of credits: move back to the free
                # model when its free quota is available.
                no_credit = f"No saved account has at least {min_credit_text} credits"
                if not free_needs_switch:
                    interrupted_id = self._interrupted_session_id(now_ms, prefer_credit=True)
                    session = self._pick_session_to_move(current_uid, interrupted_id)
                    if session is not None:
                        base.update({
                            "action": "use_free",
                            "trigger": "credit",
                            "reason": (
                                f"{no_credit}; moving this conversation back to "
                                f"{model_name} free quota on {current_email}."
                            ),
                            "target_uid": current_uid,
                            "target_email": current_email,
                            "target_model": model,
                            "target_model_name": model_name,
                            "session": session,
                            "interrupted_session_id": interrupted_id,
                            "skipped": credit_skipped,
                            "credit_target": False,
                        })
                        return base
                if free_candidates:
                    trigger = "credit"
                    reason = (
                        f"{no_credit}; switching to {model_name} free quota "
                        "on another account."
                    )
                    target_model_id = model
                    target_model_name = model_name
                    credit_target = False
                    candidates = free_candidates
                    skipped = credit_skipped + free_skipped
                    credit_trigger_event = self._latest_live_credit_event(now_ms)
                else:
                    return {
                        **base,
                        "action": "none",
                        "trigger": "credit",
                        "reason": (
                            f"{no_credit} and no saved account has "
                            f"{model_name} free quota left."
                        ),
                        "skipped": credit_skipped,
                    }
        else:
            # In free-quota routing the client can still be refused for the
            # tracked model when it falls back to paid credits and the
            # account's balance is empty: the log then carries a
            # ``quota_balance_exhausted`` 429 instead of a free-quota error.
            # Treat that as an exhausted account too, so the router rotates.
            credit_blocked = (not using_credit) and current_credit_exhausted
            if not free_needs_switch and not credit_blocked:
                if remaining is not None:
                    reason = f"{model_name} still has {remaining} request(s) left."
                else:
                    who = current_email or "the current account"
                    reason = f"No quota error reported for {model_name} on {who}."
                return {**base, "action": "stay", "reason": reason}

            if using_credit:
                if credit_exhausted:
                    pname = paid_name or "the paid model"
                    credit_reason = _exhausted_reason(pname)
                    if credit_candidates:
                        trigger = "credit"
                        reason = credit_reason
                        target_model_id = paid_id or model
                        target_model_name = paid_name or model_name
                        credit_target = True
                        candidates = credit_candidates
                        skipped = credit_skipped
                        credit_trigger_event = self._latest_live_credit_event(now_ms)
                    elif free_candidates:
                        trigger = "credit"
                        reason = (
                            f"{credit_reason} No saved account has at least "
                            f"{min_credit_text} credits; switching to {model_name} "
                            "free quota on another account."
                        )
                        target_model_id = model
                        target_model_name = model_name
                        credit_target = False
                        candidates = free_candidates
                        skipped = credit_skipped + free_skipped
                        credit_trigger_event = self._latest_live_credit_event(now_ms)
                    else:
                        return {
                            **base,
                            "action": "none",
                            "trigger": "credit",
                            "reason": (
                                f"{credit_reason} No saved account has at least "
                                f"{min_credit_text} credits or {model_name} free quota left."
                            ),
                            "skipped": credit_skipped,
                        }
                else:
                    pname = paid_name or "paid credits"
                    return {
                        **base,
                        "action": "stay",
                        "reason": (
                            f"Free quota is exhausted, but {current_email} is already "
                            f"using {pname}."
                        ),
                    }
            else:
                # Per-account opt-in: keep the login and use credits early,
                # unless the account is known to hold too few credits.
                fallback_name = ""
                low_credit_fallback = False
                if (
                    self.config.uses_credits_for(current_uid)
                    and paid_id
                    and not credit_marked
                    and not current_credit_exhausted
                ):
                    if current_below_min:
                        low_credit_fallback = True
                    else:
                        pname = paid_name or Bridge.model_display_name(paid_id, edition, custom)
                        fallback_name = pname
                        interrupted_id = self._interrupted_session_id(now_ms, prefer_credit=False)
                        session = self._pick_session_to_move(current_uid, interrupted_id)
                        if session is not None:
                            base.update({
                                "action": "use_credit",
                                "trigger": "free_quota",
                                "reason": (
                                    f"{model_name} free quota is exhausted on {current_email}; "
                                    f"switching this conversation to {pname} using credits."
                                ),
                                "target_uid": current_uid,
                                "target_email": current_email,
                                "target_model": paid_id,
                                "target_model_name": pname,
                                "session": session,
                                "interrupted_session_id": interrupted_id,
                                "skipped": [],
                                "credit_target": True,
                            })
                            return base

                if free_candidates:
                    trigger = "free_quota"
                    if low_credit_fallback:
                        pname = paid_name or "paid credits"
                        reason = (
                            f"{model_name} free quota is exhausted on {current_email}; "
                            f"{pname} has fewer than {min_credit_text} credits, rotating accounts."
                        )
                    elif fallback_name:
                        reason = (
                            f"{model_name} free quota is exhausted on {current_email}; "
                            f"no conversation was found to switch to {fallback_name}, rotating accounts."
                        )
                    elif credit_blocked:
                        reason = (
                            f"{model_name} was refused on {current_email} because its "
                            "paid credits are exhausted; rotating accounts."
                        )
                    elif capped:
                        reason = f"{model_name} reported a quota error on {current_email}"
                        reset = current_state.get("reset_friendly")
                        reason += f" (resets {reset})." if reset else "."
                    else:
                        reason = f"{model_name} has only {remaining} request(s) left."
                    target_model_id = model
                    target_model_name = model_name
                    credit_target = False
                    candidates = free_candidates
                    skipped = free_skipped
                    credit_trigger_event = None
                else:
                    # Every saved account's free quota is exhausted: fall back
                    # to paid credits on an account with enough credits.
                    if not paid_id:
                        return {
                            **base,
                            "action": "none",
                            "reason": (
                                f"{model_name} free quota is exhausted on every saved "
                                "account and no paid credit model is mapped."
                            ),
                            "skipped": free_skipped,
                        }
                    pname = paid_name or Bridge.model_display_name(paid_id, edition, custom)
                    current_can_pay = (
                        not credit_marked
                        and not current_credit_exhausted
                        and not current_below_min
                    )
                    if current_can_pay:
                        interrupted_id = self._interrupted_session_id(now_ms, prefer_credit=False)
                        session = self._pick_session_to_move(current_uid, interrupted_id)
                        if session is not None:
                            base.update({
                                "action": "use_credit",
                                "trigger": "free_quota",
                                "reason": (
                                    f"{model_name} free quota is exhausted on every saved account; "
                                    f"switching this conversation to {pname} using credits on {current_email}."
                                ),
                                "target_uid": current_uid,
                                "target_email": current_email,
                                "target_model": paid_id,
                                "target_model_name": pname,
                                "session": session,
                                "interrupted_session_id": interrupted_id,
                                "skipped": free_skipped,
                                "credit_target": True,
                            })
                            return base
                    if credit_candidates:
                        trigger = "free_quota"
                        if current_can_pay:
                            reason = (
                                f"{model_name} free quota is exhausted on every saved account; "
                                f"no conversation was found to switch to {pname} on {current_email}, "
                                "switching to another funded account."
                            )
                        elif credit_blocked and not free_needs_switch:
                            reason = (
                                f"{model_name} was refused on {current_email} because its "
                                f"paid credits are exhausted; switching to a funded account for {pname}."
                            )
                        elif current_below_min:
                            reason = (
                                f"{model_name} free quota is exhausted on every saved account; "
                                f"{current_email} has fewer than {min_credit_text} credits, "
                                f"switching to a funded account for {pname}."
                            )
                        else:
                            reason = (
                                f"{model_name} free quota is exhausted on every saved account; "
                                f"{current_email} has no usable credits left, "
                                f"switching to a funded account for {pname}."
                            )
                        target_model_id = paid_id
                        target_model_name = pname
                        credit_target = True
                        candidates = credit_candidates
                        skipped = credit_skipped
                        credit_trigger_event = None
                    else:
                        if credit_blocked and not free_needs_switch:
                            reason = (
                                f"{model_name} was refused on {current_email} because its "
                                f"paid credits are exhausted and no saved account has at "
                                f"least {min_credit_text} credits."
                            )
                        else:
                            reason = (
                                f"{model_name} free quota is exhausted on every saved account "
                                f"and no account has at least {min_credit_text} credits."
                            )
                        return {
                            **base,
                            "action": "none",
                            "reason": reason,
                            "skipped": credit_skipped,
                        }

        limit = self.config.max_switches_per_day
        if limit > 0 and self.state.switch_count_today() >= limit:
            return {
                **base,
                "action": "none",
                "reason": f"Daily switch limit ({limit}) reached.",
            }

        # Paid-credit targets rotate towards the least recently used account;
        # free-quota targets prefer the most remaining quota, then unknown
        # counts, then the least recently used account.
        if credit_target:
            candidates.sort(key=lambda acc: acc.get("mtime", 0))
        else:
            def _rank(acc: Dict[str, Any]):
                state = self._model_state(acc, model)
                rem = state.get("remaining")
                return (0 if rem is not None else 1, -(rem or 0), acc.get("mtime", 0))

            candidates.sort(key=_rank)
        chosen = candidates[0]
        chosen_state = self._model_state(chosen, model)

        session = None
        if credit_trigger_event is not None:
            interrupted_id = credit_trigger_event.get("conversation_id") or ""
        else:
            live_event = self._latest_live_event(
                self._last_events, now_ms, self._last_activation_ms
            )
            interrupted_id = (live_event or {}).get("conversation_id") or ""
        if self.config.resume_session:
            # The conversation that actually hit the 429 is the one to move;
            # fall back to the newest titled conversation if the log record
            # does not name it.
            if interrupted_id:
                session = fetch_session(
                    interrupted_id,
                    current_uid,
                    self.config.edition,
                    self.config.custom_dir,
                )
            if session is None:
                session = select_session_for_handoff(
                    current_uid,
                    self.config.edition,
                    self.config.custom_dir,
                )

        base.update({
            "action": "switch",
            "trigger": trigger,
            "reason": reason,
            "credit_target": credit_target,
            "target_uid": chosen["uid"],
            "target_email": chosen.get("email", chosen["uid"]),
            "target_quota": chosen_state,
            "target_model": target_model_id,
            "target_model_name": target_model_name,
            "session": session,
            "interrupted_session_id": interrupted_id,
            "skipped": skipped,
            "candidates": [
                {
                    "uid": a["uid"],
                    "email": a.get("email", a["uid"]),
                    "remaining": self._model_state(a, model).get("remaining"),
                    "capped": self._model_state(a, model).get("is_capped"),
                    "credit_exhausted": (
                        a["uid"] in self.state.credit_exhausted
                        or a.get("quota", {}).get("credit_exhausted", False)
                        or a["uid"] in live_zero
                    ),
                }
                for a in candidates[:8]
            ],
        })
        return base

    def _interrupted_session_id(self, now_ms: float, prefer_credit: bool) -> str:
        """Conversation id of the newest live 429 in the current account window."""
        if prefer_credit:
            event = self._latest_live_credit_event(now_ms)
            if event:
                return event.get("conversation_id") or ""
        live_event = self._latest_live_event(
            self._last_events, now_ms, self._last_activation_ms
        )
        return (live_event or {}).get("conversation_id") or ""

    def _pick_session_to_move(
        self, current_uid: str, interrupted_id: str
    ) -> Optional[Dict[str, Any]]:
        """Pick the conversation to move for a same-account model switch."""
        if not self.config.resume_session:
            return None
        if interrupted_id:
            session = fetch_session(
                interrupted_id,
                current_uid,
                self.config.edition,
                self.config.custom_dir,
            )
            if session is not None:
                return session
        return select_session_for_handoff(
            current_uid,
            self.config.edition,
            self.config.custom_dir,
        )

    # ------------------------------------------------------- resume support
    def _session_recently_active(
        self, session_id: str, window_min: int = CONTINUE_WINDOW_MIN
    ) -> bool:
        """True when the conversation was used within the last ``window_min``."""
        row = fetch_session(
            session_id, "", self.config.edition, self.config.custom_dir
        )
        if not row:
            return False
        last_ts = float(row.get("ts") or 0)
        if not last_ts:
            return True
        return (time.time() * 1000 - last_ts) <= window_min * 60 * 1000

    def _start_continue_worker(self, session_id: str, port: int) -> None:
        current = self._continue_thread
        if current is not None and current.is_alive():
            self.log("A continue task is already running; not starting another.")
            return
        self._continue_thread = threading.Thread(
            target=self._continue_worker,
            args=(session_id, port),
            name="AutoRouterContinue",
            daemon=True,
        )
        self._continue_thread.start()

    def _continue_worker(self, session_id: str, port: int) -> None:
        """Wait for the restarted client, then send the continue message."""
        from gui_app.utils import client_control

        prompt = (self.config.continue_prompt or "").strip() or client_control.CONTINUE_PROMPT
        self.log("Waiting for the restarted client to become ready...")
        if not client_control.wait_for_client(port, timeout=180):
            self.log("⚠️ The client debug endpoint did not appear; auto-continue skipped.")
            return
        ok, message = client_control.send_continue_prompt(
            prompt,
            session_id,
            port,
            timeout=150,
            log=self.log,
            edition=self.config.edition,
        )
        self.log(("✅ " if ok else "⚠️ ") + message)
        self.state.history.append({
            "ts": time.time(),
            "event": "auto_continue",
            "session_id": session_id,
            "ok": ok,
        })
        self.state.save()

    # ------------------------------------------------------------------ actions
    def use_credit_for_session(
        self,
        target_model: str,
        target_model_name: str,
        session_id: Optional[str],
        interrupted_session_id: str = "",
    ) -> Tuple[bool, str]:
        """Keep the current account and move one conversation to paid credits.

        The conversation's stored model is switched to the mapped paid model
        and the client is restarted on the same conversation.
        """
        from gui_app.utils.process_helper import (
            kill_workbuddy_processes,
            launch_workbuddy,
        )

        if self.config.dry_run:
            return False, "Dry run: credit fallback was not performed."
        if not session_id:
            return False, "No conversation was found to switch to paid credits."
        if not (target_model or "").strip():
            return False, "No paid credit model is mapped for the selected free model."
        display = (target_model_name or "").strip() or Bridge.model_display_name(
            target_model, self.config.edition, self.config.custom_dir or None
        )
        current_uid, _ = self.current_account()
        self.log(
            f"Switching conversation {session_id[:8]}… to {display} using paid credits."
        )

        # 1. Close the client so the DB is not locked while the model changes.
        _killed, kill_msg = kill_workbuddy_processes()
        self.log(kill_msg)
        time.sleep(1.2)

        # 2. Persist the per-conversation model switch.
        ok, model_msg = Bridge.set_session_model(
            session_id,
            target_model,
            display,
            self.config.edition,
            self.config.custom_dir or None,
        )
        self.log(model_msg)
        if not ok:
            if self.config.restart_app:
                launch_workbuddy()
            return False, f"Could not switch the conversation model: {model_msg}"

        # 3. Restart the client and reopen the same conversation on credits.
        recently_active = bool(interrupted_session_id) or self._session_recently_active(
            session_id
        )
        launch_args, launch_env, can_continue = build_launch_plan(
            self.config, session_id, interrupted_session_id, recently_active
        )
        if launch_args:
            self.log("The client will reopen the conversation on the paid model.")
        if launch_env:
            self.log(
                f"A follow-up message will be sent after the restart "
                f"(debug port {self.config.debug_port})."
            )
        launched = True
        if self.config.restart_app:
            launched, launch_msg = launch_workbuddy(args=launch_args, env=launch_env)
            self.log(launch_msg)
        else:
            self.log(
                "Restart is disabled; open the client manually to continue on credits."
            )

        # 4. Remember the fallback so live credit evidence is tracked from now.
        now = time.time()
        if current_uid:
            self.state.using_credit[current_uid] = now
            self.state.credit_exhausted.pop(current_uid, None)
        self.state.history.append({
            "ts": now,
            "event": "use_credit",
            "uid": current_uid,
            "session_id": session_id,
            "to_model": target_model,
        })
        self.state.save()

        if launched and self.config.restart_app and can_continue:
            self._start_continue_worker(session_id, self.config.debug_port)

        summary = f"Conversation switched to {display} using paid credits."
        if self.config.restart_app and not launched:
            summary += " WorkBuddy could not be restarted automatically."
        return True, summary

    def use_free_for_session(
        self,
        target_model: str,
        target_model_name: str,
        session_id: Optional[str],
        interrupted_session_id: str = "",
    ) -> Tuple[bool, str]:
        """Move one conversation back to the free model on the same account.

        Used when credit routing finds that no saved account has enough credits
        left and the current account still has free quota for the same model.
        """
        from gui_app.utils.process_helper import (
            kill_workbuddy_processes,
            launch_workbuddy,
        )

        if self.config.dry_run:
            return False, "Dry run: free-model fallback was not performed."
        if not session_id:
            return False, "No conversation was found to move back to the free model."
        if not (target_model or "").strip():
            return False, "No free model is configured for the credit fallback."
        display = (target_model_name or "").strip() or Bridge.model_display_name(
            target_model, self.config.edition, self.config.custom_dir or None
        )
        current_uid, _ = self.current_account()
        self.log(
            f"Switching conversation {session_id[:8]}… back to {display} free quota."
        )

        # 1. Close the client so the DB is not locked while the model changes.
        _killed, kill_msg = kill_workbuddy_processes()
        self.log(kill_msg)
        time.sleep(1.2)

        # 2. Persist the per-conversation model switch back to the free model.
        ok, model_msg = Bridge.set_session_model(
            session_id,
            target_model,
            display,
            self.config.edition,
            self.config.custom_dir or None,
        )
        self.log(model_msg)
        if not ok:
            if self.config.restart_app:
                launch_workbuddy()
            return False, f"Could not switch the conversation model: {model_msg}"

        # 3. Restart the client and reopen the same conversation on free quota.
        recently_active = bool(interrupted_session_id) or self._session_recently_active(
            session_id
        )
        launch_args, launch_env, can_continue = build_launch_plan(
            self.config, session_id, interrupted_session_id, recently_active
        )
        if launch_args:
            self.log("The client will reopen the conversation on the free model.")
        if launch_env:
            self.log(
                f"A follow-up message will be sent after the restart "
                f"(debug port {self.config.debug_port})."
            )
        launched = True
        if self.config.restart_app:
            launched, launch_msg = launch_workbuddy(args=launch_args, env=launch_env)
            self.log(launch_msg)
        else:
            self.log(
                "Restart is disabled; open the client manually to continue on the free model."
            )

        # 4. Remember that this account is on free quota until credits recover.
        now = time.time()
        if current_uid:
            self.state.using_credit.pop(current_uid, None)
            self.state.using_free[current_uid] = now
        self.state.history.append({
            "ts": now,
            "event": "use_free",
            "uid": current_uid,
            "session_id": session_id,
            "to_model": target_model,
        })
        self.state.save()

        if launched and self.config.restart_app and can_continue:
            self._start_continue_worker(session_id, self.config.debug_port)

        summary = f"Conversation moved back to {display} free quota."
        if self.config.restart_app and not launched:
            summary += " WorkBuddy could not be restarted automatically."
        return True, summary

    def switch_to(
        self,
        target_uid: str,
        session_id: Optional[str] = None,
        session_title: str = "",
        interrupted_session_id: str = "",
        target_model: str = "",
    ) -> Tuple[bool, str]:
        """Hand off the session, switch credentials and restart WorkBuddy."""
        from gui_app.utils.process_helper import (
            kill_workbuddy_processes,
            launch_workbuddy,
        )

        if self.config.dry_run:
            return False, "Dry run: account switch was not performed."

        saved = Bridge.get_saved_accounts(self.config.edition, self.config.custom_dir or None)
        if target_uid not in saved:
            return False, f"Account {target_uid} has no saved credentials."

        current_uid, current_nick = self.current_account()
        target_email = saved[target_uid].get("email") or target_uid
        if current_uid == target_uid:
            return False, f"{target_email} is already the active account."

        session_id = session_id or ""
        if self.config.resume_session and not session_id:
            picked = select_session_for_handoff(
                current_uid, self.config.edition, self.config.custom_dir
            )
            if picked:
                session_id = picked.get("id", "")
                session_title = session_title or picked.get("title", "")

        self.log(f"Switching account: {current_nick or current_uid} → {target_email}")
        if session_id:
            self.log(f"Resume target: {session_title or session_id} ({session_id[:8]}…)")

        # 1. Close the client so the DB and auth files are not locked.
        _killed, kill_msg = kill_workbuddy_processes()
        self.log(kill_msg)
        time.sleep(1.2)

        # 2. Full account merge before the new account starts: move every
        # session, group (same-name groups merged), memory file and connector
        # of the old account into the target, like Full Account Merge does.
        # Fall back to moving just the active conversation if it fails.
        merge_completed = False
        merge_msg = ""
        handoff_msg = ""
        try:
            merge_completed = Bridge.run_account_migration(
                self.config.edition,
                current_uid,
                target_uid,
                reset_mapping=True,
                custom_dir=self.config.custom_dir or None,
                log_cb=self.log,
            )
        except Exception as e:  # noqa: BLE001 - never block the switch
            self.log(f"Full account merge failed: {e}; falling back to single-conversation handoff.")
            merge_completed = False
        if merge_completed:
            merge_msg = "Full account merge completed."
            self.log(merge_msg)
        elif session_id:
            ok, handoff_msg = handoff_session(
                session_id,
                target_uid,
                self.config.edition,
                self.config.custom_dir,
                log=self.log,
            )
            self.log(handoff_msg)
            if not ok:
                self.log("⚠️ Handoff failed; switching anyway so the task is not blocked.")

        # 2b. Make the moved conversation use the requested target model before
        # the new account starts (the decision names the paid model for credit
        # targets and the free model otherwise).
        if session_id:
            desired = (target_model or "").strip() or (
                (
                    Bridge.paid_model_id(
                        self.config.model,
                        self.config.edition,
                        self.config.custom_dir or None,
                    )
                    if self.config.mode_is_credit()
                    else self.config.model
                )
                or self.config.model
            )
            ok, model_msg = Bridge.set_session_model(
                session_id,
                desired,
                Bridge.model_display_name(
                    desired, self.config.edition, self.config.custom_dir or None
                ),
                self.config.edition,
                self.config.custom_dir or None,
            )
            self.log(model_msg)
            if not ok:
                self.log("Conversation model could not be updated; continuing with handoff.")

        # 3. Activate the target credentials + account snapshot.
        ok, msg, target_email = Bridge.activate_account_files(
            target_uid, self.config.edition, self.config.custom_dir or None
        )
        if not ok:
            self.log(f"❌ {msg}")
            if self.config.restart_app:
                launch_workbuddy()
            return False, msg

        # 4. Restart the client under the new account.
        launched = True
        recently_active = bool(interrupted_session_id) or (
            bool(session_id) and self._session_recently_active(session_id)
        )
        launch_args, launch_env, can_continue = build_launch_plan(
            self.config, session_id or "", interrupted_session_id, recently_active
        )
        if launch_args:
            self.log("The client will reopen the switched conversation.")
        if launch_env:
            self.log(
                f"A follow-up message will be sent after the restart "
                f"(debug port {self.config.debug_port})."
            )
        if session_id and not can_continue and self.config.auto_continue:
            self.log(
                "Auto-continue does not apply here (chat reopen disabled, "
                "another chat hit the limit, or the conversation was idle)."
            )
        if self.config.restart_app:
            launched, launch_msg = launch_workbuddy(args=launch_args, env=launch_env)
            self.log(launch_msg)
        else:
            self.log("Restart is disabled; open the client manually to continue.")

        # 5. Remember the switch for cooldown / rate limiting.
        now = time.time()
        self.state.last_switch[target_uid] = now
        self.state.history.append({
            "ts": now,
            "from": current_uid,
            "to": target_uid,
            "session_id": session_id,
            "handoff": merge_completed or bool(handoff_msg and "Handed off" in handoff_msg),
            "full_merge": merge_completed,
            "merge": merge_msg,
        })
        self.state.save()

        if launched and self.config.restart_app and can_continue and session_id:
            self._start_continue_worker(session_id, self.config.debug_port)

        summary = f"Switched to {target_email}."
        if merge_completed:
            summary += f" {merge_msg}"
        elif session_id:
            summary += f" Session {session_id[:8]}… handed over." if "Handed off" in handoff_msg \
                else " Session handoff failed (see log)."
        if self.config.restart_app and not launched:
            summary += " WorkBuddy could not be restarted automatically."
        return True, summary

    def run_once(self) -> Dict[str, Any]:
        """Evaluate quota and perform at most one switch.

        The GUI ("Check now") and the monitor thread may call this at the same
        time; a non-blocking lock makes sure only one switch is ever in flight.
        """
        if not self._run_lock.acquire(blocking=False):
            return {"action": "none", "reason": "Another quota check is still running."}
        try:
            return self._run_once_locked()
        finally:
            self._run_lock.release()

    def _run_once_locked(self) -> Dict[str, Any]:
        decision = self.evaluate()
        action = decision.get("action")

        if action == "switch":
            self.log(decision.get("reason", "Quota exhausted."))
            if self.config.dry_run:
                self.log(
                    f"Dry run: would switch to {decision.get('target_email')} "
                    f"and resume {((decision.get('session') or {}).get('title') or '-')}"
                )
            else:
                ok, msg = self.switch_to(
                    decision["target_uid"],
                    session_id=(decision.get("session") or {}).get("id"),
                    session_title=(decision.get("session") or {}).get("title", ""),
                    interrupted_session_id=decision.get("interrupted_session_id", ""),
                    target_model=decision.get("target_model") or "",
                )
                if ok:
                    now = time.time()
                    current_uid = decision.get("current_uid") or ""
                    target_uid = decision.get("target_uid") or ""
                    if decision.get("trigger") == "credit" and current_uid:
                        self.state.credit_exhausted[current_uid] = now
                        self.state.using_credit.pop(current_uid, None)
                    # Remember whether the new active account runs the paid
                    # model (credits) or the free model.
                    self.state.using_free.pop(target_uid, None)
                    if decision.get("credit_target"):
                        self.state.using_credit[target_uid] = now
                    else:
                        self.state.using_credit.pop(target_uid, None)
                    self.state.save()
                decision["switch_ok"] = ok
                decision["switch_message"] = msg
                self.log(msg)
        elif action == "use_credit":
            self.log(decision.get("reason", "Free quota exhausted; using credits."))
            if self.config.dry_run:
                self.log(
                    "Dry run: would switch this conversation to "
                    f"{decision.get('target_model_name') or 'the paid model'} using credits."
                )
            else:
                ok, msg = self.use_credit_for_session(
                    decision.get("target_model") or "",
                    decision.get("target_model_name") or "",
                    (decision.get("session") or {}).get("id"),
                    decision.get("interrupted_session_id", ""),
                )
                decision["switch_ok"] = ok
                decision["switch_message"] = msg
                self.log(msg)
        elif action == "use_free":
            self.log(
                decision.get("reason", "Credits exhausted; moving back to the free model.")
            )
            if self.config.dry_run:
                self.log(
                    "Dry run: would move this conversation back to "
                    f"{decision.get('target_model_name') or 'the free model'} free quota."
                )
            else:
                ok, msg = self.use_free_for_session(
                    decision.get("target_model") or "",
                    decision.get("target_model_name") or "",
                    (decision.get("session") or {}).get("id"),
                    decision.get("interrupted_session_id", ""),
                )
                decision["switch_ok"] = ok
                decision["switch_message"] = msg
                self.log(msg)
        elif action == "none":
            self.log(decision.get("reason", "No eligible account."))
        elif self.config.dry_run:
            self.log(decision.get("reason", "No switch needed."))

        return decision

    # ------------------------------------------------------------------ monitor
    def watch_key(self) -> Optional[Tuple[Any, ...]]:
        """Cheap fingerprint of the evidence the monitor reacts to.

        A change means new quota evidence may exist: a fresh 429 record in the
        client log, a different signed-in account, or an activation write.
        """
        try:
            events = Bridge.get_quota_events(
                self.config.model, self.config.edition, self.config.custom_dir or None
            )
            credit_events = Bridge.get_credit_events(
                self.config.model, self.config.edition, self.config.custom_dir or None
            )
        except Exception:
            return None
        uid, _ = self.current_account()
        latest = events[-1] if events else {}
        latest_credit = credit_events[-1] if credit_events else {}
        try:
            snapshot = (
                Bridge.resolve_workbuddy_dir(
                    self.config.edition, self.config.custom_dir or None
                ) / "storage" / "skeleton" / "account-snapshot.json"
            )
            snapshot_ns = snapshot.stat().st_mtime_ns
        except OSError:
            snapshot_ns = 0
        return (
            uid,
            snapshot_ns,
            len(events),
            latest.get("ts_ms") or 0,
            len(credit_events),
            latest_credit.get("ts_ms") or 0,
        )

    def start(self) -> bool:
        """Start the background monitor. Returns False if already running."""
        with self._lock:
            if self._thread is not None and self._thread.is_alive():
                return False
            self._stop_event.clear()
            self._thread = threading.Thread(
                target=self._loop, name="AutoAccountRouter", daemon=True
            )
            self._thread.start()
        trigger = (
            "instant quota-log trigger" if self.config.instant_trigger
            else "interval only"
        )
        self.log(
            f"Auto router started (model={self.config.model}, {trigger}, "
            f"fallback {self.config.poll_interval_sec}s, dry_run={self.config.dry_run})."
        )
        return True

    def stop(self, timeout: float = 5.0) -> None:
        with self._lock:
            thread = self._thread
            self._thread = None
            self._stop_event.set()
        if thread is not None and thread.is_alive():
            thread.join(timeout)
        self.log("Auto router stopped.")

    def is_running(self) -> bool:
        return self._thread is not None and self._thread.is_alive()

    def _loop(self) -> None:
        last_key: Optional[Tuple[Any, ...]] = None
        last_run = 0.0
        last_notice = 0.0
        first = True
        while not self._stop_event.is_set():
            key: Optional[Tuple[Any, ...]] = None
            if self.config.instant_trigger:
                try:
                    key = self.watch_key()
                except Exception as e:  # noqa: BLE001 - keep the monitor alive
                    self.log(f"Quota watcher error: {e!r}")
            changed = key is not None and last_key is not None and key != last_key
            if key is not None:
                last_key = key

            interval = max(10, int(self.config.poll_interval_sec))
            now = time.time()
            if first or changed or (now - last_run) >= interval:
                if changed and now - last_notice >= 30:
                    last_notice = now
                    self.log("New quota evidence detected; checking now.")
                first = False
                last_run = now
                decision: Dict[str, Any] = {}
                try:
                    decision = self.run_once() or {}
                except Exception as e:  # noqa: BLE001 - keep the monitor alive
                    self.log(f"Router error: {e!r}")
                # Do not absorb evidence that arrived while run_once was
                # running.  Refreshing the fingerprint unconditionally after
                # every check silently swallowed a fresh 429 (the check had
                # started just before it was logged), so the queued follow-up
                # prompts burned through their own 429s before the router
                # reacted.  Only a real switch changes the state on purpose,
                # and its own side effects must not re-trigger the monitor.
                if (
                    self.config.instant_trigger
                    and decision.get("action") in ("switch", "use_credit", "use_free")
                    and decision.get("switch_ok", True)
                    and not self.config.dry_run
                ):
                    try:
                        last_key = self.watch_key()
                    except Exception:
                        pass
            self._stop_event.wait(WATCH_TICK_SEC)
