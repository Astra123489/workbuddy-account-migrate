//! Saved credentials, account labels, diagnostics and account switching.
//!
//! Credential files (`.info`) are only ever read, copied and written back to
//! disk; their contents are never logged or returned to the UI.

use chrono::{Datelike, Local, TimeZone};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::db;
use crate::paths::{self, Edition};
use crate::quota::{self, AccountQuota};

const LABELS_CACHE_TTL: Duration = Duration::from_secs(15);
const LABELS_TAIL_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedAccount {
    pub uid: String,
    pub email: String,
    pub uin: String,
    pub mtime: f64,
    pub file: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountRow {
    pub user_id: String,
    pub email: String,
    pub has_saved_login: bool,
    pub last_used_ts: f64,
    pub last_used_str: String,
    pub hy4_quota_str: String,
    pub hy4_is_capped: bool,
    pub quota_info: AccountQuota,
    pub sessions_count: i64,
    pub groups_count: i64,
    pub memory_size: i64,
    pub memory_str: String,
    pub mcp_count: i64,
    pub conn_count: i64,
    pub conn_str: String,
    pub is_current: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Diagnostics {
    pub workbuddy_dir: String,
    pub edition: String,
    pub db_exists: bool,
    pub client_login_uid: String,
    pub client_nickname: String,
    pub storage_json_uid: String,
    pub daemon_uid: String,
    pub has_mismatch: bool,
    pub accounts: Vec<AccountRow>,
    pub saved_accounts: Vec<SavedAccount>,
    pub total_accounts: usize,
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

fn mtime_secs(meta: &fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn mtime_ns(meta: &fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn path_mtime_ns(path: &Path) -> u128 {
    fs::metadata(path).map(|m| mtime_ns(&m)).unwrap_or(0)
}

pub fn auth_dir() -> PathBuf {
    paths::legacy_auth_dir()
}

pub fn active_auth_filename(edition: Edition) -> &'static str {
    match edition {
        Edition::Intl => "workbuddy-desktop-ai.info",
        Edition::Domestic => "workbuddy-desktop.info",
    }
}

fn saved_dir() -> PathBuf {
    let dir = paths::saved_accounts_dir();
    let _ = fs::create_dir_all(&dir);
    dir
}

// ---------------------------------------------------------------------------
// Labels
// ---------------------------------------------------------------------------

struct LabelsCacheEntry {
    labels_mtime: u128,
    fetched_at: Instant,
    labels: HashMap<String, String>,
}

static LABELS_CACHE: OnceLock<Mutex<HashMap<String, LabelsCacheEntry>>> = OnceLock::new();

fn labels_cache() -> &'static Mutex<HashMap<String, LabelsCacheEntry>> {
    LABELS_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn read_labels_file(path: &Path) -> HashMap<String, String> {
    let Ok(text) = fs::read_to_string(path) else {
        return HashMap::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    if let Some(obj) = value.as_object() {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                out.insert(k.clone(), s.to_string());
            }
        }
    }
    out
}

fn write_labels_file(path: &Path, labels: &HashMap<String, String>) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(labels) {
        let _ = fs::write(path, text);
    }
}

/// Load and auto-discover account labels (emails / nicknames) for each user_id.
pub fn get_account_labels(edition: Edition, custom_dir: Option<&str>) -> HashMap<String, String> {
    let labels_path = paths::labels_file();
    let labels_mtime = path_mtime_ns(&labels_path);
    let workbuddy_dir = paths::resolve_workbuddy_dir(edition, custom_dir);
    let cache_key = workbuddy_dir.to_string_lossy().into_owned();

    if let Ok(cache) = labels_cache().lock() {
        if let Some(entry) = cache.get(&cache_key) {
            if entry.labels_mtime == labels_mtime
                && entry.fetched_at.elapsed() < LABELS_CACHE_TTL
            {
                return entry.labels.clone();
            }
        }
    }

    let mut labels = read_labels_file(&labels_path);
    let original = labels.clone();

    // 1. account-snapshot.json
    let snap = workbuddy_dir
        .join("storage")
        .join("skeleton")
        .join("account-snapshot.json");
    if let Ok(text) = fs::read_to_string(&snap) {
        if let Ok(data) = serde_json::from_str::<Value>(&text) {
            if let Some(primary) = data.get("primary") {
                let uid = db::json_str(primary, "uid");
                let nickname = db::json_str(primary, "nickname");
                if !uid.is_empty() && !nickname.is_empty() {
                    labels.insert(uid, nickname);
                }
            }
        }
    }

    // 2. Recent tails of targeted log files.
    let log_dir = workbuddy_dir.join("logs");
    if log_dir.is_dir() {
        let mut targets: Vec<PathBuf> = Vec::new();
        if let Ok(entries) = fs::read_dir(&log_dir) {
            for entry in entries.flatten() {
                let low = entry.file_name().to_string_lossy().to_ascii_lowercase();
                let Ok(ft) = entry.file_type() else { continue };
                if ft.is_file() {
                    if low.starts_with("main") && low.ends_with(".log") {
                        targets.push(entry.path());
                    }
                    continue;
                }
                if !ft.is_dir() {
                    continue;
                }
                if let Ok(children) = fs::read_dir(entry.path()) {
                    for child in children.flatten() {
                        let clow = child.file_name().to_string_lossy().to_ascii_lowercase();
                        if !child.file_type().map(|t| t.is_file()).unwrap_or(false)
                            || !clow.ends_with(".log")
                        {
                            continue;
                        }
                        if clow.contains("macrowheel")
                            || clow.contains("unknown-workspace")
                            || clow.contains("workbuddymainthread")
                            || clow.starts_with("workbuddyai")
                        {
                            targets.push(child.path());
                        }
                    }
                }
            }
        }
        let u_re = Regex::new(r#"\\?"?userId\\?"?\s*:\s*\\?"?([0-9a-fA-F-]{36})\\?"?"#).unwrap();
        let m_re = Regex::new(r#"\\?"?user(?:name|Nickname)\\?"?\s*:\s*\\?"?([a-zA-Z0-9_.+-]+@[a-zA-Z0-9-]+\.[a-zA-Z0-9-.]+)\\?"?"#).unwrap();
        for f in targets {
            let Ok(meta) = fs::metadata(&f) else { continue };
            let size = meta.len();
            let Ok(mut fh) = fs::File::open(&f) else { continue };
            if size > LABELS_TAIL_BYTES {
                let _ = fh.seek(SeekFrom::Start(size - LABELS_TAIL_BYTES));
            }
            let mut buf = Vec::new();
            if fh.read_to_end(&mut buf).is_err() {
                continue;
            }
            let text = String::from_utf8_lossy(&buf);
            for line in text.lines() {
                if line.contains("userId") && line.contains('@') {
                    if let (Some(u), Some(m)) = (u_re.captures(line), m_re.captures(line)) {
                        let uid = u[1].to_string();
                        let mail = m[1].to_string();
                        labels.entry(uid).or_insert(mail);
                    }
                }
            }
        }
    }

    if labels != original {
        write_labels_file(&labels_path, &labels);
    }
    if let Ok(mut cache) = labels_cache().lock() {
        cache.insert(
            cache_key,
            LabelsCacheEntry {
                labels_mtime: path_mtime_ns(&labels_path),
                fetched_at: Instant::now(),
                labels: labels.clone(),
            },
        );
    }
    labels
}

/// Save a custom email or label for a user_id.
pub fn set_account_label(uid: &str, label: &str) {
    let path = paths::labels_file();
    let mut labels = read_labels_file(&path);
    labels.insert(uid.to_string(), label.trim().to_string());
    write_labels_file(&path, &labels);
    if let Ok(mut cache) = labels_cache().lock() {
        cache.clear();
    }
}

// ---------------------------------------------------------------------------
// Saved accounts
// ---------------------------------------------------------------------------

fn parse_info_file(path: &Path) -> Option<(String, String, String)> {
    let text = fs::read_to_string(path).ok()?;
    let data: Value = serde_json::from_str(&text).ok()?;
    let acc = data.get("account")?;
    let uid = db::json_str(acc, "uid");
    if uid.is_empty() {
        return None;
    }
    let nickname = db::json_str(acc, "nickname");
    let uin = db::json_str(acc, "uin");
    Some((uid, nickname, uin))
}

/// Discover, archive, and sync all saved account credentials.
pub fn get_saved_accounts(edition: Edition, custom_dir: Option<&str>) -> Vec<SavedAccount> {
    let saved_dir = saved_dir();
    let labels = get_account_labels(edition, custom_dir);
    collect_saved_accounts(&saved_dir, &labels, &paths::auth_dirs(edition, custom_dir))
}

fn collect_saved_accounts(
    saved_dir: &Path,
    labels: &HashMap<String, String>,
    auth_dirs: &[PathBuf],
) -> Vec<SavedAccount> {
    let _ = fs::create_dir_all(saved_dir);
    let mut saved: HashMap<String, SavedAccount> = HashMap::new();

    // 1. Existing saved accounts.
    if let Ok(entries) = fs::read_dir(saved_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("info") {
                continue;
            }
            let Some((uid, nickname, uin)) = parse_info_file(&path) else {
                continue;
            };
            let mtime = fs::metadata(&path).map(|m| mtime_secs(&m)).unwrap_or(0.0);
            let email = labels
                .get(&uid)
                .cloned()
                .unwrap_or(nickname);
            saved.insert(
                uid.clone(),
                SavedAccount {
                    uid,
                    email,
                    uin,
                    mtime,
                    file: path.to_string_lossy().into_owned(),
                },
            );
        }
    }

    // 2. Sync from every auth directory (WorkBuddy 5.13+ relocated dirs and
    // the legacy CodeBuddyExtension directory).
    for auth_dir in auth_dirs {
        if !auth_dir.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(auth_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("info") {
                continue;
            }
            let Some((uid, nickname, uin)) = parse_info_file(&path) else {
                continue;
            };
            let mtime = fs::metadata(&path).map(|m| mtime_secs(&m)).unwrap_or(0.0);
            let should_copy = match saved.get(&uid) {
                Some(existing) => mtime >= existing.mtime,
                None => true,
            };
            if should_copy {
                let target = saved_dir.join(format!("{uid}.info"));
                if fs::copy(&path, &target).is_ok() {
                    let email = labels.get(&uid).cloned().unwrap_or(nickname);
                    saved.insert(
                        uid.clone(),
                        SavedAccount {
                            uid,
                            email,
                            uin,
                            mtime,
                            file: target.to_string_lossy().into_owned(),
                        },
                    );
                }
            }
        }
    }

    let mut list: Vec<SavedAccount> = saved.into_values().collect();
    list.sort_by(|a, b| {
        b.mtime
            .partial_cmp(&a.mtime)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    write_index(saved_dir, &list);
    list
}

fn write_index(saved_dir: &Path, accounts: &[SavedAccount]) {
    let mut map = serde_json::Map::new();
    for acc in accounts {
        if let Ok(value) = serde_json::to_value(acc) {
            map.insert(acc.uid.clone(), value);
        }
    }
    if let Ok(text) = serde_json::to_string_pretty(&Value::Object(map)) {
        let _ = fs::write(saved_dir.join("index.json"), text);
    }
}

pub fn find_saved_account(uid: &str, edition: Edition, custom_dir: Option<&str>) -> Option<SavedAccount> {
    get_saved_accounts(edition, custom_dir)
        .into_iter()
        .find(|a| a.uid == uid)
}

pub fn format_last_used(ts: f64, is_current: bool) -> String {
    if !(ts > 0.0) {
        return "Never".to_string();
    }
    let Some(dt) = Local.timestamp_millis_opt((ts * 1000.0) as i64).single() else {
        return "Never".to_string();
    };
    let now = Local::now();
    if is_current {
        return format!("Active Now ({})", dt.format("%H:%M"));
    }
    let day = dt.date_naive();
    let today = now.date_naive();
    if day == today {
        format!("Today, {}", dt.format("%H:%M"))
    } else if day == today - chrono::Duration::days(1) {
        format!("Yesterday, {}", dt.format("%H:%M"))
    } else if (today - day).num_days() < 7 {
        format!("{} ({})", dt.format("%a, %b %d"), dt.format("%H:%M"))
    } else {
        dt.format("%Y-%m-%d %H:%M").to_string()
    }
}

// ---------------------------------------------------------------------------
// Activation / switching
// ---------------------------------------------------------------------------

pub struct ActivationResult {
    pub ok: bool,
    pub message: String,
    pub email: String,
}

/// Write target credentials and the account snapshot into the active profile.
/// The caller must ensure WorkBuddy is not running.
pub fn activate_account_files(
    target_uid: &str,
    edition: Edition,
    custom_dir: Option<&str>,
) -> ActivationResult {
    let saved = get_saved_accounts(edition, custom_dir);
    let Some(target) = saved.iter().find(|a| a.uid == target_uid) else {
        return ActivationResult {
            ok: false,
            message: format!("Account credentials for {target_uid} not found in saved accounts."),
            email: String::new(),
        };
    };
    let target_info_file = PathBuf::from(&target.file);
    if !target_info_file.exists() {
        return ActivationResult {
            ok: false,
            message: format!("Credentials file {} is missing.", target_info_file.display()),
            email: String::new(),
        };
    }
    let Ok(text) = fs::read_to_string(&target_info_file) else {
        return ActivationResult {
            ok: false,
            message: format!("Failed to parse credentials for {target_uid}."),
            email: String::new(),
        };
    };
    let Ok(target_data) = serde_json::from_str::<Value>(&text) else {
        return ActivationResult {
            ok: false,
            message: format!("Failed to parse credentials for {target_uid}."),
            email: String::new(),
        };
    };
    let target_acc = target_data.get("account").cloned().unwrap_or(Value::Null);
    let labels = get_account_labels(edition, custom_dir);
    let target_email = labels
        .get(target_uid)
        .cloned()
        .unwrap_or_else(|| {
            let nick = db::json_str(&target_acc, "nickname");
            if nick.is_empty() {
                target_uid.to_string()
            } else {
                nick
            }
        });

    let auth_dir = paths::active_auth_dir(edition, custom_dir);
    let _ = fs::create_dir_all(&auth_dir);
    let auth_filename = active_auth_filename(edition);
    let active_auth_file = auth_dir.join(auth_filename);
    let saved_dir = saved_dir();

    // Save the current active session into saved_accounts before overwriting.
    if active_auth_file.exists() {
        if let Some((curr_uid, _, _)) = parse_info_file(&active_auth_file) {
            let _ = fs::copy(&active_auth_file, saved_dir.join(format!("{curr_uid}.info")));
        }
    }

    if let Err(err) = fs::copy(&target_info_file, &active_auth_file) {
        return ActivationResult {
            ok: false,
            message: format!("Failed to write active credentials: {err}"),
            email: String::new(),
        };
    }

    let logout_marker = auth_dir.join(format!("{auth_filename}.logged-out"));
    if logout_marker.exists() {
        let _ = fs::remove_file(&logout_marker);
    }

    // Update account-snapshot.json in the WorkBuddy data directory.
    let workbuddy_dir = paths::resolve_workbuddy_dir(edition, custom_dir);
    let skel_dir = workbuddy_dir.join("storage").join("skeleton");
    let _ = fs::create_dir_all(&skel_dir);
    let snapshot_file = skel_dir.join("account-snapshot.json");
    let snapshot_content = json!({
        "primary": {
            "version": 1,
            "uid": target_uid,
            "nickname": target_email,
            "type": target_acc.get("type").cloned().unwrap_or_else(|| json!("personal")),
            "editionType": target_acc.get("editionType").cloned().unwrap_or_else(|| json!("free")),
            "isPro": target_acc.get("isPro").cloned().unwrap_or_else(|| json!(false)),
            "isAdmin": target_acc.get("isAdmin").cloned().unwrap_or_else(|| json!(false)),
            "oneidAccountId": target_acc.get("oneidAccountId").cloned().unwrap_or_else(|| json!("")),
            "enableArdotDesign": target_acc.get("enableArdotDesign").cloned().unwrap_or_else(|| json!(false)),
            "savedAt": now_ms() as i64,
        }
    });
    if let Ok(snap_text) = serde_json::to_string_pretty(&snapshot_content) {
        if let Err(err) = fs::write(&snapshot_file, snap_text) {
            return ActivationResult {
                ok: false,
                message: format!("Failed to update account-snapshot.json: {err}"),
                email: String::new(),
            };
        }
    }

    // Refresh mtimes and index.
    let mut updated = get_saved_accounts(edition, custom_dir);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    for acc in &mut updated {
        if acc.uid == target_uid {
            acc.mtime = now;
        }
    }
    updated.sort_by(|a, b| {
        b.mtime
            .partial_cmp(&a.mtime)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    write_index(&saved_dir, &updated);

    ActivationResult {
        ok: true,
        message: format!("Activated credentials for {target_email}."),
        email: target_email,
    }
}

/// Switch the signed-in account in WorkBuddy without manual login.
pub fn switch_active_account(
    target_uid: &str,
    edition: Edition,
    custom_dir: Option<&str>,
    restart_app: bool,
) -> (bool, String) {
    let saved = get_saved_accounts(edition, custom_dir);
    if !saved.iter().any(|a| a.uid == target_uid) {
        return (
            false,
            format!("Account credentials for {target_uid} not found in saved accounts."),
        );
    }
    let _ = crate::process::kill_workbuddy_processes();
    std::thread::sleep(Duration::from_millis(1200));
    let res = activate_account_files(target_uid, edition, custom_dir);
    if !res.ok {
        return (false, res.message);
    }
    if restart_app {
        let (ok, launch_msg) = crate::process::launch_workbuddy("", &[], &[]);
        if ok {
            return (
                true,
                format!(
                    "Successfully switched WorkBuddy login to {} and restarted WorkBuddy.",
                    res.email
                ),
            );
        }
        return (
            true,
            format!(
                "Switched login to {}. Please launch WorkBuddy manually ({}).",
                res.email, launch_msg
            ),
        );
    }
    (
        true,
        format!("Successfully switched WorkBuddy login to {}.", res.email),
    )
}

// ---------------------------------------------------------------------------
// Diagnostics
// ---------------------------------------------------------------------------

fn read_snapshot_primary(workbuddy_dir: &Path) -> (String, String) {
    let snap = workbuddy_dir
        .join("storage")
        .join("skeleton")
        .join("account-snapshot.json");
    let Ok(text) = fs::read_to_string(&snap) else {
        return (String::new(), String::new());
    };
    let Ok(data) = serde_json::from_str::<Value>(&text) else {
        return (String::new(), String::new());
    };
    let Some(primary) = data.get("primary") else {
        return (String::new(), String::new());
    };
    (
        db::json_str(primary, "uid"),
        db::json_str(primary, "nickname"),
    )
}

/// Current signed-in uid and nickname from the client's account snapshot.
pub fn current_account(edition: Edition, custom_dir: Option<&str>) -> (String, String) {
    let dir = paths::resolve_workbuddy_dir(edition, custom_dir);
    read_snapshot_primary(&dir)
}

fn read_storage_json_uid() -> String {
    let Some(path) = paths::platform_storage_json() else {
        return String::new();
    };
    let Ok(text) = fs::read_to_string(&path) else {
        return String::new();
    };
    let Ok(data) = serde_json::from_str::<Value>(&text) else {
        return String::new();
    };
    db::json_str(&data, "genie.userId")
}

fn read_daemon_uid(workbuddy_dir: &Path) -> String {
    let daemon_log = workbuddy_dir.join("logs").join("daemon.log");
    let Ok(meta) = fs::metadata(&daemon_log) else {
        return String::new();
    };
    let Ok(mut fh) = fs::File::open(&daemon_log) else {
        return String::new();
    };
    let size = meta.len();
    let _ = fh.seek(SeekFrom::Start(size.saturating_sub(200_000)));
    let mut buf = Vec::new();
    let _ = fh.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);
    let re = Regex::new(r#"\\?"userId\\?"\s*:\s*\\?"([0-9a-fA-F-]{36})"#).unwrap();
    let mut uid = String::new();
    for line in text.lines() {
        if line.contains("listSessions") {
            if let Some(caps) = re.captures(line) {
                uid = caps[1].to_string();
            }
        }
    }
    uid
}

fn timestamp_secs(value: f64) -> f64 {
    if value > 1e11 {
        value / 1000.0
    } else {
        value
    }
}

/// Collect diagnostic and account distribution information.
pub fn get_diagnose_info(edition: Edition, custom_dir: Option<&str>) -> Diagnostics {
    let workbuddy_dir = paths::resolve_workbuddy_dir(edition, custom_dir);
    let db_path = workbuddy_dir.join("workbuddy.db");
    let memory_dir = workbuddy_dir.join("memory");
    let connectors_dir = workbuddy_dir.join("connectors");

    let (client_login_uid, client_nickname) = read_snapshot_primary(&workbuddy_dir);
    let storage_json_uid = read_storage_json_uid();
    let daemon_uid = read_daemon_uid(&workbuddy_dir);

    let mut all_uids: HashSet<String> = HashSet::new();
    let mut session_counts: HashMap<String, i64> = HashMap::new();
    let mut space_counts: HashMap<String, i64> = HashMap::new();
    let mut db_session_ts: HashMap<String, f64> = HashMap::new();
    let mut db_space_ts: HashMap<String, f64> = HashMap::new();

    if db_path.exists() {
        if let Ok(conn) = db::open_ro(&db_path) {
            if let Ok(mut stmt) =
                conn.prepare("SELECT user_id, COUNT(*) FROM sessions WHERE user_id IS NOT NULL GROUP BY user_id")
            {
                if let Ok(rows) = stmt.query_map([], |row| {
                    Ok((row.get::<_, Option<String>>(0)?, row.get::<_, i64>(1)?))
                }) {
                    for (uid, count) in rows.flatten() {
                        if let Some(uid) = uid.filter(|u| !u.is_empty()) {
                            all_uids.insert(uid.clone());
                            session_counts.insert(uid, count);
                        }
                    }
                }
            }
            if let Ok(mut stmt) = conn.prepare(
                "SELECT user_id, MAX(COALESCE(last_activity_at, updated_at, created_at)) FROM sessions WHERE user_id IS NOT NULL GROUP BY user_id",
            ) {
                if let Ok(rows) = stmt.query_map([], |row| {
                    Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<f64>>(1)?))
                }) {
                    for (uid, ts) in rows.flatten() {
                        if let (Some(uid), Some(ts)) = (uid.filter(|u| !u.is_empty()), ts) {
                            db_session_ts.insert(uid, timestamp_secs(ts));
                        }
                    }
                }
            }
            if db::table_exists(&conn, "spaces") {
                if let Ok(mut stmt) =
                    conn.prepare("SELECT user_id, COUNT(*) FROM spaces WHERE user_id IS NOT NULL GROUP BY user_id")
                {
                    if let Ok(rows) = stmt.query_map([], |row| {
                        Ok((row.get::<_, Option<String>>(0)?, row.get::<_, i64>(1)?))
                    }) {
                        for (uid, count) in rows.flatten() {
                            if let Some(uid) = uid.filter(|u| !u.is_empty()) {
                                all_uids.insert(uid.clone());
                                space_counts.insert(uid, count);
                            }
                        }
                    }
                }
                if let Ok(mut stmt) = conn.prepare(
                    "SELECT user_id, MAX(updated_at) FROM spaces WHERE user_id IS NOT NULL GROUP BY user_id",
                ) {
                    if let Ok(rows) = stmt.query_map([], |row| {
                        Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<f64>>(1)?))
                    }) {
                        for (uid, ts) in rows.flatten() {
                            if let (Some(uid), Some(ts)) = (uid.filter(|u| !u.is_empty()), ts) {
                                db_space_ts.insert(uid, timestamp_secs(ts));
                            }
                        }
                    }
                }
            }
        }
    }

    let mut memory_sizes: HashMap<String, i64> = HashMap::new();
    let mut memory_mtimes: HashMap<String, f64> = HashMap::new();
    if memory_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&memory_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.ends_with("_memory.md") {
                    continue;
                }
                let uid = name.trim_end_matches("_memory.md").to_string();
                all_uids.insert(uid.clone());
                let meta = entry.metadata().ok();
                memory_sizes.insert(uid.clone(), meta.as_ref().map(|m| m.len() as i64).unwrap_or(0));
                memory_mtimes.insert(uid, meta.as_ref().map(mtime_secs).unwrap_or(0.0));
            }
        }
    }

    let mut connector_info: HashMap<String, (i64, i64)> = HashMap::new();
    if connectors_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&connectors_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false)
                    || name == "default"
                    || name == "skills"
                    || name.starts_with('.')
                {
                    continue;
                }
                all_uids.insert(name.clone());
                let mut mcps = 0i64;
                let mut conns = 0i64;
                if let Ok(text) = fs::read_to_string(entry.path().join("mcp.json")) {
                    if let Ok(data) = serde_json::from_str::<Value>(&text) {
                        mcps = data
                            .get("mcpServers")
                            .and_then(Value::as_object)
                            .map(|m| m.len() as i64)
                            .unwrap_or(0);
                    }
                }
                if let Ok(text) = fs::read_to_string(entry.path().join("connector-states.json")) {
                    if let Ok(data) = serde_json::from_str::<Value>(&text) {
                        conns = data.as_object().map(|m| m.len() as i64).unwrap_or(0);
                    }
                }
                connector_info.insert(name, (mcps, conns));
            }
        }
    }

    if !client_login_uid.is_empty() {
        all_uids.insert(client_login_uid.clone());
    }
    if !storage_json_uid.is_empty() {
        all_uids.insert(storage_json_uid.clone());
    }

    let labels = get_account_labels(edition, custom_dir);
    let saved_accounts = get_saved_accounts(edition, custom_dir);
    let saved_map: HashMap<&str, &SavedAccount> =
        saved_accounts.iter().map(|a| (a.uid.as_str(), a)).collect();

    let mut accounts: Vec<AccountRow> = Vec::new();
    let now = now_ms() / 1000.0;
    for uid in &all_uids {
        let mem_b = *memory_sizes.get(uid).unwrap_or(&0);
        let (mcp, conn) = *connector_info.get(uid).unwrap_or(&(0, 0));
        let is_curr = if !client_login_uid.is_empty() {
            uid == &client_login_uid
        } else {
            uid == &storage_json_uid
        };
        let email = labels.get(uid).cloned().unwrap_or_default();
        let has_login = saved_map.contains_key(uid.as_str());
        let mut candidates: Vec<f64> = Vec::new();
        if let Some(acc) = saved_map.get(uid.as_str()) {
            if acc.mtime > 0.0 {
                candidates.push(acc.mtime);
            }
        }
        if let Some(ts) = db_session_ts.get(uid) {
            candidates.push(*ts);
        }
        if let Some(ts) = db_space_ts.get(uid) {
            candidates.push(*ts);
        }
        if let Some(ts) = memory_mtimes.get(uid) {
            candidates.push(*ts);
        }
        if is_curr {
            candidates.push(now);
        }
        let last_used_ts = candidates.into_iter().fold(0.0, f64::max);
        let last_used_str = format_last_used(last_used_ts, is_curr);
        let quota_info = quota::get_account_quota(uid, edition, custom_dir, None);

        accounts.push(AccountRow {
            user_id: uid.clone(),
            email,
            has_saved_login: has_login,
            last_used_ts,
            last_used_str,
            hy4_quota_str: quota_info.status_str.clone(),
            hy4_is_capped: quota_info.is_capped,
            quota_info,
            sessions_count: *session_counts.get(uid).unwrap_or(&0),
            groups_count: *space_counts.get(uid).unwrap_or(&0),
            memory_size: mem_b,
            memory_str: if mem_b > 0 {
                format!("{:.1} KB", mem_b as f64 / 1024.0)
            } else {
                "-".to_string()
            },
            mcp_count: mcp,
            conn_count: conn,
            conn_str: format!("{mcp} mcp / {conn} conn"),
            is_current: is_curr,
        });
    }
    accounts.sort_by(|a, b| {
        (!a.is_current)
            .cmp(&(!b.is_current))
            .then_with(|| {
                b.last_used_ts
                    .partial_cmp(&a.last_used_ts)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| b.sessions_count.cmp(&a.sessions_count))
            .then_with(|| b.groups_count.cmp(&a.groups_count))
    });

    let nickname = if !client_nickname.is_empty() {
        client_nickname
    } else {
        labels.get(&client_login_uid).cloned().unwrap_or_default()
    };

    Diagnostics {
        workbuddy_dir: workbuddy_dir.to_string_lossy().into_owned(),
        edition: edition.as_str().to_string(),
        db_exists: db_path.exists(),
        client_login_uid: client_login_uid.clone(),
        client_nickname: nickname,
        storage_json_uid: storage_json_uid.clone(),
        daemon_uid,
        has_mismatch: !client_login_uid.is_empty()
            && !storage_json_uid.is_empty()
            && client_login_uid != storage_json_uid,
        total_accounts: accounts.len(),
        accounts,
        saved_accounts,
    }
}

// ---------------------------------------------------------------------------
// Sessions, backups and task listings
// ---------------------------------------------------------------------------

fn format_ts_ms(value: i64) -> String {
    if value == 0 {
        return "-".to_string();
    }
    Local
        .timestamp_millis_opt(value)
        .single()
        .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| value.to_string())
}

/// List sessions in the selected database.
pub fn get_sessions(edition: Edition, custom_dir: Option<&str>, query: &str) -> Vec<Value> {
    let workbuddy_dir = paths::resolve_workbuddy_dir(edition, custom_dir);
    let db_path = workbuddy_dir.join("workbuddy.db");
    if !db_path.exists() {
        return Vec::new();
    }
    let labels = get_account_labels(edition, custom_dir);
    let Ok(conn) = db::open_ro(&db_path) else {
        return Vec::new();
    };
    let Ok(rows) = db::query_json_rows(
        &conn,
        "SELECT * FROM sessions ORDER BY last_activity_at DESC",
        &[],
    ) else {
        return Vec::new();
    };
    let q = query.trim().to_lowercase();
    let mut sessions = Vec::new();
    for r in rows {
        let sid = db::json_str(&r, "id");
        let title = {
            let t = db::json_str(&r, "title");
            if t.is_empty() {
                "(Untitled session)".to_string()
            } else {
                t
            }
        };
        let cwd = db::json_str(&r, "cwd");
        let uid = db::json_str(&r, "user_id");
        let u_email = labels.get(&uid).cloned().unwrap_or_default();
        if !q.is_empty()
            && !sid.to_lowercase().contains(&q)
            && !title.to_lowercase().contains(&q)
            && !cwd.to_lowercase().contains(&q)
            && !uid.to_lowercase().contains(&q)
            && !u_email.to_lowercase().contains(&q)
        {
            continue;
        }
        let mut last_ts = db::json_i64(&r, "last_activity_at");
        if last_ts == 0 {
            last_ts = db::json_i64(&r, "updated_at");
        }
        let created_ts = db::json_i64(&r, "created_at");
        sessions.push(json!({
            "id": sid,
            "title": title,
            "user_id": uid,
            "user_email": u_email,
            "status": db::json_str(&r, "status"),
            "cwd": cwd,
            "created_at": format_ts_ms(created_ts),
            "last_activity_at": format_ts_ms(last_ts),
            "raw_last_activity": last_ts,
        }));
    }
    sessions
}

/// Get details of a single session.
pub fn get_session_details(
    edition: Edition,
    session_id: &str,
    custom_dir: Option<&str>,
) -> Option<Value> {
    let workbuddy_dir = paths::resolve_workbuddy_dir(edition, custom_dir);
    let db_path = workbuddy_dir.join("workbuddy.db");
    if !db_path.exists() {
        return None;
    }
    let conn = db::open_ro(&db_path).ok()?;
    let mut rows = db::query_json_rows(
        &conn,
        "SELECT * FROM sessions WHERE id = ?1",
        &[&session_id],
    )
    .ok()?;
    let mut data = rows.pop()?;
    let last_ts = {
        let v = db::json_i64(&data, "last_activity_at");
        if v != 0 {
            v
        } else {
            db::json_i64(&data, "updated_at")
        }
    };
    if last_ts != 0 {
        if let Some(obj) = data.as_object_mut() {
            obj.insert("last_activity_at".to_string(), json!(format_ts_ms(last_ts)));
        }
    }
    let has_tasks = workbuddy_dir.join("tasks").join(session_id).exists()
        || workbuddy_dir
            .join("todos")
            .join(format!("{session_id}.json"))
            .exists();
    if let Some(obj) = data.as_object_mut() {
        obj.insert("has_tasks".to_string(), json!(has_tasks));
    }
    Some(data)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupRow {
    pub tag: String,
    pub path: String,
    pub created_at: String,
    pub kind: String,
    pub kind_label: String,
    pub source_uid: String,
    pub source_email: String,
    pub target_uid: String,
    pub target_email: String,
    pub session_id: String,
    pub has_db: bool,
    pub has_mem: bool,
    pub has_conn: bool,
    pub has_edge: bool,
    pub meta: Value,
}

/// Scan and retrieve all backups from both editions.
pub fn get_backups(edition: Option<Edition>, custom_dir: Option<&str>) -> Vec<BackupRow> {
    let mut dirs_to_scan: Vec<PathBuf> = Vec::new();
    if let Some(custom) = custom_dir.map(str::trim).filter(|s| !s.is_empty()) {
        dirs_to_scan.push(PathBuf::from(custom).join("migrate_backups"));
    } else {
        let home = paths::home();
        dirs_to_scan.push(home.join(".workbuddy").join("migrate_backups"));
        dirs_to_scan.push(home.join(".workbuddy-ai").join("migrate_backups"));
    }
    let labels = get_account_labels(edition.unwrap_or(Edition::Intl), custom_dir);
    let mut seen_tags: HashSet<String> = HashSet::new();
    let mut backups = Vec::new();

    for b_dir in dirs_to_scan {
        if !b_dir.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&b_dir) else {
            continue;
        };
        let mut items: Vec<PathBuf> = entries
            .flatten()
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .map(|e| e.path())
            .collect();
        items.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
        for item in items {
            let tag = item
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !seen_tags.insert(tag.clone()) {
                continue;
            }
            let meta = fs::read_to_string(item.join("meta.json"))
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                .unwrap_or_else(|| json!({}));
            let created_at = {
                let v = db::json_str(&meta, "created_at");
                if v.is_empty() {
                    let t = db::json_str(&meta, "timestamp");
                    if t.is_empty() { "-".to_string() } else { t }
                } else {
                    v
                }
            };
            let mut kind = db::json_str(&meta, "kind");
            if kind.is_empty() {
                kind = if meta.get("target_uid").is_some() {
                    "account".to_string()
                } else {
                    "session".to_string()
                };
            }
            let source_uid = db::json_str(&meta, "source_uid");
            let target_uid = db::json_str(&meta, "target_uid");
            let session_id = db::json_str(&meta, "session_id");
            let has_db = item.join("workbuddy.db").exists() || item.join("snapshot_src.db").exists();
            let has_mem = fs::read_dir(&item)
                .map(|rd| {
                    rd.flatten().any(|e| {
                        e.file_name().to_string_lossy().ends_with("_memory.md")
                    })
                })
                .unwrap_or(false);
            let has_conn = fs::read_dir(&item)
                .map(|rd| {
                    rd.flatten().any(|e| {
                        e.file_type().map(|t| t.is_dir()).unwrap_or(false)
                            && e.file_name() != "files"
                            && e.file_name() != "edge-sync"
                    })
                })
                .unwrap_or(false);
            let has_edge = item.join("edge-sync").exists();
            let kind_label = if kind.starts_with("session") {
                "Single Session"
            } else {
                "Full Account Merge"
            };
            backups.push(BackupRow {
                tag,
                path: item.to_string_lossy().into_owned(),
                created_at,
                kind,
                kind_label: kind_label.to_string(),
                source_email: labels.get(&source_uid).cloned().unwrap_or_default(),
                target_email: labels.get(&target_uid).cloned().unwrap_or_default(),
                source_uid,
                target_uid,
                session_id,
                has_db,
                has_mem,
                has_conn,
                has_edge,
                meta,
            });
        }
    }
    backups
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskListRow {
    pub session_id: String,
    pub session_title: String,
    pub kind: String,
    pub count: usize,
    pub path: String,
}

/// List historical tasks and todos.
pub fn get_tasks(edition: Edition, custom_dir: Option<&str>) -> Vec<TaskListRow> {
    let workbuddy_dir = paths::resolve_workbuddy_dir(edition, custom_dir);
    let tasks_dir = workbuddy_dir.join("tasks");
    let todos_dir = workbuddy_dir.join("todos");
    let db_path = workbuddy_dir.join("workbuddy.db");

    let mut titles: HashMap<String, String> = HashMap::new();
    if db_path.exists() {
        if let Ok(conn) = db::open_ro(&db_path) {
            if let Ok(mut stmt) = conn.prepare("SELECT id, title FROM sessions") {
                if let Ok(rows) = stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                }) {
                    for (sid, title) in rows.flatten() {
                        titles.insert(
                            sid,
                            title.filter(|t| !t.is_empty()).unwrap_or_else(|| "(Untitled session)".to_string()),
                        );
                    }
                }
            }
        }
    }

    let mut results = Vec::new();
    let mut found: HashSet<String> = HashSet::new();
    if tasks_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&tasks_dir) {
            for entry in entries.flatten() {
                if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    continue;
                }
                let sid = entry.file_name().to_string_lossy().into_owned();
                found.insert(sid.clone());
                let count = fs::read_dir(entry.path())
                    .map(|rd| {
                        rd.flatten()
                            .filter(|e| {
                                e.path().extension().and_then(|x| x.to_str()) == Some("json")
                            })
                            .count()
                    })
                    .unwrap_or(0);
                results.push(TaskListRow {
                    session_title: titles
                        .get(&sid)
                        .cloned()
                        .unwrap_or_else(|| "(Unknown session)".to_string()),
                    session_id: sid,
                    kind: "tasks".to_string(),
                    count,
                    path: entry.path().to_string_lossy().into_owned(),
                });
            }
        }
    }
    if todos_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&todos_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|x| x.to_str()) != Some("json") {
                    continue;
                }
                let sid = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if found.contains(&sid) {
                    continue;
                }
                results.push(TaskListRow {
                    session_title: titles
                        .get(&sid)
                        .cloned()
                        .unwrap_or_else(|| "(Unknown session)".to_string()),
                    session_id: sid,
                    kind: "todos".to_string(),
                    count: 1,
                    path: path.to_string_lossy().into_owned(),
                });
            }
        }
    }
    results
}

/// Read the account uid from a `.info` JSON document (used by tests).
pub fn info_uid(data: &Value) -> String {
    data.get("account")
        .map(|a| db::json_str(a, "uid"))
        .unwrap_or_default()
}

/// Current local date, used by the UI.
pub fn today_string() -> String {
    let now = Local::now();
    format!("{:04}-{:02}-{:02}", now.year(), now.month(), now.day())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[test]
    fn auth_filenames_and_info_uid() {
        assert_eq!(active_auth_filename(Edition::Intl), "workbuddy-desktop-ai.info");
        assert_eq!(active_auth_filename(Edition::Domestic), "workbuddy-desktop.info");
        assert_eq!(info_uid(&json!({"account": {"uid": "u-1"}})), "u-1");
        assert_eq!(info_uid(&json!({"account": {"uid": 42}})), "42");
        assert_eq!(info_uid(&json!({"uid": "top-level"})), "");
        assert_eq!(info_uid(&json!(null)), "");
        let today = today_string();
        assert_eq!(today.len(), 10);
        assert_eq!(today.matches('-').count(), 2);
    }

    #[test]
    fn saved_accounts_sync_from_all_auth_directories() {
        let tmp = TempDir::new("saved_auth_dirs");
        let saved_dir = tmp.join("saved_accounts");
        std::fs::create_dir_all(&saved_dir).unwrap();
        let new_intl = tmp.join("home/.workbuddy-ai/auth");
        let new_shared = tmp.join("home/.workbuddy/auth");
        let legacy = tmp.join("legacy/CodeBuddyExtension/Data/Public/auth");
        std::fs::create_dir_all(&new_intl).unwrap();
        std::fs::create_dir_all(&new_shared).unwrap();
        std::fs::create_dir_all(&legacy).unwrap();

        let info = |uid: &str, email: &str| {
            json!({"account": {"uid": uid, "nickname": email, "uin": "1"}}).to_string()
        };
        std::fs::write(
            new_intl.join("workbuddy-desktop-ai.info"),
            info("u-intl-active", "intl@example.com"),
        )
        .unwrap();
        std::fs::write(
            new_shared.join("workbuddy-desktop-ai.2026-12-23T10-00-00Z.1.abc.info"),
            info("u-intl-snapshot", "snapshot@example.com"),
        )
        .unwrap();
        std::fs::write(
            legacy.join("workbuddy-desktop-ai.info"),
            info("u-legacy", "legacy@example.com"),
        )
        .unwrap();
        std::fs::write(
            saved_dir.join("u-existing.info"),
            info("u-existing", "existing@example.com"),
        )
        .unwrap();

        let mut labels = HashMap::new();
        labels.insert("u-intl-active".to_string(), "Intl Label".to_string());
        let list = collect_saved_accounts(
            &saved_dir,
            &labels,
            &[new_intl, new_shared, legacy],
        );
        let mut uids: Vec<&str> = list.iter().map(|a| a.uid.as_str()).collect();
        uids.sort();
        assert_eq!(
            uids,
            vec!["u-existing", "u-intl-active", "u-intl-snapshot", "u-legacy"]
        );
        let active = list.iter().find(|a| a.uid == "u-intl-active").unwrap();
        assert_eq!(active.email, "Intl Label");
        assert!(saved_dir.join("u-intl-snapshot.info").exists());
        assert!(saved_dir.join("index.json").exists());
    }

    #[test]
    fn last_used_formatting() {
        assert_eq!(format_last_used(0.0, false), "Never");
        assert_eq!(format_last_used(-1.0, true), "Never");

        let now = Local::now().timestamp() as f64;
        assert!(format_last_used(now, true).starts_with("Active Now ("));
        assert!(format_last_used(now, false).starts_with("Today, "));
        let yesterday = now - 86_400.0;
        assert!(format_last_used(yesterday, false).starts_with("Yesterday, "));
        let three_days = now - 3.0 * 86_400.0;
        let recent = format_last_used(three_days, false);
        assert!(!recent.starts_with("Today"));
        assert!(recent.contains('(') && recent.contains(')'));
        let old = now - 30.0 * 86_400.0;
        let old_text = format_last_used(old, false);
        assert_eq!(old_text.len(), 16);
        assert!(!old_text.starts_with("Today"));
    }
}
