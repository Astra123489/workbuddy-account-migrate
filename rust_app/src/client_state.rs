//! WorkBuddy client per-account storage that Quest keeps in sync when the
//! router moves a conversation between the free model and its paid twin.
//!
//! WorkBuddy treats a free model and its paid (credits) model as one "paid
//! line" (`kimi-k3.2-flash` <-> `kimi-k3.2-flash-paid`).  A conversation whose
//! stored model is the paid id still runs on the **free** model whenever the
//! client believes the free line has quota left: it only keeps the paid model
//! when the account's cap state marks the free line as rate-limited.  That
//! state lives in the client's per-account user storage:
//!
//! `storage/user-<uid>-personal/scoped/<scope>/model-rate-limit-cap.json`
//! ```json
//! { "<uid>:": { "<free model id>": { "resetAt": <epoch ms>, "optedIn": true } } }
//! ```
//!
//! In credit mode the router wants the conversation to stay on the paid model
//! even when the new account's free quota is available, so Quest writes that
//! cap entry for the target account before the client starts (and clears it
//! again when the router moves the conversation back to the free model).

use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};

/// File name of the client's cap state inside a scoped storage folder.
pub const CAP_FILE_NAME: &str = "model-rate-limit-cap.json";

/// Sidecar file Quest keeps next to the client's cap file. When a credit-mode
/// mark overwrites a genuine free-quota cap, the genuine entry is copied here
/// so the real free-quota state stays known while the mark is active and the
/// entry can be restored when the mark is cleared. WorkBuddy never reads it.
pub const PRESERVED_FILE_NAME: &str = "model-rate-limit-cap.quest.json";

/// Marker written on the cap entries Quest creates for credit mode. Quest's
/// own quota scanner and quota sync skip entries carrying it, so the mark is
/// never mistaken for a genuine free-quota cap; the client ignores it.
pub const CREDIT_MODE_MARK: &str = "questCreditMode";

/// How long a credit-mode cap mark stays valid. Long enough to outlast any
/// credit session; Quest clears it when the router moves the conversation to
/// the free model or the routing mode is switched away from credit.
pub const CREDIT_CAP_HORIZON_MS: f64 = 30.0 * 24.0 * 60.0 * 60.0 * 1000.0;

/// Account bucket key the client uses inside the cap state file
/// (`[uid, enterpriseId].join(':')`; personal accounts have no enterprise id).
pub fn account_bucket_key(account_uid: &str) -> String {
    format!("{}:", account_uid.trim())
}

fn user_storage_dir(storage_root: &Path, account_uid: &str) -> Option<PathBuf> {
    let uid = account_uid.trim();
    if uid.is_empty() {
        return None;
    }
    let prefix = format!("user-{uid}-");
    let entries = fs::read_dir(storage_root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(&prefix) {
            return Some(path);
        }
    }
    None
}

fn scoped_dir_for(user_dir: &Path) -> Option<PathBuf> {
    let scoped = user_dir.join("scoped");
    let entries = fs::read_dir(&scoped).ok()?;
    let mut first: Option<PathBuf> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if path.join(CAP_FILE_NAME).is_file() {
            return Some(path);
        }
        if first.is_none() {
            first = Some(path);
        }
    }
    first
}

/// Scope folder name another account already uses for the cap state file.
fn peer_scope_folder(storage_root: &Path, account_uid: &str) -> Option<String> {
    let own_prefix = format!("user-{}-", account_uid.trim());
    let entries = fs::read_dir(storage_root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("user-") || name.starts_with(&own_prefix) {
            continue;
        }
        let scoped = path.join("scoped");
        let Ok(children) = fs::read_dir(&scoped) else {
            continue;
        };
        for child in children.flatten() {
            let child_path = child.path();
            if child_path.is_dir() && child_path.join(CAP_FILE_NAME).is_file() {
                if let Some(folder) = child_path.file_name() {
                    return Some(folder.to_string_lossy().into_owned());
                }
            }
        }
    }
    None
}

/// Path of the client's cap state file for `account_uid` under an edition
/// `root` (for example `~/.workbuddy-ai`). Returns `None` when no storage
/// layout can be located.
pub fn cap_state_path(root: &Path, account_uid: &str) -> Option<PathBuf> {
    let storage_root = root.join("storage");
    if let Some(user_dir) = user_storage_dir(&storage_root, account_uid) {
        if let Some(scoped) = scoped_dir_for(&user_dir) {
            return Some(scoped.join(CAP_FILE_NAME));
        }
        // The account folder exists but has no scoped folder yet: reuse the
        // scope folder another account uses.
        if let Some(folder) = peer_scope_folder(&storage_root, account_uid) {
            return Some(user_dir.join("scoped").join(folder).join(CAP_FILE_NAME));
        }
        return None;
    }
    // The account never stored anything yet (freshly added account): reuse
    // another account's scope folder so the client finds the file when it
    // creates its own user storage.
    let folder = peer_scope_folder(&storage_root, account_uid)?;
    Some(
        storage_root
            .join(format!("user-{}-personal", account_uid.trim()))
            .join("scoped")
            .join(folder)
            .join(CAP_FILE_NAME),
    )
}

fn read_cap_file(path: &Path) -> Map<String, Value> {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

fn write_cap_file(path: &Path, map: &Map<String, Value>) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(&Value::Object(map.clone()))
        .map_err(|e| format!("could not serialize cap state: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, text).map_err(|e| format!("could not write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("could not replace {}: {e}", path.display())
    })
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

fn preserved_path(cap_path: &Path) -> PathBuf {
    cap_path.with_file_name(PRESERVED_FILE_NAME)
}

fn is_marked_entry(entry: &Value) -> bool {
    entry
        .get(CREDIT_MODE_MARK)
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// The client's normalised shape of a genuine (still active) cap entry:
/// `{ resetAt, optedIn? }`. Returns `None` when the entry is not a future cap.
fn genuine_entry(entry: &Value, now: f64) -> Option<Value> {
    let reset = entry.get("resetAt").and_then(Value::as_f64)?;
    if !(reset > now) {
        return None;
    }
    let opted = entry
        .get("optedIn")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some(if opted {
        json!({ "resetAt": reset.round() as i64, "optedIn": true })
    } else {
        json!({ "resetAt": reset.round() as i64 })
    })
}

fn read_preserved_entry(cap_path: &Path, uid: &str, free_id: &str) -> Option<Value> {
    let text = fs::read_to_string(preserved_path(cap_path)).ok()?;
    let data: Value = serde_json::from_str(&text).ok()?;
    data.get(&account_bucket_key(uid))?
        .get(free_id.trim())
        .cloned()
}

/// Store (`Some`) or drop (`None`) the genuine cap entry preserved for
/// `free_id` on `uid`. Best effort: losing the sidecar only loses the
/// preserved state, never the client's own cap file.
fn write_preserved_entry(cap_path: &Path, uid: &str, free_id: &str, entry: Option<&Value>) {
    let path = preserved_path(cap_path);
    let mut map = read_cap_file(&path);
    let key = account_bucket_key(uid);
    match entry {
        Some(value) => {
            let bucket = map
                .entry(key)
                .or_insert_with(|| Value::Object(Map::new()));
            if !bucket.is_object() {
                *bucket = Value::Object(Map::new());
            }
            bucket
                .as_object_mut()
                .expect("bucket object")
                .insert(free_id.trim().to_string(), value.clone());
        }
        None => {
            let empty = if let Some(bucket) = map.get_mut(&key).and_then(Value::as_object_mut) {
                bucket.remove(free_id.trim());
                bucket.is_empty()
            } else {
                false
            };
            if empty {
                map.remove(&key);
            }
        }
    }
    if map.is_empty() {
        let _ = fs::remove_file(&path);
        return;
    }
    let _ = write_cap_file(&path, &map);
}

/// Mark the free line `free_model_id` as rate-limited on `account_uid` so the
/// WorkBuddy client keeps using the paid (credits) model for conversations
/// that are stored on the paid id, even while free quota is available.
///
/// Returns `Ok(true)` when the file changed, `Ok(false)` when the mark was
/// already at least as strong.
pub fn mark_paid_line_cap(
    root: &Path,
    account_uid: &str,
    free_model_id: &str,
    reset_at_ms: f64,
) -> Result<bool, String> {
    let free_id = free_model_id.trim();
    if account_uid.trim().is_empty() || free_id.is_empty() {
        return Ok(false);
    }
    let Some(path) = cap_state_path(root, account_uid) else {
        return Err("WorkBuddy's user storage folder was not found.".to_string());
    };
    let mut map = read_cap_file(&path);
    let key = account_bucket_key(account_uid);
    let bucket = map
        .entry(key)
        .or_insert_with(|| Value::Object(Map::new()));
    if !bucket.is_object() {
        *bucket = Value::Object(Map::new());
    }
    let bucket_obj = bucket.as_object_mut().expect("bucket object");
    let existing = bucket_obj.get(free_id);
    let existing_reset = existing
        .and_then(|v| v.get("resetAt"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let existing_opted = existing
        .and_then(|v| v.get("optedIn"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let existing_marked = existing.map(is_marked_entry).unwrap_or(false);
    let reset = reset_at_ms.max(0.0);
    if existing_opted && existing_marked && existing_reset >= reset {
        return Ok(false);
    }
    // A genuine cap (written by the client after a real 429) must survive the
    // overwrite: remember it so the free quota is still reported as exhausted
    // while the mark is active and restored when the mark is cleared.
    let preserved = match existing {
        Some(entry) if !existing_marked => genuine_entry(entry, now_ms()),
        _ => None,
    };
    bucket_obj.insert(
        free_id.to_string(),
        json!({
            "resetAt": reset.round() as i64,
            "optedIn": true,
            CREDIT_MODE_MARK: true,
        }),
    );
    if let Some(genuine) = preserved {
        write_preserved_entry(&path, account_uid, free_id, Some(&genuine));
    }
    write_cap_file(&path, &map)?;
    Ok(true)
}

/// Remove the credit-mode rate-limit mark for the free line `free_model_id`
/// on `account_uid`, so the client uses the free quota again. When the mark
/// had overwritten a genuine cap that is still active, that genuine entry is
/// restored instead of being dropped. Entries Quest did not write are left
/// untouched. Returns `Ok(true)` when a mark was removed or restored.
pub fn clear_paid_line_cap(
    root: &Path,
    account_uid: &str,
    free_model_id: &str,
) -> Result<bool, String> {
    let free_id = free_model_id.trim();
    if account_uid.trim().is_empty() || free_id.is_empty() {
        return Ok(false);
    }
    let Some(path) = cap_state_path(root, account_uid) else {
        return Ok(false);
    };
    if !path.is_file() {
        return Ok(false);
    }
    let mut map = read_cap_file(&path);
    let key = account_bucket_key(account_uid);
    let mut changed = false;
    if let Some(bucket) = map.get_mut(&key).and_then(Value::as_object_mut) {
        if let Some(entry) = bucket.get(free_id).cloned() {
            if is_marked_entry(&entry) {
                changed = true;
                let restored = read_preserved_entry(&path, account_uid, free_id)
                    .and_then(|genuine| genuine_entry(&genuine, now_ms()));
                match restored {
                    Some(genuine) => {
                        bucket.insert(free_id.to_string(), genuine);
                    }
                    None => {
                        bucket.remove(free_id);
                    }
                }
            }
        }
    }
    if !changed {
        return Ok(false);
    }
    write_preserved_entry(&path, account_uid, free_id, None);
    // Drop an empty account bucket so the file keeps the client's shape.
    let empty_bucket = map
        .get(&key)
        .and_then(Value::as_object)
        .map(|b| b.is_empty())
        .unwrap_or(false);
    if empty_bucket {
        map.remove(&key);
    }
    write_cap_file(&path, &map)?;
    Ok(true)
}

/// Free-quota state of one account for a free line, read from the client's
/// cap state (the same file the client uses to decide whether a paid model
/// keeps running on credits).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FreeLineReading {
    /// The client treats the free line as rate-limited (future `resetAt`).
    pub capped: bool,
    /// The free quota is genuinely exhausted (the cap was not created by
    /// Quest's credit-mode mark, or a genuine cap was preserved under it).
    pub genuinely_exhausted: bool,
    /// The cap entry carries Quest's credit-mode mark.
    pub quest_marked: bool,
    /// Reset instant of the genuine cap (epoch ms), when known.
    pub reset_at_ms: Option<f64>,
}

/// Read the free-line state for `free_model_id` on `account_uid`. Returns
/// `None` only when the account has no readable cap-state location at all.
pub fn read_free_line(
    root: &Path,
    account_uid: &str,
    free_model_id: &str,
) -> Option<FreeLineReading> {
    let free_id = free_model_id.trim();
    if account_uid.trim().is_empty() || free_id.is_empty() {
        return None;
    }
    let path = cap_state_path(root, account_uid)?;
    let now = now_ms();
    let map = read_cap_file(&path);
    let Some(entry) = map
        .get(&account_bucket_key(account_uid))
        .and_then(|bucket| bucket.get(free_id))
    else {
        return Some(FreeLineReading::default());
    };
    let reset = entry
        .get("resetAt")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let marked = is_marked_entry(entry);
    if !(reset > now) {
        return Some(FreeLineReading {
            capped: false,
            genuinely_exhausted: false,
            quest_marked: marked,
            reset_at_ms: None,
        });
    }
    if marked {
        let genuine = read_preserved_entry(&path, account_uid, free_id)
            .and_then(|entry| genuine_entry(&entry, now));
        let genuine_reset = genuine
            .as_ref()
            .and_then(|entry| entry.get("resetAt"))
            .and_then(Value::as_f64);
        Some(FreeLineReading {
            capped: true,
            genuinely_exhausted: genuine.is_some(),
            quest_marked: true,
            reset_at_ms: genuine_reset,
        })
    } else {
        Some(FreeLineReading {
            capped: true,
            genuinely_exhausted: true,
            quest_marked: false,
            reset_at_ms: Some(reset),
        })
    }
}

/// True when `account_uid` currently has a rate-limit mark for `free_model_id`.
pub fn has_paid_line_cap(root: &Path, account_uid: &str, free_model_id: &str) -> bool {
    let Some(path) = cap_state_path(root, account_uid) else {
        return false;
    };
    let map = read_cap_file(&path);
    map.get(&account_bucket_key(account_uid))
        .and_then(|bucket| bucket.get(free_model_id.trim()))
        .map(|entry| {
            let reset = entry.get("resetAt").and_then(Value::as_f64).unwrap_or(0.0);
            reset > now_ms()
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(uid: &str, scope: &str, cap_json: &str) -> (crate::testutil::TempDir, PathBuf) {
        let dir = crate::testutil::TempDir::new("client_caps");
        let scoped = dir
            .path()
            .join("storage")
            .join(format!("user-{uid}-personal"))
            .join("scoped")
            .join(scope);
        fs::create_dir_all(&scoped).unwrap();
        let cap = scoped.join(CAP_FILE_NAME);
        if !cap_json.is_empty() {
            fs::write(&cap, cap_json).unwrap();
        }
        (dir, cap)
    }

    #[test]
    fn mark_writes_the_account_bucket_the_client_reads() {
        let uid = "5fc2c209-39b3-4f0d-ba2c-239f4b3b0421";
        let (dir, cap) = fixture(
            uid,
            "c7389fe09fa872c0",
            r#"{"5fc2c209-39b3-4f0d-ba2c-239f4b3b0421:":{"deepseek-v4.1-flash":{"resetAt":1798290976000}}}"#,
        );
        let reset = 1_800_000_000_000.0;
        assert!(mark_paid_line_cap(dir.path(), uid, "kimi-k3.2-flash", reset).unwrap());
        let value: Value = serde_json::from_str(&fs::read_to_string(&cap).unwrap()).unwrap();
        let bucket = value.get("5fc2c209-39b3-4f0d-ba2c-239f4b3b0421:").unwrap();
        // The genuine entry for the other model is kept untouched.
        assert_eq!(bucket["deepseek-v4.1-flash"]["resetAt"], 1798290976000i64);
        assert_eq!(bucket["kimi-k3.2-flash"]["resetAt"], 1_800_000_000_000i64);
        assert_eq!(bucket["kimi-k3.2-flash"]["optedIn"], true);
        assert_eq!(bucket["kimi-k3.2-flash"][CREDIT_MODE_MARK], true);
        assert!(bucket["deepseek-v4.1-flash"].get(CREDIT_MODE_MARK).is_none());
        assert!(has_paid_line_cap(dir.path(), uid, "kimi-k3.2-flash"));

        // A weaker mark does not rewrite the file.
        assert!(!mark_paid_line_cap(dir.path(), uid, "kimi-k3.2-flash", reset - 1.0).unwrap());
        // A stronger mark does.
        assert!(mark_paid_line_cap(dir.path(), uid, "kimi-k3.2-flash", reset + 5.0).unwrap());
    }

    #[test]
    fn a_client_rewrite_that_drops_the_marker_is_marked_again() {
        let uid = "5fc2c209-39b3-4f0d-ba2c-239f4b3b0421";
        let (dir, cap) = fixture(uid, "c7389fe09fa872c0", "");
        let reset = 1_800_000_000_000.0;
        assert!(mark_paid_line_cap(dir.path(), uid, "kimi-k3.2-flash", reset).unwrap());
        // The client normalizes entries to {resetAt, optedIn} when it rewrites.
        fs::write(
            &cap,
            r#"{"5fc2c209-39b3-4f0d-ba2c-239f4b3b0421:":{"kimi-k3.2-flash":{"resetAt":1800000000000,"optedIn":true}}}"#,
        )
        .unwrap();
        assert!(mark_paid_line_cap(dir.path(), uid, "kimi-k3.2-flash", reset).unwrap());
        let value: Value = serde_json::from_str(&fs::read_to_string(&cap).unwrap()).unwrap();
        assert_eq!(value["5fc2c209-39b3-4f0d-ba2c-239f4b3b0421:"]["kimi-k3.2-flash"][CREDIT_MODE_MARK], true);
    }

    #[test]
    fn clear_removes_only_the_requested_model_and_drops_empty_buckets() {
        let uid = "69330c6c-76fb-4c06-9685-0e4537cbda44";
        let (dir, cap) = fixture(uid, "c7389fe09fa872c0", "");
        let reset = 1_800_000_000_000.0;
        assert!(mark_paid_line_cap(dir.path(), uid, "kimi-k3.2-flash", reset).unwrap());
        assert!(mark_paid_line_cap(dir.path(), uid, "deepseek-v4.1-flash", reset).unwrap());
        assert!(clear_paid_line_cap(dir.path(), uid, "kimi-k3.2-flash").unwrap());
        assert!(!has_paid_line_cap(dir.path(), uid, "kimi-k3.2-flash"));
        assert!(has_paid_line_cap(dir.path(), uid, "deepseek-v4.1-flash"));
        assert!(!clear_paid_line_cap(dir.path(), uid, "kimi-k3.2-flash").unwrap());
        assert!(clear_paid_line_cap(dir.path(), uid, "deepseek-v4.1-flash").unwrap());
        let value: Value = serde_json::from_str(&fs::read_to_string(&cap).unwrap()).unwrap();
        assert!(value.get(format!("{uid}:")).is_none(), "{value}");
    }

    #[test]
    fn fresh_account_reuses_the_scope_folder_of_another_account() {
        let existing_uid = "11111111-1111-4111-8111-111111111111";
        let new_uid = "22222222-2222-4222-8222-222222222222";
        let (dir, _cap) = fixture(existing_uid, "c7389fe09fa872c0", "{}");
        assert!(mark_paid_line_cap(dir.path(), new_uid, "kimi-k3.2-flash", 1_800_000_000_000.0).unwrap());
        let created = dir
            .path()
            .join("storage")
            .join(format!("user-{new_uid}-personal"))
            .join("scoped")
            .join("c7389fe09fa872c0")
            .join(CAP_FILE_NAME);
        assert!(created.is_file(), "{}", created.display());
        let value: Value = serde_json::from_str(&fs::read_to_string(&created).unwrap()).unwrap();
        assert_eq!(
            value[format!("{new_uid}:")]["kimi-k3.2-flash"]["optedIn"],
            true
        );
    }

    #[test]
    fn missing_storage_folder_is_reported() {
        let dir = crate::testutil::TempDir::new("client_caps_empty");
        assert_eq!(cap_state_path(dir.path(), "someone"), None);
        assert!(mark_paid_line_cap(dir.path(), "someone", "kimi-k3.2-flash", 1.0).is_err());
        assert!(!clear_paid_line_cap(dir.path(), "someone", "kimi-k3.2-flash").unwrap());
        assert_eq!(read_free_line(dir.path(), "someone", "kimi-k3.2-flash"), None);
    }

    #[test]
    fn read_free_line_reports_available_marked_and_genuine_states() {
        let uid = "5fc2c209-39b3-4f0d-ba2c-239f4b3b0421";
        let (dir, cap) = fixture(uid, "c7389fe09fa872c0", "{}");
        let root = dir.path();
        // No entry at all: free quota is available.
        let avail = read_free_line(root, uid, "kimi-k3.2-flash").unwrap();
        assert!(!avail.capped && !avail.genuinely_exhausted && !avail.quest_marked);
        assert_eq!(avail.reset_at_ms, None);

        // Quest's mark alone: the client is on paid credits, free is available.
        let mark_reset = now_ms() + 10.0 * 24.0 * 3600.0 * 1000.0;
        assert!(mark_paid_line_cap(root, uid, "kimi-k3.2-flash", mark_reset).unwrap());
        let marked = read_free_line(root, uid, "kimi-k3.2-flash").unwrap();
        assert!(marked.capped && marked.quest_marked);
        assert!(!marked.genuinely_exhausted, "{marked:?}");
        assert_eq!(marked.reset_at_ms, None);

        // A genuine cap written by the client: free quota is exhausted.
        let genuine_reset = now_ms() + 3.0 * 3600.0 * 1000.0;
        fs::write(
            &cap,
            format!(
                r#"{{"{uid}:":{{"deepseek-v4.1-flash":{{"resetAt":{},"optedIn":true}}}}}}"#,
                genuine_reset.round() as i64
            ),
        )
        .unwrap();
        let genuine = read_free_line(root, uid, "deepseek-v4.1-flash").unwrap();
        assert!(genuine.capped && genuine.genuinely_exhausted && !genuine.quest_marked);
        assert_eq!(genuine.reset_at_ms, Some(genuine_reset.round() as f64));

        // An expired cap no longer counts.
        fs::write(
            &cap,
            format!(
                r#"{{"{uid}:":{{"deepseek-v4.1-flash":{{"resetAt":{}}}}}}}"#,
                (now_ms() - 60_000.0).round() as i64
            ),
        )
        .unwrap();
        let expired = read_free_line(root, uid, "deepseek-v4.1-flash").unwrap();
        assert!(!expired.capped && !expired.genuinely_exhausted);
        assert_eq!(expired.reset_at_ms, None);
    }

    #[test]
    fn marking_over_a_genuine_cap_preserves_it_and_clear_restores_it() {
        let uid = "5fc2c209-39b3-4f0d-ba2c-239f4b3b0421";
        let genuine_reset = now_ms() + 5.0 * 3600.0 * 1000.0;
        let cap_json = format!(
            r#"{{"{uid}:":{{"deepseek-v4.1-flash":{{"resetAt":{},"optedIn":true}}}}}}"#,
            genuine_reset.round() as i64
        );
        let (dir, cap) = fixture(uid, "c7389fe09fa872c0", &cap_json);
        let root = dir.path();

        // Credit mode marks the free line with a 30-day horizon, overwriting
        // the genuine entry.
        let mark_reset = now_ms() + CREDIT_CAP_HORIZON_MS;
        assert!(mark_paid_line_cap(root, uid, "deepseek-v4.1-flash", mark_reset).unwrap());
        let value: Value = serde_json::from_str(&fs::read_to_string(&cap).unwrap()).unwrap();
        let entry = &value[format!("{uid}:")]["deepseek-v4.1-flash"];
        assert_eq!(entry[CREDIT_MODE_MARK], true);
        assert!(entry["resetAt"].as_f64().unwrap() >= mark_reset - 1000.0);

        // The genuine cap is still remembered, so the header keeps reporting
        // the free quota as exhausted.
        let reading = read_free_line(root, uid, "deepseek-v4.1-flash").unwrap();
        assert!(reading.capped && reading.quest_marked && reading.genuinely_exhausted);
        assert_eq!(reading.reset_at_ms, Some(genuine_reset.round() as f64));

        // Clearing the mark restores the genuine cap while it is still active.
        assert!(clear_paid_line_cap(root, uid, "deepseek-v4.1-flash").unwrap());
        let value: Value = serde_json::from_str(&fs::read_to_string(&cap).unwrap()).unwrap();
        let entry = &value[format!("{uid}:")]["deepseek-v4.1-flash"];
        assert_eq!(entry["resetAt"], genuine_reset.round() as i64);
        assert_eq!(entry["optedIn"], true);
        assert!(entry.get(CREDIT_MODE_MARK).is_none(), "{entry}");
        // The sidecar entry is gone with the mark.
        assert!(!preserved_path(&cap).is_file());
        let after = read_free_line(root, uid, "deepseek-v4.1-flash").unwrap();
        assert!(after.genuinely_exhausted && !after.quest_marked);
    }

    #[test]
    fn clearing_restores_nothing_when_the_preserved_cap_already_expired() {
        let uid = "5fc2c209-39b3-4f0d-ba2c-239f4b3b0421";
        let genuine_reset = now_ms() + 60_000.0;
        let cap_json = format!(
            r#"{{"{uid}:":{{"deepseek-v4.1-flash":{{"resetAt":{}}}}}}}"#,
            genuine_reset.round() as i64
        );
        let (dir, cap) = fixture(uid, "c7389fe09fa872c0", &cap_json);
        let root = dir.path();
        let mark_reset = now_ms() + CREDIT_CAP_HORIZON_MS;
        assert!(mark_paid_line_cap(root, uid, "deepseek-v4.1-flash", mark_reset).unwrap());
        // Move the preserved reset into the past, as if the quota had reset.
        let sidecar = preserved_path(&cap);
        let text = fs::read_to_string(&sidecar).unwrap();
        let past = (now_ms() - 60_000.0).round() as i64;
        let mut value: Value = serde_json::from_str(&text).unwrap();
        value[format!("{uid}:")]["deepseek-v4.1-flash"]["resetAt"] = json!(past);
        fs::write(&sidecar, serde_json::to_string(&value).unwrap()).unwrap();

        assert!(clear_paid_line_cap(root, uid, "deepseek-v4.1-flash").unwrap());
        let value: Value = serde_json::from_str(&fs::read_to_string(&cap).unwrap()).unwrap();
        assert!(value.get(format!("{uid}:")).is_none(), "{value}");
        assert!(!sidecar.is_file());
    }

    #[test]
    fn clear_leaves_genuine_entries_it_did_not_write_untouched() {
        let uid = "5fc2c209-39b3-4f0d-ba2c-239f4b3b0421";
        let genuine_reset = now_ms() + 5.0 * 3600.0 * 1000.0;
        let cap_json = format!(
            r#"{{"{uid}:":{{"kimi-k3.2-flash":{{"resetAt":{}}}}}}}"#,
            genuine_reset.round() as i64
        );
        let (dir, cap) = fixture(uid, "c7389fe09fa872c0", &cap_json);
        assert!(!clear_paid_line_cap(dir.path(), uid, "kimi-k3.2-flash").unwrap());
        let value: Value = serde_json::from_str(&fs::read_to_string(&cap).unwrap()).unwrap();
        assert_eq!(
            value[format!("{uid}:")]["kimi-k3.2-flash"]["resetAt"],
            genuine_reset.round() as i64
        );
    }
}
