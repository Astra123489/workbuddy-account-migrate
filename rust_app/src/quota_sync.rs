//! Cross-device sync of free-model quota caps through a private GitHub Gist.
//!
//! WorkBuddy only learns that a free model is exhausted on the machine that
//! hits the 429 and writes the reset instant into a local per-account
//! `model-rate-limit-cap` file.  Quest merges those local cap files with a
//! small JSON document stored in a private GitHub Gist (created and updated
//! through the `gh` CLI login) so every machine with the same saved accounts
//! knows which accounts are exhausted and until when.

use crate::paths::{self, Edition};
use crate::quota;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};

pub const GIST_DESCRIPTION: &str = "WorkBuddy Quest quota caps (auto-synced)";
pub const GIST_FILENAME: &str = "workbuddy-quota-caps.json";
const DOC_VERSION: u32 = 1;

/// uid -> model key -> reset instant (epoch ms).
pub type CapMap = BTreeMap<String, BTreeMap<String, f64>>;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SyncSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub gist_id: String,
    #[serde(default)]
    pub last_sync_ms: f64,
    #[serde(default)]
    pub last_error: String,
    /// Share per-machine usage totals through the same gist.
    #[serde(default = "default_true")]
    pub usage_sync: bool,
    /// Last successful usage sync instant (epoch ms).
    #[serde(default)]
    pub last_usage_sync_ms: f64,
}

fn default_true() -> bool {
    true
}

impl Default for SyncSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            gist_id: String::new(),
            last_sync_ms: 0.0,
            last_error: String::new(),
            usage_sync: true,
            last_usage_sync_ms: 0.0,
        }
    }
}

impl SyncSettings {
    pub fn load() -> Self {
        let text = fs::read_to_string(paths::quota_sync_settings_file()).unwrap_or_default();
        serde_json::from_str(&text).unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let path = paths::quota_sync_settings_file();
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| format!("could not encode quota sync settings: {e}"))?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
        }
        fs::write(&path, text).map_err(|e| format!("could not write {}: {e}", path.display()))
    }
}

#[derive(Debug, Clone, Default)]
pub struct SyncOutcome {
    pub gist_id: String,
    pub pushed: bool,
    pub local_entries: usize,
    pub remote_entries: usize,
    pub merged_entries: usize,
    pub synced_at_ms: f64,
    pub message: String,
}

pub fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

// ---------------------------------------------------------------------------
// Cap documents
// ---------------------------------------------------------------------------

pub fn encode_doc(caps: &CapMap, updated_at: f64) -> String {
    let doc = json!({
        "version": DOC_VERSION,
        "updated_at": updated_at,
        "caps": caps,
    });
    serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_string())
}

pub fn parse_caps_doc(text: &str) -> CapMap {
    let value: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    parse_caps_value(&value)
}

pub fn parse_caps_value(value: &Value) -> CapMap {
    let mut out = CapMap::new();
    let Some(caps) = value.get("caps").and_then(Value::as_object) else {
        return out;
    };
    for (uid, models) in caps {
        let Some(models) = models.as_object() else {
            continue;
        };
        for (model, reset) in models {
            if let Some(reset_at) = reset.as_f64().filter(|v| v.is_finite() && *v > 0.0) {
                out.entry(uid.clone())
                    .or_default()
                    .insert(model.clone(), reset_at);
            }
        }
    }
    out
}

fn to_memory_map(caps: &CapMap) -> HashMap<String, HashMap<String, f64>> {
    caps.iter()
        .map(|(uid, models)| (uid.clone(), models.iter().map(|(k, v)| (k.clone(), *v)).collect()))
        .collect()
}

/// Union of local and remote caps: newest reset wins, expired entries dropped.
pub fn merge_caps(local: &CapMap, remote: &CapMap, now_ms: f64) -> CapMap {
    let mut out = CapMap::new();
    for source in [remote, local] {
        for (uid, models) in source {
            for (model, reset_at) in models {
                if !reset_at.is_finite() || *reset_at <= now_ms {
                    continue;
                }
                let slot = out
                    .entry(uid.clone())
                    .or_default()
                    .entry(model.clone())
                    .or_insert(*reset_at);
                if *reset_at > *slot {
                    *slot = *reset_at;
                }
            }
        }
    }
    out
}

fn cap_count(caps: &CapMap) -> usize {
    caps.values().map(|models| models.len()).sum()
}

/// Load the last synced caps from disk into the in-memory quota view so they
/// are available before the first network sync of a session.
pub fn load_cache_into_memory() {
    let text = fs::read_to_string(paths::quota_sync_cache_file()).unwrap_or_default();
    let caps = parse_caps_doc(&text);
    quota::set_synced_caps(to_memory_map(&caps));
}

// ---------------------------------------------------------------------------
// Local cap files
// ---------------------------------------------------------------------------

/// Extract the account uid from a `user-<uid>-personal` storage folder name.
pub fn uid_from_storage_dir(name: &str) -> Option<String> {
    let rest = name.strip_prefix("user-")?;
    if rest.len() >= 36 {
        let candidate = &rest[..36];
        let dashes: Vec<usize> = candidate
            .char_indices()
            .filter(|(_, c)| *c == '-')
            .map(|(i, _)| i)
            .collect();
        if dashes == vec![8, 13, 18, 23]
            && candidate
                .chars()
                .all(|c| c.is_ascii_hexdigit() || c == '-')
        {
            return Some(candidate.to_string());
        }
    }
    let trimmed = rest.strip_suffix("-personal").unwrap_or(rest);
    let trimmed = trimmed.trim_end_matches('-');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Local caps split into the entries this machine can vouch for and the
/// inherited copies that must not be shared. An inherited copy is a cap the
/// client wrote into this account's storage from a handed-off conversation:
/// the 429 behind it happened before the account became active, so the cap is
/// the previous account's exhaustion, not this one's.
#[derive(Debug, Clone, Default)]
pub struct LocalCapScan {
    pub valid: CapMap,
    pub inherited: CapMap,
}

/// Per-account activation instant (epoch ms) from the router state's
/// `last_switch` map.
fn account_activations() -> HashMap<String, f64> {
    let text = fs::read_to_string(paths::router_state_file()).unwrap_or_default();
    let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let mut out = HashMap::new();
    if let Some(map) = value.get("last_switch").and_then(Value::as_object) {
        for (uid, ts) in map {
            let ms = ts.as_f64().unwrap_or(0.0) * 1000.0;
            if ms > 0.0 {
                out.insert(uid.clone(), ms);
            }
        }
    }
    out
}

/// True when the cap `reset_at` in `bucket` (written to the cap file at
/// `cap_mtime_ms`) is an inherited copy: the matching 429 log event happened
/// before `activation_ms`, and the cap file was written at or after it.
fn cap_is_inherited(
    key: &str,
    reset_at: f64,
    bucket: &Value,
    cap_mtime_ms: f64,
    activation_ms: Option<f64>,
    edition: Edition,
    custom: Option<&str>,
    events_cache: &mut HashMap<String, Vec<quota::QuotaEvent>>,
) -> bool {
    let Some(activation_ms) = activation_ms else {
        return false;
    };
    if cap_mtime_ms <= 0.0 || activation_ms > cap_mtime_ms {
        return false;
    }
    // The quota scanner does not match a bucket with a remaining counter to
    // a 429 event, so the router never drops such a cap as inherited.
    if bucket.get("remaining").or_else(|| bucket.get("remain")).is_some() {
        return false;
    }
    let events = events_cache
        .entry(key.to_string())
        .or_insert_with(|| quota::get_quota_events(key, edition, custom, 2));
    let Some(matched) = quota::match_cap_event(events, Some(cap_mtime_ms), Some(reset_at)) else {
        return false;
    };
    matched.ts_ms < activation_ms
}

/// Scan this machine's cap files using the given account activation instants.
pub fn scan_local_caps_with(
    edition: Edition,
    custom: Option<&str>,
    now_ms: f64,
    activations: &HashMap<String, f64>,
) -> LocalCapScan {
    let mut scan = LocalCapScan::default();
    let mut events_cache: HashMap<String, Vec<quota::QuotaEvent>> = HashMap::new();
    let storage = paths::resolve_workbuddy_dir(edition, custom).join("storage");
    let Ok(entries) = fs::read_dir(&storage) else {
        return scan;
    };
    let cap_names = ["model-rate-limit-cap.json", "model-rate-limit-cap"];
    for entry in entries.flatten() {
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(uid) = uid_from_storage_dir(&name) else {
            continue;
        };
        let user_dir = entry.path();
        let mut cap_files: Vec<PathBuf> = Vec::new();
        let scoped = user_dir.join("scoped");
        if let Ok(scopes) = fs::read_dir(&scoped) {
            for scope in scopes.flatten() {
                if !scope.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    continue;
                }
                for cap_name in cap_names {
                    let candidate = scope.path().join(cap_name);
                    if candidate.is_file() {
                        cap_files.push(candidate);
                    }
                }
            }
        }
        for cap_name in cap_names {
            let candidate = user_dir.join(cap_name);
            if candidate.is_file() {
                cap_files.push(candidate);
            }
        }
        let activation_ms = activations.get(&uid).copied();
        for cap_file in cap_files {
            let cap_mtime_ms = fs::metadata(&cap_file)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs_f64() * 1000.0)
                .unwrap_or(0.0);
            let Ok(text) = fs::read_to_string(&cap_file) else {
                continue;
            };
            let Ok(data) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            for (model_id, model_data) in quota::iter_cap_entries(&data) {
                let Some(reset_at) = model_data
                    .get("resetAt")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v > now_ms)
                else {
                    continue;
                };
                let key = quota::free_model_key(&model_id, edition, custom)
                    .unwrap_or_else(|| model_id.trim().to_ascii_lowercase());
                if key.is_empty() {
                    continue;
                }
                let target = if cap_is_inherited(
                    &key,
                    reset_at,
                    &model_data,
                    cap_mtime_ms,
                    activation_ms,
                    edition,
                    custom,
                    &mut events_cache,
                ) {
                    &mut scan.inherited
                } else {
                    &mut scan.valid
                };
                let slot = target
                    .entry(uid.clone())
                    .or_default()
                    .entry(key)
                    .or_insert(reset_at);
                if reset_at > *slot {
                    *slot = reset_at;
                }
            }
        }
    }
    scan
}

/// Scan this machine's cap files against the router state's activations.
pub fn scan_local_caps(edition: Edition, custom: Option<&str>, now_ms: f64) -> LocalCapScan {
    let activations = account_activations();
    scan_local_caps_with(edition, custom, now_ms, &activations)
}

/// Future cap entries found in this machine's WorkBuddy storage that this
/// machine can vouch for (inherited copies excluded).
pub fn local_cap_entries(edition: Edition, custom: Option<&str>, now_ms: f64) -> CapMap {
    scan_local_caps(edition, custom, now_ms).valid
}

/// Drop remote caps this machine knows are only inherited copies: the same
/// account/model/reset it already classified as inherited locally.
pub fn prune_inherited(remote: &CapMap, inherited: &CapMap) -> CapMap {
    let mut out = CapMap::new();
    for (uid, models) in remote {
        for (model, reset_at) in models {
            let inherited_reset = inherited.get(uid).and_then(|m| m.get(model));
            if let Some(inherited_reset) = inherited_reset {
                if (inherited_reset - reset_at).abs() < 1.0 {
                    continue;
                }
            }
            out.entry(uid.clone())
                .or_default()
                .insert(model.clone(), *reset_at);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// GitHub Gist transport (gh CLI)
// ---------------------------------------------------------------------------

pub(crate) fn gh(args: &[&str]) -> Result<String, String> {
    let mut cmd = crate::process::hidden_command("gh");
    cmd.args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        .env("CLICOLOR", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = cmd.output().map_err(|e| {
        format!("GitHub CLI (gh) could not be started: {e}. Install gh and run `gh auth login`.")
    })?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if out.status.success() {
        Ok(stdout)
    } else {
        let raw = if stderr.is_empty() { stdout } else { stderr };
        let first = raw.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        Err(first.trim().to_string())
    }
}

/// Find our gist id in `gh gist list` output (line contains the description).
pub fn parse_gist_list(output: &str) -> Option<String> {
    for line in output.lines() {
        if !line.contains(GIST_DESCRIPTION) && !line.contains("WorkBuddy Quest quota caps") {
            continue;
        }
        if let Some(first) = line.split_whitespace().next() {
            if first.len() >= 16 && first.chars().all(|c| c.is_ascii_hexdigit()) {
                return Some(first.to_string());
            }
        }
    }
    None
}

fn temp_payload_path(tag: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "workbuddy-quest-gist-{}-{}-{tag}.json",
        std::process::id(),
        stamp
    ))
}

fn create_gist(seed_content: &str) -> Result<String, String> {
    let payload = json!({
        "description": GIST_DESCRIPTION,
        "public": false,
        "files": { GIST_FILENAME: { "content": seed_content } }
    })
    .to_string();
    let tmp = temp_payload_path("create");
    fs::write(&tmp, &payload).map_err(|e| format!("could not write temp payload: {e}"))?;
    let result = gh(&[
        "api",
        "-X",
        "POST",
        "/gists",
        "--input",
        &tmp.to_string_lossy(),
    ]);
    let _ = fs::remove_file(&tmp);
    let out = result?;
    let value: Value = serde_json::from_str(&out).map_err(|_| {
        format!(
            "unexpected gh response: {}",
            out.chars().take(120).collect::<String>()
        )
    })?;
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if id.is_empty() {
        return Err("GitHub did not return a gist id.".to_string());
    }
    Ok(id)
}

pub(crate) fn find_or_create_gist(
    settings: &mut SyncSettings,
    seed_content: &str,
) -> Result<String, String> {
    if !settings.gist_id.trim().is_empty() {
        return Ok(settings.gist_id.trim().to_string());
    }
    // Reuse the gist another machine already created under this GitHub login.
    if let Ok(list) = gh(&["gist", "list", "--limit", "100"]) {
        if let Some(id) = parse_gist_list(&list) {
            settings.gist_id = id.clone();
            return Ok(id);
        }
    }
    let id = create_gist(seed_content)?;
    settings.gist_id = id.clone();
    Ok(id)
}

/// Fetch one file's content from a gist (`None` when the file is absent).
pub(crate) fn fetch_gist_file(gist_id: &str, filename: &str) -> Result<Option<String>, String> {
    let out = gh(&["api", &format!("/gists/{gist_id}")])?;
    let value: Value =
        serde_json::from_str(&out).map_err(|e| format!("invalid gist response: {e}"))?;
    Ok(value
        .get("files")
        .and_then(|files| files.get(filename))
        .and_then(|file| file.get("content"))
        .and_then(Value::as_str)
        .map(str::to_string))
}

/// Create or update one file in a gist, leaving the other files untouched.
pub(crate) fn push_gist_file(
    gist_id: &str,
    filename: &str,
    content: &str,
) -> Result<(), String> {
    let payload = json!({
        "files": { filename: { "content": content } }
    })
    .to_string();
    let tmp = temp_payload_path("update");
    fs::write(&tmp, &payload).map_err(|e| format!("could not write temp payload: {e}"))?;
    let result = gh(&[
        "api",
        "-X",
        "PATCH",
        &format!("/gists/{gist_id}"),
        "--input",
        &tmp.to_string_lossy(),
    ]);
    let _ = fs::remove_file(&tmp);
    result.map(|_| ())
}

fn fetch_remote_caps(gist_id: &str) -> Result<CapMap, String> {
    let content = fetch_gist_file(gist_id, GIST_FILENAME)?;
    Ok(content.as_deref().map(parse_caps_doc).unwrap_or_default())
}

fn push_remote_caps(gist_id: &str, caps: &CapMap, updated_at: f64) -> Result<(), String> {
    push_gist_file(gist_id, GIST_FILENAME, &encode_doc(caps, updated_at))
}

// ---------------------------------------------------------------------------
// Sync cycle
// ---------------------------------------------------------------------------

/// Pull the gist, merge it with the local cap files, publish changes and
/// refresh the in-memory quota view.  Runs on a worker thread (network + gh).
pub fn sync_once(
    edition: Edition,
    custom: Option<&str>,
    settings: &mut SyncSettings,
) -> Result<SyncOutcome, String> {
    let now = now_ms();
    let scan = scan_local_caps(edition, custom, now);
    let local = scan.valid;
    let local_entries = cap_count(&local);

    let mut gist_id = settings.gist_id.trim().to_string();
    if gist_id.is_empty() {
        let seed = encode_doc(&local, now);
        gist_id = find_or_create_gist(settings, &seed)?;
    }
    let remote_raw = fetch_remote_caps(&gist_id)?;
    let remote_entries = cap_count(&remote_raw);
    // Caps this machine published earlier that its client only inherited from
    // another account's 429 are not this account's exhaustion: drop them so
    // the other machines stop showing a false "Exhausted".
    let remote = prune_inherited(&remote_raw, &scan.inherited);

    let merged = merge_caps(&local, &remote, now);
    let remote_cleaned = merge_caps(&CapMap::new(), &remote_raw, now);
    let pushed = merged != remote_cleaned;
    if pushed {
        push_remote_caps(&gist_id, &merged, now)?;
    }

    let doc = encode_doc(&merged, now);
    let cache_path = paths::quota_sync_cache_file();
    if let Some(parent) = cache_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&cache_path, doc);
    quota::set_synced_caps(to_memory_map(&merged));

    settings.gist_id = gist_id.clone();
    settings.last_sync_ms = now;
    settings.last_error.clear();

    let merged_entries = cap_count(&merged);
    let message = format!(
        "Quota sync: {merged_entries} cap(s) across {} account(s) (local {local_entries}, remote {remote_entries}){}.",
        merged.len(),
        if pushed {
            ", published changes to the gist"
        } else {
            ", up to date"
        }
    );
    Ok(SyncOutcome {
        gist_id,
        pushed,
        local_entries,
        remote_entries,
        merged_entries,
        synced_at_ms: now,
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn caps(entries: &[(&str, &str, f64)]) -> CapMap {
        let mut out = CapMap::new();
        for (uid, model, reset) in entries {
            out.entry(uid.to_string())
                .or_default()
                .insert(model.to_string(), *reset);
        }
        out
    }

    #[test]
    fn merge_caps_keeps_newest_future_reset_and_drops_expired() {
        let local = caps(&[("u1", "kimi-k3.2-flash", 2_000.0), ("u3", "kimi-k3.2-flash", 2_500.0)]);
        let remote = caps(&[
            ("u1", "kimi-k3.2-flash", 3_000.0),
            ("u1", "deepseek-v4.1-flash", 5_000.0),
            ("u2", "kimi-k3.2-flash", 900.0),
        ]);
        let merged = merge_caps(&local, &remote, 1_500.0);
        assert_eq!(merged["u1"]["kimi-k3.2-flash"], 3_000.0);
        assert_eq!(merged["u1"]["deepseek-v4.1-flash"], 5_000.0);
        assert_eq!(merged["u3"]["kimi-k3.2-flash"], 2_500.0);
        assert!(!merged.contains_key("u2"), "expired remote entry dropped");
        assert_eq!(cap_count(&merged), 3);
    }

    #[test]
    fn encode_and_parse_doc_roundtrip() {
        let map = caps(&[("u1", "kimi-k3.2-flash", 1_798_142_691_000.0)]);
        let text = encode_doc(&map, 123.0);
        let parsed = parse_caps_doc(&text);
        assert_eq!(parsed, map);
        assert!(parse_caps_doc("not json").is_empty());
        assert!(parse_caps_doc("{}").is_empty());
    }

    #[test]
    fn parse_gist_list_finds_our_gist() {
        let output = "aa11bb22cc33dd44ee55ff66\tworkbuddy-quota-caps.json\tsecret\t2026-12-25\tWorkBuddy Quest quota caps (auto-synced)\n\
                      00112233445566778899aabb\tother.json\tpublic\t2026-12-24\tSomething else\n";
        assert_eq!(
            parse_gist_list(output).as_deref(),
            Some("aa11bb22cc33dd44ee55ff66")
        );
        assert_eq!(parse_gist_list("00112233445566778899aabb\tx\tpublic\t-\tOther"), None);
    }

    #[test]
    fn uid_from_storage_dir_handles_uuid_and_short_names() {
        assert_eq!(
            uid_from_storage_dir("user-3cb4312b-1351-470d-a58e-36f570ec7cbf-personal").as_deref(),
            Some("3cb4312b-1351-470d-a58e-36f570ec7cbf")
        );
        assert_eq!(uid_from_storage_dir("user-uid1-scope").as_deref(), Some("uid1-scope"));
        assert_eq!(uid_from_storage_dir("user-uid1-personal").as_deref(), Some("uid1"));
        assert_eq!(uid_from_storage_dir("other-folder"), None);
    }

    #[test]
    fn prune_inherited_drops_only_the_matching_inherited_reset() {
        let remote = caps(&[
            ("u1", "deepseek-v4.1-flash", 5_000.0),
            ("u1", "kimi-k3.2-flash", 5_000.0),
            ("u2", "deepseek-v4.1-flash", 7_000.0),
        ]);
        let inherited = caps(&[
            ("u1", "deepseek-v4.1-flash", 5_000.0),
            ("u2", "deepseek-v4.1-flash", 9_000.0),
        ]);
        let pruned = prune_inherited(&remote, &inherited);
        assert!(!pruned["u1"].contains_key("deepseek-v4.1-flash"));
        assert_eq!(pruned["u1"]["kimi-k3.2-flash"], 5_000.0);
        // A different reset is newer evidence from another machine: kept.
        assert_eq!(pruned["u2"]["deepseek-v4.1-flash"], 7_000.0);
        assert_eq!(cap_count(&pruned), 2);
    }

    #[test]
    fn scan_local_caps_excludes_inherited_copies() {
        use chrono::{Duration, Local};
        let tmp = TempDir::new("quota_sync_inherited");
        let custom = tmp.path().to_string_lossy().into_owned();
        let event_dt = Local::now() - Duration::hours(1);
        let stamp = event_dt.format("%-m/%-d/%Y, %-I:%M:%S %p").to_string();
        let log = format!(
            "[{stamp}.000] ERROR HTTP 429 {{\"error_category\": \"quota\", \"model\": \"deepseek-v4.1-flash\", \"conversation_id\": \"conv-1\"}}\n\
             [{stamp}.100] WARN your usage will reset at 2026-12-31 23:00:00 UTC+8\n"
        );
        let day = event_dt.format("%Y-%m-%d").to_string();
        tmp.write(&format!("logs/{day}/app.log"), &log);
        let events = quota::get_quota_events("deepseek-v4.1-flash", Edition::Intl, Some(&custom), 2);
        assert_eq!(events.len(), 1, "{events:?}");
        let event_ts = events[0].ts_ms;
        let reset = events[0].reset_at.unwrap();
        assert!(reset > now_ms());

        let uid = "3cb4312b-1351-470d-a58e-36f570ec7cbf";
        tmp.write(
            &format!("storage/user-{uid}-personal/scoped/abc/model-rate-limit-cap.json"),
            &json!({ format!("{uid}:"): { "deepseek-v4.1-flash": { "resetAt": reset } } })
                .to_string(),
        );

        // The account was already active when the 429 happened: its own cap.
        let mut before = HashMap::new();
        before.insert(uid.to_string(), event_ts - 60_000.0);
        let scan = scan_local_caps_with(Edition::Intl, Some(&custom), now_ms(), &before);
        assert_eq!(scan.valid[uid]["deepseek-v4.1-flash"], reset);
        assert!(scan.inherited.is_empty(), "{scan:?}");

        // The account only became active after the 429 and its cap file was
        // written later: the cap was copied in from the previous account.
        let mut after = HashMap::new();
        after.insert(uid.to_string(), event_ts + 60_000.0);
        let scan = scan_local_caps_with(Edition::Intl, Some(&custom), now_ms(), &after);
        assert!(scan.valid.is_empty(), "{scan:?}");
        assert_eq!(scan.inherited[uid]["deepseek-v4.1-flash"], reset);
    }

    #[test]
    fn local_cap_entries_reads_scoped_cap_files() {
        let tmp = TempDir::new("quota_sync_local");
        let custom = tmp.path().to_string_lossy().into_owned();
        // Whole milliseconds, like the client writes, so the JSON round trip is exact.
        let future = (now_ms() + 3_600_000.0).round();
        let past = (now_ms() - 1_000.0).round();
        tmp.write(
            "storage/user-3cb4312b-1351-470d-a58e-36f570ec7cbf-personal/scoped/abc/model-rate-limit-cap.json",
            &json!({
                "kimi-k3.2-flash": {"resetAt": future},
                "deepseek-v4.1-flash": {"resetAt": past}
            })
            .to_string(),
        );
        let caps = local_cap_entries(Edition::Intl, Some(&custom), now_ms());
        let uid = "3cb4312b-1351-470d-a58e-36f570ec7cbf";
        assert_eq!(caps[uid]["kimi-k3.2-flash"], future);
        assert!(!caps[uid].contains_key("deepseek-v4.1-flash"));
    }
}
