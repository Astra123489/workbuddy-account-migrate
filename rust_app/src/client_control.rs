//! Drive the running WorkBuddy client after an account switch (deep links +
//! Chrome DevTools Protocol renderer automation).

use serde_json::{json, Value};
use std::time::{Duration, Instant};

use crate::cdp::{self, CDPSession};
use crate::process;

pub const CONTINUE_PROMPT: &str = "Continue from where you left off. The previous attempt was interrupted by a usage limit, so please resume the task at the point where it stopped and do not repeat work that was already completed.";
pub const READY_SETTLE_SEC: f64 = 0.8;

const JS_HELPERS: &str = r#"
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
"#;

fn probe_js() -> String {
    format!(
        "(() => {{\n{JS_HELPERS}\n{}\n}})()",
        r#"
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
"#
    )
}

fn focus_js() -> String {
    format!(
        "(() => {{\n{JS_HELPERS}\n{}\n}})()",
        r#"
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
"#
    )
}

fn prefill_js(prompt_json: &str) -> String {
    format!(
        r#"
(() => {{
  const prompt = {prompt_json};
  const channel = globalThis.__taskDeeplinkPrefillIntent$;
  if (channel && typeof channel.next === 'function') {{
    channel.next({{ prompt, token: Date.now() }});
    return 'channel';
  }}
  return 'channel-missing';
}})()
"#
    )
}

fn insert_js(prompt_json: &str) -> String {
    format!(
        "(() => {{\n{JS_HELPERS}\nconst prompt = {prompt_json};\n{}\n}})()",
        r#"
  const composer = findComposer();
  if (!composer) return 'no-editor';
  composer.focus();
  document.execCommand('insertText', false, prompt);
  return composerText(composer);
"#
    )
}

fn send_js() -> String {
    format!(
        "(() => {{\n{JS_HELPERS}\n{}\n}})()",
        r#"
  const composer = findComposer();
  if (!composer) return 'no-editor';
  composer.focus();
  const event = new KeyboardEvent('keydown', {
    key: 'Enter', code: 'Enter', keyCode: 13, which: 13,
    bubbles: true, cancelable: true,
  });
  composer.dispatchEvent(event);
  return 'enter';
"#
    )
}

fn click_send_js() -> String {
    format!(
        "(() => {{\n{JS_HELPERS}\n{}\n}})()",
        r#"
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
"#
    )
}

pub fn first_line(text: &str, limit: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    flat.chars().take(limit).collect()
}

fn probe_str(probe: &Value, key: &str) -> String {
    probe
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn probe_bool(probe: &Value, key: &str) -> bool {
    probe.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// True when the visible composer belongs to `session_id`.
pub fn matches_target(probe: &Value, session_id: &str) -> bool {
    if session_id.is_empty() {
        return true;
    }
    let current = probe_str(probe, "conversationId");
    let root_id = probe_str(probe, "rootId");
    if current != session_id {
        return false;
    }
    root_id.is_empty() || root_id == session_id
}

/// True when the conversation input and its history have finished loading.
pub fn probe_ready(probe: &Value) -> bool {
    if probe.is_null() || !probe_bool(probe, "hasComposer") {
        return false;
    }
    if !probe_bool(probe, "paneReady") {
        return false;
    }
    if probe_bool(probe, "inputDisabled") {
        return false;
    }
    probe_bool(probe, "historyReady")
}

/// Wait until the client exposes a usable page on the debug port.
pub fn wait_for_client(port: u16, timeout_secs: f64) -> bool {
    cdp::wait_for_page(port, timeout_secs, 0.5).is_some()
}

/// Navigate the running client to `session_id` through its deep link.
pub fn open_conversation(
    session_id: &str,
    _port: u16,
    log: &mut dyn FnMut(&str),
    edition: &str,
) -> (bool, String) {
    if session_id.is_empty() {
        return (false, "No session id to open.".to_string());
    }
    let link = process::chat_deep_link(session_id, edition);
    let (ok, message) = process::launch_workbuddy("", &[link.clone()], &[]);
    let scheme = link.split("://").next().unwrap_or("workbuddy");
    log(&format!("Open conversation deep link ({scheme}://): {message}"));
    (ok, message)
}

fn press_enter(session: &mut CDPSession) -> Result<(), cdp::CDPError> {
    let common = json!({
        "key": "Enter",
        "code": "Enter",
        "windowsVirtualKeyCode": 13,
        "nativeVirtualKeyCode": 13,
    });
    let mut down = common.clone();
    down["type"] = json!("rawKeyDown");
    session.call("Input.dispatchKeyEvent", Some(down), 10.0)?;
    let mut ch = common.clone();
    ch["type"] = json!("char");
    ch["text"] = json!("\r");
    ch["unmodifiedText"] = json!("\r");
    session.call("Input.dispatchKeyEvent", Some(ch), 10.0)?;
    let mut up = common;
    up["type"] = json!("keyUp");
    session.call("Input.dispatchKeyEvent", Some(up), 10.0)?;
    Ok(())
}

fn await_ready(
    session: &mut CDPSession,
    session_id: &str,
    timeout_secs: f64,
) -> (bool, Value) {
    let deadline = Instant::now() + Duration::from_secs_f64(timeout_secs.max(1.0));
    let mut ready_since: Option<Instant> = None;
    let mut signature: Option<(String, String, i64)> = None;
    let mut probe = json!({});
    while Instant::now() < deadline {
        if let Ok(value) = session.evaluate(&probe_js(), true, 20.0) {
            if !value.is_null() {
                probe = value;
            }
        }
        if matches_target(&probe, session_id) && probe_ready(&probe) {
            let current_sig = (
                probe_str(&probe, "conversationId"),
                probe_str(&probe, "rootId"),
                probe.get("documentTextLength").and_then(Value::as_i64).unwrap_or(0),
            );
            let now = Instant::now();
            if signature.as_ref() != Some(&current_sig) {
                signature = Some(current_sig);
                ready_since = Some(now);
            } else if let Some(since) = ready_since {
                if now.duration_since(since).as_secs_f64() >= READY_SETTLE_SEC {
                    return (true, probe);
                }
            }
        } else {
            signature = None;
            ready_since = None;
        }
        std::thread::sleep(Duration::from_millis(350));
    }
    (false, probe)
}

/// Read-only probe of the running client renderer (composer / streaming state).
pub fn probe_client(port: u16) -> Option<Value> {
    let page = cdp::wait_for_page(port, 0.4, 0.2)?;
    let ws_url = page
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)?
        .to_string();
    let mut session = CDPSession::new(&ws_url, 6.0).ok()?;
    let _ = session.call("Runtime.enable", None, 6.0);
    let value = session.evaluate(&probe_js(), true, 10.0).ok();
    session.close();
    value.filter(|v| !v.is_null())
}

/// Conversation id from a renderer probe (None for a fresh/unsaved chat).
pub fn conversation_id_from_probe(probe: &Value) -> Option<String> {
    let id = probe_str(probe, "conversationId");
    if id.is_empty() || id.starts_with("__") {
        None
    } else {
        Some(id)
    }
}

/// Conversation currently open in the client renderer (None for a fresh chat).
pub fn current_conversation_id(port: u16) -> Option<String> {
    let probe = probe_client(port)?;
    conversation_id_from_probe(&probe)
}

/// True while the agent is generating in the visible conversation.
pub fn is_streaming(probe: &Value) -> bool {
    probe_bool(probe, "streaming")
}

/// Fill the composer of the active conversation and submit a queued prompt.
pub fn send_prompt(
    prompt: &str,
    session_id: &str,
    port: u16,
    timeout_secs: f64,
    log: &mut dyn FnMut(&str),
    edition: &str,
) -> (bool, String) {
    send_prompt_impl(prompt, session_id, port, timeout_secs, log, edition, "queued prompt")
}

/// Fill the composer of the active conversation and submit the continue prompt.
pub fn send_continue_prompt(
    prompt: &str,
    session_id: &str,
    port: u16,
    timeout_secs: f64,
    log: &mut dyn FnMut(&str),
    edition: &str,
) -> (bool, String) {
    send_prompt_impl(prompt, session_id, port, timeout_secs, log, edition, "continue prompt")
}

fn send_prompt_impl(
    prompt: &str,
    session_id: &str,
    port: u16,
    timeout_secs: f64,
    log: &mut dyn FnMut(&str),
    edition: &str,
    label: &str,
) -> (bool, String) {
    let cont = label == "continue prompt";
    let conv = if cont {
        "The switched conversation"
    } else {
        "The conversation"
    };
    let label_cap = {
        let mut chars = label.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            None => String::new(),
        }
    };
    let prompt = prompt.trim().to_string();
    if prompt.is_empty() {
        return (false, format!("{label_cap} is empty."));
    }
    let deadline = Instant::now() + Duration::from_secs_f64(timeout_secs.max(10.0));
    let Some(page) = cdp::wait_for_page(port, timeout_secs.min(60.0), 0.5) else {
        return (
            false,
            "The client debug endpoint did not become available.".to_string(),
        );
    };
    let Some(ws_url) = page
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return (
            false,
            "The client debug endpoint did not become available.".to_string(),
        );
    };
    let Ok(mut session) = CDPSession::new(&ws_url, 15.0) else {
        return (false, "Could not connect to the client debug endpoint.".to_string());
    };
    let _ = session.call("Runtime.enable", None, 10.0);
    let mut probe = json!({});
    let mut last_link_at: Option<Instant> = None;
    let mut link_attempts = 0;
    let mut probe_failures = 0;
    let mut matched_target = false;
    let mut load_logged = false;
    let mut ready_signature: Option<(String, String, i64)> = None;
    let mut ready_since: Option<Instant> = None;

    loop {
        if Instant::now() >= deadline {
            if matched_target {
                return (
                    false,
                    format!("{conv} did not finish loading; not sending yet."),
                );
            }
            return (
                false,
                format!("{conv} did not open; not sending into another chat."),
            );
        }
        match session.evaluate(&probe_js(), true, 20.0) {
            Ok(value) => {
                probe = if value.is_null() { json!({}) } else { value };
                probe_failures = 0;
            }
            Err(err) => {
                probe_failures += 1;
                if probe_failures >= 3 {
                    log(&format!("Renderer probe failed, reconnecting: {err}"));
                    session.close();
                    let Some(new_page) = cdp::wait_for_page(port, 20.0, 0.5) else {
                        return (false, "The client window disappeared.".to_string());
                    };
                    let Some(new_url) = new_page
                        .get("webSocketDebuggerUrl")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                    else {
                        return (false, "The client window disappeared.".to_string());
                    };
                    let Ok(new_session) = CDPSession::new(&new_url, 15.0) else {
                        return (false, "Could not reconnect to the client.".to_string());
                    };
                    session = new_session;
                    let _ = session.call("Runtime.enable", None, 10.0);
                    probe_failures = 0;
                }
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
        }
        if !probe_bool(&probe, "hasComposer") {
            ready_signature = None;
            ready_since = None;
            std::thread::sleep(Duration::from_millis(350));
            continue;
        }
        if !matches_target(&probe, session_id) {
            matched_target = false;
            ready_signature = None;
            ready_since = None;
            load_logged = false;
            if !session_id.is_empty()
                && link_attempts < 5
                && last_link_at
                    .map(|t| t.elapsed().as_secs_f64() >= 8.0)
                    .unwrap_or(true)
            {
                link_attempts += 1;
                last_link_at = Some(Instant::now());
                if link_attempts == 1 {
                    log(&format!(
                        "{} is not open yet; sending the deep link.",
                        if cont { "Switched conversation" } else { "Target conversation" }
                    ));
                } else {
                    log(&format!("Deep link retry {link_attempts}."));
                }
                open_conversation(session_id, port, log, edition);
            }
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        matched_target = true;
        if !probe_ready(&probe) {
            ready_signature = None;
            ready_since = None;
            if !load_logged {
                log("Waiting for the reopened conversation to finish loading...");
                load_logged = true;
            }
            std::thread::sleep(Duration::from_millis(350));
            continue;
        }
        let current_sig = (
            probe_str(&probe, "conversationId"),
            probe_str(&probe, "rootId"),
            probe.get("documentTextLength").and_then(Value::as_i64).unwrap_or(0),
        );
        let now = Instant::now();
        if ready_signature.as_ref() != Some(&current_sig) {
            ready_signature = Some(current_sig);
            ready_since = Some(now);
        } else if let Some(since) = ready_since {
            if now.duration_since(since).as_secs_f64() >= READY_SETTLE_SEC {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(350));
    }

    if probe_bool(&probe, "streaming") {
        let stream_deadline = Instant::now() + Duration::from_secs(90);
        while Instant::now() < stream_deadline {
            if let Ok(value) = session.evaluate(&probe_js(), true, 20.0) {
                if !value.is_null() {
                    probe = value;
                }
            }
            if !probe_bool(&probe, "streaming") {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        let (ready, new_probe) = await_ready(&mut session, session_id, 30.0);
        probe = new_probe;
        if !ready {
            return (
                false,
                format!("{conv} is still loading; not sending yet."),
            );
        }
    }

    let needle = first_line(&prompt, 20);
    let existing = probe_str(&probe, "composerText").trim().to_string();
    if !existing.is_empty() && !existing.contains(&needle) {
        return (
            false,
            "The composer already contains text; leaving it untouched.".to_string(),
        );
    }

    let encoded = serde_json::to_string(&prompt).unwrap_or_else(|_| "\"\"".to_string());
    let mut filled = String::new();
    if !existing.contains(&needle) {
        let channel = session
            .evaluate(&prefill_js(&encoded), true, 20.0)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        if channel == "channel" {
            for _ in 0..40 {
                if let Ok(value) = session.evaluate(&probe_js(), true, 20.0) {
                    if !value.is_null() {
                        probe = value;
                    }
                }
                filled = probe_str(&probe, "composerText");
                if filled.contains(&needle) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        if !filled.contains(&needle) {
            filled = session
                .evaluate(&insert_js(&encoded), true, 20.0)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default();
        }
    } else {
        filled = existing;
    }
    if !filled.contains(&needle) {
        return (
            false,
            format!("Could not place the {label} in the composer."),
        );
    }

    let (ready, new_probe) = await_ready(&mut session, session_id, 30.0);
    probe = new_probe;
    if !ready {
        return (
            false,
            "The conversation is still loading; not sending yet.".to_string(),
        );
    }
    if !probe_str(&probe, "composerText").contains(&needle) {
        if !probe_str(&probe, "composerText").trim().is_empty() {
            return (
                false,
                "The composer changed while loading; leaving it untouched.".to_string(),
            );
        }
        filled = session
            .evaluate(&insert_js(&encoded), true, 20.0)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        if !filled.contains(&needle) {
            return (
                false,
                format!("Could not place the {label} in the composer."),
            );
        }
        let (ready2, probe2) = await_ready(&mut session, session_id, 30.0);
        probe = probe2;
        if !ready2 {
            return (
                false,
                "The conversation is still loading; not sending yet.".to_string(),
            );
        }
    }

    let _ = session.evaluate(&focus_js(), true, 20.0);
    if press_enter(&mut session).is_err() {
        return (false, "Debug protocol error while sending Enter.".to_string());
    }
    for _ in 0..24 {
        std::thread::sleep(Duration::from_millis(250));
        if let Ok(value) = session.evaluate(&probe_js(), true, 20.0) {
            if !value.is_null() {
                probe = value;
            }
        }
        if probe_str(&probe, "composerText").trim().is_empty() {
            session.close();
            return (true, format!("{label_cap} sent."));
        }
    }
    let (ready, new_probe) = await_ready(&mut session, session_id, 30.0);
    probe = new_probe;
    if !ready {
        session.close();
        return (
            false,
            "The conversation is still loading; not sending yet.".to_string(),
        );
    }
    if probe_str(&probe, "composerText").trim().is_empty() {
        session.close();
        return (true, format!("{label_cap} sent."));
    }
    log("Enter did not submit; trying the send button.");
    let _ = session.evaluate(&send_js(), true, 20.0);
    for _ in 0..12 {
        std::thread::sleep(Duration::from_millis(250));
        if let Ok(value) = session.evaluate(&probe_js(), true, 20.0) {
            if !value.is_null() {
                probe = value;
            }
        }
        if probe_str(&probe, "composerText").trim().is_empty() {
            session.close();
            return (true, format!("{label_cap} sent."));
        }
    }
    let (ready, new_probe) = await_ready(&mut session, session_id, 30.0);
    probe = new_probe;
    if !ready {
        session.close();
        return (
            false,
            "The conversation is still loading; not sending yet.".to_string(),
        );
    }
    if probe_str(&probe, "composerText").trim().is_empty() {
        session.close();
        return (true, format!("{label_cap} sent."));
    }
    let clicked = session
        .evaluate(&click_send_js(), true, 20.0)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    if clicked == "clicked" {
        for _ in 0..24 {
            std::thread::sleep(Duration::from_millis(250));
            if let Ok(value) = session.evaluate(&probe_js(), true, 20.0) {
                if !value.is_null() {
                    probe = value;
                }
            }
            if probe_str(&probe, "composerText").trim().is_empty() {
                session.close();
                return (true, format!("{label_cap} sent."));
            }
        }
    }
    session.close();
    (
        false,
        format!("The {label} was typed but not submitted."),
    )
}
