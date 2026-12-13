"""Minimal Chrome DevTools Protocol client (standard library only).

WorkBuddy is an Electron app.  When it is started with the environment variable
``WORKBUDDY_REMOTE_DEBUGGING_PORT`` set, the client exposes a local debugging
endpoint.  This module speaks just enough of the protocol to evaluate
JavaScript inside the main window, which the router uses to reopen a
conversation and send a follow-up prompt after an account switch.

The implementation is intentionally small: HTTP discovery + a client-side
WebSocket (RFC 6455) with text frames only.  No third-party packages.
"""

from __future__ import annotations

import base64
import json
import os
import socket
import struct
import time
import urllib.error
import urllib.request
from typing import Any, Dict, List, Optional


class CDPError(RuntimeError):
    """Raised when the endpoint is unreachable or the protocol call fails."""


class _WebSocket:
    """Client side of RFC 6455, text frames only."""

    def __init__(self, url: str, timeout: float = 10.0) -> None:
        if not url.startswith("ws://"):
            raise CDPError(f"Only ws:// endpoints are supported, got {url!r}")
        rest = url[len("ws://"):]
        host_port, _, path = rest.partition("/")
        host, _, port_text = host_port.partition(":")
        port = int(port_text or 80)
        self._host = host
        self._port = port
        self._path = "/" + path
        self._timeout = timeout
        self._buf = b""
        try:
            self._sock = socket.create_connection((host, port), timeout=timeout)
        except OSError as e:
            raise CDPError(f"Cannot connect to {host}:{port}: {e}") from e
        self._sock.settimeout(timeout)
        self._handshake()

    # ------------------------------------------------------------- handshake
    def _handshake(self) -> None:
        key = base64.b64encode(os.urandom(16)).decode("ascii")
        origin = f"http://{self._host}:{self._port}"
        request = (
            f"GET {self._path} HTTP/1.1\r\n"
            f"Host: {self._host}:{self._port}\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\n"
            "Sec-WebSocket-Version: 13\r\n"
            f"Origin: {origin}\r\n"
            "\r\n"
        )
        self._sock.sendall(request.encode("ascii"))
        head = b""
        while b"\r\n\r\n" not in head:
            chunk = self._sock.recv(4096)
            if not chunk:
                raise CDPError("Connection closed during WebSocket handshake")
            head += chunk
            if len(head) > 65536:
                raise CDPError("WebSocket handshake response too large")
        header, _, rest = head.partition(b"\r\n\r\n")
        self._buf = rest
        status = header.split(b"\r\n", 1)[0].decode("latin-1")
        if " 101 " not in f" {status} ":
            raise CDPError(f"WebSocket upgrade rejected: {status}")

    # ----------------------------------------------------------------- frames
    def _send_frame(self, opcode: int, payload: bytes) -> None:
        header = bytearray()
        header.append(0x80 | opcode)  # FIN + opcode
        mask_bit = 0x80
        length = len(payload)
        if length < 126:
            header.append(mask_bit | length)
        elif length < (1 << 16):
            header.append(mask_bit | 126)
            header.extend(struct.pack("!H", length))
        else:
            header.append(mask_bit | 127)
            header.extend(struct.pack("!Q", length))
        mask = os.urandom(4)
        header.extend(mask)
        masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        self._sock.sendall(bytes(header) + masked)

    def _recv_exact(self, count: int) -> bytes:
        while len(self._buf) < count:
            chunk = self._sock.recv(max(4096, count - len(self._buf)))
            if not chunk:
                raise CDPError("WebSocket connection closed")
            self._buf += chunk
        data, self._buf = self._buf[:count], self._buf[count:]
        return data

    def _read_frame(self) -> tuple[int, bytes]:
        first, second = self._recv_exact(2)
        opcode = first & 0x0F
        masked = bool(second & 0x80)
        length = second & 0x7F
        if length == 126:
            (length,) = struct.unpack("!H", self._recv_exact(2))
        elif length == 127:
            (length,) = struct.unpack("!Q", self._recv_exact(8))
        mask = self._recv_exact(4) if masked else b""
        payload = self._recv_exact(length) if length else b""
        if masked and mask:
            payload = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        return opcode, payload

    def send_text(self, text: str) -> None:
        self._send_frame(0x1, text.encode("utf-8"))

    def recv_text(self) -> str:
        fragments = b""
        while True:
            opcode, payload = self._read_frame()
            if opcode == 0x1:  # text
                fragments = payload
            elif opcode == 0x0:  # continuation
                fragments += payload
            elif opcode == 0x9:  # ping
                self._send_frame(0xA, payload)
                continue
            elif opcode == 0xA:  # pong
                continue
            elif opcode == 0x8:  # close
                raise CDPError("WebSocket closed by peer")
            else:
                continue
            # FIN handling: ``_read_frame`` returns complete frames only, so the
            # first text fragment is the whole message for our message sizes.
            return fragments.decode("utf-8", errors="replace")

    def settimeout(self, timeout: float) -> None:
        self._timeout = timeout
        self._sock.settimeout(timeout)

    def close(self) -> None:
        try:
            self._send_frame(0x8, b"")
        except Exception:
            pass
        try:
            self._sock.close()
        except Exception:
            pass


class CDPSession:
    """One page/target connection with convenience helpers."""

    def __init__(self, websocket_url: str, timeout: float = 10.0) -> None:
        self._ws = _WebSocket(websocket_url, timeout=timeout)
        self._next_id = 0

    def call(self, method: str, params: Optional[Dict[str, Any]] = None,
             timeout: float = 15.0) -> Dict[str, Any]:
        self._ws.settimeout(timeout)
        self._next_id += 1
        message_id = self._next_id
        payload = {"id": message_id, "method": method}
        if params:
            payload["params"] = params
        self._ws.send_text(json.dumps(payload))
        deadline = time.time() + timeout
        while time.time() < deadline:
            raw = self._ws.recv_text()
            try:
                message = json.loads(raw)
            except ValueError:
                continue
            if message.get("id") != message_id:
                continue  # event notification
            if "error" in message:
                raise CDPError(f"{method} failed: {message['error']}")
            return message.get("result") or {}
        raise CDPError(f"Timed out waiting for {method}")

    def evaluate(self, expression: str, await_promise: bool = True,
                 timeout: float = 20.0) -> Any:
        """Evaluate JS in the page and return its value (by value)."""
        result = self.call(
            "Runtime.evaluate",
            {
                "expression": expression,
                "returnByValue": True,
                "awaitPromise": await_promise,
                "userGesture": True,
            },
            timeout=timeout,
        )
        if result.get("exceptionDetails"):
            details = result["exceptionDetails"]
            text = (details.get("exception") or {}).get("description") or details.get("text")
            raise CDPError(f"JavaScript error: {text}")
        inner = result.get("result") or {}
        return inner.get("value")

    def close(self) -> None:
        self._ws.close()


def list_pages(port: int, timeout: float = 2.0) -> List[Dict[str, Any]]:
    """Return the targets exposed by ``/json/list`` on ``127.0.0.1:<port>``."""
    url = f"http://127.0.0.1:{int(port)}/json/list"
    try:
        with urllib.request.urlopen(url, timeout=timeout) as response:
            data = json.loads(response.read().decode("utf-8", errors="replace"))
    except (urllib.error.URLError, OSError, ValueError):
        return []
    return data if isinstance(data, list) else []


_SKIP_URL_PREFIXES = ("devtools://", "chrome-extension://", "chrome://")


def _page_score(page: Dict[str, Any]) -> int:
    """Rank page targets: the main window first, helper windows last."""
    page_url = (page.get("url") or "").lower()
    if not page_url or page_url == "about:blank":
        return 0
    if page_url.startswith(_SKIP_URL_PREFIXES):
        return 0
    if "workbuddy" in page_url:
        return 3
    if page_url.startswith(("file://", "http://localhost", "https://localhost", "app://")):
        return 2
    return 1


def wait_for_page(port: int, timeout: float = 60.0,
                  poll: float = 0.5) -> Optional[Dict[str, Any]]:
    """Wait until a usable main-window page target appears.

    The URL of an Electron renderer is not guaranteed to be one specific
    scheme, so candidates are ranked instead of filtered: anything that is not
    a DevTools/extension page can be used, and a WorkBuddy-looking URL wins.
    """
    deadline = time.time() + timeout
    best: Optional[Dict[str, Any]] = None
    while time.time() < deadline:
        candidates = [
            page for page in list_pages(port)
            if page.get("type") == "page" and page.get("webSocketDebuggerUrl")
            and _page_score(page) > 0
        ]
        if candidates:
            candidates.sort(key=_page_score, reverse=True)
            best = candidates[0]
            if _page_score(best) >= 2:
                return best
        time.sleep(poll)
    return best
