#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Unit tests for the usage dashboard aggregator (gui_app/utils/usage_stats.py).

Offline tests: synthetic transcripts are written into temporary directories.
Called from ``tests/run_tests.py`` via ``dashboard_tests(check, ROOT)``.
"""

import json
import sys
import tempfile
from datetime import datetime, timedelta, timezone
from pathlib import Path

TZ = timezone(timedelta(hours=8))


def _ms(year, month, day, hour, minute=0, tz=TZ):
    return int(datetime(year, month, day, hour, minute, tzinfo=tz).timestamp() * 1000)


def _record(message_id, timestamp_ms, model="deepseek-v4.1-flash", credit=0,
            prompt=0, completion=0, cached=None, miss=None, session_id="sess-1"):
    raw = {
        "prompt_tokens": prompt,
        "completion_tokens": completion,
        "total_tokens": prompt + completion,
        "credit": credit,
    }
    if cached is not None:
        raw["prompt_cache_hit_tokens"] = cached
    if miss is not None:
        raw["prompt_cache_miss_tokens"] = miss
    return {
        "id": "row-" + message_id,
        "timestamp": timestamp_ms,
        "type": "message",
        "role": "assistant",
        "sessionId": session_id,
        "providerData": {
            "messageId": message_id,
            "model": model,
            "rawUsage": raw,
        },
    }


def _write_jsonl(path, lines):
    path.parent.mkdir(parents=True, exist_ok=True)
    chunks = []
    for line in lines:
        if isinstance(line, str):
            chunks.append(line)
        else:
            chunks.append(json.dumps(line, separators=(",", ":")))
    path.write_text("\n".join(chunks) + "\n", encoding="utf-8")


def dashboard_tests(check, root):
    print("\n[20] Usage dashboard statistics (usage_stats)")

    root = Path(root)
    if str(root) not in sys.path:
        sys.path.insert(0, str(root))
    for m in ("gui_app.utils.usage_stats",):
        sys.modules.pop(m, None)
    from gui_app.utils import usage_stats as us

    # --- 1) rate estimates and formatting ---
    check("estimate 1M uncached input",
          abs(us.estimate_credits(1_000_000, 0, 0) - 17.6617) < 1e-6,
          str(us.estimate_credits(1_000_000, 0, 0)))
    check("estimate 1M cached input",
          abs(us.estimate_credits(0, 1_000_000, 0) - 0.375) < 1e-6)
    check("estimate 1M output",
          abs(us.estimate_credits(0, 0, 1_000_000) - 69.8309) < 1e-6)
    check("estimate mixed tokens",
          abs(us.estimate_credits(1_000_000, 1_000_000, 1_000_000)
              - (17.6617 + 0.375 + 69.8309)) < 1e-6)
    check("estimate clamps negative tokens",
          us.estimate_credits(-5, -10, -20) == 0)
    check("format tokens compacts K/M/B",
          us.format_tokens(999) == "999"
          and us.format_tokens(1500) == "1.5K"
          and us.format_tokens(2_500_000) == "2.5M"
          and us.format_tokens(24_800_000_000) == "24.80B",
          f"{us.format_tokens(1500)} {us.format_tokens(2_500_000)} {us.format_tokens(24_800_000_000)}")
    check("format credits trims small values and rounds large ones",
          us.format_credits(0) == "0"
          and us.format_credits(12.34) == "12.34"
          and us.format_credits(0.123) == "0.123"
          and us.format_credits(1234.6) == "1,235",
          f"{us.format_credits(12.34)} {us.format_credits(1234.6)}")
    check("format usd adds dollar sign and separators",
          us.format_usd(1234.5) == "$1,234.50" and us.format_usd(0) == "$0.00")

    # --- 2) record extraction ---
    rec = us.extract_usage_record(_record(
        "m1", _ms(2026, 12, 21, 10), credit=2.5, prompt=1_000_000,
        completion=200, cached=600_000, miss=400_000))
    check("extract usage record keeps tokens, credit and model",
          rec is not None
          and rec["message_id"] == "m1"
          and rec["model"] == "deepseek-v4.1-flash"
          and rec["uncached_tokens"] == 400_000
          and rec["cached_tokens"] == 600_000
          and rec["output_tokens"] == 200
          and rec["credit"] == 2.5, str(rec))

    alt = {
        "id": "m-alt",
        "timestamp": _ms(2026, 12, 21, 10),
        "providerData": {
            "rawUsage": {
                "prompt_tokens": 1000,
                "completion_tokens": 50,
                "cache_read_input_tokens": 250,
                "credit": 0,
            }
        },
    }
    rec_alt = us.extract_usage_record(alt)
    check("extract falls back to cache_read_input_tokens and prompt minus cache",
          rec_alt is not None
          and rec_alt["cached_tokens"] == 250
          and rec_alt["uncached_tokens"] == 750
          and rec_alt["output_tokens"] == 50,
          str(rec_alt))

    details = {
        "id": "m-details",
        "timestamp": _ms(2026, 12, 21, 10),
        "providerData": {
            "rawUsage": {
                "prompt_tokens": 1000,
                "completion_tokens": 10,
                "prompt_tokens_details": {"cached_tokens": 400},
                "credit": "1.25",
            }
        },
    }
    rec_details = us.extract_usage_record(details)
    check("extract falls back to prompt_tokens_details and parses string credit",
          rec_details is not None
          and rec_details["cached_tokens"] == 400
          and rec_details["uncached_tokens"] == 600
          and rec_details["credit"] == 1.25,
          str(rec_details))

    bad_cases = [
        None,
        [],
        {"timestamp": _ms(2026, 12, 21, 10)},
        {"timestamp": True, "providerData": {"rawUsage": {}}},
        {"timestamp": "123", "providerData": {"rawUsage": {}}},
        {"timestamp": 0, "providerData": {"rawUsage": {}}},
        {"timestamp": _ms(2026, 12, 21, 10), "providerData": {"rawUsage": []}},
    ]
    check("extract rejects malformed records",
          all(us.extract_usage_record(case) is None for case in bad_cases))
    nan_rec = us.extract_usage_record({
        "id": "m-nan",
        "timestamp": _ms(2026, 12, 21, 10),
        "providerData": {"rawUsage": {"credit": float("nan")}},
    })
    check("extract sanitizes non-finite credit to zero",
          nan_rec is not None and nan_rec["credit"] == 0.0, str(nan_rec))

    # --- 3) totals arithmetic ---
    a = us.UsageTotals(calls=2, paid_calls=1, free_calls=1, credits_used=5.5,
                       free_value=11.7, uncached_tokens=10, cached_tokens=20,
                       output_tokens=30)
    b = us.UsageTotals(calls=1, free_calls=1, free_value=1.17,
                       uncached_tokens=1, cached_tokens=2, output_tokens=3)
    merged = a.merged(b)
    check("totals merge adds every counter",
          merged.calls == 3 and merged.paid_calls == 1 and merged.free_calls == 2
          and merged.credits_used == 5.5
          and abs(merged.free_value - 12.87) < 1e-9
          and merged.uncached_tokens == 11 and merged.cached_tokens == 22
          and merged.output_tokens == 33, str(merged))
    check("totals expose token totals, credit total and saved usd",
          merged.total_tokens == 66
          and abs(merged.total_credits - 18.37) < 1e-9
          and abs(merged.saved_usd - 12.87 / us.CREDITS_PER_USD) < 1e-9
          and abs(merged.paid_usd - 5.5 / us.CREDITS_PER_USD) < 1e-9)
    roundtrip = us.UsageTotals.from_dict(merged.to_dict())
    check("totals survive a dict round trip", roundtrip == merged)

    # --- 4) scan, dedupe, day/model grouping and periods ---
    tmp = tempfile.TemporaryDirectory()
    try:
        projects = Path(tmp.name) / "projects"
        now = datetime(2026, 12, 21, 12, 0, tzinfo=TZ)

        row_today_free = _record(
            "mid-1", _ms(2026, 12, 21, 10), model="deepseek-v4.1-flash",
            credit=0, prompt=1_000_000, completion=0, cached=0, miss=1_000_000)
        row_today_paid = _record(
            "mid-2", _ms(2026, 12, 21, 11), model="deepseek-v4.1-flash-sg",
            credit=5.5, prompt=1_000_000, completion=0, cached=0, miss=1_000_000)
        row_yesterday = _record(
            "mid-3", _ms(2026, 12, 20, 9), model="deepseek-v4.1-flash",
            credit=0, prompt=1100, completion=100, cached=500, miss=600)
        row_old = _record(
            "mid-4", _ms(2026, 11, 1, 9), model="deepseek-v4.1-flash",
            credit=0, prompt=1_000_000, completion=0, cached=1_000_000, miss=0)

        _write_jsonl(projects / "ws-a" / "sess-a.jsonl", [
            row_today_free,
            "not json at all",
            {"type": "message", "role": "user", "content": [{"type": "input_text"}]},
            row_yesterday,
            {"providerData": {"rawUsage": {"credit": 99}}},   # missing timestamp
        ])
        # Copy of the same first call under a different session id must be ignored.
        _write_jsonl(projects / "ws-b" / "sess-b.jsonl", [
            dict(row_today_free, sessionId="sess-copy"),
            row_today_paid,
            row_old,
        ])

        cache_file = Path(tmp.name) / "cache" / "usage.json"
        report = us.scan_usage(projects, now=now, tz=TZ,
                               use_cache=True, cache_path=cache_file)
        check("scan reports all transcript files",
              report.files_scanned == 2, str(report.files_scanned))
        check("scan returns the existing root",
              report.roots == [str(projects)], str(report.roots))
        check("scanned results are not marked cached", report.from_cache is False)
        check("copy of the same message id is counted once",
              sum(t.calls for t in report.days.values()) == 4,
              str({k: v.calls for k, v in report.days.items()}))
        check("records without usable rawUsage are ignored",
              report.days["2026-12-21"].calls == 2,
              str(report.days["2026-12-21"]))

        today_t = report.days["2026-12-21"]
        yday_t = report.days["2026-12-20"]
        old_t = report.days["2026-11-01"]
        check("today free call is valued with the input rate and zero paid",
              today_t.calls == 2 and today_t.paid_calls == 1
              and today_t.free_calls == 1
              and abs(today_t.credits_used - 5.5) < 1e-9
              and abs(today_t.free_value - 17.6617) < 1e-6,
              str(today_t))
        check("yesterday free call uses uncached, cached and output rates",
              yday_t.calls == 1
              and abs(yday_t.free_value - us.estimate_credits(600, 500, 100)) < 1e-9,
              str(yday_t))
        check("old cached-only call uses the cached rate",
              abs(old_t.free_value - 0.375) < 1e-9, str(old_t))

        check("model breakdown keeps every model",
              report.models["deepseek-v4.1-flash"].calls == 3
              and report.models["deepseek-v4.1-flash"].free_calls == 3
              and report.models["deepseek-v4.1-flash-sg"].paid_calls == 1,
              str(report.models))
        model_rows = report.model_rows()
        check("model rows are sorted by total credit value",
              model_rows[0]["model"] == "deepseek-v4.1-flash",
              str([r["model"] for r in model_rows]))

        project_rows = report.project_rows()
        check("project breakdown groups transcripts by folder when cwd is absent",
              "ws-a" in report.projects and "ws-b" in report.projects
              and report.projects["ws-a"].calls == 2
              and report.projects["ws-b"].calls == 2
              and project_rows[0]["label"] in ("ws-a", "ws-b"),
              str({k: v.calls for k, v in report.projects.items()}))

        # --- 4b) project cwd + speed log parsing and live speed ---
        log_dir = Path(tmp.name) / "logs"
        (log_dir / "2026-12-21").mkdir(parents=True, exist_ok=True)
        speed_line = (
            "[12/21/2026, 10:00:00 AM.500] [Info] [pid=1] "
            "{\"model\":\"kimi-k3.2-flash\",\"time_to_first_token_ms\":1000,"
            "\"output_tokens\":200,\"duration_ms\":4000,\"result\":\"success\","
            "\"event_name\":\"agent.model_call.completed\"}"
        )
        (log_dir / "2026-12-21" / "client.log").write_text(
            speed_line + "\n" + speed_line.replace('"success"', '"failed"') + "\n",
            encoding="utf-8",
        )
        speed_sample = us.parse_speed_log_line(speed_line)
        check("client log speed line parses model, tokens, duration and ttft",
              speed_sample is not None
              and speed_sample["model"] == "kimi-k3.2-flash"
              and speed_sample["output_tokens"] == 200
              and speed_sample["duration_ms"] == 4000.0
              and speed_sample["ttft_ms"] == 1000.0
              and speed_sample["timestamp_ms"] is not None,
              str(speed_sample))
        check("failed client log calls are ignored",
              us.parse_speed_log_line(speed_line.replace('"success"', '"failed"')) is None)
        check("format_tps rounds values",
              us.format_tps(50.0) == "50.0" and us.format_tps(123.4) == "123"
              and us.format_tps(float("nan")) == "0.0")

        cwd_project = _record(
            "mid-cwd", _ms(2026, 12, 21, 11, 45), model="kimi-k3.2-flash",
            credit=1.0, prompt=500, completion=100,
        )
        cwd_project["cwd"] = "C:\\work\\alpha"
        cwd_projects = Path(tmp.name) / "cwdproj"
        _write_jsonl(cwd_projects / "ws-c" / "sess-c.jsonl", [cwd_project])
        speed_report = us.scan_usage(
            cwd_projects, now=now, tz=TZ, use_cache=False, log_roots=log_dir
        )
        check("scan extracts cwd into project rows",
              "C:\\work\\alpha" in speed_report.projects
              and speed_report.project_rows()[0]["label"] == "alpha"
              and speed_report.projects["C:\\work\\alpha"].calls == 1,
              str(list(speed_report.projects)))
        check("scan aggregates per-model speed from client logs",
              "kimi-k3.2-flash" in speed_report.speeds
              and speed_report.speeds["kimi-k3.2-flash"].calls == 1
              and abs(speed_report.speeds["kimi-k3.2-flash"].tokens_per_sec - 50.0) < 1e-9
              and abs(speed_report.speeds["kimi-k3.2-flash"].generation_tokens_per_sec
                      - 200.0 / 3.0) < 1e-9
              and abs(speed_report.speeds["kimi-k3.2-flash"].avg_ttft_ms - 1000.0) < 1e-9,
              str(speed_report.speeds))

        live_dir = Path(tmp.name) / "live_logs"
        local_now = datetime.now().astimezone()
        stamp = local_now.strftime("%m/%d/%Y, %I:%M:%S %p") + ".500"
        live_line = speed_line.replace("12/21/2026, 10:00:00 AM.500", stamp)
        live_day = live_dir / local_now.date().isoformat()
        live_day.mkdir(parents=True, exist_ok=True)
        (live_day / "client.log").write_text(live_line + "\n", encoding="utf-8")
        live = us.live_speed(live_dir, now=local_now)
        check("live_speed reads the newest log tail",
              live is not None
              and live.model == "kimi-k3.2-flash"
              and live.active is True
              and abs(live.tokens_per_sec - 50.0) < 1e-9
              and abs(live.generation_tokens_per_sec - 200.0 / 3.0) < 1e-9
              and live.ttft_ms == 1000
              and live.output_tokens == 200,
              str(live))

        periods = report.period_totals(now)
        check("today period only includes today",
              periods["today"].calls == 2
              and abs(periods["today"].credits_used - 5.5) < 1e-9
              and abs(periods["today"].free_value - 17.6617) < 1e-6,
              str(periods["today"]))
        check("last 7 days includes today and yesterday",
              periods["week"].calls == 3, str(periods["week"]))
        check("last 30 days excludes the old November call",
              periods["month"].calls == 3, str(periods["month"]))
        check("lifetime includes every day",
              periods["lifetime"].calls == 4
              and periods["lifetime"].total_tokens == 3_001_200,
              str(periods["lifetime"]))
        check("lifetime saved dollars is free value divided by credits per dollar",
              abs(periods["lifetime"].saved_usd
                  - periods["lifetime"].free_value / us.CREDITS_PER_USD) < 1e-9)
        check("empty period returns zero totals",
              us.UsageReport().period_totals(now)["today"].calls == 0)

        # --- 5) cache reuse and invalidation ---
        check("scan writes the cache file", cache_file.exists())
        cached = us.scan_usage(projects, now=now, tz=TZ,
                               use_cache=True, cache_path=cache_file)
        check("unchanged transcripts reuse the cache",
              cached.from_cache is True
              and cached.period_totals(now)["lifetime"].calls == 4
              and cached.projects.get("ws-a") is not None
              and len(cached.projects) == len(report.projects))

        # Adding a record changes size/mtime and must trigger a rescan.
        _write_jsonl(projects / "ws-b" / "sess-b.jsonl", [
            dict(row_today_free, sessionId="sess-copy"),
            row_today_paid,
            row_old,
            _record("mid-5", _ms(2026, 12, 21, 11, 30),
                    model="hy4-flash-free", credit=0,
                    prompt=0, completion=1000, cached=0, miss=0),
        ])
        refreshed = us.scan_usage(projects, now=now, tz=TZ,
                                  use_cache=True, cache_path=cache_file)
        check("changed transcripts bypass the cache and include new data",
              refreshed.from_cache is False
              and refreshed.days["2026-12-21"].calls == 3
              and refreshed.days["2026-12-20"].calls == 1
              and refreshed.days["2026-11-01"].calls == 1
              and refreshed.models["hy4-flash-free"].calls == 1,
              str({k: v.calls for k, v in refreshed.days.items()}))

        # A corrupt cache must not break the dashboard.
        cache_file.write_text("{not json", encoding="utf-8")
        recovered = us.scan_usage(projects, now=now, tz=TZ,
                                  use_cache=True, cache_path=cache_file)
        check("corrupt cache falls back to a fresh scan",
              recovered.from_cache is False
              and recovered.days["2026-12-21"].calls == 3)

        # A cached report bucketed in another timezone must not be reused.
        tz_cache = Path(tmp.name) / "cache" / "tz-usage.json"
        tz_projects = Path(tmp.name) / "tzproj"
        boundary = _record("mid-tz", _ms(2026, 12, 21, 0, 30),
                           model="deepseek-v4.1-flash", credit=0,
                           prompt=1000, completion=0, cached=0, miss=1000)
        _write_jsonl(tz_projects / "s" / "tz.jsonl", [boundary])
        utc_report = us.scan_usage(tz_projects, tz=timezone.utc, use_cache=True,
                                   cache_path=tz_cache)
        check("first timezone scan writes a cache entry", utc_report.from_cache is False)
        local_report = us.scan_usage(tz_projects, tz=TZ, use_cache=True,
                                     cache_path=tz_cache)
        check("same instant groups by the requested local timezone",
              local_report.from_cache is False
              and "2026-12-20" in utc_report.days
              and "2026-12-21" in local_report.days,
              f"{list(utc_report.days)} vs {list(local_report.days)}")
        local_again = us.scan_usage(tz_projects, tz=TZ, use_cache=True,
                                    cache_path=tz_cache)
        check("timezone is part of the cache fingerprint",
              local_report.from_cache is False
              and local_again.from_cache is True
              and "2026-12-21" in local_again.days
              and "2026-12-20" in utc_report.days,
              f"local={local_report.from_cache} again={local_again.from_cache}")

        # --- 7) missing roots and home discovery ---
        missing_root = Path(tmp.name) / "does-not-exist"
        empty = us.scan_usage(missing_root, use_cache=True,
                              cache_path=Path(tmp.name) / "empty.json")
        check("missing root yields an empty report with missing_roots",
              not empty.days and not empty.models
              and empty.files_scanned == 0
              and str(missing_root) in empty.missing_roots,
              str(empty))
        check("missing root does not create a cache file",
              not (Path(tmp.name) / "empty.json").exists())

        home = Path(tmp.name) / "home"
        (home / ".workbuddy-ai" / "projects").mkdir(parents=True)
        (home / ".workbuddy" / "projects").mkdir(parents=True)
        roots = us.find_projects_roots(home)
        root_text = "|".join(str(p) for p in roots)
        check("home discovery finds intl and domestic projects folders",
              len(roots) == 2
              and all(p.is_dir() for p in roots)
              and ".workbuddy-ai" in root_text
              and ".workbuddy" in root_text,
              str(roots))
    finally:
        tmp.cleanup()


if __name__ == "__main__":
    _pass, _fail = [], []

    def _check(name, cond, detail=""):
        if cond:
            _pass.append(name)
        else:
            _fail.append(name)
            print("FAIL:", name, "|", detail)

    dashboard_tests(_check, Path(__file__).resolve().parent.parent)
    print("DASHBOARD TESTS: pass {} fail {}".format(len(_pass), len(_fail)))
    sys.exit(1 if _fail else 0)
