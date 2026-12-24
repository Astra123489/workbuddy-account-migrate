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
import math
import os
import re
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
CACHE_VERSION = 2
LOG_SCAN_DAYS = 30
LIVE_ACTIVE_SECS = 30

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
class ModelSpeed:
    """Average output speed for one model from client-log calls."""

    calls: int = 0
    output_tokens: int = 0
    duration_ms: float = 0.0
    ttft_ms: float = 0.0
    generation_ms: float = 0.0

    def add_sample(self, output_tokens: int, duration_ms: float, ttft_ms: float) -> None:
        try:
            output = int(output_tokens or 0)
            duration = float(duration_ms or 0.0)
            ttft = float(ttft_ms or 0.0)
        except (TypeError, ValueError):
            return
        if output <= 0 or not math.isfinite(duration) or duration <= 0:
            return
        if not math.isfinite(ttft):
            ttft = 0.0
        ttft = max(0.0, min(ttft, duration))
        self.calls += 1
        self.output_tokens += output
        self.duration_ms += duration
        self.ttft_ms += ttft
        self.generation_ms += max(0.0, duration - ttft)

    @property
    def tokens_per_sec(self) -> float:
        if self.duration_ms > 0 and self.output_tokens > 0:
            return self.output_tokens / (self.duration_ms / 1000.0)
        return 0.0

    @property
    def generation_tokens_per_sec(self) -> float:
        if self.generation_ms > 0 and self.output_tokens > 0:
            return self.output_tokens / (self.generation_ms / 1000.0)
        return self.tokens_per_sec

    @property
    def avg_ttft_ms(self) -> float:
        return self.ttft_ms / self.calls if self.calls > 0 else 0.0

    def to_dict(self) -> Dict[str, Any]:
        return {
            "calls": self.calls,
            "output_tokens": self.output_tokens,
            "duration_ms": self.duration_ms,
            "ttft_ms": self.ttft_ms,
            "generation_ms": self.generation_ms,
        }

    @classmethod
    def from_dict(cls, data: Any) -> "ModelSpeed":
        if not isinstance(data, dict):
            return cls()
        return cls(
            calls=_as_int(data.get("calls")),
            output_tokens=_as_int(data.get("output_tokens")),
            duration_ms=_as_float(data.get("duration_ms")),
            ttft_ms=_as_float(data.get("ttft_ms")),
            generation_ms=_as_float(data.get("generation_ms")),
        )


@dataclass
class LiveSpeed:
    """Latest local call speed sample for the live dashboard readout."""

    model: str = ""
    tokens_per_sec: float = 0.0
    generation_tokens_per_sec: float = 0.0
    ttft_ms: int = 0
    output_tokens: int = 0
    duration_ms: int = 0
    age_secs: int = 0
    active: bool = False


@dataclass
class UsageReport:
    """Aggregated usage by ISO day, model and project."""

    days: Dict[str, UsageTotals] = field(default_factory=dict)
    models: Dict[str, UsageTotals] = field(default_factory=dict)
    projects: Dict[str, UsageTotals] = field(default_factory=dict)
    speeds: Dict[str, ModelSpeed] = field(default_factory=dict)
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

    def project_rows(self) -> List[Dict[str, Any]]:
        rows = [
            {
                "project": project,
                "label": project_label(project),
                "totals": totals,
            }
            for project, totals in self.projects.items()
        ]
        rows.sort(
            key=lambda row: (
                -row["totals"].total_credits,
                -row["totals"].total_tokens,
                row["label"].lower(),
            )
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

    cwd = obj.get("cwd")
    project = cwd.strip().rstrip("/\\") if isinstance(cwd, str) else ""

    return {
        "timestamp_ms": int(timestamp),
        "message_id": str(message_id),
        "model": model,
        "project": project,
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


def project_label(project: Any) -> str:
    """Short display name for a project path (``C:\\work\\demo`` -> ``demo``)."""
    text = str(project or "").strip().rstrip("/\\")
    name = text.replace("\\", "/").rsplit("/", 1)[-1].strip()
    return name or "Unknown project"


def find_log_roots(home: Optional[Union[str, Path]] = None) -> List[Path]:
    """Locate the intl and domestic WorkBuddy client log folders."""
    if home is None:
        env_home = os.environ.get("WORKBUDDY_MIGRATE_HOME")
        base = Path(env_home) if env_home else Path.home()
    else:
        base = Path(home)
    roots: List[Path] = []
    for dirname in (".workbuddy-ai", ".workbuddy"):
        candidate = base / dirname / "logs"
        if candidate.is_dir():
            roots.append(candidate)
    return roots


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


def _fingerprint(
    roots: List[Path],
    files: List[Path],
    tz_key: str = "",
    log_files: Optional[Sequence[Path]] = None,
) -> str:
    digest = hashlib.sha256()
    digest.update(f"usage-cache-v{CACHE_VERSION}\n".encode("utf-8"))
    digest.update(
        f"{RATE_INPUT_PER_MILLION}|{RATE_CACHED_PER_MILLION}|"
        f"{RATE_OUTPUT_PER_MILLION}|{CREDITS_PER_USD}|{tz_key}\n".encode("utf-8")
    )
    for root in sorted(str(root.resolve()) for root in roots):
        digest.update(root.encode("utf-8"))
        digest.update(b"\n")
    for path in list(files) + list(log_files or []):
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
        projects_raw = data.get("projects")
        projects = {
            str(key): UsageTotals.from_dict(value)
            for key, value in (projects_raw.items() if isinstance(projects_raw, dict) else [])
        }
        speeds_raw = data.get("speeds")
        speeds = {
            str(key): ModelSpeed.from_dict(value)
            for key, value in (speeds_raw.items() if isinstance(speeds_raw, dict) else [])
        }
    except Exception:
        return None
    return UsageReport(
        days=days,
        models=models,
        projects=projects,
        speeds=speeds,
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
        "projects": {key: value.to_dict() for key, value in report.projects.items()},
        "speeds": {key: value.to_dict() for key, value in report.speeds.items()},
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
# Client log speed samples
# ---------------------------------------------------------------------------
_LOG_LINE_TS = re.compile(
    r"^(\d{1,2}):(\d{2}):(\d{2})\s*([AaPp][Mm])?(?:\.(\d+))?"
)


def parse_log_line_timestamp(line: str) -> Optional[int]:
    """Parse the ``[MM/DD/YYYY, H:MM:SS AM.mmm]`` prefix of a client log line."""
    try:
        end = line.index("]")
        inside = line[1:end]
        date_part, time_part = inside.split(", ", 1)
        month, day, year = (int(part.strip()) for part in date_part.split("/"))
        match = _LOG_LINE_TS.match(time_part.strip())
        if not match:
            return None
        hour = int(match.group(1))
        minute = int(match.group(2))
        second = int(match.group(3))
        ampm = (match.group(4) or "").upper()
        millis_raw = match.group(5) or ""
        millis = int((millis_raw + "000")[:3]) if millis_raw else 0
        if ampm == "PM" and hour < 12:
            hour += 12
        elif ampm == "AM" and hour == 12:
            hour = 0
        dt = datetime(year, month, day, hour, minute, second, millis * 1000)
        return int(round(dt.timestamp() * 1000))
    except Exception:
        return None


def parse_speed_log_line(line: str) -> Optional[Dict[str, Any]]:
    """Parse one ``agent.model_call.completed`` client log line."""
    if "agent.model_call.completed" not in line:
        return None
    index = line.find('{"model"')
    if index < 0:
        index = line.find("{", line.find("agent.model_call.completed"))
    if index < 0:
        index = line.find("{")
    if index < 0:
        return None
    try:
        value = json.loads(line[index:].strip())
    except Exception:
        return None
    if not isinstance(value, dict):
        return None
    if value.get("event_name") != "agent.model_call.completed":
        return None
    result = value.get("result")
    if isinstance(result, str) and result.lower() != "success":
        return None
    model = value.get("model")
    if not isinstance(model, str) or not model.strip():
        return None
    output_tokens = _as_int(value.get("output_tokens", value.get("completion_tokens")))
    try:
        duration_ms = float(value.get("duration_ms") or 0.0)
        ttft_ms = float(
            value.get("time_to_first_token_ms", value.get("ttft_ms")) or 0.0
        )
    except (TypeError, ValueError):
        return None
    if output_tokens <= 0 or not math.isfinite(duration_ms) or duration_ms <= 0:
        return None
    if not math.isfinite(ttft_ms):
        ttft_ms = 0.0
    return {
        "model": model.strip(),
        "output_tokens": output_tokens,
        "duration_ms": duration_ms,
        "ttft_ms": max(0.0, ttft_ms),
        "timestamp_ms": parse_log_line_timestamp(line),
    }


def _collect_log_files(
    roots: Sequence[Path], today: date, max_days: int
) -> List[Path]:
    cutoff = today - timedelta(days=max_days)
    files: List[Path] = []
    date_re = re.compile(r"^\d{4}-\d{2}-\d{2}$")
    for root in roots:
        try:
            entries = list(root.iterdir())
        except OSError:
            continue
        for entry in entries:
            try:
                if not entry.is_dir() or not date_re.match(entry.name):
                    continue
                folder_date = date.fromisoformat(entry.name)
            except (OSError, ValueError):
                continue
            if folder_date < cutoff or folder_date > today:
                continue
            try:
                for item in entry.iterdir():
                    if item.is_file() and item.suffix.lower() == ".log":
                        files.append(item)
            except OSError:
                continue
    files.sort(key=lambda path: str(path).lower())
    return files


def _scan_log_file(path: Path, speeds: Dict[str, ModelSpeed]) -> None:
    try:
        with path.open("r", encoding="utf-8", errors="ignore") as handle:
            for line in handle:
                if "agent.model_call.completed" not in line:
                    continue
                sample = parse_speed_log_line(line)
                if sample is None:
                    continue
                model = sample["model"]
                speed = speeds.get(model)
                if speed is None:
                    speed = ModelSpeed()
                    speeds[model] = speed
                speed.add_sample(
                    sample["output_tokens"],
                    sample["duration_ms"],
                    sample["ttft_ms"],
                )
    except OSError:
        return


def _tail_last_speed_sample(path: Path) -> Optional[Dict[str, Any]]:
    tail_bytes = 512 * 1024
    try:
        with path.open("rb") as handle:
            handle.seek(0, os.SEEK_END)
            size = handle.tell()
            handle.seek(max(0, size - tail_bytes))
            data = handle.read()
    except OSError:
        return None
    text = data.decode("utf-8", errors="ignore")
    for line in reversed(text.splitlines()):
        if "agent.model_call.completed" not in line:
            continue
        sample = parse_speed_log_line(line)
        if sample is not None:
            return sample
    return None


def live_speed(
    log_roots: Optional[Union[str, Path, Sequence[Union[str, Path]]]] = None,
    now: Optional[datetime] = None,
) -> Optional[LiveSpeed]:
    """Read the tail of the newest client logs for a live speed sample."""
    if log_roots is None:
        roots = find_log_roots()
    elif isinstance(log_roots, (str, Path)):
        roots = [Path(log_roots)]
    else:
        roots = [Path(item) for item in log_roots]
    roots = [root for root in roots if root.is_dir()]
    if not roots:
        return None
    current = _local_now(now)
    today = current.date()
    now_ms = int(round(current.timestamp() * 1000))
    files = _collect_log_files(roots, today, 3)
    if not files:
        return None

    def mtime_ms(path: Path) -> int:
        try:
            return int(path.stat().st_mtime * 1000)
        except OSError:
            return 0

    files.sort(key=mtime_ms, reverse=True)
    best: Optional[tuple] = None
    for path in files[:8]:
        fallback = mtime_ms(path)
        sample = _tail_last_speed_sample(path)
        if sample is None:
            continue
        at_ms = sample.get("timestamp_ms") or fallback
        if best is None or at_ms > best[0]:
            best = (at_ms, sample)
    if best is None:
        return None
    at_ms, sample = best
    age_secs = max(0, now_ms - int(at_ms)) // 1000
    duration_ms = float(sample["duration_ms"])
    output_tokens = int(sample["output_tokens"])
    ttft = max(0.0, min(float(sample["ttft_ms"]), duration_ms))
    duration_s = duration_ms / 1000.0
    tokens_per_sec = output_tokens / duration_s if duration_s > 0 else 0.0
    generation_s = (duration_ms - ttft) / 1000.0
    generation_tps = (
        output_tokens / generation_s if generation_s > 0 else tokens_per_sec
    )
    return LiveSpeed(
        model=sample["model"],
        tokens_per_sec=tokens_per_sec,
        generation_tokens_per_sec=generation_tps,
        ttft_ms=int(round(ttft)),
        output_tokens=output_tokens,
        duration_ms=int(round(duration_ms)),
        age_secs=int(age_secs),
        active=age_secs <= LIVE_ACTIVE_SECS,
    )


def format_tps(value: Any) -> str:
    try:
        number = float(value or 0.0)
    except (TypeError, ValueError):
        return "0.0"
    if not math.isfinite(number) or number <= 0:
        return "0.0"
    if number >= 100:
        return f"{number:.0f}"
    return f"{number:.1f}"



def scan_usage(
    projects_roots: Optional[Union[str, Path, Sequence[Union[str, Path]]]] = None,
    *,
    now: Optional[datetime] = None,
    tz=None,
    use_cache: bool = True,
    cache_path: Optional[Union[str, Path]] = None,
    log_roots: Optional[Union[str, Path, Sequence[Union[str, Path]]]] = None,
) -> UsageReport:
    """Scan local transcripts and return daily/model usage totals.

    ``projects_roots`` defaults to the intl and domestic WorkBuddy ``projects``
    folders under the current home directory.  Missing roots are reported in
    ``missing_roots`` rather than raising.
    """
    roots = _normalize_roots(projects_roots)
    existing = [root for root in roots if root.is_dir()]
    missing = [str(root) for root in roots if not root.is_dir()]

    if log_roots is None:
        effective_log_roots = find_log_roots() if projects_roots is None else []
    elif isinstance(log_roots, (str, Path)):
        effective_log_roots = [Path(log_roots)]
    else:
        effective_log_roots = [Path(item) for item in log_roots]
    effective_log_roots = [root for root in effective_log_roots if root.is_dir()]
    today = _local_now(now).date()
    log_files = _collect_log_files(effective_log_roots, today, LOG_SCAN_DAYS)

    files = _transcript_files(existing)
    tz_key = _tz_cache_key(tz, now)
    fingerprint = _fingerprint(existing, files, tz_key, log_files)
    cache_file = Path(cache_path) if cache_path is not None else default_cache_path()

    if use_cache and existing:
        cached = _load_cache(cache_file, fingerprint)
        if cached is not None:
            cached.missing_roots = missing
            return cached

    days: Dict[str, UsageTotals] = {}
    models: Dict[str, UsageTotals] = {}
    projects: Dict[str, UsageTotals] = {}
    speeds: Dict[str, ModelSpeed] = {}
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
                    project_key = str(record.get("project") or "").strip()
                    if not project_key:
                        project_key = path.parent.name or "Unknown project"
                    project_totals = projects.get(project_key)
                    if project_totals is None:
                        project_totals = UsageTotals()
                        projects[project_key] = project_totals
                    _add_record(project_totals, record)
        except OSError:
            continue

    for log_path in log_files:
        _scan_log_file(log_path, speeds)

    report = UsageReport(
        days=days,
        models=models,
        projects=projects,
        speeds=speeds,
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
