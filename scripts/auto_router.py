#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""自动账号路由（命令行版）

监控当前登录账号的免费模型每日额度；额度用尽后自动切换到还有额度的
已保存账号，并把正在进行的对话一并移交过去，重启 WorkBuddy 后继续。

用法:
  python scripts/auto_router.py --status        # 只打印各账号额度
  python scripts/auto_router.py --once          # 检查一次，需要时切换
  python scripts/auto_router.py --watch         # 常驻监控（Ctrl+C 退出）
  python scripts/auto_router.py --once --dry-run  # 预演，不真正切换

说明:
  WorkBuddy 目前在 ``model-rate-limit-cap`` 里只记录“被限流的重置时间”，
  不记录剩余次数，因此默认以“出现 cap 且 resetAt 尚未到达”判定额度用尽。
  若以后出现 ``remaining`` 字段，会优先按剩余次数判断（配合 --margin 提前切换）。
"""

import argparse
import sys
from pathlib import Path

PROJECT_ROOT = Path(__file__).resolve().parent.parent
if str(PROJECT_ROOT) not in sys.path:
    sys.path.insert(0, str(PROJECT_ROOT))

from gui_app.utils.auto_router import (  # noqa: E402
    FREE_MODEL_CHOICES,
    AccountRouter,
    RouterConfig,
)


def _fmt_quota(state: dict) -> str:
    """把单个模型的额度快照格式化成一行文本。"""
    if not state:
        return "无数据"
    if state.get("is_capped"):
        reset = state.get("reset_friendly") or "-"
        return f"已用尽（{reset} 重置）"
    remaining = state.get("remaining")
    if remaining is not None:
        return f"剩余 {remaining} 次"
    return "可用"


def cmd_status(router: AccountRouter) -> int:
    """打印当前账号与所有候选账号的额度。"""
    decision = router.evaluate()
    model_name = decision.get("model_name") or router.config.model
    print(f"目标模型: {model_name} ({router.config.model})")
    print(f"当前账号: {decision.get('current_email') or '-'} "
          f"({decision.get('current_uid') or '-'})")
    print(f"当前额度: {_fmt_quota(decision.get('current_quota') or {})}")
    print(f"判定: {decision.get('action')} — {decision.get('reason')}")

    accounts = router.accounts()
    if not accounts:
        print("\n没有已保存的账号（saved_accounts/ 为空）。")
        return 0

    print("\n账号列表:")
    for acc in accounts:
        state = (acc.get("quota", {}).get("models") or {}).get(router.config.model, {})
        mark = "*" if acc.get("is_current") else " "
        print(f"  {mark} {acc.get('email', acc['uid']):<36} {_fmt_quota(state)}")

    candidates = decision.get("candidates") or []
    if candidates:
        print("\n可切换候选（优先级从高到低）:")
        for item in candidates:
            print(f"  - {item.get('email')}")
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="WorkBuddy 免费额度自动换号路由",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=__doc__,
    )
    parser.add_argument("--status", action="store_true", help="只打印额度，不做任何切换")
    parser.add_argument("--once", action="store_true", help="检查一次，必要时切换")
    parser.add_argument("--watch", action="store_true", help="常驻监控，按间隔反复检查")
    parser.add_argument("--model", choices=sorted(FREE_MODEL_CHOICES),
                        help="要监控的免费模型（默认 deepseek-v4.1-flash）")
    parser.add_argument("--edition", choices=["intl", "domestic"],
                        help="WorkBuddy 版本（默认 intl）")
    parser.add_argument("--custom-dir", default="", help="自定义数据目录")
    parser.add_argument("--interval", type=int, help="监控间隔秒数")
    parser.add_argument("--margin", type=int, help="剩余次数低于该值时提前切换")
    parser.add_argument("--dry-run", action="store_true", help="只记录将要执行的操作，不真正切换")
    parser.add_argument("--no-resume", action="store_true", help="切换时不移交当前对话")
    parser.add_argument("--no-restart", action="store_true", help="切换后不自动重启 WorkBuddy")
    parser.add_argument("--save", action="store_true", help="把本次参数写入 auto_router_config.json")
    return parser


def make_config(args: argparse.Namespace) -> RouterConfig:
    cfg = RouterConfig.load()
    if args.model:
        cfg.model = args.model
    if args.edition:
        cfg.edition = args.edition
    if args.custom_dir:
        cfg.custom_dir = args.custom_dir
    if args.interval:
        cfg.poll_interval_sec = max(10, args.interval)
    if args.margin is not None:
        cfg.safety_margin = max(0, args.margin)
    if args.dry_run:
        cfg.dry_run = True
    if args.no_resume:
        cfg.resume_session = False
    if args.no_restart:
        cfg.restart_app = False
    if args.save:
        cfg.save()
    return cfg


def main(argv=None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)

    if not any((args.status, args.once, args.watch)):
        parser.print_help()
        return 1

    cfg = make_config(args)
    router = AccountRouter(cfg, log_cb=lambda line: print(line, flush=True))

    if args.status:
        return cmd_status(router)

    if args.once:
        decision = router.run_once()
        return 0 if decision.get("action") in ("stay", "switch", "none") else 1

    # --watch
    print(f"开始监控：每 {cfg.poll_interval_sec}s 检查一次，Ctrl+C 退出。")
    router.start()
    try:
        while router.is_running():
            import time
            time.sleep(0.5)
    except KeyboardInterrupt:
        print("\n正在停止...")
    finally:
        router.stop()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
