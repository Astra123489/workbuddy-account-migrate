"""Main Window and Application Entry for WorkBuddy Migrate GUI."""

import sys
from pathlib import Path
from PySide6.QtWidgets import (
    QMainWindow, QWidget, QVBoxLayout, QHBoxLayout, QLabel,
    QPushButton, QTabWidget, QFrame, QMessageBox, QMenuBar, QMenu, QInputDialog
)
from PySide6.QtCore import Qt, QTimer
from PySide6.QtGui import QIcon, QAction

from gui_app.tabs.account_tab import AccountTab
from gui_app.tabs.session_tab import SessionTab
from gui_app.tabs.tasks_tab import TasksTab
from gui_app.tabs.backup_tab import BackupTab
from gui_app.tabs.router_tab import RouterTab
from gui_app.tabs.dashboard_tab import DashboardTab
from gui_app.utils.bridge import Bridge
from gui_app.utils.process_helper import (
    find_running_workbuddy_processes,
    kill_workbuddy_processes,
    find_workbuddy_executable,
    launch_workbuddy,
    restart_workbuddy,
)
from gui_app.style import MODERN_STYLE
from gui_app.worker import run_async


class MainWindow(QMainWindow):
    """Main Application Window."""

    def __init__(self):
        super().__init__()
        self.setWindowTitle("WorkBuddy Account & Session Migrate Tool v1.6.4")
        self.resize(1100, 780)
        self.setMinimumSize(900, 600)
        self.setStyleSheet(MODERN_STYLE)

        self._init_menu()
        self._init_ui()

        # Periodic process check timer (every 4 seconds)
        self.proc_timer = QTimer(self)
        self.proc_timer.timeout.connect(self._check_processes)
        self.proc_timer.start(4000)
        self._check_processes()

    def _init_menu(self):
        menu_bar = self.menuBar()

        # File Menu
        file_menu = menu_bar.addMenu("File (&F)")
        act_refresh_all = QAction("🔄 Refresh All Data", self)
        act_refresh_all.setShortcut("F5")
        act_refresh_all.triggered.connect(self._refresh_all)
        file_menu.addAction(act_refresh_all)

        file_menu.addSeparator()
        act_exit = QAction("Exit (&X)", self)
        act_exit.setShortcut("Ctrl+Q")
        act_exit.triggered.connect(self.close)
        file_menu.addAction(act_exit)

        # Tools Menu
        tools_menu = menu_bar.addMenu("Tools (&T)")
        act_quick_switch = QAction("🔑 Switch Active Account...", self)
        act_quick_switch.triggered.connect(self._on_quick_switch_account)
        tools_menu.addAction(act_quick_switch)

        tools_menu.addSeparator()
        act_restart_proc = QAction("🔄 Restart WorkBuddy Client", self)
        act_restart_proc.triggered.connect(self._on_restart_processes)
        tools_menu.addAction(act_restart_proc)

        act_launch_proc = QAction("🚀 Launch WorkBuddy Client", self)
        act_launch_proc.triggered.connect(self._on_launch_processes)
        tools_menu.addAction(act_launch_proc)

        tools_menu.addSeparator()
        act_check_proc = QAction("🔍 Check WorkBuddy Process Status", self)
        act_check_proc.triggered.connect(self._check_processes)
        tools_menu.addAction(act_check_proc)

        act_kill_proc = QAction("⏹️ Safely Close WorkBuddy Processes", self)
        act_kill_proc.triggered.connect(self._on_kill_processes)
        tools_menu.addAction(act_kill_proc)

        # Help Menu
        help_menu = menu_bar.addMenu("Help (&H)")
        act_guide = QAction("📖 Migration Guide & Troubleshooting", self)
        act_guide.triggered.connect(self._show_guide)
        help_menu.addAction(act_guide)

        act_about = QAction("About (&A)", self)
        act_about.triggered.connect(self._show_about)
        help_menu.addAction(act_about)

    def _init_ui(self):
        central_widget = QWidget(self)
        self.setCentralWidget(central_widget)
        main_layout = QVBoxLayout(central_widget)
        main_layout.setContentsMargins(14, 12, 14, 12)
        main_layout.setSpacing(10)

        # Top Header Bar
        header_card = QFrame()
        header_card.setProperty("class", "Card")
        header_layout = QHBoxLayout(header_card)
        header_layout.setContentsMargins(12, 10, 12, 10)

        # Title & Subtitle
        title_box = QVBoxLayout()
        title_box.setSpacing(2)
        title_lbl = QLabel("<span style='font-size: 17px; font-weight: bold; color: #0f172a;'>WorkBuddy Account & Session Migration Tool</span>")
        subtitle_lbl = QLabel("<span style='color: #64748b; font-size: 12px;'>One-click merge for conversations, memory, and MCP connectors · Cross-edition support</span>")
        title_box.addWidget(title_lbl)
        title_box.addWidget(subtitle_lbl)
        header_layout.addLayout(title_box)

        header_layout.addStretch()

        # Process Monitor Indicator
        proc_box = QHBoxLayout()
        proc_box.setSpacing(8)

        self.proc_status_badge = QLabel("🟢 WorkBuddy is closed (Safe)")
        self.proc_status_badge.setStyleSheet(
            "background-color: #f0fdf4; border: 1px solid #bbf7d0; "
            "color: #16a34a; font-weight: 600; padding: 5px 10px; border-radius: 6px;"
        )
        proc_box.addWidget(self.proc_status_badge)

        self.btn_restart_proc = QPushButton("🔄 Restart WorkBuddy")
        self.btn_restart_proc.setToolTip("Restart WorkBuddy so newly merged sessions and memory appear immediately")
        self.btn_restart_proc.clicked.connect(self._on_restart_processes)
        proc_box.addWidget(self.btn_restart_proc)

        self.btn_kill_proc = QPushButton("Close WorkBuddy")
        self.btn_kill_proc.setProperty("class", "DangerButton")
        self.btn_kill_proc.setVisible(False)
        self.btn_kill_proc.clicked.connect(self._on_kill_processes)
        proc_box.addWidget(self.btn_kill_proc)

        header_layout.addLayout(proc_box)
        main_layout.addWidget(header_card)

        # Main Tabs Widget
        self.tabs = QTabWidget()

        self.tab_account = AccountTab(self)
        self.tab_session = SessionTab(self)
        self.tab_tasks = TasksTab(self)
        self.tab_backup = BackupTab(self)
        self.tab_router = RouterTab(self)
        self.tab_dashboard = DashboardTab(self)

        self.tabs.addTab(self.tab_account, "🔀 Full Account Merge")
        self.tabs.addTab(self.tab_session, "💬 Single Session Migration")
        self.tabs.addTab(self.tab_tasks, "📋 Tasks & Todos Recovery")
        self.tabs.addTab(self.tab_backup, "📦 Backup History & Rollback")
        self.tabs.addTab(self.tab_router, "🤖 Auto Account Router")
        self.tabs.addTab(self.tab_dashboard, "📊 Usage Dashboard")

        main_layout.addWidget(self.tabs)

    def _check_processes(self):
        """Run the process scan off the GUI thread (``tasklist`` can stall the UI)."""
        if getattr(self, "_proc_check_running", False):
            return
        self._proc_check_running = True
        run_async(
            find_running_workbuddy_processes,
            on_success=self._on_process_check_done,
            on_error=self._on_process_check_failed,
        )

    def _on_process_check_done(self, result):
        self._proc_check_running = False
        procs, ok = result
        if procs:
            count = len(procs)
            names = ", ".join(set(p["name"] for p in procs))
            self.proc_status_badge.setText(f"⚠️ WorkBuddy is running ({count} process(es): {names})")
            self.proc_status_badge.setStyleSheet(
                "background-color: #fffbeb; border: 1px solid #fde68a; "
                "color: #b45309; font-weight: 600; padding: 5px 10px; border-radius: 6px;"
            )
            self.btn_kill_proc.setVisible(True)
            self.btn_restart_proc.setText("🔄 Restart WorkBuddy")
        else:
            self.proc_status_badge.setText("🟢 WorkBuddy is closed (Recommended, prevents WAL lock conflicts)")
            self.proc_status_badge.setStyleSheet(
                "background-color: #f0fdf4; border: 1px solid #bbf7d0; "
                "color: #16a34a; font-weight: 600; padding: 5px 10px; border-radius: 6px;"
            )
            self.btn_kill_proc.setVisible(False)
            self.btn_restart_proc.setText("🚀 Launch WorkBuddy")

    def _on_process_check_failed(self, msg):
        self._proc_check_running = False

    def _on_kill_processes(self):
        reply = QMessageBox.question(
            self,
            "Close WorkBuddy Processes",
            "Are you sure you want to close running WorkBuddy processes?\n\n"
            "Closing the client prevents SQLite database file locks and ensures all WAL log buffers are flushed to disk.",
            QMessageBox.Yes | QMessageBox.No,
            QMessageBox.Yes,
        )
        if reply == QMessageBox.Yes:
            self.btn_kill_proc.setEnabled(False)
            self.btn_restart_proc.setEnabled(False)
            self.statusBar().showMessage("Closing WorkBuddy processes...", 0)
            run_async(
                kill_workbuddy_processes,
                on_success=self._on_kill_done,
                on_error=self._on_process_action_failed,
            )

    def _on_kill_done(self, result):
        killed, msg = result
        self.btn_kill_proc.setEnabled(True)
        self.btn_restart_proc.setEnabled(True)
        self.statusBar().showMessage(msg, 4000)
        self._check_processes()
        QMessageBox.information(self, "Process Management", msg)

    def _on_restart_processes(self):
        self.btn_restart_proc.setEnabled(False)
        self.statusBar().showMessage("Checking WorkBuddy processes...", 0)
        run_async(
            find_running_workbuddy_processes,
            on_success=self._on_restart_precheck_done,
            on_error=self._on_process_action_failed,
        )

    def _on_restart_precheck_done(self, result):
        procs, _ = result
        if procs:
            reply = QMessageBox.question(
                self,
                "Restart WorkBuddy",
                "Restarting WorkBuddy will terminate running processes and start a fresh instance.\n\n"
                "This flushes SQLite locks and ensures newly migrated sessions and memory appear in the UI.\n\n"
                "Do you want to proceed with restart?",
                QMessageBox.Yes | QMessageBox.No,
                QMessageBox.Yes,
            )
            if reply != QMessageBox.Yes:
                self.btn_restart_proc.setEnabled(True)
                return

        self.statusBar().showMessage("Restarting WorkBuddy...", 0)
        run_async(
            restart_workbuddy,
            on_success=lambda result: self._on_process_action_done("Restart WorkBuddy", result),
            on_error=lambda msg: self._on_process_action_failed(msg),
        )

    def _on_launch_processes(self):
        self.btn_restart_proc.setEnabled(False)
        self.statusBar().showMessage("Launching WorkBuddy...", 0)
        run_async(
            launch_workbuddy,
            on_success=lambda result: self._on_process_action_done("Launch WorkBuddy", result),
            on_error=lambda msg: self._on_process_action_failed(msg),
        )

    def _on_process_action_done(self, title, result):
        self.btn_restart_proc.setEnabled(True)
        self.btn_kill_proc.setEnabled(True)
        ok, msg = result
        QTimer.singleShot(1500, self._check_processes)
        if ok:
            self.statusBar().showMessage(msg, 4000)
            QMessageBox.information(self, title, msg)
        else:
            QMessageBox.warning(self, title, msg)

    def _on_process_action_failed(self, msg):
        self.btn_restart_proc.setEnabled(True)
        self.btn_kill_proc.setEnabled(True)
        QMessageBox.warning(self, "Process Management", f"Operation failed: {msg}")

    def _on_quick_switch_account(self):
        saved = Bridge.get_saved_accounts()
        if not saved:
            QMessageBox.information(self, "No Saved Accounts", "No saved account credentials found.")
            return

        items = []
        uid_map = []
        current_uid = self.tab_account.diagnose_data.get("client_login_uid", "")
        for uid, acc in saved.items():
            email = acc.get("email") or uid
            is_curr = (uid == current_uid)
            prefix = "✅ [Current] " if is_curr else ""
            last_used = Bridge.format_last_used(acc.get("mtime", 0), is_curr)
            items.append(f"{prefix}{email} - {last_used} ({uid[:8]}...)")
            uid_map.append(uid)

        item, ok = QInputDialog.getItem(
            self,
            "Switch Active Account",
            "Select an account to switch WorkBuddy login to:",
            items,
            0,
            False,
        )
        if ok and item:
            idx = items.index(item)
            selected_uid = uid_map[idx]
            self.tab_account._on_switch_active_account(selected_uid)

    def _refresh_all(self):
        self.tab_account.refresh_data()
        self.tab_session.refresh_sessions()
        self.tab_tasks.refresh_tasks()
        self.tab_backup.refresh_backups()
        self.tab_router.refresh_status()
        self.tab_dashboard.refresh_usage()
        self._check_processes()

    def _show_guide(self):
        msg = (
            "<h3>WorkBuddy Migration Guide & FAQ</h3>"
            "<p><b>1. Why did my chats disappear after switching accounts?</b><br/>"
            "WorkBuddy isolates chat histories by <code>user_id</code>. Your data remains intact on disk, but the interface filters sessions by current login ID.</p>"
            "<p><b>2. Why should WorkBuddy be closed before migrating?</b><br/>"
            "While running, the client holds database write locks, leaving some updates in <code>-wal</code> buffers, and may overwrite changes when exiting.</p>"
            "<p><b>3. What is the authoritative login UID?</b><br/>"
            "The client session panel directly filters by <code>primary.uid</code> in <code>storage/skeleton/account-snapshot.json</code>. The tool automatically recommends this as the target account.</p>"
            "<p><b>4. How does EdgeSync cloud sync work?</b><br/>"
            "By default, resetting cloud mapping clears old account channel links, so when the client restarts, EdgeSync uploads sessions to the new account's cloud channel.</p>"
        )
        QMessageBox.information(self, "Migration Guide & Best Practices", msg)

    def _show_about(self):
        msg = (
            "<h3>WorkBuddy Account Migrate GUI</h3>"
            "<p><b>Version:</b> 1.6.4</p>"
            "<p><b>Repository:</b> <a href='https://github.com/xiaoliuzhuan666/workbuddy-account-migrate'>xiaoliuzhuan666/workbuddy-account-migrate</a></p>"
            "<p>Supports full account data merge, single session cross-edition migration, task recovery, and one-click rollback.</p>"
        )
        QMessageBox.about(self, "About WorkBuddy Account Migrate", msg)

    def _running_workers(self):
        """Return background workers that are still executing."""
        workers = []
        for tab in (self.tab_account, self.tab_session, self.tab_tasks, self.tab_backup):
            worker = getattr(tab, "worker", None)
            if worker is not None and worker.isRunning():
                workers.append(worker)
        return workers

    def closeEvent(self, event):
        """Refuse to close while a migration/rollback is still writing data.

        Destroying a running QThread (or its parent widget) crashes the process,
        so keep the window open until the background operation has finished.
        """
        if self._running_workers():
            QMessageBox.information(
                self,
                "Operation In Progress",
                "A migration or rollback is still running.\n\n"
                "Please wait for it to finish before closing the window.",
            )
            event.ignore()
            return
        self.proc_timer.stop()
        try:
            self.tab_router.on_app_close()
        except Exception:
            pass
        try:
            self.tab_dashboard.on_app_close()
        except Exception:
            pass
        super().closeEvent(event)
