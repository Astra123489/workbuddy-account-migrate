//! Minimal Chrome DevTools Protocol client (HTTP discovery + RFC 6455 client).

use base64::Engine;
use rand::RngCore;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct CDPError(pub String);

impl std::fmt::Display for CDPError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for CDPError {}

struct WebSocket {
    stream: TcpStream,
    host: String,
    port: u16,
    buf: Vec<u8>,
}

impl WebSocket {
    fn connect(url: &str, timeout: Duration) -> Result<Self, CDPError> {
        let Some(rest) = url.strip_prefix("ws://") else {
            return Err(CDPError(format!(
                "Only ws:// endpoints are supported, got {url:?}"
            )));
        };
        let (host_port, path) = match rest.split_once('/') {
            Some((h, p)) => (h, format!("/{p}")),
            None => (rest, "/".to_string()),
        };
        let (host, port) = match host_port.rsplit_once(':') {
            Some((h, p)) => (
                h.to_string(),
                p.parse::<u16>().map_err(|_| CDPError("Invalid WebSocket port".into()))?,
            ),
            None => (host_port.to_string(), 80),
        };
        let addr = format!("{host}:{port}");
        let stream = TcpStream::connect(&addr)
            .map_err(|e| CDPError(format!("Cannot connect to {addr}: {e}")))?;
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));
        let mut ws = Self {
            stream,
            host,
            port,
            buf: Vec::new(),
        };
        ws.handshake(&path)?;
        Ok(ws)
    }

    fn handshake(&mut self, path: &str) -> Result<(), CDPError> {
        let mut key_bytes = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut key_bytes);
        let key = base64::engine::general_purpose::STANDARD.encode(key_bytes);
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {}:{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nOrigin: http://{}:{}\r\n\r\n",
            self.host, self.port, self.host, self.port
        );
        self.stream
            .write_all(request.as_bytes())
            .map_err(|e| CDPError(format!("WebSocket handshake failed: {e}")))?;
        let mut head: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 4096];
        while !contains_bytes(&head, b"\r\n\r\n") {
            let n = self
                .stream
                .read(&mut chunk)
                .map_err(|e| CDPError(format!("WebSocket handshake failed: {e}")))?;
            if n == 0 {
                return Err(CDPError("Connection closed during WebSocket handshake".into()));
            }
            head.extend_from_slice(&chunk[..n]);
            if head.len() > 65536 {
                return Err(CDPError("WebSocket handshake response too large".into()));
            }
        }
        let pos = find_bytes(&head, b"\r\n\r\n").unwrap();
        let header = String::from_utf8_lossy(&head[..pos]).into_owned();
        self.buf = head[pos + 4..].to_vec();
        let status = header.lines().next().unwrap_or("");
        if !status.contains(" 101 ") {
            return Err(CDPError(format!("WebSocket upgrade rejected: {status}")));
        }
        Ok(())
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), CDPError> {
        let mut header = Vec::with_capacity(14);
        header.push(0x80 | opcode);
        let length = payload.len();
        if length < 126 {
            header.push(0x80 | length as u8);
        } else if length < 65536 {
            header.push(0x80 | 126);
            header.extend_from_slice(&(length as u16).to_be_bytes());
        } else {
            header.push(0x80 | 127);
            header.extend_from_slice(&(length as u64).to_be_bytes());
        }
        let mut mask = [0u8; 4];
        rand::thread_rng().fill_bytes(&mut mask);
        header.extend_from_slice(&mask);
        let mut masked = Vec::with_capacity(payload.len());
        for (i, b) in payload.iter().enumerate() {
            masked.push(b ^ mask[i % 4]);
        }
        self.stream
            .write_all(&header)
            .and_then(|_| self.stream.write_all(&masked))
            .map_err(|e| CDPError(format!("WebSocket write failed: {e}")))
    }

    fn recv_exact(&mut self, count: usize) -> Result<Vec<u8>, CDPError> {
        while self.buf.len() < count {
            let mut chunk = [0u8; 4096];
            let n = self
                .stream
                .read(&mut chunk)
                .map_err(|e| CDPError(format!("WebSocket read failed: {e}")))?;
            if n == 0 {
                return Err(CDPError("WebSocket connection closed".into()));
            }
            self.buf.extend_from_slice(&chunk[..n]);
        }
        let rest = self.buf.split_off(count);
        let data = std::mem::replace(&mut self.buf, rest);
        Ok(data)
    }

    fn read_frame(&mut self) -> Result<(u8, Vec<u8>), CDPError> {
        let head = self.recv_exact(2)?;
        let opcode = head[0] & 0x0F;
        let masked = (head[1] & 0x80) != 0;
        let mut length = (head[1] & 0x7F) as usize;
        if length == 126 {
            let ext = self.recv_exact(2)?;
            length = u16::from_be_bytes([ext[0], ext[1]]) as usize;
        } else if length == 127 {
            let ext = self.recv_exact(8)?;
            let mut arr = [0u8; 8];
            arr.copy_from_slice(&ext);
            length = u64::from_be_bytes(arr) as usize;
        }
        let mask = if masked { self.recv_exact(4)? } else { Vec::new() };
        let mut payload = if length > 0 {
            self.recv_exact(length)?
        } else {
            Vec::new()
        };
        if masked && mask.len() == 4 {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
        }
        Ok((opcode, payload))
    }

    fn send_text(&mut self, text: &str) -> Result<(), CDPError> {
        self.send_frame(0x1, text.as_bytes())
    }

    fn recv_text(&mut self) -> Result<String, CDPError> {
        let mut fragments: Vec<u8> = Vec::new();
        loop {
            let (opcode, payload) = self.read_frame()?;
            match opcode {
                0x1 => fragments = payload,
                0x0 => fragments.extend_from_slice(&payload),
                0x9 => {
                    self.send_frame(0xA, &payload)?;
                    continue;
                }
                0xA => continue,
                0x8 => return Err(CDPError("WebSocket closed by peer".into())),
                _ => continue,
            }
            return Ok(String::from_utf8_lossy(&fragments).into_owned());
        }
    }

    fn set_timeout(&self, timeout: Duration) {
        let _ = self.stream.set_read_timeout(Some(timeout));
        let _ = self.stream.set_write_timeout(Some(timeout));
    }

    fn close(&mut self) {
        let _ = self.send_frame(0x8, &[]);
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    find_bytes(haystack, needle).is_some()
}

/// One page/target connection with convenience helpers.
pub struct CDPSession {
    ws: WebSocket,
    next_id: u64,
}

impl CDPSession {
    pub fn new(websocket_url: &str, timeout_secs: f64) -> Result<Self, CDPError> {
        let ws = WebSocket::connect(websocket_url, Duration::from_secs_f64(timeout_secs.max(0.1)))?;
        Ok(Self { ws, next_id: 0 })
    }

    pub fn call(
        &mut self,
        method: &str,
        params: Option<Value>,
        timeout_secs: f64,
    ) -> Result<Value, CDPError> {
        self.ws.set_timeout(Duration::from_secs_f64(timeout_secs.max(0.1)));
        self.next_id += 1;
        let message_id = self.next_id;
        let mut payload = json!({"id": message_id, "method": method});
        if let Some(params) = params {
            payload["params"] = params;
        }
        self.ws.send_text(&payload.to_string())?;
        let deadline = Instant::now() + Duration::from_secs_f64(timeout_secs.max(0.1));
        while Instant::now() < deadline {
            let raw = self.ws.recv_text()?;
            let Ok(message) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            if message.get("id").and_then(Value::as_u64) != Some(message_id) {
                continue;
            }
            if let Some(err) = message.get("error") {
                return Err(CDPError(format!("{method} failed: {err}")));
            }
            return Ok(message.get("result").cloned().unwrap_or_else(|| json!({})));
        }
        Err(CDPError(format!("Timed out waiting for {method}")))
    }

    pub fn evaluate(
        &mut self,
        expression: &str,
        await_promise: bool,
        timeout_secs: f64,
    ) -> Result<Value, CDPError> {
        let result = self.call(
            "Runtime.evaluate",
            Some(json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": await_promise,
                "userGesture": true,
            })),
            timeout_secs,
        )?;
        if let Some(details) = result.get("exceptionDetails") {
            let text = details
                .get("exception")
                .and_then(|e| e.get("description"))
                .and_then(Value::as_str)
                .or_else(|| details.get("text").and_then(Value::as_str))
                .unwrap_or("unknown error");
            return Err(CDPError(format!("JavaScript error: {text}")));
        }
        Ok(result
            .get("result")
            .and_then(|r| r.get("value"))
            .cloned()
            .unwrap_or(Value::Null))
    }

    pub fn close(&mut self) {
        self.ws.close();
    }
}

/// Return the targets exposed by `/json/list` on `127.0.0.1:<port>`.
pub fn list_pages(port: u16, timeout_secs: f64) -> Vec<Value> {
    let url = format!("http://127.0.0.1:{port}/json/list");
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs_f64(timeout_secs.max(0.1)))
        .build();
    let Ok(resp) = agent.get(&url).call() else {
        return Vec::new();
    };
    let Ok(text) = resp.into_string() else {
        return Vec::new();
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Array(items)) => items,
        _ => Vec::new(),
    }
}

const SKIP_URL_PREFIXES: [&str; 3] = ["devtools://", "chrome-extension://", "chrome://"];

/// Rank page targets: the main window first, helper windows last.
pub fn page_score(page: &Value) -> i32 {
    let page_url = page
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    if page_url.is_empty() || page_url == "about:blank" {
        return 0;
    }
    if SKIP_URL_PREFIXES.iter().any(|p| page_url.starts_with(p)) {
        return 0;
    }
    if page_url.contains("workbuddy") {
        return 3;
    }
    if page_url.starts_with("file://")
        || page_url.starts_with("http://localhost")
        || page_url.starts_with("https://localhost")
        || page_url.starts_with("app://")
    {
        return 2;
    }
    1
}

/// Wait until a usable main-window page target appears.
pub fn wait_for_page(port: u16, timeout_secs: f64, poll_secs: f64) -> Option<Value> {
    let deadline = Instant::now() + Duration::from_secs_f64(timeout_secs.max(0.0));
    let mut best: Option<Value> = None;
    loop {
        let mut candidates: Vec<Value> = list_pages(port, 2.0)
            .into_iter()
            .filter(|page| {
                page.get("type").and_then(Value::as_str) == Some("page")
                    && page
                        .get("webSocketDebuggerUrl")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty())
                    && page_score(page) > 0
            })
            .collect();
        if !candidates.is_empty() {
            candidates.sort_by_key(|p| std::cmp::Reverse(page_score(p)));
            let top = candidates[0].clone();
            if page_score(&top) >= 2 {
                return Some(top);
            }
            best = Some(top);
        }
        if Instant::now() >= deadline {
            return best;
        }
        std::thread::sleep(Duration::from_secs_f64(poll_secs.max(0.05)));
    }
}
