//! Drive the running WorkBuddy client after an account switch (deep links +
//! Chrome DevTools Protocol renderer automation).

use base64::Engine;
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

/// Live composer model selection of the open conversation (read-only).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LiveComposerModel {
    /// Real conversation id of the open chat; empty for a new/unsaved chat.
    pub conversation_id: String,
    /// Model id the composer's draft selection shows.
    pub model: String,
    /// Runtime model id the client resolved for the next send.
    pub runtime: String,
    /// True while the agent is generating in the visible conversation.
    pub streaming: bool,
}

/// Read-only probe of the composer's model selection (never changes it).
const COMPOSER_STATE_JS: &str = r#"
(async () => {
  const visible = (el) => {
    if (!el) return false;
    const rect = el.getBoundingClientRect();
    const style = window.getComputedStyle(el);
    return rect.width > 40 && rect.height > 8 &&
      style.visibility !== 'hidden' && style.display !== 'none' &&
      Number(style.opacity || '1') > 0.05;
  };
  const streaming = !!Array.from(document.querySelectorAll('button'))
    .find((b) => visible(b) && /stop|cancel/i.test(
      (b.getAttribute('aria-label') || '') + ' ' + (b.getAttribute('title') || '')));
  const holder = document.querySelector('[data-conversation-input-id]');
  const holderId = holder ? (holder.getAttribute('data-conversation-input-id') || '') : '';
  const base = location.href.slice(0, location.href.lastIndexOf('/') + 1);
  let m = null;
  try { m = await import(base + 'assets/src-DVx5CbQa.js'); } catch (e) {
    return { ok: false, code: 'api-unavailable', holderId, streaming };
  }
  const reg = m && m.V;
  if (!reg || typeof reg.list !== 'function' || typeof reg.getInput !== 'function') {
    return { ok: false, code: 'api-unavailable', holderId, streaming };
  }
  const names = reg.list() || [];
  let key = '';
  if (holderId && names.indexOf('conversation:' + holderId) >= 0) {
    key = 'conversation:' + holderId;
  } else {
    key = names.find((n) => String(n).startsWith('conversation:')) || '';
  }
  if (!key) return { ok: false, code: 'no-conversation', holderId, streaming };
  const api = reg.getInput(key);
  if (!api || typeof api.getDraft !== 'function') {
    return { ok: false, code: 'input-not-registered', holderId, streaming };
  }
  let model = '';
  try {
    const d = api.getDraft() || {};
    const sel = d.selections && d.selections.model ? d.selections.model : null;
    model = sel && sel.id ? String(sel.id) : '';
  } catch (e) {}
  let runtime = '';
  try {
    const p = api.getProviders ? api.getProviders() : null;
    const pm = p && p.model ? p.model : null;
    const rt = pm && pm.runtimeSelection ? pm.runtimeSelection.id : '';
    runtime = rt ? String(rt) : '';
  } catch (e) {}
  return {
    ok: true,
    code: 'ok',
    holderId,
    conversationId: key.slice('conversation:'.length),
    model,
    runtime,
    streaming,
  };
})()
"#;

fn parse_composer_state(value: &Value) -> Option<LiveComposerModel> {
    if !value.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    Some(LiveComposerModel {
        conversation_id: text("conversationId"),
        model: text("model"),
        runtime: text("runtime"),
        streaming: value
            .get("streaming")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

/// Read the open conversation's composer model selection from the running
/// client. Returns `None` when the debug port is not reachable or the client
/// is not on a conversation composer (home / new chat).
pub fn probe_composer_model(port: u16) -> Option<LiveComposerModel> {
    let page = cdp::wait_for_page(port, 0.3, 0.1)?;
    let ws_url = page
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)?
        .to_string();
    let mut session = CDPSession::new(&ws_url, 4.0).ok()?;
    let _ = session.call("Runtime.enable", None, 4.0);
    let value = session.evaluate(COMPOSER_STATE_JS, true, 6.0).ok();
    session.close();
    value.and_then(|v| parse_composer_state(&v))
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
    send_prompt_impl(prompt, session_id, port, timeout_secs, log, edition, "queued prompt", None)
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
    send_prompt_impl(prompt, session_id, port, timeout_secs, log, edition, "continue prompt", None)
}

/// Submit the continue prompt after making sure the composer uses `model_id`.
///
/// The router sets the conversation's model in the database before the client
/// restarts, but the client's own model selector only knows the free model ids:
/// when it opens a conversation whose model is a paid id (for example
/// `kimi-k3.2-flash-paid`) it resolves the selection to a free/default model
/// and the next send persists that free model — so a credit-mode account
/// switch would silently continue on free quota. Re-applying the target model
/// through the composer's own input API keeps the prompt (and the session) on
/// the paid model.
pub fn send_continue_prompt_on_model(
    prompt: &str,
    session_id: &str,
    model_id: &str,
    model_name: &str,
    port: u16,
    timeout_secs: f64,
    log: &mut dyn FnMut(&str),
    edition: &str,
) -> (bool, String) {
    let model = if model_id.trim().is_empty() {
        None
    } else {
        Some((model_id.trim(), model_name.trim()))
    };
    send_prompt_impl(prompt, session_id, port, timeout_secs, log, edition, "continue prompt", model)
}

/// Outcome of the composer model check / switch (`COMPOSER_MODEL_JS`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSwitchResult {
    pub ok: bool,
    pub code: String,
    pub from: String,
    pub model: String,
    pub runtime: String,
    pub message: String,
}

/// Switches the composer's selected model of the open conversation to the
/// target model (the same `set-model` action the client's own model selector
/// dispatches) and verifies it stuck.
const COMPOSER_MODEL_JS: &str = r#"
(async () => {
  const sid = __SID__;
  const want = __MODEL__;
  const wantName = __NAME__;
  const base = location.href.slice(0, location.href.lastIndexOf('/') + 1);
  let m;
  try { m = await import(base + 'assets/src-DVx5CbQa.js'); } catch (e) { return { ok: false, code: 'api-unavailable', message: String(e) }; }
  const reg = m && m.V;
  if (!reg || typeof reg.list !== 'function' || typeof reg.getInput !== 'function') {
    return { ok: false, code: 'api-unavailable', message: 'composer registry missing' };
  }
  const names = reg.list();
  const key = (sid && names.indexOf('conversation:' + sid) >= 0)
    ? ('conversation:' + sid)
    : names.find((n) => String(n).startsWith('conversation:'));
  if (!key) return { ok: false, code: 'input-not-registered', message: 'no conversation composer' };
  const api = reg.getInput(key);
  if (!api || typeof api.getDraft !== 'function') {
    return { ok: false, code: 'input-not-registered', message: 'composer API missing' };
  }
  const readDraft = () => {
    try {
      const d = api.getDraft() || {};
      const sel = d.selections && d.selections.model ? d.selections.model : null;
      return {
        id: sel && sel.id ? String(sel.id) : '',
        isThinking: sel && typeof sel.isThinking === 'boolean' ? sel.isThinking : undefined,
        reasoningEffort: sel && sel.reasoningEffort ? sel.reasoningEffort : undefined,
        sessionId: d.sessionId ? String(d.sessionId) : '',
      };
    } catch (e) { return { id: '', sessionId: '' }; }
  };
  const runtimeModel = () => {
    try {
      const p = api.getProviders ? api.getProviders() : null;
      const pm = p && p.model ? p.model : null;
      const rt = pm && pm.runtimeSelection ? pm.runtimeSelection.id : '';
      return rt ? String(rt) : '';
    } catch (e) { return ''; }
  };
  const before = readDraft();
  if (sid && before.sessionId && before.sessionId !== sid) {
    return { ok: false, code: 'session-mismatch', model: before.id, runtime: runtimeModel(), message: 'the open conversation is not the target conversation' };
  }
  if (before.id === want) return { ok: true, code: 'already', model: before.id, runtime: runtimeModel() };
  if (typeof api.setModel !== 'function') {
    return { ok: false, code: 'api-unavailable', model: before.id, runtime: runtimeModel(), message: 'api.setModel is missing' };
  }
  const sel = { id: want, name: wantName || want };
  sel.isThinking = typeof before.isThinking === 'boolean' ? before.isThinking : true;
  if (before.reasoningEffort) sel.reasoningEffort = before.reasoningEffort;
  else if (sel.isThinking) sel.reasoningEffort = 'high';
  try { api.setModel(sel); } catch (e) {
    return { ok: false, code: 'not-applied', model: before.id, runtime: runtimeModel(), message: String(e) };
  }
  for (let i = 0; i < 15; i++) {
    await new Promise((r) => setTimeout(r, 100));
    const now = readDraft();
    if (now.id === want) return { ok: true, code: 'switched', from: before.id, model: now.id, runtime: runtimeModel() };
  }
  const last = readDraft();
  return { ok: false, code: 'not-applied', from: before.id, model: last.id, runtime: runtimeModel(), message: 'the composer kept ' + last.id };
})()
"#;

fn composer_model_js(session_id: &str, model_id: &str, model_name: &str) -> String {
    let sid = serde_json::to_string(session_id).unwrap_or_else(|_| "\"\"".to_string());
    let model = serde_json::to_string(model_id).unwrap_or_else(|_| "\"\"".to_string());
    let name = serde_json::to_string(model_name).unwrap_or_else(|_| "\"\"".to_string());
    COMPOSER_MODEL_JS
        .replace("__SID__", &sid)
        .replace("__MODEL__", &model)
        .replace("__NAME__", &name)
}

fn parse_model_switch(value: &Value) -> ModelSwitchResult {
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    ModelSwitchResult {
        ok: value.get("ok").and_then(Value::as_bool).unwrap_or(false),
        code: text("code"),
        from: text("from"),
        model: text("model"),
        runtime: text("runtime"),
        message: text("message"),
    }
}

fn apply_composer_model(
    session: &mut CDPSession,
    session_id: &str,
    model_id: &str,
    model_name: &str,
) -> ModelSwitchResult {
    let js = composer_model_js(session_id, model_id, model_name);
    match session.evaluate(&js, true, 15.0) {
        Ok(value) => parse_model_switch(&value),
        Err(err) => ModelSwitchResult {
            ok: false,
            code: "probe-failed".to_string(),
            from: String::new(),
            model: String::new(),
            runtime: String::new(),
            message: err.to_string(),
        },
    }
}

fn log_model_switch(result: &ModelSwitchResult, model_name: &str, log: &mut dyn FnMut(&str)) -> bool {
    if result.ok {
        if result.code == "switched" {
            let from = if result.from.is_empty() {
                "another model".to_string()
            } else {
                result.from.clone()
            };
            log(&format!(
                "Conversation model set to {model_name} (was {from})."
            ));
        }
        return true;
    }
    log(&format!(
        "Warning: could not confirm the conversation model is {model_name} ({}: {}{}).",
        result.code,
        result.message,
        if result.model.is_empty() {
            String::new()
        } else {
            format!(", composer has {}", result.model)
        }
    ));
    false
}

/// After the client was relaunched on a target model, wait for the moved
/// conversation to open and make sure its composer uses `model_id`, so the
/// next message (typed by the user or sent by the router) runs on that model.
///
/// Used when no continue prompt is sent automatically: in credit mode the
/// client's model selector resolves a paid model id to a free/default model
/// when the conversation opens, and the next send would persist the free model.
pub fn ensure_conversation_model(
    session_id: &str,
    model_id: &str,
    model_name: &str,
    port: u16,
    timeout_secs: f64,
    log: &mut dyn FnMut(&str),
) -> (bool, String) {
    if session_id.trim().is_empty() || model_id.trim().is_empty() {
        return (false, "No conversation model to enforce.".to_string());
    }
    let deadline = Instant::now() + Duration::from_secs_f64(timeout_secs.max(5.0));
    let mut session: Option<CDPSession> = None;
    let mut last_probe = json!({});
    let mut mismatch_logged = false;
    while Instant::now() < deadline {
        if session.is_none() {
            if let Some(page) = cdp::wait_for_page(port, 1.0, 0.3) {
                if let Some(ws_url) = page.get("webSocketDebuggerUrl").and_then(Value::as_str) {
                    if let Ok(mut opened) = CDPSession::new(ws_url, 10.0) {
                        let _ = opened.call("Runtime.enable", None, 8.0);
                        session = Some(opened);
                    }
                }
            }
            if session.is_none() {
                std::thread::sleep(Duration::from_millis(400));
                continue;
            }
        }
        let current = session.as_mut().expect("session");
        match current.evaluate(&probe_js(), true, 15.0) {
            Ok(value) if !value.is_null() => last_probe = value,
            _ => {
                session = None;
                std::thread::sleep(Duration::from_millis(400));
                continue;
            }
        }
        if !probe_bool(&last_probe, "hasComposer") || !matches_target(&last_probe, session_id) {
            std::thread::sleep(Duration::from_millis(400));
            continue;
        }
        let result = apply_composer_model(current, session_id, model_id, model_name);
        if result.ok {
            let ok = log_model_switch(&result, model_name, log);
            if !result.runtime.is_empty() && result.runtime != model_id {
                log(&format!(
                    "Note: the client still reports {} as the runtime model; the next message will re-apply {model_name}.",
                    result.runtime
                ));
            }
            return (ok, format!("Conversation model is {model_name}."));
        }
        if result.code == "session-mismatch" {
            if !mismatch_logged {
                log("Waiting for the moved conversation to be the open chat before setting its model...");
                mismatch_logged = true;
            }
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        if result.code == "not-applied" || result.code == "probe-failed" {
            std::thread::sleep(Duration::from_millis(700));
            continue;
        }
        let ok = log_model_switch(&result, model_name, log);
        return (ok, format!("Could not set the conversation model to {model_name}."));
    }
    let msg = format!("Could not confirm the conversation model is {model_name} before the wait ended.");
    log(&msg);
    (false, msg)
}

/// Wait until the client has the target conversation open, idle and ready for
/// input (composer mounted, history hydrated, no running turn).
fn connect_ready_session(
    session_id: &str,
    port: u16,
    timeout_secs: f64,
    log: &mut dyn FnMut(&str),
    edition: &str,
    cont: bool,
) -> Result<(CDPSession, Value), String> {
    let conv = if cont {
        "The switched conversation"
    } else {
        "The conversation"
    };
    let deadline = Instant::now() + Duration::from_secs_f64(timeout_secs.max(10.0));
    let Some(page) = cdp::wait_for_page(port, timeout_secs.min(60.0), 0.5) else {
        return Err("The client debug endpoint did not become available.".to_string());
    };
    let Some(ws_url) = page
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return Err("The client debug endpoint did not become available.".to_string());
    };
    let Ok(mut session) = CDPSession::new(&ws_url, 15.0) else {
        return Err("Could not connect to the client debug endpoint.".to_string());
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
                return Err(format!("{conv} did not finish loading; not sending yet."));
            }
            return Err(format!(
                "{conv} did not open; not sending into another chat."
            ));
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
                        return Err("The client window disappeared.".to_string());
                    };
                    let Some(new_url) = new_page
                        .get("webSocketDebuggerUrl")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                    else {
                        return Err("The client window disappeared.".to_string());
                    };
                    let Ok(new_session) = CDPSession::new(&new_url, 15.0) else {
                        return Err("Could not reconnect to the client.".to_string());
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
                        if cont {
                            "Switched conversation"
                        } else {
                            "Target conversation"
                        }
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
            return Err(format!("{conv} is still loading; not sending yet."));
        }
    }
    Ok((session, probe))
}

fn send_prompt_impl(
    prompt: &str,
    session_id: &str,
    port: u16,
    timeout_secs: f64,
    log: &mut dyn FnMut(&str),
    edition: &str,
    label: &str,
    model: Option<(&str, &str)>,
) -> (bool, String) {
    let cont = label == "continue prompt";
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
    let (mut session, mut probe) =
        match connect_ready_session(session_id, port, timeout_secs, log, edition, cont) {
            Ok(found) => found,
            Err(msg) => return (false, msg),
        };

    // Keep the conversation on the router's target model (the paid model after
    // a credit-mode switch). The client resolves paid model ids to a free
    // model when it opens the conversation, so re-apply it through the
    // composer before the prompt is placed and again right before Enter.
    if let Some((model_id, model_name)) = model {
        let result = apply_composer_model(&mut session, session_id, model_id, model_name);
        log_model_switch(&result, model_name, log);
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

    if let Some((model_id, model_name)) = model {
        let result = apply_composer_model(&mut session, session_id, model_id, model_name);
        if result.code == "switched" {
            log(&format!("Conversation model re-applied: {model_name}."));
        } else if !result.ok {
            log(&format!(
                "Warning: the conversation model is not {model_name} before sending ({}).",
                result.code
            ));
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

// ---------------------------------------------------------------------------
// Rich prompts: attachments and quoted replies through the client's own
// composer input API (the same draft blocks, attachment upload and message
// quote references the WorkBuddy composer uses).
// ---------------------------------------------------------------------------

/// One ordered piece of an outgoing queued prompt.
#[derive(Debug, Clone)]
pub enum OutgoingPart {
    Text(String),
    Attachment {
        name: String,
        mime: String,
        data: Vec<u8>,
    },
    Quote {
        message_id: String,
        exact: String,
        start: Option<usize>,
        end: Option<usize>,
    },
}

/// Assistant reply currently rendered in the open conversation.
#[derive(Debug, Clone)]
pub struct ConversationMessage {
    pub message_id: String,
    pub preview: String,
    pub text: String,
    pub start: usize,
    pub end: usize,
}

/// Conversation id plus the assistant replies rendered in it.
#[derive(Debug, Clone)]
pub struct ConversationMessages {
    pub conversation_id: String,
    pub messages: Vec<ConversationMessage>,
}

const MESSAGES_PROBE_JS: &str = r#"
(() => {
  const limit = __LIMIT__;
  const visible = (el) => {
    if (!el) return false;
    const rect = el.getBoundingClientRect();
    const style = window.getComputedStyle(el);
    return rect.width > 40 && rect.height > 8 &&
      style.visibility !== 'hidden' && style.display !== 'none';
  };
  const holders = Array.from(document.querySelectorAll('[data-conversation-input-id]')).filter(visible);
  const holder = holders[0] || document.querySelector('[data-conversation-input-id]');
  const conversationId = holder ? (holder.getAttribute('data-conversation-input-id') || '') : '';
  const out = [];
  for (const el of Array.from(document.querySelectorAll('[data-message-id]'))) {
    if (el.getAttribute('data-message-processing') === 'true' || el.classList.contains('cr-agent--processing')) continue;
    const content = el.querySelector('[data-assistant-content]');
    if (!content) continue;
    const raw = content.textContent || '';
    const text = raw.trim();
    if (!text) continue;
    const start = raw.indexOf(text);
    const preview = text.replace(/\s+/g, ' ').trim().slice(0, 240);
    out.push({
      messageId: el.getAttribute('data-message-id') || '',
      text,
      start: start < 0 ? 0 : start,
      end: (start < 0 ? 0 : start) + text.length,
      preview,
    });
  }
  return { conversationId, messages: out.slice(-limit) };
})()
"#;

/// Read the assistant replies rendered in the open conversation.
pub fn probe_messages(port: u16, limit: usize) -> Result<ConversationMessages, String> {
    let page = cdp::wait_for_page(port, 0.8, 0.2).ok_or_else(|| {
        "WorkBuddy's debug endpoint is not reachable. Open the chat you want to quote from, or use 'Restart client with automation'."
            .to_string()
    })?;
    let Some(ws_url) = page
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return Err("The client debug endpoint did not expose a page.".to_string());
    };
    let mut session = CDPSession::new(&ws_url, 8.0)
        .map_err(|e| format!("Could not connect to the client debug endpoint: {e}"))?;
    let _ = session.call("Runtime.enable", None, 8.0);
    let js = MESSAGES_PROBE_JS.replace("__LIMIT__", &limit.clamp(1, 200).to_string());
    let value = session.evaluate(&js, true, 12.0);
    session.close();
    let value = value.map_err(|e| format!("Could not read the conversation: {e}"))?;
    let conversation_id = value
        .get("conversationId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if conversation_id.is_empty() || conversation_id.starts_with("__") {
        return Err("No open conversation was detected in WorkBuddy.".to_string());
    }
    let messages = value
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|m| {
            let message_id = m
                .get("messageId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let text = m.get("text").and_then(Value::as_str).unwrap_or("").to_string();
            if message_id.is_empty() || text.is_empty() {
                return None;
            }
            Some(ConversationMessage {
                message_id,
                preview: m.get("preview").and_then(Value::as_str).unwrap_or("").to_string(),
                text,
                start: m.get("start").and_then(Value::as_u64).unwrap_or(0) as usize,
                end: m.get("end").and_then(Value::as_u64).unwrap_or(0) as usize,
            })
        })
        .collect();
    Ok(ConversationMessages {
        conversation_id,
        messages,
    })
}

/// Text the user selected inside a WorkBuddy reply ("Add to conversation").
#[derive(Debug, Clone)]
pub struct ComposerSelection {
    pub message_id: String,
    pub conversation_id: String,
    pub exact: String,
    pub start: usize,
    pub end: usize,
    pub preview: String,
}

/// Reads the live DOM selection when it sits inside one assistant reply.
const SELECTION_PROBE_JS: &str = r#"
(() => {
  const sel = window.getSelection ? window.getSelection() : null;
  if (!sel || sel.isCollapsed || !sel.rangeCount) return { selection: null };
  const range = sel.getRangeAt(0);
  // WorkBuddy overrides Selection#toString, so read the text from the range.
  const exact = range.toString();
  if (!exact || !exact.trim()) return { selection: null };
  const elementOf = (n) => (n && n.nodeType === 1 ? n : (n ? n.parentElement : null));
  const startEl = elementOf(range.startContainer);
  const endEl = elementOf(range.endContainer);
  if (!startEl || !endEl) return { selection: null };
  const msgEl = startEl.closest ? startEl.closest('[data-message-id]') : null;
  const endMsgEl = endEl.closest ? endEl.closest('[data-message-id]') : null;
  if (!msgEl || !endMsgEl || msgEl !== endMsgEl) return { selection: null };
  const content = msgEl.querySelector('[data-assistant-content]');
  if (!content || !content.contains(range.startContainer)) return { selection: null };
  const pre = document.createRange();
  pre.selectNodeContents(content);
  try { pre.setEnd(range.startContainer, range.startOffset); } catch (e) { return { selection: null }; }
  const start = pre.toString().length;
  const holder = document.querySelector('[data-conversation-input-id]');
  return {
    selection: {
      messageId: msgEl.getAttribute('data-message-id') || '',
      conversationId: holder ? (holder.getAttribute('data-conversation-input-id') || '') : '',
      exact: exact,
      start: start,
      end: start + exact.length,
      preview: exact.replace(/\s+/g, ' ').trim().slice(0, 240),
    },
  };
})()
"#;

/// Read the text the user currently has selected in a WorkBuddy reply.
/// Returns `Ok(None)` when there is no usable selection (nothing selected,
/// selection outside an assistant reply, or several messages selected).
pub fn probe_selection(port: u16) -> Result<Option<ComposerSelection>, String> {
    let page = cdp::wait_for_page(port, 0.8, 0.2).ok_or_else(|| {
        "WorkBuddy's debug endpoint is not reachable. Open the chat you want to quote from, or use 'Restart client with automation'."
            .to_string()
    })?;
    let Some(ws_url) = page
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return Err("The client debug endpoint did not expose a page.".to_string());
    };
    let mut session = CDPSession::new(&ws_url, 8.0)
        .map_err(|e| format!("Could not connect to the client debug endpoint: {e}"))?;
    let _ = session.call("Runtime.enable", None, 8.0);
    let value = session.evaluate(SELECTION_PROBE_JS, true, 8.0);
    session.close();
    let value = value.map_err(|e| format!("Could not read the selection: {e}"))?;
    Ok(parse_selection(&value))
}

fn parse_selection(value: &Value) -> Option<ComposerSelection> {
    let sel = value.get("selection")?.as_object()?;
    let message_id = sel.get("messageId").and_then(Value::as_str).unwrap_or("");
    let exact = sel.get("exact").and_then(Value::as_str).unwrap_or("");
    if message_id.is_empty() || exact.trim().is_empty() {
        return None;
    }
    Some(ComposerSelection {
        message_id: message_id.to_string(),
        conversation_id: sel
            .get("conversationId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        exact: exact.to_string(),
        start: sel.get("start").and_then(Value::as_u64).unwrap_or(0) as usize,
        end: sel.get("end").and_then(Value::as_u64).unwrap_or(0) as usize,
        preview: sel.get("preview").and_then(Value::as_str).unwrap_or("").to_string(),
    })
}

fn build_rich_spec(session_id: &str, parts: &[OutgoingPart]) -> Value {
    let mut attachments: Vec<Value> = Vec::new();
    let mut quotes: Vec<Value> = Vec::new();
    let mut segments: Vec<Value> = Vec::new();
    for part in parts {
        match part {
            OutgoingPart::Text(text) => {
                segments.push(json!({ "kind": "text", "text": text }));
            }
            OutgoingPart::Attachment { name, mime, data } => {
                let index = attachments.len();
                let b64 = base64::engine::general_purpose::STANDARD.encode(data);
                attachments.push(json!({ "name": name, "mime": mime, "b64": b64 }));
                segments.push(json!({ "kind": "attachment", "index": index }));
            }
            OutgoingPart::Quote {
                message_id,
                exact,
                start,
                end,
            } => {
                let index = quotes.len();
                quotes.push(json!({
                    "messageId": message_id,
                    "exact": exact,
                    "start": start,
                    "end": end,
                }));
                segments.push(json!({ "kind": "quote", "index": index }));
            }
        }
    }
    json!({
        "sessionId": session_id,
        "attachments": attachments,
        "quotes": quotes,
        "segments": segments,
    })
}

const RICH_SEND_JS: &str = r#"
(async () => {
  const base = location.href.slice(0, location.href.lastIndexOf('/') + 1);
  const spec = __SPEC__;
  const fail = (code, message) => ({ ok: false, code: code, message: message || code });
  let m, ctrl;
  try {
    m = await import(base + 'assets/src-DVx5CbQa.js');
    ctrl = await import(base + 'assets/use-claw-control-Dx50et1B.js');
  } catch (e) {
    return fail('api-unavailable', 'The client composer API could not be loaded: ' + e);
  }
  const reg = m && m.V;
  if (!reg || typeof reg.getInput !== 'function') {
    return fail('api-unavailable', 'The client composer API is not available.');
  }
  let api = null;
  if (spec.paste) {
    const names = reg.list();
    const conv = names.find((n) => n.startsWith('conversation:'));
    const name = conv || names.find((n) => n === 'home-new-task-input') || names[0];
    if (name) api = reg.getInput(name);
  } else {
    api = reg.getInput('conversation:' + spec.sessionId);
  }
  if (!api || typeof api.setBlocks !== 'function' || typeof api.getDraft !== 'function' || typeof api.send !== 'function') {
    return fail('input-not-registered', 'The target conversation input is not registered in the client.');
  }
  const draft0 = api.getDraft();
  if (!spec.paste && draft0.sessionId !== spec.sessionId) {
    return fail('session-mismatch', 'The open conversation does not match the queue target.');
  }
  const textOf = (blocks) => (blocks || []).filter((b) => b && b.type === 'text').map((b) => b.text || '').join('');
  if (textOf(draft0.content && draft0.content.blocks).trim().length > 0) {
    return fail('composer-not-empty', 'The WorkBuddy composer already contains text; leaving it untouched.');
  }
  try {
    for (const r of (draft0.references || [])) api.removeReference(r.id, 'user-dismiss');
  } catch (e) {}
  api.setBlocks([]);

  // 1. Attach files through the client's own attachment provider (upload / inline).
  const attachedIds = [];
  for (const a of spec.attachments) {
    if (typeof ctrl.Ky !== 'function') {
      return fail('api-unavailable', 'The client attachment helper is not available.');
    }
    const bin = atob(a.b64);
    const arr = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) arr[i] = bin.charCodeAt(i);
    const file = new File([arr], a.name, { type: a.mime || 'application/octet-stream' });
    const got = [];
    let ok = false;
    try {
      ok = await ctrl.Ky(api, [file], () => true, (b) => got.push(b));
    } catch (e) {
      return fail('attach-failed', 'Could not attach ' + a.name + ': ' + e);
    }
    if (!ok) return fail('attach-failed', 'Could not attach ' + a.name + '.');
    const blockId = got[0] && got[0]._meta && got[0]._meta.blockId;
    if (!blockId) return fail('attach-failed', 'The attachment block for ' + a.name + ' is missing.');
    attachedIds.push(blockId);
  }

  // 2. Wait until every attachment finished processing.
  let blocks = [];
  const deadline = Date.now() + 180000;
  if (attachedIds.length) {
    for (;;) {
      const d = api.getDraft();
      blocks = (d.content && d.content.blocks) || [];
      let pending = 0;
      let failed = null;
      for (const id of attachedIds) {
        const b = blocks.find((x) => x && x._meta && x._meta.blockId === id);
        if (!b) { pending++; continue; }
        const st = b._meta.blockStatus;
        if (st === 'failed') failed = b._meta.error || 'processing failed';
        else if (st && st !== 'completed' && st !== 'done') pending++;
      }
      if (!pending) {
        if (failed) return fail('attach-failed', 'An attachment failed to process: ' + failed);
        break;
      }
      if (Date.now() > deadline) return fail('attach-timeout', 'Timed out waiting for the attachments to upload.');
      await new Promise((r) => setTimeout(r, 250));
    }
  }
  const blockById = {};
  for (const b of blocks) {
    const id = b && b._meta && b._meta.blockId;
    if (id) blockById[id] = b;
  }

  // 3. Build the ordered document: text runs, attachments, message quotes.
  const finalBlocks = [];
  const refs = [];
  for (const seg of spec.segments) {
    if (seg.kind === 'text') {
      const t = seg.text || '';
      if (!t) continue;
      const last = finalBlocks[finalBlocks.length - 1];
      if (last && last.type === 'text') last.text = (last.text || '') + t;
      else finalBlocks.push({ type: 'text', text: t });
    } else if (seg.kind === 'attachment') {
      const b = blockById[attachedIds[seg.index]];
      if (!b) return fail('attach-missing', 'An attached file disappeared from the composer.');
      finalBlocks.push(b);
    } else if (seg.kind === 'quote') {
      const q = spec.quotes[seg.index] || {};
      const exact = q.exact || '';
      const rid = 'message-quote-' + (crypto.randomUUID ? crypto.randomUUID() : (Date.now() + '-' + Math.random().toString(16).slice(2)));
      const preview = exact.length > 30 ? exact.slice(0, 30) + '\u2026' : exact;
      const meta = { kind: 'text', messageId: q.messageId || undefined, exact: exact };
      if (typeof q.start === 'number') { meta.start = q.start; meta.end = q.end; }
      const dmeta = {
        blockId: rid, referenceId: rid, displayAsPhrase: true, displayAsContext: false,
        displayText: preview, type: 'message-quote', messageQuote: true, messageQuoteKind: 'text',
        messageQuoteReferenceId: rid, sourceMessageId: q.messageId || undefined, originalText: exact,
      };
      if (typeof q.start === 'number') { dmeta.messageQuoteStart = q.start; dmeta.messageQuoteEnd = q.end; }
      const display = { type: 'resource_link', uri: 'message-quote://' + rid, name: preview, _meta: dmeta };
      const cdata = exact.replace(/\]\]>/g, ']]]]><![CDATA[>');
      const promptText = '<message_quote type="text"' + (q.messageId ? ' source_message_id="' + q.messageId + '"' : '') +
        '> <original_text><![CDATA[' + cdata + ']]></original_text> </message_quote>';
      refs.push({
        id: rid, type: 'quote',
        source: { kind: 'message', uri: q.messageId ? 'conversation-message://' + q.messageId : undefined, range: typeof q.start === 'number' ? { start: q.start, end: q.end } : undefined, raw: meta },
        display: { preview: preview, title: exact, variant: 'message-quote-text' },
        payload: { displayBlocks: [display], promptText: promptText, meta: { messageQuote: meta } },
        behavior: { removable: true },
        createdAt: Date.now(),
      });
      finalBlocks.push(display);
    }
  }
  if (finalBlocks.length === 0) return fail('empty', 'Nothing to send.');

  // 4. Place the document in the composer, then send it like the send button does.
  api.setBlocks(finalBlocks);
  for (const r of refs) api.addReference(r);
  const check = api.getDraft();
  const checkBlocks = (check.content && check.content.blocks) || [];
  if (!textOf(checkBlocks).trim().length && !checkBlocks.some((b) => b && b.type !== 'text')) {
    return fail('not-applied', 'The prompt could not be placed in the composer.');
  }
  if (refs.length && (check.references || []).length < refs.length) {
    return fail('not-applied', 'The quoted reply could not be added to the composer.');
  }
  __FINISH__
})()
"#;

const FINISH_SEND_RICH: &str = r#"
  let res;
  try {
    res = await api.send();
  } catch (e) {
    return fail('send-failed', 'Sending failed: ' + e);
  }
  if (res && res.ok) return { ok: true, code: 'sent', blocks: finalBlocks.length, refs: refs.length };
  const code = (res && (res.code || res.reason)) || 'send-failed';
  return fail(code, 'The client did not send the prompt (' + code + ').');
"#;

const FINISH_PASTE_RICH: &str = r#"
  try { if (api.focus) api.focus(); } catch (e) {}
  return { ok: true, code: 'pasted', blocks: finalBlocks.length, refs: refs.length };
"#;

fn rich_send_js(spec_json: &str) -> String {
    RICH_SEND_JS
        .replace("__SPEC__", spec_json)
        .replace("__FINISH__", FINISH_SEND_RICH)
}

fn rich_paste_js(spec_json: &str) -> String {
    RICH_SEND_JS
        .replace("__SPEC__", spec_json)
        .replace("__FINISH__", FINISH_PASTE_RICH)
}

/// Connect to the client's page target without waiting for a specific
/// conversation (used by the paste-to-composer actions).
fn connect_open_page(port: u16, timeout_secs: f64) -> Result<CDPSession, String> {
    let page = cdp::wait_for_page(port, timeout_secs.min(30.0), 0.3).ok_or_else(|| {
        "WorkBuddy's debug endpoint is not reachable. Open WorkBuddy with automation (or press 'Restart client with automation' in the Prompt Queue tab)."
            .to_string()
    })?;
    let Some(ws_url) = page
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return Err("The client debug endpoint did not expose a page.".to_string());
    };
    let mut session = CDPSession::new(&ws_url, 15.0)
        .map_err(|e| format!("Could not connect to the client debug endpoint: {e}"))?;
    let _ = session.call("Runtime.enable", None, 10.0);
    Ok(session)
}

fn finish_result(result: Result<Value, cdp::CDPError>) -> (bool, String) {
    match result {
        Ok(value) => {
            if value.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                let code = value
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("ok");
                let message = if code == "pasted" {
                    "Pasted into WorkBuddy's prompt box (not sent).".to_string()
                } else {
                    "Queued prompt sent.".to_string()
                };
                (true, message)
            } else {
                let code = value
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("send-failed");
                let message = value
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("The client refused the request.");
                (false, format!("{message} [{code}]"))
            }
        }
        Err(err) => (
            false,
            format!("Debug protocol error while driving the client: {err}"),
        ),
    }
}

/// Send a queued prompt that carries attachments or quoted replies.
pub fn send_parts(
    parts: &[OutgoingPart],
    session_id: &str,
    port: u16,
    timeout_secs: f64,
    log: &mut dyn FnMut(&str),
    edition: &str,
) -> (bool, String) {
    let rich = parts
        .iter()
        .any(|p| !matches!(p, OutgoingPart::Text(_)));
    if !rich {
        let text = parts
            .iter()
            .filter_map(|p| match p {
                OutgoingPart::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        return send_prompt_impl(
            &text,
            session_id,
            port,
            timeout_secs,
            log,
            edition,
            "queued prompt",
            None,
        );
    }
    let (mut session, _probe) =
        match connect_ready_session(session_id, port, timeout_secs, log, edition, false) {
            Ok(found) => found,
            Err(msg) => return (false, msg),
        };
    let spec = build_rich_spec(session_id, parts);
    let spec_json = serde_json::to_string(&spec).unwrap_or_else(|_| "{}".to_string());
    let result = session.evaluate(&rich_send_js(&spec_json), true, timeout_secs.max(120.0));
    session.close();
    finish_result(result)
}

/// Paste a queued prompt (text, attachments, quoted replies — in order) into
/// the currently open WorkBuddy prompt box WITHOUT sending it, so it can be
/// edited in the client first.
pub fn paste_parts(parts: &[OutgoingPart], port: u16, timeout_secs: f64) -> (bool, String) {
    let mut session = match connect_open_page(port, timeout_secs) {
        Ok(session) => session,
        Err(msg) => return (false, msg),
    };
    let mut spec = build_rich_spec("", parts);
    spec["paste"] = json!(true);
    let spec_json = serde_json::to_string(&spec).unwrap_or_else(|_| "{}".to_string());
    let result = session.evaluate(&rich_paste_js(&spec_json), true, timeout_secs.max(60.0));
    session.close();
    finish_result(result)
}

// ---------------------------------------------------------------------------
// Copy from WorkBuddy: take the draft out of the client's own prompt box and
// replay it into the target conversation when the queued prompt is sent.
// ---------------------------------------------------------------------------

/// Draft captured from WorkBuddy's own prompt box.
#[derive(Debug, Clone)]
pub struct TakenDraft {
    /// Registry name of the composer it came from (`conversation:<id>` or
    /// `home-new-task-input`).
    pub composer: String,
    pub session_id: String,
    pub blocks: Vec<Value>,
    pub references: Vec<Value>,
}

const TAKE_DRAFT_JS: &str = r#"
(async () => {
  const base = location.href.slice(0, location.href.lastIndexOf('/') + 1);
  let m;
  try {
    m = await import(base + 'assets/src-DVx5CbQa.js');
  } catch (e) {
    return { ok: false, code: 'api-unavailable', message: 'The client composer API could not be loaded: ' + e };
  }
  const reg = m && m.V;
  if (!reg || typeof reg.list !== 'function' || typeof reg.getInput !== 'function') {
    return { ok: false, code: 'api-unavailable', message: 'The client composer API is not available.' };
  }
  const names = reg.list();
  const conv = names.find((n) => n.startsWith('conversation:'));
  const name = conv || names.find((n) => n === 'home-new-task-input') || names[0];
  if (!name) {
    return { ok: false, code: 'no-composer', message: 'No WorkBuddy prompt box is open.' };
  }
  const api = reg.getInput(name);
  if (!api || typeof api.getDraft !== 'function') {
    return { ok: false, code: 'no-composer', message: 'No WorkBuddy prompt box is open.' };
  }
  const draft = api.getDraft();
  const blocks = ((draft && draft.content && draft.content.blocks) || []).filter(
    (b) => b && !(b.type === 'text' && !String(b.text || '').trim())
  );
  const references = (draft && draft.references) || [];
  if (!blocks.length && !references.length) {
    return { ok: false, code: 'empty', message: 'The WorkBuddy prompt box is empty.' };
  }
  const pending = blocks.some((b) => b._meta && b._meta.blockStatus && b._meta.blockStatus !== 'completed' && b._meta.blockStatus !== 'done');
  if (pending) {
    return { ok: false, code: 'processing', message: 'WorkBuddy is still processing an attachment; wait a moment and copy again.' };
  }
  // Move the prompt into Quest's queue: clear the client's composer so the
  // queue can drive it without leftovers.
  try {
    api.setBlocks([]);
    for (const r of references) {
      if (r && r.id) api.removeReference(r.id, 'user-dismiss');
    }
  } catch (e) {}
  return {
    ok: true,
    composer: name,
    sessionId: (draft && draft.sessionId) || '',
    blocks: blocks,
    references: references,
  };
})()
"#;

/// Take the draft currently in WorkBuddy's prompt box (text, attachments,
/// quoted replies, in the client's own order) and clear the box.
pub fn take_composer_draft(port: u16) -> Result<TakenDraft, String> {
    let page = cdp::wait_for_page(port, 0.8, 0.2).ok_or_else(|| {
        "WorkBuddy's debug endpoint is not reachable. Open the chat whose prompt box you want to copy, or use 'Restart client with automation' in the Prompt Queue tab (or start WorkBuddy with WORKBUDDY_REMOTE_DEBUGGING_PORT=9333)."
            .to_string()
    })?;
    let Some(ws_url) = page
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return Err("The client debug endpoint did not expose a page.".to_string());
    };
    let mut session = CDPSession::new(&ws_url, 8.0)
        .map_err(|e| format!("Could not connect to the client debug endpoint: {e}"))?;
    let _ = session.call("Runtime.enable", None, 8.0);
    let value = session.evaluate(TAKE_DRAFT_JS, true, 25.0);
    session.close();
    let value = value.map_err(|e| format!("Could not read the WorkBuddy prompt box: {e}"))?;
    if !value.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        let code = value
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("copy-failed");
        let message = value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Could not copy the WorkBuddy prompt box.");
        return Err(format!("{message} [{code}]"));
    }
    let blocks = value
        .get("blocks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let references = value
        .get("references")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if blocks.is_empty() && references.is_empty() {
        return Err("The WorkBuddy prompt box is empty.".to_string());
    }
    Ok(TakenDraft {
        composer: value
            .get("composer")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        session_id: value
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        blocks,
        references,
    })
}

const RAW_SEND_JS: &str = r#"
(async () => {
  const base = location.href.slice(0, location.href.lastIndexOf('/') + 1);
  const spec = __SPEC__;
  const fail = (code, message) => ({ ok: false, code: code, message: message || code });
  let m;
  try {
    m = await import(base + 'assets/src-DVx5CbQa.js');
  } catch (e) {
    return fail('api-unavailable', 'The client composer API could not be loaded: ' + e);
  }
  const reg = m && m.V;
  if (!reg || typeof reg.getInput !== 'function') {
    return fail('api-unavailable', 'The client composer API is not available.');
  }
  let api = null;
  if (spec.paste) {
    const names = reg.list();
    const conv = names.find((n) => n.startsWith('conversation:'));
    const name = conv || names.find((n) => n === 'home-new-task-input') || names[0];
    if (name) api = reg.getInput(name);
  } else {
    api = reg.getInput('conversation:' + spec.sessionId);
  }
  if (!api || typeof api.setBlocks !== 'function' || typeof api.getDraft !== 'function' || typeof api.send !== 'function') {
    return fail('input-not-registered', 'The target conversation input is not registered in the client.');
  }
  const draft0 = api.getDraft();
  if (!spec.paste && draft0.sessionId !== spec.sessionId) {
    return fail('session-mismatch', 'The open conversation does not match the queue target.');
  }
  const textOf = (blocks) => (blocks || []).filter((b) => b && b.type === 'text').map((b) => b.text || '').join('');
  if (textOf(draft0.content && draft0.content.blocks).trim().length > 0) {
    return fail('composer-not-empty', 'The WorkBuddy composer already contains text; leaving it untouched.');
  }
  try {
    for (const r of (draft0.references || [])) api.removeReference(r.id, 'user-dismiss');
  } catch (e) {}
  api.setBlocks(spec.blocks || []);
  for (const r of (spec.references || [])) {
    try { api.addReference(r); } catch (e) {}
  }
  const check = api.getDraft();
  const checkBlocks = (check.content && check.content.blocks) || [];
  if (!textOf(checkBlocks).trim().length && !checkBlocks.some((b) => b && b.type !== 'text')) {
    return fail('not-applied', 'The prompt could not be placed in the composer.');
  }
  __FINISH__
})()
"#;

const FINISH_SEND_RAW: &str = r#"
  let res;
  try {
    res = await api.send();
  } catch (e) {
    return fail('send-failed', 'Sending failed: ' + e);
  }
  if (res && res.ok) {
    return { ok: true, code: 'sent', blocks: checkBlocks.length, refs: (check.references || []).length };
  }
  const code = (res && (res.code || res.reason)) || 'send-failed';
  return fail(code, 'The client did not send the prompt (' + code + ').');
"#;

const FINISH_PASTE_RAW: &str = r#"
  try { if (api.focus) api.focus(); } catch (e) {}
  return { ok: true, code: 'pasted', blocks: checkBlocks.length, refs: (check.references || []).length };
"#;

fn raw_send_js(spec_json: &str) -> String {
    RAW_SEND_JS
        .replace("__SPEC__", spec_json)
        .replace("__FINISH__", FINISH_SEND_RAW)
}

fn raw_paste_js(spec_json: &str) -> String {
    RAW_SEND_JS
        .replace("__SPEC__", spec_json)
        .replace("__FINISH__", FINISH_PASTE_RAW)
}

/// Replay a draft captured from WorkBuddy's own prompt box into the target
/// conversation and send it through the client's send action.
pub fn send_raw_draft(
    draft: &crate::prompt_queue::RawDraft,
    session_id: &str,
    port: u16,
    timeout_secs: f64,
    log: &mut dyn FnMut(&str),
    edition: &str,
) -> (bool, String) {
    if draft.is_empty() {
        return (false, "The captured prompt is empty.".to_string());
    }
    let (mut session, _probe) =
        match connect_ready_session(session_id, port, timeout_secs, log, edition, false) {
            Ok(found) => found,
            Err(msg) => return (false, msg),
        };
    let spec = json!({
        "sessionId": session_id,
        "blocks": draft.blocks,
        "references": draft.references,
    });
    let spec_json = serde_json::to_string(&spec).unwrap_or_else(|_| "{}".to_string());
    let js = raw_send_js(&spec_json);
    let result = session.evaluate(&js, true, timeout_secs.max(120.0));
    session.close();
    finish_result(result)
}

/// Replay a draft captured from WorkBuddy's composer into the currently open
/// prompt box WITHOUT sending it (so it can be edited in the client first).
pub fn paste_raw_draft(
    draft: &crate::prompt_queue::RawDraft,
    port: u16,
    timeout_secs: f64,
) -> (bool, String) {
    if draft.is_empty() {
        return (false, "The captured prompt is empty.".to_string());
    }
    let mut session = match connect_open_page(port, timeout_secs) {
        Ok(session) => session,
        Err(msg) => return (false, msg),
    };
    let spec = json!({
        "paste": true,
        "sessionId": "",
        "blocks": draft.blocks,
        "references": draft.references,
    });
    let spec_json = serde_json::to_string(&spec).unwrap_or_else(|_| "{}".to_string());
    let result = session.evaluate(&raw_paste_js(&spec_json), true, timeout_secs.max(60.0));
    session.close();
    finish_result(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rich_spec_keeps_document_order_and_indexes() {
        let parts = vec![
            OutgoingPart::Text("first ".into()),
            OutgoingPart::Attachment {
                name: "note.txt".into(),
                mime: "text/plain".into(),
                data: b"hello".to_vec(),
            },
            OutgoingPart::Quote {
                message_id: "m-1".into(),
                exact: "quoted text".into(),
                start: Some(3),
                end: Some(14),
            },
            OutgoingPart::Text("after".into()),
        ];
        let spec = build_rich_spec("conv-9", &parts);
        assert_eq!(spec["sessionId"], "conv-9");
        let segs = spec["segments"].as_array().unwrap();
        assert_eq!(segs.len(), 4);
        assert_eq!(segs[0]["kind"], "text");
        assert_eq!(segs[0]["text"], "first ");
        assert_eq!(segs[1]["kind"], "attachment");
        assert_eq!(segs[1]["index"], 0);
        assert_eq!(segs[2]["kind"], "quote");
        assert_eq!(segs[2]["index"], 0);
        assert_eq!(segs[3]["kind"], "text");
        let att = &spec["attachments"][0];
        assert_eq!(att["name"], "note.txt");
        assert_eq!(att["b64"], "aGVsbG8=");
        let quote = &spec["quotes"][0];
        assert_eq!(quote["messageId"], "m-1");
        assert_eq!(quote["exact"], "quoted text");
        assert_eq!(quote["start"], 3);
        assert_eq!(quote["end"], 14);
    }

    #[test]
    fn rich_send_js_embeds_the_spec() {
        let spec = build_rich_spec("c1", &[OutgoingPart::Text("hi".into())]);
        let js = rich_send_js(&serde_json::to_string(&spec).unwrap());
        assert!(js.contains("\"sessionId\":\"c1\""));
        assert!(js.contains("api.send()"));
        assert!(js.contains("ctrl.Ky"));
        assert!(!js.contains("__SPEC__"));
    }

    #[test]
    fn paste_js_variants_place_the_prompt_without_sending() {
        let spec = json!({"paste": true, "sessionId": "", "blocks": [{"type": "text", "text": "hi"}], "references": []});
        let js = raw_paste_js(&serde_json::to_string(&spec).unwrap());
        assert!(js.contains("\"paste\":true"));
        assert!(js.contains("api.setBlocks(spec.blocks"));
        assert!(js.contains("code: 'pasted'"));
        assert!(!js.contains("api.send()"), "paste must never send");
        let parts = vec![OutgoingPart::Text("hello".into())];
        let mut rich_spec = build_rich_spec("", &parts);
        rich_spec["paste"] = json!(true);
        let js = rich_paste_js(&serde_json::to_string(&rich_spec).unwrap());
        assert!(js.contains("code: 'pasted'"));
        assert!(!js.contains("api.send()"), "paste must never send");
        // The send variants still send.
        assert!(rich_send_js(&serde_json::to_string(&rich_spec).unwrap()).contains("api.send()"));
    }

    #[test]
    fn raw_send_js_embeds_blocks_and_references() {
        let draft = crate::prompt_queue::RawDraft {
            composer: "conversation:abc".into(),
            blocks: vec![json!({"type": "text", "text": "hi"})],
            references: vec![json!({"id": "r1"})],
        };
        let spec = json!({"sessionId": "abc", "blocks": draft.blocks, "references": draft.references});
        let js = raw_send_js(&serde_json::to_string(&spec).unwrap());
        assert!(js.contains("\"sessionId\":\"abc\""));
        assert!(js.contains("\"references\":[{\"id\":\"r1\"}]"));
        assert!(js.contains("api.setBlocks(spec.blocks"));
        assert!(js.contains("api.addReference(r)"));
        assert!(js.contains("api.send()"));
        assert!(!js.contains("__SPEC__"));
    }

    #[test]
    fn take_draft_js_prefers_the_conversation_composer() {
        assert!(TAKE_DRAFT_JS.contains("startsWith('conversation:')"));
        assert!(TAKE_DRAFT_JS.contains("home-new-task-input"));
        assert!(TAKE_DRAFT_JS.contains("api.getDraft()"));
        assert!(TAKE_DRAFT_JS.contains("api.setBlocks([])"));
        assert!(TAKE_DRAFT_JS.contains("removeReference"));
        assert!(TAKE_DRAFT_JS.contains("blockStatus"));
    }

    #[test]
    fn messages_probe_selects_rendered_assistant_content() {
        let js = MESSAGES_PROBE_JS.replace("__LIMIT__", "40");
        assert!(js.contains("const limit = 40;"));
        assert!(js.contains("data-assistant-content"));
        assert!(js.contains("data-message-processing"));
    }

    #[test]
    fn selection_probe_reads_the_selection_inside_one_reply() {
        assert!(SELECTION_PROBE_JS.contains("getSelection"));
        assert!(SELECTION_PROBE_JS.contains("isCollapsed"));
        assert!(SELECTION_PROBE_JS.contains("data-message-id"));
        assert!(SELECTION_PROBE_JS.contains("data-assistant-content"));
        assert!(SELECTION_PROBE_JS.contains("data-conversation-input-id"));
        assert!(SELECTION_PROBE_JS.contains("setEnd(range.startContainer, range.startOffset)"));
        // WorkBuddy overrides Selection#toString, so the text must come from the range.
        assert!(SELECTION_PROBE_JS.contains("range.toString()"));
        assert!(!SELECTION_PROBE_JS.contains("sel.toString()"));
    }

    #[test]
    fn parse_selection_requires_a_message_and_text() {
        let full = json!({
            "selection": {
                "messageId": "m-1",
                "conversationId": "c-1",
                "exact": "quoted words",
                "start": 12,
                "end": 24,
                "preview": "quoted words"
            }
        });
        let parsed = parse_selection(&full).expect("selection");
        assert_eq!(parsed.message_id, "m-1");
        assert_eq!(parsed.conversation_id, "c-1");
        assert_eq!(parsed.exact, "quoted words");
        assert_eq!(parsed.start, 12);
        assert_eq!(parsed.end, 24);

        assert!(parse_selection(&json!({"selection": null})).is_none());
        assert!(parse_selection(&json!({})).is_none());
        assert!(
            parse_selection(&json!({"selection": {"messageId": "", "exact": "x"}})).is_none()
        );
        assert!(
            parse_selection(&json!({"selection": {"messageId": "m-1", "exact": "   "}})).is_none()
        );
    }

    #[test]
    fn composer_model_js_switches_the_composer_selection_without_sending() {
        let js = composer_model_js("30ab005d-2661", "kimi-k3.2-flash-paid", "Kimi-K3.2-Flash (Credits)");
        assert!(js.contains("\"kimi-k3.2-flash-paid\""), "{js}");
        assert!(js.contains("\"Kimi-K3.2-Flash (Credits)\""), "{js}");
        assert!(js.contains("\"30ab005d-2661\""), "{js}");
        assert!(js.contains("conversation:' + sid"), "{js}");
        assert!(js.contains("api.getDraft()"), "{js}");
        assert!(js.contains("selections.model"), "{js}");
        assert!(js.contains("api.setModel(sel)"), "{js}");
        assert!(js.contains("runtimeSelection"), "{js}");
        assert!(js.contains("code: 'already'"), "{js}");
        assert!(js.contains("code: 'switched'"), "{js}");
        assert!(!js.contains("api.send()"), "the model guard must never send");
        assert!(!js.contains("__MODEL__") && !js.contains("__SID__") && !js.contains("__NAME__"));
    }

    #[test]
    fn parse_model_switch_reads_the_composer_result() {
        let switched = parse_model_switch(&json!({
            "ok": true, "code": "switched", "from": "deepseek-v4.1-flash",
            "model": "kimi-k3.2-flash-paid", "runtime": "deepseek-v4.1-flash"
        }));
        assert!(switched.ok);
        assert_eq!(switched.code, "switched");
        assert_eq!(switched.from, "deepseek-v4.1-flash");
        assert_eq!(switched.model, "kimi-k3.2-flash-paid");
        assert_eq!(switched.runtime, "deepseek-v4.1-flash");

        let already = parse_model_switch(&json!({"ok": true, "code": "already", "model": "m"}));
        assert!(already.ok);
        assert_eq!(already.code, "already");
        assert_eq!(already.from, "");

        let failed = parse_model_switch(&json!({"ok": false, "code": "not-applied", "model": "deepseek-v4.1-flash"}));
        assert!(!failed.ok);
        assert_eq!(failed.code, "not-applied");
        assert_eq!(failed.model, "deepseek-v4.1-flash");
    }

    #[test]
    fn composer_state_js_only_reads_the_composer_model() {
        assert!(COMPOSER_STATE_JS.contains("api.getDraft()"));
        assert!(COMPOSER_STATE_JS.contains("runtimeSelection"));
        assert!(COMPOSER_STATE_JS.contains("conversation:' + holderId"));
        assert!(COMPOSER_STATE_JS.contains("streaming"));
        assert!(!COMPOSER_STATE_JS.contains("setModel"), "the header probe must never change the model");
        assert!(!COMPOSER_STATE_JS.contains("api.send"), "the header probe must never send");
    }

    #[test]
    fn parse_composer_state_reads_model_runtime_and_conversation() {
        let state = parse_composer_state(&json!({
            "ok": true, "code": "ok", "conversationId": "30ab005d-2661",
            "model": "kimi-k3.2-flash-paid", "runtime": "kimi-k3.2-flash-paid",
            "streaming": false
        }))
        .unwrap();
        assert_eq!(state.conversation_id, "30ab005d-2661");
        assert_eq!(state.model, "kimi-k3.2-flash-paid");
        assert_eq!(state.runtime, "kimi-k3.2-flash-paid");
        assert!(!state.streaming);

        let streaming = parse_composer_state(&json!({
            "ok": true, "conversationId": "c1", "model": "m", "runtime": "", "streaming": true
        }))
        .unwrap();
        assert!(streaming.streaming);
        assert_eq!(streaming.runtime, "");

        // Home / new chat or an unreachable input API is not a conversation.
        assert!(parse_composer_state(&json!({"ok": false, "code": "no-conversation"})).is_none());
        assert!(parse_composer_state(&json!({"ok": false, "code": "api-unavailable"})).is_none());
        assert!(parse_composer_state(&json!(null)).is_none());
    }
}
