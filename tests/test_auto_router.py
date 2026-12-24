#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""自动换号路由（gui_app/utils/auto_router.py）的单元测试。

由 ``tests/run_tests.py`` 调用；全部在临时目录中运行，不触碰真实账号数据。
调用方式::

    from test_auto_router import router_tests
    router_tests(check, ROOT)
"""

import json
import os
import shutil
import sqlite3
import sys
import tempfile
import time
from datetime import datetime, timedelta, timezone
from pathlib import Path


def router_tests(check, root):
    """运行全部路由用例；``check(name, condition, detail='')`` 由调用方提供。"""
    from unittest import mock  # noqa: F401  (保留给后续需要打桩的用例)

    print("\n[18] 自动换号路由（auto_router）")

    root = Path(root)
    if str(root) not in sys.path:
        sys.path.insert(0, str(root))
    for m in ("gui_app.utils.auto_router", "gui_app.utils.bridge"):
        sys.modules.pop(m, None)
    from gui_app.utils import auto_router as ar
    from gui_app.utils.bridge import Bridge

    # --- 1) Free model id mapping (built-in fallback when no product config) ---
    # The real WorkBuddy product config discovers models dynamically; point at
    # an empty directory so legacy fallback names are deterministic here.
    fallback_dir = Path(tempfile.mkdtemp(prefix="wb-no-product-config-"))
    fallback_dir_str = str(fallback_dir)
    check("DeepSeek-V4.1-Flash free id",
          Bridge._free_model_key("deepseek-v4.1-flash", "intl", fallback_dir_str)
          == "deepseek-v4.1-flash")
    check("DeepSeek-SG paid id is excluded",
          Bridge._free_model_key("deepseek-v4.1-flash-sg", "intl", fallback_dir_str) is None)
    check("HY4 free and regular variants stay separate",
          Bridge._free_model_key("hy4-flash-free", "intl", fallback_dir_str) == "hy4-flash-free"
          and Bridge._free_model_key("hy4-flash", "intl", fallback_dir_str) == "hy4-flash")
    check("Unknown model maps to None",
          Bridge._free_model_key("gpt-5", "intl", fallback_dir_str) is None)
    shutil.rmtree(str(fallback_dir), ignore_errors=True)

    # --- 1b) WorkBuddy 5.13+ relocated auth directories ---
    with tempfile.TemporaryDirectory(prefix="wb-auth-dirs-") as td:
        tmp = Path(td)
        home = tmp / "home"
        local = tmp / "local"
        saved = tmp / "saved_accounts"
        labels_file = tmp / "labels.json"
        (home / ".workbuddy-ai" / "auth").mkdir(parents=True)
        (home / ".workbuddy" / "auth").mkdir(parents=True)
        (local / "CodeBuddyExtension" / "Data" / "Public" / "auth").mkdir(parents=True)

        def _info(uid, nick):
            return json.dumps({"account": {"uid": uid, "nickname": nick, "uin": "1"}})

        (home / ".workbuddy-ai" / "auth" / "workbuddy-desktop-ai.info").write_text(
            _info("u-new-active", "new@example.com"), encoding="utf-8")
        (home / ".workbuddy" / "auth" / "workbuddy-desktop-ai.2026-12-23T10-00-00Z.1.abc.info").write_text(
            _info("u-new-snap", "snap@example.com"), encoding="utf-8")
        (local / "CodeBuddyExtension" / "Data" / "Public" / "auth" / "workbuddy-desktop-ai.info").write_text(
            _info("u-legacy", "legacy@example.com"), encoding="utf-8")
        env = {"WORKBUDDY_MIGRATE_HOME": str(home), "LOCALAPPDATA": str(local)}
        with mock.patch.dict(os.environ, env, clear=False), \
                mock.patch.object(Bridge, "SAVED_ACCOUNTS_DIR", saved), \
                mock.patch.object(Bridge, "LABELS_FILE", labels_file):
            dirs = Bridge.get_auth_dirs("intl", None)
            check("WorkBuddy 5.13 auth dirs come first",
                  dirs[0] == home / ".workbuddy-ai" / "auth"
                  and dirs[1] == home / ".workbuddy" / "auth"
                  and dirs[-1] == local / "CodeBuddyExtension" / "Data" / "Public" / "auth",
                  str(dirs))
            accounts = Bridge.get_saved_accounts("intl", None)
            check("saved logins include relocated and legacy auth dirs",
                  set(accounts) == {"u-new-active", "u-new-snap", "u-legacy"},
                  str(sorted(accounts)))
            active_dir = Bridge.get_active_auth_dir("intl", None)
            check("active auth dir follows the 5.13 relocated login",
                  active_dir == home / ".workbuddy-ai" / "auth", str(active_dir))
            logout_marker = active_dir / "workbuddy-desktop-ai.info.logged-out"
            logout_marker.write_text("1", encoding="utf-8")
            ok, _msg, _email = Bridge.activate_account_files("u-new-snap", "intl", None)
            written = json.loads(
                (active_dir / "workbuddy-desktop-ai.info").read_text(encoding="utf-8"))
            legacy_written = json.loads(
                (local / "CodeBuddyExtension" / "Data" / "Public" / "auth"
                 / "workbuddy-desktop-ai.info").read_text(encoding="utf-8"))
            check("account activation writes to the relocated auth dir",
                  ok and written["account"]["uid"] == "u-new-snap"
                  and not logout_marker.exists()
                  and legacy_written["account"]["uid"] == "u-legacy")

    # --- 2) 配置加载会纠正非法值 ---
    cfg = ar.RouterConfig.from_dict({
        "model": "not-a-model", "edition": "xx",
        "poll_interval_sec": 1, "cooldown_sec": -5,
        "safety_margin": -3, "max_switches_per_day": 0,
    })
    check("非法模型回退到 DeepSeek", cfg.model == "deepseek-v4.1-flash")
    check("非法版本回退到 intl", cfg.edition == "intl")
    check("过小的轮询间隔被抬高", cfg.poll_interval_sec >= 10)
    check("负阈值/冷却时间归零",
          cfg.safety_margin == 0 and cfg.cooldown_sec == 0)
    check("0 switches/day means unlimited", cfg.max_switches_per_day == 0)
    check("negative switches/day is clamped to unlimited",
          ar.RouterConfig.from_dict({"max_switches_per_day": -5})
          .max_switches_per_day == 0)

    # The optional cap is a calendar-day count, not a rolling 24-hour window.
    now = time.time()
    midnight = datetime.fromtimestamp(now).replace(
        hour=0, minute=0, second=0, microsecond=0
    ).timestamp()
    day_state = ar.RouterState(history=[
        {"ts": midnight - 60, "to": "yesterday"},
        {"ts": midnight + 60, "to": "today-a"},
        {"ts": now - 30, "to": "today-b"},
        {"ts": now - 10, "event": "auto_continue"},
    ])
    check("daily switch count starts at local midnight",
          day_state.switch_count_today(now) == 2,
          str(day_state.switch_count_today(now)))
    check("daily count alias uses the same calendar day",
          day_state.switch_count_last_day(now) == 2)

    # --- 2b) resume/instant settings and launch plan ---
    cfg2 = ar.RouterConfig.from_dict({"debug_port": 1, "continue_prompt": 5})
    check("debug port is clamped into range", cfg2.debug_port == 1024)
    check("non-string continue prompt is dropped", cfg2.continue_prompt == "")

    default = ar.RouterConfig()
    check("instant log trigger is on by default", default.instant_trigger is True)
    check("chat restore and auto-continue are on by default",
          default.restore_chat is True and default.auto_continue is True)
    check("monitor auto-resume is opt-in",
          default.resume_monitor is False
          and ar.RouterConfig.from_dict({"resume_monitor": True}).resume_monitor is True)

    from gui_app.utils import client_control
    os.environ["WORKBUDDY_DEEPLINK_SCHEME"] = "workbuddy-ai"
    check("intl deep link targets the chat route",
          client_control.chat_deep_link("abc def", "intl")
          == "workbuddy-ai://chat/abc%20def")
    os.environ["WORKBUDDY_DEEPLINK_SCHEME"] = "workbuddy"
    check("domestic deep link targets the chat route",
          client_control.chat_deep_link("abc def", "domestic")
          == "workbuddy://chat/abc%20def")
    os.environ.pop("WORKBUDDY_DEEPLINK_SCHEME", None)

    with mock.patch.object(client_control.platform, "system", return_value="Windows"), \
            mock.patch.object(client_control, "_windows_scheme_registered",
                              side_effect=lambda s: s == "workbuddy-ai"):
        check("registered workbuddy-ai handler selects the intl scheme",
              client_control.deep_link_scheme("") == "workbuddy-ai")
    with mock.patch.object(client_control.platform, "system", return_value="Windows"), \
            mock.patch.object(client_control, "_windows_scheme_registered",
                              side_effect=lambda s: s == "workbuddy"):
        check("registered workbuddy handler selects the domestic scheme",
              client_control.deep_link_scheme("") == "workbuddy")

    # --- 2c) auto-continue waits for the reopened chat to finish loading ---
    check("probe readiness requires loaded history and ready input",
          client_control._probe_ready({
              "hasComposer": True, "paneReady": True,
              "inputDisabled": False, "historyReady": True,
          }) is True
          and client_control._probe_ready({
              "hasComposer": True, "paneReady": True,
              "inputDisabled": False, "historyReady": False,
          }) is False
          and client_control._probe_ready({
              "hasComposer": True, "paneReady": False,
              "inputDisabled": False, "historyReady": True,
          }) is False
          and client_control._probe_ready({
              "hasComposer": True, "paneReady": True,
              "inputDisabled": True, "historyReady": True,
          }) is False)
    check("target matching requires the composer's own conversation id",
          client_control._matches_target(
              {"conversationId": "sess-1", "rootId": "sess-1",
               "conversationIds": ["sess-1"]}, "sess-1") is True
          and client_control._matches_target(
              {"conversationId": "other", "rootId": "sess-1",
               "conversationIds": ["sess-1", "other"]}, "sess-1") is False)

    from types import SimpleNamespace
    import gui_app.utils.cdp as cdp_mod

    class FakeClock:
        def __init__(self):
            self.now = 1000.0

        def time(self):
            return self.now

        def sleep(self, seconds):
            self.now += max(0.0, float(seconds))

    def run_fake_continue(probe_sequence, conversation_id="sess-1", timeout=30.0):
        clock = FakeClock()
        events = []
        prompt = "Continue the interrupted task."
        state = {"probe_calls": 0, "text": "", "sent": None}

        class FakeSession:
            def __init__(self, *_args, **_kwargs):
                pass

            def call(self, method, params=None, timeout=None):
                if (method == "Input.dispatchKeyEvent" and params
                        and params.get("type") == "keyUp" and state["text"]):
                    state["sent"] = state["text"]
                    state["text"] = ""
                    events.append(("sent", state["probe_calls"]))
                return {}

            def evaluate(self, script, timeout=None):
                if script is client_control._PROBE_JS:
                    idx = min(state["probe_calls"], len(probe_sequence) - 1)
                    state["probe_calls"] += 1
                    ready = bool(probe_sequence[idx])
                    events.append(("probe", ready))
                    return {
                        "hasComposer": True,
                        "composerText": state["text"],
                        "conversationId": conversation_id,
                        "rootId": conversation_id,
                        "conversationIds": [conversation_id],
                        "paneReady": ready,
                        "inputDisabled": not ready,
                        "historyHydrating": "false" if ready else "true",
                        "historyBusy": "false" if ready else "true",
                        "historyReveal": "revealed" if ready else "hydrating",
                        "historyReady": ready,
                        "documentTextLength": 120 if ready else 0,
                        "readyForInput": ready,
                        "streaming": False,
                    }
                if "__taskDeeplinkPrefillIntent$" in script:
                    events.append(("prefill", state["probe_calls"]))
                    state["text"] = prompt
                    return "channel"
                if "insertText" in script:
                    state["text"] = prompt
                    return prompt
                if "createRange" in script:
                    return "focused"
                if "dispatchEvent(event)" in script:
                    return "enter"
                if "match.click()" in script:
                    return "clicked"
                return ""

            def close(self):
                pass

        fake_page = {"webSocketDebuggerUrl": "ws://fake"}
        with mock.patch.object(client_control, "time",
                               SimpleNamespace(time=clock.time, sleep=clock.sleep)), \
                mock.patch.object(client_control, "open_conversation",
                                  return_value=(True, "mocked")), \
                mock.patch.object(cdp_mod, "wait_for_page", return_value=fake_page), \
                mock.patch.object(cdp_mod, "CDPSession", FakeSession):
            result = client_control.send_continue_prompt(
                prompt, session_id="sess-1", port=1, timeout=timeout
            )
        return result, events, state, prompt

    (ok, detail), events, state, prompt = run_fake_continue([False] * 8 + [True])
    prefill_idx = next((i for i, e in enumerate(events) if e[0] == "prefill"), None)
    check("auto-continue waits for hydration before filling the composer",
          ok is True and state["sent"] == prompt
          and prefill_idx is not None
          and any(e[0] == "probe" and e[1] for e in events[:prefill_idx]),
          f"{ok} {detail} {events[:14]}")
    first_ready_idx = next(
        (i for i, e in enumerate(events) if e[0] == "probe" and e[1]), len(events)
    )
    check("no composer changes happen during the loading phase",
          first_ready_idx > 0
          and all(e[0] == "probe" and e[1] is False
                  for e in events[:first_ready_idx])
          and (prefill_idx or 0) > first_ready_idx,
          f"ready={first_ready_idx} prefill={prefill_idx} {events[:14]}")

    (ok, detail), events, state, _prompt = run_fake_continue([False] * 1000, timeout=10.0)
    check("auto-continue refuses to send when loading never finishes",
          ok is False and "did not finish loading" in detail
          and not any(e[0] in ("prefill", "sent") for e in events),
          f"{ok} {detail}")

    (ok, detail), events, state, _prompt = run_fake_continue(
        [True], conversation_id="other-chat", timeout=10.0
    )
    check("auto-continue never sends into a different conversation",
          ok is False and "did not open" in detail
          and not any(e[0] in ("prefill", "sent") for e in events),
          f"{ok} {detail}")

    expected_link = client_control.chat_deep_link("sess-1", "intl")
    args, env, cont = ar.build_launch_plan(default, "sess-1", "sess-1", True)
    check("launch plan reopens the conversation",
          args == [expected_link], str(args))
    check("launch plan enables the debug port",
          env.get("WORKBUDDY_REMOTE_DEBUGGING_PORT") == "9333", str(env))
    check("launch plan resumes the same conversation", cont is True)

    args, env, cont = ar.build_launch_plan(default, "sess-1", "other", True)
    check("no continue message when the 429 came from another chat",
          cont is False and not env, f"{env} {cont}")

    args, env, cont = ar.build_launch_plan(default, "sess-1", "", False)
    check("no continue message for an idle conversation", cont is False)

    off = ar.RouterConfig(restore_chat=False)
    args, env, cont = ar.build_launch_plan(off, "sess-1", "sess-1", True)
    check("chat restore can be disabled", args == [] and cont is False, str(args))

    # --- 3) 额度证据：cap 文件本身不算用尽，必须匹配真实的 429 ---
    tmp = Path(tempfile.mkdtemp(prefix="wb-router-"))
    try:
        uid = "aaaaaaaa-1111-2222-3333-444444444444"
        scoped = tmp / f"storage/user-{uid}-personal/scoped/deadbeef"
        scoped.mkdir(parents=True)
        log_dir = tmp / "logs" / datetime.now().strftime("%Y-%m-%d")
        log_dir.mkdir(parents=True)
        log_file = log_dir / "workspace__test.log"
        cap_file = scoped / "model-rate-limit-cap"
        reset_at = int((time.time() + 3 * 3600) * 1000)

        def write_cap(payload):
            cap_file.write_text(json.dumps(payload), encoding="utf-8")

        def write_quota_log(offset_sec=0, reset_ms=None):
            reset_ms = reset_ms if reset_ms is not None else reset_at
            stamp = datetime.fromtimestamp(
                cap_file.stat().st_mtime + offset_sec
            ).strftime("%m/%d/%Y, %I:%M:%S %p")
            msg_reset = datetime.fromtimestamp(
                reset_ms / 1000, tz=timezone(timedelta(hours=8))
            ).strftime("%Y-%m-%d %H:%M:%S")
            log_file.write_text(
                '[%s.100] [Error] [pid=1] {"model":"deepseek-v4.1-flash",'
                '"error_category":"quota","http_status_code":429,'
                '"conversation_id":"c1"}\n'
                '[%s.200] [Info] [pid=1] [Interruption] Catch block entered, error: '
                '429 usage exceeds frequency limit, but don\'t worry, your usage will '
                'reset at %s UTC+8, alternatively, you can switch to the other models '
                'to continue using it.\n' % (stamp, stamp, msg_reset),
                encoding="utf-8",
            )

        account_cap = {f"{uid}\u0000personal": {"deepseek-v4.1-flash": {"resetAt": reset_at}}}
        write_cap(account_cap)
        state = Bridge.get_account_quota(uid, "intl", str(tmp))["models"]["deepseek-v4.1-flash"]
        check("cap 文件本身不算用尽", state["is_capped"] is False, str(state))
        check("cap 文件仍上报存在与重置时间",
              state["cap_present"] is True and bool(state["reset_dt_str"]), str(state))

        write_quota_log(0)
        state = Bridge.get_account_quota(uid, "intl", str(tmp))["models"]["deepseek-v4.1-flash"]
        check("同一时刻的真实 429 才判为用尽", state["is_capped"] is True, str(state))
        check("429 提供重置时间", bool(state["reset_friendly"]), str(state))
        check("matched 429 carries its event timestamp",
              isinstance(state.get("evidence_ts_ms"), (int, float))
              and state.get("evidence_ts_ms", 0) > 0, str(state))

        # 移交会话后客户端会把旧 cap 写给新账号；此时 429 已经很早，必须忽略。
        write_quota_log(-600)
        state = Bridge.get_account_quota(uid, "intl", str(tmp))["models"]["deepseek-v4.1-flash"]
        check("晚于 429 才写入的 cap 不算用尽", state["is_capped"] is False, str(state))

        # 数字 remaining 仍然优先
        write_cap({f"{uid}\u0000personal": {"deepseek-v4.1-flash": {"remaining": 0}}})
        state = Bridge.get_account_quota(uid, "intl", str(tmp))["models"]["deepseek-v4.1-flash"]
        check("remaining=0 视为用尽", state["is_capped"] is True and state["remaining"] == 0)

        write_cap({f"{uid}\u0000personal": {"deepseek-v4.1-flash": {"remaining": 7}}})
        state = Bridge.get_account_quota(uid, "intl", str(tmp))["models"]["deepseek-v4.1-flash"]
        check("remaining>0 视为可用", state["is_capped"] is False and state["remaining"] == 7)

        # 当前客户端按 scope 存桶，文件内容直接是 {modelId: bucket}（没有账号外层）
        write_cap({
            "hy4flash-free": {"resetAt": reset_at, "optedIn": True},
            "deepseek-v4.1-flash": {"resetAt": reset_at},
        })
        models = Bridge.get_account_quota(uid, "intl", str(tmp))["models"]
        check("扁平 cap 布局可识别 DeepSeek",
              models["deepseek-v4.1-flash"]["cap_present"] is True)
        check("扁平 cap 布局可识别 HY4-Flash",
              models["hy4-flash-free"]["cap_present"] is True)

        # 大日志：早期 429 不能被“只读尾部”漏掉（回归用例）
        big = log_dir / "workspace__big.log"
        stamp_fmt = "%m/%d/%Y, %I:%M:%S %p"

        def quota_pair(ts_sec, reset_ms):
            stamp = datetime.fromtimestamp(ts_sec).strftime(stamp_fmt)
            msg_reset = datetime.fromtimestamp(
                reset_ms / 1000, tz=timezone(timedelta(hours=8))
            ).strftime("%Y-%m-%d %H:%M:%S")
            return (
                '[%s.100] [Error] [pid=1] {"model":"deepseek-v4.1-flash",'
                '"error_category":"quota","http_status_code":429}\n'
                '[%s.200] [Info] [pid=1] 429 usage exceeds frequency limit, '
                'your usage will reset at %s UTC+8.\n'
                % (stamp, stamp, msg_reset)
            )

        early_reset = int((time.time() + 3_600) * 1000)
        late_reset = int((time.time() + 7_200) * 1000)
        with open(big, "w", encoding="utf-8") as fh:
            fh.write(quota_pair(time.time() - 7_200, early_reset))
            for _ in range(4_000):  # 约 800 KB 填充，超过旧的 512 KB 尾部窗口
                fh.write("[pad] " + "x" * 180 + "\n")
            fh.write(quota_pair(time.time() - 60, late_reset))

        big_events = [
            e for e in Bridge.get_quota_events("deepseek-v4.1-flash", custom_dir=str(tmp))
            if e["file"].endswith("workspace__big.log")
        ]
        check("大日志中的早期 429 不被截断", len(big_events) == 2, str(big_events))
        check("大日志中的 429 都带重置时间",
              all(e.get("reset_at") for e in big_events), str(big_events))

        # 半行写入：分两次扫描仍要能识别（回归：跨块的行不能丢）
        partial = log_dir / "workspace__partial.log"
        p_stamp = datetime.fromtimestamp(time.time() - 300).strftime(stamp_fmt)
        p_reset = datetime.fromtimestamp(
            (time.time() + 5_400), tz=timezone(timedelta(hours=8))
        ).strftime("%Y-%m-%d %H:%M:%S")
        ev_line = (
            '[%s.100] [Error] [pid=1] {"model":"deepseek-v4.1-flash",'
            '"error_category":"quota","http_status_code":429}\n' % p_stamp
        )
        rs_line = (
            '[%s.200] [Info] [pid=1] 429 usage exceeds frequency limit, '
            'your usage will reset at %s UTC+8.\n' % (p_stamp, p_reset)
        )
        half = len(ev_line) // 2
        partial.write_text(ev_line[:half], encoding="utf-8")
        Bridge.get_quota_events("deepseek-v4.1-flash", custom_dir=str(tmp))
        with open(partial, "a", encoding="utf-8") as fh:
            fh.write(ev_line[half:] + rs_line)
        p_events = [
            e for e in Bridge.get_quota_events("deepseek-v4.1-flash", custom_dir=str(tmp))
            if e["file"].endswith("workspace__partial.log")
        ]
        check("跨块写入的 429 仍能识别",
              len(p_events) == 1 and bool(p_events[0].get("reset_at")), str(p_events))

        # cap 与 429 的匹配规则
        events = [{"ts_ms": 1_000_000, "reset_at": 5_000_000}]
        check("时间接近且重置时间一致才算匹配",
              Bridge.match_cap_event(events, 1_008_000, 5_000_000) is not None)
        check("时间相隔太远的 429 不匹配",
              Bridge.match_cap_event(events, 1_011_000, 5_000_000) is None)
        check("重置时间不一致的 429 不匹配",
              Bridge.match_cap_event(events, 1_008_000, 9_000_000) is None)
        check("handoff copy rewritten ~21s later no longer matches",
              Bridge.match_cap_event(events, 1_021_500, 5_000_000) is None)

        # --- 3b) 事件驱动：日志出现新的 429 时监控指纹必须变化 ---
        watch_cfg = ar.RouterConfig(
            model="deepseek-v4.1-flash", custom_dir=str(tmp), instant_trigger=True
        )
        watch_router = ar.AccountRouter(watch_cfg)
        watch_router.current_account = lambda: ("", "")  # type: ignore[assignment]
        key_before = watch_router.watch_key()
        watch_log = log_dir / "workspace__watch.log"
        watch_stamp = datetime.now().strftime("%m/%d/%Y, %I:%M:%S %p")
        watch_log.write_text(
            '[%s.100] [Error] [pid=1] {"model":"deepseek-v4.1-flash",'
            '"error_category":"quota","http_status_code":429,'
            '"conversation_id":"conv-watch"}\n' % watch_stamp,
            encoding="utf-8",
        )
        key_after = watch_router.watch_key()
        check("log watcher notices a new quota error", key_before != key_after,
              f"{key_before} vs {key_after}")
        watch_events = Bridge.get_quota_events("deepseek-v4.1-flash", custom_dir=str(tmp))
        check("quota event carries the conversation id",
              watch_events[-1].get("conversation_id") == "conv-watch",
              str(watch_events[-1]))
        check("live event helper picks the newest matching record",
              (ar.AccountRouter._latest_live_event(
                  [{"ts_ms": 1_000}, {"ts_ms": 9_000}], 10_000, 500) or {}).get("ts_ms") == 9_000)

        # --- 4) 决策：当前账号用尽 → 选剩余最多且不在冷却的账号 ---
        accounts = [
            {"uid": "cur", "email": "cur@x", "mtime": 3, "is_current": True,
             "quota": {"models": {"deepseek-v4.1-flash": {"is_capped": True, "remaining": None}}}},
            {"uid": "near", "email": "near@x", "mtime": 2,
             "quota": {"models": {"deepseek-v4.1-flash": {"is_capped": False, "remaining": 2}}}},
            {"uid": "best", "email": "best@x", "mtime": 1,
             "quota": {"models": {"deepseek-v4.1-flash": {"is_capped": False, "remaining": 9}}}},
            {"uid": "dead", "email": "dead@x", "mtime": 5,
             "quota": {"models": {"deepseek-v4.1-flash": {"is_capped": True, "remaining": None}}}},
        ]
        cfg = ar.RouterConfig(model="deepseek-v4.1-flash", resume_session=False, dry_run=True)
        router = ar.AccountRouter(cfg)
        router.state.save = lambda *a, **k: None  # type: ignore[assignment]
        router.current_account = lambda: ("cur", "cur@x")  # type: ignore[assignment]
        router.accounts = lambda: accounts  # type: ignore[assignment]
        router.state.history = []
        router.state.last_switch = {}

        decision = router.evaluate()
        check("额度用尽时建议切换", decision["action"] == "switch")
        check("优先选择剩余最多的账号", decision.get("target_uid") == "best", str(decision))
        check("用尽账号不会成为候选",
              [c["uid"] for c in decision.get("candidates") or []] == ["best", "near"],
              str(decision.get("candidates")))

        # The cap is off by default; many earlier switches today must not block.
        router.state.history = [
            {"ts": time.time() - 60, "to": "earlier"} for _ in range(40)
        ]
        decision = router.evaluate()
        check("disabled daily switch cap never blocks a needed switch",
              decision["action"] == "switch", str(decision))
        router.state.history = []

        # 冷却中的账号应被跳过
        router.state.last_switch["best"] = time.time()
        cfg.cooldown_sec = 300
        decision = router.evaluate()
        check("冷却中的账号被跳过", decision.get("target_uid") == "near", str(decision))

        # 全部账号的免费额度都用尽 → 回退到付费积分（余额未知时视为可用）
        for acc in accounts:
            acc["quota"]["models"]["deepseek-v4.1-flash"] = {"is_capped": True, "remaining": None}
        decision = router.evaluate()
        check("所有账号免费额度用尽时回退到付费积分",
              decision["action"] == "switch"
              and decision.get("credit_target") is True
              and decision.get("target_model") == "deepseek-v4.1-flash-sg",
              str({k: decision.get(k) for k in
                   ("action", "target_uid", "target_model", "credit_target", "reason")}))

        # 所有账号的积分都低于 10 → 不再切换
        router.invalidate_credit_cache()
        router._credit_provider = lambda saved: [
            {"uid": uid, "email": uid + "@x", "balance": "3", "balance_ok": True}
            for uid in ("cur", "near", "best", "dead")
        ]
        decision = router.evaluate()
        check("所有账号免费额度用尽且积分不足时不再切换",
              decision["action"] == "none"
              and "at least 10 credits" in decision.get("reason", ""),
              str(decision))
        router._credit_provider = None
        router.invalidate_credit_cache()

        # 当前账号可用 → stay
        accounts[0]["quota"]["models"]["deepseek-v4.1-flash"] = {"is_capped": False, "remaining": 5}
        decision = router.evaluate()
        check("当前账号有额度时不切换", decision["action"] == "stay", str(decision))

        # --- 4b) 当前账号在激活后出现真实 429 → 判为用尽 ---
        now_ms = time.time() * 1000

        def fresh_quota():
            return {"models": {"deepseek-v4.1-flash": {
                "is_capped": False, "remaining": None, "status": "available",
            }}}

        quota = fresh_quota()
        router._apply_live_quota_error(
            quota, [{"ts_ms": now_ms - 5_000, "reset_at": now_ms + 3_600_000}],
            now_ms, now_ms - 60_000,
        )
        check("激活后的真实 429 判为用尽",
              quota["models"]["deepseek-v4.1-flash"]["is_capped"] is True)

        quota = fresh_quota()
        router._apply_live_quota_error(
            quota, [{"ts_ms": now_ms - 120_000, "reset_at": now_ms + 3_600_000}],
            now_ms, now_ms - 60_000,
        )
        check("激活之前的 429 被忽略",
              quota["models"]["deepseek-v4.1-flash"]["is_capped"] is False)

        quota = fresh_quota()
        router._apply_live_quota_error(
            quota, [{"ts_ms": now_ms - 5_000, "reset_at": now_ms - 1_000}],
            now_ms, now_ms - 60_000,
        )
        check("重置时间已过的 429 不再触发切换",
              quota["models"]["deepseek-v4.1-flash"]["is_capped"] is False)

        # --- 4c) inherited caps: shared reset instants are normal; use the
        # activation ordering around the matched 429 instead of reset ownership.
        model = "deepseek-v4.1-flash"
        shared_reset = 1_800_000_000_000
        base_s = 1_700_000_000
        base_ms = base_s * 1000

        def capped_acc(uid, mtime_ms, reset, event_ms, evidence="quota-error"):
            return {"uid": uid, "email": uid + "@x", "quota": {"models": {model: {
                "is_capped": True, "evidence": evidence,
                "reset_at": reset, "cap_mtime_ms": mtime_ms,
                "evidence_ts_ms": event_ms,
                "status": "exhausted", "status_str": "🔴 Exhausted",
                "reset_friendly": "tomorrow", "reset_dt_str": "x",
            }}}}

        # Two accounts genuinely exhausted in the same rate-limit window have
        # the same reset instant and must both stay exhausted.
        router.state.last_switch = {"acc-a": base_s - 20, "acc-b": base_s + 100}
        gen_a = capped_acc("acc-a", base_ms + 900, shared_reset, base_ms)
        gen_b = capped_acc("acc-b", base_ms + 101_000 + 850, shared_reset,
                           base_ms + 101_000)
        router._drop_inherited_caps([gen_a, gen_b], model)
        check("two accounts exhausted in the same window share a reset and both stay capped",
              router._model_state(gen_a)["is_capped"] is True
              and router._model_state(gen_b)["is_capped"] is True,
              f"{router._model_state(gen_a)} {router._model_state(gen_b)}")

        # A cap rewritten after activation that points at a 429 from before
        # the activation is the handoff copy and is ignored.
        owner = capped_acc("owner", base_ms + 850, shared_reset, base_ms)
        copy = capped_acc("copy", base_ms + 21_500, shared_reset, base_ms)
        router.state.last_switch = {"owner": base_s - 60, "copy": base_s + 5}
        router._drop_inherited_caps([owner, copy], model)
        check("genuine cap keeps its shared reset instant",
              router._model_state(owner)["is_capped"] is True)
        check("cap rewritten after activation from an older 429 is inherited",
              router._model_state(copy)["is_capped"] is False
              and router._model_state(copy)["evidence"] == "inherited-cap",
              str(router._model_state(copy)))

        # A genuine cap that was already on disk before a later activation is
        # still that account's own exhaustion.
        old_genuine = capped_acc("old", base_ms - 20_000, shared_reset,
                                 base_ms - 21_000)
        router.state.last_switch = {"old": base_s - 10}
        router._drop_inherited_caps([old_genuine], model)
        check("older genuine cap written before a later activation stays capped",
              router._model_state(old_genuine)["is_capped"] is True,
              str(router._model_state(old_genuine)))

        # A fresh 429 logged after activation turns the active account
        # exhausted even when a stale inherited-looking cap was present.
        router.state.last_switch = {"cur": base_s + 10}
        quota = {"models": {model: {
            "is_capped": True, "evidence": "quota-error",
            "reset_at": shared_reset, "cap_mtime_ms": base_ms - 86_400_000,
            "evidence_ts_ms": base_ms - 86_400_000,
        }}}
        now_ms = base_ms + 50_000
        router._apply_live_quota_error(
            quota,
            [{"ts_ms": base_ms + 49_000, "reset_at": now_ms + 3_600_000,
              "conversation_id": "conv-live"}],
            now_ms, (base_s + 10) * 1000,
        )
        live_acc = {"uid": "cur", "quota": quota}
        router._drop_inherited_caps([live_acc], model)
        live_state = router._model_state(live_acc)
        check("fresh live 429 overrides inherited cap evidence",
              live_state["is_capped"] is True
              and live_state["evidence"] == "live-quota-error"
              and live_state["evidence_ts_ms"] == base_ms + 49_000,
              str(live_state))

        # The current account genuinely exhausted in a shared window triggers a
        # switch to the remaining available account.
        cur = capped_acc("cur", base_ms + 900, shared_reset, base_ms)
        dead = capped_acc("dead", base_ms + 5_000 + 900, shared_reset,
                          base_ms + 5_000)
        free = {"uid": "free", "email": "free@x", "quota": {"models": {model: {
            "is_capped": False, "remaining": None,
        }}}}
        router.state.last_switch = {"cur": base_s - 10, "dead": base_s + 4}
        router.state.history = []
        router.current_account = lambda: ("cur", "cur@x")  # type: ignore[assignment]
        router.accounts = lambda: [cur, dead, free]  # type: ignore[assignment]
        decision = router.evaluate()
        check("shared-reset exhausted current account still switches away",
              decision["action"] == "switch"
              and decision.get("target_uid") == "free",
              str({k: decision.get(k) for k in ("action", "reason", "target_uid")}))

        # --- 5) handoff：独占组随会话迁移，共享组则解绑 ---
        db = tmp / "workbuddy.db"
        conn = sqlite3.connect(str(db))
        conn.executescript(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, user_id TEXT, title TEXT,"
            " custom_title TEXT, space_id TEXT, deleted_at INTEGER,"
            " created_at INTEGER, updated_at INTEGER, last_activity_at INTEGER);"
            "CREATE TABLE spaces (id TEXT PRIMARY KEY, user_id TEXT NOT NULL, name TEXT NOT NULL);"
            "CREATE TABLE session_usage (session_id TEXT, used INTEGER, size INTEGER,"
            " updated_at INTEGER, credit_json TEXT);"
        )
        src_uid = "11111111-1111-1111-1111-111111111111"
        dst_uid = "22222222-2222-2222-2222-222222222222"
        conn.execute("INSERT INTO spaces VALUES ('sp-share', ?, 'Shared')", (src_uid,))
        conn.execute("INSERT INTO spaces VALUES ('sp-solo', ?, 'Solo')", (src_uid,))
        conn.execute("INSERT INTO sessions VALUES ('s-share', ?, 'shared', NULL, 'sp-share', NULL, 1, 1, 1)", (src_uid,))
        conn.execute("INSERT INTO sessions VALUES ('s-other', ?, 'other', NULL, 'sp-share', NULL, 1, 1, 1)", (src_uid,))
        conn.execute("INSERT INTO sessions VALUES ('s-solo', ?, 'solo', NULL, 'sp-solo', NULL, 1, 1, 1)", (src_uid,))
        conn.commit()
        conn.close()

        ok, msg = ar.handoff_session("s-share", dst_uid, "intl", str(tmp))
        check("共享组会话可移交", ok, msg)
        conn = sqlite3.connect(str(db))
        row = conn.execute("SELECT user_id, space_id FROM sessions WHERE id='s-share'").fetchone()
        check("共享组会话移交后解绑组", row == (dst_uid, None), str(row))
        owner = conn.execute("SELECT user_id FROM spaces WHERE id='sp-share'").fetchone()[0]
        check("共享组仍属于旧账号", owner == src_uid, owner)
        conn.close()

        ok, msg = ar.handoff_session("s-solo", dst_uid, "intl", str(tmp))
        check("独占组会话可移交", ok, msg)
        conn = sqlite3.connect(str(db))
        row = conn.execute("SELECT user_id, space_id FROM sessions WHERE id='s-solo'").fetchone()
        owner = conn.execute("SELECT user_id FROM spaces WHERE id='sp-solo'").fetchone()[0]
        conn.close()
        check("独占组随会话一起迁移", row == (dst_uid, "sp-solo") and owner == dst_uid,
              f"{row} owner={owner}")

        moved = ar.fetch_session("s-solo", dst_uid, "intl", str(tmp))
        check("fetch_session returns the moved conversation",
              bool(moved) and moved.get("id") == "s-solo", str(moved))
        check("fetch_session rejects a different account",
              ar.fetch_session("s-solo", src_uid, "intl", str(tmp)) is None)

        backups = sorted((tmp / "migrate_backups").glob("*"))
        check("handoff 已写入备份", bool(backups))
        solo_bp = next((p for p in backups if "s-solo" in p.name), None)
        share_bp = next((p for p in backups if "s-share" in p.name), None)
        solo_meta = json.loads((solo_bp / "meta.json").read_text(encoding="utf-8")) if solo_bp else {}
        share_meta = json.loads((share_bp / "meta.json").read_text(encoding="utf-8")) if share_bp else {}
        check("备份记录独占组已随迁移",
              (solo_meta.get("space_handoff") or {}).get("space_moved") is True, str(solo_meta))
        check("备份记录共享组只解绑会话",
              (share_meta.get("space_handoff") or {}).get("space_moved") is False
              and (share_meta.get("space_handoff") or {}).get("session_space_id_before") == "sp-share",
              str(share_meta))

        # --- 6) 回滚：user_id、session.space_id、spaces.user_id 都要还原 ---
        from types import SimpleNamespace

        ms = ar.legacy_session
        fake_ep = SimpleNamespace(db=db, label="test", name="intl",
                                  backup_dir=tmp / "migrate_backups")
        with mock.patch.object(ms, "resolve_edition", lambda name: fake_ep):
            ms.rollback(solo_bp.name, backup_root=tmp / "migrate_backups", assume_yes=True)
        conn = sqlite3.connect(str(db))
        row = conn.execute("SELECT user_id, space_id FROM sessions WHERE id='s-solo'").fetchone()
        owner = conn.execute("SELECT user_id FROM spaces WHERE id='sp-solo'").fetchone()[0]
        conn.close()
        check("回滚恢复会话 user_id 与 Group 归属",
              row == (src_uid, "sp-solo"), str(row))
        check("回滚把独占 Group 归还给原账号", owner == src_uid, owner)
    finally:
        shutil.rmtree(str(tmp), ignore_errors=True)

    # --- 7) fast detection: ms timestamps, same-second events, rewrites ---
    tmp2 = Path(tempfile.mkdtemp(prefix="wb-router-fast-"))
    try:
        from gui_app.utils import process_helper as ph

        fast_log_dir = tmp2 / "logs" / datetime.now().strftime("%Y-%m-%d")
        fast_log_dir.mkdir(parents=True)
        stamp_fmt = "%m/%d/%Y, %I:%M:%S %p"
        base_sec = int(time.time()) - 120

        def qline(stamp, ms, conv):
            return (
                '[%s.%03d] [Error] [pid=1] {"model":"deepseek-v4.1-flash",'
                '"error_category":"quota","http_status_code":429,'
                '"conversation_id":"%s"}\n' % (stamp, ms, conv)
            )

        def events_for(suffix):
            return [
                e for e in Bridge.get_quota_events("deepseek-v4.1-flash", custom_dir=str(tmp2))
                if e["file"].endswith(suffix)
            ]

        base_stamp = datetime.fromtimestamp(base_sec).strftime(stamp_fmt)
        same = fast_log_dir / "workspace__same_second.log"
        same.write_text(
            qline(base_stamp, 100, "conv-a") + qline(base_stamp, 450, "conv-b"),
            encoding="utf-8",
        )
        same_events = events_for("workspace__same_second.log")
        check("same-second 429s from different chats are kept apart",
              [e["conversation_id"] for e in same_events] == ["conv-a", "conv-b"]
              and int(same_events[0]["ts_ms"] % 1000) == 100
              and int(same_events[1]["ts_ms"] % 1000) == 450,
              str(same_events))
        check("millisecond timestamps are parsed",
              abs(same_events[0]["ts_ms"] - (base_sec * 1000 + 100)) < 1,
              str(same_events[0]["ts_ms"]) if same_events else "none")

        # In-place rewrite with the exact same byte length (old code missed it
        # when the mtime-only guess was removed; fingerprints catch it).
        rew = fast_log_dir / "workspace__rewrite.log"
        rew.write_text(qline(base_stamp, 700, "conv-old"), encoding="utf-8")
        e1 = events_for("workspace__rewrite.log")
        rew.write_text(qline(base_stamp, 700, "conv-new"), encoding="utf-8")
        st_rew = rew.stat()
        os.utime(rew, ns=(st_rew.st_atime_ns, st_rew.st_mtime_ns + 5_000_000))
        e2 = events_for("workspace__rewrite.log")
        check("in-place rewrite of a log is re-parsed",
              [e["conversation_id"] for e in e1] == ["conv-old"]
              and [e["conversation_id"] for e in e2] == ["conv-new"],
              f"{[e['conversation_id'] for e in e1]} -> {[e['conversation_id'] for e in e2]}")

        # A growing log that was read ahead must not duplicate or reset.
        grow = fast_log_dir / "workspace__grow.log"
        grow.write_text(qline(base_stamp, 800, "conv-g1"), encoding="utf-8")
        g1 = events_for("workspace__grow.log")
        with open(grow, "a", encoding="utf-8") as fh:
            fh.write(qline(base_stamp, 850, "conv-g2"))
        g2 = events_for("workspace__grow.log")
        check("appending a new 429 to a cached log picks it up",
              [e["conversation_id"] for e in g1] == ["conv-g1"]
              and [e["conversation_id"] for e in g2] == ["conv-g1", "conv-g2"],
              str([e["conversation_id"] for e in g2]))

        # Rotation by replacement: the new file is larger than the old one.
        rot = fast_log_dir / "workspace__rotated.log"
        rot.write_text(qline(base_stamp, 900, "conv-r1"), encoding="utf-8")
        r1 = events_for("workspace__rotated.log")
        rot_new = fast_log_dir / "workspace__rotated.new"
        rot_new.write_text(
            "[pad] " + "x" * 400 + "\n" + qline(base_stamp, 950, "conv-r2"),
            encoding="utf-8",
        )
        os.replace(rot_new, rot)
        r2 = events_for("workspace__rotated.log")
        check("replaced log file is re-parsed by identity",
              [e["conversation_id"] for e in r1] == ["conv-r1"]
              and [e["conversation_id"] for e in r2] == ["conv-r2"],
              f"{[e['conversation_id'] for e in r1]} -> {[e['conversation_id'] for e in r2]}")

        # --- 8) monitor loop: evidence during a check is not swallowed ---
        cfg_loop = ar.RouterConfig(
            model="deepseek-v4.1-flash", custom_dir=str(tmp2), instant_trigger=True
        )
        loop_router = ar.AccountRouter(cfg_loop)
        loop_router.log = lambda message: None  # type: ignore[assignment]
        state = {"key": ("k0",), "runs": [], "polls": 0}

        def fake_watch():
            state["polls"] += 1
            if state["polls"] > 25:
                loop_router._stop_event.set()
            return state["key"]

        def fake_run_stay():
            n = len(state["runs"]) + 1
            state["runs"].append(state["key"])
            if n == 1:
                state["key"] = ("k1",)  # new 429 logged while checking
            elif n == 2:
                state["key"] = ("k2",)  # queued follow-up 429 while checking
            return {"action": "stay"}

        loop_router.watch_key = fake_watch  # type: ignore[assignment]
        loop_router.run_once = fake_run_stay  # type: ignore[assignment]
        with mock.patch.object(ar, "WATCH_TICK_SEC", 0.0005):
            loop_router._loop()
        check("evidence arriving during a check is not swallowed",
              state["runs"] == [("k0",), ("k1",), ("k2",)],
              str(state["runs"]))

        state2 = {"key": ("s0",), "runs": [], "polls": 0}
        switch_router = ar.AccountRouter(cfg_loop)
        switch_router.log = lambda message: None  # type: ignore[assignment]

        def fake_watch2():
            state2["polls"] += 1
            if state2["polls"] > 25:
                switch_router._stop_event.set()
            return state2["key"]

        def fake_run_switch():
            state2["runs"].append(state2["key"])
            state2["key"] = ("s-after-switch",)  # the switch's own side effect
            return {"action": "switch", "switch_ok": True}

        switch_router.watch_key = fake_watch2  # type: ignore[assignment]
        switch_router.run_once = fake_run_switch  # type: ignore[assignment]
        with mock.patch.object(ar, "WATCH_TICK_SEC", 0.0005):
            switch_router._loop()
        check("a completed switch refreshes the watcher fingerprint",
              state2["runs"] == [("s0",)], str(state2["runs"]))

        # --- 8b) paid-credit continuation and router modes ---
        credit_tmp = tmp2 / "credit"
        credit_log_dir = credit_tmp / "logs" / datetime.now().strftime("%Y-%m-%d")
        credit_log_dir.mkdir(parents=True, exist_ok=True)
        credit_tmp_str = str(credit_tmp)
        mode_cfg = ar.RouterConfig()
        check("default router mode is auto router on free quota",
              mode_cfg.mode == "free_quota" and mode_cfg.credit_uids == []
              and mode_cfg.mode_label() == "Auto router on free quota"
              and mode_cfg.min_credit_balance == 10.0)
        sanitized = ar.RouterConfig.from_dict({
            "mode": "credit",
            "credit_uids": [" uid1 ", "uid1", "", "uid2", 7],
        })
        check("router mode and credit opt-ins are parsed and sanitized",
              sanitized.mode == "credit" and sanitized.mode_is_credit()
              and sanitized.mode_label() == "Auto router on credit"
              and sanitized.credit_uids == ["uid1", "uid2", "7"]
              and sanitized.uses_credits_for("uid2")
              and not sanitized.uses_credits_for("uid3"),
              str(sanitized.credit_uids))
        check("unknown router mode falls back to free quota",
              ar.RouterConfig.from_dict({"mode": "nonsense"}).mode == "free_quota")
        check("minimum credit balance is parsed and sanitized",
              ar.RouterConfig.from_dict({"min_credit_balance": 25}).min_credit_balance == 25.0
              and ar.RouterConfig.from_dict({"min_credit_balance": 0}).min_credit_balance == 0.0
              and ar.RouterConfig.from_dict({"min_credit_balance": -5}).min_credit_balance == 10.0
              and ar.RouterConfig.from_dict({"min_credit_balance": "abc"}).min_credit_balance == 10.0,
              str(ar.RouterConfig.from_dict({"min_credit_balance": "abc"}).min_credit_balance))

        state_path = credit_tmp / "router_state_test.json"
        st = ar.RouterState(
            using_credit={"u1": 123.0}, credit_exhausted={"u2": 456.0},
            using_free={"u3": 789.0},
        )
        st.save(path=state_path)
        st_loaded = ar.RouterState.load(path=state_path)
        check("credit tracking survives router state save/load",
              st_loaded.using_credit == {"u1": 123.0}
              and st_loaded.credit_exhausted == {"u2": 456.0}
              and st_loaded.using_free == {"u3": 789.0},
              str(st_loaded))

        check("429 classifier separates free quota from credit exhaustion",
              Bridge.classify_quota_kind("usage exceeds frequency limit",
                                         "quota_token_limit") == "free_quota"
              and Bridge.classify_quota_kind("anything",
                                             "quota_balance_exhausted") == "credit"
              and Bridge.classify_quota_kind(
                  "429 Credits exhausted. Please visit the link", "") == "credit")
        check("paid model mapping uses built-in free to paid pairs",
              Bridge.paid_model_id("deepseek-v4.1-flash", "intl", credit_tmp_str)
              == "deepseek-v4.1-flash-sg"
              and Bridge.paid_model_id("hy4-flash-free", "intl", credit_tmp_str)
              == "hy4flash"
              and Bridge.model_display_name("deepseek-v4.1-flash-sg")
              == "DeepSeek-V4.1-Flash (Credits)")

        credit_log = credit_log_dir / "workspace__credit_modes.log"
        credit_stamp = datetime.now().strftime("%m/%d/%Y, %I:%M:%S %p")
        credit_log.write_text(
            "[%s.100] [Error] [pid=1] "
            '{"model":"deepseek-v4.1-flash","error_category":"quota",'
            '"error_subcategory":"quota_token_limit","http_status_code":429,'
            '"conversation_id":"conv-free-mode"}\n'
            "[%s.200] [Error] [pid=1] "
            '{"model":"deepseek-v4.1-flash","error_category":"quota",'
            '"error_subcategory":"quota_balance_exhausted","http_status_code":429,'
            '"conversation_id":"conv-credit-mode",'
            '"message":"429 Credits exhausted. Please visit the link below"}\n'
            "[%s.300] [Error] [pid=1] "
            '{"model":"deepseek-v4.1-flash-sg","error_category":"quota",'
            '"error_subcategory":"quota_balance_exhausted","http_status_code":429,'
            '"conversation_id":"conv-credit-paid-id"}\n'
            % (credit_stamp, credit_stamp, credit_stamp),
            encoding="utf-8",
        )
        free_events = Bridge.get_quota_events(
            "deepseek-v4.1-flash", custom_dir=credit_tmp_str
        )
        credit_events = Bridge.get_credit_events(
            "deepseek-v4.1-flash", custom_dir=credit_tmp_str
        )
        free_ids = [e.get("conversation_id") for e in free_events]
        credit_ids = [e.get("conversation_id") for e in credit_events]
        check("free quota events exclude credit exhaustion records",
              "conv-free-mode" in free_ids and "conv-credit-mode" not in free_ids
              and all(e.get("kind") == "free_quota" for e in free_events),
              str(free_ids))
        check("credit exhaustion events include paid-id and free-id records",
              "conv-credit-mode" in credit_ids
              and "conv-credit-paid-id" in credit_ids
              and "conv-free-mode" not in credit_ids
              and all(e.get("kind") == "credit" for e in credit_events),
              str(credit_ids))

        # Same-account paid fallback when an opted-in account's free quota runs out.
        def mk_model_acc(uid, capped=False, remaining=None, credit_exhausted=False):
            return {
                "uid": uid, "email": uid + "@x", "mtime": 1,
                "is_current": uid == "cur",
                "quota": {
                    "models": {"deepseek-v4.1-flash": {
                        "is_capped": capped, "remaining": remaining,
                        "status": "exhausted" if capped else "available",
                    }},
                    "credit_exhausted": credit_exhausted,
                },
            }

        def mk_credit(uid, balance, ok=True):
            return {"uid": uid, "email": uid + "@x", "balance": balance,
                    "balance_ok": ok}

        paid_cfg = ar.RouterConfig(
            model="deepseek-v4.1-flash", mode="free_quota",
            custom_dir=credit_tmp_str, resume_session=True, dry_run=True,
            credit_uids=["cur"],
        )
        paid_router = ar.AccountRouter(paid_cfg)
        paid_router.state.save = lambda *a, **k: None  # type: ignore[assignment]
        paid_router.current_account = lambda: ("cur", "cur@x")  # type: ignore[assignment]
        acc_list = [
            mk_model_acc("cur", capped=True),
            mk_model_acc("other", remaining=9),
        ]
        paid_router.accounts = lambda: acc_list  # type: ignore[assignment]
        paid_router.state.history = []
        paid_router.state.last_switch = {}
        paid_router.state.using_credit = {}
        paid_router.state.credit_exhausted = {}

        # Without a conversation to move to the paid model, the router falls
        # back to normal account rotation instead of getting stuck.
        decision = paid_router.evaluate()
        check("opted-in account without a conversation rotates normally",
              decision.get("action") == "switch"
              and decision.get("target_uid") == "other"
              and "no conversation was found" in decision.get("reason", ""),
              str({k: decision.get(k) for k in
                   ("action", "target_uid", "reason")}))

        # Session fixture: one conversation owned by "cur" so evaluate can pick it.
        model_db = credit_tmp / "workbuddy.db"
        sconn = sqlite3.connect(str(model_db))
        sconn.execute(
            "CREATE TABLE IF NOT EXISTS sessions ("
            "id TEXT PRIMARY KEY, user_id TEXT, title TEXT, custom_title TEXT,"
            "model TEXT, deleted_at INTEGER, last_activity_at INTEGER,"
            "updated_at INTEGER, created_at INTEGER)"
        )
        sconn.execute(
            "CREATE TABLE IF NOT EXISTS session_model_switch_events ("
            "id TEXT PRIMARY KEY, session_id TEXT, user_id TEXT,"
            "anchor_request_id TEXT, created_at INTEGER,"
            "from_model_id TEXT, from_model_name TEXT,"
            "to_model_id TEXT, to_model_name TEXT)"
        )
        sconn.execute(
            "INSERT OR REPLACE INTO sessions "
            "(id, user_id, title, model, last_activity_at) "
            "VALUES ('cur-session', 'cur', 'Credit chat', "
            "'deepseek-v4.1-flash', ?)",
            (int(time.time() * 1000),),
        )
        sconn.commit()
        sconn.close()

        paid_router.state.last_switch = {}
        decision = paid_router.evaluate()
        check("opted-in account uses paid credits instead of rotating",
              decision.get("action") == "use_credit"
              and decision.get("target_uid") == "cur"
              and decision.get("target_model") == "deepseek-v4.1-flash-sg"
              and decision.get("trigger") == "free_quota"
              and (decision.get("session") or {}).get("id") == "cur-session",
              str({k: decision.get(k) for k in
                   ("action", "target_uid", "target_model", "trigger", "reason")}))

        # Once credits are exhausted, the router prefers another account that
        # still has enough credits and keeps the conversation on the paid model.
        acc_list[0] = mk_model_acc("cur", capped=True, credit_exhausted=True)
        paid_router.state.using_credit = {"cur": time.time()}
        paid_router.state.credit_exhausted = {}
        decision = paid_router.evaluate()
        check("exhausted credits route to another funded account on the paid model",
              decision.get("action") == "switch"
              and decision.get("trigger") == "credit"
              and decision.get("target_uid") == "other"
              and decision.get("target_model") == "deepseek-v4.1-flash-sg"
              and decision.get("credit_target") is True
              and "cur" in paid_router.state.credit_exhausted,
              str({k: decision.get(k) for k in
                   ("action", "trigger", "target_uid", "target_model",
                    "credit_target", "reason")}))

        # When no other account has enough credits (< 10), it moves back to the
        # free model on an account that still has free quota.
        paid_router.state.credit_exhausted = {}
        paid_router.invalidate_credit_cache()
        paid_router._credit_provider = lambda saved: [
            mk_credit("cur", "0"), mk_credit("other", "4"),
        ]
        decision = paid_router.evaluate()
        check("exhausted credits fall back to free quota when all balances are low",
              decision.get("action") == "switch"
              and decision.get("trigger") == "credit"
              and decision.get("target_uid") == "other"
              and decision.get("target_model") == "deepseek-v4.1-flash"
              and decision.get("credit_target") is False
              and any("fewer than 10 credits" in s for s in decision.get("skipped", [])),
              str({k: decision.get(k) for k in
                   ("action", "trigger", "target_uid", "target_model",
                    "credit_target", "skipped")}))
        paid_router._credit_provider = None

        # Auto router on credit: only credit exhaustion triggers a rotation,
        # and accounts known to be credit-exhausted are skipped.
        credit_cfg = ar.RouterConfig(
            model="deepseek-v4.1-flash", mode="credit",
            custom_dir=credit_tmp_str, resume_session=False, dry_run=True,
        )
        credit_router = ar.AccountRouter(credit_cfg)
        credit_router.state.save = lambda *a, **k: None  # type: ignore[assignment]
        credit_router.current_account = lambda: ("cur", "cur@x")  # type: ignore[assignment]
        credit_acc_list = [
            mk_model_acc("cur", remaining=None, credit_exhausted=False),
            mk_model_acc("dead", remaining=None, credit_exhausted=True),
            mk_model_acc("other", remaining=2, credit_exhausted=False),
        ]
        credit_router.accounts = lambda: credit_acc_list  # type: ignore[assignment]
        credit_router.state.history = []
        credit_router.state.last_switch = {}
        credit_router.state.using_credit = {}
        credit_router.state.credit_exhausted = {}
        decision = credit_router.evaluate()
        check("credit mode stays while credits are not exhausted",
              decision.get("action") == "stay"
              and decision.get("mode") == "credit"
              and "No credit exhaustion reported" in decision.get("reason", ""),
              str(decision.get("reason")))
        credit_acc_list[0] = mk_model_acc("cur", remaining=None, credit_exhausted=True)
        decision = credit_router.evaluate()
        check("credit mode rotates on credit exhaustion to a non-exhausted account",
              decision.get("action") == "switch"
              and decision.get("trigger") == "credit"
              and decision.get("target_uid") == "other"
              and decision.get("target_model") == "deepseek-v4.1-flash-sg"
              and any("credits exhausted" in s for s in decision.get("skipped", [])),
              str({k: decision.get(k) for k in
                   ("action", "trigger", "target_uid", "target_model", "skipped")}))

        # Credit routing keeps the "using paid model" mark even while the free
        # quota is available (the mark tracks the paid model, not a fallback).
        credit_acc_list[0] = mk_model_acc("cur", remaining=None, credit_exhausted=False)
        credit_router.state.credit_exhausted = {}
        credit_router.state.using_credit = {"cur": time.time()}
        credit_router._credit_provider = lambda saved: [
            mk_credit("cur", "50"), mk_credit("dead", "0"), mk_credit("other", "40"),
        ]
        credit_router.invalidate_credit_cache()
        decision = credit_router.evaluate()
        check("credit mode keeps using_credit mark when free quota is available",
              decision.get("action") == "stay"
              and decision.get("using_credit") is True
              and "cur" in credit_router.state.using_credit,
              str({k: decision.get(k) for k in ("action", "using_credit", "reason")}))
        credit_router._credit_provider = None
        credit_router.invalidate_credit_cache()
        credit_router.state.using_credit = {}

        # Free-quota routing: a credit-exhausted 429 on the tracked model (the
        # client fell back to paid credits and the balance is empty) must also
        # rotate even though the free-quota snapshot still looks available.
        fb_cfg = ar.RouterConfig(
            model="deepseek-v4.1-flash", mode="free_quota",
            custom_dir=credit_tmp_str, resume_session=False, dry_run=True,
        )
        fb_router = ar.AccountRouter(fb_cfg)
        fb_router.state.save = lambda *a, **k: None  # type: ignore[assignment]
        fb_router.current_account = lambda: ("cur", "cur@x")  # type: ignore[assignment]
        fb_acc = [
            mk_model_acc("cur", remaining=None, credit_exhausted=True),
            mk_model_acc("other", remaining=None, credit_exhausted=False),
        ]
        fb_router.accounts = lambda: fb_acc  # type: ignore[assignment]
        fb_router.state.history = []
        fb_router.state.last_switch = {}
        fb_router.state.using_credit = {}
        fb_router.state.credit_exhausted = {}
        fb_router._credit_provider = lambda saved: [
            mk_credit("cur", "0"), mk_credit("other", "40"),
        ]
        decision = fb_router.evaluate()
        check("free mode credit 429 on tracked model rotates accounts",
              decision.get("action") == "switch"
              and decision.get("trigger") == "free_quota"
              and decision.get("target_uid") == "other"
              and decision.get("target_model") == "deepseek-v4.1-flash"
              and "paid credits are exhausted" in decision.get("reason", ""),
              str({k: decision.get(k) for k in
                   ("action", "trigger", "target_uid", "target_model", "reason")}))
        fb_router._credit_provider = None

        # Live credit balance: a zero balance is an exhaustion signal even
        # without a 429 in the client log, and zero-balance candidates are
        # skipped instead of being rotated onto.
        live_cfg = ar.RouterConfig(
            model="deepseek-v4.1-flash", mode="credit",
            custom_dir=credit_tmp_str, resume_session=False, dry_run=True,
        )
        live_router = ar.AccountRouter(live_cfg)
        live_router.state.save = lambda *a, **k: None  # type: ignore[assignment]
        live_router.current_account = lambda: ("cur", "cur@x")  # type: ignore[assignment]
        live_acc = [
            mk_model_acc("cur", remaining=None, credit_exhausted=False),
            mk_model_acc("rich", remaining=None, credit_exhausted=False),
            mk_model_acc("broke", remaining=None, credit_exhausted=False),
        ]
        live_router.accounts = lambda: live_acc  # type: ignore[assignment]
        live_router.state.history = []
        live_router.state.last_switch = {}
        live_router.state.using_credit = {}
        live_router.state.credit_exhausted = {}
        live_credits = [
            mk_credit("cur", "0"), mk_credit("rich", "25.5"), mk_credit("broke", "0"),
        ]
        live_router._credit_provider = lambda saved: live_credits
        decision = live_router.evaluate()
        check("credit mode zero balance switches to a funded account",
              decision.get("action") == "switch"
              and decision.get("trigger") == "credit"
              and decision.get("target_uid") == "rich"
              and decision.get("credit_balance_zero") is True
              and "balance 0" in decision.get("reason", "")
              and any("broke" in s for s in decision.get("skipped", []))
              and "cur" in live_router.state.credit_exhausted,
              str({k: decision.get(k) for k in
                   ("action", "trigger", "target_uid", "reason", "skipped")}))

        # Failed lookups must never look like a zero balance.
        live_router.state.credit_exhausted = {}
        live_router.invalidate_credit_cache()
        live_credits[:] = [mk_credit("cur", "", ok=False), mk_credit("rich", "10")]
        decision = live_router.evaluate()
        check("credit mode ignores failed balance lookups",
              decision.get("action") == "stay"
              and decision.get("credit_balance_zero") is False
              and "No credit exhaustion reported" in decision.get("reason", ""),
              str(decision.get("reason")))

        # A funded account clears its stale exhaustion mark.
        live_router.state.credit_exhausted = {"cur": time.time()}
        live_router.invalidate_credit_cache()
        live_credits[:] = [mk_credit("cur", "14.5"), mk_credit("rich", "10")]
        decision = live_router.evaluate()
        check("positive live balance clears a stale credit-exhausted mark",
              decision.get("action") == "stay"
              and "cur" not in live_router.state.credit_exhausted,
              str(decision.get("action")))

        # free_quota mode does not spend a balance lookup on a usable account.
        free_cfg = ar.RouterConfig(
            model="deepseek-v4.1-flash", mode="free_quota",
            custom_dir=credit_tmp_str, resume_session=False, dry_run=True,
        )
        free_router = ar.AccountRouter(free_cfg)
        free_router.state.save = lambda *a, **k: None  # type: ignore[assignment]
        free_router.current_account = lambda: ("cur", "cur@x")  # type: ignore[assignment]
        free_acc = [
            mk_model_acc("cur", remaining=None, credit_exhausted=False),
            mk_model_acc("other", remaining=5, credit_exhausted=False),
        ]
        free_router.accounts = lambda: free_acc  # type: ignore[assignment]
        free_router.state.history = []
        free_router.state.last_switch = {}
        free_router.state.using_credit = {}
        free_router.state.credit_exhausted = {}
        free_lookups = []
        free_router._credit_provider = lambda saved: (
            free_lookups.append(1) or [mk_credit("cur", "0")]
        )
        decision = free_router.evaluate()
        check("free quota mode ignores zero credits while quota remains",
              decision.get("action") == "stay" and not free_lookups
              and "No quota error reported" in decision.get("reason", ""),
              str(decision.get("reason")))

        # An opted-in account whose free quota is gone and whose credits are
        # zero rotates instead of trying a doomed paid-model fallback.
        free_router.config.credit_uids = ["cur"]
        free_acc[0] = mk_model_acc("cur", capped=True, credit_exhausted=False)
        free_router.state.using_credit = {}
        free_router.state.credit_exhausted = {}
        free_router.invalidate_credit_cache()
        decision = free_router.evaluate()
        check("opted-in zero-credit account rotates instead of using credits",
              decision.get("action") == "switch"
              and decision.get("trigger") == "free_quota"
              and decision.get("target_uid") == "other"
              and "fewer than 10 credits, rotating accounts" in decision.get("reason", ""),
              str({k: decision.get(k) for k in
                   ("action", "trigger", "target_uid", "reason")}))

        # A fallback account already using credits switches when the balance
        # reaches zero.
        free_router.config.credit_uids = []
        free_router.state.using_credit = {"cur": time.time()}
        free_router.state.credit_exhausted = {}
        free_router.invalidate_credit_cache()
        decision = free_router.evaluate()
        check("using-credit account with zero balance switches accounts",
              decision.get("action") == "switch"
              and decision.get("trigger") == "credit"
              and decision.get("target_uid") == "other"
              and decision.get("target_model") == "deepseek-v4.1-flash-sg"
              and decision.get("credit_target") is True
              and "balance 0" in decision.get("reason", ""),
              str({k: decision.get(k) for k in
                   ("action", "trigger", "target_uid", "target_model",
                    "credit_target", "reason")}))

        # Global free -> paid fallback: every account's free quota is gone, so
        # the current conversation moves to the paid model on the current
        # account while it holds at least the minimum balance.
        free_router.config.credit_uids = []
        free_router.config.resume_session = True
        free_router.state.using_credit = {}
        free_router.state.credit_exhausted = {}
        free_router.state.using_free = {}
        free_acc[0] = mk_model_acc("cur", capped=True, credit_exhausted=False)
        free_acc[1] = mk_model_acc("other", capped=True, credit_exhausted=False)
        free_router._credit_provider = lambda saved: [
            mk_credit("cur", "43"), mk_credit("other", "2"),
        ]
        free_router.invalidate_credit_cache()
        decision = free_router.evaluate()
        check("all free quota gone uses credits on the current account",
              decision.get("action") == "use_credit"
              and decision.get("trigger") == "free_quota"
              and decision.get("target_uid") == "cur"
              and decision.get("target_model") == "deepseek-v4.1-flash-sg"
              and decision.get("credit_target") is True
              and (decision.get("session") or {}).get("id") == "cur-session"
              and "using credits on" in decision.get("reason", ""),
              str({k: decision.get(k) for k in
                   ("action", "trigger", "target_uid", "target_model",
                    "credit_target", "reason")}))

        # Same situation, but the current account has fewer than 10 credits:
        # rotate to a funded account and use the paid model there.
        free_router.state.using_credit = {}
        free_router.state.credit_exhausted = {}
        free_router._credit_provider = lambda saved: [
            mk_credit("cur", "5"), mk_credit("other", "40"),
        ]
        free_router.invalidate_credit_cache()
        decision = free_router.evaluate()
        check("all free quota gone with low current balance rotates to a funded account",
              decision.get("action") == "switch"
              and decision.get("trigger") == "free_quota"
              and decision.get("target_uid") == "other"
              and decision.get("target_model") == "deepseek-v4.1-flash-sg"
              and decision.get("credit_target") is True
              and "fewer than 10 credits" in decision.get("reason", ""),
              str({k: decision.get(k) for k in
                   ("action", "trigger", "target_uid", "target_model",
                    "credit_target", "reason")}))

        # Paid credits -> free fallback: every balance is below the minimum,
        # so the conversation moves back to the same model's free quota on
        # the current account when that free quota is available.
        live_router.state.using_credit = {}
        live_router.state.credit_exhausted = {}
        live_router.state.using_free = {}
        live_router.config.resume_session = True
        live_router.invalidate_credit_cache()
        live_credits[:] = [
            mk_credit("cur", "0"), mk_credit("rich", "4"), mk_credit("broke", "9"),
        ]
        decision = live_router.evaluate()
        check("credit mode with every balance low moves back to free quota",
              decision.get("action") == "use_free"
              and decision.get("trigger") == "credit"
              and decision.get("target_uid") == "cur"
              and decision.get("target_model") == "deepseek-v4.1-flash"
              and decision.get("credit_target") is False
              and (decision.get("session") or {}).get("id") == "cur-session"
              and "moving this conversation back" in decision.get("reason", ""),
              str({k: decision.get(k) for k in
                   ("action", "trigger", "target_uid", "target_model",
                    "credit_target", "reason")}))

        # Once the conversation has moved back to free quota, the router must
        # not keep trying to move it again while credits remain low.
        live_router.state.using_free = {"cur": time.time()}
        decision = live_router.evaluate()
        check("credit mode stays on free quota after moving back",
              decision.get("action") == "stay"
              and decision.get("using_free") is True
              and "already using" in decision.get("reason", ""),
              str({k: decision.get(k) for k in ("action", "using_free", "reason")}))

        # When the current account's free quota is gone too, rotate to an
        # account that still has free quota and run the free model there.
        live_router.state.using_free = {}
        live_router.state.credit_exhausted = {}
        live_acc[0] = mk_model_acc("cur", capped=True, credit_exhausted=False)
        live_router.invalidate_credit_cache()
        live_credits[:] = [
            mk_credit("cur", "0"), mk_credit("rich", "4"), mk_credit("broke", "0"),
        ]
        decision = live_router.evaluate()
        check("credit mode with every balance low rotates to free quota on another account",
              decision.get("action") == "switch"
              and decision.get("trigger") == "credit"
              and decision.get("target_uid") == "rich"
              and decision.get("target_model") == "deepseek-v4.1-flash"
              and decision.get("credit_target") is False
              and "free quota on another account" in decision.get("reason", ""),
              str({k: decision.get(k) for k in
                   ("action", "trigger", "target_uid", "target_model",
                    "credit_target", "reason")}))

        # Topping up credits ends the fallback: the mark and using_free clear.
        live_acc[0] = mk_model_acc("cur", capped=False, credit_exhausted=False)
        live_router.state.using_free = {"cur": time.time()}
        live_router.invalidate_credit_cache()
        live_credits[:] = [
            mk_credit("cur", "30"), mk_credit("rich", "4"), mk_credit("broke", "0"),
        ]
        decision = live_router.evaluate()
        check("recovered credit balance clears the free-quota fallback",
              decision.get("action") == "stay"
              and "cur" not in live_router.state.credit_exhausted
              and "cur" not in live_router.state.using_free,
              str({k: decision.get(k) for k in ("action", "reason")}))

        # Runtime product config overrides the paid model mapping.
        product_dir = credit_tmp / "storage/user-prod-1/scoped/default"
        product_dir.mkdir(parents=True, exist_ok=True)
        (product_dir / "wb-product-config.json").write_text(json.dumps({
            "product-config-snapshot": {"data": {
                "productFeaturesConfig": {"ModelRateLimitCap": {"lines": [
                    {"allowPaidSwitch": True, "freeId": "glm-5.3-flash-free",
                     "paidId": "glm-5.3-flash-paid"},
                    {"allowPaidSwitch": False, "freeId": "gemini-3.5-flash",
                     "paidId": "gemini-disabled"},
                ]}}
            }}
        }), encoding="utf-8")
        check("product config overrides paid model mapping",
              Bridge.paid_model_id("glm-5.3-flash", "intl", credit_tmp_str)
              == "glm-5.3-flash-paid"
              and Bridge.paid_model_id("gemini-3.5-flash", "intl", credit_tmp_str) is None)

        # Dynamic free-model discovery: WorkBuddy's product config supplies the
        # free list and paid mappings (e.g. Kimi-K3.2-Flash) without code edits.
        dyn_root = tmp2 / "dynamic_models"
        dyn_dir = dyn_root / "storage/user-dyn/scoped/default"
        dyn_dir.mkdir(parents=True, exist_ok=True)
        (dyn_dir / "wb-product-config.json").write_text(json.dumps({
            "product-config-snapshot": {
                "savedAt": 1798047697858,
                "data": {
                    "models": [
                        {"id": "kimi-k3.2-flash", "name": "Kimi-K3.2-Flash"},
                        {"id": "kimi-k3.2-flash-paid", "name": "Kimi-K3.2-Flash"},
                    ],
                    "productFeaturesConfig": {"ModelRateLimitCap": {"lines": [
                        {"allowPaidSwitch": True, "freeId": "hy4flash-free",
                         "paidId": "hy4flash", "displayName": "Hy4 flash"},
                        {"allowPaidSwitch": True, "freeId": "kimi-k3.2-flash",
                         "paidId": "kimi-k3.2-flash-paid",
                         "displayName": "Kimi-K3.2-Flash"},
                    ]}},
                },
            }
        }), encoding="utf-8")
        stale_dir = dyn_root / "product-snapshots"
        stale_dir.mkdir(parents=True, exist_ok=True)
        (stale_dir / "acc-product-config-v3-old.json").write_text(json.dumps({
            "date": "2026-12-20T00:00:00Z",
            "models": [],
            "productFeaturesConfig": {"ModelRateLimitCap": {"lines": [
                {"allowPaidSwitch": True, "freeId": "hy4flash-free",
                 "paidId": "hy4-stale", "displayName": "Stale HY4"},
            ]}},
        }), encoding="utf-8")
        dyn_str = str(dyn_root)
        choices = Bridge.free_model_choices("intl", dyn_str)
        check("product config discovers Kimi-K3.2-Flash free model",
              "kimi-k3.2-flash" in choices
              and choices.get("kimi-k3.2-flash") == "Kimi-K3.2-Flash"
              and Bridge.model_display_name("kimi-k3.2-flash-paid", "intl", dyn_str)
              == "Kimi-K3.2-Flash (Credits)",
              str(choices))
        check("newest product config wins over stale snapshot",
              Bridge.paid_model_id("hy4-flash-free", "intl", dyn_str) == "hy4flash"
              and Bridge._free_model_key("kimi-k3.2-flash", "intl", dyn_str)
              == "kimi-k3.2-flash"
              and Bridge._free_model_key("kimi-k3.2-flash-paid", "intl", dyn_str) is None)
        dyn_cfg = ar.RouterConfig.from_dict(
            {"model": "kimi-k3.2-flash", "custom_dir": dyn_str, "edition": "intl"}
        )
        check("router config accepts dynamically discovered model",
              dyn_cfg.model == "kimi-k3.2-flash", dyn_cfg.model)
        dyn_log_dir = dyn_root / "logs/2026-12-22"
        dyn_log_dir.mkdir(parents=True, exist_ok=True)
        dyn_stamp = datetime.now().strftime("%m/%d/%Y, %I:%M:%S %p")
        (dyn_log_dir / "kimi.log").write_text(
            "[%s.100] [Error] [pid=1] HTTP 429 {\"error_category\":\"quota\","
            "\"error_subcategory\":\"quota_token_limit\","
            "\"model\":\"kimi-k3.2-flash\",\"http_status_code\":429,"
            "\"conversation_id\":\"kimi-free-1\"}\n" % dyn_stamp
            + "[%s.200] [Error] [pid=1] HTTP 429 {\"error_category\":\"quota\","
            "\"error_subcategory\":\"quota_balance_exhausted\","
            "\"model\":\"kimi-k3.2-flash-paid\",\"http_status_code\":429,"
            "\"conversation_id\":\"kimi-credit-1\"}\n" % dyn_stamp,
            encoding="utf-8",
        )
        kimi_free = Bridge.get_quota_events("kimi-k3.2-flash", "intl", dyn_str, days=7)
        kimi_credit = Bridge.get_credit_events("kimi-k3.2-flash", "intl", dyn_str, days=7)
        check("Kimi free quota and credit exhaustion events are separated",
              len(kimi_free) == 1
              and kimi_free[0].get("kind") == "free_quota"
              and len(kimi_credit) == 1
              and kimi_credit[0].get("kind") == "credit",
              f"{len(kimi_free)} {len(kimi_credit)}")

        # Session model switching for same-account credit continuation.
        sconn = sqlite3.connect(str(model_db))
        sconn.execute(
            "INSERT OR REPLACE INTO sessions "
            "(id, user_id, title, model, last_activity_at) "
            "VALUES ('model-test', 'model-uid', 'Credit chat', "
            "'deepseek-v4.1-flash', ?)",
            (int(time.time() * 1000),),
        )
        sconn.commit()
        sconn.close()
        ok, msg = Bridge.set_session_model(
            "model-test", "deepseek-v4.1-flash-sg", "", "intl", credit_tmp_str
        )
        sconn = sqlite3.connect(str(model_db))
        model_now = sconn.execute(
            "SELECT model FROM sessions WHERE id='model-test'"
        ).fetchone()[0]
        ev_count = sconn.execute(
            "SELECT COUNT(*) FROM session_model_switch_events "
            "WHERE session_id='model-test'"
        ).fetchone()[0]
        sconn.close()
        ok2, msg2 = Bridge.set_session_model(
            "model-test", "deepseek-v4.1-flash", "", "intl", credit_tmp_str
        )
        sconn = sqlite3.connect(str(model_db))
        ev_count2 = sconn.execute(
            "SELECT COUNT(*) FROM session_model_switch_events "
            "WHERE session_id='model-test'"
        ).fetchone()[0]
        sconn.close()
        ok_missing, _ = Bridge.set_session_model(
            "missing-session", "deepseek-v4.1-flash-sg", "", "intl", credit_tmp_str
        )
        check("session model switch updates row and logs an event",
              ok and model_now == "deepseek-v4.1-flash-sg" and ev_count == 1,
              f"{ok} {model_now} {ev_count} {msg}")
        check("session model switch back succeeds and logs a second event",
              ok2 and ev_count2 == 2, f"{ok2} {ev_count2} {msg2}")
        check("missing session model switch fails cleanly", not ok_missing)

        # --- 9) Win32 process termination (unit + isolated dummy PID) ---
        if __import__("platform").system() == "Windows":
            import subprocess as _subprocess

            fake_procs = [
                {"name": "WorkBuddyAI-app.exe", "pid": "111"},
                {"name": "WorkBuddyAI-app.exe", "pid": "222"},
            ]
            calls = {"win": None, "sub": []}

            def fake_win_ok(pids):
                calls["win"] = list(pids)
                return []

            def fake_sub_ok(args, **kwargs):
                calls["sub"].append(list(args))
                return SimpleNamespace(returncode=0)

            with mock.patch.object(ph, "find_running_workbuddy_processes",
                                   return_value=(fake_procs, True)), \
                    mock.patch.object(ph, "_win_terminate_pids", side_effect=fake_win_ok), \
                    mock.patch.object(ph, "subprocess", SimpleNamespace(run=fake_sub_ok)), \
                    mock.patch.object(ph.platform, "system", return_value="Windows"):
                killed_fast, msg_fast = ph.kill_workbuddy_processes()
            check("Win32 termination is tried before taskkill",
                  killed_fast == 2 and calls["win"] == [111, 222] and calls["sub"] == []
                  and "Successfully terminated 2" in msg_fast,
                  f"{killed_fast} {msg_fast} {calls}")

            calls2 = {"win": None, "sub": []}

            def fake_win_partial(pids):
                calls2["win"] = list(pids)
                return [222]

            def fake_sub_ok2(args, **kwargs):
                calls2["sub"].append(list(args))
                return SimpleNamespace(returncode=0)

            with mock.patch.object(ph, "find_running_workbuddy_processes",
                                   return_value=(fake_procs, True)), \
                    mock.patch.object(ph, "_win_terminate_pids", side_effect=fake_win_partial), \
                    mock.patch.object(ph, "subprocess", SimpleNamespace(run=fake_sub_ok2)), \
                    mock.patch.object(ph.platform, "system", return_value="Windows"):
                killed_fb, msg_fb = ph.kill_workbuddy_processes()
            check("failed Win32 PID falls back to taskkill /F /T",
                  killed_fb == 2 and len(calls2["sub"]) == 1
                  and calls2["sub"][0][:3] == ["taskkill", "/F", "/T"]
                  and "222" in calls2["sub"][0],
                  f"{killed_fb} {msg_fb} {calls2}")

            # WorkBuddy Quest shares the "workbuddy" keyword with the real
            # client, but must never be detected, killed, or launched as it.
            check("client process matching ignores WorkBuddy Quest",
                  ph.is_client_process_name("WorkBuddyAI-app.exe")
                  and ph.is_client_process_name("CodeBuddy.exe")
                  and not ph.is_client_process_name("workbuddy-quest.exe")
                  and not ph.is_client_process_name("WorkBuddyQuest.exe")
                  and not ph.is_client_process_name("workbuddy_quest.exe"),
                  "process name predicate")
            fake_snapshot = [
                ("WorkBuddyAI-app.exe", 111),
                ("workbuddy-quest.exe", 222),
                ("python.exe", 333),
            ]
            with mock.patch.object(ph, "_win_process_snapshot",
                                   return_value=fake_snapshot), \
                    mock.patch.object(ph.platform, "system", return_value="Windows"):
                listed, trustworthy = ph.find_running_workbuddy_processes()
            check("Quest is excluded from running WorkBuddy processes",
                  trustworthy
                  and [p["name"] for p in listed] == ["WorkBuddyAI-app.exe"]
                  and [p["pid"] for p in listed] == ["111"],
                  str(listed))

            fake_client = tmp2 / "WorkBuddyAI.exe"
            fake_quest = tmp2 / "workbuddy-quest.exe"
            fake_client.write_bytes(b"stub")
            fake_quest.write_bytes(b"stub")
            check("WorkBuddy executable validation rejects Quest",
                  ph.is_client_executable_path(str(fake_client))
                  and not ph.is_client_executable_path(str(fake_quest)),
                  f"{fake_client} / {fake_quest}")
            cache_file = tmp2 / "exe_cache"
            cache_file.write_text(str(fake_quest), encoding="utf-8")
            with mock.patch.object(ph, "CACHE_EXE_FILE", cache_file):
                cached_quest = ph._get_cached_exe()
            cache_file.write_text(str(fake_client), encoding="utf-8")
            with mock.patch.object(ph, "CACHE_EXE_FILE", cache_file):
                cached_client = ph._get_cached_exe()
            check("cached executable path ignores a stale Quest path",
                  cached_quest == "" and cached_client == str(fake_client),
                  f"{cached_quest!r} / {cached_client!r}")
            check("POSIX command matching uses the executable token",
                  ph.is_client_command_line(
                      "WorkBuddyAI",
                      "/Applications/WorkBuddyAI.app/Contents/MacOS/WorkBuddyAI --type=renderer",
                  )
                  and not ph.is_client_command_line(
                      "workbuddy-quest",
                      "/opt/workbuddy-quest/workbuddy-quest --switch a@b",
                  )
                  and not ph.is_client_command_line(
                      "python3",
                      "python3 gui.py --project '/home/me/workbuddy account rotate'",
                  ))

            ping = Path(os.environ.get("SystemRoot", r"C:\Windows")) / "System32" / "ping.exe"
            if ping.exists():
                dummy_dir = tmp2 / "dummy"
                dummy_dir.mkdir()
                dummy_exe = dummy_dir / "workbuddy-dummy-probe.exe"
                shutil.copy2(ping, dummy_exe)
                proc = None
                try:
                    proc = _subprocess.Popen(
                        [str(dummy_exe), "-n", "60", "127.0.0.1"],
                        stdout=_subprocess.DEVNULL,
                        stderr=_subprocess.DEVNULL,
                        creationflags=getattr(_subprocess, "CREATE_NO_WINDOW", 0),
                    )
                    deadline = time.time() + 3
                    seen = []
                    while time.time() < deadline:
                        seen = [p for p in ph._win_process_snapshot() if p[1] == proc.pid]
                        if seen:
                            break
                        time.sleep(0.02)
                    check("process snapshot lists a matching probe process",
                          any(name.lower() == "workbuddy-dummy-probe.exe"
                              for name, _pid in seen),
                          str(seen))
                    failures = ph._win_terminate_pids([proc.pid])
                    try:
                        proc.wait(timeout=5)
                    except Exception:
                        pass
                    check("Win32 terminate_pids terminates only the requested PID",
                          failures == [] and proc.poll() is not None,
                          f"{failures} {proc.poll()}")
                finally:
                    if proc is not None and proc.poll() is None:
                        proc.kill()
    finally:
        shutil.rmtree(str(tmp2), ignore_errors=True)
