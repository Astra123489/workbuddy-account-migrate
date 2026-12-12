#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""WorkBuddy Account & Session Migrate GUI Entrypoint."""

import sys
import os
from pathlib import Path

# Ensure root and scripts are in sys.path
ROOT_DIR = Path(__file__).resolve().parent
if str(ROOT_DIR) not in sys.path:
    sys.path.insert(0, str(ROOT_DIR))

scripts_dir = ROOT_DIR / "scripts"
if str(scripts_dir) not in sys.path:
    sys.path.insert(0, str(scripts_dir))


def main():
    # Handle command-line help
    if len(sys.argv) > 1 and sys.argv[1] in ("--help", "-h"):
        print("WorkBuddy Account & Session Migrate GUI")
        print("Usage:")
        print("  python gui.py                         Launch desktop GUI")
        print("  python gui.py --switch <email_or_uid> Switch active login and restart WorkBuddy")
        print("  python gui.py --list-accounts         List all saved switchable accounts")
        print("  python gui.py --help                  Show this help message")
        sys.exit(0)

    # Handle quick list of accounts (sorted by last used)
    if len(sys.argv) > 1 and sys.argv[1] in ("--list-accounts", "-l"):
        from gui_app.utils.bridge import Bridge
        diag = Bridge.get_diagnose_info()
        accounts = [a for a in diag.get("accounts", []) if a.get("has_saved_login")]
        print(f"Discovered {len(accounts)} switchable accounts (sorted by Last Used):")
        print(f"  {'#':<3} {'Gmail / Account':<28} {'HY4 Flash Quota':<22} {'Last Used':<22} {'UID'}")
        print("  " + "-" * 105)
        for i, acc in enumerate(accounts, 1):
            uid = acc["user_id"]
            email = acc.get("email") or "(unknown)"
            last_used = acc.get("last_used_str", "-")
            curr_tag = f"[{last_used}]"
            quota_tag = acc.get("hy4_quota_str", "🟢 Available")
            print(f"  {i:2d}. {email:<28} {quota_tag:<22} {curr_tag:<22} (UID: {uid})")
        sys.exit(0)

    # Handle quick command-line account switch
    if len(sys.argv) > 1 and sys.argv[1] in ("--switch", "-s"):
        if len(sys.argv) < 3:
            print("Usage: python gui.py --switch <email_or_uid>")
            sys.exit(1)
        target = sys.argv[2]
        from gui_app.utils.bridge import Bridge
        saved = Bridge.get_saved_accounts()
        matched_uid = None
        for uid, acc in saved.items():
            if target.lower() in (uid.lower(), acc.get("email", "").lower()):
                matched_uid = uid
                break
        if not matched_uid:
            print(f"❌ Account '{target}' not found in saved accounts.")
            print("Available accounts:")
            for uid, acc in saved.items():
                print(f"  • {acc.get('email', '(unknown)')} ({uid})")
            sys.exit(1)
        ok, msg = Bridge.switch_active_account(matched_uid, restart_app=True)
        print(msg)
        sys.exit(0 if ok else 1)

    # Enable High-DPI scaling
    os.environ["QT_AUTO_SCREEN_SCALE_FACTOR"] = "1"

    from PySide6.QtWidgets import QApplication
    from PySide6.QtCore import Qt
    from gui_app.app import MainWindow

    # Configure application
    app = QApplication(sys.argv)
    app.setApplicationName("WorkBuddy Account Migrate")
    app.setOrganizationName("WorkBuddy Community")

    window = MainWindow()
    window.show()

    sys.exit(app.exec())


if __name__ == "__main__":
    main()
