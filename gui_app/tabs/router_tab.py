"""Auto Account Router tab: quota monitoring and automatic account switching."""

from datetime import datetime
from typing import Any, Dict, List

from PySide6.QtCore import Qt, QTimer, Signal
from PySide6.QtGui import QColor
from PySide6.QtWidgets import (
    QCheckBox,
    QComboBox,
    QFrame,
    QHBoxLayout,
    QHeaderView,
    QLabel,
    QLineEdit,
    QMessageBox,
    QPlainTextEdit,
    QPushButton,
    QSpinBox,
    QTableWidget,
    QTableWidgetItem,
    QVBoxLayout,
    QWidget,
)

from gui_app.utils.auto_router import AccountRouter, FREE_MODEL_CHOICES, RouterConfig
from gui_app.worker import run_async


class RouterTab(QWidget):
    """Watch the free-model quota and switch accounts when it runs out."""

    log_signal = Signal(str)

    def __init__(self, parent=None):
        super().__init__(parent)
        self.config = RouterConfig.load()
        self.router = AccountRouter(self.config, log_cb=self.log_signal.emit)
        self._busy = False
        self._init_ui()
        self.log_signal.connect(self._append_log)
        self.refresh_status()
        if self.config.resume_monitor:
            QTimer.singleShot(0, self._resume_monitor)

        # Quota lives on disk; a low-frequency poll is enough and avoids IO churn.
        self.status_timer = QTimer(self)
        self.status_timer.timeout.connect(self.refresh_status)
        self.status_timer.start(10000)

    # ------------------------------------------------------------------ UI
    def _init_ui(self) -> None:
        layout = QVBoxLayout(self)
        layout.setContentsMargins(12, 12, 12, 12)
        layout.setSpacing(10)

        # 1. Settings card
        cfg_card = QFrame()
        cfg_card.setProperty("class", "Card")
        cfg_layout = QVBoxLayout(cfg_card)
        cfg_layout.setContentsMargins(10, 8, 10, 8)
        cfg_layout.setSpacing(6)
        row1 = QHBoxLayout()
        row1.setSpacing(8)
        row2 = QHBoxLayout()
        row2.setSpacing(8)

        row1.addWidget(QLabel("<b>Model:</b>"))
        self.cmb_model = QComboBox()
        for key, name in FREE_MODEL_CHOICES.items():
            self.cmb_model.addItem(f"{name}  ({key})", key)
        idx = self.cmb_model.findData(self.config.model)
        self.cmb_model.setCurrentIndex(idx if idx >= 0 else 0)
        self.cmb_model.setMinimumWidth(230)
        row1.addWidget(self.cmb_model)

        row1.addWidget(QLabel("<b>Fallback check:</b>"))
        self.spin_interval = QSpinBox()
        self.spin_interval.setRange(10, 3600)
        self.spin_interval.setSuffix(" s")
        self.spin_interval.setValue(int(self.config.poll_interval_sec))
        self.spin_interval.setToolTip(
            "Safety-net interval only.\n\n"
            "Real quota errors are detected in the client log within about a\n"
            "second and trigger a check immediately; this interval covers\n"
            "changes that do not write a new log line."
        )
        row1.addWidget(self.spin_interval)

        self.chk_instant = QCheckBox("React instantly")
        self.chk_instant.setChecked(self.config.instant_trigger)
        self.chk_instant.setToolTip(
            "Watch the client log for new HTTP 429 quota errors and act at once\n"
            "instead of waiting for the fallback interval."
        )
        row1.addWidget(self.chk_instant)

        row1.addWidget(QLabel("<b>Switch at:</b>"))
        self.spin_margin = QSpinBox()
        self.spin_margin.setRange(0, 10000)
        self.spin_margin.setToolTip(
            "Switch when the remaining count is at or below this value.\n"
            "0 means switch only after a real quota error is reported.\n"
            "Only applies when the client reports a remaining count."
        )
        self.spin_margin.setValue(int(self.config.safety_margin))
        row1.addWidget(self.spin_margin)

        self.chk_resume = QCheckBox("Hand off conversation")
        self.chk_resume.setChecked(self.config.resume_session)
        self.chk_resume.setToolTip(
            "Move the active conversation to the target account before switching,\n"
            "so it can be continued from the top of the list after the restart."
        )
        row1.addWidget(self.chk_resume)

        self.chk_restart = QCheckBox("Restart client")
        self.chk_restart.setChecked(self.config.restart_app)
        row1.addWidget(self.chk_restart)

        self.chk_dry = QCheckBox("Dry run")
        self.chk_dry.setChecked(self.config.dry_run)
        self.chk_dry.setToolTip("Log what would happen without switching accounts.")
        row1.addWidget(self.chk_dry)

        row1.addStretch()

        self.btn_save = QPushButton("💾 Save Settings")
        self.btn_save.clicked.connect(self._on_save)
        row1.addWidget(self.btn_save)

        self.btn_refresh = QPushButton("🔄 Refresh Quota")
        self.btn_refresh.clicked.connect(self.refresh_status)
        row1.addWidget(self.btn_refresh)

        self.chk_restore_chat = QCheckBox("Reopen exact chat")
        self.chk_restore_chat.setChecked(self.config.restore_chat)
        self.chk_restore_chat.setToolTip(
            "After the restart, open the same conversation that hit the quota\n"
            "error through the client's own chat/<id> deep link."
        )
        row2.addWidget(self.chk_restore_chat)

        self.chk_continue = QCheckBox("Auto-continue task")
        self.chk_continue.setChecked(self.config.auto_continue)
        self.chk_continue.setToolTip(
            "Send a follow-up message so an interrupted task resumes by itself.\n"
            "Uses a local debugging port opened only for this purpose; the\n"
            "message is written into the normal chat composer and submitted."
        )
        row2.addWidget(self.chk_continue)

        row2.addWidget(QLabel("Message:"))
        self.edit_prompt = QLineEdit()
        self.edit_prompt.setPlaceholderText(
            "Continue from where you left off (default message)"
        )
        self.edit_prompt.setText(self.config.continue_prompt or "")
        self.edit_prompt.setToolTip(
            "Leave empty to use the default continue message."
        )
        row2.addWidget(self.edit_prompt, 1)

        cfg_layout.addLayout(row1)
        cfg_layout.addLayout(row2)

        layout.addWidget(cfg_card)

        # 2. Actions card
        act_card = QFrame()
        act_card.setProperty("class", "Card")
        act_layout = QHBoxLayout(act_card)
        act_layout.setContentsMargins(10, 8, 10, 8)
        act_layout.setSpacing(8)

        self.lbl_state = QLabel("<b>Monitor:</b> Stopped")
        act_layout.addWidget(self.lbl_state)
        act_layout.addStretch()

        self.btn_check = QPushButton("⚡ Check Now")
        self.btn_check.setToolTip("Check once with the current settings and switch if needed.")
        self.btn_check.clicked.connect(self._on_check_once)
        act_layout.addWidget(self.btn_check)

        self.btn_start = QPushButton("▶ Start Monitor")
        self.btn_start.setProperty("class", "PrimaryButton")
        self.btn_start.clicked.connect(self._on_start)
        act_layout.addWidget(self.btn_start)

        self.btn_stop = QPushButton("⏹ Stop Monitor")
        self.btn_stop.setProperty("class", "DangerButton")
        self.btn_stop.setEnabled(False)
        self.btn_stop.clicked.connect(self._on_stop)
        act_layout.addWidget(self.btn_stop)

        layout.addWidget(act_card)

        # 3. Decision banner
        self.lbl_decision = QLabel("Not checked yet.")
        self.lbl_decision.setWordWrap(True)
        self.lbl_decision.setStyleSheet("color: #334155; padding: 2px 4px;")
        layout.addWidget(self.lbl_decision)

        # 4. Account quota table + log
        self.tbl = QTableWidget()
        self.tbl.setColumnCount(4)
        self.tbl.setHorizontalHeaderLabels(["Account", "Active", "Quota", "Resets"])
        self.tbl.horizontalHeader().setSectionResizeMode(0, QHeaderView.Stretch)
        self.tbl.horizontalHeader().setSectionResizeMode(1, QHeaderView.ResizeToContents)
        self.tbl.horizontalHeader().setSectionResizeMode(2, QHeaderView.ResizeToContents)
        self.tbl.horizontalHeader().setSectionResizeMode(3, QHeaderView.Stretch)
        self.tbl.setAlternatingRowColors(True)
        self.tbl.setEditTriggers(QTableWidget.NoEditTriggers)
        layout.addWidget(self.tbl, 3)

        self.log_box = QPlainTextEdit()
        self.log_box.setReadOnly(True)
        self.log_box.setMaximumBlockCount(1000)
        self.log_box.setPlaceholderText("Auto-router activity will appear here…")
        layout.addWidget(self.log_box, 2)

    # ------------------------------------------------------------- helpers
    def _apply_ui_to_config(self) -> None:
        """Copy the current widget values into ``self.config``."""
        self.config.model = self.cmb_model.currentData() or self.config.model
        self.config.poll_interval_sec = int(self.spin_interval.value())
        self.config.instant_trigger = self.chk_instant.isChecked()
        self.config.safety_margin = int(self.spin_margin.value())
        self.config.resume_session = self.chk_resume.isChecked()
        self.config.restart_app = self.chk_restart.isChecked()
        self.config.restore_chat = self.chk_restore_chat.isChecked()
        self.config.auto_continue = self.chk_continue.isChecked()
        self.config.continue_prompt = self.edit_prompt.text().strip()
        self.config.dry_run = self.chk_dry.isChecked()

    def _append_log(self, line: str) -> None:
        self.log_box.appendPlainText(line)

    def _set_busy(self, busy: bool) -> None:
        self._busy = busy
        for btn in (self.btn_check, self.btn_start, self.btn_stop, self.btn_save):
            btn.setEnabled(not busy)

    def _sync_monitor_buttons(self) -> None:
        running = self.router.is_running()
        self.btn_start.setEnabled(not running and not self._busy)
        self.btn_stop.setEnabled(running and not self._busy)
        self.lbl_state.setText(
            "<b>Monitor:</b> " + (
                "<span style='color:#16a34a;'>Running</span>" if running else "Stopped"
            )
        )

    # --------------------------------------------------------------- actions
    def _on_save(self) -> None:
        self._apply_ui_to_config()
        self.config.save()
        if self.router.is_running():
            self._on_stop()
            self._on_start()
        self._append_log(f"[{datetime.now().strftime('%H:%M:%S')}] Settings saved.")

    def refresh_status(self) -> None:
        """Read every account's quota on a worker thread and refresh the table."""
        if self._busy:
            return
        self._busy = True
        self._sync_monitor_buttons()
        run_async(self._collect_status, on_success=self._on_status_loaded,
                  on_error=self._on_status_error)

    def _collect_status(self) -> Dict[str, Any]:
        # Use the current UI selection without mutating the saved config object.
        from dataclasses import replace

        cfg = replace(self.config, model=self.cmb_model.currentData() or self.config.model)
        router = AccountRouter(cfg)
        decision = router.evaluate()
        return {
            "decision": decision,
            "accounts": router.accounts(),
            "model": cfg.model,
        }

    def _on_status_loaded(self, data: Dict[str, Any]) -> None:
        self._busy = False
        model = data.get("model", self.config.model)
        decision = data.get("decision") or {}
        accounts: List[Dict[str, Any]] = data.get("accounts") or []
        current_uid = decision.get("current_uid", "")

        self.tbl.setRowCount(len(accounts))
        for row, acc in enumerate(accounts):
            state = (acc.get("quota", {}).get("models") or {}).get(model, {})
            email = acc.get("email") or acc.get("uid", "")
            is_current = acc.get("uid") == current_uid

            name_item = QTableWidgetItem(email)
            if is_current:
                name_item.setForeground(QColor("#16a34a"))
                name_item.setText(f"{email} [current]")

            curr_item = QTableWidgetItem("●" if is_current else "")
            curr_item.setTextAlignment(Qt.AlignCenter)

            if state.get("is_capped"):
                quota_str = "Exhausted"
                color = QColor("#dc2626")
                tooltip = "The client reported an HTTP 429 quota error for this model."
            elif state.get("remaining") is not None:
                quota_str = f"{state['remaining']} left"
                color = QColor("#16a34a")
                tooltip = "Remaining request count reported by the client."
            else:
                quota_str = "Ready"
                color = QColor("#16a34a")
                tooltip = "No quota error reported. A cap file alone is not treated as exhaustion."
            quota_item = QTableWidgetItem(quota_str)
            quota_item.setForeground(color)
            quota_item.setTextAlignment(Qt.AlignCenter)
            quota_item.setToolTip(tooltip)

            reset_item = QTableWidgetItem(state.get("reset_friendly") or "-")

            self.tbl.setItem(row, 0, name_item)
            self.tbl.setItem(row, 1, curr_item)
            self.tbl.setItem(row, 2, quota_item)
            self.tbl.setItem(row, 3, reset_item)

        action = decision.get("action", "stay")
        reason = decision.get("reason", "")
        if action == "switch":
            text = (
                f"<b style='color:#b45309;'>Recommended switch → "
                f"{decision.get('target_email', '-')}</b><br/>{reason}"
            )
            if decision.get("session"):
                sess = decision["session"]
                text += (f"<br/>Conversation to hand over: "
                         f"{sess.get('title') or sess.get('id', '')[:8]}")
                if decision.get("interrupted_session_id"):
                    text += " (the chat that hit the quota error)"
                if self.chk_restore_chat.isChecked():
                    text += " · it will be reopened after the restart"
                if self.chk_continue.isChecked():
                    text += " · the task will be resumed automatically"
        else:
            text = f"<b>Decision:</b> {reason}"
        self.lbl_decision.setText(text)
        self._sync_monitor_buttons()

    def _on_status_error(self, msg: str) -> None:
        self._busy = False
        self._sync_monitor_buttons()
        self.lbl_decision.setText(
            f"<span style='color:#dc2626;'>Failed to read quota: {msg}</span>"
        )

    def _on_check_once(self) -> None:
        if self._busy:
            return
        self._apply_ui_to_config()
        self._busy = True
        self._sync_monitor_buttons()
        self.router.config = self.config
        run_async(self.router.run_once, on_success=self._on_check_done,
                  on_error=self._on_status_error)

    def _on_check_done(self, decision: Dict[str, Any]) -> None:
        self._busy = False
        action = decision.get("action")
        if action == "switch":
            if decision.get("switch_ok"):
                QMessageBox.information(
                    self, "Auto Account Router",
                    decision.get("switch_message", "Account switched."),
                )
            elif not self.config.dry_run:
                QMessageBox.warning(
                    self, "Auto Account Router",
                    decision.get("switch_message", "Switch failed; see the log."),
                )
        self.refresh_status()

    def _resume_monitor(self) -> None:
        """Restart the monitor if it was running when the GUI last closed."""
        if self.router.is_running():
            return
        self._apply_ui_to_config()
        self.router.config = self.config
        if self.router.start():
            self._append_log(
                f"[{datetime.now().strftime('%H:%M:%S')}] "
                "Auto-router monitor resumed."
            )
        self._sync_monitor_buttons()

    def _on_start(self) -> None:
        self._apply_ui_to_config()
        self.config.resume_monitor = True
        self.config.save()
        self.router.config = self.config
        if self.router.start():
            self._append_log(
                f"[{datetime.now().strftime('%H:%M:%S')}] Auto-router monitor started."
            )
        self._sync_monitor_buttons()

    def _on_stop(self) -> None:
        self.router.stop()
        self.config.resume_monitor = False
        self.config.save()
        self._append_log(
            f"[{datetime.now().strftime('%H:%M:%S')}] Auto-router monitor stopped."
        )
        self._sync_monitor_buttons()

    # ------------------------------------------------------------- lifecycle
    def on_app_close(self) -> None:
        """Stop the background thread when the main window closes."""
        self.status_timer.stop()
        if self.router.is_running():
            self.router.stop()
