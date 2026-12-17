"""Drive the running WorkBuddy client after an account switch.

Two capabilities are needed after the router restarts the client:

* reopen the exact conversation the user was in, and
* optionally send a "continue" message so an interrupted task resumes.

Both use mechanisms the client itself supports:

* ``<scheme>://chat/<sessionId>`` is the deep link the tray and task
  notifications use to open a conversation.  The international edition
  registers ``workbuddy-ai`` while the domestic edition registers
  ``workbuddy``; the scheme must match the installed client or the link is
  silently ignored.  Passing it as a command line argument works both for a
  cold start and, via the single-instance hand-off, for a running client.
* ``WORKBUDDY_REMOTE_DEBUGGING_PORT`` makes Electron expose the Chrome
  DevTools Protocol on localhost.  The renderer publishes a small prefill
  channel (``globalThis.__taskDeeplinkPrefillIntent$``) that the app itself
  uses to fill the composer, so we do not have to fake keystrokes.
"""

from __future__ import annotations

import json
import os
import platform
import time
from typing import Any, Callable, Dict, List, Optional, Tuple
from urllib.parse import quote

from gui_app.utils import cdp

# A high, rarely used port on the loopback interface.
DEFAULT_DEBUG_PORT = 9333

CONTINUE_PROMPT = (
    "Continue from where you left off. The previous attempt was interrupted by "
    "a usage limit, so please resume the task at the point where it stopped and "
    "do not repeat work that was already completed."
)

# Deep link schemes used by the two editions.  The international (WorkBuddyAI)
# client registers ``workbuddy-ai``; the domestic client registers
# ``workbuddy``.  Sending the wrong scheme is silently ignored on Windows.
_EDITION_SCHEMES = {
    "intl": "workbuddy-ai",
    "international": "workbuddy-ai",
    "workbuddy-ai": "workbuddy-ai",
    "domestic": "workbuddy",
    "cn": "workbuddy",
    "workbuddy": "workbuddy",
}


def _windows_scheme_registered(scheme: str) -> bool:
    """True when Windows has a URL protocol handler for ``scheme``."""
    try:
        import winreg  # type: ignore
    except Exception:
        return False
    for root in (winreg.HKEY_CURRENT_USER, winreg.HKEY_LOCAL_MACHINE):
        try:
            with winreg.OpenKey(root, rf"Software\Classes\{scheme}") as key:
                try:
                    winreg.QueryValue(key, "URL Protocol")
                    return True
                except OSError:
                    pass
            with winreg.OpenKey(root, rf"Software\Classes\{scheme}\shell\open\command") as key:
                winreg.QueryValue(key, "")
                return True
        except OSError:
            continue
    return False


def deep_link_scheme(edition: str = "") -> str:
    """Return the deep link scheme accepted by the installed client.

    ``edition`` ("intl" / "domestic") is an optional hint.  On Windows the
    registered protocol handler is authoritative; this matters most for the
    international client, which ignores ``workbuddy://`` links entirely and
    only reacts to ``workbuddy-ai://``.
    """
    override = (os.environ.get("WORKBUDDY_DEEPLINK_SCHEME") or "").strip()
    if override:
        return override.strip(":/").lower()

    preferred = _EDITION_SCHEMES.get((edition or "").strip().lower(), "")
    candidates: List[str] = []
    for scheme in (preferred, "workbuddy-ai", "workbuddy"):
        if scheme and scheme not in candidates:
            candidates.append(scheme)

    if platform.system() == "Windows":
        for scheme in candidates:
            if _windows_scheme_registered(scheme):
                return scheme
    elif platform.system() == "Darwin" and os.path.isdir("/Applications/WorkBuddyAI.app"):
        return "workbuddy-ai"

    return preferred or "workbuddy"


def chat_deep_link(session_id: str, edition: str = "") -> str:
    """Return the client deep link that opens one conversation."""
    scheme = deep_link_scheme(edition)
    return f"{scheme}://chat/{quote(session_id, safe='')}"


def debug_env(port: int = DEFAULT_DEBUG_PORT) -> Dict[str, str]:
    """Environment variables that enable the debugging endpoint."""
    return {"WORKBUDDY_REMOTE_DEBUGGING_PORT": str(int(port))}


# --------------------------------------------------------------------------
# JavaScript fragments evaluated inside the renderer
# --------------------------------------------------------------------------

# Shared helpers: find the visible Slate composer of the chat input, and read
# its real text (Slate renders the placeholder as a child span with
# data-slate-placeholder="true", which innerText would otherwise include).
_JS_HELPERS = r"""
  const visible = (el) => {
    if (!el) return false;
    const rect = el.getBoundingClientRect();
    const style = window.getComputedStyle(el);
    return rect.width > 40 && rect.height > 8 &&
      style.visibility !== 'hidden' && style.display !== 'none' &&
      Number(style.opacity || '1') > 0.05;
  };
  const findComposer = () => {
    const editors = Array.from(document.querySelectorAll('[data-slate-editor="true"]'))
      .filter(visible)
      .filter((el) => !el.closest('[role="dialog"], [class*="modal" i]'));
    if (!editors.length) return null;
    const inInput = editors.filter((el) => el.closest('[data-conversation-input-id]'));
    const pool = inInput.length ? inInput : editors;
    pool.sort((a, b) => b.getBoundingClientRect().bottom - a.getBoundingClientRect().bottom);
    return pool[0];
  };
  const findShell = (composer) => {
    if (!composer) return null;
    return composer.closest('.conversation-shell, .conversation-page-chrome');
  };
  const composerText = (editor) => {
    if (!editor) return '';
    let out = '';
    const walker = document.createTreeWalker(editor, NodeFilter.SHOW_TEXT);
    let node;
    while ((node = walker.nextNode())) {
      const parent = node.parentElement;
      if (parent && parent.closest('[data-slate-placeholder="true"]')) continue;
      out += node.nodeValue || '';
    }
    return out.replace(/\uFEFF/g, '').trim();
  };
"""

# Report what the main window currently shows.
_PROBE_JS = (
    "(() => {\n"
    + _JS_HELPERS
    + r"""
  const composer = findComposer();
  const holder = composer ? composer.closest('[data-conversation-input-id]') : null;
  const holderId = holder ? (holder.getAttribute('data-conversation-input-id') || '') : '';
  const shell = findShell(composer);
  const scope = shell || document;
  const docs = Array.from(scope.querySelectorAll('.cr-document[data-root-id]'));
  const doc = docs.find((el) => (el.getAttribute('data-root-id') || '') === holderId)
    || docs.find(visible)
    || (composer ? composer.closest('[data-root-id]') : null);
  const rootId = doc ? (doc.getAttribute('data-root-id') || '') : '';
  const viewport = (doc && doc.closest('.cr-message-list-viewport'))
    || scope.querySelector('.cr-message-list-viewport')
    || null;
  const content = viewport ? viewport.querySelector('.cr-message-list__content') : null;
  const hydrating = viewport ? viewport.getAttribute('data-hydrating') : null;
  const busy = viewport ? viewport.getAttribute('aria-busy') : null;
  const reveal = content ? content.getAttribute('data-cr-reveal') : null;
  const isRealChat = !!holderId && !holderId.startsWith('__');
  const historyReady = !viewport
    ? !isRealChat
    : (hydrating === 'false' && busy === 'false' &&
       (!content || reveal === 'revealed'));
  const paneReady = !!(holder && holder.hasAttribute('data-pane-input-ready'));
  const inputDisabled = !composer ||
    composer.getAttribute('aria-disabled') === 'true' ||
    composer.getAttribute('contenteditable') === 'false' ||
    composer.hasAttribute('disabled');
  const inputs = Array.from(document.querySelectorAll('[data-conversation-input-id]'));
  const ids = inputs
    .filter(visible)
    .map((el) => el.getAttribute('data-conversation-input-id') || '')
    .filter(Boolean);
  const streaming = !!Array.from(document.querySelectorAll('button'))
    .find((b) => visible(b) && /stop|cancel/i.test(
      (b.getAttribute('aria-label') || '') + ' ' + (b.getAttribute('title') || '')));
  return {
    href: location.href,
    title: document.title,
    hasComposer: !!composer,
    composerText: composerText(composer),
    conversationId: holderId,
    rootId: rootId,
    conversationIds: ids,
    paneReady: paneReady,
    inputDisabled: inputDisabled,
    historyHydrating: hydrating,
    historyBusy: busy,
    historyReveal: reveal,
    historyReady: historyReady,
    documentTextLength: doc ? ((doc.innerText || '').trim().length) : 0,
    readyForInput: !!(composer && paneReady && !inputDisabled && historyReady && !streaming),
    streaming: streaming,
  };
})()
"""
)

_FOCUS_JS = (
    "(() => {\n"
    + _JS_HELPERS
    + r"""
  const composer = findComposer();
  if (!composer) return 'no-editor';
  composer.focus();
  const selection = window.getSelection();
  const range = document.createRange();
  range.selectNodeContents(composer);
  range.collapse(false);
  selection.removeAllRanges();
  selection.addRange(range);
  return 'focused';
})()
"""
)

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

_INSERT_JS = (
    "(() => {\n"
    + _JS_HELPERS
    + r"""
  const prompt = %s;
  const composer = findComposer();
  if (!composer) return 'no-editor';
  composer.focus();
  document.execCommand('insertText', false, prompt);
  return composerText(composer);
})()
"""
)

_SEND_JS = (
    "(() => {\n"
    + _JS_HELPERS
    + r"""
  const composer = findComposer();
  if (!composer) return 'no-editor';
  composer.focus();
  const event = new KeyboardEvent('keydown', {
    key: 'Enter', code: 'Enter', keyCode: 13, which: 13,
    bubbles: true, cancelable: true,
  });
  composer.dispatchEvent(event);
  return 'enter';
})()
"""
)

_CLICK_SEND_JS = (
    "(() => {\n"
    + _JS_HELPERS
    + r"""
  const composer = findComposer();
  const holder = composer
    ? composer.closest('[data-conversation-input-id]')
    : null;
  const scope = holder || document;
  const buttons = Array.from(scope.querySelectorAll('button'))
    .filter((b) => visible(b) && !b.disabled);
  const score = (b) => {
    const text = [
      b.getAttribute('aria-label') || '', b.getAttribute('title') || '',
      b.getAttribute('data-testid') || '', b.getAttribute('data-track-id') || '',
      b.className || '',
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
)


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


def open_conversation(
    session_id: str,
    port: int = DEFAULT_DEBUG_PORT,
    log: Optional[Callable[[str], None]] = None,
    edition: str = "",
) -> Tuple[bool, str]:
    """Navigate the running client to ``session_id`` through its deep link.

    The client runs as a single instance, so a second launch only forwards the
    command line to the existing window.
    """
    if not session_id:
        return False, "No session id to open."
    from gui_app.utils.process_helper import launch_workbuddy

    link = chat_deep_link(session_id, edition)
    ok, message = launch_workbuddy(args=[link])
    _log(log, f"Open conversation deep link ({link.split('://', 1)[0]}://): {message}")
    return ok, message


def _press_enter(session: cdp.CDPSession) -> None:
    """Send a real (trusted) Enter key press through the DevTools protocol."""
    common = {
        "key": "Enter",
        "code": "Enter",
        "windowsVirtualKeyCode": 13,
        "nativeVirtualKeyCode": 13,
    }
    session.call("Input.dispatchKeyEvent", {"type": "rawKeyDown", **common})
    session.call(
        "Input.dispatchKeyEvent",
        {**common, "type": "char", "text": "\r", "unmodifiedText": "\r"},
    )
    session.call("Input.dispatchKeyEvent", {"type": "keyUp", **common})


# How long the conversation DOM must stay in its loaded/ready state before
# we type into it.  History frames arrive asynchronously right after the
# reveal, so a short settle window avoids sending into a half-filled chat.
READY_SETTLE_SEC = 0.8


def _matches_target(probe: Dict[str, Any], session_id: str) -> bool:
    """True when the visible composer belongs to ``session_id``."""
    if not session_id:
        return True
    current = str(probe.get("conversationId") or "")
    root_id = str(probe.get("rootId") or "")
    if current != session_id:
        return False
    return not root_id or root_id == session_id


def _probe_ready(probe: Dict[str, Any]) -> bool:
    """True when the conversation input and its history have finished loading."""
    if not probe or not probe.get("hasComposer"):
        return False
    if not probe.get("paneReady"):
        return False
    if probe.get("inputDisabled"):
        return False
    if not probe.get("historyReady"):
        return False
    return True


def _await_ready(
    session: "cdp.CDPSession",
    session_id: str,
    timeout: float = 30.0,
) -> Tuple[bool, Dict[str, Any]]:
    """Wait until the target conversation is loaded and stable for a moment."""
    deadline = time.time() + max(1.0, timeout)
    ready_since: Optional[float] = None
    signature: Optional[Tuple[Any, ...]] = None
    probe: Dict[str, Any] = {}
    while time.time() < deadline:
        probe = session.evaluate(_PROBE_JS) or {}
        if _matches_target(probe, session_id) and _probe_ready(probe):
            current_sig = (
                probe.get("conversationId"),
                probe.get("rootId"),
                probe.get("documentTextLength"),
            )
            now = time.time()
            if current_sig != signature:
                signature = current_sig
                ready_since = now
            elif ready_since is not None and now - ready_since >= READY_SETTLE_SEC:
                return True, probe
        else:
            signature = None
            ready_since = None
        time.sleep(0.35)
    return False, probe


def send_continue_prompt(
    prompt: str,
    session_id: str = "",
    port: int = DEFAULT_DEBUG_PORT,
    timeout: float = 120.0,
    log: Optional[Callable[[str], None]] = None,
    edition: str = "",
) -> Tuple[bool, str]:
    """Fill the composer of the active conversation and submit ``prompt``.

    The target conversation is verified through the DOM
    (``[data-conversation-input-id]``) before anything is sent, so the message
    can never land in a different chat.  The composer is only filled after the
    conversation history has finished hydrating and the send-ready marker is
    present; sending into a chat that is still loading is rejected by the
    client.  Returns ``(sent, detail)``.  The function never touches a composer
    that already contains a user draft.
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
        last_link_at = 0.0
        link_attempts = 0
        probe_failures = 0
        matched_target = False
        load_logged = False
        ready_signature: Optional[Tuple[Any, ...]] = None
        ready_since: Optional[float] = None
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
                ready_signature = None
                ready_since = None
                time.sleep(0.35)
                continue
            if not _matches_target(probe, session_id):
                matched_target = False
                ready_signature = None
                ready_since = None
                load_logged = False
                # The deep link sent at launch should have opened the chat; if
                # the window is still showing another conversation, send it again.
                if session_id and time.time() - last_link_at >= 8.0 and link_attempts < 5:
                    link_attempts += 1
                    last_link_at = time.time()
                    if link_attempts == 1:
                        _log(log, "Switched conversation is not open yet; sending the deep link.")
                    else:
                        _log(log, f"Deep link retry {link_attempts}.")
                    open_conversation(session_id, port, log, edition)
                time.sleep(0.5)
                continue
            matched_target = True
            if not _probe_ready(probe):
                ready_signature = None
                ready_since = None
                if not load_logged:
                    _log(log, "Waiting for the reopened conversation to finish loading...")
                    load_logged = True
                time.sleep(0.35)
                continue
            # The target chat is open and reports ready; require the state to
            # stay stable briefly so trailing history frames settle too.
            current_sig = (
                probe.get("conversationId"),
                probe.get("rootId"),
                probe.get("documentTextLength"),
            )
            now = time.time()
            if current_sig != ready_signature:
                ready_signature = current_sig
                ready_since = now
            elif ready_since is not None and now - ready_since >= READY_SETTLE_SEC:
                break
            time.sleep(0.35)
        else:
            if matched_target:
                return (
                    False,
                    "The switched conversation did not finish loading; not sending yet.",
                )
            return (
                False,
                "The switched conversation did not open; not sending into another chat.",
            )

        if probe.get("streaming"):
            # A previous turn is still running; wait for it to stop.
            stream_deadline = time.time() + 90
            while time.time() < stream_deadline:
                probe = session.evaluate(_PROBE_JS) or {}
                if not probe.get("streaming"):
                    break
                time.sleep(1.0)
            ready, probe = _await_ready(session, session_id, timeout=30.0)
            if not ready:
                return (
                    False,
                    "The switched conversation is still loading; not sending yet.",
                )

        existing = str(probe.get("composerText") or "").strip()
        if existing and _first_line(prompt, 20) not in existing:
            return False, "The composer already contains text; leaving it untouched."

        encoded = json.dumps(prompt)
        filled = ""
        if _first_line(prompt, 20) not in existing:
            channel = session.evaluate(_PREFILL_JS % encoded)
            if channel == "channel":
                for _ in range(40):
                    probe = session.evaluate(_PROBE_JS) or {}
                    filled = str(probe.get("composerText") or "")
                    if _first_line(prompt, 20) in filled:
                        break
                    time.sleep(0.25)
            if _first_line(prompt, 20) not in filled:
                filled = str(session.evaluate(_INSERT_JS % encoded) or "")
        else:
            filled = existing
        if _first_line(prompt, 20) not in filled:
            return False, "Could not place the continue prompt in the composer."

        # The composer may have been re-rendered while filling; make sure the
        # chat is still loaded, still the right one, and still has the prompt.
        ready, probe = _await_ready(session, session_id, timeout=30.0)
        if not ready:
            return False, "The conversation is still loading; not sending yet."
        if _first_line(prompt, 20) not in str(probe.get("composerText") or ""):
            if str(probe.get("composerText") or "").strip():
                return False, "The composer changed while loading; leaving it untouched."
            filled = str(session.evaluate(_INSERT_JS % encoded) or "")
            if _first_line(prompt, 20) not in filled:
                return False, "Could not place the continue prompt in the composer."
            ready, probe = _await_ready(session, session_id, timeout=30.0)
            if not ready:
                return False, "The conversation is still loading; not sending yet."

        # Send with a trusted key event first, then fall back to a synthetic
        # Enter and finally the send button.
        session.evaluate(_FOCUS_JS)
        _press_enter(session)
        for _ in range(24):
            time.sleep(0.25)
            probe = session.evaluate(_PROBE_JS) or {}
            if not str(probe.get("composerText") or "").strip():
                return True, "Continue prompt sent."
        ready, probe = _await_ready(session, session_id, timeout=30.0)
        if not ready:
            return False, "The conversation is still loading; not sending yet."
        if not str(probe.get("composerText") or "").strip():
            return True, "Continue prompt sent."
        _log(log, "Enter did not submit; trying the send button.")
        session.evaluate(_SEND_JS)
        for _ in range(12):
            time.sleep(0.25)
            probe = session.evaluate(_PROBE_JS) or {}
            if not str(probe.get("composerText") or "").strip():
                return True, "Continue prompt sent."
        ready, probe = _await_ready(session, session_id, timeout=30.0)
        if not ready:
            return False, "The conversation is still loading; not sending yet."
        if not str(probe.get("composerText") or "").strip():
            return True, "Continue prompt sent."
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
