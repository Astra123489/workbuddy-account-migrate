"""Single Session Migration Tab: Cross-edition (Domestic ⇄ Intl) or Intra-edition migration."""

from pathlib import Path
from PySide6.QtWidgets import (
    QWidget, QVBoxLayout, QHBoxLayout, QLabel, QPushButton,
    QTableWidget, QTableWidgetItem, QHeaderView, QComboBox,
    QLineEdit, QRadioButton, QButtonGroup, QMessageBox,
    QFrame, QSplitter, QPlainTextEdit, QTextBrowser
)
from PySide6.QtCore import Qt, Signal
from PySide6.QtGui import QColor

from gui_app.utils.bridge import Bridge
from gui_app.worker import TaskWorker, run_async, restart_workbuddy_async


def _load_session_conflicts(from_ed, to_ed, sid, source_title):
    """Gather session details for the preview (runs on a background thread)."""
    details = Bridge.get_session_details(from_ed, sid)
    target_details = Bridge.get_session_details(to_ed, sid)
    target_sessions = Bridge.get_sessions(to_ed)
    title_clash = None
    for ts in target_sessions:
        if ts["id"] != sid and ts["title"] == source_title:
            title_clash = ts
            break
    return details, target_details, title_clash


class SessionTab(QWidget):
    """Tab 2: Single session cross-edition / cross-account migration."""

    def __init__(self, parent=None):
        super().__init__(parent)
        self.sessions = []
        self.worker = None
        self._refresh_generation = 0
        self._init_ui()
        self.refresh_sessions()

    def _init_ui(self):
        main_layout = QVBoxLayout(self)
        main_layout.setContentsMargins(12, 12, 12, 12)
        main_layout.setSpacing(10)

        # 1. Edition Direction & Filter Card
        top_card = QFrame()
        top_card.setProperty("class", "Card")
        top_layout = QVBoxLayout(top_card)
        top_layout.setContentsMargins(10, 8, 10, 8)
        top_layout.setSpacing(8)

        direction_row = QHBoxLayout()
        direction_row.addWidget(QLabel("<b>Migration Direction:</b>"))

        self.combo_from = QComboBox()
        self.combo_from.addItem("International (~/.workbuddy-ai)", "intl")
        self.combo_from.addItem("Domestic (~/.workbuddy)", "domestic")
        self.combo_from.currentIndexChanged.connect(lambda: self.refresh_sessions())
        direction_row.addWidget(self.combo_from)

        self.btn_swap = QPushButton("⇄ Swap")
        self.btn_swap.clicked.connect(self._swap_direction)
        direction_row.addWidget(self.btn_swap)

        direction_row.addWidget(QLabel("➡️ <b>Target Edition:</b>"))
        self.combo_to = QComboBox()
        self.combo_to.addItem("Domestic (~/.workbuddy)", "domestic")
        self.combo_to.addItem("International (~/.workbuddy-ai)", "intl")
        direction_row.addWidget(self.combo_to)

        direction_row.addSpacing(20)
        direction_row.addWidget(QLabel("<b>Mode:</b>"))
        self.rb_copy = QRadioButton("Copy (Clone - Keep Source)")
        self.rb_move = QRadioButton("Move (Delete from Source)")
        self.rb_copy.setChecked(True)
        self.mode_group = QButtonGroup(self)
        self.mode_group.addButton(self.rb_copy)
        self.mode_group.addButton(self.rb_move)
        direction_row.addWidget(self.rb_copy)
        direction_row.addWidget(self.rb_move)

        direction_row.addStretch()
        top_layout.addLayout(direction_row)

        # Search Bar Row
        search_row = QHBoxLayout()
        search_row.addWidget(QLabel("🔍 Filter Search:"))
        self.txt_search = QLineEdit()
        self.txt_search.setPlaceholderText("Filter by conversation title, working directory, or Session ID...")
        self.txt_search.textChanged.connect(self._filter_sessions)
        search_row.addWidget(self.txt_search)

        self.btn_refresh = QPushButton("Refresh List")
        self.btn_refresh.clicked.connect(self.refresh_sessions)
        search_row.addWidget(self.btn_refresh)
        top_layout.addLayout(search_row)

        main_layout.addWidget(top_card)

        # 2. Main Horizontal Splitter: Sessions Table on Left, Details & Conflict on Right
        h_splitter = QSplitter(Qt.Horizontal)

        # Left: Sessions Table
        left_widget = QWidget()
        left_layout = QVBoxLayout(left_widget)
        left_layout.setContentsMargins(0, 0, 0, 0)

        self.table = QTableWidget()
        self.table.setColumnCount(6)
        self.table.setHorizontalHeaderLabels(["Title", "Owner (Gmail)", "Last Activity", "Status", "Working Directory", "Session ID"])
        self.table.horizontalHeader().setSectionResizeMode(0, QHeaderView.Stretch)
        self.table.horizontalHeader().setSectionResizeMode(1, QHeaderView.ResizeToContents)
        self.table.horizontalHeader().setSectionResizeMode(2, QHeaderView.ResizeToContents)
        self.table.horizontalHeader().setSectionResizeMode(3, QHeaderView.ResizeToContents)
        self.table.horizontalHeader().setSectionResizeMode(4, QHeaderView.ResizeToContents)
        self.table.horizontalHeader().setSectionResizeMode(5, QHeaderView.ResizeToContents)
        self.table.setSelectionBehavior(QTableWidget.SelectRows)
        self.table.setAlternatingRowColors(True)
        self.table.itemSelectionChanged.connect(self._on_session_selected)
        left_layout.addWidget(self.table)

        h_splitter.addWidget(left_widget)

        # Right: Session Inspector & Conflict Card
        right_card = QFrame()
        right_card.setProperty("class", "Card")
        right_layout = QVBoxLayout(right_card)
        right_layout.setContentsMargins(10, 10, 10, 10)
        right_layout.setSpacing(8)

        right_layout.addWidget(QLabel("<b>Session Details & Conflict Detection</b>"))

        self.preview_browser = QTextBrowser()
        self.preview_browser.setHtml("<p style='color: #64748b;'>Select a conversation on the left to inspect details and conflict status.</p>")
        right_layout.addWidget(self.preview_browser)

        conflict_row = QHBoxLayout()
        conflict_row.addWidget(QLabel("<b>Conflict Strategy:</b>"))
        self.combo_conflict = QComboBox()
        self.combo_conflict.addItem("Overwrite existing target (overwrite)", "overwrite")
        self.combo_conflict.addItem("Keep newer session (newer)", "newer")
        self.combo_conflict.addItem("Skip conflict (skip)", "skip")
        conflict_row.addWidget(self.combo_conflict)
        right_layout.addLayout(conflict_row)

        action_row = QHBoxLayout()
        self.btn_dry_run = QPushButton("👁️ Pre-check (Dry-Run)")
        self.btn_dry_run.clicked.connect(lambda: self._on_start_migration(dry_run=True))
        action_row.addWidget(self.btn_dry_run)

        self.btn_migrate = QPushButton("🚀 Migrate Selected Session")
        self.btn_migrate.setProperty("class", "PrimaryButton")
        self.btn_migrate.clicked.connect(lambda: self._on_start_migration(dry_run=False))
        action_row.addWidget(self.btn_migrate)

        right_layout.addLayout(action_row)
        h_splitter.addWidget(right_card)
        h_splitter.setStretchFactor(0, 6)
        h_splitter.setStretchFactor(1, 4)

        # 3. Vertical Splitter for Upper Panels and Terminal Log
        v_splitter = QSplitter(Qt.Vertical)
        v_splitter.addWidget(h_splitter)

        log_widget = QWidget()
        log_layout = QVBoxLayout(log_widget)
        log_layout.setContentsMargins(0, 0, 0, 0)
        log_layout.setSpacing(4)

        log_header = QHBoxLayout()
        log_header.addWidget(QLabel("<b>Real-Time Execution Log:</b>"))
        btn_clear_log = QPushButton("Clear Log")
        btn_clear_log.setMaximumWidth(80)
        btn_clear_log.clicked.connect(lambda: self.log_viewer.clear())
        log_header.addStretch()
        log_header.addWidget(btn_clear_log)
        log_layout.addLayout(log_header)

        self.log_viewer = QPlainTextEdit()
        self.log_viewer.setProperty("class", "TerminalLog")
        self.log_viewer.setReadOnly(True)
        log_layout.addWidget(self.log_viewer)

        v_splitter.addWidget(log_widget)
        v_splitter.setStretchFactor(0, 7)
        v_splitter.setStretchFactor(1, 3)

        main_layout.addWidget(v_splitter)

    def _swap_direction(self):
        f = self.combo_from.currentIndex()
        t = self.combo_to.currentIndex()
        self.combo_from.setCurrentIndex(t)
        self.combo_to.setCurrentIndex(f)

    def refresh_sessions(self):
        from_edition = self.combo_from.currentData()
        self._refresh_generation += 1
        generation = self._refresh_generation
        run_async(
            Bridge.get_sessions,
            edition=from_edition,
            on_success=lambda sessions: self._on_sessions_ready(sessions, from_edition, generation),
        )

    def _on_sessions_ready(self, sessions, from_edition, generation):
        if generation != self._refresh_generation:
            return
        self.sessions = sessions
        self._filter_sessions()
        self.log(f"Loaded {len(self.sessions)} sessions ({from_edition})")

    def _filter_sessions(self):
        q = self.txt_search.text().lower().strip()
        filtered = []
        for s in self.sessions:
            if not q or q in s["title"].lower() or q in s["cwd"].lower() or q in s["id"].lower():
                filtered.append(s)

        self.table.setRowCount(len(filtered))
        for idx, s in enumerate(filtered):
            title_item = QTableWidgetItem(s["title"])
            owner_text = s.get("user_email") or (s.get("user_id")[:12] + "..." if s.get("user_id") else "-")
            owner_item = QTableWidgetItem(owner_text)
            if s.get("user_email"):
                owner_item.setForeground(QColor("#2563eb"))
            last_item = QTableWidgetItem(s["last_activity_at"])
            last_item.setTextAlignment(Qt.AlignCenter)
            status_item = QTableWidgetItem(s["status"] or "-")
            status_item.setTextAlignment(Qt.AlignCenter)
            cwd_item = QTableWidgetItem(s["cwd"])
            id_item = QTableWidgetItem(s["id"])

            title_item.setData(Qt.UserRole, s)

            self.table.setItem(idx, 0, title_item)
            self.table.setItem(idx, 1, owner_item)
            self.table.setItem(idx, 2, last_item)
            self.table.setItem(idx, 3, status_item)
            self.table.setItem(idx, 4, cwd_item)
            self.table.setItem(idx, 5, id_item)

        if len(filtered) > 0 and self.table.currentRow() < 0:
            self.table.selectRow(0)

    def _on_session_selected(self):
        row = self.table.currentRow()
        if row < 0:
            return
        item = self.table.item(row, 0)
        if not item:
            return
        session_info = item.data(Qt.UserRole)
        if not session_info:
            return

        sid = session_info["id"]
        from_ed = self.combo_from.currentData()
        to_ed = self.combo_to.currentData()

        self.preview_browser.setHtml("<p style='color: #64748b;'>Loading session details...</p>")
        run_async(
            _load_session_conflicts,
            from_ed,
            to_ed,
            sid,
            session_info["title"],
            on_success=lambda result, info=session_info, sid=sid: self._on_session_details_ready(info, sid, result),
        )

    def _on_session_details_ready(self, session_info, sid, result):
        details, target_details, title_clash = result

        owner_mail = session_info.get("user_email")
        owner_uid = session_info.get("user_id", "-")
        if owner_mail:
            owner_html = f"<b>{owner_mail}</b> &nbsp;(<code style='color: #64748b;'>{owner_uid}</code>)"
        else:
            owner_html = f"<code>{owner_uid}</code>"

        html = f"""
        <div style="font-size: 13px;">
            <p><b>Title:</b> {session_info['title']}</p>
            <p><b>Session ID:</b> <code style="color: #2563eb;">{sid}</code></p>
            <p><b>Owner:</b> {owner_html}</p>
            <p><b>Last Activity:</b> {session_info.get('last_activity_at', '-')}</p>
            <p><b>Working Directory:</b> {session_info.get('cwd', '-')}</p>
            <hr style="border: none; border-top: 1px solid #e2e8f0;"/>
        """

        if target_details:
            html += f"""
            <p style="color: #dc2626; font-weight: bold;">
                ⚠️ Target edition already contains this Session ID (Hard Conflict)
            </p>
            <p style="color: #64748b; font-size: 11px;">
                Target session exists (Last active: {target_details.get('last_activity_at', '-')}).
                Proceeding will follow the selected conflict strategy (overwrite or skip).
            </p>
            """
        elif title_clash:
            html += f"""
            <p style="color: #d97706; font-weight: bold;">
                ⚠️ Target edition has a session with identical Title but different ID (Soft Conflict)
            </p>
            <p style="color: #64748b; font-size: 11px;">
                Target session ID: {title_clash['id']}, Last active: {title_clash['last_activity_at']}
            </p>
            """
        else:
            html += """
            <p style="color: #16a34a; font-weight: bold;">
                ✅ No conflict detected in target edition. Safe to migrate.
            </p>
            """

        if details and details.get("has_tasks"):
            html += """<p style="color: #4f46e5;">📋 Associated Tasks / Todos data detected</p>"""

        html += "</div>"
        self.preview_browser.setHtml(html)

    def log(self, text: str):
        self.log_viewer.appendPlainText(text)
        self.log_viewer.verticalScrollBar().setValue(self.log_viewer.verticalScrollBar().maximum())

    def _on_start_migration(self, dry_run: bool = False):
        row = self.table.currentRow()
        if row < 0:
            QMessageBox.warning(self, "Select Conversation", "Please select a conversation from the list first!")
            return

        item = self.table.item(row, 0)
        session_info = item.data(Qt.UserRole)
        sid = session_info["id"]

        from_ed = self.combo_from.currentData()
        to_ed = self.combo_to.currentData()
        mode = "copy" if self.rb_copy.isChecked() else "move"
        conflict = self.combo_conflict.currentData()

        if not dry_run:
            owner_str = f" ({session_info['user_email']})" if session_info.get('user_email') else ""
            msg = (
                f"Are you sure you want to migrate this conversation?\n\n"
                f"• Title: {session_info['title']}\n"
                f"• Session ID: {sid}\n"
                f"• Owner: {session_info.get('user_id', '-')}{owner_str}\n"
                f"• Direction: {from_ed} ➡️ {to_ed}\n"
                f"• Mode: {'Copy (Keep source)' if mode == 'copy' else 'Move (Delete from source)'}\n"
                f"• Conflict Action: {conflict}\n\n"
                f"An exact backup snapshot will be created before changes are applied."
            )
            reply = QMessageBox.question(self, "Confirm Session Migration", msg, QMessageBox.Yes | QMessageBox.No, QMessageBox.No)
            if reply != QMessageBox.Yes:
                return

        self.btn_migrate.setEnabled(False)
        self.btn_dry_run.setEnabled(False)

        self.worker = TaskWorker(
            Bridge.run_session_migration,
            {
                "from_edition": from_ed,
                "to_edition": to_ed,
                "session_id": sid,
                "mode": mode,
                "on_conflict": conflict,
                "dry_run": dry_run,
            },
            parent=self,
        )
        self.worker.log_signal.connect(self.log)
        self.worker.finished_signal.connect(self._on_migration_finished)
        self.worker.start()

    def _on_migration_finished(self, success: bool, msg: str):
        self.btn_migrate.setEnabled(True)
        self.btn_dry_run.setEnabled(True)
        self.refresh_sessions()
        if success:
            reply = QMessageBox.question(
                self,
                "Operation Complete",
                "Session operation finished successfully!\n\n"
                "Would you like to restart WorkBuddy now so changes appear immediately in the client?",
                QMessageBox.Yes | QMessageBox.No,
                QMessageBox.Yes,
            )
            if reply == QMessageBox.Yes:
                restart_workbuddy_async(self)
        else:
            QMessageBox.critical(self, "Execution Failed", f"Session migration encountered an error:\n{msg}")
