//! User interface preferences: which sidebar pages are visible.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

/// Stable keys of every sidebar page, in sidebar order.
pub const TAB_KEYS: [&str; 7] = [
    "dashboard",
    "merge",
    "session",
    "tasks",
    "queue",
    "backups",
    "router",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UiSettings {
    /// Keys of the pages hidden from the sidebar. Empty = every page visible.
    #[serde(default)]
    pub hidden_tabs: Vec<String>,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            hidden_tabs: Vec::new(),
        }
    }
}

impl UiSettings {
    pub fn load() -> Self {
        Self::load_from(&crate::paths::ui_settings_file())
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(text) = fs::read_to_string(path) else {
            return Self::default();
        };
        let mut settings: Self = serde_json::from_str(&text).unwrap_or_default();
        settings.normalize();
        settings
    }

    /// Drop unknown keys, duplicates and an "everything hidden" state.
    pub fn normalize(&mut self) {
        self.hidden_tabs
            .retain(|key| TAB_KEYS.contains(&key.as_str()));
        self.hidden_tabs.sort();
        self.hidden_tabs.dedup();
        if self.visible_count() == 0 {
            self.hidden_tabs.clear();
        }
    }

    pub fn is_hidden(&self, key: &str) -> bool {
        self.hidden_tabs.iter().any(|k| k == key)
    }

    pub fn visible_count(&self) -> usize {
        TAB_KEYS.iter().filter(|k| !self.is_hidden(k)).count()
    }

    /// Hide or show one page. Returns `true` when the setting changed.
    /// The last visible page cannot be hidden.
    pub fn set_hidden(&mut self, key: &str, hidden: bool) -> bool {
        if !TAB_KEYS.contains(&key) {
            return false;
        }
        if hidden {
            if self.is_hidden(key) {
                return false;
            }
            if self.visible_count() <= 1 {
                return false;
            }
            self.hidden_tabs.push(key.to_string());
        } else if !self.hidden_tabs.iter().any(|k| k == key) {
            return false;
        } else {
            self.hidden_tabs.retain(|k| k != key);
        }
        self.normalize();
        true
    }

    pub fn show_all(&mut self) -> bool {
        if self.hidden_tabs.is_empty() {
            return false;
        }
        self.hidden_tabs.clear();
        true
    }

    pub fn save(&self) {
        self.save_to(&crate::paths::ui_settings_file());
    }

    pub fn save_to(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = fs::write(path, text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_tabs_roundtrip_through_the_settings_file() {
        let dir = crate::testutil::TempDir::new("ui_settings");
        let path = dir.join("ui_settings.json");
        let mut settings = UiSettings::default();
        assert!(settings.set_hidden("tasks", true));
        assert!(settings.set_hidden("backups", true));
        assert!(settings.set_hidden("session", true));
        assert!(!settings.is_hidden("queue"));
        settings.save_to(&path);

        let loaded = UiSettings::load_from(&path);
        assert_eq!(loaded, settings);
        assert!(loaded.is_hidden("tasks"));
        assert!(loaded.is_hidden("backups"));
        assert!(loaded.is_hidden("session"));
        assert_eq!(loaded.visible_count(), 4);
    }

    #[test]
    fn unknown_keys_are_dropped_and_all_hidden_resets_to_all_visible() {
        let dir = crate::testutil::TempDir::new("ui_settings_bad");
        let path = dir.join("ui_settings.json");
        fs::write(&path, r#"{"hidden_tabs":["tasks","nonsense"]}"#).unwrap();
        let loaded = UiSettings::load_from(&path);
        assert_eq!(loaded.hidden_tabs, vec!["tasks".to_string()]);

        fs::write(&path, r#"{"hidden_tabs":["dashboard"]}"#).unwrap();
        // Only "dashboard" was hidden -> still one visible page, stays hidden.
        assert!(UiSettings::load_from(&path).is_hidden("dashboard"));

        let all: Vec<String> = TAB_KEYS.iter().map(|k| k.to_string()).collect();
        fs::write(
            &path,
            serde_json::to_string(&UiSettings { hidden_tabs: all }).unwrap(),
        )
        .unwrap();
        let loaded = UiSettings::load_from(&path);
        assert!(loaded.hidden_tabs.is_empty());
        assert_eq!(loaded.visible_count(), TAB_KEYS.len());
    }

    #[test]
    fn the_last_visible_page_cannot_be_hidden() {
        let mut settings = UiSettings::default();
        for key in &TAB_KEYS[1..] {
            assert!(settings.set_hidden(key, true), "{key} should be hideable");
        }
        assert_eq!(settings.visible_count(), 1);
        assert!(!settings.set_hidden("dashboard", true));
        assert!(!settings.is_hidden("dashboard"));
        assert!(settings.show_all());
        assert_eq!(settings.visible_count(), TAB_KEYS.len());
        assert!(!settings.set_hidden("nonsense", true));
    }
}
