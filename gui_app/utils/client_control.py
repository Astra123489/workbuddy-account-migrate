"""Drive the running WorkBuddy client after an account switch.

Two capabilities are needed after the router restarts the client:

* reopen the exact conversation the user was in, and
* optionally send a "continue" message so an interrupted task resumes.

Both use mechanisms the client itself supports:

* ``workbuddy://chat/<sessionId>`` is the deep link the tray and task
  notifications use to open a conversation.  Passing it as a command line
  argument works both for a cold start and, via the single-instance hand-off,
  for a running client.
* ``WORKBUDDY_REMOTE_DEBUGGING_PORT`` makes Electron expose the Chrome
  DevTools Protocol on localhost.  The renderer publishes a small prefill
  channel (``globalThis.__taskDeeplinkPrefillIntent$``) that the app itself
  uses to fill the composer, so we do not have to fake keystrokes.
"""

from __future__ import annotations

import json
import time
from typing import Any, Callable, Dict, Optional, Tuple
from urllib.parse import quote

from gui_app.utils import cdp

# A high, rarely used port on the loopback interface.
DEFAULT_DEBUG_PORT = 9333

CONTINUE_PROMPT = (
    "Continue from where you left off. The previous attempt was interrupted by "
    "a usage limit, so please resume the task at the point where it stopped and "
    "do not repeat work that was already completed."
)


def chat_deep_link(session_id: str) -> str:
    """Return the client deep link that opens one conversation."""
    return f"workbuddy://chat/{quote(session_id, safe='')}"


def debug_env(port: int = DEFAULT_DEBUG_PORT) -> Dict[str, str]:
    """Environment variables that enable the debugging endpoint."""
    return {"WORKBUDDY_REMOTE_DEBUGGING_PORT": str(int(port))}


# --------------------------------------------------------------------------
# JavaScript fragments evaluated inside the renderer
# --------------------------------------------------------------------------

# Report what the main window currently shows.  ``composer`` is the visible
# Slate editor of the chat input, ignoring editors inside dialogs.
_PROBE_JS = r"""
(() => {
  const visible = (el) => {
    if (!el) return false;
    const rect = el.getBoundingClientRect();
    const style = window.getComputedStyle(el);
    return rect.width > 40 && rect.height > 8 &&
      style.visibility !== 'hidden' && style.display !== 'none' &&
      Number(style.opacity || '1') > 0.05;
  };
  const editors = Array.from(document.querySelectorAll('[data-slate-editor="true"]'))
    .filter(visible)
    .filter((el) => !el.closest('[role="dialog"], [class*="modal" i]'));
  let composer = null;
  if (editors.length) {
    editors.sort((a, b) => b.getBoundingClientRect().bottom - a.getBoundingClientRect().bottom);
    composer = editors[0];
  }
  return {
    href: location.href,
    title: document.title,
    hasComposer: !!composer,
    composerText: composer ? (composer.innerText || '') : '',
    streaming: !!Array.from(document.querySelectorAll('button'))
      .find((b) => visible(b) && /stop|cancel/i.test(
        (b.getAttribute('aria-label') || '') + ' ' + (b.getAttribute('title') || ''))),
  };
})()
"""

_PREFILL_JS = r"""
(() => {
  const prompt = %s;
  const channel = globalThis.__taskDeeplinkPrefillIntent$;
  if (channel && typeof channel.next === 'function') {
    channel.next({ prompt, token: Date.now() });
    return 'channel';
  }
  return 'channel-missing';
})()
"""

_INSERT_JS = r"""
(() => {
  const prompt = %s;
  const visible = (el) => {
    const rect = el.getBoundingClientRect();
    const style = window.getComputedStyle(el);
    return rect.width > 40 && rect.height > 8 &&
      style.visibility !== 'hidden' && style.display !== 'none';
  };
  const editors = Array.from(document.querySelectorAll('[data-slate-editor="true"]'))
    .filter(visible)
    .filter((el) => !el.closest('[role="dialog"], [class*="modal" i]'));
  if (!editors.length) return 'no-editor';
  editors.sort((a, b) => b.getBoundingClientRect().bottom - a.getBoundingClientRect().bottom);
  const editor = editors[0];
  editor.focus();
  document.execCommand('insertText', false, prompt);
  return editor.innerText || '';
})()
"""

_SEND_JS = r"""
(() => {
  const visible = (el) => {
    const rect = el.getBoundingClientRect();
    const style = window.getComputedStyle(el);
    return rect.width > 4 && rect.height > 4 &&
      style.visibility !== 'hidden' && style.display !== 'none';
  };
  const editors = Array.from(document.querySelectorAll('[data-slate-editor="true"]'))
    .filter(visible);
  if (!editors.length) return 'no-editor';
  editors.sort((a, b) => b.getBoundingClientRect().bottom - a.getBoundingClientRect().bottom);
  const editor = editors[0];
  editor.focus();
  const event = new KeyboardEvent('keydown', {
    key: 'Enter', code: 'Enter', keyCode: 13, which: 13,
    bubbles: true, cancelable: true,
  });
  editor.dispatchEvent(event);
  return 'enter';
})()
"""

_CLICK_SEND_JS = r"""
(() => {
  const visible = (el) => {
    const rect = el.getBoundingClientRect();
    const style = window.getComputedStyle(el);
    return rect.width > 4 && rect.height > 4 &&
      style.visibility !== 'hidden' && style.display !== 'none';
  };
  const buttons = Array.from(document.querySelectorAll('button'))
    .filter((b) => visible(b) && !b.disabled);
  const score = (b) => {
    const text = [
      b.getAttribute('aria-label') || '', b.getAttribute('title') || '',
      b.getAttribute('data-testid') || '', b.className || '',
    ].join(' ').toLowerCase();
    if (/send|submit|\u53d1\u9001/i.test(text)) return 2;
    return 0;
  };
  const match = buttons.find((b) => score(b) >= 2);
  if (!match) return 'no-button';
  match.click();
  return 'clicked';
})()
"""


def _log(log: Optional[Callable[[str], None]], message: str) -> None:
    if log:
        try:
            log(message)
        except Exception:
            pass


def _first_line(text: str, limit: int = 60) -> str:
    flat = " ".join((text or "").split())
    return flat[:limit]


def wait_for_client(port: int = DEFAULT_DEBUG_PORT, timeout: float = 120.0) -> bool:
    """Wait until the client exposes a usable page on the debug port."""
    return cdp.wait_for_page(port, timeout=timeout) is not None


def open_conversation(session_id: str, port: int = DEFAULT_DEBUG_PORT,
                      log: Optional[Callable[[str], None]] = None) -> Tuple[bool, str]:
    """Navigate the running client to ``session_id`` through its deep link.

    The client runs as a single instance, so a second launch only forwards the
    command line to the existing window.
    """
    if not session_id:
        return False, "No session id to open."
    from gui_app.utils.process_helper import launch_workbuddy

    ok, message = launch_workbuddy(args=[chat_deep_link(session_id)])
    _log(log, f"Open conversation deep link: {message}")
    return ok, message


def send_continue_prompt(
    prompt: str,
    session_id: str = "",
    port: int = DEFAULT_DEBUG_PORT,
    timeout: float = 120.0,
    log: Optional[Callable[[str], None]] = None,
) -> Tuple[bool, str]:
    """Fill the composer of the active conversation and submit ``prompt``.

    Returns ``(sent, detail)``.  The function never touches a composer that
    already contains text, so a draft the user typed is never overwritten.
    """
    prompt = (prompt or "").strip()
    if not prompt:
        return False, "Continue prompt is empty."

    deadline = time.time() + max(10.0, timeout)
    page = cdp.wait_for_page(port, timeout=min(60.0, timeout))
    if not page:
        return False, "The client debug endpoint did not become available."

    session = cdp.CDPSession(page["webSocketDebuggerUrl"], timeout=15)
    try:
        session.call("Runtime.enable", timeout=10)
        probe: Dict[str, Any] = {}
        deep_link_sent = False
        deep_link_at = 0.0
        probe_failures = 0
        while time.time() < deadline:
            try:
                probe = session.evaluate(_PROBE_JS) or {}
                probe_failures = 0
            except cdp.CDPError as e:
                # The window may have navigated or been replaced while the
                # client finished starting up; reconnect to the live target.
                probe_failures += 1
                if probe_failures >= 3:
                    _log(log, f"Renderer probe failed, reconnecting: {e}")
                    try:
                        session.close()
                    except Exception:
                        pass
                    page = cdp.wait_for_page(port, timeout=20)
                    if not page:
                        return False, "The client window disappeared."
                    session = cdp.CDPSession(page["webSocketDebuggerUrl"], timeout=15)
                    session.call("Runtime.enable", timeout=10)
                    probe_failures = 0
                time.sleep(0.5)
                continue
            if not probe.get("hasComposer"):
                time.sleep(0.5)
                continue
            href = str(probe.get("href") or "")
            if session_id and session_id not in href:
                # Not every client route puts the conversation id in the URL.
                # Send the deep link once and give the window a moment to
                # navigate; afterwards trust the open composer.
                if not deep_link_sent:
                    deep_link_sent = True
                    deep_link_at = time.time()
                    _log(log, "Conversation is not open yet; sending the deep link.")
                    open_conversation(session_id, port, log)
                elif time.time() - deep_link_at < 30:
                    time.sleep(0.5)
                    continue
                else:
                    _log(log, "Conversation id is not in the URL; using the open chat.")
            break
        else:
            return False, "The chat composer did not appear in time."

        if probe.get("streaming"):
            # A previous turn is still running; wait for it to stop.
            stream_deadline = time.time() + 90
            while time.time() < stream_deadline:
                probe = session.evaluate(_PROBE_JS) or {}
                if not probe.get("streaming"):
                    break
                time.sleep(1.0)

        existing = str(probe.get("composerText") or "").strip()
        if existing and _first_line(prompt, 20) not in existing:
            return False, "The composer already contains text; leaving it untouched."

        encoded = json.dumps(prompt)
        channel = session.evaluate(_PREFILL_JS % encoded)
        filled = ""
        if channel == "channel":
            for _ in range(40):
                probe = session.evaluate(_PROBE_JS) or {}
                filled = str(probe.get("composerText") or "")
                if _first_line(prompt, 20) in filled:
                    break
                time.sleep(0.25)
        if _first_line(prompt, 20) not in filled:
            filled = str(session.evaluate(_INSERT_JS % encoded) or "")
        if _first_line(prompt, 20) not in filled:
            return False, "Could not place the continue prompt in the composer."

        session.evaluate(_SEND_JS)
        for _ in range(24):
            time.sleep(0.25)
            probe = session.evaluate(_PROBE_JS) or {}
            if not str(probe.get("composerText") or "").strip():
                return True, "Continue prompt sent."
        _log(log, "Enter did not submit; trying the send button.")
        clicked = session.evaluate(_CLICK_SEND_JS)
        if clicked == "clicked":
            for _ in range(24):
                time.sleep(0.25)
                probe = session.evaluate(_PROBE_JS) or {}
                if not str(probe.get("composerText") or "").strip():
                    return True, "Continue prompt sent."
        return False, "The continue prompt was typed but not submitted."
    except cdp.CDPError as e:
        return False, f"Debug protocol error: {e}"
    finally:
        session.close()
