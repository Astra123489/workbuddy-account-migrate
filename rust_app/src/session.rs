//! Single-conversation migration, backups, rollback and router handoff.
//!
//! Mirrors `scripts/migrate_session.py`: precise row+file backups, whole
//! database snapshots, intra-edition ownership moves, clones, cross-edition
//! migration and exact rollback.

use chrono::{Local, TimeZone};
use rand::RngCore;
use regex::Regex;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use crate::db;
use crate::paths::{self, Edition, EditionPaths};
use crate::quota;

// ---------------------------------------------------------------------------
// Small utilities
// ---------------------------------------------------------------------------

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn now_iso() -> String {
    Local::now().format("%Y-%m-%dT%H:%M:%S%.6f").to_string()
}

/// File modification time in epoch milliseconds (0 when unavailable).
pub fn now_ms_from_meta(path: &Path) -> i64 {
    fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn timestamp_tag() -> String {
    Local::now().format("%Y%m%d%H%M%S").to_string()
}

pub fn new_uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0F) | 0x40;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

pub fn fmt_size(n: i64) -> String {
    if n <= 0 {
        return "-".to_string();
    }
    let mut value = n as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if value < 1024.0 {
            return if unit == "B" {
                format!("{value:.0} {unit}")
            } else {
                format!("{value:.1} {unit}")
            };
        }
        value /= 1024.0;
    }
    format!("{value:.1} TB")
}

pub fn fmt_time(ms: i64) -> String {
    if ms == 0 {
        return "-".to_string();
    }
    chrono::Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|dt| dt.format("%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "-".to_string())
}

pub fn clip(s: &str, width: usize) -> String {
    if s.chars().count() <= width {
        return s.to_string();
    }
    let mut out: String = s.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

pub fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => {
            let mut parts = Vec::new();
            for item in items {
                if let Some(obj) = item.as_object() {
                    if let Some(text) = obj.get("text") {
                        parts.push(text.as_str().map(str::to_string).unwrap_or_else(|| text.to_string()));
                    } else if let Some(inner) = obj.get("content") {
                        let text = text_of(inner);
                        if !text.is_empty() {
                            parts.push(text);
                        }
                    }
                }
            }
            parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ")
        }
        Value::Object(obj) => {
            if let Some(text) = obj.get("text") {
                text.as_str().map(str::to_string).unwrap_or_else(|| text.to_string())
            } else if let Some(inner) = obj.get("content") {
                text_of(inner)
            } else {
                String::new()
            }
        }
        _ => String::new(),
    }
}

// ---------------------------------------------------------------------------
// Filesystem helpers
// ---------------------------------------------------------------------------

pub fn path_size(p: &Path) -> i64 {
    let Ok(meta) = fs::metadata(p) else {
        return 0;
    };
    if meta.is_dir() {
        let mut total = 0i64;
        if let Ok(entries) = fs::read_dir(p) {
            for entry in entries.flatten() {
                total += path_size(&entry.path());
            }
        }
        total
    } else {
        meta.len() as i64
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

pub fn copy_path(src: &Path, dst: &Path) -> std::io::Result<()> {
    if src.is_dir() {
        if dst.exists() {
            remove_path(dst);
        }
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        copy_dir_recursive(src, dst)
    } else {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(src, dst)?;
        Ok(())
    }
}

pub fn remove_path(p: &Path) {
    let Ok(meta) = fs::symlink_metadata(p) else {
        return;
    };
    if meta.is_dir() {
        let _ = fs::remove_dir_all(p);
    } else {
        let _ = fs::remove_file(p);
    }
}

pub fn safe_copy(src: &Path, dst: &Path) -> bool {
    copy_path(src, dst).is_ok()
}

// ---------------------------------------------------------------------------
// Session info
// ---------------------------------------------------------------------------

pub fn cwd_to_slug(cwd: &str) -> String {
    if cwd.is_empty() {
        return String::new();
    }
    let drive_re = Regex::new(r"^([A-Za-z]):").unwrap();
    let s = drive_re.replace(cwd, |caps: &regex::Captures| {
        caps[1].to_ascii_lowercase()
    });
    let s = s.replace(['\\', '/'], "-");
    let multi_re = Regex::new(r"-{2,}").unwrap();
    let s = multi_re.replace_all(&s, "-");
    s.trim_matches('-').to_string()
}

pub fn fetch_session_row(ep: &EditionPaths, session_id: &str) -> Option<Value> {
    if !ep.db.exists() {
        return None;
    }
    let conn = db::open_ro(&ep.db).ok()?;
    let rows = db::query_json_rows(
        &conn,
        "SELECT * FROM sessions WHERE id = ?1",
        &[&session_id],
    )
    .ok()?;
    if let Some(row) = rows.into_iter().next() {
        return Some(row);
    }
    if session_id.chars().count() >= 4 {
        let pattern = format!("{session_id}%");
        let rows = db::query_json_rows(
            &conn,
            "SELECT * FROM sessions WHERE id LIKE ?1 ORDER BY last_activity_at DESC",
            &[&pattern],
        )
        .ok()?;
        if rows.len() == 1 {
            return rows.into_iter().next();
        }
    }
    None
}

pub fn list_sessions(ep: &EditionPaths, query: Option<&str>) -> Vec<Value> {
    if !ep.db.exists() {
        return Vec::new();
    }
    let Ok(conn) = db::open_ro(&ep.db) else {
        return Vec::new();
    };
    let Ok(mut rows) = db::query_json_rows(&conn, "SELECT * FROM sessions ORDER BY last_activity_at DESC", &[])
    else {
        return Vec::new();
    };
    if let Some(q) = query.map(str::trim).filter(|q| !q.is_empty()) {
        let q = q.to_lowercase();
        rows.retain(|r| {
            db::json_str(r, "title").to_lowercase().contains(&q)
                || db::json_str(r, "cwd").to_lowercase().contains(&q)
                || db::json_str(r, "id").to_lowercase().contains(&q)
        });
    }
    rows
}

fn read_snapshot_uid(ep: &EditionPaths) -> String {
    let Ok(text) = fs::read_to_string(&ep.account_snapshot) else {
        return String::new();
    };
    let Ok(data) = serde_json::from_str::<Value>(&text) else {
        return String::new();
    };
    data.get("primary")
        .map(|p| db::json_str(p, "uid"))
        .unwrap_or_default()
}

/// Infer the currently signed-in uid for an edition.
pub fn get_current_uid(ep: &EditionPaths) -> (String, &'static str) {
    let snap_uid = read_snapshot_uid(ep);
    if !snap_uid.is_empty() {
        return (snap_uid, "account-snapshot");
    }
    if ep.db.exists() {
        if let Ok(conn) = db::open_ro(&ep.db) {
            if let Ok(mut stmt) = conn.prepare(
                "SELECT user_id, COUNT(*) AS cnt FROM sessions WHERE user_id IS NOT NULL GROUP BY user_id ORDER BY cnt DESC LIMIT 1",
            ) {
                if let Ok(row) = stmt.query_row([], |row| {
                    Ok((row.get::<_, Option<String>>(0)?, row.get::<_, i64>(1)?))
                }) {
                    if let Some(uid) = row.0.filter(|u| !u.is_empty()) {
                        return (uid, "db-majority");
                    }
                }
            }
        }
    }
    if let Some(path) = paths::platform_storage_json() {
        if let Ok(text) = fs::read_to_string(path) {
            if let Ok(data) = serde_json::from_str::<Value>(&text) {
                let uid = db::json_str(&data, "genie.userId");
                if !uid.is_empty() {
                    return (uid, "legacy-storage-json");
                }
            }
        }
    }
    (String::new(), "unknown")
}

/// Locate content files for a conversation: `projects/*/<session_id>*`.
pub fn find_project_files(ep: &EditionPaths, session_id: &str) -> Vec<PathBuf> {
    if session_id.is_empty() || !ep.projects_dir.is_dir() {
        return Vec::new();
    }
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(&ep.projects_dir) else {
        return found;
    };
    for entry in entries.flatten() {
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let Ok(children) = fs::read_dir(entry.path()) else {
            continue;
        };
        for child in children.flatten() {
            let name = child.file_name().to_string_lossy().into_owned();
            if name.starts_with(session_id) {
                found.push(child.path());
            }
        }
    }
    found.sort();
    found
}

#[derive(Debug, Clone, Default)]
pub struct JsonlStats {
    pub lines: usize,
    pub messages: usize,
    pub user_messages: usize,
    pub assistant_messages: usize,
    pub tool_calls: usize,
    pub first_ts: i64,
    pub last_ts: i64,
    pub last_user_msg: String,
}

fn scan_jsonl(path: &Path) -> JsonlStats {
    let mut stats = JsonlStats::default();
    let Ok(file) = fs::File::open(path) else {
        return stats;
    };
    let mut reader = BufReader::new(file);
    let mut raw = Vec::new();
    loop {
        raw.clear();
        let Ok(n) = reader.read_until(b'\n', &mut raw) else {
            break;
        };
        if n == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&raw);
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        stats.lines += 1;
        let Ok(obj) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(ts) = obj.get("timestamp").and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_f64().map(|f| f as i64))
        }) {
            if stats.first_ts == 0 || ts < stats.first_ts {
                stats.first_ts = ts;
            }
            if ts > stats.last_ts {
                stats.last_ts = ts;
            }
        }
        match obj.get("type").and_then(Value::as_str) {
            Some("message") => {
                stats.messages += 1;
                match obj.get("role").and_then(Value::as_str) {
                    Some("user") => {
                        stats.user_messages += 1;
                        let text = obj
                            .get("content")
                            .map(text_of)
                            .unwrap_or_default()
                            .trim()
                            .to_string();
                        if !text.is_empty() {
                            stats.last_user_msg = text;
                        }
                    }
                    Some("assistant") => stats.assistant_messages += 1,
                    _ => {}
                }
            }
            Some("function_call") => stats.tool_calls += 1,
            _ => {}
        }
    }
    stats
}

fn count_lines_fast(path: &Path) -> usize {
    let Ok(file) = fs::File::open(path) else {
        return 0;
    };
    let mut reader = BufReader::new(file);
    let mut raw = Vec::new();
    let mut count = 0usize;
    loop {
        raw.clear();
        let Ok(n) = reader.read_until(b'\n', &mut raw) else {
            break;
        };
        if n == 0 {
            break;
        }
        if !String::from_utf8_lossy(&raw).trim().is_empty() {
            count += 1;
        }
    }
    count
}

#[derive(Debug, Clone, Default)]
pub struct SessionInfo {
    pub session_id: String,
    pub edition: String,
    pub title: String,
    pub status: String,
    pub model: String,
    pub mode: String,
    pub cwd: String,
    pub user_id: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_activity_at: i64,
    pub files: Vec<PathBuf>,
    pub file_size: i64,
    pub line_count: usize,
    pub messages: usize,
    pub user_messages: usize,
    pub assistant_messages: usize,
    pub tool_calls: usize,
    pub first_ts: i64,
    pub last_ts: i64,
    pub last_user_msg: String,
    pub usage_used: i64,
    pub usage_size: i64,
    pub has_tasks: bool,
}

impl SessionInfo {
    pub fn effective_last_ts(&self) -> i64 {
        self.last_activity_at.max(self.last_ts)
    }

    pub fn display_title(&self) -> String {
        if self.title.is_empty() {
            "(untitled)".to_string()
        } else {
            self.title.clone()
        }
    }
}

pub fn collect_info(ep: &EditionPaths, row: &Value, deep: bool) -> SessionInfo {
    let sid = db::json_str(row, "id");
    let files = find_project_files(ep, &sid);
    let jsonl = files
        .iter()
        .find(|f| f.extension().and_then(|e| e.to_str()) == Some("jsonl"))
        .cloned();
    let custom_title = db::json_str(row, "custom_title");
    let title = if !custom_title.trim().is_empty() {
        custom_title.trim().to_string()
    } else {
        db::json_str(row, "title").trim().to_string()
    };
    let mut info = SessionInfo {
        session_id: sid.clone(),
        edition: ep.edition.as_str().to_string(),
        title,
        status: db::json_str(row, "status"),
        model: db::json_str(row, "model"),
        mode: db::json_str(row, "mode"),
        cwd: db::json_str(row, "cwd"),
        user_id: db::json_str(row, "user_id"),
        created_at: db::json_i64(row, "created_at"),
        updated_at: db::json_i64(row, "updated_at"),
        last_activity_at: db::json_i64(row, "last_activity_at"),
        file_size: files.iter().map(|f| path_size(f)).sum(),
        has_tasks: ep.tasks_dir.join(&sid).exists(),
        files,
        ..Default::default()
    };
    if ep.db.exists() {
        if let Ok(conn) = db::open_ro(&ep.db) {
            if let Ok(mut stmt) = conn.prepare("SELECT used, size FROM session_usage WHERE session_id = ?1") {
                if let Ok(row) = stmt.query_row([&sid], |row| {
                    Ok((
                        row.get::<_, Option<i64>>(0)?.unwrap_or(0),
                        row.get::<_, Option<i64>>(1)?.unwrap_or(0),
                    ))
                }) {
                    info.usage_used = row.0;
                    info.usage_size = row.1;
                }
            }
        }
    }
    if let Some(jsonl) = jsonl {
        if deep {
            let stats = scan_jsonl(&jsonl);
            info.messages = stats.messages;
            info.user_messages = stats.user_messages;
            info.assistant_messages = stats.assistant_messages;
            info.tool_calls = stats.tool_calls;
            info.first_ts = stats.first_ts;
            info.last_ts = stats.last_ts;
            info.last_user_msg = stats.last_user_msg;
            info.line_count = stats.lines;
        } else {
            info.line_count = count_lines_fast(&jsonl);
        }
    }
    info
}

// ---------------------------------------------------------------------------
// Database snapshot
// ---------------------------------------------------------------------------

pub fn snapshot_db(src: &Path, dst: &Path) -> bool {
    let Ok(src_conn) = Connection::open_with_flags(
        src,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return false;
    };
    let Ok(mut dst_conn) = Connection::open(dst) else {
        return false;
    };
    let Ok(backup) = rusqlite::backup::Backup::new(&src_conn, &mut dst_conn) else {
        return false;
    };
    backup
        .run_to_completion(100, std::time::Duration::from_millis(5), None)
        .is_ok()
}

pub fn wal_checkpoint(conn: &Connection) -> bool {
    let busy: i64 = conn
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
        .unwrap_or(1);
    busy == 0
}

// ---------------------------------------------------------------------------
// Session backups
// ---------------------------------------------------------------------------

fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

fn write_json(path: &Path, value: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    fs::write(path, text).map_err(|e| format!("Cannot write {}: {e}", path.display()))
}

fn read_json(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn file_entry(path: &Path) -> Value {
    json!({
        "name": path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        "path": path.to_string_lossy(),
        "is_dir": path.is_dir(),
    })
}

fn backup_usage_row(ep: &EditionPaths, sid: &str, target: &Path) {
    if !ep.db.exists() {
        return;
    }
    let Ok(conn) = db::open_ro(&ep.db) else {
        return;
    };
    if let Ok(mut rows) = db::query_json_rows(
        &conn,
        "SELECT * FROM session_usage WHERE session_id = ?1",
        &[&sid],
    ) {
        if let Some(row) = rows.pop() {
            let _ = write_json(target, &row);
        }
    }
}

/// Create a precise single-conversation backup (rows + files + snapshots).
pub fn create_session_backup(
    src_ep: &EditionPaths,
    dst_ep: &EditionPaths,
    src_row: &Value,
    dst_row: Option<&Value>,
    session_id: &str,
    mode: &str,
    backup_root: Option<&Path>,
    extra_row: Option<&Value>,
) -> Result<PathBuf, String> {
    let root = backup_root
        .map(Path::to_path_buf)
        .unwrap_or_else(|| dst_ep.backup_dir.clone());
    let ts = timestamp_tag();
    let mut tag = format!(
        "{ts}_{}2{}_{}",
        src_ep.edition.as_str(),
        dst_ep.edition.as_str(),
        short_id(session_id)
    );
    let mut bp = root.join(&tag);
    let mut suffix = 1;
    while bp.exists() {
        tag = format!(
            "{ts}_{}2{}_{}_{suffix}",
            src_ep.edition.as_str(),
            dst_ep.edition.as_str(),
            short_id(session_id)
        );
        bp = root.join(&tag);
        suffix += 1;
    }
    fs::create_dir_all(&bp).map_err(|e| format!("Cannot create backup directory: {e}"))?;

    let mut meta = json!({
        "version": 2,
        "kind": "session",
        "created_at": now_iso(),
        "tag": tag,
        "mode": mode,
        "from_edition": src_ep.edition.as_str(),
        "to_edition": dst_ep.edition.as_str(),
        "session_id": session_id,
        "source_user_id": db::json_str(src_row, "user_id"),
        "target_user_id": "",
        "source_deleted": false,
        "target_existed": dst_row.is_some(),
        "target_overwritten": false,
        "src_files": [],
        "dst_files": [],
        "copied_to": [],
        "tasks_copied": false,
    });

    let abort = |bp: &Path, msg: &str| -> Result<PathBuf, String> {
        remove_path(bp);
        Err(msg.to_string())
    };

    let _ = write_json(&bp.join("src_session.json"), src_row);
    let src_files = find_project_files(src_ep, session_id);
    if !src_files.is_empty() {
        fs::create_dir_all(bp.join("files")).map_err(|e| e.to_string())?;
        let mut entries = Vec::new();
        for f in &src_files {
            if !f.exists() {
                continue;
            }
            let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if !safe_copy(f, &bp.join("files").join(&name)) {
                return abort(
                    &bp,
                    "The backup is incomplete; migration aborted (no data was changed)",
                );
            }
            entries.push(file_entry(f));
        }
        meta["src_files"] = Value::Array(entries);
    }

    if let Some(dst_row) = dst_row {
        let _ = write_json(&bp.join("dst_session.json"), dst_row);
        let dst_files = find_project_files(dst_ep, session_id);
        if !dst_files.is_empty() {
            fs::create_dir_all(bp.join("dst_files")).map_err(|e| e.to_string())?;
            let mut entries = Vec::new();
            for f in &dst_files {
                if !f.exists() {
                    continue;
                }
                let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if !safe_copy(f, &bp.join("dst_files").join(&name)) {
                    return abort(
                        &bp,
                        "The backup is incomplete; migration aborted (no data was changed)",
                    );
                }
                entries.push(file_entry(f));
            }
            meta["dst_files"] = Value::Array(entries);
        }
    }

    if let Some(extra_row) = extra_row {
        let _ = write_json(&bp.join("override_session.json"), extra_row);
        let ov_id = db::json_str(extra_row, "id");
        let ov_files = find_project_files(dst_ep, &ov_id);
        if !ov_files.is_empty() {
            fs::create_dir_all(bp.join("override_files")).map_err(|e| e.to_string())?;
            let mut entries = Vec::new();
            for f in &ov_files {
                if !f.exists() {
                    continue;
                }
                let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if !safe_copy(f, &bp.join("override_files").join(&name)) {
                    return abort(
                        &bp,
                        "The backup is incomplete; migration aborted (no data was changed)",
                    );
                }
                entries.push(file_entry(f));
            }
            meta["override_files"] = Value::Array(entries);
        }
        meta["override_id"] = json!(ov_id);
    }

    backup_usage_row(src_ep, session_id, &bp.join("src_usage.json"));
    backup_usage_row(dst_ep, session_id, &bp.join("dst_usage.json"));
    if let Some(extra_row) = extra_row {
        let ov_id = db::json_str(extra_row, "id");
        if !ov_id.is_empty() {
            backup_usage_row(dst_ep, &ov_id, &bp.join("override_usage.json"));
        }
    }

    if src_ep.db.exists() {
        let _ = snapshot_db(&src_ep.db, &bp.join("snapshot_src.db"));
    }
    if dst_ep.db.exists() && dst_ep.db != src_ep.db {
        let _ = snapshot_db(&dst_ep.db, &bp.join("snapshot_dst.db"));
    }

    write_json(&bp.join("meta.json"), &meta)?;
    Ok(bp)
}

/// Resolve a backup tag (exact or unique prefix) across both editions.
pub fn load_backup(tag: &str, backup_root: Option<&Path>) -> Option<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(root) = backup_root {
        roots.push(root.to_path_buf());
    }
    for edition in [Edition::Domestic, Edition::Intl] {
        roots.push(paths::resolve_edition(edition).backup_dir);
    }
    for root in &roots {
        let candidate = root.join(tag);
        if candidate.join("meta.json").exists() {
            return Some(candidate);
        }
    }
    for root in &roots {
        if !root.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        let hits: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir()
                    && p.file_name()
                        .map(|n| n.to_string_lossy().starts_with(tag))
                        .unwrap_or(false)
                    && p.join("meta.json").exists()
            })
            .collect();
        if hits.len() == 1 {
            return Some(hits[0].clone());
        }
    }
    None
}

/// List single-conversation backups as `(tag, meta)` sorted newest first.
pub fn list_session_backups(backup_root: Option<&Path>) -> Vec<(String, Value)> {
    let roots: Vec<PathBuf> = if let Some(root) = backup_root {
        vec![root.to_path_buf()]
    } else {
        [Edition::Domestic, Edition::Intl]
            .into_iter()
            .map(|e| paths::resolve_edition(e).backup_dir)
            .collect()
    };
    let mut found = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && p.join("meta.json").exists())
            .collect();
        dirs.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
        for dir in dirs {
            let tag = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !seen.insert(tag.clone()) {
                continue;
            }
            let Some(meta) = read_json(&dir.join("meta.json")) else {
                continue;
            };
            let kind = db::json_str(&meta, "kind");
            if !kind.starts_with("session") {
                continue;
            }
            found.push((tag, meta));
        }
    }
    found
}

// ---------------------------------------------------------------------------
// Rollback
// ---------------------------------------------------------------------------

fn insert_row(conn: &Connection, table: &str, row: &Value) -> Result<usize, String> {
    let columns = db::table_columns(conn, table);
    db::insert_json_row(conn, table, row, &columns).map_err(|e| e.to_string())
}

fn restore_usage(conn: &Connection, backup_file: &Path) {
    if !backup_file.exists() {
        return;
    }
    if let Some(row) = read_json(backup_file) {
        let _ = insert_row(conn, "session_usage", &row);
    }
}

fn restore_files_from_dir(bp: &Path, subdir: &str, entries: &Value) {
    let Some(list) = entries.as_array() else {
        return;
    };
    for item in list {
        let name = db::json_str(item, "name");
        let original = db::json_str(item, "path");
        if name.is_empty() || original.is_empty() {
            continue;
        }
        let src = bp.join(subdir).join(&name);
        if src.exists() {
            let _ = safe_copy(&src, Path::new(&original));
        }
    }
}

/// Roll back one session migration. `full` restores whole database snapshots.
pub fn rollback_session(
    tag: &str,
    backup_root: Option<&Path>,
    full: bool,
    log: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let bp = load_backup(tag, backup_root)
        .ok_or_else(|| format!("Backup not found: {tag}"))?;
    let meta = read_json(&bp.join("meta.json")).ok_or_else(|| "Backup metadata is unreadable.".to_string())?;
    let from_name = db::json_str(&meta, "from_edition");
    let to_name = db::json_str(&meta, "to_edition");
    let src_edition = Edition::parse(&from_name).unwrap_or(Edition::Domestic);
    let dst_edition = Edition::parse(&to_name).unwrap_or(Edition::Intl);
    let src_ep = paths::resolve_edition(src_edition);
    let dst_ep = paths::resolve_edition(dst_edition);
    let sid = db::json_str(&meta, "session_id");

    log(&format!(
        "Rolling back single-conversation backup {} ({} → {}, mode {})",
        db::json_str(&meta, "tag"),
        from_name,
        to_name,
        db::json_str(&meta, "mode")
    ));

    if full {
        let snap_src = bp.join("snapshot_src.db");
        if snap_src.exists() {
            if let Err(e) = fs::copy(&snap_src, &src_ep.db) {
                return Err(format!("Cannot restore source database snapshot: {e}"));
            }
            log(&format!("Restored whole database ({from_name})"));
        }
        let snap_dst = bp.join("snapshot_dst.db");
        if snap_dst.exists() {
            if let Err(e) = fs::copy(&snap_dst, &dst_ep.db) {
                return Err(format!("Cannot restore target database snapshot: {e}"));
            }
            log(&format!("Restored whole database ({to_name})"));
        }
        log("Whole-database rollback complete.");
        return Ok(());
    }

    let kind = db::json_str(&meta, "kind");

    if kind == "session_intra" {
        let conn = db::open_rw(&dst_ep.db).map_err(|e| format!("Cannot open database: {e}"))?;
        let _ = wal_checkpoint(&conn);
        let source_uid = db::json_str(&meta, "source_user_id");
        let target_uid = db::json_str(&meta, "target_user_id");
        conn.execute(
            "UPDATE sessions SET user_id = ?1 WHERE id = ?2",
            rusqlite::params![source_uid, sid],
        )
        .map_err(|e| e.to_string())?;

        if let Some(sh) = meta.get("space_handoff").and_then(Value::as_object) {
            let space_id = sh.get("space_id").and_then(Value::as_str).unwrap_or("");
            let session_cols = db::table_columns(&conn, "sessions");
            if !space_id.is_empty() && session_cols.iter().any(|c| c == "space_id") {
                let before = sh
                    .get("session_space_id_before")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                conn.execute(
                    "UPDATE sessions SET space_id = ?1 WHERE id = ?2",
                    rusqlite::params![before, sid],
                )
                .map_err(|e| e.to_string())?;
                log("Restored the conversation's Group ownership.");
                let space_moved = sh.get("space_moved").and_then(Value::as_bool).unwrap_or(false);
                if space_moved && db::table_exists(&conn, "spaces") {
                    let owner_before = sh
                        .get("space_owner_before")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&source_uid);
                    let still_used: i64 = conn
                        .query_row(
                            "SELECT COUNT(*) FROM sessions WHERE space_id = ?1 AND user_id = ?2 AND id <> ?3 AND (deleted_at IS NULL OR deleted_at < 0)",
                            rusqlite::params![space_id, target_uid, sid],
                            |row| row.get(0),
                        )
                        .unwrap_or(0);
                    if still_used == 0 {
                        conn.execute(
                            "UPDATE spaces SET user_id = ?1 WHERE id = ?2 AND user_id = ?3",
                            rusqlite::params![owner_before, space_id, target_uid],
                        )
                        .map_err(|e| e.to_string())?;
                        log("Returned the Group to the original account.");
                    } else {
                        log("The Group already holds other conversations of the target account, so it stays with the current account.");
                    }
                }
            }
        }
        let _ = conn.execute_batch("COMMIT");
        let _ = wal_checkpoint(&conn);
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE id = ?1 AND user_id = ?2",
                rusqlite::params![sid, source_uid],
                |row| row.get(0),
            )
            .unwrap_or(0);
        log(&format!(
            "Set user_id back to {} (verified {n} rows).",
            short_id(&source_uid)
        ));
        log("Rollback complete.");
        return Ok(());
    }

    if kind == "session_clone" {
        let new_sid = db::json_str(&meta, "new_session_id");
        if new_sid.is_empty() {
            log("The backup has no new_session_id, so the clone cannot be located; skipping.");
            return Ok(());
        }
        let conn = db::open_rw(&dst_ep.db).map_err(|e| format!("Cannot open database: {e}"))?;
        let _ = wal_checkpoint(&conn);
        conn.execute("DELETE FROM sessions WHERE id = ?1", [&new_sid])
            .map_err(|e| e.to_string())?;
        let _ = conn.execute("DELETE FROM session_usage WHERE session_id = ?1", [&new_sid]);
        let _ = wal_checkpoint(&conn);
        log(&format!("Deleted the cloned conversation {}.", short_id(&new_sid)));
        if let Some(list) = meta.get("copied_to").and_then(Value::as_array) {
            for item in list {
                if let Some(rel) = item.as_str() {
                    let p = Path::new(rel);
                    if p.exists() {
                        remove_path(p);
                        log(&format!(
                            "Deleted {}",
                            p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                        ));
                    }
                }
            }
        }
        if meta.get("cloned_tasks").and_then(Value::as_bool).unwrap_or(false) {
            let td = dst_ep.tasks_dir.join(&new_sid);
            if td.exists() {
                remove_path(&td);
                log("Deleted the cloned task data.");
            }
        }
        log("Rollback complete (the original conversation is untouched).");
        return Ok(());
    }

    // Precise rollback: target side.
    {
        let conn = db::open_rw(&dst_ep.db).map_err(|e| format!("Cannot open database: {e}"))?;
        let _ = wal_checkpoint(&conn);
        if meta.get("target_existed").and_then(Value::as_bool).unwrap_or(false)
            && bp.join("dst_session.json").exists()
        {
            if let Some(row) = read_json(&bp.join("dst_session.json")) {
                insert_row(&conn, "sessions", &row)?;
                log("Restored the target's original session row.");
            }
        } else {
            conn.execute("DELETE FROM sessions WHERE id = ?1", [&sid])
                .map_err(|e| e.to_string())?;
            log("Deleted the session row on the target side.");
        }
        let _ = conn.execute("DELETE FROM session_usage WHERE session_id = ?1", [&sid]);
        restore_usage(&conn, &bp.join("dst_usage.json"));
        let _ = wal_checkpoint(&conn);
    }

    if meta.get("override_deleted").and_then(Value::as_bool).unwrap_or(false)
        && bp.join("override_session.json").exists()
    {
        if let Some(row) = read_json(&bp.join("override_session.json")) {
            let conn = db::open_rw(&dst_ep.db).map_err(|e| format!("Cannot open database: {e}"))?;
            insert_row(&conn, "sessions", &row)?;
            restore_usage(&conn, &bp.join("override_usage.json"));
            log(&format!(
                "Restored the overwritten conversation in the target {}.",
                short_id(&db::json_str(&row, "id"))
            ));
            drop(conn);
            if let Some(files) = meta.get("override_files") {
                restore_files_from_dir(&bp, "override_files", files);
            }
        }
    }

    if let Some(list) = meta.get("copied_to").and_then(Value::as_array) {
        for item in list {
            if let Some(rel) = item.as_str() {
                let p = Path::new(rel);
                if p.exists() {
                    remove_path(p);
                    log(&format!(
                        "Deleted {}",
                        p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                    ));
                }
            }
        }
    }
    if let Some(files) = meta.get("dst_files") {
        restore_files_from_dir(&bp, "dst_files", files);
    }

    if meta.get("source_deleted").and_then(Value::as_bool).unwrap_or(false) {
        if let Some(row) = read_json(&bp.join("src_session.json")) {
            let conn = db::open_rw(&src_ep.db).map_err(|e| format!("Cannot open source database: {e}"))?;
            let _ = wal_checkpoint(&conn);
            insert_row(&conn, "sessions", &row)?;
            restore_usage(&conn, &bp.join("src_usage.json"));
            let _ = wal_checkpoint(&conn);
            log("Inserted the session row back into the source edition.");
            drop(conn);
            if let Some(files) = meta.get("src_files") {
                restore_files_from_dir(&bp, "files", files);
            }
        }
    }

    log("Precise rollback complete (no other conversation was affected).");
    Ok(())
}

// ---------------------------------------------------------------------------
// Migration operations
// ---------------------------------------------------------------------------

fn rewrite_session_id(path: &Path, old_sid: &str, new_sid: &str) -> Result<(), String> {
    let pattern = Regex::new(&format!(
        r#"("sessionId"\s*:\s*"){}(")"#,
        regex::escape(old_sid)
    ))
    .map_err(|e| e.to_string())?;
    let content = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let replaced = pattern.replace_all(&content, |caps: &regex::Captures| {
        format!("{}{}{}", &caps[1], new_sid, &caps[2])
    });
    let tmp = path.with_file_name(format!(
        "{}.tmp",
        path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    ));
    fs::write(&tmp, replaced.as_bytes()).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(())
}

fn insert_plain_row(conn: &Connection, table: &str, row: &Value, columns: &[String]) -> Result<usize, String> {
    let Some(obj) = row.as_object() else {
        return Ok(0);
    };
    let cols: Vec<&String> = columns.iter().filter(|c| obj.contains_key(*c)).collect();
    if cols.is_empty() {
        return Ok(0);
    }
    let names = cols.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(", ");
    let placeholders = (0..cols.len()).map(|i| format!("?{}", i + 1)).collect::<Vec<_>>().join(", ");
    let sql = format!("INSERT INTO {table} ({names}) VALUES ({placeholders})");
    let values: Vec<rusqlite::types::Value> = cols
        .iter()
        .map(|c| db::json_to_sql(obj.get(*c).unwrap_or(&Value::Null)))
        .collect();
    let params: Vec<&dyn rusqlite::ToSql> = values.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
    conn.execute(&sql, params.as_slice()).map_err(|e| e.to_string())
}

/// Clone a conversation inside one edition (new id, copied files/tasks).
pub fn clone_intra(
    ep: &EditionPaths,
    src_row: &Value,
    target_uid: &str,
    dry_run: bool,
    log: &mut dyn FnMut(&str),
) -> Result<Option<String>, String> {
    let sid = db::json_str(src_row, "id");
    let new_sid = new_uuid_v4();
    let custom_title = db::json_str(src_row, "custom_title");
    let old_title = if !custom_title.trim().is_empty() {
        custom_title.trim().to_string()
    } else {
        db::json_str(src_row, "title").trim().to_string()
    };
    let new_title = if old_title.contains(" (copy)") {
        old_title.clone()
    } else {
        format!("{old_title} (copy)")
    };
    let src_info = collect_info(ep, src_row, true);
    log(&format!(
        "Mode: copy (clone within {}); new id {new_sid}; new title {}",
        ep.label(),
        if new_title.is_empty() { "(untitled)" } else { &new_title }
    ));
    if dry_run {
        log(&format!(
            "[dry-run] would clone {} content item(s), {} total, and copy task data if present.",
            src_info.files.len(),
            fmt_size(src_info.file_size)
        ));
        return Ok(None);
    }

    let bp = create_session_backup(ep, ep, src_row, None, &sid, "copy", None, None)?;
    let mut meta = read_json(&bp.join("meta.json")).unwrap_or_else(|| json!({}));
    meta["kind"] = json!("session_clone");
    meta["new_session_id"] = json!(new_sid);
    meta["source_user_id"] = json!(db::json_str(src_row, "user_id"));
    meta["target_user_id"] = json!(target_uid);
    meta["cloned_tasks"] = json!(false);
    meta["copied_to"] = json!([]);
    let meta_file = bp.join("meta.json");
    write_json(&meta_file, &meta)?;
    log(&format!("Backup: {}", bp.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));

    {
        let conn = db::open_rw(&ep.db).map_err(|e| format!("Cannot open database: {e}"))?;
        let _ = wal_checkpoint(&conn);
        let cols = db::table_columns(&conn, "sessions");
        let mut row = src_row.clone();
        if let Some(obj) = row.as_object_mut() {
            obj.insert("id".to_string(), json!(new_sid));
            obj.insert("user_id".to_string(), json!(target_uid));
            if cols.iter().any(|c| c == "custom_title") {
                obj.insert("custom_title".to_string(), json!(new_title));
            } else if cols.iter().any(|c| c == "title") {
                obj.insert("title".to_string(), json!(new_title));
            }
        }
        insert_plain_row(&conn, "sessions", &row, &cols)?;

        if let Ok(mut rows) = db::query_json_rows(
            &conn,
            "SELECT * FROM session_usage WHERE session_id = ?1",
            &[&sid],
        ) {
            if let Some(mut urow) = rows.pop() {
                if let Some(obj) = urow.as_object_mut() {
                    obj.insert("session_id".to_string(), json!(new_sid));
                }
                let ucols = db::table_columns(&conn, "session_usage");
                let _ = db::insert_json_row(&conn, "session_usage", &urow, &ucols);
            }
        }
        let _ = wal_checkpoint(&conn);
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM sessions WHERE id = ?1", [&new_sid], |r| r.get(0))
            .unwrap_or(0);
        log(&format!("New session row written (verified {n} rows)."));
    }

    let mut copied_to: Vec<String> = Vec::new();
    for f in &src_info.files {
        if !f.exists() {
            continue;
        }
        let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let target = f
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(name.replace(&sid, &new_sid));
        if !safe_copy(f, &target) {
            return Err("Copying the conversation content failed; aborted (please roll back)".to_string());
        }
        if target.is_file() {
            let ext = target.extension().and_then(|e| e.to_str()).unwrap_or("");
            if matches!(ext, "jsonl" | "json" | "ndjson") {
                let _ = rewrite_session_id(&target, &sid, &new_sid);
            }
        }
        copied_to.push(target.to_string_lossy().into_owned());
        log(&format!("Copied {}", target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
    }

    for rel in &copied_to {
        let p = Path::new(rel);
        if p.is_file() {
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
            if matches!(ext, "jsonl" | "json" | "ndjson") {
                if let Ok(text) = fs::read_to_string(p) {
                    if text.contains(&sid) {
                        log(&format!(
                            "Warning: {} still contains the old session id; check it manually.",
                            p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                        ));
                    }
                }
            }
        }
    }

    let src_tasks = ep.tasks_dir.join(&sid);
    if src_tasks.exists() {
        let dst_tasks = ep.tasks_dir.join(&new_sid);
        if dst_tasks.exists() {
            remove_path(&dst_tasks);
        }
        copy_path(&src_tasks, &dst_tasks).map_err(|e| format!("Cannot copy task data: {e}"))?;
        meta["cloned_tasks"] = json!(true);
        log("Task data copied.");
    }

    meta["copied_to"] = json!(copied_to);
    write_json(&meta_file, &meta)?;
    log(&format!("Same-edition copy complete. New conversation id: {new_sid}"));
    Ok(Some(new_sid))
}

fn migrate_intra(
    ep: &EditionPaths,
    src_row: &Value,
    target_uid: Option<&str>,
    dry_run: bool,
    log: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let (resolved_uid, _how) = match target_uid.filter(|u| !u.is_empty()) {
        Some(uid) => (uid.to_string(), "explicit"),
        None => get_current_uid(ep),
    };
    if resolved_uid.is_empty() {
        return Err("Cannot determine the target user_id; pass a target uid.".to_string());
    }
    let target_uid = resolved_uid.as_str();
    let sid = db::json_str(src_row, "id");
    let old_uid = db::json_str(src_row, "user_id");
    if old_uid == target_uid {
        log("The conversation already belongs to the target account; cloning instead.");
        clone_intra(ep, src_row, target_uid, dry_run, log)?;
        return Ok(());
    }
    log(&format!(
        "Same-edition migration ({}): {} → {}",
        ep.label(),
        short_id(&old_uid),
        short_id(target_uid)
    ));
    if dry_run {
        log("[dry-run] UPDATE sessions SET user_id=? WHERE id=?");
        return Ok(());
    }
    let bp = create_session_backup(ep, ep, src_row, None, &sid, "intra", None, None)?;
    let mut meta = read_json(&bp.join("meta.json")).unwrap_or_else(|| json!({}));
    meta["kind"] = json!("session_intra");
    meta["source_user_id"] = json!(old_uid);
    meta["target_user_id"] = json!(target_uid);
    write_json(&bp.join("meta.json"), &meta)?;
    log(&format!(
        "Backup: {}",
        bp.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    ));

    let conn = db::open_rw(&ep.db).map_err(|e| format!("Cannot open database: {e}"))?;
    let _ = wal_checkpoint(&conn);
    conn.execute(
        "UPDATE sessions SET user_id = ?1 WHERE id = ?2",
        rusqlite::params![target_uid, sid],
    )
    .map_err(|e| e.to_string())?;
    let _ = wal_checkpoint(&conn);
    let n: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sessions WHERE id = ?1 AND user_id = ?2",
            rusqlite::params![sid, target_uid],
            |r| r.get(0),
        )
        .unwrap_or(0);
    log(&format!("Done (verified {n} rows)."));
    Ok(())
}

fn decide_conflict(
    src: &SessionInfo,
    dst: &SessionInfo,
    kind: &str,
    on_conflict: &str,
) -> &'static str {
    match on_conflict {
        "overwrite" => "overwrite",
        "newer" => {
            if src.effective_last_ts() >= dst.effective_last_ts() {
                "overwrite"
            } else {
                "skip"
            }
        }
        "skip" => "skip",
        _ => {
            // Non-interactive "ask" degrades to skip (never overwrite user data).
            let _ = kind;
            "skip"
        }
    }
}

fn migrate_cross(
    src_ep: &EditionPaths,
    dst_ep: &EditionPaths,
    src_row: &Value,
    mode: &str,
    on_conflict: &str,
    dry_run: bool,
    target_uid: Option<&str>,
    backup_root: Option<&Path>,
    log: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let sid = db::json_str(src_row, "id");
    let target_uid = match target_uid.filter(|u| !u.is_empty()) {
        Some(uid) => uid.to_string(),
        None => {
            let (uid, how) = get_current_uid(dst_ep);
            if !uid.is_empty() {
                log(&format!("Target account: {} (from: {how})", short_id(&uid)));
            }
            uid
        }
    };
    if target_uid.is_empty() {
        return Err("Cannot determine the target edition's user_id; pass a target uid.".to_string());
    }

    let src_info = collect_info(src_ep, src_row, true);
    let dst_row = fetch_session_row(dst_ep, &sid);
    let dst_info = dst_row.as_ref().map(|row| collect_info(dst_ep, row, true));
    let mut override_row: Option<Value> = None;

    log(&format!(
        "Single-conversation cross-edition migration: {} → {} (mode {mode})",
        src_ep.label(),
        dst_ep.label()
    ));
    log(&format!(
        "Source: {} | {} messages | {}",
        src_info.display_title(),
        src_info.messages,
        fmt_size(src_info.file_size)
    ));

    if let Some(dst_info) = &dst_info {
        let decision = decide_conflict(&src_info, dst_info, "id", on_conflict);
        if decision == "skip" {
            log("Skipped this conversation because the target already has the same session id.");
            return Ok(());
        }
    } else {
        let same_title: Vec<Value> = list_sessions(dst_ep, None)
            .into_iter()
            .filter(|r| {
                let title = {
                    let custom = db::json_str(r, "custom_title");
                    if !custom.trim().is_empty() {
                        custom.trim().to_string()
                    } else {
                        db::json_str(r, "title").trim().to_string()
                    }
                };
                title == src_info.title && db::json_str(r, "id") != sid && !src_info.title.is_empty()
            })
            .collect();
        if let Some(old_row) = same_title.first() {
            let d_info = collect_info(dst_ep, old_row, true);
            let decision = decide_conflict(&src_info, &d_info, "title", on_conflict);
            if decision == "skip" {
                log("Skipped this conversation (same title exists in target with a different id).");
                return Ok(());
            }
            override_row = Some(old_row.clone());
            log(&format!(
                "Will replace the target conversation with the same title ({}) and write the source id {}.",
                short_id(&db::json_str(old_row, "id")),
                short_id(&sid)
            ));
        }
    }

    if dry_run {
        log("[dry-run] nothing was changed");
        return Ok(());
    }

    let bp = create_session_backup(
        src_ep,
        dst_ep,
        src_row,
        dst_row.as_ref(),
        &sid,
        mode,
        backup_root,
        override_row.as_ref(),
    )?;
    let meta_file = bp.join("meta.json");
    let mut meta = read_json(&meta_file).unwrap_or_else(|| json!({}));
    meta["target_user_id"] = json!(target_uid);
    write_json(&meta_file, &meta)?;
    log(&format!(
        "Backup created: {}",
        bp.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    ));

    // Write the session row into the target database.
    {
        let conn = db::open_rw(&dst_ep.db).map_err(|e| format!("Cannot open target database: {e}"))?;
        let _ = wal_checkpoint(&conn);
        let mut row = src_row.clone();
        if let Some(obj) = row.as_object_mut() {
            obj.insert("user_id".to_string(), json!(target_uid));
            obj.insert("id".to_string(), json!(sid));
        }
        insert_row(&conn, "sessions", &row)?;

        if src_ep.db.exists() {
            if let Ok(sconn) = db::open_ro(&src_ep.db) {
                if let Ok(mut rows) = db::query_json_rows(
                    &sconn,
                    "SELECT * FROM session_usage WHERE session_id = ?1",
                    &[&db::json_str(src_row, "id")],
                ) {
                    if let Some(mut urow) = rows.pop() {
                        if let Some(obj) = urow.as_object_mut() {
                            obj.insert("session_id".to_string(), json!(sid));
                        }
                        let ucols = db::table_columns(&conn, "session_usage");
                        if !ucols.is_empty() {
                            let _ = db::insert_json_row(&conn, "session_usage", &urow, &ucols);
                        }
                    }
                }
            }
        }

        let cwd = db::json_str(src_row, "cwd");
        if !cwd.is_empty() && db::table_exists(&conn, "workspaces") {
            let ts = {
                let v = db::json_i64(src_row, "last_activity_at");
                if v > 0 { v } else { now_ms() }
            };
            let _ = conn.execute(
                "INSERT OR IGNORE INTO workspaces (path, last_opened_at) VALUES (?1, ?2)",
                rusqlite::params![cwd, ts],
            );
        }

        if let Some(ov) = &override_row {
            let ov_id = db::json_str(ov, "id");
            let _ = conn.execute("DELETE FROM session_usage WHERE session_id = ?1", [&ov_id]);
            let _ = conn.execute("DELETE FROM sessions WHERE id = ?1", [&ov_id]);
            for f in find_project_files(dst_ep, &ov_id) {
                remove_path(&f);
            }
            log(&format!("Deleted the old target conversation {}.", short_id(&ov_id)));
        }
        let _ = wal_checkpoint(&conn);
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE id = ?1 AND user_id = ?2",
                rusqlite::params![sid, target_uid],
                |r| r.get(0),
            )
            .unwrap_or(0);
        log(&format!("Session row written (verified {n} rows)."));
    }
    if override_row.is_some() {
        meta["override_deleted"] = json!(true);
    }
    meta["target_overwritten"] = json!(dst_row.is_some());

    // Copy content files.
    let existing = find_project_files(dst_ep, &sid);
    let dst_dir = if let Some(first) = existing.first() {
        first.parent().unwrap_or_else(|| Path::new(".")).to_path_buf()
    } else {
        let mut slug = cwd_to_slug(&db::json_str(src_row, "cwd"));
        if slug.is_empty() {
            slug = cwd_to_slug(&src_info.cwd);
        }
        if slug.is_empty() {
            if let Some(first) = src_info.files.first() {
                slug = first
                    .parent()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
            }
        }
        if slug.is_empty() {
            return Err(
                "Cannot determine the target projects subdirectory (cwd is empty in the session record); \
                 the content would land in the projects root, so the migration was aborted. Please roll it back"
                    .to_string(),
            );
        }
        dst_ep.projects_dir.join(slug)
    };
    if dst_dir == dst_ep.projects_dir {
        return Err(
            "The target directory degraded to the projects root; aborted (please roll back this migration)"
                .to_string(),
        );
    }
    fs::create_dir_all(&dst_dir).map_err(|e| format!("Cannot create target directory: {e}"))?;

    let mut copied_to: Vec<String> = Vec::new();
    for f in &src_info.files {
        if !f.exists() {
            continue;
        }
        let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let target = dst_dir.join(&name);
        if !safe_copy(f, &target) {
            return Err(
                "Copying the conversation content failed; aborted (roll back or restore the source data manually)"
                    .to_string(),
            );
        }
        copied_to.push(target.to_string_lossy().into_owned());
        log(&format!("Copied {name}"));
    }
    meta["copied_to"] = json!(copied_to);

    // Copy task data.
    let src_tasks = src_ep.tasks_dir.join(&sid);
    if src_tasks.exists() {
        let dst_tasks = dst_ep.tasks_dir.join(&sid);
        if dst_tasks.exists() {
            remove_path(&dst_tasks);
        }
        copy_path(&src_tasks, &dst_tasks).map_err(|e| format!("Cannot copy task data: {e}"))?;
        meta["tasks_copied"] = json!(true);
        log("Task data copied.");
    }

    // Move mode: remove from source.
    if mode == "move" {
        {
            let conn = db::open_rw(&src_ep.db).map_err(|e| format!("Cannot open source database: {e}"))?;
            let _ = wal_checkpoint(&conn);
            let _ = conn.execute("DELETE FROM session_usage WHERE session_id = ?1", [&sid]);
            conn.execute("DELETE FROM sessions WHERE id = ?1", [&sid])
                .map_err(|e| e.to_string())?;
            let _ = wal_checkpoint(&conn);
        }
        meta["source_deleted"] = json!(true);
        let mut parents: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        for f in &src_info.files {
            if f.exists() {
                remove_path(f);
            }
            if let Some(parent) = f.parent() {
                parents.insert(parent.to_path_buf());
            }
        }
        if src_tasks.exists() {
            remove_path(&src_tasks);
        }
        for parent in parents {
            if parent.is_dir() {
                if let Ok(mut entries) = fs::read_dir(&parent) {
                    if entries.next().is_none() {
                        let _ = fs::remove_dir(&parent);
                    }
                }
            }
        }
        log("Source-edition data deleted (move mode).");
    }

    write_json(&meta_file, &meta)?;
    log(&format!(
        "Migration complete. Backup: {}",
        bp.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    ));
    Ok(())
}

/// Execute a single-session migration (intra- or cross-edition).
#[allow(clippy::too_many_arguments)]
pub fn do_migrate(
    src_ep: &EditionPaths,
    dst_ep: &EditionPaths,
    sid: &str,
    mode: &str,
    on_conflict: &str,
    dry_run: bool,
    target_uid: Option<&str>,
    backup_root: Option<&Path>,
    log: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let src_row = fetch_session_row(src_ep, sid)
        .ok_or_else(|| format!("In the source edition ({}) the conversation was not found: {sid}", src_ep.label()))?;
    if src_ep.edition == dst_ep.edition && src_ep.db == dst_ep.db {
        return migrate_intra(src_ep, &src_row, target_uid, dry_run, log);
    }
    migrate_cross(
        src_ep,
        dst_ep,
        &src_row,
        mode,
        on_conflict,
        dry_run,
        target_uid,
        backup_root,
        log,
    )
}

// ---------------------------------------------------------------------------
// Router handoff
// ---------------------------------------------------------------------------

/// Move one conversation (and, when safe, its group) to `target_uid`.
/// WorkBuddy must be closed. A single-session backup is written first.
pub fn handoff_session(
    ep: &EditionPaths,
    session_id: &str,
    target_uid: &str,
    log: &mut dyn FnMut(&str),
) -> (bool, String) {
    if !ep.db.exists() {
        return (false, format!("WorkBuddy database not found: {}", ep.db.display()));
    }
    let Some(row) = fetch_session_row(ep, session_id) else {
        return (false, format!("Session {session_id} not found."));
    };
    let sid = db::json_str(&row, "id");
    let old_uid = db::json_str(&row, "user_id");
    if old_uid == target_uid {
        return (
            true,
            format!("Session {} already belongs to the target account.", short_id(&sid)),
        );
    }

    let bp = match create_session_backup(ep, ep, &row, None, &sid, "intra", Some(&ep.backup_dir), None) {
        Ok(bp) => bp,
        Err(e) => return (false, format!("Failed to back up session {}: {e}", short_id(&sid))),
    };
    let meta_file = bp.join("meta.json");
    let mut meta = read_json(&meta_file).unwrap_or_else(|| json!({}));
    meta["kind"] = json!("session_intra");
    meta["source_user_id"] = json!(old_uid);
    meta["target_user_id"] = json!(target_uid);
    if let Err(e) = write_json(&meta_file, &meta) {
        return (false, format!("Failed to write backup metadata: {e}"));
    }

    let verified: i64;
    let mut space_id_str = String::new();
    let mut space_moved = false;
    let mut space_owner_before = old_uid.clone();
    let mut new_space_id: Option<String> = None;

    let conn = match db::open_rw(&ep.db) {
        Ok(c) => c,
        Err(e) => return (false, format!("Failed to open database: {e}")),
    };
    let result = (|| -> Result<i64, String> {
        let _ = wal_checkpoint(&conn);
        let space_id = row
            .get("space_id")
            .and_then(|v| {
                if v.is_null() {
                    None
                } else if let Some(s) = v.as_str() {
                    Some(s.to_string())
                } else {
                    Some(v.to_string())
                }
            })
            .filter(|s| !s.is_empty());
        new_space_id = space_id.clone();
        if let Some(space_id) = &space_id {
            space_id_str = space_id.clone();
            if let Ok(owner) = conn.query_row(
                "SELECT user_id FROM spaces WHERE id = ?1",
                [space_id],
                |r| r.get::<_, Option<String>>(0),
            ) {
                if let Some(owner) = owner.filter(|o| !o.is_empty()) {
                    space_owner_before = owner;
                }
            }
            let remaining: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sessions WHERE space_id = ?1 AND user_id = ?2 AND id <> ?3 AND (deleted_at IS NULL OR deleted_at < 0)",
                    rusqlite::params![space_id, old_uid, sid],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if remaining == 0 {
                conn.execute(
                    "UPDATE spaces SET user_id = ?1 WHERE id = ?2 AND user_id = ?3",
                    rusqlite::params![target_uid, space_id, old_uid],
                )
                .map_err(|e| e.to_string())?;
                space_moved = true;
            } else {
                new_space_id = None;
                log(&format!(
                    "Group {} is shared; leaving session ungrouped.",
                    short_id(space_id)
                ));
            }
        }
        conn.execute(
            "UPDATE sessions SET user_id = ?1, space_id = ?2 WHERE id = ?3",
            rusqlite::params![target_uid, new_space_id, sid],
        )
        .map_err(|e| e.to_string())?;
        let _ = wal_checkpoint(&conn);
        conn.query_row(
            "SELECT COUNT(*) FROM sessions WHERE id = ?1 AND user_id = ?2",
            rusqlite::params![sid, target_uid],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())
    })();
    drop(conn);
    verified = match result {
        Ok(n) => n,
        Err(e) => return (false, format!("Failed to hand off session {}: {e}", short_id(&sid))),
    };
    if verified != 1 {
        return (false, format!("Handoff verification failed for session {}.", short_id(&sid)));
    }

    if !space_id_str.is_empty() {
        meta["space_handoff"] = json!({
            "space_id": space_id_str,
            "space_owner_before": space_owner_before,
            "space_owner_after": if space_moved { target_uid.to_string() } else { space_owner_before.clone() },
            "space_moved": space_moved,
            "session_space_id_before": space_id_str,
            "session_space_id_after": new_space_id,
        });
        let _ = write_json(&meta_file, &meta);
    }

    let bp_name = bp
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    log(&format!(
        "Handoff {} → {} (backup {bp_name}).",
        short_id(&sid),
        short_id(target_uid)
    ));
    (
        true,
        format!("Handed off session {} and backed it up to {bp_name}.", short_id(&sid)),
    )
}

/// Switch the model stored on one conversation row.
///
/// The client persists a conversation's model in `sessions.model` and keeps an
/// audit trail in `session_model_switch_events`.  The caller must close the
/// client first.  Missing legacy columns/tables are reported as a failure so
/// the router can log it instead of pretending the switch worked.
pub fn set_session_model(
    ep: &EditionPaths,
    session_id: &str,
    to_model_id: &str,
    to_model_name: &str,
) -> (bool, String) {
    if !ep.db.exists() {
        return (false, "WorkBuddy database not found.".to_string());
    }
    if to_model_id.trim().is_empty() {
        return (false, "Target model id is empty.".to_string());
    }
    let Some(row) = fetch_session_row(ep, session_id) else {
        return (false, format!("Session {session_id} not found."));
    };
    let sid = db::json_str(&row, "id");
    if sid.is_empty() {
        return (false, format!("Session {session_id} not found."));
    }
    let from_model = db::json_str(&row, "model");
    if from_model == to_model_id {
        return (
            true,
            format!(
                "Session {} already uses {}.",
                short_id(&sid),
                quota::display_name_in_dir(to_model_id, &ep.root)
            ),
        );
    }
    let uid = db::json_str(&row, "user_id");
    let created_at = now_ms();
    let conn = match db::open_rw(&ep.db) {
        Ok(c) => c,
        Err(e) => return (false, format!("Failed to open database: {e}")),
    };
    let updated = conn.execute(
        "UPDATE sessions SET model = ?1 WHERE id = ?2",
        rusqlite::params![to_model_id, sid],
    );
    if let Err(e) = updated {
        return (
            false,
            format!("Failed to update model for session {}: {e}", short_id(&sid)),
        );
    }
    let verified = conn
        .query_row(
            "SELECT model FROM sessions WHERE id = ?1",
            rusqlite::params![sid],
            |r| r.get::<_, Option<String>>(0),
        )
        .ok()
        .flatten()
        .map(|m| m == to_model_id)
        .unwrap_or(false);
    if !verified {
        return (
            false,
            format!("Model update verification failed for session {}.", short_id(&sid)),
        );
    }
    if db::table_exists(&conn, "session_model_switch_events") {
        let from_id = if from_model.trim().is_empty() {
            to_model_id.to_string()
        } else {
            from_model.clone()
        };
        let from_name = quota::display_name_in_dir(&from_id, &ep.root);
        let to_name = if to_model_name.trim().is_empty() {
            quota::display_name_in_dir(to_model_id, &ep.root)
        } else {
            to_model_name.trim().to_string()
        };
        let event_id = new_uuid_v4();
        let _ = conn.execute(
            "INSERT OR IGNORE INTO session_model_switch_events \
             (id, session_id, user_id, anchor_request_id, created_at, \
              from_model_id, from_model_name, to_model_id, to_model_name) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            rusqlite::params![
                event_id,
                sid,
                uid,
                "",
                created_at,
                from_id,
                from_name,
                to_model_id,
                to_name
            ],
        );
    }
    let _ = wal_checkpoint(&conn);
    drop(conn);
    let from_display = if from_model.trim().is_empty() {
        "-".to_string()
    } else {
        quota::display_name_in_dir(&from_model, &ep.root)
    };
    (
        true,
        format!(
            "Switched session {} model {} -> {}.",
            short_id(&sid),
            from_display,
            quota::display_name_in_dir(to_model_id, &ep.root)
        ),
    )
}

/// Helper used by the router: map a JSON map to a typed struct manually.
pub fn row_title(row: &Value) -> String {
    let custom = db::json_str(row, "custom_title");
    if !custom.trim().is_empty() {
        custom.trim().to_string()
    } else {
        db::json_str(row, "title").trim().to_string()
    }
}

/// Convert a session row into a `Map` for callers that need key access.
pub fn row_map(row: &Value) -> Map<String, Value> {
    row.as_object().cloned().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn fixture_edition(tmp: &TempDir) -> EditionPaths {
        let custom = tmp.path().to_string_lossy().into_owned();
        paths::resolve_edition_with_custom(Edition::Intl, Some(&custom))
    }

    fn build_db(ep: &EditionPaths) {
        let conn = Connection::open(&ep.db).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                user_id TEXT,
                title TEXT,
                custom_title TEXT,
                status TEXT,
                model TEXT,
                mode TEXT,
                cwd TEXT,
                created_at INTEGER,
                updated_at INTEGER,
                last_activity_at INTEGER,
                deleted_at INTEGER
            );
            CREATE TABLE session_usage (session_id TEXT, used INTEGER, size INTEGER);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions VALUES ('abc111','uid1','First','', 'done','m','code','C:\\proj',10,20,200,NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions VALUES ('abc222','uid2','Second','Renamed','done','m','code','D:\\other',10,20,300,NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions VALUES ('xyz999','uid1','Old','', 'done','m','code','E:\\third',10,20,100,NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions VALUES ('abc111x','uid1','Third','', 'done','m','code','F:\\fourth',10,20,50,NULL)",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO session_usage VALUES ('abc111', 42, 100)", [])
            .unwrap();
    }

    #[test]
    fn small_text_helpers() {
        assert_eq!(clip("abc", 4), "abc");
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(fmt_size(0), "-");
        assert_eq!(fmt_size(-5), "-");
        assert_eq!(fmt_size(512), "512 B");
        assert_eq!(fmt_size(1536), "1.5 KB");
        assert_eq!(fmt_size(1024 * 1024), "1.0 MB");
        assert_eq!(fmt_time(0), "-");
        assert_eq!(fmt_time(1_700_000_000_000).len(), 11);

        assert_eq!(text_of(&json!("hello")), "hello");
        assert_eq!(
            text_of(&json!([{"text": "a"}, {"content": {"text": "b"}}, {"text": ""}])),
            "a b"
        );
        assert_eq!(text_of(&json!({"content": [{"text": "x"}]})), "x");
        assert_eq!(text_of(&json!(42)), "");

        assert_eq!(cwd_to_slug(""), "");
        assert_eq!(cwd_to_slug("C:\\Users\\Alice\\Project"), "c-Users-Alice-Project");
        assert_eq!(cwd_to_slug("/home/user/proj"), "home-user-proj");
        assert_eq!(cwd_to_slug("C:\\\\a//b"), "c-a-b");
    }

    #[test]
    fn uuid_and_row_helpers() {
        let id = new_uuid_v4();
        assert_eq!(id.len(), 36);
        assert_eq!(id.as_bytes()[14], b'4');
        assert!(matches!(id.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
        assert_ne!(id, new_uuid_v4());

        let row = json!({"title": " Base ", "custom_title": "  Custom  "});
        assert_eq!(row_title(&row), "Custom");
        let row2 = json!({"title": " Base ", "custom_title": "   "});
        assert_eq!(row_title(&row2), "Base");
        assert_eq!(row_map(&json!({"a": 1})).len(), 1);
        assert!(row_map(&json!(null)).is_empty());

        let mut info = SessionInfo::default();
        assert_eq!(info.display_title(), "(untitled)");
        info.title = "Chat".to_string();
        assert_eq!(info.display_title(), "Chat");
        info.last_activity_at = 50;
        info.last_ts = 90;
        assert_eq!(info.effective_last_ts(), 90);
    }

    #[test]
    fn conflict_policy_decisions() {
        let mut src = SessionInfo {
            last_activity_at: 200,
            ..Default::default()
        };
        let mut dst = SessionInfo {
            last_activity_at: 100,
            ..Default::default()
        };
        assert_eq!(decide_conflict(&src, &dst, "id", "overwrite"), "overwrite");
        assert_eq!(decide_conflict(&src, &dst, "id", "skip"), "skip");
        assert_eq!(decide_conflict(&src, &dst, "id", "newer"), "overwrite");
        assert_eq!(decide_conflict(&src, &dst, "id", "ask"), "skip");
        assert_eq!(decide_conflict(&src, &dst, "id", "unknown"), "skip");

        dst.last_activity_at = 300;
        assert_eq!(decide_conflict(&src, &dst, "id", "newer"), "skip");
        dst.last_activity_at = 200;
        assert_eq!(decide_conflict(&src, &dst, "id", "newer"), "overwrite");
        src.last_activity_at = 0;
        src.last_ts = 400;
        dst.last_activity_at = 350;
        dst.last_ts = 0;
        assert_eq!(decide_conflict(&src, &dst, "title", "newer"), "overwrite");
    }

    #[test]
    fn list_fetch_and_collect_info_with_fixture_db() {
        let tmp = TempDir::new("session_db");
        let ep = fixture_edition(&tmp);
        build_db(&ep);

        let all = list_sessions(&ep, None);
        let ids: Vec<String> = all.iter().map(|r| db::json_str(r, "id")).collect();
        assert_eq!(ids, vec!["abc222", "abc111", "xyz999", "abc111x"]);

        let by_title = list_sessions(&ep, Some("second"));
        assert_eq!(by_title.len(), 1);
        assert_eq!(db::json_str(&by_title[0], "id"), "abc222");
        let by_id = list_sessions(&ep, Some("XYZ"));
        assert_eq!(by_id.len(), 1);
        let by_cwd = list_sessions(&ep, Some("proj"));
        assert_eq!(by_cwd.len(), 1);
        assert_eq!(db::json_str(&by_cwd[0], "id"), "abc111");
        assert!(list_sessions(&ep, Some("no-match")).is_empty());

        assert_eq!(fetch_session_row(&ep, "abc111").unwrap()["title"], "First");
        assert_eq!(fetch_session_row(&ep, "xyz9").unwrap()["id"], "xyz999");
        assert!(fetch_session_row(&ep, "abc1").is_none()); // ambiguous prefix
        assert!(fetch_session_row(&ep, "abc").is_none()); // too short for prefix search
        assert!(fetch_session_row(&ep, "missing").is_none());

        // Content files + task dir + JSONL stats.
        tmp.write(
            "projects/proj1/abc111.jsonl",
            concat!(
                "{\"type\":\"message\",\"role\":\"user\",\"content\":\"hello\",\"timestamp\":1000}\n",
                "{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"text\":\"hi\"}],\"timestamp\":2000}\n",
                "{\"type\":\"function_call\",\"timestamp\":3000}\n",
                "not json\n"
            ),
        );
        std::fs::create_dir_all(ep.tasks_dir.join("abc111")).unwrap();
        tmp.write("tasks/abc111/task.json", "{}");

        let row = fetch_session_row(&ep, "abc111").unwrap();
        let info = collect_info(&ep, &row, true);
        assert_eq!(info.title, "First");
        assert_eq!(info.session_id, "abc111");
        assert_eq!(info.messages, 2);
        assert_eq!(info.user_messages, 1);
        assert_eq!(info.assistant_messages, 1);
        assert_eq!(info.tool_calls, 1);
        assert_eq!(info.line_count, 4);
        assert_eq!(info.first_ts, 1000);
        assert_eq!(info.last_ts, 3000);
        assert_eq!(info.last_user_msg, "hello");
        assert_eq!(info.usage_used, 42);
        assert_eq!(info.usage_size, 100);
        assert!(info.file_size > 0);
        assert!(info.has_tasks);
        assert_eq!(info.files.len(), 1);

        let shallow = collect_info(&ep, &row, false);
        assert_eq!(shallow.messages, 0);
        assert_eq!(shallow.line_count, 4);
        assert_eq!(shallow.title, "First");

        let custom = collect_info(&ep, &fetch_session_row(&ep, "abc222").unwrap(), false);
        assert_eq!(custom.title, "Renamed");
    }

    #[test]
    fn set_session_model_updates_row_and_history() {
        let tmp = TempDir::new("session_model");
        let ep = fixture_edition(&tmp);
        std::fs::create_dir_all(&ep.root).unwrap();
        let conn = Connection::open(&ep.db).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                user_id TEXT,
                title TEXT,
                custom_title TEXT,
                model TEXT,
                deleted_at INTEGER
            );
            CREATE TABLE session_model_switch_events (
                id TEXT PRIMARY KEY NOT NULL,
                session_id TEXT NOT NULL,
                user_id TEXT NOT NULL,
                anchor_request_id TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                from_model_id TEXT NOT NULL,
                from_model_name TEXT NOT NULL,
                to_model_id TEXT NOT NULL,
                to_model_name TEXT NOT NULL
            );
            INSERT INTO sessions VALUES ('s1','uid1','Chat',NULL,'deepseek-v4.1-flash',NULL);",
        )
        .unwrap();
        drop(conn);

        let (ok, msg) = set_session_model(
            &ep,
            "s1",
            "deepseek-v4.1-flash-sg",
            "DeepSeek-V4.1-Flash (Credits)",
        );
        assert!(ok, "{msg}");
        assert!(msg.contains("Switched session"));

        // Already on the target model is a successful no-op.
        let (ok, msg) = set_session_model(&ep, "s1", "deepseek-v4.1-flash-sg", "");
        assert!(ok);
        assert!(msg.contains("already uses"));

        // Switching back restores the free model and records another event.
        let (ok, msg) = set_session_model(&ep, "s1", "deepseek-v4.1-flash", "");
        assert!(ok, "{msg}");

        let conn = Connection::open(&ep.db).unwrap();
        let model: String = conn
            .query_row("SELECT model FROM sessions WHERE id='s1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(model, "deepseek-v4.1-flash");
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM session_model_switch_events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 2);
        let from_to: (String, String) = conn
            .query_row(
                "SELECT from_model_id, to_model_id FROM session_model_switch_events ORDER BY rowid ASC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(from_to.0, "deepseek-v4.1-flash");
        assert_eq!(from_to.1, "deepseek-v4.1-flash-sg");
        drop(conn);

        // Missing session fails cleanly.
        let (ok, _) = set_session_model(&ep, "missing", "deepseek-v4.1-flash-sg", "");
        assert!(!ok);
    }
}
