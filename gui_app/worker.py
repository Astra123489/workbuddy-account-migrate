"""Background workers for PySide6 GUI.
Keeps the GUI completely responsive during long operations and streams logs in real-time.

Threading model
---------------
Backend calls run on plain Python daemon threads. Their results are handed back
to the GUI thread through one long-lived ``_GuiDispatcher`` object that lives in
the GUI thread: emitting its signal from a worker thread is a queued connection,
so the callback is executed by the GUI event loop.

This is deliberately *not* done with a per-call ``QObject`` relay: a relay that
deletes itself while one of its own slots is still on the stack (for example
because the callback opened a modal dialog with a nested event loop) can be
destroyed underneath Qt and crash the process.
"""

import sys
import threading
from typing import Any, Callable, Dict, Optional

from PySide6.QtCore import QObject, Signal, Slot, QThread, QCoreApplication


class TaskWorker(QThread):
    """Generic QThread worker to execute backend tasks without blocking the UI."""

    log_signal = Signal(str)
    finished_signal = Signal(bool, str)

    def __init__(self, task_fn: Callable[..., bool], kwargs: Dict[str, Any], parent=None):
        super().__init__(parent)
        self.task_fn = task_fn
        self.kwargs = kwargs

    def run(self):
        try:
            # Wire log callback to emit log_signal
            self.kwargs["log_cb"] = self._on_log
            success = self.task_fn(**self.kwargs)
            if success:
                self.finished_signal.emit(True, "Operation completed successfully.")
            else:
                self.finished_signal.emit(False, "Operation did not complete successfully; check the log.")
        except Exception as e:
            self.log_signal.emit(f"❌ Runtime error: {e}")
            self.finished_signal.emit(False, str(e))

    def _on_log(self, text: str):
        self.log_signal.emit(text)


class _GuiDispatcher(QObject):
    """Single object that owns the GUI thread and runs posted callables.

    It is created on the GUI thread and never deleted during normal operation,
    so queued deliveries can never race with its destruction.
    """

    _dispatch = Signal(object)

    def __init__(self):
        super().__init__()
        # Auto connection: emit from a worker thread -> queued to the GUI thread.
        self._dispatch.connect(self._invoke)

    @Slot(object)
    def _invoke(self, fn):
        try:
            fn()
        except Exception as e:  # noqa: BLE001 - never let a UI callback crash Qt
            print(f"[run_async] UI callback failed: {e!r}", file=sys.stderr)


_DISPATCHER: Optional[_GuiDispatcher] = None


def _dispatcher() -> _GuiDispatcher:
    global _DISPATCHER
    if _DISPATCHER is None:
        _DISPATCHER = _GuiDispatcher()
    # Safety net: the dispatcher must live in the GUI thread so queued
    # deliveries reach the event loop that owns the widgets.
    app = QCoreApplication.instance()
    if app is not None and _DISPATCHER.thread() is not app.thread():
        _DISPATCHER.moveToThread(app.thread())
    return _DISPATCHER


def run_async(
    fn: Callable[..., Any],
    *args: Any,
    on_success: Optional[Callable[[Any], None]] = None,
    on_error: Optional[Callable[[str], None]] = None,
    **kwargs: Any,
) -> threading.Thread:
    """Run ``fn(*args, **kwargs)`` on a background thread.

    ``on_success(result)`` / ``on_error(message)`` are always invoked on the
    GUI thread, so they may safely update widgets.
    """
    dispatcher = _dispatcher()

    def _work():
        try:
            result = fn(*args, **kwargs)
        except Exception as e:  # noqa: BLE001 - surface any backend error in the UI
            # Bind the message now: Python clears the ``as e`` variable when the
            # except block ends, so a deferred lambda must not close over it.
            message = str(e)
            if on_error is not None:
                dispatcher._dispatch.emit(lambda: on_error(message))
            else:
                print(f"[run_async] background task failed: {message}", file=sys.stderr)
            return

        if on_success is not None:
            dispatcher._dispatch.emit(lambda: on_success(result))

    thread = threading.Thread(target=_work, daemon=True)
    thread.start()
    return thread


def restart_workbuddy_async(parent=None, title: str = "Restart WorkBuddy") -> threading.Thread:
    """Restart WorkBuddy in the background and show the result on the GUI thread."""
    from PySide6.QtWidgets import QMessageBox
    from gui_app.utils.process_helper import restart_workbuddy

    def _report(result):
        ok, msg = result
        if ok:
            QMessageBox.information(parent, title, msg)
        else:
            QMessageBox.warning(parent, title, msg)

    return run_async(restart_workbuddy, on_success=_report)
