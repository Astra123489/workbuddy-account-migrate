"""Backup & Rollback Tab: View all migration backups and safely rollback data."""

from PySide6.QtWidgets import (
    QWidget, QVBoxLayout, QHBoxLayout, QLabel, QPushButton,
    QTableWidget, QTableWidgetItem, QHeaderView, QMessageBox,
    QFrame, QSplitter, QPlainTextEdit
)
from PySide6.QtCore import Qt
from PySide6.QtGui import QColor
from gui_app.utils.bridge import Bridge
from gui_app.worker import TaskWorker, run_async, restart_workbuddy_async


class BackupTab(QWidget):
    """Tab 4: Backup management and one-click rollback."""

    def __init__(self, parent=None):
        super().__init__(parent)
        self.backups = []
        self.worker = None
        self._refresh_generation = 0
        self._init_ui()
        self.refresh_backups()

    def _init_ui(self):
        main_layout = QVBoxLayout(self)
        main_layout.setContentsMargins(12, 12, 12, 12)
        main_layout.setSpacing(10)

        # Top Bar
        top_card = QFrame()
        top_card.setProperty("class", "Card")
        top_layout = QHBoxLayout(top_card)
        top_layout.setContentsMargins(10, 8, 10, 8)

        self.lbl_summary = QLabel("<b>Backup Snapshots:</b> Scanning migrate_backups directories")
        top_layout.addWidget(self.lbl_summary)
        top_layout.addStretch()

        self.btn_refresh = QPushButton("🔍 Refresh Backups")
        self.btn_refresh.clicked.connect(self.refresh_backups)
        top_layout.addWidget(self.btn_refresh)
        main_layout.addWidget(top_card)

        # Splitter: Upper Table, Lower Log
        splitter = QSplitter(Qt.Vertical)

        upper_widget = QWidget()
        upper_layout = QVBoxLayout(upper_widget)
        upper_layout.setContentsMargins(0, 0, 0, 0)
        upper_layout.setSpacing(8)

        self.table = QTableWidget()
        self.table.setColumnCount(5)
        self.table.setHorizontalHeaderLabels(["Backup Tag", "Type", "Created Time", "Source / Session", "Target Account"])
        self.table.horizontalHeader().setSectionResizeMode(0, QHeaderView.Stretch)
        self.table.horizontalHeader().setSectionResizeMode(1, QHeaderView.ResizeToContents)
        self.table.horizontalHeader().setSectionResizeMode(2, QHeaderView.ResizeToContents)
        self.table.horizontalHeader().setSectionResizeMode(3, QHeaderView.ResizeToContents)
        self.table.horizontalHeader().setSectionResizeMode(4, QHeaderView.ResizeToContents)
        self.table.setSelectionBehavior(QTableWidget.SelectRows)
        self.table.setAlternatingRowColors(True)
        upper_layout.addWidget(self.table)

        # Action Card
        action_card = QFrame()
        action_card.setProperty("class", "Card")
        action_layout = QHBoxLayout(action_card)
        action_layout.setContentsMargins(10, 8, 10, 8)

        action_layout.addWidget(QLabel("<b>Data Rollback:</b> Restores database, memory, and connectors to the selected backup point"))
        action_layout.addStretch()

        self.btn_rollback = QPushButton("🔙 Rollback to Selected Backup")
        self.btn_rollback.setProperty("class", "DangerButton")
        self.btn_rollback.clicked.connect(self._on_rollback)
        action_layout.addWidget(self.btn_rollback)

        upper_layout.addWidget(action_card)
        splitter.addWidget(upper_widget)

        # Log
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

    def refresh_backups(self):
        self._refresh_generation += 1
        generation = self._refresh_generation
        run_async(
            Bridge.get_backups,
            on_success=lambda backups: self._on_backups_ready(backups, generation),
        )

    def _on_backups_ready(self, backups, generation):
        if generation != self._refresh_generation:
            return
        self.backups = backups
        self.table.setRowCount(len(self.backups))
        self.lbl_summary.setText(f"<b>Backup Snapshots:</b> Found {len(self.backups)} backup snapshots")

        for idx, b in enumerate(self.backups):
            tag_item = QTableWidgetItem(b["tag"])
            kind_item = QTableWidgetItem(b["kind_label"])
            kind_item.setTextAlignment(Qt.AlignCenter)
            time_item = QTableWidgetItem(str(b["created_at"])[:19])
            time_item.setTextAlignment(Qt.AlignCenter)

            src_email = b.get("source_email")
            src_uid = b.get("source_uid")
            sid = b.get("session_id")
            if src_email and src_uid:
                src_text = f"{src_email} ({src_uid[:8]}...)"
            elif src_uid:
                src_text = src_uid[:18] + ("..." if len(src_uid) > 18 else "")
            elif sid:
                src_text = f"Session: {sid[:12]}..."
            else:
                src_text = "-"
            src_item = QTableWidgetItem(src_text)
            if src_email:
                src_item.setForeground(QColor("#2563eb"))

            tgt_email = b.get("target_email")
            tgt_uid = b.get("target_uid")
            if tgt_email and tgt_uid:
                tgt_text = f"{tgt_email} ({tgt_uid[:8]}...)"
            elif tgt_uid:
                tgt_text = tgt_uid[:18] + ("..." if len(tgt_uid) > 18 else "")
            else:
                tgt_text = "-"
            tgt_item = QTableWidgetItem(tgt_text)
            if tgt_email:
                tgt_item.setForeground(QColor("#2563eb"))

            tag_item.setData(Qt.UserRole, b)

            self.table.setItem(idx, 0, tag_item)
            self.table.setItem(idx, 1, kind_item)
            self.table.setItem(idx, 2, time_item)
            self.table.setItem(idx, 3, src_item)
            self.table.setItem(idx, 4, tgt_item)

        self.log(f"Scanned {len(self.backups)} backups.")

    def log(self, text: str):
        self.log_viewer.appendPlainText(text)
        self.log_viewer.verticalScrollBar().setValue(self.log_viewer.verticalScrollBar().maximum())

    def _on_rollback(self):
        row = self.table.currentRow()
        if row < 0:
            QMessageBox.warning(self, "Select Backup", "Please select a backup snapshot in the table first!")
            return

        item = self.table.item(row, 0).data(Qt.UserRole)
        tag = item["tag"]
        kind = item["kind"]

        src_desc = item.get("source_email") or item.get("source_uid") or item.get("session_id") or "-"
        tgt_desc = item.get("target_email") or item.get("target_uid") or "-"
        extra_details = ""
        if src_desc != "-":
            extra_details += f"• Source: {src_desc}\n"
        if tgt_desc != "-":
            extra_details += f"• Target: {tgt_desc}\n"

        reply = QMessageBox.warning(
            self,
            "⚠️ Warning: Confirm Rollback",
            f"Are you sure you want to rollback to this backup?\n\n"
            f"• Backup Tag: {tag}\n"
            f"• Backup Type: {item['kind_label']}\n"
            f"{extra_details}"
            f"• Created At: {item['created_at']}\n\n"
            f"⚠️ Rollback will OVERWRITE current database and configurations with backup data!\n"
            f"Please ensure WorkBuddy client is completely closed to avoid SQLite lock conflicts.",
            QMessageBox.Yes | QMessageBox.No,
            QMessageBox.No,
        )
        if reply != QMessageBox.Yes:
            return

        self.btn_rollback.setEnabled(False)
        self.worker = TaskWorker(
            Bridge.run_rollback,
            {
                "backup_tag": tag,
                "kind": kind,
            },
            parent=self,
        )
        self.worker.log_signal.connect(self.log)
        # Connect to the bound method directly: a bare lambda has no QObject
        # receiver, so Qt would run it on the worker thread and corrupt widgets.
        self.worker.finished_signal.connect(self._on_finished)
        self.worker.start()

    def _on_finished(self, ok: bool, msg: str):
        self.btn_rollback.setEnabled(True)
        self.refresh_backups()
        if ok:
            reply = QMessageBox.question(
                self,
                "Rollback Complete",
                "Successfully restored data to the selected backup point!\n\n"
                "Would you like to restart WorkBuddy now for changes to take effect?",
                QMessageBox.Yes | QMessageBox.No,
                QMessageBox.Yes,
            )
            if reply == QMessageBox.Yes:
                restart_workbuddy_async(self)
        else:
            QMessageBox.critical(self, "Rollback Failed", f"An error occurred during rollback:\n{msg}")
