"""Approximate usage and savings aggregates from local WorkBuddy transcripts.

Every assistant/model call stored in ``projects/**/*.jsonl`` carries a
``providerData.rawUsage`` block with token counts and the credits actually
charged for that call (``credit`` is 0 for free calls).  This module scans those
transcripts, de-duplicates copied sessions by message id, and rolls the data up
by local day and by model.

Free calls are assigned an estimated credit value so the dashboard can show
what the usage would have cost with credits and how much was saved.  The rates
come from paid DeepSeek Flash calls observed in the same transcripts
(``deepseek-v4.1-flash-sg``):

* uncached input: 17.6617 credits / 1M tokens
* cached input:    0.3750 credits / 1M tokens
* output:         69.8309 credits / 1M tokens

The dollar conversion uses 117 credits ~= $1, matching the estimate already
shown for the free daily quota.  Everything here is read-only: no database or
transcript is modified.
"""

from __future__ import annotations

import hashlib
import json
import os
import sys
import threading
from dataclasses import dataclass, field
from datetime import date, datetime, timedelta
from pathlib import Path
from typing import Any, Dict, Iterable, List, Optional, Sequence, Union

RATE_INPUT_PER_MILLION = 17.6617
RATE_CACHED_PER_MILLION = 0.3750
RATE_OUTPUT_PER_MILLION = 69.8309
CREDITS_PER_USD = 117.0
CACHE_VERSION = 1

_CACHE_LOCK = threading.Lock()

PERIOD_LABELS = (
    ("today", "Today"),
    ("week", "Last 7 days"),
    ("month", "Last 30 days"),
    ("lifetime", "Lifetime"),
)


def estimate_credits(
    uncached_tokens: int,
    cached_tokens: int,
    output_tokens: int,
) -> float:
    """Return the credit-equivalent value of the given token counts."""
    uncached = max(0, int(uncached_tokens or 0))
    cached = max(0, int(cached_tokens or 0))
    output = max(0, int(output_tokens or 0))
    return (
        uncached * RATE_INPUT_PER_MILLION
        + cached * RATE_CACHED_PER_MILLION
        + output * RATE_OUTPUT_PER_MILLION
    ) / 1_000_000.0


@dataclass
class UsageTotals:
    """Usage totals for a day, a model, or a dashboard period."""

    calls: int = 0
    paid_calls: int = 0
    free_calls: int = 0
    credits_used: float = 0.0
    free_value: float = 0.0
    uncached_tokens: int = 0
    cached_tokens: int = 0
    output_tokens: int = 0

    def add(self, other: "UsageTotals") -> None:
        self.calls += other.calls
        self.paid_calls += other.paid_calls
        self.free_calls += other.free_calls
        self.credits_used += other.credits_used
        self.free_value += other.free_value
        self.uncached_tokens += other.uncached_tokens
        self.cached_tokens += other.cached_tokens
        self.output_tokens += other.output_tokens

    def merged(self, other: "UsageTotals") -> "UsageTotals":
        result = UsageTotals(
            calls=self.calls,
            paid_calls=self.paid_calls,
            free_calls=self.free_calls,
            credits_used=self.credits_used,
            free_value=self.free_value,
            uncached_tokens=self.uncached_tokens,
            cached_tokens=self.cached_tokens,
            output_tokens=self.output_tokens,
        )
        result.add(other)
        return result

    @property
    def total_tokens(self) -> int:
        return self.uncached_tokens + self.cached_tokens + self.output_tokens

    @property
    def total_credits(self) -> float:
        """Actual paid credits plus the estimated value of free calls."""
        return self.credits_used + self.free_value

    @property
    def saved_usd(self) -> float:
        return self.free_value / CREDITS_PER_USD

    @property
    def paid_usd(self) -> float:
        return self.credits_used / CREDITS_PER_USD

    @property
    def total_usd(self) -> float:
        return self.total_credits / CREDITS_PER_USD

    def to_dict(self) -> Dict[str, Any]:
        return {
            "calls": self.calls,
            "paid_calls": self.paid_calls,
            "free_calls": self.free_calls,
            "credits_used": self.credits_used,
            "free_value": self.free_value,
            "uncached_tokens": self.uncached_tokens,
            "cached_tokens": self.cached_tokens,
            "output_tokens": self.output_tokens,
        }

    @classmethod
    def from_dict(cls, data: Any) -> "UsageTotals":
        if not isinstance(data, dict):
            return cls()
        return cls(
            calls=_as_int(data.get("calls")),
            paid_calls=_as_int(data.get("paid_calls")),
            free_calls=_as_int(data.get("free_calls")),
            credits_used=_as_float(data.get("credits_used")),
            free_value=_as_float(data.get("free_value")),
            uncached_tokens=_as_int(data.get("uncached_tokens")),
            cached_tokens=_as_int(data.get("cached_tokens")),
            output_tokens=_as_int(data.get("output_tokens")),
        )


@dataclass
class UsageReport:
    """Aggregated usage by ISO day and by model."""

    days: Dict[str, UsageTotals] = field(default_factory=dict)
    models: Dict[str, UsageTotals] = field(default_factory=dict)
    roots: List[str] = field(default_factory=list)
    files_scanned: int = 0
    generated_at: str = ""
    from_cache: bool = False
    missing_roots: List[str] = field(default_factory=list)

    def day_totals(self) -> List[Dict[str, Any]]:
        rows: List[Dict[str, Any]] = []
        for key in sorted(self.days):
            totals = self.days[key]
            rows.append({"date": key, "totals": totals})
        return rows

    def sum_range(
        self,
        start: Optional[date] = None,
        end: Optional[date] = None,
    ) -> UsageTotals:
        total = UsageTotals()
        for key, totals in self.days.items():
            try:
                day = date.fromisoformat(key)
            except ValueError:
                continue
            if start is not None and day < start:
                continue
            if end is not None and day > end:
                continue
            total.add(totals)
        return total

    def period_totals(self, now: Optional[datetime] = None) -> Dict[str, UsageTotals]:
        """Return totals for today, the last 7/30 days, and lifetime."""
        today = _local_now(now).date()
        week_start = today - timedelta(days=6)
        month_start = today - timedelta(days=29)
        return {
            "today": self.sum_range(today, today),
            "week": self.sum_range(week_start, today),
            "month": self.sum_range(month_start, today),
            "lifetime": self.sum_range(),
        }

    def model_rows(self) -> List[Dict[str, Any]]:
        rows = [
            {"model": model, "totals": totals}
            for model, totals in self.models.items()
        ]
        rows.sort(
            key=lambda row: (
                row["totals"].total_credits,
                row["totals"].total_tokens,
            ),
            reverse=True,
        )
        return rows

    def latest_day(self) -> Optional[date]:
        latest: Optional[date] = None
        for key in self.days:
            try:
                day = date.fromisoformat(key)
            except ValueError:
                continue
            if latest is None or day > latest:
                latest = day
        return latest


# ---------------------------------------------------------------------------
# Transcript parsing
# ---------------------------------------------------------------------------
def _as_int(value: Any) -> int:
    try:
        return int(value or 0)
    except (TypeError, ValueError):
        return 0


def _as_float(value: Any) -> float:
    try:
        result = float(value or 0)
    except (TypeError, ValueError):
        return 0.0
    if result != result or result in (float("inf"), float("-inf")):
        return 0.0
    return max(0.0, result)


def _local_now(now: Optional[datetime] = None) -> datetime:
    if now is None:
        return datetime.now().astimezone()
    if now.tzinfo is None:
        return now.astimezone()
    return now


def _tz_cache_key(tz, now: Optional[datetime]) -> str:
    """Identify the timezone used to bucket calls into local days."""
    if tz is not None:
        return str(tz)
    try:
        current = _local_now(now)
        return f"local:{current.utcoffset()}:{current.tzname() or ''}"
    except Exception:
        return "local"


def extract_usage_record(obj: Any) -> Optional[Dict[str, Any]]:
    """Extract the usage fields from one decoded transcript object."""
    if not isinstance(obj, dict):
        return None
    provider = obj.get("providerData")
    if not isinstance(provider, dict):
        return None
    raw = provider.get("rawUsage")
    if not isinstance(raw, dict):
        return None
    timestamp = obj.get("timestamp")
    if isinstance(timestamp, bool) or not isinstance(timestamp, (int, float)):
        return None
    if timestamp <= 0:
        return None

    prompt_tokens = _as_int(raw.get("prompt_tokens"))
    output_tokens = _as_int(raw.get("completion_tokens"))
    cached_tokens = _as_int(raw.get("prompt_cache_hit_tokens"))
    if cached_tokens <= 0:
        cached_tokens = _as_int(raw.get("cache_read_input_tokens"))
    if cached_tokens <= 0:
        details = raw.get("prompt_tokens_details")
        if isinstance(details, dict):
            cached_tokens = _as_int(details.get("cached_tokens"))
    uncached_tokens = _as_int(raw.get("prompt_cache_miss_tokens"))
    if uncached_tokens <= 0 and prompt_tokens > cached_tokens:
        uncached_tokens = prompt_tokens - cached_tokens
    cached_tokens = max(0, cached_tokens)
    uncached_tokens = max(0, uncached_tokens)
    output_tokens = max(0, output_tokens)

    credit = _as_float(raw.get("credit"))
    model = (
        provider.get("model")
        or provider.get("requestModelId")
        or provider.get("requestModelName")
        or "unknown"
    )
    if not isinstance(model, str):
        model = str(model)
    session_id = obj.get("sessionId") or provider.get("sessionId") or ""
    request_id = (
        provider.get("conversationRequestId")
        or obj.get("conversationRequestId")
        or ""
    )
    step = provider.get("stepSeq")
    if step is None:
        step = provider.get("step")
    message_id = provider.get("messageId") or obj.get("id")
    if not message_id:
        message_id = f"{session_id}:{request_id}:{step}:{int(timestamp)}"

    return {
        "timestamp_ms": int(timestamp),
        "message_id": str(message_id),
        "model": model,
        "credit": credit,
        "uncached_tokens": uncached_tokens,
        "cached_tokens": cached_tokens,
        "output_tokens": output_tokens,
    }


def _add_record(totals: UsageTotals, record: Dict[str, Any]) -> None:
    totals.calls += 1
    totals.uncached_tokens += record["uncached_tokens"]
    totals.cached_tokens += record["cached_tokens"]
    totals.output_tokens += record["output_tokens"]
    credit = record["credit"]
    if credit > 0:
        totals.paid_calls += 1
        totals.credits_used += credit
    else:
        totals.free_calls += 1
        totals.free_value += estimate_credits(
            record["uncached_tokens"],
            record["cached_tokens"],
            record["output_tokens"],
        )


def _timestamp_to_date(timestamp_ms: int, tz=None) -> date:
    if tz is not None:
        return datetime.fromtimestamp(timestamp_ms / 1000.0, tz=tz).date()
    return datetime.fromtimestamp(timestamp_ms / 1000.0).date()


# ---------------------------------------------------------------------------
# Path discovery and cache
# ---------------------------------------------------------------------------
def find_projects_roots(home: Optional[Union[str, Path]] = None) -> List[Path]:
    """Locate the intl and domestic ``projects`` transcript folders."""
    if home is None:
        env_home = os.environ.get("WORKBUDDY_MIGRATE_HOME")
        base = Path(env_home) if env_home else Path.home()
    else:
        base = Path(home)
    roots: List[Path] = []
    for dirname in (".workbuddy-ai", ".workbuddy"):
        candidate = base / dirname / "projects"
        if candidate.is_dir():
            roots.append(candidate)
    return roots


def default_cache_path() -> Path:
    if sys.platform == "win32":
        base = Path(
            os.environ.get("LOCALAPPDATA")
            or (Path.home() / "AppData" / "Local")
        )
    else:
        base = Path(
            os.environ.get("XDG_CACHE_HOME")
            or (Path.home() / ".cache")
        )
    return base / "WorkBuddyAccountRotate" / "usage_dashboard_cache.json"


def _normalize_roots(
    projects_roots: Optional[Union[str, Path, Sequence[Union[str, Path]]]],
) -> List[Path]:
    if projects_roots is None:
        return find_projects_roots()
    if isinstance(projects_roots, (str, Path)):
        raw: Sequence[Union[str, Path]] = [projects_roots]
    else:
        raw = list(projects_roots)
    return [Path(item) for item in raw]


def _transcript_files(roots: Iterable[Path]) -> List[Path]:
    files: List[Path] = []
    for root in roots:
        try:
            for path in root.glob("**/*.jsonl"):
                try:
                    if path.is_file():
                        files.append(path)
                except OSError:
                    continue
        except OSError:
            continue
    files.sort(key=lambda path: str(path).lower())
    return files


def _fingerprint(roots: List[Path], files: List[Path], tz_key: str = "") -> str:
    digest = hashlib.sha256()
    digest.update(f"usage-cache-v{CACHE_VERSION}\n".encode("utf-8"))
    digest.update(
        f"{RATE_INPUT_PER_MILLION}|{RATE_CACHED_PER_MILLION}|"
        f"{RATE_OUTPUT_PER_MILLION}|{CREDITS_PER_USD}|{tz_key}\n".encode("utf-8")
    )
    for root in sorted(str(root.resolve()) for root in roots):
        digest.update(root.encode("utf-8"))
        digest.update(b"\n")
    for path in files:
        try:
            stat = path.stat()
        except OSError:
            continue
        digest.update(str(path.resolve()).encode("utf-8"))
        digest.update(b"\0")
        digest.update(str(stat.st_mtime_ns).encode("ascii"))
        digest.update(b"\0")
        digest.update(str(stat.st_size).encode("ascii"))
        digest.update(b"\n")
    return digest.hexdigest()


def _load_cache(cache_path: Path, fingerprint: str) -> Optional[UsageReport]:
    try:
        data = json.loads(cache_path.read_text(encoding="utf-8"))
    except Exception:
        return None
    if not isinstance(data, dict):
        return None
    if data.get("version") != CACHE_VERSION:
        return None
    if data.get("fingerprint") != fingerprint:
        return None
    days_raw = data.get("days")
    models_raw = data.get("models")
    if not isinstance(days_raw, dict) or not isinstance(models_raw, dict):
        return None
    try:
        days = {
            str(key): UsageTotals.from_dict(value)
            for key, value in days_raw.items()
        }
        models = {
            str(key): UsageTotals.from_dict(value)
            for key, value in models_raw.items()
        }
    except Exception:
        return None
    return UsageReport(
        days=days,
        models=models,
        roots=[str(item) for item in (data.get("roots") or [])],
        files_scanned=_as_int(data.get("files_scanned")),
        generated_at=str(data.get("generated_at") or ""),
        from_cache=True,
    )


def _save_cache(cache_path: Path, fingerprint: str, report: UsageReport) -> None:
    payload = {
        "version": CACHE_VERSION,
        "fingerprint": fingerprint,
        "generated_at": report.generated_at,
        "roots": report.roots,
        "files_scanned": report.files_scanned,
        "days": {key: value.to_dict() for key, value in report.days.items()},
        "models": {key: value.to_dict() for key, value in report.models.items()},
    }
    tmp: Optional[Path] = None
    with _CACHE_LOCK:
        try:
            cache_path.parent.mkdir(parents=True, exist_ok=True)
            tmp = cache_path.with_name(cache_path.name + ".tmp")
            tmp.write_text(
                json.dumps(payload, ensure_ascii=False, separators=(",", ":")),
                encoding="utf-8",
            )
            os.replace(tmp, cache_path)
        except Exception:
            try:
                if tmp is not None and tmp.exists():
                    tmp.unlink()
            except Exception:
                pass


# ---------------------------------------------------------------------------
# Public scan entry point
# ---------------------------------------------------------------------------
def scan_usage(
    projects_roots: Optional[Union[str, Path, Sequence[Union[str, Path]]]] = None,
    *,
    now: Optional[datetime] = None,
    tz=None,
    use_cache: bool = True,
    cache_path: Optional[Union[str, Path]] = None,
) -> UsageReport:
    """Scan local transcripts and return daily/model usage totals.

    ``projects_roots`` defaults to the intl and domestic WorkBuddy ``projects``
    folders under the current home directory.  Missing roots are reported in
    ``missing_roots`` rather than raising.
    """
    roots = _normalize_roots(projects_roots)
    existing = [root for root in roots if root.is_dir()]
    missing = [str(root) for root in roots if not root.is_dir()]

    files = _transcript_files(existing)
    tz_key = _tz_cache_key(tz, now)
    fingerprint = _fingerprint(existing, files, tz_key)
    cache_file = Path(cache_path) if cache_path is not None else default_cache_path()

    if use_cache and existing:
        cached = _load_cache(cache_file, fingerprint)
        if cached is not None:
            cached.missing_roots = missing
            return cached

    days: Dict[str, UsageTotals] = {}
    models: Dict[str, UsageTotals] = {}
    seen_message_ids = set()
    files_scanned = 0

    for path in files:
        files_scanned += 1
        try:
            with path.open("r", encoding="utf-8", errors="ignore") as handle:
                for line in handle:
                    if '"rawUsage"' not in line:
                        continue
                    try:
                        obj = json.loads(line)
                    except Exception:
                        continue
                    record = extract_usage_record(obj)
                    if record is None:
                        continue
                    message_id = record["message_id"]
                    if message_id in seen_message_ids:
                        continue
                    seen_message_ids.add(message_id)
                    day_key = _timestamp_to_date(record["timestamp_ms"], tz).isoformat()
                    day_totals = days.get(day_key)
                    if day_totals is None:
                        day_totals = UsageTotals()
                        days[day_key] = day_totals
                    _add_record(day_totals, record)
                    model_totals = models.get(record["model"])
                    if model_totals is None:
                        model_totals = UsageTotals()
                        models[record["model"]] = model_totals
                    _add_record(model_totals, record)
        except OSError:
            continue

    report = UsageReport(
        days=days,
        models=models,
        roots=[str(root) for root in existing],
        files_scanned=files_scanned,
        generated_at=_local_now(now).isoformat(timespec="seconds"),
        from_cache=False,
        missing_roots=missing,
    )
    if use_cache and existing:
        _save_cache(cache_file, fingerprint, report)
    return report


# ---------------------------------------------------------------------------
# Display helpers
# ---------------------------------------------------------------------------
def format_tokens(value: Any) -> str:
    try:
        number = int(value or 0)
    except (TypeError, ValueError):
        number = 0
    sign = "-" if number < 0 else ""
    number = abs(number)
    if number >= 1_000_000_000:
        return f"{sign}{number / 1_000_000_000:.2f}B"
    if number >= 1_000_000:
        return f"{sign}{number / 1_000_000:.1f}M"
    if number >= 1_000:
        return f"{sign}{number / 1_000:.1f}K"
    return f"{sign}{number}"


def format_credits(value: Any) -> str:
    try:
        number = float(value or 0)
    except (TypeError, ValueError):
        number = 0.0
    sign = "-" if number < 0 else ""
    number = abs(number)
    if number >= 1000:
        return f"{sign}{number:,.0f}"
    if number >= 100:
        return f"{sign}{number:,.1f}"
    if number >= 1:
        return f"{sign}{number:,.2f}"
    if number == 0:
        return "0"
    return f"{sign}{number:.3f}".rstrip("0").rstrip(".")


def format_usd(value: Any) -> str:
    try:
        number = float(value or 0)
    except (TypeError, ValueError):
        number = 0.0
    sign = "-" if number < 0 else ""
    return f"{sign}${abs(number):,.2f}"
