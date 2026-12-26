//! WorkBuddy Quest - native Rust toolkit for WorkBuddy account management.
//!
//! The library is split into small modules so the core behaviour can be
//! exercised offline with `cargo test`, while the binary adds the black/green
//! gamified desktop UI.

pub mod accounts;
pub mod cdp;
pub mod client_control;
pub mod client_state;
pub mod credits;
pub mod db;
pub mod header_model;
pub mod migrate;
pub mod paths;
pub mod process;
pub mod prompt_queue;
pub mod quota;
pub mod quota_sync;
pub mod router;
pub mod session;
pub mod ui;
pub mod ui_settings;
pub mod update;
pub mod usage;
pub mod usage_sync;

#[cfg(test)]
pub(crate) mod testutil {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// Unique temporary directory that removes itself on drop.
    pub struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        pub fn new(name: &str) -> Self {
            let id = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "wbq_test_{}_{}_{}",
                std::process::id(),
                name,
                id
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        pub fn join(&self, rel: &str) -> PathBuf {
            self.path.join(rel)
        }

        pub fn write(&self, rel: &str, content: &str) -> PathBuf {
            let path = self.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("create parent dir");
            }
            std::fs::write(&path, content).expect("write fixture");
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}
