"""Auto Account Router tab: quota monitoring and automatic account switching."""

from datetime import datetime
from typing import Any, Dict, List, Optional

from PySide6.QtCore import Qt, QTimer, Signal
from PySide6.QtGui import QColor
from PySide6.QtWidgets import (
    QCheckBox,
    QComboBox,
    QDoubleSpinBox,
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

from gui_app.utils.auto_router import (
    AccountRouter,
    FREE_MODEL_CHOICES,
    MODE_CREDIT,
    MODE_FREE_QUOTA,
    RouterConfig,
)
from gui_app.utils.bridge import Bridge
from gui_app.utils.credits import CreditsClient
from gui_app.worker import run_async


class RouterTab(QWidget):
    """Watch the free-model quota and switch accounts when it runs out."""

    log_signal = Signal(str)

    def __init__(self, parent=None):
        super().__init__(parent)
        self.config = RouterConfig.load()
        self.router = AccountRouter(self.config, log_cb=self.log_signal.emit)
        self._busy = False
        self._credit_busy = False
        self._checkin_busy = False
        self._credits_error = ""
        self._credit_results: Dict[str, Dict[str, Any]] = {}
        self._accounts: List[Dict[str, Any]] = []
        self._current_uid = ""
        self._status_model = self.config.model
        self._init_ui()
        self.log_signal.connect(self._append_log)
        self._sync_credit_buttons()
        self.refresh_status()
        if self.config.resume_monitor:
            QTimer.singleShot(0, self._resume_monitor)
        QTimer.singleShot(0, self.refresh_credits)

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
        row3 = QHBoxLayout()
        row3.setSpacing(8)
        self._credit_checks: Dict[str, QCheckBox] = {}

        row1.addWidget(QLabel("<b>Mode:</b>"))
        self.cmb_mode = QComboBox()
        self.cmb_mode.addItem("Auto router on free quota", MODE_FREE_QUOTA)
        self.cmb_mode.addItem("Auto router on credit", MODE_CREDIT)
        mode_idx = self.cmb_mode.findData(self.config.mode)
        self.cmb_mode.setCurrentIndex(mode_idx if mode_idx >= 0 else 0)
        self.cmb_mode.setToolTip(
            "Auto router on free quota: rotate accounts when the free quota runs out.\n"
            "Auto router on credit: rotate accounts when paid credits run out."
        )
        row1.addWidget(self.cmb_mode)

        row1.addWidget(QLabel("<b>Model:</b>"))
        self.cmb_model = QComboBox()
        self._model_keys: List[str] = []
        self._populate_model_choices(self.config.model)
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

        row1.addWidget(QLabel("<b>Min credits:</b>"))
        self.spin_min_credit = QDoubleSpinBox()
        self.spin_min_credit.setRange(0.0, 100000.0)
        self.spin_min_credit.setDecimals(2)
        self.spin_min_credit.setValue(float(self.config.min_credit_balance))
        self.spin_min_credit.setToolTip(
            "Minimum paid-credit balance an account must hold to be used for\n"
            "the paid model. Accounts with fewer credits are skipped, and when\n"
            "every account is below this threshold the router falls back to the\n"
            "free model (or to free quota on another account)."
        )
        row1.addWidget(self.spin_min_credit)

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

        row3.addWidget(QLabel("<b>Paid credit fallback:</b>"))
        self.lbl_credit_hint = QLabel("Refresh quota to load saved accounts")
        self.lbl_credit_hint.setToolTip(
            "Checked accounts continue on the mapped paid model using credits after\n"
            "their free quota is exhausted, instead of rotating to another account."
        )
        row3.addWidget(self.lbl_credit_hint)
        self._credit_checks_layout = QHBoxLayout()
        self._credit_checks_layout.setSpacing(8)
        row3.addLayout(self._credit_checks_layout)
        row3.addStretch()

        cfg_layout.addLayout(row1)
        cfg_layout.addLayout(row2)
        cfg_layout.addLayout(row3)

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

        self.btn_refresh_credits = QPushButton("🔄 Refresh Credits")
        self.btn_refresh_credits.setToolTip(
            "Reload the current credit balance for every saved account."
        )
        self.btn_refresh_credits.clicked.connect(self.refresh_credits)
        act_layout.addWidget(self.btn_refresh_credits)

        self.btn_checkin = QPushButton("🎁 Daily Check-in")
        self.btn_checkin.setToolTip(
            "Claim today's daily check-in credit for every saved account "
            "that has not checked in yet, then refresh all balances."
        )
        self.btn_checkin.clicked.connect(self._on_checkin_all)
        act_layout.addWidget(self.btn_checkin)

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
        self.tbl.setColumnCount(6)
        self.tbl.setHorizontalHeaderLabels(
            ["Account", "Active", "Quota", "Resets", "Credits", "Check-in"]
        )
        self.tbl.horizontalHeader().setSectionResizeMode(0, QHeaderView.Stretch)
        self.tbl.horizontalHeader().setSectionResizeMode(1, QHeaderView.ResizeToContents)
        self.tbl.horizontalHeader().setSectionResizeMode(2, QHeaderView.ResizeToContents)
        self.tbl.horizontalHeader().setSectionResizeMode(3, QHeaderView.Stretch)
        self.tbl.horizontalHeader().setSectionResizeMode(4, QHeaderView.ResizeToContents)
        self.tbl.horizontalHeader().setSectionResizeMode(5, QHeaderView.Stretch)
        self.tbl.setAlternatingRowColors(True)
        self.tbl.setEditTriggers(QTableWidget.NoEditTriggers)
        layout.addWidget(self.tbl, 3)

        self.log_box = QPlainTextEdit()
        self.log_box.setReadOnly(True)
        self.log_box.setMaximumBlockCount(1000)
        self.log_box.setPlaceholderText("Auto-router activity will appear here…")
        layout.addWidget(self.log_box, 2)

    # ------------------------------------------------------------- helpers
    def _populate_model_choices(self, keep_model: Optional[str] = None) -> None:
        """Refresh the model selector from WorkBuddy's own product config."""
        choices = Bridge.free_model_choices(
            self.config.edition, self.config.custom_dir or None
        )
        keys = list(choices.keys())
        current = keep_model or self.cmb_model.currentData() or self.config.model
        if keys == self._model_keys and self.cmb_model.count() == len(keys):
            idx = self.cmb_model.findData(current)
            if idx >= 0:
                self.cmb_model.setCurrentIndex(idx)
            return
        self._model_keys = keys
        self.cmb_model.blockSignals(True)
        self.cmb_model.clear()
        for key, name in choices.items():
            self.cmb_model.addItem(f"{name}  ({key})", key)
        idx = self.cmb_model.findData(current)
        if idx < 0:
            preferred = "deepseek-v4.1-flash" if "deepseek-v4.1-flash" in keys else ""
            idx = self.cmb_model.findData(preferred) if preferred else -1
        self.cmb_model.setCurrentIndex(idx if idx >= 0 else 0)
        self.cmb_model.blockSignals(False)

    def _checked_credit_uids(self) -> List[str]:
        uids: List[str] = []
        for uid, chk in self._credit_checks.items():
            if chk.isChecked() and uid not in uids:
                uids.append(uid)
        return uids

    def _apply_ui_to_config(self) -> None:
        """Copy the current widget values into ``self.config``."""
        self.config.mode = self.cmb_mode.currentData() or self.config.mode
        if self._credit_checks:
            self.config.credit_uids = self._checked_credit_uids()
        self.config.model = self.cmb_model.currentData() or self.config.model
        self.config.poll_interval_sec = int(self.spin_interval.value())
        self.config.instant_trigger = self.chk_instant.isChecked()
        self.config.safety_margin = int(self.spin_margin.value())
        self.config.min_credit_balance = float(self.spin_min_credit.value())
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

    def _sync_credit_buttons(self) -> None:
        busy = self._credit_busy or self._checkin_busy
        self.btn_refresh_credits.setEnabled(not busy)
        self.btn_checkin.setEnabled(not busy)
        self.btn_refresh_credits.setText(
            "⏳ Refreshing Credits..." if self._credit_busy else "🔄 Refresh Credits"
        )
        self.btn_checkin.setText(
            "⏳ Checking In..." if self._checkin_busy else "🎁 Daily Check-in"
        )

    @staticmethod
    def _log_ts() -> str:
        return datetime.now().strftime("%H:%M:%S")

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

        credit_uids = (
            self._checked_credit_uids()
            if self._credit_checks
            else list(self.config.credit_uids)
        )
        cfg = replace(
            self.config,
            model=self.cmb_model.currentData() or self.config.model,
            mode=self.cmb_mode.currentData() or self.config.mode,
            credit_uids=credit_uids,
            min_credit_balance=float(self.spin_min_credit.value()),
        )
        router = AccountRouter(cfg)
        decision = router.evaluate()
        return {
            "decision": decision,
            "accounts": router.accounts(),
            "model": cfg.model,
        }

    def _rebuild_credit_checks(self, accounts: List[Dict[str, Any]]) -> None:
        while self._credit_checks_layout.count():
            item = self._credit_checks_layout.takeAt(0)
            widget = item.widget()
            if widget is not None:
                widget.deleteLater()
        self._credit_checks = {}
        if not accounts:
            self.lbl_credit_hint.setText("Refresh quota to load saved accounts")
            self.lbl_credit_hint.setVisible(True)
            return
        self.lbl_credit_hint.setVisible(False)
        selected = set(self.config.credit_uids)
        for acc in accounts:
            uid = acc.get("uid") or ""
            if not uid:
                continue
            label = acc.get("email") or uid
            chk = QCheckBox(label)
            chk.setChecked(uid in selected)
            chk.setToolTip(
                f"Allow {label} to continue on paid credits after its free quota is exhausted."
            )
            self._credit_checks[uid] = chk
            self._credit_checks_layout.addWidget(chk)

    def _on_status_loaded(self, data: Dict[str, Any]) -> None:
        self._busy = False
        self._status_model = data.get("model", self.config.model)
        decision = data.get("decision") or {}
        self._accounts = data.get("accounts") or []
        self._current_uid = decision.get("current_uid", "")
        self._populate_model_choices(self.config.model)
        self._rebuild_credit_checks(self._accounts)
        self._render_table()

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
        elif action == "use_credit":
            target = decision.get("target_model_name") or decision.get("target_model") or "paid model"
            text = (
                f"<b style='color:#16a34a;'>Continue on paid credits → {target}</b>"
                f"<br/>{reason}"
            )
            if decision.get("session"):
                sess = decision["session"]
                text += (f"<br/>Conversation: {sess.get('title') or sess.get('id', '')[:8]}")
                if decision.get("interrupted_session_id"):
                    text += " (the chat that hit the free quota)"
        elif action == "use_free":
            target = decision.get("target_model_name") or decision.get("target_model") or "free model"
            text = (
                f"<b style='color:#2563eb;'>Move conversation back to free quota → {target}</b>"
                f"<br/>{reason}"
            )
            if decision.get("session"):
                sess = decision["session"]
                text += (f"<br/>Conversation: {sess.get('title') or sess.get('id', '')[:8]}")
                if decision.get("interrupted_session_id"):
                    text += " (the chat that hit the credit limit)"
        else:
            text = f"<b>Decision:</b> {reason}"
        self.lbl_decision.setText(text)
        self._sync_monitor_buttons()

    def _render_table(self) -> None:
        model = self._status_model
        current_uid = self._current_uid
        accounts = self._accounts
        self.tbl.setRowCount(len(accounts))
        for row, acc in enumerate(accounts):
            state = (acc.get("quota", {}).get("models") or {}).get(model, {})
            email = acc.get("email") or acc.get("uid", "")
            is_current = acc.get("uid") == current_uid

            name_item = QTableWidgetItem(email)
            if acc.get("uid", "") in (self.config.credit_uids or []):
                name_item.setText(f"{email} [credits]")
            if is_current:
                name_item.setForeground(QColor("#16a34a"))
                name_item.setText(f"{name_item.text()} [current]")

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
            self.tbl.setItem(row, 4, self._make_credit_item(acc.get("uid", "")))
            self.tbl.setItem(row, 5, self._make_checkin_item(acc.get("uid", "")))

    def _make_credit_item(self, uid: str) -> QTableWidgetItem:
        result = self._credit_results.get(uid)
        if result and result.get("balance_ok"):
            item = QTableWidgetItem(f"{result.get('balance', '')} credits")
            item.setForeground(QColor("#16a34a"))
            tip = "Current credit balance from WorkBuddy billing."
            subscription = result.get("subscription") or ""
            if subscription:
                tip += f" Plan: {subscription}."
            if result.get("is_paid"):
                tip += " Paid account."
            item.setToolTip(tip)
        elif result and result.get("balance_error"):
            item = QTableWidgetItem("Unavailable")
            item.setForeground(QColor("#b45309"))
            item.setToolTip(result.get("balance_error") or "Credit balance unavailable.")
        elif self._credits_error:
            item = QTableWidgetItem("Unavailable")
            item.setForeground(QColor("#b45309"))
            item.setToolTip(self._credits_error)
        elif self._credit_busy:
            item = QTableWidgetItem("Loading...")
            item.setForeground(QColor("#64748b"))
            item.setToolTip("Fetching current credit balance...")
        else:
            item = QTableWidgetItem("-")
            item.setForeground(QColor("#64748b"))
            item.setToolTip("Click Refresh Credits to load balances.")
        item.setTextAlignment(Qt.AlignCenter)
        return item

    def _make_checkin_item(self, uid: str) -> QTableWidgetItem:
        result = self._credit_results.get(uid) or {}
        state = result.get("checkin_state") or "not_run"
        credit = result.get("checkin_credit") or ""
        labels = {
            "not_run": ("-", "#64748b",
                        "Click Daily Check-in to claim today's credit for every saved account."),
            "claimed": (f"Claimed +{credit}" if credit else "Claimed", "#16a34a", ""),
            "claimed_delayed": ("Claimed (delayed)", "#b45309", ""),
            "already_checked_in": ("Already checked in", "#2563eb", ""),
            "inactive": ("Inactive", "#64748b", ""),
            "not_eligible": ("Not eligible", "#b45309", ""),
            "event_ended": ("Event ended", "#64748b", ""),
            "failed": ("Failed", "#dc2626", ""),
        }
        text, color, default_tip = labels.get(
            state, (state.replace("_", " ").title(), "#64748b", "")
        )
        item = QTableWidgetItem(text)
        item.setForeground(QColor(color))
        item.setTextAlignment(Qt.AlignCenter)
        tip = result.get("checkin_message") or default_tip
        streak = result.get("streak_days")
        if streak:
            tip += f" Streak: {streak} day(s)."
        item.setToolTip(tip)
        return item

    def _merge_balance_results(self, results: List[Dict[str, Any]]) -> None:
        for result in results:
            uid = result.get("uid") or ""
            if not uid:
                continue
            merged = dict(self._credit_results.get(uid) or {})
            for key in (
                "email", "balance", "balance_ok", "balance_error",
                "is_paid", "subscription",
            ):
                if key in result:
                    merged[key] = result[key]
            merged["uid"] = uid
            self._credit_results[uid] = merged

    def refresh_credits(self) -> None:
        """Fetch the current credit balance for every saved account."""
        if self._credit_busy or self._checkin_busy:
            return
        self._credit_busy = True
        self._credits_error = ""
        self._sync_credit_buttons()
        self._render_table()
        edition = self.config.edition
        custom_dir = self.config.custom_dir or None

        def work() -> List[Dict[str, Any]]:
            saved = Bridge.get_saved_accounts(edition, custom_dir)
            return CreditsClient(edition=edition, custom_dir=custom_dir).fetch_balances(saved)

        run_async(
            work,
            on_success=self._on_credits_loaded,
            on_error=self._on_credits_error,
        )

    def _on_credits_loaded(self, results: List[Dict[str, Any]]) -> None:
        self._credit_busy = False
        self._credits_error = ""
        self._merge_balance_results(results)
        self._render_table()
        self._sync_credit_buttons()
        ok = sum(1 for r in results if r.get("balance_ok"))
        failed = len(results) - ok
        if not results:
            self._append_log(f"[{self._log_ts()}] No saved accounts found for credit lookup.")
        elif failed:
            self._append_log(
                f"[{self._log_ts()}] Credit balances loaded for {ok}/{len(results)} "
                f"accounts ({failed} failed)."
            )
        else:
            self._append_log(
                f"[{self._log_ts()}] Credit balances loaded for {len(results)} accounts."
            )

    def _on_credits_error(self, msg: str) -> None:
        self._credit_busy = False
        self._credits_error = msg
        self._render_table()
        self._sync_credit_buttons()
        self._append_log(f"[{self._log_ts()}] Could not load credit balances: {msg}")

    def _on_checkin_all(self) -> None:
        if self._credit_busy or self._checkin_busy:
            return
        self._checkin_busy = True
        self._credits_error = ""
        self._sync_credit_buttons()
        edition = self.config.edition
        custom_dir = self.config.custom_dir or None
        self._append_log(f"[{self._log_ts()}] Daily check-in started for all saved accounts...")

        def work() -> List[Dict[str, Any]]:
            saved = Bridge.get_saved_accounts(edition, custom_dir)
            return CreditsClient(edition=edition, custom_dir=custom_dir).checkin_all(saved)

        run_async(
            work,
            on_success=self._on_checkin_done,
            on_error=self._on_checkin_error,
        )

    def _on_checkin_error(self, msg: str) -> None:
        self._checkin_busy = False
        self._credits_error = msg
        self._render_table()
        self._sync_credit_buttons()
        self._append_log(f"[{self._log_ts()}] Daily check-in failed: {msg}")
        QMessageBox.warning(self, "Daily Check-in", f"Daily check-in failed: {msg}")

    def _on_checkin_done(self, results: List[Dict[str, Any]]) -> None:
        self._checkin_busy = False
        self._credits_error = ""
        for result in results:
            uid = result.get("uid") or ""
            if uid:
                self._credit_results[uid] = dict(result)
        self._render_table()
        self._sync_credit_buttons()

        claimed = 0
        already = 0
        unavailable = 0
        failed = 0
        for result in results:
            state = result.get("checkin_state") or "failed"
            email = result.get("email") or result.get("uid") or "(account)"
            balance = (
                f" Balance: {result.get('balance')} credits."
                if result.get("balance_ok") else
                f" Balance unavailable: {result.get('balance_error') or 'error'}"
            )
            if state in ("claimed", "claimed_delayed"):
                claimed += 1
                msg = result.get("checkin_message") or "Checked in."
            elif state == "already_checked_in":
                already += 1
                msg = result.get("checkin_message") or "Already checked in today."
            elif state in ("inactive", "not_eligible", "event_ended"):
                unavailable += 1
                msg = result.get("checkin_message") or state.replace("_", " ").title()
            else:
                failed += 1
                msg = result.get("checkin_message") or "Check-in failed."
            self._append_log(f"[{self._log_ts()}] {email}: {msg}{balance}")

        lines = [
            f"Daily check-in finished for {len(results)} saved account(s).",
            f"Claimed: {claimed}",
            f"Already checked in: {already}",
            f"Unavailable: {unavailable}",
            f"Failed: {failed}",
        ]
        if failed:
            failed_lines = [
                f"- {r.get('email') or r.get('uid')}: {r.get('checkin_message') or 'Failed'}"
                for r in results if (r.get("checkin_state") or "") == "failed"
            ]
            lines.append("")
            lines.extend(failed_lines[:5])
            if len(failed_lines) > 5:
                lines.append(f"...and {len(failed_lines) - 5} more (see the log).")
            QMessageBox.warning(self, "Daily Check-in", "\n".join(lines))
        elif results:
            QMessageBox.information(self, "Daily Check-in", "\n".join(lines))
        else:
            QMessageBox.information(self, "Daily Check-in", "No saved accounts found.")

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
        if action in ("switch", "use_free"):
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
