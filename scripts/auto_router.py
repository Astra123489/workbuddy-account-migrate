#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Automatic WorkBuddy account router (command line).

Watches the daily free-model quota (or paid credits) of the signed-in account.
When the quota is used up it switches to another saved account and hands the
active conversation over, then restarts WorkBuddy so the task can be continued.
Accounts opted in with ``--credit-uid`` continue on the mapped paid model using
credits after their free quota runs out; ``--mode credit`` rotates accounts on
paid-credit exhaustion instead.

Usage:
  python scripts/auto_router.py --status          # print quota only
  python scripts/auto_router.py --once            # check once, switch if needed
  python scripts/auto_router.py --watch           # keep watching (Ctrl+C to stop)
  python scripts/auto_router.py --once --dry-run  # preview without switching
  python scripts/auto_router.py --mode credit --once
  python scripts/auto_router.py --credit-uid <UID> --save

Notes:
  Exhaustion is detected from a real HTTP 429 quota error in the client's own
  logs, not from the mere presence of ``model-rate-limit-cap``: the client
  also rewrites that file when a handed-off conversation is opened, so a new
  account can inherit the previous account's "used up" timestamp.  Free-quota
  exhaustion (``quota_token_limit``) and paid credit exhaustion
  (``quota_balance_exhausted`` / "Credits exhausted") are classified separately.
  If a numeric ``remaining`` field ever appears it is honoured first, enabling
  proactive switching via ``--margin``.
"""

import argparse
import sys
from pathlib import Path

PROJECT_ROOT = Path(__file__).resolve().parent.parent
if str(PROJECT_ROOT) not in sys.path:
    sys.path.insert(0, str(PROJECT_ROOT))

from gui_app.utils.auto_router import (  # noqa: E402
    FREE_MODEL_CHOICES,
    MODE_CREDIT,
    MODE_FREE_QUOTA,
    AccountRouter,
    RouterConfig,
)


def _fmt_quota(state: dict) -> str:
    """Format a single model's quota snapshot as one line."""
    if not state:
        return "no data"
    if state.get("is_capped"):
        reset = state.get("reset_friendly") or "-"
        return f"exhausted (resets {reset})"
    remaining = state.get("remaining")
    if remaining is not None:
        return f"{remaining} left"
    if state.get("cap_present"):
        # A cap exists but no 429 backs it up: inherited from a conversation.
        return "ready (no quota error reported)"
    return "ready"


def cmd_status(router: AccountRouter) -> int:
    """Print the current account and the quota of every saved account."""
    decision = router.evaluate()
    model_name = decision.get("model_name") or router.config.model
    print(f"Mode:    {router.config.mode_label()} ({router.config.mode})")
    paid = decision.get("paid_model")
    if paid:
        print(f"Credits: {decision.get('paid_model_name') or paid} ({paid})")
    print(f"Min credits for paid model: {router.config.min_credit_balance:g}")
    print(f"Model:   {model_name} ({router.config.model})")
    print(f"Current: {decision.get('current_email') or '-'} "
          f"({decision.get('current_uid') or '-'})")
    print(f"Quota:   {_fmt_quota(decision.get('current_quota') or {})}")
    if decision.get("using_credit"):
        print("State:   using paid credits after free quota exhaustion")
    if decision.get("using_free"):
        print("State:   using free quota after paid credit exhaustion")
    if decision.get("credit_exhausted"):
        print("Credits: exhausted")
    print(f"Action:  {decision.get('action')} - {decision.get('reason')}")

    accounts = router.accounts()
    if not accounts:
        print("\nNo saved accounts (saved_accounts/ is empty).")
        return 0

    print("\nAccounts:")
    for acc in accounts:
        state = (acc.get("quota", {}).get("models") or {}).get(router.config.model, {})
        mark = "*" if acc.get("is_current") else " "
        credit_flag = (
            " [credits]"
            if router.config.uses_credits_for(acc.get("uid", ""))
            else ""
        )
        print(f"  {mark} {acc.get('email', acc['uid']):<36} {_fmt_quota(state)}{credit_flag}")

    candidates = decision.get("candidates") or []
    if candidates:
        print("\nCandidates (highest priority first):")
        for item in candidates:
            print(f"  - {item.get('email')}")
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Automatic WorkBuddy free-quota account router",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=__doc__,
    )
    parser.add_argument("--status", action="store_true", help="print quota only, never switch")
    parser.add_argument("--once", action="store_true", help="check once and switch if needed")
    parser.add_argument("--watch", action="store_true", help="keep watching (instant log trigger)")
    parser.add_argument("--model",
                        help="free model to monitor (choices are discovered from "
                             "WorkBuddy's product config; default: deepseek-v4.1-flash)")
    parser.add_argument("--mode", choices=[MODE_FREE_QUOTA, MODE_CREDIT],
                        help="routing mode: free_quota (rotate on free quota exhaustion) "
                             "or credit (rotate on paid credit exhaustion)")
    parser.add_argument("--credit-uid", action="append", default=None, metavar="UID",
                        help="allow this saved account to use paid credits after its free "
                             "quota is exhausted (repeatable)")
    parser.add_argument("--clear-credit-uids", action="store_true",
                        help="remove all per-account paid credit fallback opt-ins")
    parser.add_argument("--edition", choices=["intl", "domestic"],
                        help="WorkBuddy edition (default: intl)")
    parser.add_argument("--custom-dir", default="", help="custom data directory")
    parser.add_argument("--interval", type=int, help="fallback check interval in seconds")
    parser.add_argument("--no-instant", action="store_true",
                        help="disable the instant quota-log trigger and poll only")
    parser.add_argument("--margin", type=int,
                        help="switch when the remaining count drops to this value")
    parser.add_argument("--min-credit", type=float,
                        help="minimum credit balance required to use the paid model "
                             "(accounts below it are skipped; default 10)")
    parser.add_argument("--dry-run", action="store_true",
                        help="log actions without switching")
    parser.add_argument("--no-resume", action="store_true",
                        help="do not hand off the active conversation")
    parser.add_argument("--no-restart", action="store_true",
                        help="do not restart WorkBuddy after switching")
    parser.add_argument("--no-restore-chat", action="store_true",
                        help="do not reopen the conversation after the restart")
    parser.add_argument("--no-continue", action="store_true",
                        help="do not send the automatic continue message")
    parser.add_argument("--save", action="store_true",
                        help="persist these options to auto_router_config.json")
    return parser


def make_config(args: argparse.Namespace) -> RouterConfig:
    cfg = RouterConfig.load()
    if args.model:
        cfg.model = args.model
    if args.mode:
        cfg.mode = args.mode
    if args.clear_credit_uids:
        cfg.credit_uids = []
    if args.credit_uid:
        for uid in args.credit_uid:
            text = (uid or "").strip()
            if text and text not in cfg.credit_uids:
                cfg.credit_uids.append(text)
    if args.edition:
        cfg.edition = args.edition
    if args.custom_dir:
        cfg.custom_dir = args.custom_dir
    if args.interval:
        cfg.poll_interval_sec = max(10, args.interval)
    if args.no_instant:
        cfg.instant_trigger = False
    if args.margin is not None:
        cfg.safety_margin = max(0, args.margin)
    if args.min_credit is not None:
        cfg.min_credit_balance = max(0.0, float(args.min_credit))
    if args.dry_run:
        cfg.dry_run = True
    if args.no_resume:
        cfg.resume_session = False
    if args.no_restart:
        cfg.restart_app = False
    if args.no_restore_chat:
        cfg.restore_chat = False
    if args.no_continue:
        cfg.auto_continue = False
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
        return 0 if decision.get("action") in ("stay", "switch", "none", "use_credit", "use_free") else 1

    # --watch
    mode = "instant log trigger" if cfg.instant_trigger else "interval polling"
    print(f"Watching ({mode}, fallback {cfg.poll_interval_sec}s). Press Ctrl+C to stop.")
    router.start()
    try:
        while router.is_running():
            import time
            time.sleep(0.5)
    except KeyboardInterrupt:
        print("\nStopping...")
    finally:
        router.stop()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
