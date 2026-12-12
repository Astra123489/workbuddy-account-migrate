"""Auto Account Router Tab: 额度监控与自动换号。"""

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
    """Tab: 监控免费模型额度，用尽时自动切换到其他账号并移交当前对话。"""

    log_signal = Signal(str)

    def __init__(self, parent=None):
        super().__init__(parent)
        self.config = RouterConfig.load()
        self.router = AccountRouter(self.config, log_cb=self.log_signal.emit)
        self._busy = False
        self._init_ui()
        self.log_signal.connect(self._append_log)
        self.refresh_status()

        # 额度是磁盘上的状态，低频轮询即可，避免无谓的 IO
        self.status_timer = QTimer(self)
        self.status_timer.timeout.connect(self.refresh_status)
        self.status_timer.start(10000)

    # ------------------------------------------------------------------ UI
    def _init_ui(self) -> None:
        layout = QVBoxLayout(self)
        layout.setContentsMargins(12, 12, 12, 12)
        layout.setSpacing(10)

        # 1. 设置卡片
        cfg_card = QFrame()
        cfg_card.setProperty("class", "Card")
        cfg_layout = QHBoxLayout(cfg_card)
        cfg_layout.setContentsMargins(10, 8, 10, 8)
        cfg_layout.setSpacing(10)

        cfg_layout.addWidget(QLabel("<b>监控模型:</b>"))
        self.cmb_model = QComboBox()
        for key, name in FREE_MODEL_CHOICES.items():
            self.cmb_model.addItem(f"{name}  ({key})", key)
        idx = self.cmb_model.findData(self.config.model)
        self.cmb_model.setCurrentIndex(idx if idx >= 0 else 0)
        self.cmb_model.setMinimumWidth(240)
        cfg_layout.addWidget(self.cmb_model)

        cfg_layout.addWidget(QLabel("<b>检查间隔:</b>"))
        self.spin_interval = QSpinBox()
        self.spin_interval.setRange(10, 3600)
        self.spin_interval.setSuffix(" 秒")
        self.spin_interval.setValue(int(self.config.poll_interval_sec))
        cfg_layout.addWidget(self.spin_interval)

        cfg_layout.addWidget(QLabel("<b>剩余阈值:</b>"))
        self.spin_margin = QSpinBox()
        self.spin_margin.setRange(0, 10000)
        self.spin_margin.setToolTip("剩余次数低于该值时提前切换；0 表示用尽后再切换。仅当客户端提供剩余次数时生效。")
        self.spin_margin.setValue(int(self.config.safety_margin))
        cfg_layout.addWidget(self.spin_margin)

        self.chk_resume = QCheckBox("移交当前对话")
        self.chk_resume.setChecked(self.config.resume_session)
        self.chk_resume.setToolTip("切换前把正在进行的对话移到目标账号，重启后可在列表顶部继续")
        cfg_layout.addWidget(self.chk_resume)

        self.chk_restart = QCheckBox("切换后重启客户端")
        self.chk_restart.setChecked(self.config.restart_app)
        cfg_layout.addWidget(self.chk_restart)

        self.chk_dry = QCheckBox("演练模式")
        self.chk_dry.setChecked(self.config.dry_run)
        self.chk_dry.setToolTip("只记录将要执行的操作，不真正切换账号")
        cfg_layout.addWidget(self.chk_dry)

        cfg_layout.addStretch()

        self.btn_save = QPushButton("💾 保存设置")
        self.btn_save.clicked.connect(self._on_save)
        cfg_layout.addWidget(self.btn_save)

        self.btn_refresh = QPushButton("🔍 刷新额度")
        self.btn_refresh.clicked.connect(self.refresh_status)
        cfg_layout.addWidget(self.btn_refresh)

        layout.addWidget(cfg_card)

        # 2. 操作卡片
        act_card = QFrame()
        act_card.setProperty("class", "Card")
        act_layout = QHBoxLayout(act_card)
        act_layout.setContentsMargins(10, 8, 10, 8)
        act_layout.setSpacing(10)

        self.lbl_state = QLabel("<b>监控状态:</b> 已停止")
        act_layout.addWidget(self.lbl_state)
        act_layout.addStretch()

        self.btn_check = QPushButton("⚡ 立即检查")
        self.btn_check.setToolTip("按当前设置检查一次，必要时立即切换")
        self.btn_check.clicked.connect(self._on_check_once)
        act_layout.addWidget(self.btn_check)

        self.btn_start = QPushButton("▶ 启动监控")
        self.btn_start.setProperty("class", "PrimaryButton")
        self.btn_start.clicked.connect(self._on_start)
        act_layout.addWidget(self.btn_start)

        self.btn_stop = QPushButton("⏹ 停止监控")
        self.btn_stop.setProperty("class", "DangerButton")
        self.btn_stop.setEnabled(False)
        self.btn_stop.clicked.connect(self._on_stop)
        act_layout.addWidget(self.btn_stop)

        layout.addWidget(act_card)

        # 3. 判定提示
        self.lbl_decision = QLabel("尚未检查。")
        self.lbl_decision.setWordWrap(True)
        self.lbl_decision.setStyleSheet("color: #334155; padding: 2px 4px;")
        layout.addWidget(self.lbl_decision)

        # 4. 账号额度表 + 日志
        self.tbl = QTableWidget()
        self.tbl.setColumnCount(4)
        self.tbl.setHorizontalHeaderLabels(["账号", "当前", "额度", "重置时间"])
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
        self.log_box.setPlaceholderText("自动换号日志会显示在这里…")
        layout.addWidget(self.log_box, 2)

    # ------------------------------------------------------------- helpers
    def _apply_ui_to_config(self) -> None:
        """把界面上的设置写回 ``self.config`` 并持久化。"""
        self.config.model = self.cmb_model.currentData() or self.config.model
        self.config.poll_interval_sec = int(self.spin_interval.value())
        self.config.safety_margin = int(self.spin_margin.value())
        self.config.resume_session = self.chk_resume.isChecked()
        self.config.restart_app = self.chk_restart.isChecked()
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
            "<b>监控状态:</b> " + ("<span style='color:#16a34a;'>运行中</span>" if running else "已停止")
        )

    # --------------------------------------------------------------- actions
    def _on_save(self) -> None:
        self._apply_ui_to_config()
        self.config.save()
        if self.router.is_running():
            self._on_stop()
            self._on_start()
        self._append_log(f"[{datetime.now().strftime('%H:%M:%S')}] 设置已保存。")

    def refresh_status(self) -> None:
        """后台读取所有账号额度并刷新表格。"""
        if self._busy:
            return
        self._busy = True
        self._sync_monitor_buttons()
        run_async(self._collect_status, on_success=self._on_status_loaded,
                  on_error=self._on_status_error)

    def _collect_status(self) -> Dict[str, Any]:
        # 使用当前界面设置，但不要修改/覆盖尚未保存的配置对象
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
                name_item.setText(f"{email} [当前]")

            curr_item = QTableWidgetItem("●" if is_current else "")
            curr_item.setTextAlignment(Qt.AlignCenter)

            if state.get("is_capped"):
                quota_str = "已用尽"
                color = QColor("#dc2626")
            elif state.get("remaining") is not None:
                quota_str = f"剩余 {state['remaining']} 次"
                color = QColor("#16a34a")
            else:
                quota_str = "可用"
                color = QColor("#16a34a")
            quota_item = QTableWidgetItem(quota_str)
            quota_item.setForeground(color)
            quota_item.setTextAlignment(Qt.AlignCenter)

            reset_item = QTableWidgetItem(state.get("reset_friendly") or "-")

            self.tbl.setItem(row, 0, name_item)
            self.tbl.setItem(row, 1, curr_item)
            self.tbl.setItem(row, 2, quota_item)
            self.tbl.setItem(row, 3, reset_item)

        action = decision.get("action", "stay")
        reason = decision.get("reason", "")
        if action == "switch":
            text = (f"<b style='color:#b45309;'>建议切换 → {decision.get('target_email', '-')}</b>"
                    f"<br/>{reason}")
            if decision.get("session"):
                text += f"<br/>将移交对话: {decision['session'].get('title') or decision['session'].get('id', '')[:8]}"
        else:
            text = f"<b>判定:</b> {reason}"
        self.lbl_decision.setText(text)
        self._sync_monitor_buttons()

    def _on_status_error(self, msg: str) -> None:
        self._busy = False
        self._sync_monitor_buttons()
        self.lbl_decision.setText(f"<span style='color:#dc2626;'>读取额度失败: {msg}</span>")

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
                QMessageBox.information(self, "自动换号", decision.get("switch_message", "已切换账号。"))
            elif not self.config.dry_run:
                QMessageBox.warning(self, "自动换号", decision.get("switch_message", "切换失败，请查看日志。"))
        self.refresh_status()

    def _on_start(self) -> None:
        self._apply_ui_to_config()
        self.config.save()
        self.router.config = self.config
        if self.router.start():
            self._append_log(f"[{datetime.now().strftime('%H:%M:%S')}] 已启动自动换号监控。")
        self._sync_monitor_buttons()

    def _on_stop(self) -> None:
        self.router.stop()
        self._append_log(f"[{datetime.now().strftime('%H:%M:%S')}] 已停止自动换号监控。")
        self._sync_monitor_buttons()

    # ------------------------------------------------------------- lifecycle
    def on_app_close(self) -> None:
        """主窗口关闭时确保后台线程退出。"""
        self.status_timer.stop()
        if self.router.is_running():
            self.router.stop()
