"""Tasks & Todos Tab: Browse historical tasks and restore them into sessions."""

from PySide6.QtWidgets import (
    QWidget, QVBoxLayout, QHBoxLayout, QLabel, QPushButton,
    QTableWidget, QTableWidgetItem, QHeaderView, QComboBox,
    QMessageBox, QFrame, QSplitter, QPlainTextEdit
)
from PySide6.QtCore import Qt
from gui_app.utils.bridge import Bridge
from gui_app.worker import TaskWorker, run_async


class TasksTab(QWidget):
    """Tab 3: Historical tasks and todos recovery management."""

    def __init__(self, parent=None):
        super().__init__(parent)
        self.tasks_list = []
        self.worker = None
        self._refresh_generation = 0
        self._init_ui()
        self.refresh_tasks()

    def _init_ui(self):
        main_layout = QVBoxLayout(self)
        main_layout.setContentsMargins(12, 12, 12, 12)
        main_layout.setSpacing(10)

        # Top Bar
        top_card = QFrame()
        top_card.setProperty("class", "Card")
        top_layout = QHBoxLayout(top_card)
        top_layout.setContentsMargins(10, 8, 10, 8)

        top_layout.addWidget(QLabel("<b>Edition:</b>"))
        self.combo_edition = QComboBox()
        self.combo_edition.addItem("International (~/.workbuddy-ai)", "intl")
        self.combo_edition.addItem("Domestic (~/.workbuddy)", "domestic")
        self.combo_edition.currentIndexChanged.connect(self.refresh_tasks)
        top_layout.addWidget(self.combo_edition)

        top_layout.addStretch()
        self.btn_refresh = QPushButton("🔍 Refresh Tasks")
        self.btn_refresh.clicked.connect(self.refresh_tasks)
        top_layout.addWidget(self.btn_refresh)
        main_layout.addWidget(top_card)

        # Main Splitter
        splitter = QSplitter(Qt.Vertical)

        # Upper Container: Table + Action Card
        upper_widget = QWidget()
        upper_layout = QVBoxLayout(upper_widget)
        upper_layout.setContentsMargins(0, 0, 0, 0)
        upper_layout.setSpacing(8)

        self.table = QTableWidget()
        self.table.setColumnCount(4)
        self.table.setHorizontalHeaderLabels(["Associated Session Title", "Type", "Tasks Count", "Session ID"])
        self.table.horizontalHeader().setSectionResizeMode(0, QHeaderView.Stretch)
        self.table.horizontalHeader().setSectionResizeMode(1, QHeaderView.ResizeToContents)
        self.table.horizontalHeader().setSectionResizeMode(2, QHeaderView.ResizeToContents)
        self.table.horizontalHeader().setSectionResizeMode(3, QHeaderView.ResizeToContents)
        self.table.setSelectionBehavior(QTableWidget.SelectRows)
        self.table.setAlternatingRowColors(True)
        upper_layout.addWidget(self.table)

        action_card = QFrame()
        action_card.setProperty("class", "Card")
        action_layout = QHBoxLayout(action_card)
        action_layout.setContentsMargins(10, 8, 10, 8)

        action_layout.addWidget(QLabel("<b>Restore Tasks:</b> Inject selected tasks into current or target session"))
        action_layout.addStretch()

        self.btn_restore = QPushButton("📋 Restore Selected Tasks to Current Session")
        self.btn_restore.setProperty("class", "PrimaryButton")
        self.btn_restore.clicked.connect(self._on_restore)
        action_layout.addWidget(self.btn_restore)

        upper_layout.addWidget(action_card)
        splitter.addWidget(upper_widget)

        # Lower Container: Log Viewer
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

    def refresh_tasks(self):
        edition = self.combo_edition.currentData()
        self._refresh_generation += 1
        generation = self._refresh_generation
        run_async(
            Bridge.get_tasks,
            edition,
            on_success=lambda tasks: self._on_tasks_ready(tasks, edition, generation),
        )

    def _on_tasks_ready(self, tasks, edition, generation):
        if generation != self._refresh_generation:
            return
        self.tasks_list = tasks
        self.table.setRowCount(len(self.tasks_list))

        for idx, item in enumerate(self.tasks_list):
            title_item = QTableWidgetItem(item["session_title"])
            type_item = QTableWidgetItem(item["type"])
            type_item.setTextAlignment(Qt.AlignCenter)
            count_item = QTableWidgetItem(str(item["count"]))
            count_item.setTextAlignment(Qt.AlignCenter)
            sid_item = QTableWidgetItem(item["session_id"])

            title_item.setData(Qt.UserRole, item)

            self.table.setItem(idx, 0, title_item)
            self.table.setItem(idx, 1, type_item)
            self.table.setItem(idx, 2, count_item)
            self.table.setItem(idx, 3, sid_item)

        self.log(f"Discovered {len(self.tasks_list)} task records ({edition})")

    def log(self, text: str):
        self.log_viewer.appendPlainText(text)
        self.log_viewer.verticalScrollBar().setValue(self.log_viewer.verticalScrollBar().maximum())

    def _on_restore(self):
        row = self.table.currentRow()
        if row < 0:
            QMessageBox.warning(self, "Select Record", "Please select a task record in the table first!")
            return

        item = self.table.item(row, 0).data(Qt.UserRole)
        sid = item["session_id"]
        edition = self.combo_edition.currentData()

        reply = QMessageBox.question(
            self,
            "Confirm Tasks Restore",
            f"Are you sure you want to restore tasks for this session?\n\n"
            f"• Title: {item['session_title']}\n"
            f"• Session ID: {sid}\n"
            f"• Task Type: {item['type']} ({item['count']} task items)",
            QMessageBox.Yes | QMessageBox.No,
            QMessageBox.No,
        )
        if reply != QMessageBox.Yes:
            return

        self.btn_restore.setEnabled(False)
        self.worker = TaskWorker(
            Bridge.run_restore_tasks,
            {
                "edition": edition,
                "target_session_id": sid,
            },
            parent=self,
        )
        self.worker.log_signal.connect(self.log)
        # Connect to the bound method directly: a bare lambda has no QObject
        # receiver, so Qt would run it on the worker thread and corrupt widgets.
        self.worker.finished_signal.connect(self._on_finished)
        self.worker.start()

    def _on_finished(self, ok: bool, msg: str):
        self.btn_restore.setEnabled(True)
        if ok:
            QMessageBox.information(self, "Restore Complete", "Tasks restoration completed successfully!")
        else:
            QMessageBox.critical(self, "Restore Failed", f"Failed to restore tasks:\n{msg}")
