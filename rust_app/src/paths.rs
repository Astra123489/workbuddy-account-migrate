//! Path resolution shared by the native app and the backend modules.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The two WorkBuddy client editions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Edition {
    Intl,
    Domestic,
}

impl Default for Edition {
    fn default() -> Self {
        Self::Intl
    }
}

impl Edition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Intl => "intl",
            Self::Domestic => "domestic",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Intl => "International (~/.workbuddy-ai)",
            Self::Domestic => "Domestic (~/.workbuddy)",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Intl => "International",
            Self::Domestic => "Domestic",
        }
    }

    pub fn dir_name(self) -> &'static str {
        match self {
            Self::Intl => ".workbuddy-ai",
            Self::Domestic => ".workbuddy",
        }
    }

    pub fn other(self) -> Self {
        match self {
            Self::Intl => Self::Domestic,
            Self::Domestic => Self::Intl,
        }
    }

    pub fn all() -> [Self; 2] {
        [Self::Intl, Self::Domestic]
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "intl" | "international" | "workbuddy-ai" => Some(Self::Intl),
            "domestic" | "cn" | "workbuddy" => Some(Self::Domestic),
            _ => None,
        }
    }
}

/// All data paths for one WorkBuddy edition (or a custom data directory).
#[derive(Debug, Clone)]
pub struct EditionPaths {
    pub edition: Edition,
    pub root: PathBuf,
    pub db: PathBuf,
    pub memory_dir: PathBuf,
    pub connectors_dir: PathBuf,
    pub tasks_dir: PathBuf,
    pub todos_dir: PathBuf,
    pub projects_dir: PathBuf,
    pub sessions_dir: PathBuf,
    pub backup_dir: PathBuf,
    pub account_snapshot: PathBuf,
}

impl EditionPaths {
    pub fn label(&self) -> &'static str {
        self.edition.label()
    }

    pub fn exists(&self) -> bool {
        self.db.exists()
    }
}

/// The repository / application root that holds `saved_accounts`, labels and
/// router configuration.  We look for a directory that clearly belongs to the
/// project so the Rust app can share state with the Python tool when launched
/// from `rust_app/target/...` as well as from the repository root.
pub fn app_root() -> PathBuf {
    if let Some(explicit) = std::env::var_os("WORKBUDDY_MIGRATE_ROOT") {
        let p = PathBuf::from(explicit);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if looks_like_project_root(&cwd) {
            return cwd;
        }
        for ancestor in cwd.ancestors().skip(1) {
            if looks_like_project_root(ancestor) {
                return ancestor.to_path_buf();
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().skip(1) {
            if looks_like_project_root(ancestor) {
                return ancestor.to_path_buf();
            }
        }
        if let Some(parent) = exe.parent() {
            return parent.to_path_buf();
        }
    }
    PathBuf::from(".")
}

fn looks_like_project_root(path: &Path) -> bool {
    path.join("gui_app").is_dir()
        || path.join("scripts").is_dir()
        || path.join("saved_accounts").is_dir()
        || (path.join("auto_router_config.json").is_file()
            && path.join("account_labels.json").is_file())
}

/// User home, overridable with `WORKBUDDY_MIGRATE_HOME` (used by fixtures).
pub fn home() -> PathBuf {
    if let Some(explicit) = std::env::var_os("WORKBUDDY_MIGRATE_HOME") {
        let p = PathBuf::from(explicit);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        if !profile.is_empty() {
            return PathBuf::from(profile);
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home);
        }
    }
    PathBuf::from(".")
}

pub fn resolve_edition(edition: Edition) -> EditionPaths {
    resolve_edition_with_custom(edition, None)
}

pub fn resolve_edition_with_custom(edition: Edition, custom_dir: Option<&str>) -> EditionPaths {
    let mut root = home().join(edition.dir_name());
    if let Some(custom) = custom_dir.map(str::trim).filter(|s| !s.is_empty()) {
        let p = PathBuf::from(custom);
        if p.exists() {
            root = std::fs::canonicalize(&p).unwrap_or(p);
        }
    }
    EditionPaths {
        edition,
        db: root.join("workbuddy.db"),
        memory_dir: root.join("memory"),
        connectors_dir: root.join("connectors"),
        tasks_dir: root.join("tasks"),
        todos_dir: root.join("todos"),
        projects_dir: root.join("projects"),
        sessions_dir: root.join("sessions"),
        backup_dir: root.join("migrate_backups"),
        account_snapshot: root.join("storage").join("skeleton").join("account-snapshot.json"),
        root,
    }
}

/// Resolve the WorkBuddy data root for an edition or a custom directory.
pub fn resolve_workbuddy_dir(edition: Edition, custom_dir: Option<&str>) -> PathBuf {
    resolve_edition_with_custom(edition, custom_dir).root
}

/// Platform-specific directory where WorkBuddy stores active auth credentials.
pub fn auth_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join("AppData").join("Local"));
        return base
            .join("CodeBuddyExtension")
            .join("Data")
            .join("Public")
            .join("auth");
    }
    #[cfg(target_os = "macos")]
    {
        return home()
            .join("Library")
            .join("Application Support")
            .join("CodeBuddyExtension")
            .join("Data")
            .join("Public")
            .join("auth");
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        home()
            .join(".local")
            .join("share")
            .join("CodeBuddyExtension")
            .join("Data")
            .join("Public")
            .join("auth")
    }
}

pub fn saved_accounts_dir() -> PathBuf {
    app_root().join("saved_accounts")
}

pub fn labels_file() -> PathBuf {
    app_root().join("account_labels.json")
}

pub fn router_config_file() -> PathBuf {
    app_root().join("auto_router_config.json")
}

pub fn router_state_file() -> PathBuf {
    app_root().join("auto_router_state.json")
}

pub fn update_config_file() -> PathBuf {
    app_root().join("update_config.json")
}

pub fn router_log_dir() -> PathBuf {
    app_root().join("auto_router_logs")
}

pub fn exe_cache_file() -> PathBuf {
    app_root().join(".workbuddy_exe_path")
}

/// Platform `storage.json` that also records the last signed-in account.
pub fn platform_storage_json() -> Option<PathBuf> {
    if std::env::var_os("WORKBUDDY_MIGRATE_HOME").is_some() {
        // Fixtures must never read the real machine's login state.
        return None;
    }
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join("AppData").join("Roaming"));
        return Some(
            base.join("WorkBuddy")
                .join("User")
                .join("globalStorage")
                .join("storage.json"),
        );
    }
    #[cfg(target_os = "macos")]
    {
        return Some(
            home()
                .join("Library")
                .join("Application Support")
                .join("WorkBuddy")
                .join("User")
                .join("globalStorage")
                .join("storage.json"),
        );
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join(".config"));
        Some(
            base.join("WorkBuddy")
                .join("User")
                .join("globalStorage")
                .join("storage.json"),
        )
    }
}

/// Default cache path for the usage dashboard aggregates.
pub fn usage_cache_path() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join("AppData").join("Local"));
        return base
            .join("WorkBuddyAccountRotate")
            .join("usage_dashboard_cache.json");
    }
    #[cfg(not(target_os = "windows"))]
    {
        let base = std::env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join(".cache"));
        base.join("WorkBuddyAccountRotate")
            .join("usage_dashboard_cache.json")
    }
}

/// Both `projects` transcript roots, existing or not.
pub fn projects_roots() -> Vec<PathBuf> {
    [Edition::Intl, Edition::Domestic]
        .into_iter()
        .map(|e| home().join(e.dir_name()).join("projects"))
        .collect()
}

/// Both WorkBuddy client log roots, existing or not.  The client writes
/// `agent.model_call.completed` events with duration and token counts here.
pub fn log_roots() -> Vec<PathBuf> {
    [Edition::Intl, Edition::Domestic]
        .into_iter()
        .map(|e| home().join(e.dir_name()).join("logs"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[test]
    fn edition_parsing_and_labels() {
        assert_eq!(Edition::parse("intl"), Some(Edition::Intl));
        assert_eq!(Edition::parse(" International "), Some(Edition::Intl));
        assert_eq!(Edition::parse("workbuddy-ai"), Some(Edition::Intl));
        assert_eq!(Edition::parse("CN"), Some(Edition::Domestic));
        assert_eq!(Edition::parse("workbuddy"), Some(Edition::Domestic));
        assert_eq!(Edition::parse("other"), None);
        assert_eq!(Edition::Intl.other(), Edition::Domestic);
        assert_eq!(Edition::Domestic.other(), Edition::Intl);
        assert_eq!(Edition::Intl.dir_name(), ".workbuddy-ai");
        assert_eq!(Edition::Domestic.dir_name(), ".workbuddy");
        assert_eq!(Edition::default(), Edition::Intl);
        assert_eq!(Edition::all().len(), 2);
        assert!(Edition::Intl.label().contains("International"));
        assert!(Edition::Domestic.label().contains("Domestic"));
    }

    #[test]
    fn resolve_edition_with_custom_dir() {
        let tmp = TempDir::new("paths_custom");
        let custom = tmp.join("data");
        std::fs::create_dir_all(&custom).unwrap();
        let custom_str = custom.to_string_lossy().into_owned();

        let ep = resolve_edition_with_custom(Edition::Domestic, Some(&custom_str));
        assert_eq!(ep.edition, Edition::Domestic);
        assert_eq!(ep.root, std::fs::canonicalize(&custom).unwrap());
        assert_eq!(ep.db, ep.root.join("workbuddy.db"));
        assert_eq!(ep.backup_dir, ep.root.join("migrate_backups"));
        assert_eq!(
            ep.account_snapshot,
            ep.root.join("storage").join("skeleton").join("account-snapshot.json")
        );
        assert!(!ep.exists());

        // Missing or blank custom dirs fall back to the edition's home dir.
        let fallback = resolve_edition_with_custom(Edition::Intl, Some("   "));
        assert_eq!(fallback.root, home().join(".workbuddy-ai"));
        let missing = resolve_edition_with_custom(Edition::Intl, Some("Z:/definitely/not/here"));
        assert_eq!(missing.root, home().join(".workbuddy-ai"));
    }

    #[test]
    fn path_helpers_point_into_expected_locations() {
        let cache = usage_cache_path();
        assert!(cache.ends_with("WorkBuddyAccountRotate/usage_dashboard_cache.json")
            || cache.ends_with("WorkBuddyAccountRotate\\usage_dashboard_cache.json"));
        assert!(labels_file().ends_with("account_labels.json"));
        assert!(router_config_file().ends_with("auto_router_config.json"));
        assert!(router_state_file().ends_with("auto_router_state.json"));
        assert!(router_log_dir().ends_with("auto_router_logs"));
        assert!(saved_accounts_dir().ends_with("saved_accounts"));
        let roots = projects_roots();
        assert_eq!(roots.len(), 2);
        assert!(roots[0].ends_with(".workbuddy-ai/projects")
            || roots[0].ends_with(".workbuddy-ai\\projects"));
    }
}
