//! Full account migration (sessions, groups, memory, connectors, edge-sync),
//! backup/rollback, group repair and task/todo recovery.

use chrono::Local;
use regex::Regex;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::db;
use crate::paths::{self, EditionPaths};
use crate::session;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn timestamp_now() -> String {
    Local::now().format("%Y%m%d%H%M%S").to_string()
}

fn now_iso() -> String {
    Local::now().format("%Y-%m-%dT%H:%M:%S%.6f").to_string()
}

fn short_id(id: &str) -> String {
    id.chars().take(12).collect()
}

fn short8(id: &str) -> String {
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

fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

fn client_login_uid(ep: &EditionPaths) -> String {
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

fn storage_json_uid() -> String {
    let Some(path) = paths::platform_storage_json() else {
        return String::new();
    };
    let Ok(text) = fs::read_to_string(path) else {
        return String::new();
    };
    let Ok(data) = serde_json::from_str::<Value>(&text) else {
        return String::new();
    };
    db::json_str(&data, "genie.userId")
}

fn uid_counts(ep: &EditionPaths, table: &str) -> HashMap<String, i64> {
    let mut counts = HashMap::new();
    if !ep.db.exists() {
        return counts;
    }
    let Ok(conn) = db::open_ro(&ep.db) else {
        return counts;
    };
    if !db::table_exists(&conn, table) {
        return counts;
    }
    let sql = format!(
        "SELECT user_id, COUNT(*) FROM {table} WHERE user_id IS NOT NULL GROUP BY user_id"
    );
    if let Ok(mut stmt) = conn.prepare(&sql) {
        if let Ok(rows) = stmt.query_map([], |row| {
            Ok((row.get::<_, Option<String>>(0)?, row.get::<_, i64>(1)?))
        }) {
            for (uid, count) in rows.flatten() {
                if let Some(uid) = uid.filter(|u| !u.is_empty()) {
                    counts.insert(uid, count);
                }
            }
        }
    }
    counts
}

pub fn session_counts(ep: &EditionPaths) -> HashMap<String, i64> {
    uid_counts(ep, "sessions")
}

pub fn space_counts(ep: &EditionPaths) -> HashMap<String, i64> {
    uid_counts(ep, "spaces")
}

pub fn memory_sizes(ep: &EditionPaths) -> HashMap<String, i64> {
    let mut sizes = HashMap::new();
    if !ep.memory_dir.is_dir() {
        return sizes;
    }
    if let Ok(entries) = fs::read_dir(&ep.memory_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(uid) = name.strip_suffix("_memory.md") {
                let size = entry.metadata().map(|m| m.len() as i64).unwrap_or(0);
                sizes.insert(uid.to_string(), size);
            }
        }
    }
    sizes
}

pub fn backup_db(src: &Path, dst: &Path) -> bool {
    let Ok(src_conn) = db::open_ro(src) else {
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

// ---------------------------------------------------------------------------
// Backup
// ---------------------------------------------------------------------------

/// Create a full-account backup and return its tag.
pub fn create_backup(
    ep: &EditionPaths,
    target_uid: &str,
    timestamp: &str,
    source_uid: &str,
    log: &mut dyn FnMut(&str),
) -> Result<String, String> {
    fs::create_dir_all(&ep.backup_dir).map_err(|e| format!("Cannot create backup directory: {e}"))?;
    let tag = format!("{timestamp}_{}", short8(target_uid));
    let backup_path = ep.backup_dir.join(&tag);
    fs::create_dir_all(&backup_path).map_err(|e| format!("Cannot create backup directory: {e}"))?;

    if ep.db.exists() {
        let dst_db = backup_path.join("workbuddy.db");
        if backup_db(&ep.db, &dst_db) {
            log(&format!("Database backed up (including WAL) → {}", dst_db.display()));
        } else {
            fs::copy(&ep.db, &dst_db)
                .map_err(|e| format!("Database backup failed: {e}"))?;
            log(&format!(
                "Fell back to a file-copy backup → {} (may not include WAL data)",
                dst_db.display()
            ));
        }
    }

    let mem_file = ep.memory_dir.join(format!("{target_uid}_memory.md"));
    if mem_file.exists() {
        fs::copy(&mem_file, backup_path.join(format!("{target_uid}_memory.md")))
            .map_err(|e| format!("Memory backup failed: {e}"))?;
        log("Memory backed up.");
    }

    let conn_dir = ep.connectors_dir.join(target_uid);
    if conn_dir.exists() {
        let dst_dir = backup_path.join(target_uid);
        if dst_dir.exists() {
            session::remove_path(&dst_dir);
        }
        copy_dir(&conn_dir, &dst_dir).map_err(|e| format!("Connectors backup failed: {e}"))?;
        log("Connectors backed up.");
    }

    let counts = session_counts(ep);
    let counts_value = serde_json::to_value(&counts).unwrap_or_else(|_| json!({}));
    let meta = json!({
        "timestamp": timestamp,
        "target_uid": target_uid,
        "source_uid": source_uid,
        "created_at": now_iso(),
        "client_login_uid": client_login_uid(ep),
        "storage_json_uid": storage_json_uid(),
        "session_counts": counts_value,
    });
    write_json(&backup_path.join("meta.json"), &meta)?;
    log(&format!("Backup tag: {tag}"));
    Ok(tag)
}

// ---------------------------------------------------------------------------
// Sessions / Groups
// ---------------------------------------------------------------------------

fn checkpoint(conn: &Connection) -> bool {
    session::wal_checkpoint(conn)
}

pub fn migrate_sessions(
    ep: &EditionPaths,
    source_uid: &str,
    target_uid: &str,
    log: &mut dyn FnMut(&str),
) -> Result<usize, String> {
    let conn = db::open_rw(&ep.db).map_err(|e| format!("Cannot open database: {e}"))?;
    let checkpoint_ok = checkpoint(&conn);
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sessions WHERE user_id = ?1",
            [source_uid],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if count == 0 {
        log("Source account has no sessions; skipping.");
        return Ok(0);
    }
    let migrated = conn
        .execute(
            "UPDATE sessions SET user_id = ?1 WHERE user_id = ?2",
            rusqlite::params![target_uid, source_uid],
        )
        .map_err(|e| format!("Session migration failed: {e}"))?;
    let checkpoint_after = checkpoint(&conn);
    let remaining: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sessions WHERE user_id = ?1",
            [source_uid],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if remaining > 0 {
        log(&format!(
            "Warning: the source account still has {remaining} sessions that were not migrated."
        ));
    } else if !(checkpoint_ok && checkpoint_after) {
        log("Verification incomplete: the WAL checkpoint was blocked by a lock.");
    } else {
        log("Verified: all sessions of the source account were migrated.");
    }
    log(&format!(
        "Migrated {migrated} sessions ({}… → {}…).",
        short_id(source_uid),
        short_id(target_uid)
    ));
    Ok(migrated)
}

#[derive(Debug, Clone)]
struct SpaceRow {
    id: String,
    user_id: String,
    name: String,
    source_kind: String,
    pinned: i64,
    sort_order: Option<i64>,
    primary_folder_path: String,
    create_folder_path: String,
    device_id: String,
    status: String,
    transport: String,
    conversation_origin: String,
    deleted_at: i64,
    created_at: i64,
    updated_at: i64,
    last_activity_at: i64,
}

fn has_column(cols: &[String], name: &str) -> bool {
    cols.iter().any(|c| c == name)
}

fn normalize_space_name(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn space_is_active(space: &SpaceRow) -> bool {
    space.deleted_at < 0 && space.status != "deleted"
}

fn load_spaces(conn: &Connection) -> Vec<SpaceRow> {
    let cols = db::table_columns(conn, "spaces");
    if cols.is_empty() {
        return Vec::new();
    }
    let text_expr = |name: &str, fallback: &str| -> String {
        if has_column(&cols, name) {
            format!("COALESCE({name}, {fallback})")
        } else {
            fallback.to_string()
        }
    };
    let sort_expr = if has_column(&cols, "sort_order") {
        "sort_order".to_string()
    } else {
        "NULL".to_string()
    };
    let sql = format!(
        "SELECT COALESCE(id, ''), COALESCE(user_id, ''), COALESCE(name, ''), {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {} FROM spaces",
        text_expr("source_kind", "''"),
        text_expr("pinned", "0"),
        sort_expr,
        text_expr("primary_folder_path", "''"),
        text_expr("create_folder_path", "''"),
        text_expr("device_id", "''"),
        text_expr("status", "'active'"),
        text_expr("transport", "''"),
        text_expr("conversation_origin", "''"),
        text_expr("deleted_at", "-1"),
        text_expr("created_at", "0"),
        text_expr("updated_at", "0"),
        text_expr("last_activity_at", "0"),
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok(SpaceRow {
            id: row.get(0)?,
            user_id: row.get(1)?,
            name: row.get(2)?,
            source_kind: row.get(3)?,
            pinned: row.get(4)?,
            sort_order: row.get(5)?,
            primary_folder_path: row.get(6)?,
            create_folder_path: row.get(7)?,
            device_id: row.get(8)?,
            status: row.get(9)?,
            transport: row.get(10)?,
            conversation_origin: row.get(11)?,
            deleted_at: row.get(12)?,
            created_at: row.get(13)?,
            updated_at: row.get(14)?,
            last_activity_at: row.get(15)?,
        })
    }) else {
        return Vec::new();
    };
    rows.filter_map(Result::ok).collect()
}

fn session_counts_by_space(conn: &Connection) -> HashMap<String, i64> {
    let mut counts = HashMap::new();
    let Ok(mut stmt) = conn.prepare(
        "SELECT space_id, COUNT(*) FROM sessions WHERE space_id IS NOT NULL GROUP BY space_id",
    ) else {
        return counts;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, Option<String>>(0)?.unwrap_or_default(),
            row.get::<_, i64>(1)?,
        ))
    }) else {
        return counts;
    };
    for (space_id, count) in rows.flatten() {
        counts.insert(space_id, count);
    }
    counts
}

/// Rank same-name Groups: user-created beats auto-seeded, the target
/// account's own Group beats the source's, then the most conversations, the
/// most recent activity and finally the id as a deterministic tie-breaker.
fn space_rank(
    space: &SpaceRow,
    target_uid: &str,
    session_counts: &HashMap<String, i64>,
) -> (i64, i64, i64, i64, String) {
    let is_user = if space.source_kind == "seed" { 0 } else { 1 };
    let is_target = if space.user_id == target_uid { 1 } else { 0 };
    let ts = space.last_activity_at.max(space.updated_at);
    (
        is_user,
        is_target,
        *session_counts.get(&space.id).unwrap_or(&0),
        ts,
        space.id.clone(),
    )
}

struct SpaceMergeStats {
    survivor: SpaceRow,
    removed: usize,
    sessions_moved: usize,
    automations_moved: usize,
    folders_moved: usize,
}

fn merge_text_column(
    conn: &Connection,
    cols: &[String],
    sid: &str,
    col: &str,
    dst: &mut String,
    src: &str,
) -> Result<(), String> {
    if has_column(cols, col) && dst.is_empty() && !src.is_empty() {
        conn.execute(
            &format!("UPDATE spaces SET {col} = ?1 WHERE id = ?2"),
            rusqlite::params![src, sid],
        )
        .map_err(|e| format!("Group merge failed: {e}"))?;
        *dst = src.to_string();
    }
    Ok(())
}

fn merge_space_group(
    conn: &Connection,
    cols: &[String],
    target_uid: &str,
    members: &[SpaceRow],
    session_counts: &HashMap<String, i64>,
) -> Result<SpaceMergeStats, String> {
    let survivor_ref = members
        .iter()
        .max_by_key(|s| space_rank(s, target_uid, session_counts))
        .ok_or_else(|| "No Group to merge".to_string())?;
    let mut survivor = survivor_ref.clone();
    let sid = survivor.id.clone();
    let mut stats = SpaceMergeStats {
        survivor: survivor.clone(),
        removed: 0,
        sessions_moved: 0,
        automations_moved: 0,
        folders_moved: 0,
    };
    if members.len() <= 1 {
        return Ok(stats);
    }

    let session_cols = db::table_columns(conn, "sessions");
    let has_session_space = has_column(&session_cols, "space_id");
    let automation_cols = db::table_columns(conn, "automations");
    let move_automations = has_column(&automation_cols, "space_id");
    let folder_cols = db::table_columns(conn, "space_folders");
    let has_folders = has_column(&folder_cols, "space_id") && has_column(&folder_cols, "path");
    let folder_has_sort = has_column(&folder_cols, "sort_order");

    for dup in members {
        if dup.id == sid {
            continue;
        }
        let did = &dup.id;
        if has_session_space {
            let n = conn
                .execute(
                    "UPDATE sessions SET space_id = ?1 WHERE space_id = ?2",
                    rusqlite::params![&sid, did],
                )
                .map_err(|e| format!("Group merge failed: {e}"))?;
            stats.sessions_moved += n;
        }
        if move_automations {
            let n = conn
                .execute(
                    "UPDATE automations SET space_id = ?1 WHERE space_id = ?2",
                    rusqlite::params![&sid, did],
                )
                .map_err(|e| format!("Group merge failed: {e}"))?;
            stats.automations_moved += n;
        }
        if has_folders {
            let insert_sql = if folder_has_sort {
                "INSERT OR IGNORE INTO space_folders (space_id, path, sort_order) \
                 SELECT ?1, path, sort_order FROM space_folders WHERE space_id = ?2"
            } else {
                "INSERT OR IGNORE INTO space_folders (space_id, path) \
                 SELECT ?1, path FROM space_folders WHERE space_id = ?2"
            };
            conn.execute(insert_sql, rusqlite::params![&sid, did])
                .map_err(|e| format!("Group merge failed: {e}"))?;
            let n = conn
                .execute(
                    "DELETE FROM space_folders WHERE space_id = ?1",
                    rusqlite::params![did],
                )
                .map_err(|e| format!("Group merge failed: {e}"))?;
            stats.folders_moved += n;
        }

        if has_column(cols, "pinned") {
            let pinned = survivor.pinned.max(dup.pinned);
            if pinned != survivor.pinned {
                conn.execute(
                    "UPDATE spaces SET pinned = ?1 WHERE id = ?2",
                    rusqlite::params![pinned, &sid],
                )
                .map_err(|e| format!("Group merge failed: {e}"))?;
                survivor.pinned = pinned;
            }
        }
        merge_text_column(
            conn, cols, &sid, "primary_folder_path",
            &mut survivor.primary_folder_path, &dup.primary_folder_path,
        )?;
        merge_text_column(
            conn, cols, &sid, "create_folder_path",
            &mut survivor.create_folder_path, &dup.create_folder_path,
        )?;
        merge_text_column(
            conn, cols, &sid, "device_id",
            &mut survivor.device_id, &dup.device_id,
        )?;
        merge_text_column(
            conn, cols, &sid, "transport",
            &mut survivor.transport, &dup.transport,
        )?;
        merge_text_column(
            conn, cols, &sid, "conversation_origin",
            &mut survivor.conversation_origin, &dup.conversation_origin,
        )?;
        if has_column(cols, "source_kind")
            && dup.source_kind == "user"
            && survivor.source_kind == "seed"
        {
            conn.execute(
                "UPDATE spaces SET source_kind = 'user' WHERE id = ?1",
                rusqlite::params![&sid],
            )
            .map_err(|e| format!("Group merge failed: {e}"))?;
            survivor.source_kind = "user".to_string();
        }
        if has_column(cols, "sort_order")
            && survivor.sort_order.is_none()
            && dup.sort_order.is_some()
        {
            conn.execute(
                "UPDATE spaces SET sort_order = ?1 WHERE id = ?2",
                rusqlite::params![dup.sort_order, &sid],
            )
            .map_err(|e| format!("Group merge failed: {e}"))?;
            survivor.sort_order = dup.sort_order;
        }
        if has_column(cols, "created_at") {
            let created = match (survivor.created_at, dup.created_at) {
                (0, b) => b,
                (a, 0) => a,
                (a, b) => a.min(b),
            };
            if created != survivor.created_at {
                conn.execute(
                    "UPDATE spaces SET created_at = ?1 WHERE id = ?2",
                    rusqlite::params![created, &sid],
                )
                .map_err(|e| format!("Group merge failed: {e}"))?;
                survivor.created_at = created;
            }
        }
        if has_column(cols, "updated_at") && dup.updated_at > survivor.updated_at {
            conn.execute(
                "UPDATE spaces SET updated_at = ?1 WHERE id = ?2",
                rusqlite::params![dup.updated_at, &sid],
            )
            .map_err(|e| format!("Group merge failed: {e}"))?;
            survivor.updated_at = dup.updated_at;
        }
        if has_column(cols, "last_activity_at")
            && dup.last_activity_at > survivor.last_activity_at
        {
            conn.execute(
                "UPDATE spaces SET last_activity_at = ?1 WHERE id = ?2",
                rusqlite::params![dup.last_activity_at, &sid],
            )
            .map_err(|e| format!("Group merge failed: {e}"))?;
            survivor.last_activity_at = dup.last_activity_at;
        }
        conn.execute("DELETE FROM spaces WHERE id = ?1", rusqlite::params![did])
            .map_err(|e| format!("Group merge failed: {e}"))?;
        stats.removed += 1;
    }
    stats.survivor = survivor;
    Ok(stats)
}

fn log_merged_group(stats: &SpaceMergeStats, log: &mut dyn FnMut(&str)) {
    let name = {
        let trimmed = stats.survivor.name.trim();
        if trimmed.is_empty() { "(unnamed)" } else { trimmed }
    };
    log(&format!(
        "Merged {} Groups named '{}' into one Group ({}…): {} conversation(s) moved",
        stats.removed + 1,
        name,
        short8(&stats.survivor.id),
        stats.sessions_moved
    ));
}

fn find_duplicate_groups(conn: &Connection, target_uid: &str) -> Vec<Vec<SpaceRow>> {
    let mut grouped: std::collections::BTreeMap<String, Vec<SpaceRow>> =
        std::collections::BTreeMap::new();
    for space in load_spaces(conn) {
        if space.user_id != target_uid || !space_is_active(&space) {
            continue;
        }
        let key = normalize_space_name(&space.name);
        if key.is_empty() {
            continue;
        }
        grouped.entry(key).or_default().push(space);
    }
    grouped.into_values().filter(|m| m.len() > 1).collect()
}

pub fn migrate_spaces(
    ep: &EditionPaths,
    source_uid: &str,
    target_uid: &str,
    log: &mut dyn FnMut(&str),
) -> Result<usize, String> {
    let conn = db::open_rw(&ep.db).map_err(|e| format!("Cannot open database: {e}"))?;
    let checkpoint_ok = checkpoint(&conn);
    if !db::table_exists(&conn, "spaces") {
        log("This database has no spaces table (older versions had no Groups); skipping.");
        return Ok(0);
    }
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM spaces WHERE user_id = ?1",
            [source_uid],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if count == 0 {
        log("Source account has no Groups; skipping.");
        return Ok(0);
    }

    let cols = db::table_columns(&conn, "spaces");
    let spaces = load_spaces(&conn);
    let session_counts = session_counts_by_space(&conn);
    let source_spaces: Vec<SpaceRow> = spaces
        .iter()
        .filter(|s| s.user_id == source_uid)
        .cloned()
        .collect();
    let mut target_by_name: HashMap<String, Vec<SpaceRow>> = HashMap::new();
    for space in &spaces {
        if space.user_id != target_uid || !space_is_active(space) {
            continue;
        }
        let key = normalize_space_name(&space.name);
        if !key.is_empty() {
            target_by_name.entry(key).or_default().push(space.clone());
        }
    }

    let mut migrated = 0usize;
    let mut merged_source = 0usize;
    let mut consolidated_target = 0usize;
    let mut moved_sessions = 0usize;
    let mut handled: HashSet<String> = HashSet::new();

    for space in &source_spaces {
        let key = normalize_space_name(&space.name);
        if key.is_empty() || !space_is_active(space) || handled.contains(&key) {
            continue;
        }
        handled.insert(key.clone());
        let source_members: Vec<SpaceRow> = source_spaces
            .iter()
            .filter(|s| space_is_active(s) && normalize_space_name(&s.name) == key)
            .cloned()
            .collect();
        let target_members = target_by_name.get(&key).cloned().unwrap_or_default();
        let mut members = target_members.clone();
        members.extend(source_members.iter().cloned());
        if members.len() == 1 {
            let sid = &source_members[0].id;
            conn.execute(
                "UPDATE spaces SET user_id = ?1 WHERE id = ?2",
                rusqlite::params![target_uid, sid],
            )
            .map_err(|e| format!("Groups migration failed: {e}"))?;
            migrated += 1;
            continue;
        }
        let stats = merge_space_group(&conn, &cols, target_uid, &members, &session_counts)?;
        let survivor_id = stats.survivor.id.clone();
        migrated += source_members.len();
        merged_source += source_members.iter().filter(|s| s.id != survivor_id).count();
        consolidated_target += target_members.iter().filter(|s| s.id != survivor_id).count();
        moved_sessions += stats.sessions_moved;
        log_merged_group(&stats, log);
        if stats.survivor.user_id != target_uid {
            conn.execute(
                "UPDATE spaces SET user_id = ?1 WHERE id = ?2",
                rusqlite::params![target_uid, &survivor_id],
            )
            .map_err(|e| format!("Groups migration failed: {e}"))?;
        }
    }

    // Deleted or unnamed source Groups keep the old behaviour: just move them.
    for space in &source_spaces {
        let key = normalize_space_name(&space.name);
        if !key.is_empty() && space_is_active(space) {
            continue;
        }
        conn.execute(
            "UPDATE spaces SET user_id = ?1 WHERE id = ?2",
            rusqlite::params![target_uid, &space.id],
        )
        .map_err(|e| format!("Groups migration failed: {e}"))?;
        migrated += 1;
    }

    let checkpoint_after = checkpoint(&conn);
    let remaining: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM spaces WHERE user_id = ?1",
            [source_uid],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if remaining > 0 {
        log(&format!(
            "Warning: the source account still has {remaining} Groups that were not migrated."
        ));
    } else if !(checkpoint_ok && checkpoint_after) {
        log("Verification incomplete: the WAL checkpoint was blocked by a lock.");
    } else {
        log("Verified: all Groups of the source account were migrated.");
    }
    if merged_source > 0 || consolidated_target > 0 {
        let extra = if consolidated_target > 0 {
            format!(", {consolidated_target} duplicate target Group(s) consolidated")
        } else {
            String::new()
        };
        log(&format!(
            "Same-name Groups merged: {merged_source} source Group(s) merged by name{extra} ({moved_sessions} conversation(s) moved)."
        ));
    }
    log(&format!(
        "Migrated {migrated} Groups ({}… → {}…).",
        short_id(source_uid),
        short_id(target_uid)
    ));
    Ok(migrated)
}

pub fn merge_duplicate_groups(
    ep: &EditionPaths,
    target_uid: &str,
    log: &mut dyn FnMut(&str),
) -> Result<(usize, usize), String> {
    if !ep.db.exists() {
        return Ok((0, 0));
    }
    let duplicate_groups = {
        let Ok(conn) = db::open_ro(&ep.db) else {
            return Ok((0, 0));
        };
        if !db::table_exists(&conn, "spaces") {
            return Ok((0, 0));
        }
        find_duplicate_groups(&conn, target_uid)
    };
    if duplicate_groups.is_empty() {
        log("No duplicate-name Groups to merge.");
        return Ok((0, 0));
    }
    log(&format!(
        "Found {} duplicate-name Group set(s) in the target account:",
        duplicate_groups.len()
    ));
    for members in &duplicate_groups {
        let name = members
            .first()
            .map(|s| s.name.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("(unnamed)");
        log(&format!("  - {name}: {} Groups", members.len()));
    }

    let backup_tag = format!("{}_{}_groups_merge", timestamp_now(), short8(target_uid));
    let backup_path = ep.backup_dir.join(&backup_tag);
    if ep.db.exists() {
        fs::create_dir_all(&backup_path)
            .map_err(|e| format!("Cannot create backup directory: {e}"))?;
        let dst_db = backup_path.join("workbuddy.db");
        if backup_db(&ep.db, &dst_db) {
            log(&format!("Database backed up → {}", dst_db.display()));
        } else {
            fs::copy(&ep.db, &dst_db).map_err(|e| format!("Backup failed: {e}"))?;
            log("Online backup failed; fell back to a file copy.");
        }
        write_json(
            &backup_path.join("meta.json"),
            &json!({"timestamp": backup_tag, "target_uid": target_uid, "kind": "groups_merge"}),
        )?;
        log(&format!("Rollback tag: {backup_tag}"));
    }

    let conn = db::open_rw(&ep.db).map_err(|e| format!("Cannot open database: {e}"))?;
    let checkpoint_ok = checkpoint(&conn);
    let cols = db::table_columns(&conn, "spaces");
    let session_counts = session_counts_by_space(&conn);
    let mut removed = 0usize;
    let mut moved_sessions = 0usize;
    for members in &duplicate_groups {
        let stats = merge_space_group(&conn, &cols, target_uid, members, &session_counts)?;
        removed += stats.removed;
        moved_sessions += stats.sessions_moved;
        log_merged_group(&stats, log);
    }
    let checkpoint_after = checkpoint(&conn);
    if checkpoint_ok && checkpoint_after {
        log(&format!(
            "Merged {} duplicate-name Group set(s): {removed} duplicate Group(s) removed, {moved_sessions} conversation(s) moved.",
            duplicate_groups.len()
        ));
    } else {
        log("Wrote the merged Groups, but the WAL checkpoint did not complete; close the client and check again.");
    }
    log("Restart WorkBuddy and the Groups will appear merged on the left.");
    Ok((removed, moved_sessions))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrphanSpace {
    pub space_id: String,
    pub owner: String,
    pub name: String,
    pub session_count: i64,
}

pub fn get_orphan_spaces(ep: &EditionPaths, target_uid: &str) -> Vec<OrphanSpace> {
    let mut orphans = Vec::new();
    if !ep.db.exists() {
        return orphans;
    }
    let Ok(conn) = db::open_ro(&ep.db) else {
        return orphans;
    };
    if !db::table_exists(&conn, "spaces") {
        return orphans;
    }
    let Ok(mut stmt) = conn.prepare(
        "SELECT sp.id, sp.user_id, sp.name, COUNT(s.id) \
         FROM sessions s JOIN spaces sp ON sp.id = s.space_id \
         WHERE s.space_id IS NOT NULL AND sp.user_id <> ?1 \
         GROUP BY sp.id, sp.user_id, sp.name \
         HAVING SUM(CASE WHEN s.user_id = ?2 THEN 1 ELSE 0 END) > 0 \
            AND SUM(CASE WHEN s.user_id <> ?3 THEN 1 ELSE 0 END) = 0 \
         ORDER BY sp.name",
    ) else {
        return orphans;
    };
    let Ok(rows) = stmt.query_map(
        rusqlite::params![target_uid, target_uid, target_uid],
        |row| {
            Ok(OrphanSpace {
                space_id: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                owner: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                name: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                session_count: row.get::<_, i64>(3)?,
            })
        },
    ) else {
        return orphans;
    };
    for row in rows.flatten() {
        orphans.push(row);
    }
    orphans
}

pub fn repair_groups(
    ep: &EditionPaths,
    target_uid: &str,
    log: &mut dyn FnMut(&str),
) -> Result<(usize, usize, usize, usize), String> {
    let orphans = get_orphan_spaces(ep, target_uid);
    let pre_duplicates = if ep.db.exists() {
        match db::open_ro(&ep.db) {
            Ok(conn) if db::table_exists(&conn, "spaces") => {
                find_duplicate_groups(&conn, target_uid)
            }
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };
    if orphans.is_empty() && pre_duplicates.is_empty() {
        log("No Groups need repair (no group belongs to another account, and no duplicate-name Groups exist).");
        return Ok((0, 0, 0, 0));
    }
    if !orphans.is_empty() {
        log(&format!(
            "Found {} Groups whose sessions already belong to the current account but the group still belongs to an old account:",
            orphans.len()
        ));
        for o in &orphans {
            log(&format!(
                "  - {} (old account {}…, {} sessions in the group)",
                o.name,
                short_id(&o.owner),
                o.session_count
            ));
        }
    }
    if !pre_duplicates.is_empty() {
        log(&format!(
            "Found {} duplicate-name Group set(s) in the current account:",
            pre_duplicates.len()
        ));
        for members in &pre_duplicates {
            let name = members
                .first()
                .map(|s| s.name.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("(unnamed)");
            log(&format!("  - {name}: {} Groups", members.len()));
        }
    }
    let backup_tag = format!("{}_{}_groups", timestamp_now(), short8(target_uid));
    let backup_path = ep.backup_dir.join(&backup_tag);
    if ep.db.exists() {
        fs::create_dir_all(&backup_path).map_err(|e| format!("Cannot create backup directory: {e}"))?;
        let dst_db = backup_path.join("workbuddy.db");
        if backup_db(&ep.db, &dst_db) {
            log(&format!("Database backed up → {}", dst_db.display()));
        } else {
            fs::copy(&ep.db, &dst_db).map_err(|e| format!("Backup failed: {e}"))?;
            log("Online backup failed; fell back to a file copy.");
        }
        write_json(
            &backup_path.join("meta.json"),
            &json!({"timestamp": backup_tag, "target_uid": target_uid, "kind": "groups_repair"}),
        )?;
        log(&format!("Rollback tag: {backup_tag}"));
    }

    let conn = db::open_rw(&ep.db).map_err(|e| format!("Cannot open database: {e}"))?;
    let checkpoint_ok = checkpoint(&conn);
    let mut repaired = 0usize;
    let mut old_owners: HashSet<String> = HashSet::new();
    for o in &orphans {
        let n = conn
            .execute(
                "UPDATE spaces SET user_id = ?1 WHERE id = ?2 AND user_id <> ?3",
                rusqlite::params![target_uid, o.space_id, target_uid],
            )
            .unwrap_or(0);
        repaired += n;
        old_owners.insert(o.owner.clone());
    }
    // Adoption can itself create same-name duplicates, so re-scan after it.
    let cols = db::table_columns(&conn, "spaces");
    let session_counts = session_counts_by_space(&conn);
    let mut merged_sets = 0usize;
    let mut merged_removed = 0usize;
    let mut merged_sessions = 0usize;
    for members in find_duplicate_groups(&conn, target_uid) {
        let stats = merge_space_group(&conn, &cols, target_uid, &members, &session_counts)?;
        merged_sets += 1;
        merged_removed += stats.removed;
        merged_sessions += stats.sessions_moved;
        log_merged_group(&stats, log);
    }
    let checkpoint_after = checkpoint(&conn);
    if checkpoint_ok && checkpoint_after {
        log(&format!(
            "Adopted {repaired} Groups (from {} old accounts) into the current account.",
            old_owners.len()
        ));
        if merged_sets > 0 {
            log(&format!(
                "Merged {merged_sets} duplicate-name Group set(s): {merged_removed} duplicate Group(s) removed, {merged_sessions} conversation(s) moved."
            ));
        }
    } else {
        log(&format!(
            "Wrote {repaired} Groups, but the WAL checkpoint did not complete; close the client and check again."
        ));
    }
    log("Restart WorkBuddy and the Groups with their tasks will appear on the left.");
    Ok((repaired, old_owners.len(), merged_removed, merged_sessions))
}

/// Remove cloud channel mappings for the old account's edge-sync database(s).
pub fn reset_cloud_mapping(
    ep: &EditionPaths,
    source_uid: &str,
    backup_dir: Option<&Path>,
    log: &mut dyn FnMut(&str),
) -> (usize, usize) {
    if source_uid.is_empty() {
        return (0, 0);
    }
    let channel = format!("convmsg:{source_uid}");
    let mut total_deleted = 0usize;
    let mut touched = 0usize;
    let Ok(entries) = fs::read_dir(&ep.root) else {
        return (0, 0);
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .map(|n| {
                        let name = n.to_string_lossy();
                        name.starts_with("edge-sync-mapping") && name.ends_with(".db")
                    })
                    .unwrap_or(false)
        })
        .collect();
    files.sort();

    for db_file in files {
        let Ok(conn) = Connection::open(&db_file) else {
            continue;
        };
        if !db::table_exists(&conn, "edge_sync_mapping") {
            continue;
        }
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM edge_sync_mapping WHERE msg_channel = ?1",
                [&channel],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if count == 0 {
            continue;
        }
        if let Some(bdir) = backup_dir {
            let dst_dir = bdir.join("edge-sync");
            let _ = fs::create_dir_all(&dst_dir);
            let base_name = db_file
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            for suffix in ["", "-wal", "-shm"] {
                let src = PathBuf::from(format!("{}{suffix}", db_file.to_string_lossy()));
                if src.exists() {
                    let _ = fs::copy(&src, dst_dir.join(format!("{base_name}{suffix}")));
                }
            }
        }
        let deleted = conn
            .execute(
                "DELETE FROM edge_sync_mapping WHERE msg_channel = ?1",
                [&channel],
            )
            .unwrap_or(0);
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)");
        total_deleted += deleted;
        touched += 1;
        log(&format!(
            "{}: cleared {deleted} mappings that pointed at the old account's cloud channel.",
            db_file
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        ));
    }
    if total_deleted > 0 {
        log("On the next client start EdgeSync will re-upload these conversations to the new account's cloud channel.");
    }
    (total_deleted, touched)
}

// ---------------------------------------------------------------------------
// Memory / Connectors
// ---------------------------------------------------------------------------

fn extract_memory_blocks(content: &str) -> Vec<String> {
    let re = Regex::new(r"(?s)<!--\s*RAW_JSON_START(.*?)RAW_JSON_END\s*-->").unwrap();
    let mut blocks = Vec::new();
    for caps in re.captures_iter(content) {
        let raw = caps.get(1).map(|m| m.as_str()).unwrap_or("").trim();
        if let Ok(data) = serde_json::from_str::<Value>(raw) {
            if let Some(block) = data.get("memoryBlock").and_then(Value::as_str) {
                if !block.is_empty() {
                    blocks.push(block.to_string());
                }
            }
        }
    }
    blocks
}

pub fn migrate_memory(
    ep: &EditionPaths,
    source_uid: &str,
    target_uid: &str,
    log: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let src_file = ep.memory_dir.join(format!("{source_uid}_memory.md"));
    let dst_file = ep.memory_dir.join(format!("{target_uid}_memory.md"));
    if !src_file.exists() {
        log("Source account has no Memory file; skipping.");
        return Ok(());
    }
    let src_content = fs::read_to_string(&src_file)
        .map_err(|e| format!("Cannot read source memory: {e}"))?
        .trim()
        .to_string();
    if src_content.is_empty() {
        log("Source account Memory is empty; skipping.");
        return Ok(());
    }
    if !dst_file.exists() {
        if let Some(parent) = dst_file.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("Cannot create memory directory: {e}"))?;
        }
        fs::write(&dst_file, src_content.as_bytes())
            .map_err(|e| format!("Cannot write target memory: {e}"))?;
        log(&format!(
            "Copied Memory (the target was empty; copied {} characters).",
            src_content.chars().count()
        ));
        return Ok(());
    }

    let dst_content = fs::read_to_string(&dst_file)
        .map_err(|e| format!("Cannot read target memory: {e}"))?
        .trim()
        .to_string();
    let src_blocks = extract_memory_blocks(&src_content);
    let dst_blocks = extract_memory_blocks(&dst_content);

    if !src_blocks.is_empty() && !dst_blocks.is_empty() {
        let pending: Vec<String> = src_blocks
            .iter()
            .filter(|b| !b.trim().is_empty() && !dst_blocks.contains(b))
            .cloned()
            .collect();
        if pending.is_empty() {
            log("The source memoryBlock already exists in the target; skipping.");
            return Ok(());
        }
        let pending_set: HashSet<String> = pending.into_iter().collect();
        let re = Regex::new(r"(?s)<!--\s*RAW_JSON_START(.*?)RAW_JSON_END\s*-->").unwrap();
        let mut chunks = Vec::new();
        for caps in re.captures_iter(&src_content) {
            let raw = caps.get(1).map(|m| m.as_str()).unwrap_or("").trim();
            if let Ok(data) = serde_json::from_str::<Value>(raw) {
                if let Some(block) = data.get("memoryBlock").and_then(Value::as_str) {
                    if pending_set.contains(block) {
                        if let Some(full) = caps.get(0) {
                            chunks.push(full.as_str().to_string());
                        }
                    }
                }
            }
        }
        if chunks.is_empty() {
            log("Source account Memory has nothing to append; skipping.");
            return Ok(());
        }
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&dst_file)
            .map_err(|e| format!("Cannot append target memory: {e}"))?;
        use std::io::Write;
        write!(
            file,
            "\n\n---\n## Migrated from {}...\n\n{}\n",
            short_id(source_uid),
            chunks.join("\n\n")
        )
        .map_err(|e| format!("Cannot append target memory: {e}"))?;
        log(&format!(
            "Appended the source account's Memory block ({} blocks).",
            chunks.len()
        ));
        log(&format!(
            "Note: the target file now has {} RAW_JSON blocks; verify the memory in the client.",
            dst_blocks.len() + chunks.len()
        ));
        return Ok(());
    }

    let src_lines: Vec<&str> = src_content.split('\n').collect();
    let dst_lines: HashSet<&str> = dst_content.split('\n').collect();
    let new_lines: Vec<&str> = src_lines
        .into_iter()
        .filter(|l| !l.trim().is_empty() && !dst_lines.contains(l))
        .collect();
    if new_lines.is_empty() {
        log("Source account Memory content already exists in the target; skipping.");
        return Ok(());
    }
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&dst_file)
        .map_err(|e| format!("Cannot append target memory: {e}"))?;
    use std::io::Write;
    write!(
        file,
        "\n\n---\n## Migrated from {}...\n\n{}\n",
        short_id(source_uid),
        new_lines.join("\n")
    )
    .map_err(|e| format!("Cannot append target memory: {e}"))?;
    log(&format!(
        "Appended {} lines of new content to Memory.",
        new_lines.len()
    ));
    Ok(())
}

fn deep_merge_dict(source: &Map<String, Value>, target: &mut Map<String, Value>) {
    for (k, v) in source {
        if !target.contains_key(k) {
            target.insert(k.clone(), v.clone());
        } else if let (Some(src_obj), Some(tgt_obj)) = (v.as_object(), target.get_mut(k).and_then(Value::as_object_mut)) {
            deep_merge_dict(src_obj, tgt_obj);
        }
    }
}

pub fn migrate_connectors(
    ep: &EditionPaths,
    source_uid: &str,
    target_uid: &str,
    log: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let src_dir = ep.connectors_dir.join(source_uid);
    let dst_dir = ep.connectors_dir.join(target_uid);
    if !src_dir.exists() {
        log("Source account has no Connector directory; skipping.");
        return Ok(());
    }
    fs::create_dir_all(&dst_dir).map_err(|e| format!("Cannot create connector directory: {e}"))?;
    for fname in ["mcp.json", "connector-states.json"] {
        let src_file = src_dir.join(fname);
        let dst_file = dst_dir.join(fname);
        if !src_file.exists() {
            continue;
        }
        let Ok(src_data) = read_json(&src_file).ok_or_else(|| format!("Cannot parse {fname}")) else {
            log(&format!("Could not read {fname}; skipping."));
            continue;
        };
        if dst_file.exists() {
            let Some(dst_data) = read_json(&dst_file) else {
                log(&format!("Could not read target {fname}; skipping."));
                continue;
            };
            if let (Some(src_obj), Some(mut dst_obj)) = (src_data.as_object(), dst_data.as_object().cloned()) {
                let added_keys: Vec<String> = src_obj
                    .keys()
                    .filter(|k| !dst_obj.contains_key(*k))
                    .cloned()
                    .collect();
                if added_keys.is_empty() {
                    log(&format!("{fname} has nothing new; skipping."));
                } else {
                    deep_merge_dict(src_obj, &mut dst_obj);
                    write_json(&dst_file, &Value::Object(dst_obj))?;
                    log(&format!(
                        "Merged {fname} (added {} keys).",
                        added_keys.len()
                    ));
                }
            } else {
                log(&format!("{fname} type conflict; skipping."));
            }
        } else {
            write_json(&dst_file, &src_data)?;
            log(&format!("Copied {fname} (the target did not exist)."));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Full account migration
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MigrationSummary {
    pub backup_tag: String,
    pub migrated_sessions: usize,
    pub migrated_spaces: usize,
    pub cloud_mappings_deleted: usize,
    pub skipped: bool,
}

pub fn run_account_migration(
    ep: &EditionPaths,
    source_uid: &str,
    target_uid: &str,
    reset_mapping: bool,
    log: &mut dyn FnMut(&str),
) -> Result<MigrationSummary, String> {
    if target_uid.is_empty() {
        return Err("Cannot determine the target account user_id; make sure WorkBuddy is signed in.".to_string());
    }
    if source_uid == target_uid {
        return Err("Source and target accounts are the same; nothing to migrate.".to_string());
    }
    let timestamp = timestamp_now();
    log("WorkBuddy account migration");
    log(&format!("Source account: {source_uid}"));
    log(&format!("Target account: {target_uid} (specified manually)"));

    let client_uid = client_login_uid(ep);
    if !client_uid.is_empty() {
        log(&format!("Client sign-in state: {client_uid}"));
        if client_uid != target_uid {
            log("Warning: the target account is not the account the client is signed in as!");
            log("The left session list filters by the client sign-in state, so the data may stay invisible after a restart.");
        }
    }

    log("Phase 1: diagnosing the data distribution...");
    let counts = session_counts(ep);
    let spaces = space_counts(ep);
    let memories = memory_sizes(ep);
    let src_sessions = *counts.get(source_uid).unwrap_or(&0);
    let src_spaces = *spaces.get(source_uid).unwrap_or(&0);
    let src_memory = *memories.get(source_uid).unwrap_or(&0);
    log(&format!(
        "Source account: {src_sessions} sessions, {src_spaces} groups, {:.1} KB memory",
        src_memory as f64 / 1024.0
    ));
    log(&format!(
        "Target account: {} sessions, {} groups, {:.1} KB memory",
        counts.get(target_uid).unwrap_or(&0),
        spaces.get(target_uid).unwrap_or(&0),
        *memories.get(target_uid).unwrap_or(&0) as f64 / 1024.0
    ));

    if src_sessions == 0 && src_spaces == 0 && src_memory == 0 {
        log("The source account has no data; nothing to migrate.");
        return Ok(MigrationSummary { skipped: true, ..Default::default() });
    }

    log("Phase 2: creating a backup...");
    let backup_tag = create_backup(ep, target_uid, &timestamp, source_uid, log)?;

    log("Phase 3: migrating...");
    log("[Session migration]");
    let migrated_sessions = migrate_sessions(ep, source_uid, target_uid, log)?;
    log("[Groups migration]");
    let migrated_spaces = migrate_spaces(ep, source_uid, target_uid, log)?;
    log("[Memory migration]");
    migrate_memory(ep, source_uid, target_uid, log)?;
    log("[Connector migration]");
    migrate_connectors(ep, source_uid, target_uid, log)?;
    log("[Cloud channel mapping (edge-sync)]");
    let cloud_mappings_deleted = if reset_mapping {
        let backup_dir = ep.backup_dir.join(&backup_tag);
        reset_cloud_mapping(ep, source_uid, Some(&backup_dir), log).0
    } else {
        log("Skipped because cloud mapping reset is disabled.");
        0
    };

    log("Phase 4: verifying...");
    let new_counts = session_counts(ep);
    let new_spaces = space_counts(ep);
    log(&format!(
        "Current account sessions: {} → {}",
        counts.get(target_uid).unwrap_or(&0),
        new_counts.get(target_uid).unwrap_or(&0)
    ));
    log(&format!(
        "Current account Groups: {} → {}",
        spaces.get(target_uid).unwrap_or(&0),
        new_spaces.get(target_uid).unwrap_or(&0)
    ));

    let client_uid_after = client_login_uid(ep);
    if !client_uid_after.is_empty() && client_uid_after != target_uid {
        log("Warning: the migration was written, but the target account differs from the client sign-in account.");
        log(&format!("Target account: {target_uid}"));
        log(&format!("Client sign-in: {client_uid_after}"));
        log(&format!("Rollback tag: {backup_tag}"));
    }

    log("Migration complete!");
    log(&format!("Backup tag: {backup_tag}"));
    log(&format!(
        "Migrated: {migrated_sessions} sessions + {migrated_spaces} groups + memory + connectors{}",
        if reset_mapping { " + cloud channel mappings were reset" } else { "" }
    ));
    log("Restart WorkBuddy to apply the changes!");

    Ok(MigrationSummary {
        backup_tag,
        migrated_sessions,
        migrated_spaces,
        cloud_mappings_deleted,
        skipped: false,
    })
}

pub fn rollback_account(
    ep: &EditionPaths,
    backup_tag: &str,
    log: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let backup_path = ep.backup_dir.join(backup_tag);
    if !backup_path.exists() {
        return Err(format!("Backup not found: {backup_tag}"));
    }
    let meta = read_json(&backup_path.join("meta.json")).unwrap_or_else(|| json!({}));
    let target_uid = db::json_str(&meta, "target_uid");
    log("WorkBuddy account migration rollback");
    log(&format!("Backup tag: {backup_tag}"));
    log(&format!("Target account: {target_uid}"));

    let db_backup = backup_path.join("workbuddy.db");
    if db_backup.exists() {
        fs::copy(&db_backup, &ep.db).map_err(|e| format!("Cannot restore database: {e}"))?;
        for suffix in ["-wal", "-shm"] {
            let sidecar = PathBuf::from(format!("{}{suffix}", ep.db.to_string_lossy()));
            if sidecar.exists() {
                let _ = fs::remove_file(sidecar);
            }
        }
        log("Database restored.");
    }

    if target_uid.is_empty() {
        log("The backup has no target account info (incomplete meta.json); skipping Memory / Connectors restore.");
    } else {
        let mem_backup = backup_path.join(format!("{target_uid}_memory.md"));
        if mem_backup.exists() {
            fs::create_dir_all(&ep.memory_dir).map_err(|e| format!("Cannot create memory directory: {e}"))?;
            fs::copy(&mem_backup, ep.memory_dir.join(format!("{target_uid}_memory.md")))
                .map_err(|e| format!("Cannot restore memory: {e}"))?;
            log("Memory restored.");
        }
        let conn_backup = backup_path.join(&target_uid);
        let conn_target = ep.connectors_dir.join(&target_uid);
        if conn_backup.exists() {
            if conn_target.exists() {
                session::remove_path(&conn_target);
            }
            copy_dir(&conn_backup, &conn_target).map_err(|e| format!("Cannot restore connectors: {e}"))?;
            log("Connectors restored.");
        } else {
            log("The backup contains no Connector data; skipping.");
        }
        let es_backup = backup_path.join("edge-sync");
        if es_backup.exists() {
            let mut restored = 0usize;
            if let Ok(entries) = fs::read_dir(&es_backup) {
                for entry in entries.flatten() {
                    if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                        let _ = fs::copy(entry.path(), ep.root.join(entry.file_name()));
                        restored += 1;
                    }
                }
            }
            if restored > 0 {
                log(&format!("edge-sync mappings restored ({restored} files)."));
            }
        } else {
            log("The backup contains no edge-sync mappings; skipping.");
        }
    }
    log("Restart WorkBuddy to apply the changes!");
    Ok(())
}

// ---------------------------------------------------------------------------
// Tasks & todos
// ---------------------------------------------------------------------------

pub fn get_task_stats(ep: &EditionPaths) -> Vec<(String, Vec<Value>)> {
    let mut stats = Vec::new();
    if !ep.tasks_dir.is_dir() {
        return stats;
    }
    let Ok(entries) = fs::read_dir(&ep.tasks_dir) else {
        return stats;
    };
    let mut session_dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| e.path())
        .collect();
    session_dirs.sort();
    for dir in session_dirs {
        let sid = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut tasks = Vec::new();
        if let Ok(files) = fs::read_dir(&dir) {
            let mut paths: Vec<PathBuf> = files
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
                .collect();
            paths.sort();
            for path in paths {
                if let Some(data) = read_json(&path) {
                    tasks.push(data);
                }
            }
        }
        if !tasks.is_empty() {
            stats.push((sid, tasks));
        }
    }
    stats
}

pub fn get_session_title(ep: &EditionPaths, session_id: &str) -> Option<String> {
    if !ep.db.exists() {
        return None;
    }
    let conn = db::open_ro(&ep.db).ok()?;
    conn.query_row(
        "SELECT title FROM sessions WHERE id = ?1",
        [session_id],
        |row| row.get::<_, Option<String>>(0),
    )
    .ok()
    .flatten()
}

pub fn find_current_session_id(ep: &EditionPaths) -> Option<String> {
    let mut current: Option<String> = None;
    if ep.sessions_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&ep.sessions_dir) {
            let mut files: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
                .collect();
            files.sort_by_key(|p| std::cmp::Reverse(session::now_ms_from_meta(p)));
            for file in files {
                if let Some(data) = read_json(&file) {
                    if data.get("kind").and_then(Value::as_str) == Some("interactive") {
                        if let Some(sid) = data
                            .get("sessionId")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            current = Some(sid.to_string());
                            if !sid.starts_with("interactive-") {
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
    if current.is_none() && ep.db.exists() {
        if let Ok(conn) = db::open_ro(&ep.db) {
            if let Ok(sid) = conn.query_row(
                "SELECT id FROM sessions WHERE status = 'working' ORDER BY created_at DESC LIMIT 1",
                [],
                |row| row.get::<_, Option<String>>(0),
            ) {
                current = sid;
            }
        }
    }
    current
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreSummary {
    pub restored_count: usize,
    pub current_session_id: String,
    pub tasks_dir: String,
}

fn collect_restore_tasks(
    stats: &[(String, Vec<Value>)],
    target_session_id: Option<&str>,
) -> Vec<(String, Value)> {
    let mut items = Vec::new();
    for (session_id, tasks) in stats {
        if let Some(target) = target_session_id {
            if session_id != target {
                continue;
            }
        }
        for task in tasks {
            let status = task.get("status").and_then(Value::as_str).unwrap_or("");
            if status == "pending" || target_session_id.is_some() {
                items.push((session_id.clone(), task.clone()));
            }
        }
    }
    items
}

pub fn restore_tasks(
    ep: &EditionPaths,
    target_session_id: Option<&str>,
    log: &mut dyn FnMut(&str),
) -> Result<RestoreSummary, String> {
    let stats = get_task_stats(ep);
    if stats.is_empty() {
        return Err(format!(
            "No historical task data found (checked {}).",
            ep.tasks_dir.display()
        ));
    }
    let target_session_id = target_session_id.map(str::trim).filter(|s| !s.is_empty());
    if let Some(target) = target_session_id {
        if !stats.iter().any(|(sid, _)| sid == target) {
            let matches: Vec<&String> = stats
                .iter()
                .map(|(sid, _)| sid)
                .filter(|sid| sid.starts_with(target))
                .collect();
            let hint = if matches.is_empty() {
                String::new()
            } else {
                format!(" Possible matches: {matches:?}")
            };
            return Err(format!("The given session has no task data: {target}.{hint}"));
        }
    }
    let items = collect_restore_tasks(&stats, target_session_id);
    if items.is_empty() {
        return Err(
            "No tasks to restore were found. By default only pending (todo) tasks are restored; \
             select a session to restore every task of that session."
                .to_string(),
        );
    }
    log(&format!("Restoring {} historical task(s)...", items.len()));
    for (i, (session_id, task)) in items.iter().enumerate() {
        let subject = task.get("subject").and_then(Value::as_str).unwrap_or("(untitled)");
        let status = task.get("status").and_then(Value::as_str).unwrap_or("?");
        log(&format!(
            "{}. [{status}] {subject} (from session {}…)",
            i + 1,
            session_id.chars().take(8).collect::<String>()
        ));
    }

    let current_session_id = find_current_session_id(ep)
        .ok_or_else(|| "Cannot determine the current session ID. Open a conversation in WorkBuddy first.".to_string())?;
    let current_tasks_dir = ep.tasks_dir.join(&current_session_id);
    fs::create_dir_all(&current_tasks_dir)
        .map_err(|e| format!("Cannot create task directory: {e}"))?;

    let mut max_id = 0i64;
    if let Ok(entries) = fs::read_dir(&current_tasks_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    if let Ok(n) = stem.parse::<i64>() {
                        max_id = max_id.max(n);
                    }
                }
            }
        }
    }
    let mut next_id = max_id + 1;
    let mut restored_count = 0usize;
    for (session_id, task) in &items {
        let now = session::now_ms();
        let subject = task.get("subject").and_then(Value::as_str).unwrap_or("");
        let description = task.get("description").and_then(Value::as_str).unwrap_or("");
        let active_form = task
            .get("activeForm")
            .and_then(Value::as_str)
            .unwrap_or(subject);
        let status = task.get("status").and_then(Value::as_str).unwrap_or("pending");
        let created_at = task
            .get("createdAt")
            .and_then(Value::as_i64)
            .unwrap_or(now);
        let new_task = json!({
            "subject": subject,
            "description": description,
            "activeForm": active_form,
            "status": status,
            "id": next_id.to_string(),
            "createdAt": created_at,
            "updatedAt": now,
            "metadata": {
                "restored_from_session": session_id,
                "restored_from_task_id": task.get("id").cloned().unwrap_or_else(|| json!("")),
                "restored_at": now_iso(),
            }
        });
        let task_file = current_tasks_dir.join(format!("{next_id}.json"));
        write_json(&task_file, &new_task)?;
        next_id += 1;
        restored_count += 1;
    }
    log(&format!(
        "Restored {restored_count} tasks into session {}…",
        current_session_id.chars().take(12).collect::<String>()
    ));
    log(&format!("Task directory: {}", current_tasks_dir.display()));
    Ok(RestoreSummary {
        restored_count,
        current_session_id,
        tasks_dir: current_tasks_dir.to_string_lossy().into_owned(),
    })
}

pub fn generate_task_create_commands(
    ep: &EditionPaths,
    target_session_id: Option<&str>,
) -> Result<Vec<Value>, String> {
    let stats = get_task_stats(ep);
    if stats.is_empty() {
        return Err("No historical task data found.".to_string());
    }
    let target_session_id = target_session_id.map(str::trim).filter(|s| !s.is_empty());
    if let Some(target) = target_session_id {
        if !stats.iter().any(|(sid, _)| sid == target) {
            return Err(format!("The given session has no task data: {target}"));
        }
    }
    let mut out = Vec::new();
    for (session_id, tasks) in &stats {
        if let Some(target) = target_session_id {
            if session_id != target {
                continue;
            }
        }
        for task in tasks {
            if task.get("status").and_then(Value::as_str) == Some("pending") {
                let subject = task.get("subject").and_then(Value::as_str).unwrap_or("");
                let description = task.get("description").and_then(Value::as_str).unwrap_or("");
                let active_form = task
                    .get("activeForm")
                    .and_then(Value::as_str)
                    .unwrap_or(subject);
                out.push(json!({
                    "subject": subject,
                    "description": description,
                    "activeForm": active_form,
                }));
            }
        }
    }
    if out.is_empty() {
        return Err("No pending tasks were found.".to_string());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Edition;
    use crate::testutil::TempDir;

    fn fixture_edition(tmp: &TempDir) -> EditionPaths {
        let custom = tmp.path().to_string_lossy().into_owned();
        paths::resolve_edition_with_custom(Edition::Intl, Some(&custom))
    }

    fn build_db(ep: &EditionPaths) {
        let conn = Connection::open(&ep.db).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, user_id TEXT, space_id TEXT, title TEXT);
             CREATE TABLE spaces (id TEXT PRIMARY KEY, user_id TEXT, name TEXT);
             INSERT INTO sessions VALUES ('s1','uid1','sp1','One');
             INSERT INTO sessions VALUES ('s2','uid1','sp1','Two');
             INSERT INTO sessions VALUES ('s3','uid2','sp2','Three');
             INSERT INTO spaces VALUES ('sp1','uid1','Group One');
             INSERT INTO spaces VALUES ('sp2','uid2','Group Two');",
        )
        .unwrap();
    }

    #[test]
    fn memory_block_extraction() {
        let content = concat!(
            "intro\n",
            "<!-- RAW_JSON_START {\"memoryBlock\":\"block-A\"} RAW_JSON_END -->\n",
            "<!-- RAW_JSON_START not-json RAW_JSON_END -->\n",
            "<!-- RAW_JSON_START {\"other\":1} RAW_JSON_END -->\n",
            "<!-- RAW_JSON_START {\"memoryBlock\":\"block-B\"} RAW_JSON_END -->\n"
        );
        assert_eq!(extract_memory_blocks(content), vec!["block-A", "block-B"]);
        assert!(extract_memory_blocks("no blocks here").is_empty());
    }

    #[test]
    fn deep_merge_adds_missing_keys_only() {
        let source: Map<String, Value> = serde_json::from_value(json!({
            "a": 2,
            "b": 3,
            "nested": {"x": 9, "y": 2}
        }))
        .unwrap();
        let mut target: Map<String, Value> = serde_json::from_value(json!({
            "a": 1,
            "nested": {"x": 1}
        }))
        .unwrap();
        deep_merge_dict(&source, &mut target);
        let merged = Value::Object(target);
        assert_eq!(merged["a"], json!(1));
        assert_eq!(merged["b"], json!(3));
        assert_eq!(merged["nested"]["x"], json!(1));
        assert_eq!(merged["nested"]["y"], json!(2));
    }

    #[test]
    fn migrate_sessions_and_spaces_counts() {
        let tmp = TempDir::new("migrate_db");
        let ep = fixture_edition(&tmp);
        build_db(&ep);

        assert_eq!(session_counts(&ep).get("uid1"), Some(&2));
        assert_eq!(session_counts(&ep).get("uid2"), Some(&1));
        assert_eq!(space_counts(&ep).get("uid1"), Some(&1));

        let mut logs: Vec<String> = Vec::new();
        let moved = migrate_sessions(&ep, "uid1", "uid2", &mut |l| logs.push(l.to_string())).unwrap();
        assert_eq!(moved, 2);
        assert!(session_counts(&ep).get("uid1").is_none());
        assert_eq!(session_counts(&ep).get("uid2"), Some(&3));

        let spaces_moved =
            migrate_spaces(&ep, "uid1", "uid2", &mut |l| logs.push(l.to_string())).unwrap();
        assert_eq!(spaces_moved, 1);
        assert!(space_counts(&ep).get("uid1").is_none());
        assert_eq!(space_counts(&ep).get("uid2"), Some(&2));

        // Second run has nothing left to move.
        let again = migrate_sessions(&ep, "uid1", "uid2", &mut |_| {}).unwrap();
        assert_eq!(again, 0);
    }

    fn build_group_merge_db(ep: &EditionPaths) {
        let conn = Connection::open(&ep.db).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, user_id TEXT, space_id TEXT, deleted_at INTEGER DEFAULT -1);
             CREATE TABLE spaces (id TEXT PRIMARY KEY, user_id TEXT NOT NULL, name TEXT NOT NULL,
               device_id TEXT, primary_folder_path TEXT, create_folder_path TEXT, pinned INTEGER DEFAULT 0,
               sort_order INTEGER, status TEXT DEFAULT 'active', transport TEXT, conversation_origin TEXT,
               deleted_at INTEGER DEFAULT -1, created_at INTEGER, updated_at INTEGER, source_kind TEXT, last_activity_at INTEGER);
             CREATE TABLE space_folders (space_id TEXT NOT NULL, path TEXT NOT NULL, sort_order INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (space_id, path));
             CREATE TABLE automations (id TEXT PRIMARY KEY, space_id TEXT);
             INSERT INTO spaces (id,user_id,name,source_kind,pinned,sort_order,created_at,updated_at,last_activity_at,primary_folder_path,create_folder_path,device_id,status) VALUES
               ('t-user','dst','Macro Wheel','user',1,2,100,500,400,'G:/mw','C:/spaces/a','dev','active'),
               ('t-dup','dst','macro  wheel','user',0,5,70,300,200,'G:/mw','C:/spaces/b','dev','active'),
               ('t-only','dst','Dup','user',0,0,10,10,10,'G:/dup','C:/spaces/x','dev','active'),
               ('t-only2','dst',' dup ','seed',0,NULL,20,20,20,NULL,'G:/dup','dev','active'),
               ('s-user','src','macro wheel','user',1,1,80,1100,1050,'G:/mw','C:/spaces/c','dev3','active'),
               ('s-seed','src','Macro Wheel','seed',0,NULL,60,1000,950,NULL,'G:/mw','dev2','active'),
               ('s-only','src','Only Src','user',0,0,90,120,120,'G:/only','C:/spaces/d','dev','active'),
               ('s-dead','src','Macro Wheel','seed',0,NULL,10,20,20,NULL,NULL,'dev','active');
             UPDATE spaces SET deleted_at = 0 WHERE id = 's-dead';
             INSERT INTO sessions (id,user_id,space_id) VALUES
               ('a1','src','s-user'),('a2','src','s-seed'),('a3','src','s-only'),('a4','src','s-dead'),
               ('b1','dst','t-user'),('b2','dst','t-dup'),('b3','dst','t-only'),('b4','dst','t-only2');
             INSERT INTO space_folders (space_id,path,sort_order) VALUES
               ('t-user','G:/mw',0),('s-user','G:/mw',0),('s-user','G:/extra',2),('s-only','G:/only',0);
             INSERT INTO automations (id,space_id) VALUES ('au1','s-user');",
        )
        .unwrap();
    }

    #[test]
    fn migrate_spaces_merges_same_name_groups() {
        let tmp = TempDir::new("migrate_group_merge");
        let ep = fixture_edition(&tmp);
        build_group_merge_db(&ep);
        let mut logs: Vec<String> = Vec::new();
        let moved = migrate_spaces(&ep, "src", "dst", &mut |l| logs.push(l.to_string())).unwrap();
        assert_eq!(moved, 4);

        let conn = Connection::open(&ep.db).unwrap();
        let rows: Vec<(String, String)> = conn
            .prepare(
                "SELECT id, user_id FROM spaces \
                 WHERE deleted_at < 0 AND lower(trim(replace(name, '  ', ' '))) = 'macro wheel' \
                 ORDER BY id",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert_eq!(rows, vec![("t-user".to_string(), "dst".to_string())]);
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE space_id = 't-user'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 4);
        let dup_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM spaces WHERE id IN ('s-user','s-seed','t-dup')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dup_count, 0);
        let (pinned, updated, created, kind): (i64, i64, i64, String) = conn
            .query_row(
                "SELECT pinned, updated_at, created_at, source_kind FROM spaces WHERE id = 't-user'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!((pinned, updated, created, kind.as_str()), (1, 1100, 60, "user"));
        let folders: Vec<String> = conn
            .prepare("SELECT path FROM space_folders WHERE space_id = 't-user' ORDER BY path")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert_eq!(folders, vec!["G:/extra".to_string(), "G:/mw".to_string()]);
        let nf: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM space_folders WHERE space_id IN ('s-user','t-dup')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(nf, 0);
        let au: String = conn
            .query_row("SELECT space_id FROM automations WHERE id = 'au1'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(au, "t-user");
        let only_owner: String = conn
            .query_row("SELECT user_id FROM spaces WHERE id = 's-only'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(only_owner, "dst");
        let dead_owner: String = conn
            .query_row("SELECT user_id FROM spaces WHERE id = 's-dead'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(dead_owner, "dst");
        // Target-only duplicate-name groups are left alone by migration.
        let dup_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM spaces WHERE deleted_at < 0 AND lower(trim(name)) = 'dup'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dup_rows, 2);

        // Standalone duplicate merge consolidates them; the user-created group survives.
        let (removed, moved_sessions) =
            merge_duplicate_groups(&ep, "dst", &mut |l| logs.push(l.to_string())).unwrap();
        assert_eq!((removed, moved_sessions), (1, 1));
        let survivor: String = conn
            .query_row(
                "SELECT id FROM spaces WHERE deleted_at < 0 AND lower(trim(name)) = 'dup'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(survivor, "t-only");
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE space_id = 't-only'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 2);
        drop(conn);
        assert!(logs.iter().any(|l| l.contains("Same-name Groups merged")));
        assert!(logs.iter().any(|l| l.contains("Merged 1 duplicate-name Group set(s)")));
    }

    #[test]
    fn migrate_memory_copy_append_and_block_merge() {
        let tmp = TempDir::new("migrate_memory");
        let ep = fixture_edition(&tmp);
        std::fs::create_dir_all(&ep.memory_dir).unwrap();
        let src_path = ep.memory_dir.join("src_memory.md");
        let dst_path = ep.memory_dir.join("dst_memory.md");

        // Target missing: full copy.
        fs::write(&src_path, "source memory").unwrap();
        let mut logs = Vec::new();
        migrate_memory(&ep, "src", "dst", &mut |l| logs.push(l.to_string())).unwrap();
        assert_eq!(fs::read_to_string(&dst_path).unwrap(), "source memory");

        // Target exists, plain lines: append only new lines.
        fs::write(&src_path, "source memory\nnew line").unwrap();
        migrate_memory(&ep, "src", "dst", &mut |l| logs.push(l.to_string())).unwrap();
        let after_append = fs::read_to_string(&dst_path).unwrap();
        assert!(after_append.starts_with("source memory"));
        assert!(after_append.contains("new line"));
        assert!(after_append.contains("Migrated from src"));

        // Repeating the same source adds nothing new.
        let before = fs::read_to_string(&dst_path).unwrap();
        migrate_memory(&ep, "src", "dst", &mut |_| {}).unwrap();
        assert_eq!(fs::read_to_string(&dst_path).unwrap(), before);

        // Structured RAW_JSON blocks: only pending blocks are appended.
        let block = |name: &str| {
            format!("<!-- RAW_JSON_START {{\"memoryBlock\":\"{name}\"}} RAW_JSON_END -->")
        };
        fs::write(&src_path, format!("{}\n{}", block("A"), block("B"))).unwrap();
        fs::write(&dst_path, block("A")).unwrap();
        migrate_memory(&ep, "src", "dst", &mut |l| logs.push(l.to_string())).unwrap();
        let merged = fs::read_to_string(&dst_path).unwrap();
        assert_eq!(merged.matches("\"A\"").count(), 1);
        assert_eq!(merged.matches("\"B\"").count(), 1);
        assert!(logs.iter().any(|l| l.contains("Appended the source account's Memory block")));
    }

    #[test]
    fn migrate_connectors_copy_and_merge() {
        let tmp = TempDir::new("migrate_connectors");
        let ep = fixture_edition(&tmp);
        tmp.write("connectors/src/mcp.json", r#"{"a":2,"b":3,"nested":{"x":9,"y":2}}"#);
        tmp.write("connectors/src/connector-states.json", r#"{"state":1}"#);

        let mut logs = Vec::new();
        migrate_connectors(&ep, "src", "dst", &mut |l| logs.push(l.to_string())).unwrap();
        assert_eq!(
            read_json(&ep.connectors_dir.join("dst").join("mcp.json")).unwrap()["a"],
            json!(2)
        );
        assert_eq!(
            read_json(&ep.connectors_dir.join("dst").join("connector-states.json")).unwrap()["state"],
            json!(1)
        );

        // Existing target: merge adds missing keys and keeps existing values.
        tmp.write("connectors/src/mcp.json", r#"{"a":5,"b":3,"nested":{"x":9,"y":2}}"#);
        tmp.write("connectors/dst/mcp.json", r#"{"a":1,"nested":{"x":1}}"#);
        migrate_connectors(&ep, "src", "dst", &mut |l| logs.push(l.to_string())).unwrap();
        let merged = read_json(&ep.connectors_dir.join("dst").join("mcp.json")).unwrap();
        assert_eq!(merged["a"], json!(1));
        assert_eq!(merged["b"], json!(3));
        assert_eq!(merged["nested"]["x"], json!(1));
        assert_eq!(merged["nested"]["y"], json!(2));
        assert!(logs.iter().any(|l| l.contains("Merged mcp.json")));
    }

    #[test]
    fn backup_and_rollback_restore_account_state() {
        let tmp = TempDir::new("migrate_backup");
        let ep = fixture_edition(&tmp);
        build_db(&ep);
        tmp.write("memory/target1_memory.md", "original memory");
        tmp.write("connectors/target1/mcp.json", r#"{"k":1}"#);

        let mut logs = Vec::new();
        let tag = create_backup(&ep, "target1", "20261222120000", "source1", &mut |l| {
            logs.push(l.to_string())
        })
        .unwrap();
        assert_eq!(tag, "20261222120000_target1");
        let backup_path = ep.backup_dir.join(&tag);
        assert!(backup_path.join("workbuddy.db").is_file());
        assert!(backup_path.join("target1_memory.md").is_file());
        assert!(backup_path.join("target1").join("mcp.json").is_file());
        let meta = read_json(&backup_path.join("meta.json")).unwrap();
        assert_eq!(meta["target_uid"], json!("target1"));
        assert_eq!(meta["source_uid"], json!("source1"));

        // Mutate live state, then roll back.
        {
            let conn = Connection::open(&ep.db).unwrap();
            conn.execute("DELETE FROM sessions", []).unwrap();
            conn.execute("DELETE FROM spaces", []).unwrap();
        }
        fs::write(ep.memory_dir.join("target1_memory.md"), "mutated").unwrap();
        fs::write(ep.connectors_dir.join("target1").join("mcp.json"), "mutated").unwrap();

        logs.clear();
        rollback_account(&ep, &tag, &mut |l| logs.push(l.to_string())).unwrap();
        let conn = Connection::open(&ep.db).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 3);
        assert_eq!(
            fs::read_to_string(ep.memory_dir.join("target1_memory.md")).unwrap(),
            "original memory"
        );
        assert_eq!(
            fs::read_to_string(ep.connectors_dir.join("target1").join("mcp.json")).unwrap(),
            r#"{"k":1}"#
        );
        assert!(logs.iter().any(|l| l.contains("Database restored.")));
        assert!(logs.iter().any(|l| l.contains("Memory restored.")));

        let err = rollback_account(&ep, "missing_tag", &mut |_| {}).unwrap_err();
        assert!(err.contains("Backup not found"));
    }

    #[test]
    fn backup_db_copies_sqlite_file() {
        let tmp = TempDir::new("backup_db");
        let ep = fixture_edition(&tmp);
        build_db(&ep);
        let dst = tmp.join("copy.db");
        assert!(backup_db(&ep.db, &dst));
        let conn = Connection::open(&dst).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 3);
    }
}
