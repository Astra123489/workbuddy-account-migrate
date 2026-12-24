"""Usage dashboard tab: approximate credit value, tokens, savings and heatmap."""

from __future__ import annotations

from datetime import date, datetime, timedelta
from typing import Dict, List, Optional, Tuple

from PySide6.QtCore import QPoint, QRectF, Qt, QTimer
from PySide6.QtGui import QColor, QFont, QPainter, QPen
from PySide6.QtWidgets import (
    QComboBox,
    QFrame,
    QHBoxLayout,
    QHeaderView,
    QLabel,
    QPushButton,
    QSizePolicy,
    QTableWidget,
    QTableWidgetItem,
    QToolTip,
    QVBoxLayout,
    QWidget,
)

from gui_app.utils.usage_stats import (
    CREDITS_PER_USD,
    LOG_SCAN_DAYS,
    PERIOD_LABELS,
    RATE_CACHED_PER_MILLION,
    RATE_INPUT_PER_MILLION,
    RATE_OUTPUT_PER_MILLION,
    UsageReport,
    UsageTotals,
    format_credits,
    format_tokens,
    format_tps,
    format_usd,
    live_speed,
    scan_usage,
)
from gui_app.worker import run_async

# Sequential blue scale matching the app's accent colour.
_HEATMAP_COLORS = (
    "#eef2f7",
    "#dbeafe",
    "#93c5fd",
    "#3b82f6",
    "#1d4ed8",
)


class HeatmapWidget(QWidget):
    """GitHub-style calendar heatmap of daily usage."""

    GAP = 3
    LEFT = 34
    TOP = 22
    WEEKS = 53
    MIN_STEP = 11.0
    MAX_STEP = 18.0

    def __init__(self, parent=None):
        super().__init__(parent)
        self._days: Dict[str, UsageTotals] = {}
        self._metric = "credits"
        self._today = date.today()
        self._thresholds: List[float] = []
        self._hover: Optional[Tuple[int, int]] = None
        self.setMouseTracking(True)
        self.setSizePolicy(QSizePolicy.Expanding, QSizePolicy.Fixed)
        self.setMinimumHeight(int(self.TOP + 7 * self.MAX_STEP + 6))
        self.setToolTip("")

    # ------------------------------------------------------------- data
    def set_data(
        self,
        days: Dict[str, UsageTotals],
        today: Optional[date] = None,
        metric: Optional[str] = None,
    ) -> None:
        self._days = days or {}
        self._today = today or date.today()
        if metric:
            self._metric = metric
        self._hover = None
        self._thresholds = self._compute_thresholds()
        self.update()

    def set_metric(self, metric: str) -> None:
        if metric not in ("credits", "tokens"):
            return
        self._metric = metric
        self._thresholds = self._compute_thresholds()
        self.update()

    def _value(self, totals: Optional[UsageTotals]) -> float:
        if totals is None:
            return 0.0
        if self._metric == "tokens":
            return float(totals.total_tokens)
        return float(totals.total_credits)

    def _compute_thresholds(self) -> List[float]:
        values = sorted(
            value for value in
            (self._value(totals) for totals in self._days.values())
            if value > 0
        )
        if not values:
            return []
        result = []
        for quantile in (0.20, 0.40, 0.65, 0.85):
            idx = int(round(quantile * (len(values) - 1)))
            result.append(values[max(0, min(len(values) - 1, idx))])
        return result

    def _level(self, value: float) -> int:
        if value <= 0:
            return 0
        level = 1
        for threshold in self._thresholds:
            if value > threshold:
                level += 1
            else:
                break
        return min(level, len(_HEATMAP_COLORS) - 1)

    # ---------------------------------------------------------- geometry
    def _start_date(self) -> date:
        last_monday = self._today - timedelta(days=self._today.weekday())
        return last_monday - timedelta(weeks=self.WEEKS - 1)

    def _metrics(self) -> Tuple[float, float, float]:
        """Return ``(grid_x, step, cell)`` for the current widget width.

        The cells grow with the window up to a cap so the calendar fills the
        card without becoming oversized on very wide displays.
        """
        available = max(0.0, float(self.width() - self.LEFT - 6))
        step = max(self.MIN_STEP, min(self.MAX_STEP, available / self.WEEKS))
        cell = max(5.0, step - self.GAP)
        return float(self.LEFT), step, cell

    def _cell_at(self, pos: QPoint) -> Optional[Tuple[int, int, date]]:
        grid_x, step, cell = self._metrics()
        col = int((pos.x() - grid_x) // step)
        row = int((pos.y() - self.TOP) // step)
        if not (0 <= col < self.WEEKS and 0 <= row < 7):
            return None
        if pos.x() < grid_x + col * step or pos.y() < self.TOP + row * step:
            return None
        if pos.x() > grid_x + col * step + cell or pos.y() > self.TOP + row * step + cell:
            return None
        day = self._start_date() + timedelta(weeks=col, days=row)
        if day > self._today:
            return None
        return col, row, day

    def _tooltip_for(self, day: date) -> str:
        totals = self._days.get(day.isoformat())
        if totals is None:
            return f"{day.strftime('%A, %B %d, %Y')}\nNo recorded usage"
        lines = [
            day.strftime("%A, %B %d, %Y"),
            f"Value: {format_credits(totals.total_credits)} credits "
            f"(paid {format_credits(totals.credits_used)}, "
            f"free estimate {format_credits(totals.free_value)})",
            f"Tokens: {format_tokens(totals.total_tokens)} "
            f"({format_tokens(totals.uncached_tokens)} new, "
            f"{format_tokens(totals.cached_tokens)} cached, "
            f"{format_tokens(totals.output_tokens)} output)",
            f"Saved: ~{format_usd(totals.saved_usd)} ({totals.calls:,} calls)",
        ]
        return "\n".join(lines)

    # ------------------------------------------------------------ events
    def mouseMoveEvent(self, event):
        hit = self._cell_at(event.position().toPoint())
        if hit is None:
            if self._hover is not None:
                self._hover = None
                self.update()
            super().mouseMoveEvent(event)
            return
        col, row, day = hit
        if self._hover != (col, row):
            self._hover = (col, row)
            text = self._tooltip_for(day)
            self.setToolTip(text)
            QToolTip.showText(event.globalPosition().toPoint(), text, self)
            self.update()
        super().mouseMoveEvent(event)

    def leaveEvent(self, event):
        if self._hover is not None:
            self._hover = None
            self.update()
        QToolTip.hideText()
        super().leaveEvent(event)

    def paintEvent(self, event):
        painter = QPainter(self)
        painter.setRenderHint(QPainter.Antialiasing, True)
        painter.setRenderHint(QPainter.TextAntialiasing, True)

        if not self._days:
            painter.setPen(QColor("#64748b"))
            font = QFont("Segoe UI", 10)
            painter.setFont(font)
            painter.drawText(
                self.rect(),
                Qt.AlignCenter,
                "No transcript data found yet. Usage appears after your next chat.",
            )
            painter.end()
            return

        start = self._start_date()
        grid_x, step, cell = self._metrics()

        # Month labels along the top.
        label_font = QFont("Segoe UI", 8)
        painter.setFont(label_font)
        painter.setPen(QColor("#64748b"))
        last_label_x = -100
        previous_month = None
        for col in range(self.WEEKS):
            monday = start + timedelta(weeks=col)
            if monday.month != previous_month:
                x = grid_x + col * step
                if x - last_label_x >= 32:
                    painter.drawText(int(x), self.TOP - 8, monday.strftime("%b"))
                    last_label_x = x
                previous_month = monday.month
            elif col == 0:
                previous_month = monday.month

        # Weekday labels on the left.
        for row, label in ((0, "Mon"), (2, "Wed"), (4, "Fri")):
            y = self.TOP + row * step + cell - 1
            painter.drawText(4, int(y), label)

        # Cells.
        painter.setPen(Qt.NoPen)
        for col in range(self.WEEKS):
            monday = start + timedelta(weeks=col)
            for row in range(7):
                day = monday + timedelta(days=row)
                if day > self._today:
                    continue
                totals = self._days.get(day.isoformat())
                value = self._value(totals)
                level = self._level(value)
                x = grid_x + col * step
                y = self.TOP + row * step
                rect = QRectF(x, y, cell, cell)
                painter.setBrush(QColor(_HEATMAP_COLORS[level]))
                painter.drawRoundedRect(rect, 2.5, 2.5)
                if self._hover == (col, row):
                    painter.setBrush(Qt.NoBrush)
                    painter.setPen(QPen(QColor("#0f172a"), 1.4))
                    painter.drawRoundedRect(rect.adjusted(-1, -1, 1, 1), 3.0, 3.0)
                    painter.setPen(Qt.NoPen)

        painter.end()


class StatCard(QFrame):
    """One period summary card (Today / Last 7 days / Last 30 days / Lifetime)."""

    def __init__(self, title: str, parent=None):
        super().__init__(parent)
        self.setProperty("class", "Card")
        self.setMinimumHeight(108)
        layout = QVBoxLayout(self)
        layout.setContentsMargins(12, 8, 12, 8)
        layout.setSpacing(1)

        title_lbl = QLabel(
            f"<span style='color:#64748b; font-size:11px; font-weight:600;'>"
            f"{title.upper()}</span>"
        )
        title_lbl.setTextFormat(Qt.RichText)
        layout.addWidget(title_lbl)

        self.value_lbl = QLabel("-")
        self.value_lbl.setTextFormat(Qt.RichText)
        self.value_lbl.setSizePolicy(QSizePolicy.Ignored, QSizePolicy.Preferred)
        self.value_lbl.setToolTip(
            "Approximate total credit value: paid credits actually recorded "
            "plus the estimated value of free model calls."
        )
        layout.addWidget(self.value_lbl)

        self.saved_lbl = QLabel("-")
        self.saved_lbl.setTextFormat(Qt.RichText)
        self.saved_lbl.setSizePolicy(QSizePolicy.Ignored, QSizePolicy.Preferred)
        layout.addWidget(self.saved_lbl)

        self.tokens_lbl = QLabel("-")
        self.tokens_lbl.setTextFormat(Qt.RichText)
        self.tokens_lbl.setSizePolicy(QSizePolicy.Ignored, QSizePolicy.Preferred)
        layout.addWidget(self.tokens_lbl)

        self.detail_lbl = QLabel("-")
        self.detail_lbl.setTextFormat(Qt.RichText)
        self.detail_lbl.setWordWrap(True)
        self.detail_lbl.setSizePolicy(QSizePolicy.Ignored, QSizePolicy.Preferred)
        layout.addWidget(self.detail_lbl)

        self.setToolTip(
            "Approximate total credit value = recorded paid credits + estimated\n"
            "value of free calls (DeepSeek Flash token rates).\n"
            f"Saved converts the free estimate at {CREDITS_PER_USD:g} credits = $1."
        )

    def set_totals(self, totals: UsageTotals) -> None:
        self.value_lbl.setText(
            "<span style='font-size: 21px; font-weight: 700; color: #0f172a;'>"
            f"{format_credits(totals.total_credits)} credits</span>"
        )
        self.saved_lbl.setText(
            "<span style='font-size: 14px; font-weight: 600; color: #16a34a;'>"
            f"Saved ~{format_usd(totals.saved_usd)}</span>"
        )
        self.tokens_lbl.setText(
            "<span style='font-size: 12px; color: #334155;'>"
            f"{format_tokens(totals.total_tokens)} tokens</span>"
        )
        self.detail_lbl.setText(
            "<span style='font-size: 11px; color: #64748b;'>"
            f"Paid {format_credits(totals.credits_used)} cr · "
            f"Free value {format_credits(totals.free_value)} cr · "
            f"{totals.calls:,} calls</span>"
        )


class DashboardTab(QWidget):
    """Dashboard showing approximate credit/token usage and lifetime savings."""

    def __init__(self, parent=None):
        super().__init__(parent)
        self._report: Optional[UsageReport] = None
        self._loaded = False
        self._busy = False
        self._closing = False
        self._cards: Dict[str, StatCard] = {}
        self._init_ui()
        self._live_timer = QTimer(self)
        self._live_timer.setInterval(2000)
        self._live_timer.timeout.connect(self._refresh_live_speed)

    # ------------------------------------------------------------------ UI
    def _init_ui(self) -> None:
        layout = QVBoxLayout(self)
        layout.setContentsMargins(8, 8, 8, 8)
        layout.setSpacing(6)

        # Header / refresh card.
        header_card = QFrame()
        header_card.setProperty("class", "Card")
        header_layout = QHBoxLayout(header_card)
        header_layout.setContentsMargins(12, 8, 12, 8)
        header_layout.setSpacing(10)

        title_box = QVBoxLayout()
        title_box.setSpacing(1)
        title_lbl = QLabel(
            "<span style='font-size: 15px; font-weight: 700; color: #0f172a;'>"
            "📊 Usage Dashboard</span>"
        )
        title_lbl.setTextFormat(Qt.RichText)
        self.lbl_subtitle = QLabel(
            "<span style='color: #64748b; font-size: 12px;'>"
            "Approximate credits, tokens and savings from local transcripts</span>"
        )
        self.lbl_subtitle.setTextFormat(Qt.RichText)
        self.lbl_subtitle.setWordWrap(True)
        title_box.addWidget(title_lbl)
        title_box.addWidget(self.lbl_subtitle)
        header_layout.addLayout(title_box, 1)

        self.lbl_status = QLabel("Not loaded yet.")
        self.lbl_status.setAlignment(Qt.AlignRight | Qt.AlignVCenter)
        self.lbl_status.setStyleSheet("color: #64748b; font-size: 11px;")
        self.lbl_status.setSizePolicy(QSizePolicy.Ignored, QSizePolicy.Preferred)
        header_layout.addWidget(self.lbl_status)

        self.btn_refresh = QPushButton("🔄 Refresh Usage")
        self.btn_refresh.setToolTip(
            "Rescan local WorkBuddy transcripts for the latest usage and savings."
        )
        self.btn_refresh.clicked.connect(self.refresh_usage)
        header_layout.addWidget(self.btn_refresh)
        layout.addWidget(header_card)

        # Period stat cards.
        cards_row = QHBoxLayout()
        cards_row.setSpacing(8)
        for key, label in PERIOD_LABELS:
            card = StatCard(label)
            self._cards[key] = card
            cards_row.addWidget(card, 1)
        layout.addLayout(cards_row)

        # Live token-speed card (refreshed every 2 seconds while visible).
        live_card = QFrame()
        live_card.setProperty("class", "Card")
        live_layout = QHBoxLayout(live_card)
        live_layout.setContentsMargins(12, 7, 12, 7)
        live_layout.setSpacing(10)
        live_text = QVBoxLayout()
        live_text.setSpacing(1)
        live_text.addWidget(QLabel(
            "<span style='font-size: 13px; font-weight: 600; color: #0f172a;'>"
            "Live Token Speed</span>"
        ))
        self.lbl_live_detail = QLabel(
            "Waiting for a local model call. Latest completed call from client logs."
        )
        self.lbl_live_detail.setWordWrap(True)
        self.lbl_live_detail.setStyleSheet("color: #64748b; font-size: 11px;")
        live_text.addWidget(self.lbl_live_detail)
        live_layout.addLayout(live_text, 1)
        self.lbl_live_speed = QLabel("n/a")
        self.lbl_live_speed.setAlignment(Qt.AlignRight | Qt.AlignVCenter)
        self.lbl_live_speed.setStyleSheet(
            "color: #64748b; font-size: 18px; font-weight: 700;"
        )
        live_layout.addWidget(self.lbl_live_speed)
        layout.addWidget(live_card)

        # Heatmap card.
        heat_card = QFrame()
        heat_card.setProperty("class", "Card")
        heat_layout = QVBoxLayout(heat_card)
        heat_layout.setContentsMargins(12, 6, 12, 6)
        heat_layout.setSpacing(2)
        heat_header = QHBoxLayout()
        heat_header.addWidget(QLabel(
            "<span style='font-size: 13px; font-weight: 600; color: #0f172a;'>"
            "Daily Activity</span>"
            " <span style='color:#64748b; font-size:11px;'>· last 12 months</span>"
        ))
        heat_header.addStretch()
        heat_header.addWidget(QLabel(
            "<span style='color:#64748b; font-size:11px;'>"
            "Less "
            "<span style='color:#eef2f7; font-size:15px;'>■</span>"
            "<span style='color:#dbeafe; font-size:15px;'>■</span>"
            "<span style='color:#93c5fd; font-size:15px;'>■</span>"
            "<span style='color:#3b82f6; font-size:15px;'>■</span>"
            "<span style='color:#1d4ed8; font-size:15px;'>■</span>"
            " More</span>"
        ))
        heat_header.addWidget(QLabel(
            "<span style='color:#64748b; font-size:11px;'>  Metric:</span>"
        ))
        self.cmb_metric = QComboBox()
        self.cmb_metric.addItem("Credits (estimated value)", "credits")
        self.cmb_metric.addItem("Tokens", "tokens")
        self.cmb_metric.setMinimumWidth(170)
        self.cmb_metric.currentIndexChanged.connect(self._on_metric_changed)
        heat_header.addWidget(self.cmb_metric)
        heat_layout.addLayout(heat_header)
        self.heatmap = HeatmapWidget()
        heat_layout.addWidget(self.heatmap)
        layout.addWidget(heat_card)

        # Project breakdown.
        project_card = QFrame()
        project_card.setProperty("class", "Card")
        project_layout = QVBoxLayout(project_card)
        project_layout.setContentsMargins(10, 8, 10, 8)
        project_layout.setSpacing(4)
        project_layout.addWidget(QLabel(
            "<span style='font-size: 13px; font-weight: 600; color: #0f172a;'>"
            "Usage by Project</span>"
        ))
        self.tbl_projects = self._make_table(
            ["Project", "Calls", "Tokens", "Credits", "Saved"]
        )
        self.tbl_projects.setMinimumHeight(96)
        project_layout.addWidget(self.tbl_projects)
        layout.addWidget(project_card)

        # Bottom tables.
        tables_row = QHBoxLayout()
        tables_row.setSpacing(8)

        model_card = QFrame()
        model_card.setProperty("class", "Card")
        model_layout = QVBoxLayout(model_card)
        model_layout.setContentsMargins(10, 8, 10, 8)
        model_layout.setSpacing(4)
        model_layout.addWidget(QLabel(
            "<span style='font-size: 13px; font-weight: 600; color: #0f172a;'>"
            "Usage by Model</span>"
        ))
        self.tbl_models = self._make_table(
            ["Model", "Calls", "Tokens", "Tok/s", "Paid (cr)", "Free (est.)", "Saved"]
        )
        model_layout.addWidget(self.tbl_models)
        tables_row.addWidget(model_card, 1)

        daily_card = QFrame()
        daily_card.setProperty("class", "Card")
        daily_layout = QVBoxLayout(daily_card)
        daily_layout.setContentsMargins(10, 8, 10, 8)
        daily_layout.setSpacing(4)
        daily_layout.addWidget(QLabel(
            "<span style='font-size: 13px; font-weight: 600; color: #0f172a;'>"
            "Recent Days</span>"
        ))
        self.tbl_days = self._make_table(
            ["Date", "Calls", "Tokens", "Credits", "Saved"]
        )
        daily_layout.addWidget(self.tbl_days)
        tables_row.addWidget(daily_card, 1)

        layout.addLayout(tables_row, 1)

        self.lbl_note = QLabel(
            "Approximate estimates: paid credits are recorded from usage; free "
            "calls are valued at DeepSeek Flash rates "
            f"({RATE_INPUT_PER_MILLION:g} credits / 1M new input, "
            f"{RATE_CACHED_PER_MILLION:g} / 1M cached, "
            f"{RATE_OUTPUT_PER_MILLION:g} / 1M output); "
            f"{CREDITS_PER_USD:g} credits ~= $1. Token speed comes from the "
            f"last {LOG_SCAN_DAYS} days of local client logs (output tokens / "
            "duration). Transcripts and logs are read-only; copied sessions are "
            "counted once."
        )
        self.lbl_note.setWordWrap(True)
        self.lbl_note.setStyleSheet("color: #64748b; font-size: 11px; padding: 0 2px;")
        layout.addWidget(self.lbl_note)

    @staticmethod
    def _make_table(headers: List[str]) -> QTableWidget:
        table = QTableWidget()
        table.setColumnCount(len(headers))
        table.setHorizontalHeaderLabels(headers)
        table.horizontalHeader().setSectionResizeMode(0, QHeaderView.Stretch)
        for col in range(1, len(headers)):
            table.horizontalHeader().setSectionResizeMode(
                col, QHeaderView.ResizeToContents
            )
        table.verticalHeader().setVisible(False)
        table.setAlternatingRowColors(True)
        table.setEditTriggers(QTableWidget.NoEditTriggers)
        table.setSelectionBehavior(QTableWidget.SelectRows)
        table.setShowGrid(False)
        table.setMinimumHeight(118)
        return table

    # ------------------------------------------------------------ lifecycle
    def showEvent(self, event):
        super().showEvent(event)
        self._live_timer.start()
        self._refresh_live_speed()
        # Refresh on every visit: unchanged transcripts are answered from the
        # on-disk cache in well under a second, while new calls are picked up.
        if not self._busy:
            QTimer.singleShot(0, self.refresh_usage)

    def hideEvent(self, event):
        self._live_timer.stop()
        super().hideEvent(event)

    def _refresh_live_speed(self) -> None:
        if self._closing:
            return
        try:
            live = live_speed()
        except Exception:
            live = None
        if live is None:
            self.lbl_live_speed.setText("n/a")
            self.lbl_live_speed.setStyleSheet(
                "color: #64748b; font-size: 18px; font-weight: 700;"
            )
            self.lbl_live_detail.setText(
                "No recent token-speed sample yet. Run a WorkBuddy model call."
            )
            return
        self.lbl_live_speed.setText(f"{format_tps(live.tokens_per_sec)} tok/s")
        color = "#16a34a" if live.active else "#64748b"
        self.lbl_live_speed.setStyleSheet(
            f"color: {color}; font-size: 18px; font-weight: 700;"
        )
        status = (
            f"Live ? {live.age_secs}s ago"
            if live.active
            else f"Idle ? last call {live.age_secs}s ago"
        )
        self.lbl_live_detail.setText(
            f"{live.model} ? {status} ? {live.output_tokens:,} output tokens "
            f"in {live.duration_ms / 1000.0:.1f}s ? TTFT {live.ttft_ms} ms ? "
            f"after first token {format_tps(live.generation_tokens_per_sec)} tok/s"
        )

    # -------------------------------------------------------------- actions
    def refresh_usage(self) -> None:
        """Rescan transcripts on a worker thread and redraw the dashboard."""
        if self._busy:
            return
        self._busy = True
        self.btn_refresh.setEnabled(False)
        self.btn_refresh.setText("⏳ Scanning...")
        if self._report is None:
            self.lbl_status.setText("Scanning local transcripts...")
        else:
            self.lbl_status.setText("Refreshing usage from local transcripts...")
        run_async(
            scan_usage,
            on_success=self._on_loaded,
            on_error=self._on_error,
        )

    def _set_busy(self, busy: bool) -> None:
        self._busy = busy
        self.btn_refresh.setEnabled(not busy)
        self.btn_refresh.setText(
            "⏳ Scanning..." if busy else "🔄 Refresh Usage"
        )

    def _on_loaded(self, report: UsageReport) -> None:
        if self._closing:
            return
        self._report = report
        self._loaded = True
        self._set_busy(False)
        self._render(report)

    def _on_error(self, message: str) -> None:
        if self._closing:
            return
        self._set_busy(False)
        self.lbl_status.setText(f"Could not scan transcripts: {message}")
        self.lbl_status.setStyleSheet("color: #dc2626; font-size: 11px;")

    def _on_metric_changed(self, _index: int) -> None:
        metric = self.cmb_metric.currentData() or "credits"
        self.heatmap.set_metric(metric)

    # -------------------------------------------------------------- render
    def _render(self, report: UsageReport) -> None:
        now = datetime.now()
        self.lbl_status.setStyleSheet("color: #64748b; font-size: 11px;")
        if report.roots:
            suffix = " · cached" if report.from_cache else ""
            self.lbl_status.setText(
                f"Updated {now.strftime('%H:%M:%S')} · "
                f"{report.files_scanned} files · "
                f"{len(report.days)} days{suffix}"
            )
            self.lbl_status.setToolTip(
                "Transcript roots scanned:\n"
                + "\n".join(report.roots)
                + (
                    "\n\nMissing roots:\n" + "\n".join(report.missing_roots)
                    if report.missing_roots
                    else ""
                )
                + f"\n\nCache: {'reused' if report.from_cache else 'refreshed'}"
            )
        else:
            self.lbl_status.setText("No transcript folder found yet")
            self.lbl_status.setToolTip(
                "Checked:\n" + "\n".join(report.missing_roots)
                if report.missing_roots
                else "No WorkBuddy transcript folder was found."
            )

        periods = report.period_totals()
        for key, _label in PERIOD_LABELS:
            self._cards[key].set_totals(periods[key])

        metric = self.cmb_metric.currentData() or "credits"
        self.heatmap.set_data(report.days, today=date.today(), metric=metric)

        self._refresh_live_speed()
        self._fill_models_table(report)
        self._fill_projects_table(report)
        self._fill_days_table(report, date.today())

    def _fill_models_table(self, report: UsageReport) -> None:
        rows = report.model_rows()
        self.tbl_models.setRowCount(len(rows))
        for row_idx, row in enumerate(rows):
            model = str(row["model"])
            totals: UsageTotals = row["totals"]
            speed = report.speeds.get(model)
            if speed is not None and speed.calls > 0:
                speed_text = f"{format_tps(speed.tokens_per_sec)} tok/s"
                speed_tip = (
                    f"\nAvg speed: {format_tps(speed.tokens_per_sec)} tok/s "
                    f"end-to-end ? {format_tps(speed.generation_tokens_per_sec)} "
                    f"tok/s after first token\nAvg TTFT: {speed.avg_ttft_ms:.0f} ms "
                    f"? {speed.calls:,} timed call(s)"
                )
            else:
                speed_text = "n/a"
                speed_tip = "\nAvg speed: no timed client-log samples yet"
            tip = (
                f"{model}\n"
                f"Tokens: {totals.total_tokens:,} "
                f"({totals.uncached_tokens:,} new, "
                f"{totals.cached_tokens:,} cached, "
                f"{totals.output_tokens:,} output)\n"
                f"Paid credits: {format_credits(totals.credits_used)}\n"
                f"Estimated free value: {format_credits(totals.free_value)}"
                f"{speed_tip}"
            )
            items = [
                QTableWidgetItem(model),
                self._number_item(f"{totals.calls:,}"),
                self._number_item(format_tokens(totals.total_tokens)),
                self._number_item(speed_text),
                self._number_item(format_credits(totals.credits_used)),
                self._number_item(format_credits(totals.free_value)),
                self._saved_item(format_usd(totals.saved_usd)),
            ]
            for col, item in enumerate(items):
                item.setToolTip(tip)
                self.tbl_models.setItem(row_idx, col, item)

    def _fill_projects_table(self, report: UsageReport) -> None:
        rows = report.project_rows()
        self.tbl_projects.setRowCount(len(rows))
        for row_idx, row in enumerate(rows):
            project = str(row["project"])
            label = str(row["label"])
            totals: UsageTotals = row["totals"]
            tip = (
                f"{project}\n"
                f"Tokens: {totals.total_tokens:,} "
                f"({totals.uncached_tokens:,} new, "
                f"{totals.cached_tokens:,} cached, "
                f"{totals.output_tokens:,} output)\n"
                f"Paid credits: {format_credits(totals.credits_used)}\n"
                f"Estimated free value: {format_credits(totals.free_value)}\n"
                f"Total credits: {format_credits(totals.total_credits)}"
            )
            items = [
                QTableWidgetItem(label),
                self._number_item(f"{totals.calls:,}"),
                self._number_item(format_tokens(totals.total_tokens)),
                self._number_item(format_credits(totals.total_credits)),
                self._saved_item(format_usd(totals.saved_usd)),
            ]
            for col, item in enumerate(items):
                item.setToolTip(tip)
                self.tbl_projects.setItem(row_idx, col, item)

    def _fill_days_table(self, report: UsageReport, today: date) -> None:
        rows = []
        start = today - timedelta(days=13)
        for key, totals in report.days.items():
            try:
                day = date.fromisoformat(key)
            except ValueError:
                continue
            if start <= day <= today:
                rows.append((day, totals))
        rows.sort(key=lambda item: item[0], reverse=True)
        rows = rows[:14]

        self.tbl_days.setRowCount(len(rows))
        for row_idx, (day, totals) in enumerate(rows):
            tip = (
                f"{day.isoformat()}\n"
                f"Paid credits: {format_credits(totals.credits_used)}\n"
                f"Estimated free value: {format_credits(totals.free_value)}\n"
                f"Tokens: {totals.total_tokens:,} "
                f"({totals.uncached_tokens:,} new, "
                f"{totals.cached_tokens:,} cached, "
                f"{totals.output_tokens:,} output)\n"
                f"Calls: {totals.calls:,}"
            )
            items = [
                QTableWidgetItem(day.strftime("%Y-%m-%d")),
                self._number_item(f"{totals.calls:,}"),
                self._number_item(format_tokens(totals.total_tokens)),
                self._number_item(format_credits(totals.total_credits)),
                self._saved_item(format_usd(totals.saved_usd)),
            ]
            for col, item in enumerate(items):
                item.setToolTip(tip)
                self.tbl_days.setItem(row_idx, col, item)

    @staticmethod
    def _number_item(text: str) -> QTableWidgetItem:
        item = QTableWidgetItem(text)
        item.setTextAlignment(Qt.AlignRight | Qt.AlignVCenter)
        return item

    @staticmethod
    def _saved_item(text: str) -> QTableWidgetItem:
        item = QTableWidgetItem(f"~{text}")
        item.setTextAlignment(Qt.AlignRight | Qt.AlignVCenter)
        item.setForeground(QColor("#16a34a"))
        return item

    # -------------------------------------------------------------- cleanup
    def on_app_close(self) -> None:
        # Background scans are daemon threads; ignore any late callback once
        # the main window is closing so it cannot touch destroyed widgets.
        self._closing = True
        self._live_timer.stop()
