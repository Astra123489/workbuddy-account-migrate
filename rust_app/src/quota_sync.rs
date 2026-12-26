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

/// Future cap entries found in this machine's WorkBuddy storage.
pub fn local_cap_entries(edition: Edition, custom: Option<&str>, now_ms: f64) -> CapMap {
    let mut caps = CapMap::new();
    let storage = paths::resolve_workbuddy_dir(edition, custom).join("storage");
    let Ok(entries) = fs::read_dir(&storage) else {
        return caps;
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
        for cap_file in cap_files {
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
                let slot = caps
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
    caps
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
    let local = local_cap_entries(edition, custom, now);
    let local_entries = cap_count(&local);

    let mut gist_id = settings.gist_id.trim().to_string();
    if gist_id.is_empty() {
        let seed = encode_doc(&local, now);
        gist_id = find_or_create_gist(settings, &seed)?;
    }
    let remote = fetch_remote_caps(&gist_id)?;
    let remote_entries = cap_count(&remote);

    let merged = merge_caps(&local, &remote, now);
    let remote_cleaned = merge_caps(&CapMap::new(), &remote, now);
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
