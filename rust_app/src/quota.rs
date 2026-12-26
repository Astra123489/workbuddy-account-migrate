//! Free-model quota evidence: client log 429 parsing and cap-file inspection.
//!
//! A `model-rate-limit-cap` file alone is not proof that an account is out of
//! quota: the client also rewrites it from conversation state when a handed-off
//! conversation is opened.  Only a real HTTP 429 quota error from the client
//! log is trusted, matched to the cap file by time and reset instant.

use chrono::{DateTime, Datelike, FixedOffset, Local, NaiveDateTime, TimeZone, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::paths::{self, Edition};

pub const TRACKED_FREE_MODELS: [(&str, &str); 5] = [
    ("deepseek-v4.1-flash", "DeepSeek-V4.1-Flash"),
    ("hy4-flash-free", "HY4-Flash (Free)"),
    ("hy4-flash", "HY4-Flash"),
    ("glm-5.3-flash", "GLM-5.3-Flash"),
    ("gemini-3.5-flash", "Gemini-3.5-Flash"),
];

/// Built-in free ? paid model fallbacks (credits).  Only used when no
/// WorkBuddy product config is available (`ModelRateLimitCap.lines`).
pub const PAID_MODEL_FALLBACKS: [(&str, &str, &str); 3] = [
    (
        "deepseek-v4.1-flash",
        "deepseek-v4.1-flash-sg",
        "DeepSeek-V4.1-Flash (Credits)",
    ),
    ("hy4-flash-free", "hy4flash", "Hy4 flash (Credits)"),
    ("hy4-flash", "hy4flash", "Hy4 flash (Credits)"),
];

pub const QUOTA_KIND_FREE: &str = "free_quota";
pub const QUOTA_KIND_CREDIT: &str = "credit";

/// Caps shared from other machines through the GitHub Gist quota sync:
/// uid -> model key -> reset instant (epoch ms).
static SYNCED_CAPS: OnceLock<RwLock<HashMap<String, HashMap<String, f64>>>> = OnceLock::new();

fn synced_caps_lock() -> &'static RwLock<HashMap<String, HashMap<String, f64>>> {
    SYNCED_CAPS.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Replace the caps shared from other machines (quota sync cache).
pub fn set_synced_caps(caps: HashMap<String, HashMap<String, f64>>) {
    if let Ok(mut guard) = synced_caps_lock().write() {
        *guard = caps;
    }
}

/// Caps shared for one account (empty when none).
pub fn synced_caps_for(uid: &str) -> HashMap<String, f64> {
    synced_caps_lock()
        .read()
        .ok()
        .and_then(|guard| guard.get(uid).cloned())
        .unwrap_or_default()
}

/// One free model discovered from WorkBuddy's product config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelEntry {
    pub key: String,
    pub free_id: String,
    pub name: String,
    pub paid_id: Option<String>,
    pub paid_name: Option<String>,
}

type RegistrySignature = Vec<(PathBuf, u64, u64)>;
type RegistryCache = Mutex<HashMap<String, (RegistrySignature, Vec<ModelEntry>)>>;

fn registry_cache() -> &'static RegistryCache {
    static CACHE: OnceLock<RegistryCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Canonical key for a WorkBuddy free-model id.  Preserves the historical
/// HY4 / GLM / Gemini keys; new models keep their exact `freeId`.
pub fn normalize_free_key(free_id: &str) -> String {
    let low = free_id.trim().to_ascii_lowercase();
    if matches!(low.as_str(), "hy4flash-free" | "hy4-flash-free" | "hunyuan-flash-free") {
        return "hy4-flash-free".to_string();
    }
    if matches!(low.as_str(), "hy4flash" | "hy4-flash" | "hunyuan-flash") {
        return "hy4-flash".to_string();
    }
    if (low.starts_with("glm-") || low.starts_with("gemini-")) && low.ends_with("-free") {
        return low[..low.len() - 5].to_string();
    }
    low
}

fn fallback_registry() -> Vec<ModelEntry> {
    TRACKED_FREE_MODELS
        .iter()
        .map(|(key, name)| {
            let fallback = PAID_MODEL_FALLBACKS.iter().find(|(k, _, _)| k == key);
            let paid_id = fallback.map(|(_, paid, _)| (*paid).to_string());
            let paid_name = fallback.map(|(_, _, paid_name)| (*paid_name).to_string());
            ModelEntry {
                key: (*key).to_string(),
                free_id: (*key).to_string(),
                name: (*name).to_string(),
                paid_id,
                paid_name,
            }
        })
        .collect()
}

/// Built-in fallback registry used when no product config exists.
#[allow(dead_code)]
pub fn fallback_model_entries() -> Vec<ModelEntry> {
    fallback_registry()
}

fn product_config_paths(workbuddy_dir: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    fn push_config_path(p: PathBuf, paths: &mut Vec<PathBuf>, seen: &mut HashSet<PathBuf>) {
        if p.is_file() && seen.insert(p.clone()) {
            paths.push(p);
        }
    }
    let push = push_config_path;
    let storage_dir = workbuddy_dir.join("storage");
    if let Ok(users) = fs::read_dir(&storage_dir) {
        let mut user_dirs: Vec<PathBuf> = users
            .flatten()
            .filter(|e| {
                e.file_type().map(|t| t.is_dir()).unwrap_or(false)
                    && e.file_name().to_string_lossy().starts_with("user-")
            })
            .map(|e| e.path())
            .collect();
        user_dirs.sort();
        for user_path in user_dirs {
            push(
                user_path.join("wb-product-config.json"),
                &mut paths,
                &mut seen,
            );
            let scoped_dir = user_path.join("scoped");
            if let Ok(scopes) = fs::read_dir(&scoped_dir) {
                let mut scope_dirs: Vec<PathBuf> = scopes
                    .flatten()
                    .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                    .map(|e| e.path())
                    .collect();
                scope_dirs.sort();
                for scope in scope_dirs {
                    push(
                        scope.join("wb-product-config.json"),
                        &mut paths,
                        &mut seen,
                    );
                }
            }
        }
    }
    let collect_snapshots = |dir: &Path, paths: &mut Vec<PathBuf>, seen: &mut HashSet<PathBuf>| {
        if let Ok(entries) = fs::read_dir(dir) {
            let mut files: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    p.is_file()
                        && name.starts_with("acc-product-config-v3-")
                        && name.ends_with(".json")
                })
                .collect();
            files.sort();
            for file in files {
                if file.is_file() && seen.insert(file.clone()) {
                    paths.push(file);
                }
            }
        }
    };
    collect_snapshots(
        &workbuddy_dir.join("product-snapshots"),
        &mut paths,
        &mut seen,
    );
    if paths.is_empty() {
        collect_snapshots(&workbuddy_dir.join("cache"), &mut paths, &mut seen);
    }
    paths
}

fn unwrap_product_config(data: &Value) -> Option<(&Value, Option<&Value>)> {
    let obj = data.as_object()?;
    if let Some(snapshot) = obj.get("product-config-snapshot").and_then(Value::as_object) {
        if let Some(inner) = snapshot.get("data") {
            if inner.is_object() {
                return Some((inner, snapshot.get("savedAt")));
            }
        }
    }
    Some((data, None))
}

fn config_timestamp(root: &Value, saved_at: Option<&Value>, path: &Path) -> f64 {
    let mut best = 0.0f64;
    let mut consider = |value: f64| {
        if value.is_finite() && value > best {
            best = value;
        }
    };
    for raw in [saved_at, root.get("date")] {
        let Some(raw) = raw else { continue };
        if let Some(n) = raw.as_f64() {
            if n > 0.0 {
                consider(if n > 1e11 { n / 1000.0 } else { n });
            }
        } else if let Some(text) = raw.as_str() {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
                consider(dt.timestamp_millis() as f64 / 1000.0);
            } else if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S%.f") {
                consider(Utc.from_utc_datetime(&naive).timestamp_millis() as f64 / 1000.0);
            }
        }
    }
    if best <= 0.0 {
        if let Ok(meta) = fs::metadata(path) {
            if let Ok(modified) = meta.modified() {
                if let Ok(dur) = modified.duration_since(UNIX_EPOCH) {
                    let value = dur.as_secs_f64();
                    if value.is_finite() && value > best {
                        best = value;
                    }
                }
            }
        }
    }
    best
}

/// Discover free models and their paid-credit mappings from WorkBuddy's own
/// product config.  Newest config wins for duplicate model ids; entries only
/// present in older configs (e.g. another signed-in account) are kept.
pub fn model_registry(edition: Edition, custom_dir: Option<&str>) -> Vec<ModelEntry> {
    let workbuddy_dir = paths::resolve_workbuddy_dir(edition, custom_dir);
    let paths = product_config_paths(&workbuddy_dir);
    let mut signature: RegistrySignature = Vec::new();
    for path in &paths {
        if let Ok(meta) = fs::metadata(path) {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            signature.push((path.clone(), mtime, meta.len()));
        }
    }
    let cache_key = workbuddy_dir.to_string_lossy().into_owned();
    if let Ok(guard) = registry_cache().lock() {
        if let Some((cached_sig, cached_entries)) = guard.get(&cache_key) {
            if *cached_sig == signature {
                return cached_entries.clone();
            }
        }
    }

    let mut configs: Vec<(f64, Value)> = Vec::new();
    for path in &paths {
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let Ok(data) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let Some((root, saved_at)) = unwrap_product_config(&data) else {
            continue;
        };
        let has_lines = root
            .get("productFeaturesConfig")
            .and_then(|v| v.get("ModelRateLimitCap"))
            .and_then(|v| v.get("lines"))
            .and_then(Value::as_array)
            .map(|lines| !lines.is_empty())
            .unwrap_or(false);
        if !has_lines {
            continue;
        }
        configs.push((config_timestamp(root, saved_at, path), root.clone()));
    }
    configs.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

    // Newest config wins for duplicate model ids, but models that only appear
    // in an older per-account copy must stay visible: WorkBuddy's hosted
    // product config can lag for one signed-in account (e.g. an older account
    // snapshot lists only 2 rate-limit lines while another lists Kimi), and
    // dropping those models made the tracked-model dropdown silently fall back
    // to DeepSeek on that account.
    let mut entries: Vec<ModelEntry> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (_, root) in &configs {
        let mut model_names: HashMap<String, String> = HashMap::new();
        if let Some(models) = root.get("models").and_then(Value::as_array) {
            for item in models {
                let id = item.get("id").and_then(Value::as_str).unwrap_or("").trim();
                let name = item.get("name").and_then(Value::as_str).unwrap_or("").trim();
                if !id.is_empty() && !name.is_empty() {
                    model_names.insert(id.to_ascii_lowercase(), name.to_string());
                }
            }
        }
        let lines = root
            .get("productFeaturesConfig")
            .and_then(|v| v.get("ModelRateLimitCap"))
            .and_then(|v| v.get("lines"))
            .and_then(Value::as_array);
        let Some(lines) = lines else { continue };
        for line in lines {
            let Some(obj) = line.as_object() else {
                continue;
            };
            let free_id = obj.get("freeId").and_then(Value::as_str).unwrap_or("").trim();
            if free_id.is_empty() {
                continue;
            }
            let key = normalize_free_key(free_id);
            if key.is_empty() || seen.contains(&key) {
                continue;
            }
            let mut name = obj
                .get("displayName")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if name.is_empty() {
                name = model_names
                    .get(&free_id.to_ascii_lowercase())
                    .or_else(|| model_names.get(&key))
                    .cloned()
                    .or_else(|| {
                        TRACKED_FREE_MODELS
                            .iter()
                            .find(|(k, _)| *k == key)
                            .map(|(_, n)| (*n).to_string())
                    })
                    .unwrap_or_else(|| key.clone());
            }
            let allow = obj.get("allowPaidSwitch").and_then(Value::as_bool);
            let paid_id = if allow == Some(false) {
                None
            } else {
                obj.get("paidId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
            };
            let paid_name = paid_id.as_ref().map(|_| format!("{name} (Credits)"));
            seen.insert(key.clone());
            entries.push(ModelEntry {
                key,
                free_id: free_id.to_string(),
                name,
                paid_id,
                paid_name,
            });
        }
    }
    if entries.is_empty() {
        entries = fallback_registry();
    }
    if let Ok(mut guard) = registry_cache().lock() {
        guard.insert(cache_key, (signature, entries.clone()));
    }
    entries
}

/// Free-model id -> display-name choices for the router UI/CLI.
pub fn free_model_choices(edition: Edition, custom_dir: Option<&str>) -> Vec<(String, String)> {
    model_registry(edition, custom_dir)
        .into_iter()
        .map(|entry| (entry.key, entry.name))
        .collect()
}

pub fn model_entry(
    free_key: &str,
    edition: Edition,
    custom_dir: Option<&str>,
) -> Option<ModelEntry> {
    let key = normalize_free_key(free_key);
    model_registry(edition, custom_dir)
        .into_iter()
        .find(|entry| entry.key == key)
}

/// Dynamic display name using WorkBuddy's product config.
pub fn display_name_for(model_id: &str, edition: Edition, custom_dir: Option<&str>) -> String {
    let raw = model_id.trim();
    let low = raw.to_ascii_lowercase();
    for entry in model_registry(edition, custom_dir) {
        if low == entry.key.to_ascii_lowercase() || low == entry.free_id.to_ascii_lowercase() {
            return entry.name;
        }
        if let Some(paid_id) = &entry.paid_id {
            if low == paid_id.to_ascii_lowercase() {
                return entry
                    .paid_name
                    .clone()
                    .unwrap_or_else(|| format!("{} (Credits)", entry.name));
            }
        }
    }
    display_name(raw)
}

/// Dynamic display name for an explicit WorkBuddy data directory.
pub fn display_name_in_dir(model_id: &str, root: &Path) -> String {
    let root_text = root.to_string_lossy().into_owned();
    display_name_for(model_id, Edition::Intl, Some(&root_text))
}

/// Resolve the paid-credit model for a tracked free model id.
pub fn paid_model_id(free_key: &str, edition: Edition, custom_dir: Option<&str>) -> Option<String> {
    let key = normalize_free_key(free_key);
    if let Some(entry) = model_entry(&key, edition, custom_dir) {
        if let Some(paid_id) = entry.paid_id {
            if !paid_id.is_empty() {
                return Some(paid_id);
            }
        }
        return None;
    }
    PAID_MODEL_FALLBACKS
        .iter()
        .find(|(k, _, _)| *k == key)
        .map(|(_, paid, _)| (*paid).to_string())
}

/// Paid line of a model id: returns `(free_model_id, paid_model_id)` when
/// `model_id` is either side of a WorkBuddy paid line (the `ModelRateLimitCap`
/// lines, e.g. `kimi-k3.2-flash` <-> `kimi-k3.2-flash-paid`). `free_model_id`
/// is the id WorkBuddy uses for the free model in its per-account cap state.
pub fn paid_line_for_model(
    model_id: &str,
    edition: Edition,
    custom_dir: Option<&str>,
) -> Option<(String, String)> {
    let low = model_id.trim().to_ascii_lowercase();
    if low.is_empty() {
        return None;
    }
    for entry in model_registry(edition, custom_dir) {
        let Some(paid_id) = entry.paid_id.clone().filter(|p| !p.trim().is_empty()) else {
            continue;
        };
        if low == entry.key.to_ascii_lowercase()
            || low == entry.free_id.to_ascii_lowercase()
            || low == paid_id.to_ascii_lowercase()
        {
            return Some((entry.free_id.clone(), paid_id));
        }
    }
    PAID_MODEL_FALLBACKS
        .iter()
        .find(|(free_key, paid, _)| {
            low == free_key.to_ascii_lowercase() || low == paid.to_ascii_lowercase()
        })
        .map(|(free_key, paid, _)| (free_key.to_string(), paid.to_string()))
}

/// True when `model_id` is the paid (credits) side of a paid line.
pub fn is_paid_model_id(model_id: &str, edition: Edition, custom_dir: Option<&str>) -> bool {
    let low = model_id.trim().to_ascii_lowercase();
    paid_line_for_model(model_id, edition, custom_dir)
        .map(|(_, paid)| paid.to_ascii_lowercase() == low)
        .unwrap_or(false)
}

pub fn display_name(model_id: &str) -> String {
    if let Some((key, _)) = TRACKED_FREE_MODELS.iter().find(|(k, _)| *k == model_id) {
        return model_name(key).to_string();
    }
    if let Some((_, _, name)) = PAID_MODEL_FALLBACKS.iter().find(|(_, paid, _)| *paid == model_id) {
        return (*name).to_string();
    }
    model_id.to_string()
}

pub const CAP_EVENT_WINDOW_MS: f64 = 10_000.0;
pub const RESET_MATCH_WINDOW_MS: f64 = 60_000.0;
const LOG_FINGERPRINT_BYTES: usize = 2048;

pub fn model_name(key: &str) -> &str {
    TRACKED_FREE_MODELS
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, name)| *name)
        .unwrap_or(key)
}

/// Map a WorkBuddy rate-limit model id onto a discovered free model.
pub fn free_model_key(
    model_id: &str,
    edition: Edition,
    custom_dir: Option<&str>,
) -> Option<String> {
    let raw = model_id.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return None;
    }
    let registry = model_registry(edition, custom_dir);
    let norm = normalize_free_key(&raw);
    for entry in &registry {
        let key = &entry.key;
        let free_id = entry.free_id.to_ascii_lowercase();
        if raw == *key || raw == free_id || norm == *key {
            return Some(key.clone());
        }
        let compact_raw: String = raw.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        let compact_key: String = key.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        if !compact_raw.is_empty() && compact_raw == compact_key {
            return Some(key.clone());
        }
    }
    let paid_ids: HashSet<String> = registry
        .iter()
        .filter_map(|e| e.paid_id.as_ref().map(|p| p.to_ascii_lowercase()))
        .collect();
    if paid_ids.contains(&raw)
        || raw.ends_with("-paid")
        || raw.contains("-sg")
        || raw.ends_with("-credits")
    {
        return None;
    }
    let keys: Vec<&str> = registry.iter().map(|e| e.key.as_str()).collect();
    let norm_no_free = norm.trim_end_matches("-free").trim_end_matches("_free");
    if let Some(key) = keys.iter().find(|key| **key == norm_no_free) {
        return Some((*key).to_string());
    }
    if raw.contains("deepseek") && raw.contains("flash") {
        return keys
            .iter()
            .find(|k| k.contains("deepseek") && k.contains("flash"))
            .or_else(|| keys.iter().find(|k| **k == "deepseek-v4.1-flash"))
            .map(|k| (*k).to_string());
    }
    if raw.contains("kimi") && raw.contains("flash") {
        return keys
            .iter()
            .find(|k| k.contains("kimi") && k.contains("flash"))
            .or_else(|| keys.iter().find(|k| **k == "kimi-k3.2-flash"))
            .map(|k| (*k).to_string());
    }
    if raw.contains("hy4")
        || raw.contains("hunyuan")
        || (raw.starts_with("hy") && raw.contains("flash"))
    {
        let candidates: Vec<&&str> = keys
            .iter()
            .filter(|k| k.contains("hy4") || k.contains("hunyuan") || k.starts_with("hy"))
            .collect();
        if raw.contains("free") {
            if let Some(k) = candidates.iter().find(|k| k.contains("free")) {
                return Some((**k).to_string());
            }
        }
        if let Some(k) = keys.iter().find(|k| **k == "hy4-flash") {
            return Some((*k).to_string());
        }
        if let Some(k) = candidates.iter().find(|k| k.contains("free")) {
            return Some((**k).to_string());
        }
        return None;
    }
    if raw.contains("glm") {
        return keys
            .iter()
            .find(|k| k.contains("glm") && k.contains("flash") == raw.contains("flash"))
            .or_else(|| keys.iter().find(|k| **k == "glm-5.3-flash"))
            .map(|k| (*k).to_string());
    }
    if raw.contains("gemini") {
        return keys
            .iter()
            .find(|k| k.contains("gemini") && k.contains("flash") == raw.contains("flash"))
            .or_else(|| keys.iter().find(|k| **k == "gemini-3.5-flash"))
            .map(|k| (*k).to_string());
    }
    None
}

fn is_bucket(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    obj.contains_key("resetAt")
        || obj.contains_key("optedIn")
        || obj.contains_key("remaining")
        || obj.contains_key("remain")
}

/// True for a cap entry Quest itself wrote in credit mode so the WorkBuddy
/// client keeps using the paid model (`questCreditMode` marker). Those entries
/// are not real free-quota caps and must not feed quota detection or sync.
pub fn is_quest_credit_mode_mark(bucket: &Value) -> bool {
    bucket
        .get(crate::client_state::CREDIT_MODE_MARK)
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Yield `(model_id, bucket)` from a `model-rate-limit-cap` payload.
pub fn iter_cap_entries(data: &Value) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    let Some(obj) = data.as_object() else {
        return out;
    };
    for (key, value) in obj {
        if is_bucket(value) {
            if !is_quest_credit_mode_mark(value) {
                out.push((key.clone(), value.clone()));
            }
        } else if let Some(inner) = value.as_object() {
            for (m_id, m_data) in inner {
                if is_bucket(m_data) && !is_quest_credit_mode_mark(m_data) {
                    out.push((m_id.clone(), m_data.clone()));
                }
            }
        }
    }
    out
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

/// Format an epoch-millisecond reset time in the local timezone.
pub fn friendly_reset(reset_ms: Option<f64>) -> Option<String> {
    let reset_ms = reset_ms?;
    if !reset_ms.is_finite() || reset_ms <= 0.0 {
        return None;
    }
    let reset_dt = Local.timestamp_millis_opt(reset_ms as i64).single()?;
    let today = Local::now().date_naive();
    let day = reset_dt.date_naive();
    let hm = reset_dt.format("%H:%M").to_string();
    if day == today {
        Some(format!("Today, {hm}"))
    } else if day == today + chrono::Duration::days(1) {
        Some(format!("Tomorrow, {hm}"))
    } else if day == today - chrono::Duration::days(1) {
        Some(format!("Yesterday, {hm}"))
    } else {
        Some(reset_dt.format("%Y-%m-%d %H:%M").to_string())
    }
}

fn regex_ts_client() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\[(\d{1,2}/\d{1,2}/\d{4}, \d{1,2}:\d{2}:\d{2}) ([AP]M)(?:\.(\d{1,3}))?").unwrap()
    })
}

fn regex_ts_iso() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2})(?:\.\d+)?Z?").unwrap())
}

fn regex_429() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#""error_category"\s*:\s*"quota""#).unwrap())
}

fn regex_model() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#""model"\s*:\s*"([^"]+)""#).unwrap())
}

fn regex_conversation() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#""conversation_id"\s*:\s*"([^"]+)""#).unwrap())
}

fn regex_subcategory() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#""error_subcategory"\s*:\s*"([^"]*)""#).unwrap())
}

/// Classify a real HTTP 429 quota record as free-quota exhaustion or paid
/// credit exhaustion.  The client's structured log sometimes reports the free
/// model id even for a paid request, so the subcategory/message decides.
pub fn classify_quota_kind(line: &str, subcategory: &str) -> &'static str {
    let sub = subcategory.to_ascii_lowercase();
    if sub.contains("balance") || sub.contains("credit") {
        return QUOTA_KIND_CREDIT;
    }
    let low = line.to_ascii_lowercase();
    if low.contains("credits exhausted") || low.contains("credit balance exhausted") {
        QUOTA_KIND_CREDIT
    } else {
        QUOTA_KIND_FREE
    }
}

fn regex_reset() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"usage will reset at (\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}) UTC([+-]\d{1,2})").unwrap()
    })
}

/// Parse the timestamp prefix of a client log line into epoch milliseconds.
pub fn quota_log_ts_ms(line: &str) -> Option<f64> {
    if let Some(caps) = regex_ts_client().captures(line) {
        let base = format!("{} {}", &caps[1], &caps[2]);
        let naive = NaiveDateTime::parse_from_str(&base, "%m/%d/%Y, %I:%M:%S %p").ok()?;
        let local = Local.from_local_datetime(&naive).single()?;
        let mut ms = 0i64;
        if let Some(frac) = caps.get(3) {
            let mut text = frac.as_str().to_string();
            while text.len() < 3 {
                text.push('0');
            }
            text.truncate(3);
            ms = text.parse::<i64>().unwrap_or(0);
        }
        return Some(local.timestamp_millis() as f64 + ms as f64);
    }
    if let Some(caps) = regex_ts_iso().captures(line) {
        let naive = NaiveDateTime::parse_from_str(&caps[1], "%Y-%m-%dT%H:%M:%S").ok()?;
        return Some(Utc.from_utc_datetime(&naive).timestamp_millis() as f64);
    }
    None
}

/// Parse `... your usage will reset at YYYY-MM-DD HH:MM:SS UTC+8`.
pub fn quota_log_reset_ms(line: &str) -> Option<f64> {
    let caps = regex_reset().captures(line)?;
    let naive = NaiveDateTime::parse_from_str(&caps[1], "%Y-%m-%d %H:%M:%S").ok()?;
    let offset_hours: i32 = caps[2].parse().ok()?;
    let offset = FixedOffset::east_opt(offset_hours * 3600)?;
    let aware = offset.from_local_datetime(&naive).single()?;
    Some(aware.timestamp_millis() as f64)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaEvent {
    pub ts_ms: f64,
    /// Selected tracked free model (router config model key).
    pub model: String,
    /// Actual model id written in the client log line.
    #[serde(default)]
    pub model_id: String,
    /// `free_quota` or `credit`.
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub subcategory: Option<String>,
    pub conversation_id: String,
    pub reset_at: Option<f64>,
    pub reset_friendly: Option<String>,
    pub file: String,
}

#[derive(Debug, Clone, Default)]
struct LogEntry {
    pos: u64,
    pending: Vec<u8>,
    events: Vec<RawEvent>,
    markers: Vec<(f64, f64)>,
    stat_size: u64,
    mtime_ns: u128,
    identity: u64,
    head: Vec<u8>,
    tail: Vec<u8>,
}

#[derive(Debug, Clone)]
struct RawEvent {
    ts_ms: f64,
    model_id: String,
    kind: String,
    subcategory: Option<String>,
    conversation_id: String,
    file: String,
}

static QUOTA_CACHE: OnceLock<Mutex<HashMap<String, LogEntry>>> = OnceLock::new();

fn quota_cache() -> &'static Mutex<HashMap<String, LogEntry>> {
    QUOTA_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn metadata_ns(meta: &fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn file_identity(meta: &fs::Metadata) -> u64 {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        return meta.creation_time();
    }
    #[cfg(not(target_os = "windows"))]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = meta;
        0
    }
}

fn scan_log_file(path: &Path) -> (Vec<RawEvent>, Vec<(f64, f64)>) {
    let key = path.to_string_lossy().into_owned();
    let mut cache = match quota_cache().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let Ok(stat) = fs::metadata(path) else {
        return (Vec::new(), Vec::new());
    };
    let size = stat.len();
    let mtime_ns = metadata_ns(&stat);
    let identity = file_identity(&stat);

    let mut entry = cache.get(&key).cloned();
    if let Some(e) = entry.as_ref() {
        if size < e.pos || (identity != 0 && e.identity != 0 && identity != e.identity) {
            entry = None;
        } else if size == e.pos && size > 0 && mtime_ns != e.mtime_ns {
            let mut changed = false;
            if let Ok(mut fh) = fs::File::open(path) {
                let mut head_now = vec![0u8; size.min(LOG_FINGERPRINT_BYTES as u64) as usize];
                if fh.read_exact(&mut head_now).is_ok() {
                    let tail_start = size.saturating_sub(LOG_FINGERPRINT_BYTES as u64);
                    let mut tail_now = vec![0u8; (size - tail_start) as usize];
                    if fh.seek(SeekFrom::Start(tail_start)).is_ok()
                        && fh.read_exact(&mut tail_now).is_ok()
                    {
                        changed = head_now != e.head || tail_now != e.tail;
                    }
                }
            }
            if changed {
                entry = None;
            }
        }
    }

    if let Some(e) = entry.as_ref() {
        if e.pos >= size && size == e.stat_size && mtime_ns == e.mtime_ns {
            return (e.events.clone(), e.markers.clone());
        }
    }

    let mut e = entry.unwrap_or_else(|| LogEntry {
        identity,
        ..Default::default()
    });
    let mut raw = Vec::new();
    if let Ok(mut fh) = fs::File::open(path) {
        if fh.seek(SeekFrom::Start(e.pos)).is_ok() {
            let _ = fh.read_to_end(&mut raw);
        }
    }
    e.stat_size = size;
    e.mtime_ns = mtime_ns;
    if identity != 0 {
        e.identity = identity;
    }
    if raw.is_empty() {
        cache.insert(key, e.clone());
        return (e.events, e.markers);
    }
    let old_pos = e.pos;
    e.pos += raw.len() as u64;
    if old_pos < LOG_FINGERPRINT_BYTES as u64 {
        let mut combined = e.head.clone();
        combined.extend_from_slice(&raw);
        combined.truncate(LOG_FINGERPRINT_BYTES);
        e.head = combined;
    }
    e.tail.extend_from_slice(&raw);
    if e.tail.len() > LOG_FINGERPRINT_BYTES {
        let start = e.tail.len() - LOG_FINGERPRINT_BYTES;
        e.tail = e.tail[start..].to_vec();
    }

    let mut data = std::mem::take(&mut e.pending);
    data.extend_from_slice(&raw);
    let parts: Vec<&[u8]> = data.split(|b| *b == b'\n').collect();
    if let Some((last, complete)) = parts.split_last() {
        e.pending = last.to_vec();
        for chunk in complete {
            let line = String::from_utf8_lossy(chunk);
            if line.contains("429")
                && line.contains("\"error_category\"")
                && line.contains("quota")
                && regex_429().is_match(&line)
            {
                if let (Some(model_caps), Some(ts_ms)) =
                    (regex_model().captures(&line), quota_log_ts_ms(&line))
                {
                    let conversation_id = regex_conversation()
                        .captures(&line)
                        .map(|c| c[1].to_string())
                        .unwrap_or_default();
                    let subcategory = regex_subcategory()
                        .captures(&line)
                        .map(|c| c[1].to_string())
                        .filter(|s| !s.trim().is_empty());
                    let kind = classify_quota_kind(
                        &line,
                        subcategory.as_deref().unwrap_or_default(),
                    )
                    .to_string();
                    e.events.push(RawEvent {
                        ts_ms,
                        model_id: model_caps[1].to_string(),
                        kind,
                        subcategory,
                        conversation_id,
                        file: key.clone(),
                    });
                }
                continue;
            }
            if !line.contains("usage will reset at") {
                continue;
            }
            if let (Some(reset_ms), Some(ts_ms)) = (
                quota_log_reset_ms(&line),
                quota_log_ts_ms(&line),
            ) {
                e.markers.push((ts_ms, reset_ms));
            }
        }
    }
    let result = (e.events.clone(), e.markers.clone());
    cache.insert(key, e);
    result
}

/// Scan the recent client log days once and return raw 429 events + reset markers.
fn collect_raw_log_events(
    edition: Edition,
    custom_dir: Option<&str>,
    days: usize,
) -> (Vec<RawEvent>, Vec<(f64, f64)>) {
    let workbuddy_dir = paths::resolve_workbuddy_dir(edition, custom_dir);
    let logs_dir = workbuddy_dir.join("logs");
    if !logs_dir.is_dir() {
        return (Vec::new(), Vec::new());
    }
    let Ok(entries) = fs::read_dir(&logs_dir) else {
        return (Vec::new(), Vec::new());
    };
    let date_re = Regex::new(r"^\d{4}-\d{2}-\d{2}$").unwrap();
    let mut day_dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter(|e| date_re.is_match(&e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .collect();
    day_dirs.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    day_dirs.truncate(days.max(1));

    let mut files: Vec<PathBuf> = Vec::new();
    for dir in day_dirs {
        let Ok(children) = fs::read_dir(&dir) else {
            continue;
        };
        let mut logs: Vec<PathBuf> = children
            .flatten()
            .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("log"))
            })
            .collect();
        logs.sort();
        files.extend(logs);
    }

    let alive: HashSet<String> = files
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    {
        let mut cache = match quota_cache().lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        cache.retain(|k, _| alive.contains(k));
    }
    if files.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let mut raw_events = Vec::new();
    let mut markers: Vec<(f64, f64)> = Vec::new();
    for path in &files {
        let (file_events, file_markers) = scan_log_file(path);
        raw_events.extend(file_events);
        markers.extend(file_markers);
    }
    markers.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    (raw_events, markers)
}

fn nearest_reset(
    markers: &[(f64, f64)],
    ts_ms: f64,
) -> (Option<f64>, Option<String>) {
    let mut reset_at: Option<f64> = None;
    let mut best_delta: Option<f64> = None;
    for (marker_ts, marker_reset) in markers {
        let delta = (marker_ts - ts_ms).abs();
        if delta > 15_000.0 {
            continue;
        }
        if best_delta.is_none() || delta < best_delta.unwrap() {
            best_delta = Some(delta);
            reset_at = Some(*marker_reset);
        }
    }
    (reset_at, friendly_reset(reset_at))
}

/// Return real free-quota error (HTTP 429) events for `model`, newest logs first.
pub fn get_quota_events(
    model: &str,
    edition: Edition,
    custom_dir: Option<&str>,
    days: usize,
) -> Vec<QuotaEvent> {
    let (raw_events, markers) = collect_raw_log_events(edition, custom_dir, days);
    let mut events = Vec::new();
    let mut seen: HashSet<(i64, String, String)> = HashSet::new();
    for raw_event in raw_events {
        if raw_event.kind != QUOTA_KIND_FREE {
            continue;
        }
        if free_model_key(&raw_event.model_id, edition, custom_dir).as_deref() != Some(model) {
            continue;
        }
        let dedupe = (
            raw_event.ts_ms.round() as i64,
            model.to_string(),
            raw_event.conversation_id.clone(),
        );
        if !seen.insert(dedupe) {
            continue;
        }
        let (reset_at, reset_friendly) = nearest_reset(&markers, raw_event.ts_ms);
        events.push(QuotaEvent {
            ts_ms: raw_event.ts_ms,
            model: model.to_string(),
            model_id: raw_event.model_id,
            kind: QUOTA_KIND_FREE.to_string(),
            subcategory: raw_event.subcategory,
            conversation_id: raw_event.conversation_id,
            reset_at,
            reset_friendly,
            file: raw_event.file,
        });
    }
    events.sort_by(|a, b| a.ts_ms.partial_cmp(&b.ts_ms).unwrap_or(std::cmp::Ordering::Equal));
    events
}

/// Return paid-credit exhaustion (HTTP 429 `quota_balance_exhausted`) events
/// for the paid model mapped from the selected free model.
pub fn get_credit_events(
    free_model: &str,
    edition: Edition,
    custom_dir: Option<&str>,
    days: usize,
) -> Vec<QuotaEvent> {
    let (raw_events, markers) = collect_raw_log_events(edition, custom_dir, days);
    let paid_id = paid_model_id(free_model, edition, custom_dir);
    let paid_low = paid_id.as_deref().map(str::to_ascii_lowercase);
    let free_low = free_model.to_ascii_lowercase();
    let mut events = Vec::new();
    let mut seen: HashSet<(i64, String, String)> = HashSet::new();
    for raw_event in raw_events {
        if raw_event.kind != QUOTA_KIND_CREDIT {
            continue;
        }
        let raw_low = raw_event.model_id.to_ascii_lowercase();
        let matches = free_model_key(&raw_event.model_id, edition, custom_dir).as_deref() == Some(free_model)
            || raw_low == free_low
            || paid_low.as_deref() == Some(raw_low.as_str());
        if !matches {
            continue;
        }
        let dedupe = (
            raw_event.ts_ms.round() as i64,
            free_model.to_string(),
            raw_event.conversation_id.clone(),
        );
        if !seen.insert(dedupe) {
            continue;
        }
        let (reset_at, reset_friendly) = nearest_reset(&markers, raw_event.ts_ms);
        events.push(QuotaEvent {
            ts_ms: raw_event.ts_ms,
            model: free_model.to_string(),
            model_id: raw_event.model_id,
            kind: QUOTA_KIND_CREDIT.to_string(),
            subcategory: raw_event.subcategory,
            conversation_id: raw_event.conversation_id,
            reset_at,
            reset_friendly,
            file: raw_event.file,
        });
    }
    events.sort_by(|a, b| a.ts_ms.partial_cmp(&b.ts_ms).unwrap_or(std::cmp::Ordering::Equal));
    events
}

/// Any quota 429 (free or credit, any model) at or after `since_ms`.
#[derive(Debug, Clone)]
pub struct QuotaErrorHit {
    pub ts_ms: f64,
    pub model_id: String,
    pub kind: String,
    pub subcategory: String,
    pub conversation_id: String,
}

/// Every quota 429 log record at or after `since_ms`, oldest first.
pub fn quota_errors_since(
    edition: Edition,
    custom_dir: Option<&str>,
    since_ms: f64,
) -> Vec<QuotaErrorHit> {
    let (raw, _markers) = collect_raw_log_events(edition, custom_dir, 2);
    let mut hits: Vec<QuotaErrorHit> = raw
        .into_iter()
        .filter(|event| event.ts_ms >= since_ms)
        .map(|event| QuotaErrorHit {
            ts_ms: event.ts_ms,
            model_id: event.model_id,
            kind: event.kind,
            subcategory: event.subcategory.unwrap_or_default(),
            conversation_id: event.conversation_id,
        })
        .collect();
    hits.sort_by(|a, b| {
        a.ts_ms
            .partial_cmp(&b.ts_ms)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    hits
}

/// Find the 429 that produced this cap file by time and reset instant.
pub fn match_cap_event<'a>(
    events: &'a [QuotaEvent],
    cap_mtime_ms: Option<f64>,
    reset_at: Option<f64>,
) -> Option<&'a QuotaEvent> {
    let cap_mtime_ms = cap_mtime_ms?;
    if events.is_empty() || cap_mtime_ms <= 0.0 {
        return None;
    }
    let mut best: Option<&QuotaEvent> = None;
    let mut best_delta: Option<f64> = None;
    for event in events {
        let delta = (event.ts_ms - cap_mtime_ms).abs();
        if delta > CAP_EVENT_WINDOW_MS {
            continue;
        }
        if let (Some(want), Some(found)) = (reset_at, event.reset_at) {
            if (found - want).abs() > RESET_MATCH_WINDOW_MS {
                continue;
            }
        }
        if best_delta.is_none() || delta < best_delta.unwrap() {
            best = Some(event);
            best_delta = Some(delta);
        }
    }
    if best.is_some() {
        return best;
    }
    // The client can rewrite the cap file later (for example when the account
    // is signed in again), moving the file mtime minutes away from the 429
    // that produced it while `resetAt` still points at the same reset instant.
    // Fall back to the newest event from that reset window that happened
    // before the cap file was last written.
    let want_reset = reset_at?;
    let mut fallback: Option<&QuotaEvent> = None;
    for event in events {
        if event.ts_ms > cap_mtime_ms + CAP_EVENT_WINDOW_MS {
            continue;
        }
        let Some(found_reset) = event.reset_at else {
            continue;
        };
        if (found_reset - want_reset).abs() > RESET_MATCH_WINDOW_MS {
            continue;
        }
        if fallback
            .map(|current| event.ts_ms > current.ts_ms)
            .unwrap_or(true)
        {
            fallback = Some(event);
        }
    }
    fallback
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelQuota {
    pub name: String,
    pub is_capped: bool,
    pub status: String,
    pub status_str: String,
    pub remaining: Option<i64>,
    pub reset_at: Option<f64>,
    pub reset_friendly: Option<String>,
    pub reset_dt_str: Option<String>,
    pub cap_present: bool,
    pub cap_mtime_ms: Option<f64>,
    pub evidence: String,
    pub evidence_ts_ms: Option<f64>,
}

impl ModelQuota {
    fn available(name: &str) -> Self {
        Self {
            name: name.to_string(),
            is_capped: false,
            status: "available".to_string(),
            status_str: "Available".to_string(),
            remaining: None,
            reset_at: None,
            reset_friendly: None,
            reset_dt_str: None,
            cap_present: false,
            cap_mtime_ms: None,
            evidence: "none".to_string(),
            evidence_ts_ms: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountQuota {
    pub uid: String,
    pub is_capped: bool,
    pub status: String,
    pub status_str: String,
    pub reset_friendly: Option<String>,
    pub reset_dt_str: Option<String>,
    pub models: BTreeMap<String, ModelQuota>,
    /// Paid-credit exhaustion reported by a live HTTP 429 while active.
    #[serde(default)]
    pub credit_exhausted: bool,
    #[serde(default)]
    pub credit_evidence_ts_ms: Option<f64>,
}

/// Inspect and parse free-model daily quota and rate-limit status for an account.
pub fn get_account_quota(
    uid: &str,
    edition: Edition,
    custom_dir: Option<&str>,
    model_events: Option<&HashMap<String, Vec<QuotaEvent>>>,
) -> AccountQuota {
    let workbuddy_dir = paths::resolve_workbuddy_dir(edition, custom_dir);
    let storage_dir = workbuddy_dir.join("storage");
    let now_ms = now_ms();

    let mut cap_files: Vec<PathBuf> = Vec::new();
    if storage_dir.is_dir() {
        let prefix = format!("user-{uid}-");
        let cap_names = ["model-rate-limit-cap.json", "model-rate-limit-cap"];
        if let Ok(entries) = fs::read_dir(&storage_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) || !name.starts_with(&prefix) {
                    continue;
                }
                let user_dir = entry.path();
                let scoped_dir = user_dir.join("scoped");
                if scoped_dir.is_dir() {
                    if let Ok(scopes) = fs::read_dir(&scoped_dir) {
                        for scope in scopes.flatten() {
                            if !scope.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                                continue;
                            }
                            for cap_name in cap_names {
                                let candidate = scope.path().join(cap_name);
                                if candidate.is_file() && !cap_files.contains(&candidate) {
                                    cap_files.push(candidate);
                                }
                            }
                        }
                    }
                }
                for cap_name in cap_names {
                    let candidate = user_dir.join(cap_name);
                    if candidate.is_file() && !cap_files.contains(&candidate) {
                        cap_files.push(candidate);
                    }
                }
            }
        }
    }

    let mut tracked: BTreeMap<String, ModelQuota> = BTreeMap::new();
    for entry in model_registry(edition, custom_dir) {
        tracked.insert(entry.key.clone(), ModelQuota::available(&entry.name));
    }

    for cf in &cap_files {
        let Ok(text) = fs::read_to_string(cf) else {
            continue;
        };
        let Ok(data) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let cap_mtime_ms = fs::metadata(cf)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs_f64() * 1000.0)
            .unwrap_or(0.0);

        for (m_id, m_data) in iter_cap_entries(&data) {
            let Some(canonical_key) = free_model_key(&m_id, edition, custom_dir) else {
                continue;
            };
            let Some(bucket) = m_data.as_object() else {
                continue;
            };
            let mut reset_at = bucket
                .get("resetAt")
                .and_then(Value::as_f64)
                .filter(|v| *v > 0.0);
            let mut has_reset = reset_at.is_some();
            let remaining: Option<i64> = bucket
                .get("remaining")
                .or_else(|| bucket.get("remain"))
                .and_then(|v| {
                    v.as_i64()
                        .or_else(|| v.as_f64().map(|f| f as i64))
                        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
                });
            if !has_reset && remaining.is_none() {
                continue;
            }

            let mut evidence = "none".to_string();
            let mut evidence_ts_ms: Option<f64> = None;
            let mut is_capped;
            if let Some(rem) = remaining {
                evidence = "remaining".to_string();
                is_capped = rem <= 0;
            } else {
                let owned_events;
                let events: &[QuotaEvent] = if let Some(map) = model_events {
                    if let Some(list) = map.get(&canonical_key) {
                        list.as_slice()
                    } else {
                        owned_events = get_quota_events(&canonical_key, edition, custom_dir, 2);
                        owned_events.as_slice()
                    }
                } else {
                    owned_events = get_quota_events(&canonical_key, edition, custom_dir, 2);
                    owned_events.as_slice()
                };
                is_capped = false;
                if let Some(matched) =
                    match_cap_event(events, Some(cap_mtime_ms), if has_reset { reset_at } else { None })
                {
                    evidence = "quota-error".to_string();
                    evidence_ts_ms = Some(matched.ts_ms);
                    if let Some(event_reset) = matched.reset_at {
                        reset_at = Some(event_reset);
                        has_reset = true;
                    }
                    is_capped = has_reset && now_ms < reset_at.unwrap_or(0.0);
                }
            }

            let reset_dt = reset_at.and_then(|ms| Local.timestamp_millis_opt(ms as i64).single());
            let reset_friendly = if reset_dt.is_some() && (is_capped || remaining.is_some()) {
                friendly_reset(reset_at)
            } else {
                None
            };
            let status;
            let status_str;
            if is_capped {
                status = "exhausted".to_string();
                status_str = match reset_dt {
                    Some(dt) => format!("Exhausted (resets {})", dt.format("%H:%M")),
                    None => "Exhausted".to_string(),
                };
            } else {
                status = "available".to_string();
                status_str = match remaining {
                    Some(rem) => format!("Available ({rem} left)"),
                    None => "Available".to_string(),
                };
            }
            let name = tracked
                .get(&canonical_key)
                .map(|m| m.name.clone())
                .unwrap_or_else(|| display_name_for(&canonical_key, edition, custom_dir));
            tracked.insert(
                canonical_key,
                ModelQuota {
                    name,
                    is_capped,
                    status,
                    status_str,
                    remaining,
                    reset_at: if has_reset { reset_at } else { None },
                    reset_friendly,
                    reset_dt_str: reset_dt.map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string()),
                    cap_present: true,
                    cap_mtime_ms: if cap_mtime_ms > 0.0 {
                        Some(cap_mtime_ms)
                    } else {
                        None
                    },
                    evidence,
                    evidence_ts_ms,
                },
            );
        }
    }

    // Caps shared from other machines through the GitHub Gist quota sync.
    // A future reset instant from another device counts as exhaustion evidence
    // too, so an account exhausted on one PC shows as exhausted on every PC.
    for (key, shared_reset) in synced_caps_for(uid) {
        if !shared_reset.is_finite() || shared_reset <= now_ms {
            continue;
        }
        let Some(model) = tracked.get_mut(&key) else {
            continue;
        };
        let local_future = model.reset_at.filter(|r| *r > now_ms);
        if model.is_capped && local_future.map(|r| r >= shared_reset).unwrap_or(false) {
            continue;
        }
        let reset_dt = Local.timestamp_millis_opt(shared_reset as i64).single();
        let was_capped = model.is_capped;
        model.is_capped = true;
        model.status = "exhausted".to_string();
        model.status_str = match reset_dt {
            Some(dt) => format!("Exhausted (resets {})", dt.format("%H:%M")),
            None => "Exhausted".to_string(),
        };
        model.reset_at = Some(shared_reset);
        model.reset_friendly = friendly_reset(Some(shared_reset));
        model.reset_dt_str = reset_dt.map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string());
        model.cap_present = true;
        if !was_capped {
            model.evidence = "synced".to_string();
            model.evidence_ts_ms = None;
        }
    }

    let hy = tracked.get("hy4-flash").cloned().unwrap_or_else(|| ModelQuota::available("HY4-Flash"));
    AccountQuota {
        uid: uid.to_string(),
        is_capped: hy.is_capped,
        status: hy.status,
        status_str: hy.status_str,
        reset_friendly: hy.reset_friendly,
        reset_dt_str: hy.reset_dt_str,
        models: tracked,
        credit_exhausted: false,
        credit_evidence_ts_ms: None,
    }
}

/// Format an epoch-millisecond timestamp for the UI.
pub fn format_ms(ms: Option<f64>) -> String {
    match ms {
        Some(v) if v > 0.0 => Local
            .timestamp_millis_opt(v as i64)
            .single()
            .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_else(|| "-".to_string()),
        _ => "-".to_string(),
    }
}

/// Local date string (YYYY-MM-DD) for log directory selection.
pub fn today_log_dir_name() -> String {
    let now = Local::now();
    format!("{:04}-{:02}-{:02}", now.year(), now.month(), now.day())
}

#[allow(dead_code)]
fn _keep_unused(dt: DateTime<Utc>) -> i64 {
    dt.timestamp()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[test]
    fn model_mapping_and_names() {
        let tmp = TempDir::new("model_mapping_fallback");
        let custom = tmp.path().to_string_lossy().into_owned();
        let dir = Some(custom.as_str());
        assert_eq!(model_name("deepseek-v4.1-flash"), "DeepSeek-V4.1-Flash");
        assert_eq!(model_name("custom-model"), "custom-model");
        assert_eq!(free_model_key("deepseek-v4.1-flash", Edition::Intl, dir).as_deref(), Some("deepseek-v4.1-flash"));
        assert_eq!(free_model_key("DeepSeek-V4.1-Flash-SG", Edition::Intl, dir), None);
        assert_eq!(free_model_key("hy4-flash-free", Edition::Intl, dir).as_deref(), Some("hy4-flash-free"));
        assert_eq!(free_model_key("hunyuan-flash", Edition::Intl, dir).as_deref(), Some("hy4-flash"));
        assert_eq!(free_model_key("glm-5.3-flash", Edition::Intl, dir).as_deref(), Some("glm-5.3-flash"));
        assert_eq!(free_model_key("gemini-3.5-flash", Edition::Intl, dir).as_deref(), Some("gemini-3.5-flash"));
        assert_eq!(free_model_key("gpt-4o", Edition::Intl, dir), None);
    }

    #[test]
    fn dynamic_registry_discovers_kimi_and_prefers_newest_config() {
        let tmp = TempDir::new("dynamic_registry");
        let custom = tmp.path().to_string_lossy().into_owned();
        let dir = Some(custom.as_str());
        tmp.write(
            "storage/user-u1/scoped/default/wb-product-config.json",
            &serde_json::json!({
                "product-config-snapshot": {
                    "savedAt": 1798047697858i64,
                    "data": {
                        "models": [
                            {"id": "kimi-k3.2-flash", "name": "Kimi-K3.2-Flash"},
                            {"id": "kimi-k3.2-flash-paid", "name": "Kimi-K3.2-Flash"}
                        ],
                        "productFeaturesConfig": {
                            "ModelRateLimitCap": {
                                "lines": [
                                    {"allowPaidSwitch": true, "freeId": "hy4flash-free",
                                     "paidId": "hy4flash", "displayName": "Hy4 flash"},
                                    {"allowPaidSwitch": true, "freeId": "kimi-k3.2-flash",
                                     "paidId": "kimi-k3.2-flash-paid", "displayName": "Kimi-K3.2-Flash"}
                                ]
                            }
                        }
                    }
                }
            })
            .to_string(),
        );
        // Older snapshot missing Kimi must not hide the newer storage config.
        tmp.write(
            "product-snapshots/acc-product-config-v3-old.json",
            &serde_json::json!({
                "date": "2026-12-20T00:00:00Z",
                "models": [],
                "productFeaturesConfig": {
                    "ModelRateLimitCap": {
                        "lines": [
                            {"allowPaidSwitch": true, "freeId": "hy4flash-free",
                             "paidId": "hy4-stale", "displayName": "Stale HY4"}
                        ]
                    }
                }
            })
            .to_string(),
        );
        let registry = model_registry(Edition::Intl, dir);
        assert!(registry.iter().any(|e| e.key == "kimi-k3.2-flash"));
        assert_eq!(display_name_for("kimi-k3.2-flash", Edition::Intl, dir), "Kimi-K3.2-Flash");
        assert_eq!(
            display_name_for("kimi-k3.2-flash-paid", Edition::Intl, dir),
            "Kimi-K3.2-Flash (Credits)"
        );
        assert_eq!(
            paid_model_id("kimi-k3.2-flash", Edition::Intl, dir).as_deref(),
            Some("kimi-k3.2-flash-paid")
        );
        assert_eq!(
            paid_model_id("hy4-flash-free", Edition::Intl, dir).as_deref(),
            Some("hy4flash")
        );
        assert_eq!(
            free_model_key("kimi-k3.2-flash", Edition::Intl, dir).as_deref(),
            Some("kimi-k3.2-flash")
        );
        assert_eq!(
            free_model_key("kimi-k3.2-flash-paid", Edition::Intl, dir),
            None
        );
    }

    #[test]
    fn older_account_config_models_survive_a_newer_snapshot_without_them() {
        // Reproduces the real machine: the newest per-account product config
        // (freshly switched account) lists only 2 rate-limit lines, while an
        // older account's config lists 4 including Kimi.
        let tmp = TempDir::new("registry_newer_missing_kimi");
        let custom = tmp.path().to_string_lossy().into_owned();
        let dir = Some(custom.as_str());
        tmp.write(
            "storage/user-old/scoped/default/wb-product-config.json",
            &serde_json::json!({
                "product-config-snapshot": {
                    "savedAt": 1798124567971i64,
                    "data": {
                        "productFeaturesConfig": {
                            "ModelRateLimitCap": {
                                "lines": [
                                    {"allowPaidSwitch": true, "freeId": "hy4flash-free",
                                     "paidId": "hy4flash", "displayName": "Hy4 flash"},
                                    {"allowPaidSwitch": true, "freeId": "deepseek-v4.1-flash",
                                     "paidId": "deepseek-v4.1-flash-sg", "displayName": "DeepSeek-V4.1-Flash"},
                                    {"allowPaidSwitch": true, "freeId": "kimi-k3.2-flash",
                                     "paidId": "kimi-k3.2-flash-paid", "displayName": "Kimi-K3.2-Flash"}
                                ]
                            }
                        }
                    }
                }
            })
            .to_string(),
        );
        tmp.write(
            "storage/user-new/scoped/default/wb-product-config.json",
            &serde_json::json!({
                "product-config-snapshot": {
                    "savedAt": 1798128765395i64,
                    "data": {
                        "productFeaturesConfig": {
                            "ModelRateLimitCap": {
                                "lines": [
                                    {"allowPaidSwitch": true, "freeId": "hy4flash-free",
                                     "paidId": "hy4flash", "displayName": "Hy4 flash"},
                                    {"allowPaidSwitch": true, "freeId": "deepseek-v4.1-flash",
                                     "paidId": "deepseek-v4.1-flash-sg-new", "displayName": "DeepSeek-V4.1-Flash"}
                                ]
                            }
                        }
                    }
                }
            })
            .to_string(),
        );

        let registry = model_registry(Edition::Intl, dir);
        assert!(registry.iter().any(|e| e.key == "kimi-k3.2-flash"));
        // The newest config still wins for the models it defines.
        assert_eq!(
            paid_model_id("deepseek-v4.1-flash", Edition::Intl, dir).as_deref(),
            Some("deepseek-v4.1-flash-sg-new")
        );
        assert_eq!(
            paid_model_id("kimi-k3.2-flash", Edition::Intl, dir).as_deref(),
            Some("kimi-k3.2-flash-paid")
        );
    }

    #[test]
    fn cap_entries_flat_and_nested() {
        let flat = serde_json::json!({
            "deepseek-v4.1-flash": {"remaining": 1, "resetAt": 1000},
            "ignored": {"foo": "bar"}
        });
        let entries = iter_cap_entries(&flat);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "deepseek-v4.1-flash");

        let nested = serde_json::json!({
            "models": {
                "hy4-flash": {"optedIn": true},
                "glm-5.3-flash": {"remain": 4}
            }
        });
        let mut keys: Vec<String> = iter_cap_entries(&nested).into_iter().map(|(k, _)| k).collect();
        keys.sort();
        assert_eq!(keys, vec!["glm-5.3-flash".to_string(), "hy4-flash".to_string()]);
        assert!(iter_cap_entries(&serde_json::json!([])).is_empty());
    }

    #[test]
    fn quest_credit_mode_marks_are_not_treated_as_free_quota_caps() {
        let payload = serde_json::json!({
            "uid-1:": {
                "kimi-k3.2-flash": {
                    "resetAt": 1_800_000_000_000i64,
                    "optedIn": true,
                    "questCreditMode": true
                },
                "deepseek-v4.1-flash": { "resetAt": 1_700_000_000_000i64 }
            }
        });
        let entries = iter_cap_entries(&payload);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "deepseek-v4.1-flash");
    }

    #[test]
    fn log_timestamp_and_reset_parsing() {
        let iso = quota_log_ts_ms("2026-12-22T10:00:00.123Z something").unwrap();
        let expected = Utc
            .with_ymd_and_hms(2026, 12, 22, 10, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis() as f64;
        assert_eq!(iso, expected);

        let client = quota_log_ts_ms("[12/22/2026, 10:00:00 AM.123] hello").unwrap();
        assert!(client > 1_700_000_000_000.0);
        assert!(quota_log_ts_ms("no timestamp here").is_none());

        let reset = quota_log_reset_ms(
            "usage will reset at 2026-12-23 00:00:00 UTC+8",
        )
        .unwrap();
        let expected_reset = FixedOffset::east_opt(8 * 3600)
            .unwrap()
            .with_ymd_and_hms(2026, 12, 23, 0, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis() as f64;
        assert_eq!(reset, expected_reset);
        assert!(quota_log_reset_ms("no reset marker").is_none());

        assert!(friendly_reset(None).is_none());
        assert!(friendly_reset(Some(0.0)).is_none());
        assert!(friendly_reset(Some(-5.0)).is_none());
        let future = now_ms() + 3_600_000.0;
        let text = friendly_reset(Some(future)).unwrap();
        assert!(!text.is_empty());
        assert_eq!(format_ms(None), "-");
        assert_eq!(format_ms(Some(0.0)), "-");
        assert_eq!(format_ms(Some(-10.0)), "-");
        assert!(!format_ms(Some(future)).is_empty());
    }

    #[test]
    fn match_cap_event_window_and_reset() {
        let mk = |ts: f64, reset: Option<f64>| QuotaEvent {
            ts_ms: ts,
            model: "deepseek-v4.1-flash".to_string(),
            model_id: "deepseek-v4.1-flash".to_string(),
            kind: QUOTA_KIND_FREE.to_string(),
            subcategory: None,
            conversation_id: "c".to_string(),
            reset_at: reset,
            reset_friendly: None,
            file: "f".to_string(),
        };
        let events = vec![mk(100_000.0, Some(500_000.0)), mk(108_000.0, Some(900_000.0))];

        assert_eq!(match_cap_event(&events, Some(101_000.0), Some(500_000.0)).unwrap().ts_ms, 100_000.0);
        assert_eq!(match_cap_event(&events, Some(105_000.0), None).unwrap().ts_ms, 108_000.0);
        assert_eq!(match_cap_event(&events, Some(101_000.0), Some(900_000.0)).unwrap().ts_ms, 108_000.0);
        assert!(match_cap_event(&events, Some(200_000.0), None).is_none());
        assert!(match_cap_event(&events, Some(101_000.0), Some(1_000_000.0)).is_none());
        assert!(match_cap_event(&events, None, None).is_none());
        assert!(match_cap_event(&[], Some(100_000.0), None).is_none());
    }

    #[test]
    fn match_cap_event_falls_back_to_reset_when_cap_file_was_rewritten() {
        let mk = |ts: f64, reset: Option<f64>| QuotaEvent {
            ts_ms: ts,
            model: "kimi-k3.2-flash".to_string(),
            model_id: "kimi-k3.2-flash".to_string(),
            kind: QUOTA_KIND_FREE.to_string(),
            subcategory: None,
            conversation_id: "c".to_string(),
            reset_at: reset,
            reset_friendly: None,
            file: "f".to_string(),
        };
        // 429 at t=100s with reset at 500s; the client rewrites the cap file
        // 6 minutes later (mtime 460s) keeping the same resetAt.
        let event = mk(100_000.0, Some(500_000.0));
        let found = match_cap_event(
            std::slice::from_ref(&event),
            Some(460_000.0),
            Some(500_000.0),
        );
        assert_eq!(found.unwrap().ts_ms, 100_000.0);

        // A different reset window must not match.
        assert!(match_cap_event(
            std::slice::from_ref(&event),
            Some(460_000.0),
            Some(900_000.0)
        )
        .is_none());

        // An event logged after the cap file was last written is not used.
        let later = mk(700_000.0, Some(500_000.0));
        assert!(match_cap_event(
            std::slice::from_ref(&later),
            Some(460_000.0),
            Some(500_000.0)
        )
        .is_none());
    }

    #[test]
    fn quota_events_from_client_logs() {
        let tmp = TempDir::new("quota_logs");
        let log = concat!(
            "[12/22/2026, 10:00:00 AM.123] ERROR HTTP 429 {\"error_category\": \"quota\", \"model\": \"deepseek-v4.1-flash\", \"conversation_id\": \"conv-1\"}\n",
            "[12/22/2026, 10:00:02 AM.000] WARN your usage will reset at 2026-12-23 00:00:00 UTC+8\n",
            "[12/22/2026, 10:00:00 AM.123] ERROR HTTP 429 {\"error_category\": \"quota\", \"model\": \"deepseek-v4.1-flash\", \"conversation_id\": \"conv-1\"}\n",
            "[12/22/2026, 10:05:00 AM.000] ERROR HTTP 429 {\"error_category\": \"quota\", \"model\": \"gpt-4o\", \"conversation_id\": \"conv-2\"}\n",
            "[12/22/2026, 10:06:00 AM.000] ERROR HTTP 429 {\"error_category\": \"quota\", \"model\": \"hy4-flash\", \"conversation_id\": \"conv-3\"}\n"
        );
        tmp.write("logs/2026-12-22/app.log", log);
        let custom = tmp.path().to_string_lossy().into_owned();
        let events = get_quota_events("deepseek-v4.1-flash", Edition::Intl, Some(&custom), 7);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].model, "deepseek-v4.1-flash");
        assert_eq!(events[0].conversation_id, "conv-1");
        let expected_reset = FixedOffset::east_opt(8 * 3600)
            .unwrap()
            .with_ymd_and_hms(2026, 12, 23, 0, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis() as f64;
        assert_eq!(events[0].reset_at, Some(expected_reset));
        assert!(events[0].reset_friendly.is_some());

        let hy_events = get_quota_events("hy4-flash", Edition::Intl, Some(&custom), 7);
        assert_eq!(hy_events.len(), 1);
        assert_eq!(hy_events[0].conversation_id, "conv-3");

        let empty = TempDir::new("quota_no_logs");
        let empty_str = empty.path().to_string_lossy().into_owned();
        let missing = get_quota_events("deepseek-v4.1-flash", Edition::Intl, Some(&empty_str), 7);
        assert!(missing.is_empty());
    }

    #[test]
    fn account_quota_reads_cap_files() {
        let tmp = TempDir::new("quota_caps");
        let reset_ms = now_ms() + 7_200_000.0;
        let cap = serde_json::json!({
            "deepseek-v4.1-flash": {"remaining": 0, "resetAt": reset_ms},
            "hy4-flash": {"remaining": 3, "resetAt": reset_ms},
            "glm-5.3-flash": {"remaining": 5}
        });
        tmp.write(
            "storage/user-uid1-scope/scoped/default/model-rate-limit-cap.json",
            &cap.to_string(),
        );
        let custom = tmp.path().to_string_lossy().into_owned();
        let empty_events: HashMap<String, Vec<QuotaEvent>> = HashMap::new();
        let quota = get_account_quota("uid1", Edition::Intl, Some(&custom), Some(&empty_events));
        assert_eq!(quota.uid, "uid1");
        assert!(!quota.is_capped); // account-level status follows hy4-flash

        let deepseek = &quota.models["deepseek-v4.1-flash"];
        assert!(deepseek.is_capped);
        assert_eq!(deepseek.status, "exhausted");
        assert_eq!(deepseek.evidence, "remaining");
        assert_eq!(deepseek.remaining, Some(0));
        assert_eq!(deepseek.name, "DeepSeek-V4.1-Flash");
        assert!(deepseek.reset_friendly.is_some());
        assert!(deepseek.cap_present);

        let hy4 = &quota.models["hy4-flash"];
        assert!(!hy4.is_capped);
        assert_eq!(hy4.status, "available");
        assert_eq!(hy4.status_str, "Available (3 left)");

        let glm = &quota.models["glm-5.3-flash"];
        assert!(!glm.is_capped);
        assert_eq!(glm.remaining, Some(5));

        let unknown = get_account_quota("nobody", Edition::Intl, Some(&custom), Some(&empty_events));
        assert!(!unknown.is_capped);
        assert_eq!(unknown.models.len(), 5);
        assert!(unknown.models.values().all(|m| !m.is_capped));
    }

    #[test]
    fn synced_caps_mark_account_exhausted_until_reset() {
        let tmp = TempDir::new("quota_synced_caps");
        let custom = tmp.path().to_string_lossy().into_owned();
        let uid = "uid-sync-test";
        let future = now_ms() + 3_600_000.0;
        let empty_events: HashMap<String, Vec<QuotaEvent>> = HashMap::new();

        set_synced_caps(HashMap::from([(
            uid.to_string(),
            HashMap::from([("deepseek-v4.1-flash".to_string(), future)]),
        )]));
        let quota = get_account_quota(uid, Edition::Intl, Some(&custom), Some(&empty_events));
        let model = &quota.models["deepseek-v4.1-flash"];
        assert!(model.is_capped);
        assert_eq!(model.evidence, "synced");
        assert_eq!(model.reset_at, Some(future));
        assert_eq!(model.status, "exhausted");

        // Expired shared caps are ignored.
        set_synced_caps(HashMap::from([(
            uid.to_string(),
            HashMap::from([("deepseek-v4.1-flash".to_string(), now_ms() - 1_000.0)]),
        )]));
        let quota = get_account_quota(uid, Edition::Intl, Some(&custom), Some(&empty_events));
        assert!(!quota.models["deepseek-v4.1-flash"].is_capped);

        set_synced_caps(HashMap::new());
    }

    #[test]
    fn quota_kind_classification_and_paid_mapping() {
        assert_eq!(classify_quota_kind("usage exceeds frequency limit", "quota_token_limit"), QUOTA_KIND_FREE);
        assert_eq!(classify_quota_kind("anything", "quota_balance_exhausted"), QUOTA_KIND_CREDIT);
        assert_eq!(
            classify_quota_kind("429 Credits exhausted. Please visit the link below", ""),
            QUOTA_KIND_CREDIT
        );
        assert_eq!(display_name("deepseek-v4.1-flash-sg"), "DeepSeek-V4.1-Flash (Credits)");
        assert_eq!(display_name("hy4flash"), "Hy4 flash (Credits)");

        let tmp = TempDir::new("paid_map");
        let custom = tmp.path().to_string_lossy().into_owned();
        assert_eq!(
            paid_model_id("deepseek-v4.1-flash", Edition::Intl, Some(&custom)).as_deref(),
            Some("deepseek-v4.1-flash-sg")
        );
        assert_eq!(
            paid_model_id("hy4-flash-free", Edition::Intl, Some(&custom)).as_deref(),
            Some("hy4flash")
        );

        // Product config can override the mapping at runtime.
        tmp.write(
            "storage/user-uid1-scope/scoped/default/wb-product-config.json",
            &serde_json::json!({
                "product-config-snapshot": {
                    "data": {
                        "productFeaturesConfig": {
                            "ModelRateLimitCap": {
                                "lines": [
                                    {"allowPaidSwitch": true, "freeId": "glm-5.3-flash-free",
                                     "paidId": "glm-5.3-flash-paid", "displayName": "GLM"},
                                    {"allowPaidSwitch": true, "freeId": "hy4flash-free",
                                     "paidId": "hy4-paid-custom", "displayName": "Hy4 flash"}
                                ]
                            }
                        }
                    }
                }
            })
            .to_string(),
        );
        assert_eq!(
            paid_model_id("glm-5.3-flash", Edition::Intl, Some(&custom)).as_deref(),
            Some("glm-5.3-flash-paid")
        );
        assert_eq!(
            paid_model_id("hy4-flash-free", Edition::Intl, Some(&custom)).as_deref(),
            Some("hy4-paid-custom")
        );
    }

    #[test]
    fn credit_events_separated_from_free_quota_events() {
        let tmp = TempDir::new("quota_credit_logs");
        let log = concat!(
            "[12/22/2026, 10:00:00 AM.000] ERROR HTTP 429 {\"error_category\":\"quota\",\"error_subcategory\":\"quota_token_limit\",\"model\":\"deepseek-v4.1-flash\",\"http_status_code\":429,\"conversation_id\":\"free-1\"}\n",
            "[12/22/2026, 10:01:00 AM.000] ERROR HTTP 429 {\"error_category\":\"quota\",\"error_subcategory\":\"quota_balance_exhausted\",\"model\":\"deepseek-v4.1-flash\",\"http_status_code\":429,\"conversation_id\":\"credit-1\",\"message\":\"429 Credits exhausted. Please visit the link below to purchase add-on packs and get more credits: https://www.codebuddy.ai/profile/usage\"}\n",
            "[12/22/2026, 10:02:00 AM.000] ERROR HTTP 429 {\"error_category\":\"quota\",\"error_subcategory\":\"quota_balance_exhausted\",\"model\":\"deepseek-v4.1-flash-sg\",\"http_status_code\":429,\"conversation_id\":\"credit-2\"}\n"
        );
        tmp.write("logs/2026-12-22/app.log", log);
        let custom = tmp.path().to_string_lossy().into_owned();
        let free = get_quota_events("deepseek-v4.1-flash", Edition::Intl, Some(&custom), 7);
        assert_eq!(free.len(), 1);
        assert_eq!(free[0].conversation_id, "free-1");
        assert_eq!(free[0].kind, QUOTA_KIND_FREE);
        assert_eq!(free[0].subcategory.as_deref(), Some("quota_token_limit"));

        let credit = get_credit_events("deepseek-v4.1-flash", Edition::Intl, Some(&custom), 7);
        assert_eq!(credit.len(), 2);
        assert_eq!(credit[0].conversation_id, "credit-1");
        assert_eq!(credit[0].kind, QUOTA_KIND_CREDIT);
        assert_eq!(credit[0].subcategory.as_deref(), Some("quota_balance_exhausted"));
        assert_eq!(credit[1].conversation_id, "credit-2");
        assert!(credit.iter().all(|e| e.kind == QUOTA_KIND_CREDIT));
    }

    #[test]
    fn paid_line_maps_free_and_paid_ids_both_ways() {
        let tmp = TempDir::new("paid_line");
        let custom = tmp.path().to_string_lossy().into_owned();
        tmp.write(
            "storage/user-uid1-scope/scoped/default/wb-product-config.json",
            &serde_json::json!({
                "product-config-snapshot": {
                    "data": {
                        "productFeaturesConfig": {
                            "ModelRateLimitCap": {
                                "lines": [
                                    {"allowPaidSwitch": true, "freeId": "kimi-k3.2-flash",
                                     "paidId": "kimi-k3.2-flash-paid", "displayName": "Kimi-K3.2-Flash"}
                                ]
                            }
                        }
                    }
                }
            })
            .to_string(),
        );
        let line = paid_line_for_model("kimi-k3.2-flash", Edition::Intl, Some(&custom)).unwrap();
        assert_eq!(line, ("kimi-k3.2-flash".to_string(), "kimi-k3.2-flash-paid".to_string()));
        assert_eq!(
            paid_line_for_model("kimi-k3.2-flash-paid", Edition::Intl, Some(&custom)),
            Some(("kimi-k3.2-flash".to_string(), "kimi-k3.2-flash-paid".to_string()))
        );
        assert!(is_paid_model_id("kimi-k3.2-flash-paid", Edition::Intl, Some(&custom)));
        assert!(!is_paid_model_id("kimi-k3.2-flash", Edition::Intl, Some(&custom)));
        // Fallback mapping still resolves DeepSeek.
        let ds = paid_line_for_model("deepseek-v4.1-flash-sg", Edition::Intl, Some(&custom)).unwrap();
        assert_eq!(ds, ("deepseek-v4.1-flash".to_string(), "deepseek-v4.1-flash-sg".to_string()));
        assert!(paid_line_for_model("no-such-model", Edition::Intl, Some(&custom)).is_none());
    }
}
