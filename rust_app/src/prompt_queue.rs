//! Quest-side prompt queue: one prompt at a time, supervised.
//!
//! WorkBuddy's own prompt queue flushes every queued prompt at once when the
//! model quota is exhausted (and sometimes drops them).  Quest keeps the queue
//! instead: it sends one prompt into the active conversation through the
//! client debug port, watches the turn, and only sends the next prompt after
//! the current one completes.  A quota interruption is handed to the auto
//! router (switch account / use credits / back to free), the conversation is
//! resumed with the continue prompt, and the queue waits until the resumed
//! turn really completes.  If the user cancels the turn in WorkBuddy, the
//! prompt is marked Cancelled and the queue pauses.

use crate::client_control;
use crate::paths::{self, Edition};
use crate::quota;
use chrono::TimeZone;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    #[default]
    Pending,
    InFlight,
    Done,
    Cancelled,
    Failed,
}

impl ItemStatus {
    pub fn label(self) -> &'static str {
        match self {
            ItemStatus::Pending => "Pending",
            ItemStatus::InFlight => "In flight",
            ItemStatus::Done => "Done",
            ItemStatus::Cancelled => "Cancelled",
            ItemStatus::Failed => "Failed",
        }
    }
}

/// Largest file Quest will copy into a queued prompt.
pub const MAX_ATTACHMENT_BYTES: u64 = 25 * 1024 * 1024;

/// One ordered piece of a queued prompt, mirroring the WorkBuddy composer's
/// draft blocks: text, an attached file, or a quoted reply ("Add to
/// conversation").
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Segment {
    Text {
        text: String,
    },
    Attachment {
        /// Display name (the file's own name).
        name: String,
        mime: String,
        #[serde(default)]
        size: u64,
        /// Path of Quest's copy of the file (or the picked file while drafting).
        path: String,
    },
    Quote {
        message_id: String,
        exact: String,
        #[serde(default)]
        start: Option<usize>,
        #[serde(default)]
        end: Option<usize>,
        #[serde(default)]
        conversation_id: String,
    },
}

impl Segment {
    pub fn text(text: impl Into<String>) -> Self {
        Segment::Text { text: text.into() }
    }

    pub fn is_text(&self) -> bool {
        matches!(self, Segment::Text { .. })
    }

    /// Label shown on a composer chip or queue row.
    pub fn chip_label(&self) -> String {
        match self {
            Segment::Text { .. } => String::new(),
            Segment::Attachment { name, .. } => name.clone(),
            Segment::Quote { exact, .. } => {
                let flat = exact.split_whitespace().collect::<Vec<_>>().join(" ");
                let short = short_label(&flat, 30);
                if short.is_empty() {
                    "Quoted reply".to_string()
                } else {
                    format!("\u{201C}{short}\u{201D}")
                }
            }
        }
    }

    /// Hover text with the full detail of a chip.
    pub fn chip_tooltip(&self) -> String {
        match self {
            Segment::Text { .. } => String::new(),
            Segment::Attachment {
                name, mime, size, path, ..
            } => format!(
                "{name}\n{mime} · {}\n{path}",
                format_bytes(*size)
            ),
            Segment::Quote { exact, .. } => format!("Quoted reply:\n{}", short_label(exact, 600)),
        }
    }
}

fn short_label(text: &str, width: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= width {
        flat
    } else {
        let mut out: String = flat.chars().take(width.saturating_sub(1)).collect();
        out.push('\u{2026}');
        out
    }
}

pub fn format_bytes(size: u64) -> String {
    if size < 1024 {
        format!("{size} B")
    } else if size < 1024 * 1024 {
        format!("{:.1} KB", size as f64 / 1024.0)
    } else {
        format!("{:.1} MB", size as f64 / (1024.0 * 1024.0))
    }
}

/// Best-effort MIME type from a file name (what the WorkBuddy composer needs
/// to treat a file as an image or a text attachment).
pub fn mime_for_name(name: &str) -> String {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "txt" | "log" | "md" | "markdown" => "text/plain",
        "csv" | "tsv" => "text/csv",
        "json" => "application/json",
        "xml" => "application/xml",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx" => "text/javascript",
        "py" | "rs" | "go" | "java" | "c" | "h" | "cpp" | "sh" | "ps1" | "bat" | "cmd"
        | "yaml" | "yml" | "toml" | "ini" | "cfg" | "sql" | "env" => "text/plain",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
    .to_string()
}

/// Build an attachment segment from a picked file path.
pub fn attachment_from_path(path: &str) -> Result<Segment, String> {
    let p = std::path::Path::new(path);
    let meta = fs::metadata(p).map_err(|e| format!("{path}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{path} is not a file."));
    }
    if meta.len() > MAX_ATTACHMENT_BYTES {
        return Err(format!(
            "{} is {}; the limit is {} per file.",
            p.file_name().and_then(|n| n.to_str()).unwrap_or(path),
            format_bytes(meta.len()),
            format_bytes(MAX_ATTACHMENT_BYTES)
        ));
    }
    let name = p
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file")
        .to_string();
    let mime = mime_for_name(&name);
    Ok(Segment::Attachment {
        name,
        mime,
        size: meta.len(),
        path: path.to_string(),
    })
}

/// Fresh folder for one queued prompt's copied attachments.
pub fn new_attachment_dir() -> PathBuf {
    use rand::RngCore;
    let mut bytes = [0u8; 4];
    rand::thread_rng().fill_bytes(&mut bytes);
    let token = format!(
        "{}-{:02x}{:02x}{:02x}{:02x}",
        now_ms() as u64,
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3]
    );
    paths::queue_attachments_root().join(token)
}

/// Delete Quest's copies of the attachments of removed queue items.
pub fn remove_attachment_copies(segments: &[Segment]) {
    let root = paths::queue_attachments_root();
    for seg in segments {
        if let Segment::Attachment { path, .. } = seg {
            let p = PathBuf::from(path);
            if let Some(parent) = p.parent() {
                if parent.starts_with(&root) && parent != root {
                    let _ = fs::remove_dir_all(parent);
                }
            }
        }
    }
}

/// Safe file name for a copy stored inside Quest's app folder.
pub fn safe_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').to_string();
    if trimmed.is_empty() {
        "file".to_string()
    } else {
        trimmed
    }
}

/// A composer draft captured verbatim from WorkBuddy's own prompt box
/// ("Copy from WorkBuddy"): the client's draft blocks and message-quote
/// references, replayed into the composer unchanged when the prompt is sent.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RawDraft {
    /// Composer the draft came from (conversation id, or `__home__:...` for a
    /// new-task composer).
    #[serde(default)]
    pub composer: String,
    /// Draft blocks exactly as WorkBuddy's composer holds them (text, images
    /// with inline data, file blocks, quote display blocks, ...).
    #[serde(default)]
    pub blocks: Vec<serde_json::Value>,
    /// Message-quote references (the "Add to conversation" chips).
    #[serde(default)]
    pub references: Vec<serde_json::Value>,
}

impl RawDraft {
    /// True when the draft has no text and no attachments/quotes.
    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty() && self.references.is_empty()
    }

    /// Plain text of the draft's text blocks, for previews.
    pub fn text_preview(&self) -> String {
        self.blocks
            .iter()
            .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
            .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn is_quote_block(block: &serde_json::Value) -> bool {
        block
            .get("_meta")
            .and_then(|m| m.get("messageQuote"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    /// (attachments, quoted replies) in the draft.
    pub fn counts(&self) -> (usize, usize) {
        let mut files = 0usize;
        for b in &self.blocks {
            let ty = b.get("type").and_then(|t| t.as_str()).unwrap_or("");
            if ty == "image" || (ty == "resource_link" && !Self::is_quote_block(b)) {
                files += 1;
            }
        }
        let quotes = if self.references.is_empty() {
            self.blocks.iter().filter(|b| Self::is_quote_block(b)).count()
        } else {
            self.references.len()
        };
        (files, quotes)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueItem {
    pub id: String,
    /// Plain text of the prompt (the text segments joined); used for previews.
    pub text: String,
    #[serde(default)]
    pub status: ItemStatus,
    #[serde(default)]
    pub created_ms: f64,
    #[serde(default)]
    pub updated_ms: f64,
    #[serde(default)]
    pub note: String,
    /// Ordered composer document (text, attachments, quotes). Empty for items
    /// queued before rich prompts existed: those send `text` alone.
    #[serde(default)]
    pub segments: Vec<Segment>,
    /// Draft captured verbatim from WorkBuddy's composer ("Copy from
    /// WorkBuddy"). When set, the prompt is sent by replaying these blocks and
    /// references instead of rebuilding them from `segments`.
    #[serde(default)]
    pub raw_draft: Option<RawDraft>,
}

impl QueueItem {
    /// Ordered parts to deliver to the client.
    pub fn parts(&self) -> Vec<Segment> {
        if self.raw_draft.is_some() {
            Vec::new()
        } else if self.segments.is_empty() {
            vec![Segment::text(self.text.clone())]
        } else {
            self.segments.clone()
        }
    }

    /// True for items captured from WorkBuddy's composer.
    pub fn is_raw_draft(&self) -> bool {
        self.raw_draft.is_some()
    }

    /// (attachments, quotes) counts for badges and summaries.
    pub fn rich_counts(&self) -> (usize, usize) {
        if let Some(raw) = &self.raw_draft {
            return raw.counts();
        }
        let parts = self.parts();
        let files = parts
            .iter()
            .filter(|s| matches!(s, Segment::Attachment { .. }))
            .count();
        let quotes = parts
            .iter()
            .filter(|s| matches!(s, Segment::Quote { .. }))
            .count();
        (files, quotes)
    }

    /// One-line summary of the non-text parts, e.g. "2 files · 1 quoted reply".
    pub fn rich_summary(&self) -> String {
        let (files, quotes) = self.rich_counts();
        let mut bits: Vec<String> = Vec::new();
        if files > 0 {
            bits.push(format!(
                "{files} file{}",
                if files == 1 { "" } else { "s" }
            ));
        }
        if quotes > 0 {
            bits.push(format!(
                "{quotes} quoted repl{}",
                if quotes == 1 { "y" } else { "ies" }
            ));
        }
        bits.join(" \u{00B7} ")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct QueueState {
    #[serde(default)]
    pub items: Vec<QueueItem>,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub pause_reason: String,
    /// Conversation the queue drives (captured when the queue starts).
    #[serde(default)]
    pub session_id: String,
    /// Id of the InFlight item (empty when none).
    #[serde(default)]
    pub active_id: String,
    /// Epoch ms when the active turn was sent / last resumed.
    #[serde(default)]
    pub active_since_ms: f64,
    #[serde(default)]
    pub next_seq: u64,
}

impl QueueState {
    pub fn load() -> Self {
        let text = fs::read_to_string(paths::prompt_queue_file()).unwrap_or_default();
        serde_json::from_str(&text).unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let path = paths::prompt_queue_file();
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| format!("could not encode prompt queue: {e}"))?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
        }
        fs::write(&path, text).map_err(|e| format!("could not write {}: {e}", path.display()))
    }

    pub fn add(&mut self, text: &str) -> Option<String> {
        self.add_parts(vec![Segment::text(text)])
    }

    /// Append a prompt made of ordered composer segments (text, attachments,
    /// quoted replies). Empty text segments are dropped; at least one
    /// non-empty part is required.
    pub fn add_parts(&mut self, segments: Vec<Segment>) -> Option<String> {
        let mut cleaned: Vec<Segment> = Vec::new();
        for seg in segments {
            match seg {
                Segment::Text { text } => {
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    match cleaned.last_mut() {
                        Some(Segment::Text { text: prev }) => {
                            prev.push('\n');
                            prev.push_str(trimmed);
                        }
                        _ => cleaned.push(Segment::text(trimmed)),
                    }
                }
                other => cleaned.push(other),
            }
        }
        if cleaned.is_empty() {
            return None;
        }
        let text = cleaned
            .iter()
            .filter_map(|s| match s {
                Segment::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        self.next_seq = self.next_seq.saturating_add(1);
        let id = format!("q{}", self.next_seq);
        let now = now_ms();
        self.items.push(QueueItem {
            id: id.clone(),
            text,
            status: ItemStatus::Pending,
            created_ms: now,
            updated_ms: now,
            note: String::new(),
            segments: cleaned,
            raw_draft: None,
        });
        Some(id)
    }

    /// Queue a draft captured verbatim from WorkBuddy's own composer.
    pub fn add_raw_draft(&mut self, draft: RawDraft) -> Option<String> {
        if draft.is_empty() {
            return None;
        }
        let text = draft.text_preview();
        self.next_seq = self.next_seq.saturating_add(1);
        let id = format!("q{}", self.next_seq);
        let now = now_ms();
        let (files, quotes) = draft.counts();
        let note = if files == 0 && quotes == 0 {
            "Copied from WorkBuddy's composer.".to_string()
        } else {
            let mut bits: Vec<String> = Vec::new();
            if files > 0 {
                bits.push(format!("{files} file(s)"));
            }
            if quotes > 0 {
                bits.push(format!("{quotes} quoted repl{}", if quotes == 1 { "y" } else { "ies" }));
            }
            format!("Copied from WorkBuddy's composer ({}).", bits.join(", "))
        };
        self.items.push(QueueItem {
            id: id.clone(),
            text,
            status: ItemStatus::Pending,
            created_ms: now,
            updated_ms: now,
            note,
            segments: Vec::new(),
            raw_draft: Some(draft),
        });
        Some(id)
    }

    pub fn pending_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.status == ItemStatus::Pending)
            .count()
    }

    pub fn active(&self) -> Option<&QueueItem> {
        self.items
            .iter()
            .find(|i| i.id == self.active_id && i.status == ItemStatus::InFlight)
    }

    pub fn item_mut(&mut self, id: &str) -> Option<&mut QueueItem> {
        self.items.iter_mut().find(|i| i.id == id)
    }

    /// Drop a pending item from the queue.
    pub fn remove_pending(&mut self, id: &str) -> bool {
        let before = self.items.len();
        self.items
            .retain(|i| !(i.id == id && i.status == ItemStatus::Pending));
        self.items.len() != before
    }

    /// Put a cancelled/failed item back into the pending list.
    pub fn retry_item(&mut self, id: &str) -> bool {
        if let Some(item) = self.items.iter_mut().find(|i| i.id == id) {
            if matches!(item.status, ItemStatus::Cancelled | ItemStatus::Failed) {
                item.status = ItemStatus::Pending;
                item.updated_ms = now_ms();
                item.note = "Queued again.".to_string();
                return true;
            }
        }
        false
    }

    /// Remove every finished (done / cancelled / failed) item.
    pub fn clear_finished(&mut self) -> usize {
        let before = self.items.len();
        self.items.retain(|i| {
            matches!(i.status, ItemStatus::Pending | ItemStatus::InFlight)
        });
        before - self.items.len()
    }

    /// Reset the state for a brand new queue run: no in-flight item, no target.
    pub fn reset_for_start(&mut self) {
        self.active_id.clear();
        self.active_since_ms = 0.0;
        self.session_id.clear();
        self.paused = false;
        self.pause_reason.clear();
        for item in &mut self.items {
            if item.status == ItemStatus::InFlight {
                item.status = ItemStatus::Pending;
                item.note = "Re-queued after the queue stopped.".to_string();
            }
        }
    }
}

/// Shared between the UI thread and the queue worker.
pub struct QueueRuntime {
    pub state: Mutex<QueueState>,
    pub stop: AtomicBool,
    pub running: AtomicBool,
}

impl QueueRuntime {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(QueueState::load()),
            stop: AtomicBool::new(false),
            running: AtomicBool::new(false),
        })
    }

    pub fn snapshot(&self) -> QueueState {
        match self.state.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Mutate and persist the queue state, returning the new snapshot.
    pub fn update<F: FnOnce(&mut QueueState)>(&self, f: F) -> QueueState {
        let mut guard = match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        f(&mut guard);
        let _ = guard.save();
        guard.clone()
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
}

/// Messages the queue worker sends to the UI thread.
#[derive(Debug, Clone)]
pub enum QueueEvent {
    Log(String),
    Notice {
        title: String,
        detail: String,
        error: bool,
    },
    /// Ask the app to run a router check (uses the monitor when it is running).
    RouterCheck,
}

/// True while the queue owns the in-flight turn: the router then skips its own
/// generic continue prompt so the queue can resume the conversation itself.
static OWNS_TURN: AtomicBool = AtomicBool::new(false);

pub fn queue_owns_turn() -> bool {
    OWNS_TURN.load(Ordering::Relaxed)
}

pub fn set_queue_owns_turn(value: bool) {
    OWNS_TURN.store(value, Ordering::Relaxed);
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

fn clock(ms: f64) -> String {
    chrono::Local
        .timestamp_millis_opt(ms as i64)
        .single()
        .map(|dt| dt.format("%H:%M:%S").to_string())
        .unwrap_or_else(|| "-".to_string())
}

fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

fn short_prompt(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.is_empty() {
        return "(attachments / quotes only)".to_string();
    }
    if flat.chars().count() <= 48 {
        flat
    } else {
        let mut out: String = flat.chars().take(47).collect();
        out.push('\u{2026}');
        out
    }
}

/// Turn a queued item into ordered outgoing parts, reading Quest's copies of
/// the attached files.
pub(crate) fn outgoing_parts(item: &QueueItem) -> Result<Vec<client_control::OutgoingPart>, String> {
    let mut out = Vec::new();
    for seg in item.parts() {
        match seg {
            Segment::Text { text } => {
                if !text.trim().is_empty() {
                    out.push(client_control::OutgoingPart::Text(text));
                }
            }
            Segment::Attachment {
                name, mime, path, ..
            } => {
                let data = fs::read(&path)
                    .map_err(|e| format!("Could not read attachment {name} ({path}): {e}"))?;
                if data.is_empty() {
                    return Err(format!("Attachment {name} is empty."));
                }
                out.push(client_control::OutgoingPart::Attachment { name, mime, data });
            }
            Segment::Quote {
                message_id,
                exact,
                start,
                end,
                ..
            } => {
                out.push(client_control::OutgoingPart::Quote {
                    message_id,
                    exact,
                    start,
                    end,
                });
            }
        }
    }
    if out.is_empty() {
        return Err("The prompt is empty.".to_string());
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Turn outcome detection
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum WatchOutcome {
    Success,
    QuotaExhausted { detail: String },
    Cancelled,
    Failed(String),
    Stopped,
}

enum ResumeOutcome {
    Resumed,
    Stopped,
    Paused(String),
}

/// True when the client logged `runner.run DONE ... cancelled=true` at or
/// after `since_ms` (the user pressed Stop in WorkBuddy).
pub fn cancelled_since(edition: Edition, custom: Option<&str>, since_ms: f64) -> bool {
    let root = paths::resolve_workbuddy_dir(edition, custom).join("logs");
    let Ok(entries) = fs::read_dir(&root) else {
        return false;
    };
    let mut day_dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.len() == 10
                && name.as_bytes()[4] == b'-'
                && name.as_bytes()[7] == b'-'
                && name.chars().filter(|c| c.is_ascii_digit()).count() == 8
        })
        .map(|e| e.path())
        .collect();
    day_dirs.sort();
    day_dirs.reverse();
    day_dirs.truncate(2);
    const TAIL_BYTES: u64 = 4 * 1024 * 1024;
    for dir in day_dirs {
        let Ok(files) = fs::read_dir(&dir) else {
            continue;
        };
        for file_entry in files.flatten() {
            let path = file_entry.path();
            if path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("log"))
                != Some(true)
            {
                continue;
            }
            let Ok(mut file) = fs::File::open(&path) else {
                continue;
            };
            let len = file.metadata().map(|m| m.len()).unwrap_or(0);
            if len > TAIL_BYTES {
                let _ = file.seek(SeekFrom::Start(len - TAIL_BYTES));
            }
            let mut buf = Vec::new();
            if file.read_to_end(&mut buf).is_err() {
                continue;
            }
            let text = String::from_utf8_lossy(&buf);
            for line in text.lines() {
                // Only the AgentService line itself counts; log lines that echo
                // shell commands (BashTool) may contain the same words.
                let trimmed = line.trim_end();
                if !trimmed.contains("[AgentService] runner.run DONE:")
                    || !trimmed.ends_with("cancelled=true")
                {
                    continue;
                }
                if let Some(ts) = quota::quota_log_ts_ms(line) {
                    if ts >= since_ms {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Classify a finished turn from the client logs since `since_ms`.
pub fn classify_turn(
    edition: Edition,
    custom: Option<&str>,
    session_id: &str,
    since_ms: f64,
) -> WatchOutcome {
    if cancelled_since(edition, custom, since_ms) {
        return WatchOutcome::Cancelled;
    }
    let hits = quota::quota_errors_since(edition, custom, since_ms);
    let relevant: Vec<quota::QuotaErrorHit> = hits
        .into_iter()
        .filter(|hit| {
            hit.conversation_id.is_empty()
                || session_id.is_empty()
                || hit.conversation_id == session_id
        })
        .collect();
    if let Some(hit) = relevant.last() {
        let what = if hit.subcategory.contains("balance") || hit.kind == quota::QUOTA_KIND_CREDIT {
            "paid credits"
        } else {
            "free quota"
        };
        return WatchOutcome::QuotaExhausted {
            detail: format!("{what} exhausted on {}", hit.model_id),
        };
    }
    WatchOutcome::Success
}

// ---------------------------------------------------------------------------
// Worker
// ---------------------------------------------------------------------------

/// Start the queue worker thread (no-op when it is already running).
pub fn start_worker(
    rt: Arc<QueueRuntime>,
    edition: Edition,
    custom: Option<String>,
    port: u16,
    events: Sender<QueueEvent>,
) {
    if rt.running.swap(true, Ordering::SeqCst) {
        return;
    }
    rt.stop.store(false, Ordering::SeqCst);
    thread::spawn(move || {
        worker_main(&rt, edition, custom, port, &events);
        set_queue_owns_turn(false);
        rt.running.store(false, Ordering::SeqCst);
    });
}

/// Ask the queue worker to stop after the current poll tick.
pub fn stop_worker(rt: &QueueRuntime) {
    rt.stop.store(true, Ordering::SeqCst);
}

fn send_log(events: &Sender<QueueEvent>, message: impl Into<String>) {
    let _ = events.send(QueueEvent::Log(message.into()));
}

fn send_notice(events: &Sender<QueueEvent>, title: &str, detail: String, error: bool) {
    let _ = events.send(QueueEvent::Notice {
        title: title.to_string(),
        detail,
        error,
    });
}

fn worker_main(
    rt: &Arc<QueueRuntime>,
    edition: Edition,
    custom: Option<String>,
    port: u16,
    events: &Sender<QueueEvent>,
) {
    let mut session_id = rt.snapshot().session_id;
    let has_active = rt.snapshot().active().is_some();

    // The client debug endpoint is required to drive the conversation.
    let Some(probe) = client_control::probe_client(port) else {
        let reason = "WorkBuddy's debug endpoint is not reachable. Open the chat you want to drive, or use 'Restart client with automation', then press Resume.".to_string();
        rt.update(|s| {
            s.paused = true;
            s.pause_reason = reason.clone();
        });
        send_log(events, format!("Prompt queue paused: {reason}"));
        send_notice(events, "Prompt queue paused", reason, true);
        return;
    };

    // Capture the currently open conversation when the queue has no active
    // turn yet (or never resolved its target).
    if session_id.is_empty() || !has_active {
        match client_control::conversation_id_from_probe(&probe) {
            Some(id) => {
                session_id = id;
                rt.update(|s| {
                    s.session_id = session_id.clone();
                    if !has_active {
                        s.paused = false;
                        s.pause_reason.clear();
                    }
                });
                send_log(
                    events,
                    format!(
                        "Prompt queue targeting conversation {}.",
                        short_id(&session_id)
                    ),
                );
            }
            None => {
                let reason = "No open conversation was detected in WorkBuddy. Open the chat you want the queue to drive, then press Resume.".to_string();
                rt.update(|s| {
                    s.paused = true;
                    s.pause_reason = reason.clone();
                });
                send_log(events, format!("Prompt queue paused: {reason}"));
                send_notice(events, "Prompt queue paused", reason, true);
                return;
            }
        }
    }
    send_log(events, "Prompt queue started.");
    send_notice(
        events,
        "Prompt queue started",
        format!("Driving conversation {}.", short_id(&session_id)),
        false,
    );
    let mut quota_interruptions: u32 = 0;

    loop {
        if rt.stop.load(Ordering::Relaxed) {
            break;
        }
        let snap = rt.snapshot();
        let owns = snap.active().is_some();
        set_queue_owns_turn(owns);
        if snap.paused {
            thread::sleep(Duration::from_millis(350));
            continue;
        }

        // 1. Watch the in-flight turn, if any.
        if let Some(active) = snap.active().cloned() {
            let since_ms = if snap.active_since_ms > 0.0 {
                snap.active_since_ms
            } else {
                now_ms()
            };
            let outcome = watch_active_item(rt, edition, custom.as_deref(), port, &session_id, since_ms);
            match outcome {
                WatchOutcome::Stopped => continue,
                WatchOutcome::Success => {
                    let now = now_ms();
                    rt.update(|s| {
                        if let Some(item) = s.item_mut(&active.id) {
                            item.status = ItemStatus::Done;
                            item.updated_ms = now;
                            item.note = format!("Completed at {}.", clock(now));
                        }
                        s.active_id.clear();
                        s.active_since_ms = 0.0;
                    });
                    set_queue_owns_turn(false);
                    quota_interruptions = 0;
                    send_log(events, format!("Prompt {} completed.", active.id));
                    send_notice(
                        events,
                        "Prompt completed",
                        format!("\"{}\" finished.", short_prompt(&active.text)),
                        false,
                    );
                }
                WatchOutcome::QuotaExhausted { detail } => {
                    quota_interruptions += 1;
                    if quota_interruptions > 12 {
                        let reason = format!(
                            "Prompt {} was interrupted by quota exhaustion {} times in a row; queue paused.",
                            active.id, quota_interruptions
                        );
                        rt.update(|s| {
                            s.paused = true;
                            s.pause_reason = reason.clone();
                            if let Some(item) = s.item_mut(&active.id) {
                                item.note = reason.clone();
                            }
                        });
                        set_queue_owns_turn(false);
                        send_log(events, format!("Prompt queue paused: {reason}"));
                        send_notice(events, "Prompt queue paused", reason, true);
                        continue;
                    }
                    let note = format!("Quota exhausted ({detail}); waiting for the router to switch and resume...");
                    send_log(
                        events,
                        format!("Prompt {} interrupted: {detail}. Handing over to the auto router.", active.id),
                    );
                    rt.update(|s| {
                        if let Some(item) = s.item_mut(&active.id) {
                            item.updated_ms = now_ms();
                            item.note = note.clone();
                        }
                    });
                    let _ = events.send(QueueEvent::RouterCheck);
                    match wait_and_resume(rt, edition, port, &session_id, &active.id, events) {
                        ResumeOutcome::Resumed => {
                            send_log(events, format!("Prompt {} resumed after the quota switch.", active.id));
                        }
                        ResumeOutcome::Stopped => continue,
                        ResumeOutcome::Paused(reason) => {
                            rt.update(|s| {
                                s.paused = true;
                                s.pause_reason = reason.clone();
                                if let Some(item) = s.item_mut(&active.id) {
                                    item.note = reason.clone();
                                }
                            });
                            set_queue_owns_turn(false);
                            send_log(events, format!("Prompt queue paused: {reason}"));
                            send_notice(events, "Prompt queue paused", reason, true);
                        }
                    }
                }
                WatchOutcome::Cancelled => {
                    let now = now_ms();
                    let reason = "Paused: you cancelled the running prompt. Retry it or press Resume when ready.".to_string();
                    rt.update(|s| {
                        if let Some(item) = s.item_mut(&active.id) {
                            item.status = ItemStatus::Cancelled;
                            item.updated_ms = now;
                            item.note = format!("Cancelled by you at {}.", clock(now));
                        }
                        s.active_id.clear();
                        s.active_since_ms = 0.0;
                        s.paused = true;
                        s.pause_reason = reason.clone();
                    });
                    set_queue_owns_turn(false);
                    send_log(events, format!("Prompt {} cancelled by you; queue paused.", active.id));
                    send_notice(events, "Queue paused", "You cancelled the running prompt. Retry it or resume the queue when ready.".to_string(), false);
                }
                WatchOutcome::Failed(err) => {
                    let now = now_ms();
                    let reason = format!("Paused: {err}");
                    rt.update(|s| {
                        if let Some(item) = s.item_mut(&active.id) {
                            item.status = ItemStatus::Failed;
                            item.updated_ms = now;
                            item.note = err.clone();
                        }
                        s.active_id.clear();
                        s.active_since_ms = 0.0;
                        s.paused = true;
                        s.pause_reason = reason.clone();
                    });
                    set_queue_owns_turn(false);
                    send_log(events, format!("Prompt {} failed: {err}; queue paused.", active.id));
                    send_notice(events, "Queue paused", err, true);
                }
            }
            continue;
        }

        // 2. Send the next pending prompt.
        if let Some(next) = snap
            .items
            .iter()
            .find(|i| i.status == ItemStatus::Pending)
            .cloned()
        {
            if !wait_for_idle(rt, port, &session_id, events) {
                continue;
            }
            let now = now_ms();
            rt.update(|s| {
                if let Some(item) = s.item_mut(&next.id) {
                    item.status = ItemStatus::InFlight;
                    item.updated_ms = now;
                    item.note = "Sending...".to_string();
                }
                s.active_id = next.id.clone();
                s.active_since_ms = 0.0;
            });
            set_queue_owns_turn(true);
            send_log(events, format!("Sending prompt {}...", next.id));
            let mut log_cb = |line: &str| send_log(events, line.to_string());
            let (ok, msg) = if let Some(raw) = next.raw_draft.clone() {
                client_control::send_raw_draft(
                    &raw,
                    &session_id,
                    port,
                    180.0,
                    &mut log_cb,
                    edition.as_str(),
                )
            } else {
                match outgoing_parts(&next) {
                    Ok(parts) => client_control::send_parts(
                        &parts,
                        &session_id,
                        port,
                        180.0,
                        &mut log_cb,
                        edition.as_str(),
                    ),
                    Err(err) => (false, err),
                }
            };
            if !ok {
                let reason = format!("Could not send prompt {}: {msg}", next.id);
                rt.update(|s| {
                    if let Some(item) = s.item_mut(&next.id) {
                        item.status = ItemStatus::Pending;
                        item.updated_ms = now_ms();
                        item.note = format!("Send failed: {msg}");
                    }
                    s.active_id.clear();
                    s.active_since_ms = 0.0;
                    s.paused = true;
                    s.pause_reason = reason.clone();
                });
                set_queue_owns_turn(false);
                send_log(events, format!("{reason} Queue paused."));
                send_notice(events, "Prompt queue paused", reason, true);
                continue;
            }
            let sent = now_ms();
            rt.update(|s| {
                s.active_since_ms = sent;
                if let Some(item) = s.item_mut(&next.id) {
                    item.updated_ms = sent;
                    item.note = format!("Sent at {}; running...", clock(sent));
                }
            });
            continue;
        }

        // 3. Idle: wait for new prompts.
        set_queue_owns_turn(false);
        thread::sleep(Duration::from_millis(350));
    }
    set_queue_owns_turn(false);
    send_log(events, "Prompt queue stopped.");
}

/// Wait until the target conversation is not generating, so a queued prompt
/// is not typed into a running turn.  Returns false when the queue is
/// paused/stopped while waiting.
fn wait_for_idle(
    rt: &QueueRuntime,
    port: u16,
    session_id: &str,
    events: &Sender<QueueEvent>,
) -> bool {
    let mut logged = false;
    let started = Instant::now();
    loop {
        if rt.stop.load(Ordering::Relaxed) {
            return false;
        }
        if rt.snapshot().paused {
            return false;
        }
        match client_control::probe_client(port) {
            Some(probe) => {
                let busy = client_control::matches_target(&probe, session_id)
                    && client_control::is_streaming(&probe);
                if !busy {
                    return true;
                }
                if !logged {
                    logged = true;
                    send_log(
                        events,
                        "Waiting for the running turn in WorkBuddy to finish before sending the next queued prompt...",
                    );
                }
            }
            None => {}
        }
        if started.elapsed() >= Duration::from_secs(30 * 60) {
            send_log(
                events,
                "Timed out waiting for the running turn in WorkBuddy to finish; queue paused.",
            );
            return false;
        }
        thread::sleep(Duration::from_secs(1));
    }
}

/// Watch the in-flight turn until it ends (or the queue is paused/stopped).
fn watch_active_item(
    rt: &QueueRuntime,
    edition: Edition,
    custom: Option<&str>,
    port: u16,
    session_id: &str,
    since_ms: f64,
) -> WatchOutcome {
    let started = Instant::now();
    let mut saw_streaming = false;
    let mut last_streaming_at: Option<Instant> = None;
    let mut quiet_since: Option<Instant> = None;
    let mut lost_polls = 0usize;
    let mut lost_since: Option<Instant> = None;

    loop {
        if rt.stop.load(Ordering::Relaxed) {
            return WatchOutcome::Stopped;
        }
        if rt.snapshot().paused {
            return WatchOutcome::Stopped;
        }
        match client_control::probe_client(port) {
            Some(probe) => {
                lost_polls = 0;
                lost_since = None;
                let target_ok = client_control::matches_target(&probe, session_id);
                let streaming = client_control::is_streaming(&probe);
                if target_ok && streaming {
                    saw_streaming = true;
                    last_streaming_at = Some(Instant::now());
                    quiet_since = None;
                } else if saw_streaming && target_ok && !streaming {
                    let quiet = last_streaming_at
                        .map(|t| t.elapsed() >= Duration::from_millis(2500))
                        .unwrap_or(false);
                    if quiet {
                        return classify_turn(edition, custom, session_id, since_ms);
                    }
                } else if !saw_streaming {
                    // The turn never showed as streaming: an instant error
                    // (quota refusal) or a very fast reply.  Give it a few
                    // seconds before classifying.
                    let quiet = quiet_since.get_or_insert_with(Instant::now);
                    if quiet.elapsed() >= Duration::from_secs(8) {
                        let outcome = classify_turn(edition, custom, session_id, since_ms);
                        if matches!(outcome, WatchOutcome::Success)
                            && started.elapsed() < Duration::from_secs(25)
                        {
                            // Possibly a slow start; keep watching a bit longer.
                        } else {
                            return outcome;
                        }
                    }
                }
            }
            None => {
                lost_polls += 1;
                if lost_polls >= 2 {
                    if lost_since.is_none() {
                        lost_since = Some(Instant::now());
                    }
                    let outcome = classify_turn(edition, custom, session_id, since_ms);
                    if matches!(
                        outcome,
                        WatchOutcome::QuotaExhausted { .. } | WatchOutcome::Cancelled
                    ) {
                        return outcome;
                    }
                    if lost_since
                        .map(|t| t.elapsed() >= Duration::from_secs(25))
                        .unwrap_or(false)
                    {
                        return WatchOutcome::Failed(
                            "WorkBuddy closed or crashed while the prompt was running."
                                .to_string(),
                        );
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(800));
    }
}

/// After a quota interruption: wait for the router to restart the client,
/// then send the continue prompt so the interrupted task resumes.
fn wait_and_resume(
    rt: &QueueRuntime,
    edition: Edition,
    port: u16,
    session_id: &str,
    item_id: &str,
    events: &Sender<QueueEvent>,
) -> ResumeOutcome {
    let started = Instant::now();
    loop {
        if rt.stop.load(Ordering::Relaxed) {
            return ResumeOutcome::Stopped;
        }
        if rt.snapshot().paused {
            return ResumeOutcome::Stopped;
        }
        let client_up = client_control::probe_client(port).is_some();
        if !client_up {
            send_log(events, "Client is restarting for the account switch...".to_string());
            if client_control::wait_for_client(port, 180.0) {
                thread::sleep(Duration::from_millis(1500));
                let mut log_cb = |line: &str| send_log(events, line.to_string());
                let (ok, msg) = client_control::send_prompt(
                    client_control::CONTINUE_PROMPT,
                    session_id,
                    port,
                    150.0,
                    &mut log_cb,
                    edition.as_str(),
                );
                if ok {
                    let now = now_ms();
                    rt.update(|s| {
                        s.active_since_ms = now;
                        if let Some(item) = s.item_mut(item_id) {
                            item.updated_ms = now;
                            item.note = format!("Resumed at {} after the quota switch.", clock(now));
                        }
                    });
                    return ResumeOutcome::Resumed;
                }
                return ResumeOutcome::Paused(format!(
                    "The account was switched, but the continue prompt could not be sent: {msg}"
                ));
            }
            return ResumeOutcome::Paused(
                "WorkBuddy did not come back after the account switch.".to_string(),
            );
        }
        if started.elapsed() >= Duration::from_secs(45) {
            return ResumeOutcome::Paused(
                "Quota exhausted, but the auto router did not restart the client. Check that the Auto Router tab tracks this model and has an eligible account, then press Resume."
                    .to_string(),
            );
        }
        thread::sleep(Duration::from_millis(700));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_state_add_remove_retry_and_clear() {
        let mut state = QueueState::default();
        assert!(state.add("   ").is_none());
        let a = state.add("first prompt").unwrap();
        let b = state.add("second prompt").unwrap();
        assert_eq!(state.items.len(), 2);
        assert_eq!(state.pending_count(), 2);

        // In-flight item cannot be removed as pending.
        state.item_mut(&a).unwrap().status = ItemStatus::InFlight;
        state.active_id = a.clone();
        assert!(!state.remove_pending(&a));
        assert!(state.active().is_some());
        assert!(state.remove_pending(&b));
        assert_eq!(state.items.len(), 1);

        // Cancel -> retry puts it back to pending.
        state.item_mut(&a).unwrap().status = ItemStatus::Cancelled;
        assert!(state.retry_item(&a));
        assert_eq!(state.items[0].status, ItemStatus::Pending);
        assert!(!state.retry_item(&a), "pending item cannot be retried");

        // clear_finished keeps pending / in-flight only.
        let c = state.add("third").unwrap();
        state.item_mut(&c).unwrap().status = ItemStatus::Done;
        assert_eq!(state.clear_finished(), 1);
        assert_eq!(state.items.len(), 1);
    }

    #[test]
    fn reset_for_start_requeues_inflight_items() {
        let mut state = QueueState::default();
        let a = state.add("one").unwrap();
        state.item_mut(&a).unwrap().status = ItemStatus::InFlight;
        state.active_id = a.clone();
        state.session_id = "sess-1".to_string();
        state.paused = true;
        state.reset_for_start();
        assert!(state.active_id.is_empty());
        assert!(state.session_id.is_empty());
        assert!(!state.paused);
        assert_eq!(state.items[0].status, ItemStatus::Pending);
    }

    #[test]
    fn add_parts_keeps_order_and_drops_empty_text() {
        let mut state = QueueState::default();
        assert!(
            state
                .add_parts(vec![Segment::text("   "), Segment::text("")])
                .is_none()
        );
        let segs = vec![
            Segment::text("first line"),
            Segment::Attachment {
                name: "note.txt".into(),
                mime: "text/plain".into(),
                size: 5,
                path: "C:/q/note.txt".into(),
            },
            Segment::text("  "),
            Segment::Quote {
                message_id: "m-1".into(),
                exact: "quoted reply".into(),
                start: Some(0),
                end: Some(12),
                conversation_id: "conv-1".into(),
            },
            Segment::text("tail"),
        ];
        let id = state.add_parts(segs.clone()).unwrap();
        let item = state.items.iter().find(|i| i.id == id).unwrap();
        assert_eq!(item.text, "first line\ntail");
        let parts = item.parts();
        assert_eq!(parts.len(), 4, "empty text segment is dropped: {parts:?}");
        assert_eq!(parts[0], Segment::text("first line"));
        assert!(matches!(parts[1], Segment::Attachment { .. }));
        assert!(matches!(parts[2], Segment::Quote { .. }));
        assert_eq!(parts[3], Segment::text("tail"));
        assert_eq!(item.rich_counts(), (1, 1));
        assert!(item.rich_summary().contains("1 file"));
        assert!(item.rich_summary().contains("1 quoted reply"));
    }

    #[test]
    fn legacy_item_without_segments_sends_its_text() {
        let item: QueueItem = serde_json::from_str(
            r#"{"id":"q7","text":"old prompt","status":"pending","created_ms":1,"updated_ms":1,"note":""}"#,
        )
        .unwrap();
        assert!(item.segments.is_empty());
        assert_eq!(item.parts(), vec![Segment::text("old prompt")]);
        assert_eq!(item.rich_counts(), (0, 0));
        let parts = outgoing_parts(&item).unwrap();
        assert_eq!(parts.len(), 1);
        assert!(matches!(&parts[0], client_control::OutgoingPart::Text(t) if t == "old prompt"));
    }

    #[test]
    fn rich_item_segments_roundtrip_and_keep_order() {
        let tmp = crate::testutil::TempDir::new("queue_roundtrip");
        let shot = tmp.write("shot.png", "not really a png");
        let segs = vec![
            Segment::Attachment {
                name: "shot.png".into(),
                mime: "image/png".into(),
                size: 17,
                path: shot.to_string_lossy().into_owned(),
            },
            Segment::text("describe this"),
            Segment::Quote {
                message_id: "m-9".into(),
                exact: "some text".into(),
                start: None,
                end: None,
                conversation_id: "conv-2".into(),
            },
        ];
        let mut state = QueueState::default();
        let id = state.add_parts(segs.clone()).unwrap();
        let encoded = serde_json::to_string(&state).unwrap();
        let back: QueueState = serde_json::from_str(&encoded).unwrap();
        let item = back.items.iter().find(|i| i.id == id).unwrap();
        assert_eq!(item.segments, segs);
        let parts = outgoing_parts(item).unwrap();
        assert!(matches!(&parts[0], client_control::OutgoingPart::Attachment { name, mime, .. } if name == "shot.png" && mime == "image/png"));
        assert!(matches!(&parts[1], client_control::OutgoingPart::Text(t) if t == "describe this"));
        assert!(matches!(&parts[2], client_control::OutgoingPart::Quote { message_id, .. } if message_id == "m-9"));
    }

    #[test]
    fn outgoing_parts_reads_the_stored_file_and_reports_missing_ones() {
        let tmp = crate::testutil::TempDir::new("queue_parts");
        let file = tmp.path().join("note.txt");
        tmp.write("note.txt", "hello queue");
        let seg = attachment_from_path(&file.to_string_lossy()).unwrap();
        assert!(matches!(&seg, Segment::Attachment { name, mime, size, .. } if name == "note.txt" && mime == "text/plain" && *size == 11));
        let mut state = QueueState::default();
        let id = state.add_parts(vec![seg]).unwrap();
        let parts = outgoing_parts(&state.items[0]).unwrap();
        assert!(matches!(&parts[0], client_control::OutgoingPart::Attachment { data, .. } if data == b"hello queue"));
        state.item_mut(&id).unwrap();
        let missing = QueueItem {
            id: "q9".into(),
            text: String::new(),
            status: ItemStatus::Pending,
            created_ms: 0.0,
            updated_ms: 0.0,
            note: String::new(),
            segments: vec![Segment::Attachment {
                name: "gone.txt".into(),
                mime: "text/plain".into(),
                size: 1,
                path: tmp.path().join("gone.txt").to_string_lossy().into_owned(),
            }],
            raw_draft: None,
        };
        let err = outgoing_parts(&missing).unwrap_err();
        assert!(err.contains("gone.txt"), "{err}");
    }

    #[test]
    fn mime_for_name_and_safe_file_name() {
        assert_eq!(mime_for_name("a.PNG"), "image/png");
        assert_eq!(mime_for_name("notes.md"), "text/plain");
        assert_eq!(mime_for_name("data.json"), "application/json");
        assert_eq!(mime_for_name("blob.bin"), "application/octet-stream");
        assert_eq!(safe_file_name("a/b\\c:d.txt"), "a_b_c_d.txt");
        assert_eq!(safe_file_name("  .. "), "file");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KB");
    }

    #[test]
    fn add_raw_draft_keeps_blocks_references_and_counts() {
        let draft = RawDraft {
            composer: "conv-1".into(),
            blocks: vec![
                serde_json::json!({"type": "text", "text": "Please review "}),
                serde_json::json!({"type": "resource_link", "name": "note.txt", "uri": "file:///C:/tmp/note.txt",
                    "_meta": {"blockId": "b1", "attachmentTransport": "local", "blockStatus": "completed"}}),
                serde_json::json!({"type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo=",
                    "_meta": {"blockId": "b2", "filename": "shot.png", "attachmentTransport": "local", "blockStatus": "completed"}}),
                serde_json::json!({"type": "resource_link", "uri": "message-quote://r1", "name": "quoted",
                    "_meta": {"messageQuote": true, "messageQuoteKind": "text", "blockId": "r1"}}),
                serde_json::json!({"type": "text", "text": "thanks"}),
            ],
            references: vec![serde_json::json!({"id": "r1", "type": "quote"})],
        };
        let mut state = QueueState::default();
        assert!(state.add_raw_draft(RawDraft::default()).is_none());
        let id = state.add_raw_draft(draft).unwrap();
        let item = state.items.iter().find(|i| i.id == id).unwrap();
        assert!(item.is_raw_draft());
        assert_eq!(item.text, "Please review \nthanks");
        assert_eq!(item.rich_counts(), (2, 1));
        assert!(item.rich_summary().contains("2 files"));
        assert!(item.rich_summary().contains("1 quoted reply"));
        assert!(item.parts().is_empty(), "raw drafts are not rebuilt from segments");
        assert!(item.note.contains("Copied from WorkBuddy"));
        // round-trips through the queue file
        let encoded = serde_json::to_string(&state).unwrap();
        let back: QueueState = serde_json::from_str(&encoded).unwrap();
        let item = back.items.iter().find(|i| i.id == id).unwrap();
        let raw = item.raw_draft.as_ref().unwrap();
        assert_eq!(raw.composer, "conv-1");
        assert_eq!(raw.blocks.len(), 5);
        assert_eq!(raw.references.len(), 1);
        assert_eq!(raw.blocks[1]["_meta"]["blockId"], "b1");
    }

    #[test]
    fn classify_turn_detects_quota_cancel_and_success() {
        let tmp = crate::testutil::TempDir::new("queue_classify");
        let custom = tmp.path().to_string_lossy().into_owned();
        let now = now_ms();
        let stamp = chrono::Local::now().format("%m/%d/%Y, %-I:%M:%S %p").to_string();
        let day = chrono::Local::now().format("%Y-%m-%d").to_string();

        // Success: no quota 429 and no cancel line.
        tmp.write(&format!("logs/{day}/app.log"), "");
        assert!(matches!(
            classify_turn(Edition::Intl, Some(&custom), "conv-1", now - 1000.0),
            WatchOutcome::Success
        ));

        // User cancel: runner.run DONE cancelled=true after since_ms.
        tmp.write(
            &format!("logs/{day}/workbuddyMainThread.log"),
            &format!(
                "[{stamp}] [Info] [pid=1] [AgentService] runner.run DONE: agent=cli, cancelled=true\n"
            ),
        );
        assert!(matches!(
            classify_turn(Edition::Intl, Some(&custom), "conv-1", now - 60_000.0),
            WatchOutcome::Cancelled
        ));
        // ...but a cancel from before the turn started is ignored.
        assert!(matches!(
            classify_turn(Edition::Intl, Some(&custom), "conv-1", now + 60_000.0),
            WatchOutcome::Success
        ));

        // Quota 429 for the same conversation after since_ms.
        tmp.write(&format!("logs/{day}/workbuddyMainThread.log"), "");
        tmp.write(&format!("logs/{day}/app.log"), "");
        tmp.write(
            &format!("logs/{day}/5.13.4.log"),
            &format!(
                "[{stamp}] [Error] [pid=1] {{\"model\":\"kimi-k3.2-flash\",\"error_category\":\"quota\",\"error_subcategory\":\"quota_token_limit\",\"http_status_code\":429,\"conversation_id\":\"conv-1\"}}\n"
            ),
        );
        match classify_turn(Edition::Intl, Some(&custom), "conv-1", now - 60_000.0) {
            WatchOutcome::QuotaExhausted { detail } => {
                assert!(detail.contains("kimi-k3.2-flash"), "{detail}");
                assert!(detail.contains("free quota"), "{detail}");
            }
            other => panic!("expected quota exhaustion, got {other:?}"),
        }
        // Another conversation's 429 does not count for this one.
        assert!(matches!(
            classify_turn(Edition::Intl, Some(&custom), "conv-2", now - 60_000.0),
            WatchOutcome::Success
        ));
    }
}
