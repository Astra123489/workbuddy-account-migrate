"""Account Migration Tab: full account data merge (Sessions, Memory, Connectors)."""

import os
from pathlib import Path
from typing import Tuple, Optional, Dict, Any, List
from PySide6.QtWidgets import (
    QWidget, QVBoxLayout, QHBoxLayout, QLabel, QPushButton,
    QRadioButton, QButtonGroup, QFileDialog, QTableWidget,
    QTableWidgetItem, QHeaderView, QComboBox, QCheckBox,
    QMessageBox, QFrame, QSplitter, QPlainTextEdit, QInputDialog, QMenu,
    QDialog
)
from PySide6.QtCore import Qt, Signal
from PySide6.QtGui import QColor

from gui_app.utils.bridge import Bridge
from gui_app.worker import TaskWorker, run_async, restart_workbuddy_async


class AccountTab(QWidget):
    """Tab 1: Full account data merge and diagnostics."""

    notify_status = Signal(str)

    def __init__(self, parent=None):
        super().__init__(parent)
        self.diagnose_data = {}
        self.worker = None
        self._refresh_generation = 0
        self._init_ui()
        self.refresh_data()

    def _init_ui(self):
        main_layout = QVBoxLayout(self)
        main_layout.setContentsMargins(12, 12, 12, 12)
        main_layout.setSpacing(10)

        # 1. Edition & Path Selector Card
        edition_card = QFrame()
        edition_card.setProperty("class", "Card")
        edition_layout = QHBoxLayout(edition_card)
        edition_layout.setContentsMargins(10, 8, 10, 8)

        edition_label = QLabel("<b>WorkBuddy Edition / Data Directory:</b>")
        self.rb_intl = QRadioButton("International (~/.workbuddy-ai)")
        self.rb_domestic = QRadioButton("Domestic (~/.workbuddy)")
        self.rb_custom = QRadioButton("Custom Directory")
        self.rb_intl.setChecked(True)

        self.btn_group = QButtonGroup(self)
        self.btn_group.addButton(self.rb_intl, 1)
        self.btn_group.addButton(self.rb_domestic, 2)
        self.btn_group.addButton(self.rb_custom, 3)
        self.btn_group.buttonClicked.connect(self._on_edition_changed)

        self.btn_browse = QPushButton("Browse...")
        self.btn_browse.setVisible(False)
        self.btn_browse.clicked.connect(self._on_browse_dir)

        self.custom_dir_label = QLabel("")
        self.custom_dir_label.setStyleSheet("color: #64748b; font-size: 11px;")

        self.btn_switch_account = QPushButton("🔑 Switch WorkBuddy Login")
        self.btn_switch_account.setProperty("class", "PrimaryButton")
        self.btn_switch_account.setToolTip("Switch active signed-in WorkBuddy account to the selected row without manual login")
        self.btn_switch_account.clicked.connect(lambda: self._on_switch_active_account())

        self.btn_edit_label = QPushButton("✏️ Set / Edit Gmail Label")
        self.btn_edit_label.setToolTip("Set or edit a custom Gmail / Nickname for the selected account")
        self.btn_edit_label.clicked.connect(self._on_edit_account_label)

        self.btn_quota = QPushButton("📊 Free Quotas")
        self.btn_quota.setToolTip("Check free model (HY4-Flash, GLM-5.3-Flash, Gemini-3.5-Flash) quota across all accounts")
        self.btn_quota.clicked.connect(self._show_quota_dialog)

        self.btn_refresh = QPushButton("🔍 Diagnose / Refresh")
        self.btn_refresh.clicked.connect(self.refresh_data)

        edition_layout.addWidget(edition_label)
        edition_layout.addWidget(self.rb_intl)
        edition_layout.addWidget(self.rb_domestic)
        edition_layout.addWidget(self.rb_custom)
        edition_layout.addWidget(self.btn_browse)
        edition_layout.addWidget(self.custom_dir_label)
        edition_layout.addStretch()
        edition_layout.addWidget(self.btn_switch_account)
        edition_layout.addWidget(self.btn_edit_label)
        edition_layout.addWidget(self.btn_quota)
        edition_layout.addWidget(self.btn_refresh)
        main_layout.addWidget(edition_card)

        # 2. Login Identity Status Banner
        self.banner_card = QFrame()
        self.banner_card.setProperty("class", "Card")
        self.banner_layout = QVBoxLayout(self.banner_card)
        self.banner_layout.setContentsMargins(10, 8, 10, 8)

        self.lbl_client_login = QLabel("<b>Client Login UID:</b> Checking...")
        self.lbl_storage_login = QLabel("<b>Extension Storage UID:</b> -")
        self.lbl_mismatch_warning = QLabel("")
        self.lbl_mismatch_warning.setStyleSheet("color: #b45309; font-weight: bold;")
        self.lbl_mismatch_warning.setVisible(False)

        top_info_row = QHBoxLayout()
        top_info_row.addWidget(self.lbl_client_login)
        top_info_row.addSpacing(20)
        top_info_row.addWidget(self.lbl_storage_login)
        top_info_row.addStretch()

        self.banner_layout.addLayout(top_info_row)
        self.banner_layout.addWidget(self.lbl_mismatch_warning)
        main_layout.addWidget(self.banner_card)

        # 3. Main Splitter: Accounts Table on Top, Log on Bottom
        splitter = QSplitter(Qt.Vertical)

        # Upper Container: Table + Migration Action Panel
        upper_widget = QWidget()
        upper_layout = QVBoxLayout(upper_widget)
        upper_layout.setContentsMargins(0, 0, 0, 0)
        upper_layout.setSpacing(8)

        # Table
        self.table = QTableWidget()
        self.table.setColumnCount(9)
        self.table.setHorizontalHeaderLabels([
            "Status", "Gmail / Email", "Free Quota (HY4 Flash)", "Last Used", "Account ID (User ID)", "Sessions Count", "Groups", "Memory Size", "MCP Connectors"
        ])
        self.table.horizontalHeader().setSectionResizeMode(0, QHeaderView.ResizeToContents)
        self.table.horizontalHeader().setSectionResizeMode(1, QHeaderView.Stretch)
        self.table.horizontalHeader().setSectionResizeMode(2, QHeaderView.ResizeToContents)
        self.table.horizontalHeader().setSectionResizeMode(3, QHeaderView.ResizeToContents)
        self.table.horizontalHeader().setSectionResizeMode(4, QHeaderView.ResizeToContents)
        self.table.horizontalHeader().setSectionResizeMode(5, QHeaderView.ResizeToContents)
        self.table.horizontalHeader().setSectionResizeMode(6, QHeaderView.ResizeToContents)
        self.table.horizontalHeader().setSectionResizeMode(7, QHeaderView.ResizeToContents)
        self.table.horizontalHeader().setSectionResizeMode(8, QHeaderView.ResizeToContents)
        self.table.setSelectionBehavior(QTableWidget.SelectRows)
        self.table.setAlternatingRowColors(True)
        self.table.setContextMenuPolicy(Qt.CustomContextMenu)
        self.table.customContextMenuRequested.connect(self._on_table_context_menu)
        self.table.itemSelectionChanged.connect(self._on_table_select)
        self.table.cellDoubleClicked.connect(self._on_cell_double_clicked)
        upper_layout.addWidget(self.table)

        # Migration Form Card
        action_card = QFrame()
        action_card.setProperty("class", "Card")
        action_layout = QVBoxLayout(action_card)
        action_layout.setContentsMargins(12, 10, 12, 10)
        action_layout.setSpacing(8)

        selectors_row = QHBoxLayout()
        selectors_row.addWidget(QLabel("<b>Source Account (From):</b>"))
        self.combo_source = QComboBox()
        self.combo_source.setMinimumWidth(260)
        selectors_row.addWidget(self.combo_source)

        self.btn_swap = QPushButton("⇄ Swap")
        self.btn_swap.clicked.connect(self._swap_accounts)
        selectors_row.addWidget(self.btn_swap)

        selectors_row.addWidget(QLabel("<b>Target Account (To):</b>"))
        self.combo_target = QComboBox()
        self.combo_target.setMinimumWidth(260)
        selectors_row.addWidget(self.combo_target)

        action_layout.addLayout(selectors_row)

        options_row = QHBoxLayout()
        self.chk_reset_mapping = QCheckBox("Reset EdgeSync cloud mapping (Recommended: forces cloud sync for target account)")
        self.chk_reset_mapping.setChecked(True)
        options_row.addWidget(self.chk_reset_mapping)
        options_row.addStretch()

        self.btn_migrate = QPushButton("🚀 Start Full Account Merge")
        self.btn_migrate.setProperty("class", "PrimaryButton")
        self.btn_migrate.setMinimumHeight(32)
        self.btn_migrate.clicked.connect(self._on_start_migration)

        self.btn_repair_groups = QPushButton("🧩 Repair & Merge Groups")
        self.btn_repair_groups.setToolTip(
            "Re-attach Groups whose sessions were already merged but the Group itself "
            "is still owned by the old account, and merge same-name Groups into a "
            "single Group keeping all their sessions"
        )
        self.btn_repair_groups.setMinimumHeight(32)
        self.btn_repair_groups.clicked.connect(self._on_repair_groups)

        options_row.addWidget(self.btn_repair_groups)
        options_row.addWidget(self.btn_migrate)

        action_layout.addLayout(options_row)
        upper_layout.addWidget(action_card)

        splitter.addWidget(upper_widget)

        # Lower Container: Terminal Log Viewer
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

        splitter.addWidget(log_widget)
        splitter.setStretchFactor(0, 6)
        splitter.setStretchFactor(1, 4)

        main_layout.addWidget(splitter)

    def _get_current_edition_and_dir(self):
        if self.rb_intl.isChecked():
            return "intl", None
        elif self.rb_domestic.isChecked():
            return "domestic", None
        else:
            return "custom", getattr(self, "custom_dir", None)

    def _on_edition_changed(self):
        is_custom = self.rb_custom.isChecked()
        self.btn_browse.setVisible(is_custom)
        self.custom_dir_label.setVisible(is_custom)
        if is_custom and not getattr(self, "custom_dir", None):
            self._on_browse_dir()
        else:
            self.refresh_data()

    def _on_browse_dir(self):
        d = QFileDialog.getExistingDirectory(self, "Select WorkBuddy Data Directory", str(Path.home()))
        if d:
            self.custom_dir = d
            self.custom_dir_label.setText(d)
            self.refresh_data()

    def refresh_data(self):
        """Reload diagnosis info without blocking the GUI thread."""
        edition, custom_dir = self._get_current_edition_and_dir()
        self._refresh_generation += 1
        generation = self._refresh_generation
        run_async(
            Bridge.get_diagnose_info,
            edition,
            custom_dir,
            on_success=lambda data: self._on_diagnose_ready(data, generation),
            on_error=self._on_diagnose_failed,
        )

    def _on_diagnose_failed(self, msg):
        self.log(f"Diagnosis failed: {msg}")

    def _on_diagnose_ready(self, data, generation):
        """Populate the UI with the latest diagnosis result (GUI thread only)."""
        if generation != self._refresh_generation:
            return  # a newer refresh was requested while this one was running
        self.diagnose_data = data

        # Update login labels
        client_uid = data.get("client_login_uid") or "-"
        nickname = data.get("client_nickname")
        nick_str = f" [{nickname}]" if nickname else ""
        self.lbl_client_login.setText(f"<b>Client Login UID (Recommended Target):</b> {client_uid}{nick_str}")

        storage_uid = data.get("storage_json_uid") or "-"
        self.lbl_storage_login.setText(f"<b>Extension Storage UID:</b> {storage_uid}")

        if data.get("has_mismatch"):
            self.lbl_mismatch_warning.setText(
                "⚠️ Note: Client login UID and extension storage UID differ! "
                "The UI panel filters by [Client Login UID]. Make sure to set it as target account."
            )
            self.lbl_mismatch_warning.setVisible(True)
        else:
            self.lbl_mismatch_warning.setVisible(False)

        # Populate Accounts Table
        accounts = data.get("accounts", [])
        self.table.setRowCount(len(accounts))

        self.combo_source.clear()
        self.combo_target.clear()

        for idx, acc in enumerate(accounts):
            uid = acc["user_id"]
            email = acc.get("email") or ""
            is_curr = acc["is_current"]
            has_login = acc.get("has_saved_login", False)

            if is_curr:
                curr_text = "✅ Current Login"
                curr_color = "#16a34a"
            elif has_login:
                curr_text = "🔑 Switchable"
                curr_color = "#2563eb"
            else:
                curr_text = ""
                curr_color = "#94a3b8"

            curr_item = QTableWidgetItem(curr_text)
            curr_item.setTextAlignment(Qt.AlignCenter)
            if curr_text:
                curr_item.setForeground(QColor(curr_color))

            email_item = QTableWidgetItem(email if email else "(No email)")
            if email:
                email_item.setForeground(QColor("#2563eb"))
            else:
                email_item.setForeground(QColor("#94a3b8"))

            last_used_str = acc.get("last_used_str", "-")
            last_used_item = QTableWidgetItem(last_used_str)
            last_used_item.setTextAlignment(Qt.AlignCenter)
            if is_curr:
                last_used_item.setForeground(QColor("#16a34a"))
            elif any(last_used_str.startswith(w) for w in ("Today", "Yesterday", "Active")):
                last_used_item.setForeground(QColor("#0f172a"))
            else:
                last_used_item.setForeground(QColor("#64748b"))

            uid_item = QTableWidgetItem(uid)
            sess_item = QTableWidgetItem(str(acc["sessions_count"]))
            sess_item.setTextAlignment(Qt.AlignCenter)
            groups_item = QTableWidgetItem(str(acc.get("groups_count", 0)))
            groups_item.setTextAlignment(Qt.AlignCenter)
            mem_item = QTableWidgetItem(acc["memory_str"])
            mem_item.setTextAlignment(Qt.AlignCenter)
            conn_item = QTableWidgetItem(acc["conn_str"])
            conn_item.setTextAlignment(Qt.AlignCenter)

            quota_str = acc.get("hy4_quota_str", "🟢 Available")
            quota_item = QTableWidgetItem(quota_str)
            quota_item.setTextAlignment(Qt.AlignCenter)
            if acc.get("hy4_is_capped"):
                quota_item.setForeground(QColor("#dc2626"))
                quota_item.setToolTip(f"Rate limit cap hit. Resets at: {acc.get('quota_info', {}).get('reset_friendly', 'tomorrow')}")
            else:
                quota_item.setForeground(QColor("#16a34a"))
                quota_item.setToolTip("Free model daily quota is available and ready.")

            curr_item.setData(Qt.UserRole, acc)

            self.table.setItem(idx, 0, curr_item)
            self.table.setItem(idx, 1, email_item)
            self.table.setItem(idx, 2, quota_item)
            self.table.setItem(idx, 3, last_used_item)
            self.table.setItem(idx, 4, uid_item)
            self.table.setItem(idx, 5, sess_item)
            self.table.setItem(idx, 6, groups_item)
            self.table.setItem(idx, 7, mem_item)
            self.table.setItem(idx, 8, conn_item)

            if email:
                item_label = f"{email} ({uid[:8]}...) - {last_used_str} ({acc['sessions_count']} sess, {acc.get('groups_count', 0)} groups)"
            else:
                item_label = f"{uid[:12]}... - {last_used_str} ({acc['sessions_count']} sess, {acc.get('groups_count', 0)} groups)"

            if is_curr:
                item_label += " [Current Login]"
            elif has_login:
                item_label += " [🔑 Switchable]"

            self.combo_source.addItem(item_label, uid)
            self.combo_target.addItem(item_label, uid)

        # Select defaults: target = current login, source = first non-current with sessions
        if accounts:
            target_idx = 0
            for i, a in enumerate(accounts):
                if a["is_current"]:
                    target_idx = i
                    break
            self.combo_target.setCurrentIndex(target_idx)

            source_idx = 0 if target_idx != 0 else (1 if len(accounts) > 1 else 0)
            for i, a in enumerate(accounts):
                if i != target_idx and (a["sessions_count"] > 0 or a.get("groups_count", 0) > 0):
                    source_idx = i
                    break
            self.combo_source.setCurrentIndex(source_idx)

        self.log(f"Data refreshed: Found {len(accounts)} accounts ({data['workbuddy_dir']})")

    def _get_row_account_info(self, row: int) -> Tuple[Optional[str], Optional[str]]:
        if row < 0 or row >= self.table.rowCount():
            return None, None
        item0 = self.table.item(row, 0)
        acc_data = item0.data(Qt.UserRole) if item0 else None
        if isinstance(acc_data, dict) and acc_data.get("user_id"):
            return acc_data.get("user_id"), acc_data.get("email")
        uid_item = self.table.item(row, 4)
        email_item = self.table.item(row, 1)
        uid = uid_item.text() if uid_item else None
        email = email_item.text() if email_item else None
        return uid, email

    def _on_table_select(self):
        row = self.table.currentRow()
        if row >= 0:
            uid, _ = self._get_row_account_info(row)
            if uid:
                cur_target = self.combo_target.currentData()
                if uid != cur_target:
                    idx = self.combo_source.findData(uid)
                    if idx >= 0:
                        self.combo_source.setCurrentIndex(idx)

    def _on_switch_active_account(self, target_uid=None):
        if not target_uid:
            row = self.table.currentRow()
            if row < 0:
                QMessageBox.information(self, "Select Account", "Please select an account row in the table first.")
                return
            target_uid, _ = self._get_row_account_info(row)
            if not target_uid:
                return

        # Check if already current
        current_login_uid = self.diagnose_data.get("client_login_uid")
        if target_uid == current_login_uid:
            QMessageBox.information(
                self,
                "Already Logged In",
                f"WorkBuddy is already logged in to this account ({target_uid})."
            )
            return

        edition, custom_dir = self._get_current_edition_and_dir()
        saved = Bridge.get_saved_accounts(edition, custom_dir)
        if target_uid not in saved:
            QMessageBox.warning(
                self,
                "No Saved Credentials",
                f"No saved login credentials found for {target_uid}.\n\n"
                "To save credentials for an account, log into it once in WorkBuddy."
            )
            return

        target_info = saved[target_uid]
        target_email = target_info.get("email") or target_uid

        reply = QMessageBox.question(
            self,
            "Confirm Account Switch",
            f"Are you sure you want to switch the active WorkBuddy login?\n\n"
            f"• Target Account: {target_email}\n"
            f"• User ID: {target_uid}\n\n"
            f"⚡ WorkBuddy will close, restore this account's saved authentication session, and restart automatically.\n"
            f"You will not need to sign in or enter passwords manually!",
            QMessageBox.Yes | QMessageBox.No,
            QMessageBox.Yes,
        )
        if reply != QMessageBox.Yes:
            return

        self.btn_switch_account.setEnabled(False)
        self.log(f"Switching active WorkBuddy login to {target_email} ({target_uid})...")

        run_async(
            Bridge.switch_active_account,
            target_uid,
            edition,
            custom_dir,
            True,
            on_success=lambda result: self._on_switch_done(result, target_email),
            on_error=self._on_switch_failed,
        )

    def _on_switch_done(self, result, target_email):
        ok, msg = result
        self.btn_switch_account.setEnabled(True)
        self.refresh_data()
        self.log(msg)

        if ok:
            QMessageBox.information(self, "Account Switch Successful", msg)
        else:
            QMessageBox.critical(self, "Account Switch Failed", msg)

    def _on_switch_failed(self, msg):
        self.btn_switch_account.setEnabled(True)
        self.log(f"Account switch failed: {msg}")
        QMessageBox.critical(self, "Account Switch Failed", msg)

    def _on_table_context_menu(self, pos):
        row = self.table.rowAt(pos.y())
        if row < 0:
            return
        uid, email = self._get_row_account_info(row)
        if not uid:
            return
        email_display = email if email else uid

        menu = QMenu(self)
        act_switch = menu.addAction(f"🔑 Switch WorkBuddy Login to: {email_display}")
        act_switch.triggered.connect(lambda: self._on_switch_active_account(uid))

        menu.addSeparator()
        act_quota = menu.addAction("📊 View Free Model Quotas...")
        act_quota.triggered.connect(lambda: self._show_account_quota_dialog(uid))

        menu.addSeparator()
        act_set_src = menu.addAction("Set as Source Account (From)")
        act_set_src.triggered.connect(lambda: self._set_combo_value(self.combo_source, uid))

        act_set_tgt = menu.addAction("Set as Target Account (To)")
        act_set_tgt.triggered.connect(lambda: self._set_combo_value(self.combo_target, uid))

        menu.addSeparator()
        act_edit = menu.addAction("✏️ Set / Edit Gmail Label")
        act_edit.triggered.connect(self._on_edit_account_label)

        menu.exec(self.table.viewport().mapToGlobal(pos))

    def _on_cell_double_clicked(self, row: int, col: int):
        if col == 2:
            uid, _ = self._get_row_account_info(row)
            if uid:
                self._show_account_quota_dialog(uid)
        else:
            self._on_edit_account_label()

    def _show_quota_dialog(self):
        """Show dialog with free model quota breakdown across all accounts."""
        dlg = QDialog(self)
        dlg.setWindowTitle("Free Model Daily Quotas (HY4 Flash / GLM / Gemini)")
        dlg.resize(750, 480)
        layout = QVBoxLayout(dlg)
        layout.setContentsMargins(16, 16, 16, 16)
        layout.setSpacing(12)

        header = QLabel("<h3>Free Model Daily Quotas Across Accounts</h3>"
                        "<p style='color: #64748b;'>Real-time status of free models like <b>HY4-Flash</b>, "
                        "<b>GLM-5.3-Flash</b>, and <b>Gemini-3.5-Flash</b> for all saved WorkBuddy accounts.</p>")
        layout.addWidget(header)

        tbl = QTableWidget()
        tbl.setColumnCount(5)
        tbl.setHorizontalHeaderLabels([
            "Gmail / Account", "HY4-Flash", "GLM-5.3-Flash", "Gemini-3.5-Flash", "Details / Reset Time"
        ])
        tbl.horizontalHeader().setSectionResizeMode(0, QHeaderView.Stretch)
        tbl.horizontalHeader().setSectionResizeMode(1, QHeaderView.ResizeToContents)
        tbl.horizontalHeader().setSectionResizeMode(2, QHeaderView.ResizeToContents)
        tbl.horizontalHeader().setSectionResizeMode(3, QHeaderView.ResizeToContents)
        tbl.horizontalHeader().setSectionResizeMode(4, QHeaderView.ResizeToContents)
        tbl.setAlternatingRowColors(True)

        accounts = self.diagnose_data.get("accounts", [])
        tbl.setRowCount(len(accounts))

        for idx, acc in enumerate(accounts):
            email = acc.get("email") or acc.get("user_id", "")[:12] + "..."
            quota_info = acc.get("quota_info") or {}
            models = quota_info.get("models") or {}

            # Gmail item
            em_item = QTableWidgetItem(email)
            if acc.get("is_current"):
                em_item.setText(f"{email} [Active Now]")
                em_item.setForeground(QColor("#16a34a"))

            # HY4 Flash
            hy = models.get("hy4-flash", {})
            hy_str = hy.get("status_str", "🟢 Available")
            hy_item = QTableWidgetItem(hy_str)
            hy_item.setTextAlignment(Qt.AlignCenter)
            if hy.get("is_capped"):
                hy_item.setForeground(QColor("#dc2626"))
            else:
                hy_item.setForeground(QColor("#16a34a"))

            # GLM
            glm = models.get("glm-5.3-flash", {})
            glm_str = glm.get("status_str", "🟢 Available")
            glm_item = QTableWidgetItem(glm_str)
            glm_item.setTextAlignment(Qt.AlignCenter)
            glm_item.setForeground(QColor("#dc2626") if glm.get("is_capped") else QColor("#16a34a"))

            # Gemini
            gem = models.get("gemini-3.5-flash", {})
            gem_str = gem.get("status_str", "🟢 Available")
            gem_item = QTableWidgetItem(gem_str)
            gem_item.setTextAlignment(Qt.AlignCenter)
            gem_item.setForeground(QColor("#dc2626") if gem.get("is_capped") else QColor("#16a34a"))

            # Reset details
            reset_detail = hy.get("reset_friendly") or glm.get("reset_friendly") or "Full daily quota / Ready"
            det_item = QTableWidgetItem(reset_detail)
            det_item.setForeground(QColor("#64748b"))

            tbl.setItem(idx, 0, em_item)
            tbl.setItem(idx, 1, hy_item)
            tbl.setItem(idx, 2, glm_item)
            tbl.setItem(idx, 3, gem_item)
            tbl.setItem(idx, 4, det_item)

        layout.addWidget(tbl)

        btn_row = QHBoxLayout()
        btn_row.addStretch()
        btn_close = QPushButton("Close")
        btn_close.clicked.connect(dlg.accept)
        btn_row.addWidget(btn_close)
        layout.addLayout(btn_row)

        dlg.exec()

    def _show_account_quota_dialog(self, uid: str):
        """Show detailed quota breakdown for a specific account."""
        acc = next((a for a in self.diagnose_data.get("accounts", []) if a.get("user_id") == uid), None)
        email = acc.get("email") if acc else uid
        quota_info = acc.get("quota_info", {}) if acc else Bridge.get_account_quota(uid)
        models = quota_info.get("models", {})

        dlg = QDialog(self)
        dlg.setWindowTitle(f"Quota Details - {email}")
        dlg.resize(600, 350)
        layout = QVBoxLayout(dlg)
        layout.setContentsMargins(16, 16, 16, 16)
        layout.setSpacing(12)

        info_lbl = QLabel(f"<b>Account:</b> {email}<br><b>User ID:</b> <code>{uid}</code>")
        layout.addWidget(info_lbl)

        tbl = QTableWidget()
        tbl.setColumnCount(4)
        tbl.setHorizontalHeaderLabels(["Model Name", "Daily Quota Status", "Reset Time", "Cap Limit Code"])
        tbl.horizontalHeader().setSectionResizeMode(0, QHeaderView.Stretch)
        tbl.horizontalHeader().setSectionResizeMode(1, QHeaderView.ResizeToContents)
        tbl.horizontalHeader().setSectionResizeMode(2, QHeaderView.ResizeToContents)
        tbl.horizontalHeader().setSectionResizeMode(3, QHeaderView.ResizeToContents)
        tbl.setAlternatingRowColors(True)

        tbl.setRowCount(len(models))
        for idx, (m_id, m_data) in enumerate(models.items()):
            name_item = QTableWidgetItem(m_data.get("name", m_id))
            status_item = QTableWidgetItem(m_data.get("status_str", "🟢 Available"))
            status_item.setTextAlignment(Qt.AlignCenter)
            if m_data.get("is_capped"):
                status_item.setForeground(QColor("#dc2626"))
            else:
                status_item.setForeground(QColor("#16a34a"))

            reset_item = QTableWidgetItem(m_data.get("reset_friendly") or "Not Capped / Ready")
            reset_item.setTextAlignment(Qt.AlignCenter)
            reset_item.setForeground(QColor("#64748b"))

            code_item = QTableWidgetItem("6004 (ModelRateLimitCap)" if m_data.get("is_capped") else "Normal (0)")
            code_item.setTextAlignment(Qt.AlignCenter)

            tbl.setItem(idx, 0, name_item)
            tbl.setItem(idx, 1, status_item)
            tbl.setItem(idx, 2, reset_item)
            tbl.setItem(idx, 3, code_item)

        layout.addWidget(tbl)

        btn_row = QHBoxLayout()
        btn_switch = QPushButton("🔑 Switch To This Account")
        btn_switch.clicked.connect(lambda: [dlg.accept(), self._on_switch_active_account(uid)])
        btn_row.addWidget(btn_switch)
        btn_row.addStretch()
        btn_close = QPushButton("Close")
        btn_close.clicked.connect(dlg.accept)
        btn_row.addWidget(btn_close)
        layout.addLayout(btn_row)

        dlg.exec()

    def _set_combo_value(self, combo, uid):
        idx = combo.findData(uid)
        if idx >= 0:
            combo.setCurrentIndex(idx)

    def _on_edit_account_label(self):
        row = self.table.currentRow()
        if row < 0:
            QMessageBox.information(self, "Select Account", "Please select an account row in the table first.")
            return

        uid, curr_email = self._get_row_account_info(row)
        if not uid:
            return
        if not curr_email or curr_email == "(No email)":
            curr_email = ""

        text, ok = QInputDialog.getText(
            self,
            "Set / Edit Account Label",
            f"Enter Gmail address or custom nickname for account ID:\n{uid}",
            text=curr_email,
        )
        if ok and text is not None:
            Bridge.set_account_label(uid, text.strip())
            self.refresh_data()

    def _swap_accounts(self):
        src_idx = self.combo_source.currentIndex()
        tgt_idx = self.combo_target.currentIndex()
        self.combo_source.setCurrentIndex(tgt_idx)
        self.combo_target.setCurrentIndex(src_idx)

    def log(self, text: str):
        self.log_viewer.appendPlainText(text)
        self.log_viewer.verticalScrollBar().setValue(self.log_viewer.verticalScrollBar().maximum())

    def _on_start_migration(self):
        source_uid = self.combo_source.currentData()
        target_uid = self.combo_target.currentData()
        source_desc = self.combo_source.currentText()
        target_desc = self.combo_target.currentText()

        if not source_uid or not target_uid:
            QMessageBox.warning(self, "Invalid Parameters", "Please select both a source account and a target account.")
            return

        if source_uid == target_uid:
            QMessageBox.warning(self, "Same Account", "Source account and Target account cannot be the same!")
            return

        reply = QMessageBox.question(
            self,
            "Confirm Full Account Merge",
            f"Are you sure you want to merge account data?\n\n"
            f"• Source Account (From): {source_desc}\n"
            f"• Target Account (To):   {target_desc}\n\n"
            f"Automatic backups of database, memory, and connectors will be created.\n"
            f"Note: This will update session user_ids and transfer Groups (spaces) "
            f"to the target account in the SQLite database, and merge memory markdown files.",
            QMessageBox.Yes | QMessageBox.No,
            QMessageBox.No,
        )

        if reply != QMessageBox.Yes:
            return

        edition, custom_dir = self._get_current_edition_and_dir()
        reset_mapping = self.chk_reset_mapping.isChecked()

        self.btn_migrate.setEnabled(False)
        self.btn_refresh.setEnabled(False)

        self.worker = TaskWorker(
            Bridge.run_account_migration,
            {
                "edition": edition,
                "source_uid": source_uid,
                "target_uid": target_uid,
                "reset_mapping": reset_mapping,
                "custom_dir": custom_dir,
            },
            parent=self,
        )
        self.worker.log_signal.connect(self.log)
        self.worker.finished_signal.connect(self._on_migration_finished)
        self.worker.start()

    def _on_migration_finished(self, success: bool, msg: str):
        self.btn_migrate.setEnabled(True)
        self.btn_refresh.setEnabled(True)
        self.refresh_data()
        if success:
            reply = QMessageBox.question(
                self,
                "Migration Complete",
                "Full account merge has completed successfully!\n\n"
                "⚠️ WorkBuddy must be restarted so the merged sessions and memory appear in the UI.\n\n"
                "Would you like to restart WorkBuddy now?",
                QMessageBox.Yes | QMessageBox.No,
                QMessageBox.Yes,
            )
            if reply == QMessageBox.Yes:
                restart_workbuddy_async(self)
        else:
            QMessageBox.critical(self, "Migration Failed", f"An error occurred during migration:\n{msg}")

    def _on_repair_groups(self):
        target_uid = self.combo_target.currentData()
        if not target_uid:
            QMessageBox.warning(self, "Invalid Target", "Please select a target account first.")
            return

        edition, custom_dir = self._get_current_edition_and_dir()
        self.btn_repair_groups.setEnabled(False)
        self.btn_migrate.setEnabled(False)
        self.btn_refresh.setEnabled(False)

        self.worker = TaskWorker(
            Bridge.run_repair_groups,
            {
                "edition": edition,
                "target_uid": target_uid,
                "custom_dir": custom_dir,
            },
            parent=self,
        )
        self.worker.log_signal.connect(self.log)
        self.worker.finished_signal.connect(self._on_repair_finished)
        self.worker.start()

    def _on_repair_finished(self, success: bool, msg: str):
        self.btn_repair_groups.setEnabled(True)
        self.btn_migrate.setEnabled(True)
        self.btn_refresh.setEnabled(True)
        self.refresh_data()
        if success:
            reply = QMessageBox.question(
                self,
                "Group Repair Complete",
                "Groups left behind by previous migrations were re-attached to the target account, "
                "and same-name Groups were merged into single Groups with all their sessions.\n\n"
                "⚠️ Restart WorkBuddy so the Groups and their tasks appear in the sidebar.\n\n"
                "Would you like to restart WorkBuddy now?",
                QMessageBox.Yes | QMessageBox.No,
                QMessageBox.Yes,
            )
            if reply == QMessageBox.Yes:
                restart_workbuddy_async(self)
        else:
            QMessageBox.critical(self, "Group Repair Failed", f"An error occurred:\n{msg}")
