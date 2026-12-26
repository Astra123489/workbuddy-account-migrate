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
    let existing_marked = existing
        .and_then(|v| v.get(CREDIT_MODE_MARK))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let reset = reset_at_ms.max(0.0);
    if existing_opted && existing_marked && existing_reset >= reset {
        return Ok(false);
    }
    bucket_obj.insert(
        free_id.to_string(),
        json!({
            "resetAt": reset.round() as i64,
            "optedIn": true,
            CREDIT_MODE_MARK: true,
        }),
    );
    write_cap_file(&path, &map)?;
    Ok(true)
}

/// Remove the rate-limit mark for the free line `free_model_id` on
/// `account_uid`, so the client uses the free quota again. Returns `Ok(true)`
/// when an entry was removed.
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
    let mut removed = false;
    if let Some(bucket) = map.get_mut(&key).and_then(Value::as_object_mut) {
        removed = bucket.remove(free_id).is_some();
    }
    if !removed {
        return Ok(false);
    }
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
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as f64)
                .unwrap_or(0.0);
            reset > now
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
    }
}
