#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""自动换号路由（gui_app/utils/auto_router.py）的单元测试。

由 ``tests/run_tests.py`` 调用；全部在临时目录中运行，不触碰真实账号数据。
调用方式::

    from test_auto_router import router_tests
    router_tests(check, ROOT)
"""

import json
import shutil
import sqlite3
import sys
import tempfile
import time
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

    # --- 1) 免费模型 ID 归一化 ---
    check("DeepSeek-V4.1-Flash 正确归一化",
          Bridge._free_model_key("deepseek-v4.1-flash") == "deepseek-v4.1-flash")
    check("DeepSeek-SG 变体不被误认成免费模型",
          Bridge._free_model_key("deepseek-v4.1-flash-sg") is None)
    check("HY4 免费版与普通版分开",
          Bridge._free_model_key("hy4-flash-free") == "hy4-flash-free"
          and Bridge._free_model_key("hy4-flash") == "hy4-flash")
    check("未知模型返回 None", Bridge._free_model_key("gpt-5") is None)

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
    check("每日切换上限至少为 1", cfg.max_switches_per_day == 1)

    # --- 3) 额度解析：cap 文件 + 可选 remaining ---
    tmp = Path(tempfile.mkdtemp(prefix="wb-router-"))
    try:
        uid = "aaaaaaaa-1111-2222-3333-444444444444"
        scoped = tmp / f"storage/user-{uid}-personal/scoped/deadbeef"
        scoped.mkdir(parents=True)

        (scoped / "model-rate-limit-cap").write_text(json.dumps({
            f"{uid}\u0000personal": {
                "deepseek-v4.1-flash": {"resetAt": 9999999999999},
            }
        }), encoding="utf-8")
        state = Bridge.get_account_quota(uid, "intl", str(tmp))["models"]["deepseek-v4.1-flash"]
        check("cap 文件被识别为已用尽", state["is_capped"] is True)
        check("cap 文件提供重置时间", bool(state["reset_dt_str"]))

        (scoped / "model-rate-limit-cap").write_text(json.dumps({
            f"{uid}\u0000personal": {
                "deepseek-v4.1-flash": {"remaining": 0},
            }
        }), encoding="utf-8")
        state = Bridge.get_account_quota(uid, "intl", str(tmp))["models"]["deepseek-v4.1-flash"]
        check("remaining=0 视为用尽", state["is_capped"] is True and state["remaining"] == 0)

        (scoped / "model-rate-limit-cap").write_text(json.dumps({
            f"{uid}\u0000personal": {
                "deepseek-v4.1-flash": {"remaining": 7},
            }
        }), encoding="utf-8")
        state = Bridge.get_account_quota(uid, "intl", str(tmp))["models"]["deepseek-v4.1-flash"]
        check("remaining>0 视为可用", state["is_capped"] is False and state["remaining"] == 7)

        # 当前客户端按 scope 存桶，文件内容直接是 {modelId: bucket}（没有账号外层）
        (scoped / "model-rate-limit-cap").write_text(json.dumps({
            "hy4flash-free": {"resetAt": 9999999999999, "optedIn": True},
            "deepseek-v4.1-flash": {"resetAt": 9999999999999},
        }), encoding="utf-8")
        state = Bridge.get_account_quota(uid, "intl", str(tmp))["models"]
        check("扁平 cap 布局可识别 DeepSeek", state["deepseek-v4.1-flash"]["is_capped"] is True)
        check("扁平 cap 布局可识别 HY4-Flash", state["hy4-flash-free"]["is_capped"] is True)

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

        # 冷却中的账号应被跳过
        router.state.last_switch["best"] = time.time()
        cfg.cooldown_sec = 300
        decision = router.evaluate()
        check("冷却中的账号被跳过", decision.get("target_uid") == "near", str(decision))

        # 全部用尽 → none
        for acc in accounts:
            acc["quota"]["models"]["deepseek-v4.1-flash"] = {"is_capped": True, "remaining": None}
        decision = router.evaluate()
        check("所有账号都用尽时不再切换", decision["action"] == "none", str(decision))

        # 当前账号可用 → stay
        accounts[0]["quota"]["models"]["deepseek-v4.1-flash"] = {"is_capped": False, "remaining": 5}
        decision = router.evaluate()
        check("当前账号有额度时不切换", decision["action"] == "stay", str(decision))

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
