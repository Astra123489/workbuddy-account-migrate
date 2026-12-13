"""Modern styling and theme definitions for WorkBuddy Migrate GUI."""

from pathlib import Path

MODERN_STYLE = """
/* Global Window and Base Font */
QWidget {
    font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Microsoft YaHei", sans-serif;
    font-size: 13px;
    color: #1e293b;
    background-color: #f8fafc;
}

/* Card Container */
QFrame.Card {
    background-color: #ffffff;
    border: 1px solid #e2e8f0;
    border-radius: 8px;
    padding: 12px;
}

/* Status Banners */
QFrame.BannerWarning {
    background-color: #fffbeb;
    border: 1px solid #fde68a;
    border-radius: 6px;
    padding: 10px;
}

QFrame.BannerDanger {
    background-color: #fef2f2;
    border: 1px solid #fecaca;
    border-radius: 6px;
    padding: 10px;
}

QFrame.BannerSuccess {
    background-color: #f0fdf4;
    border: 1px solid #bbf7d0;
    border-radius: 6px;
    padding: 10px;
}

QFrame.BannerInfo {
    background-color: #eff6ff;
    border: 1px solid #bfdbfe;
    border-radius: 6px;
    padding: 10px;
}

/* Tab Widget */
QTabWidget::pane {
    border: 1px solid #e2e8f0;
    border-radius: 8px;
    background: #ffffff;
    top: -1px;
}

QTabBar::tab {
    background: #e2e8f0;
    color: #475569;
    padding: 8px 18px;
    margin-right: 4px;
    border-top-left-radius: 6px;
    border-top-right-radius: 6px;
    font-weight: 500;
}

QTabBar::tab:selected {
    background: #ffffff;
    color: #0f172a;
    border: 1px solid #e2e8f0;
    border-bottom: 2px solid #2563eb;
    font-weight: 600;
}

QTabBar::tab:hover:!selected {
    background: #cbd5e1;
    color: #1e293b;
}

/* Buttons */
QPushButton {
    background-color: #ffffff;
    border: 1px solid #cbd5e1;
    border-radius: 6px;
    padding: 6px 14px;
    font-weight: 500;
    color: #334155;
}

QPushButton:hover {
    background-color: #f1f5f9;
    border-color: #94a3b8;
}

QPushButton:pressed {
    background-color: #e2e8f0;
}

QPushButton:disabled {
    background-color: #f8fafc;
    border-color: #e2e8f0;
    color: #94a3b8;
}

/* Primary Action Button */
QPushButton.PrimaryButton {
    background-color: #2563eb;
    border: 1px solid #1d4ed8;
    color: #ffffff;
    font-weight: 600;
}

QPushButton.PrimaryButton:hover {
    background-color: #1d4ed8;
}

QPushButton.PrimaryButton:pressed {
    background-color: #1e40af;
}

QPushButton.PrimaryButton:disabled {
    background-color: #93c5fd;
    border-color: #93c5fd;
    color: #ffffff;
}

/* Danger Button */
QPushButton.DangerButton {
    background-color: #ef4444;
    border: 1px solid #dc2626;
    color: #ffffff;
    font-weight: 600;
}

QPushButton.DangerButton:hover {
    background-color: #dc2626;
}

QPushButton.DangerButton:pressed {
    background-color: #b91c1c;
}

QPushButton.DangerButton:disabled {
    background-color: #fca5a5;
    border-color: #fca5a5;
    color: #ffffff;
}

/* Input Fields & Combos */
QLineEdit, QComboBox, QSpinBox {
    background-color: #ffffff;
    border: 1px solid #cbd5e1;
    border-radius: 6px;
    padding: 6px 10px;
    color: #0f172a;
}

QLineEdit:focus, QComboBox:focus, QSpinBox:focus {
    border-color: #2563eb;
}

QComboBox::drop-down {
    border: none;
    width: 20px;
}

/* Table Widget */
QTableWidget {
    background-color: #ffffff;
    border: 1px solid #e2e8f0;
    border-radius: 6px;
    gridline-color: #f1f5f9;
    selection-background-color: #e0e7ff;
    selection-color: #1e1b4b;
}

QTableWidget::item {
    padding: 6px 8px;
    border-bottom: 1px solid #f1f5f9;
}

QTableWidget::item:selected {
    background-color: #dbeafe;
    color: #1e3a8a;
}

QHeaderView::section {
    background-color: #f8fafc;
    color: #475569;
    padding: 8px;
    font-weight: 600;
    border: none;
    border-bottom: 2px solid #e2e8f0;
    border-right: 1px solid #f1f5f9;
}

/* Terminal / Log Viewer */
QPlainTextEdit.TerminalLog {
    background-color: #0f172a;
    color: #f8fafc;
    font-family: Consolas, "Cascadia Code", "Courier New", monospace;
    font-size: 12px;
    border: 1px solid #1e293b;
    border-radius: 6px;
    padding: 8px;
    line-height: 1.4;
}

/* Scrollbars */
QScrollBar:vertical {
    border: none;
    background: #f1f5f9;
    width: 8px;
    margin: 0px;
    border-radius: 4px;
}

QScrollBar::handle:vertical {
    background: #cbd5e1;
    min-height: 20px;
    border-radius: 4px;
}

QScrollBar::handle:vertical:hover {
    background: #94a3b8;
}

QScrollBar::add-line:vertical, QScrollBar::sub-line:vertical {
    height: 0px;
}
"""

# Spin-box steppers: the native buttons overflow the rounded input border and
# look out of place on Windows. Style them explicitly and use small chevrons.
_ASSETS_DIR = Path(__file__).resolve().parent / "assets"

MODERN_STYLE += f"""
QSpinBox {{
    padding-right: 24px;
}}

QSpinBox::up-button {{
    subcontrol-origin: border;
    subcontrol-position: top right;
    width: 20px;
    background-color: #f1f5f9;
    border-left: 1px solid #cbd5e1;
    border-bottom: 1px solid #e2e8f0;
    border-top-right-radius: 6px;
}}

QSpinBox::down-button {{
    subcontrol-origin: border;
    subcontrol-position: bottom right;
    width: 20px;
    background-color: #f1f5f9;
    border-left: 1px solid #cbd5e1;
    border-bottom-right-radius: 6px;
}}

QSpinBox::up-button:hover, QSpinBox::down-button:hover {{
    background-color: #e2e8f0;
}}

QSpinBox::up-button:pressed, QSpinBox::down-button:pressed {{
    background-color: #cbd5e1;
}}

QSpinBox::up-arrow {{
    image: url("{(_ASSETS_DIR / 'spin_up.png').as_posix()}");
    width: 8px;
    height: 5px;
}}

QSpinBox::down-arrow {{
    image: url("{(_ASSETS_DIR / 'spin_down.png').as_posix()}");
    width: 8px;
    height: 5px;
}}
"""
