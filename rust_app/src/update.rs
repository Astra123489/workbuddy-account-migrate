//! GitHub Releases auto-update support.
//!
//! The updater checks the project's latest GitHub release against the version
//! compiled into this binary, downloads the Windows installer (or portable
//! executable), verifies its SHA-256 digest when the release publishes one,
//! and hands installation to a small detached script so the running
//! executable can exit cleanly before the MSI replaces it.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::paths;

pub const GITHUB_REPO: &str = "xiaoliuzhuan666/workbuddy-account-migrate";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const RELEASES_PAGE: &str = "https://github.com/xiaoliuzhuan666/workbuddy-account-migrate/releases";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct UpdateSettings {
    pub auto_check: bool,
    pub auto_install: bool,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            auto_check: true,
            auto_install: true,
        }
    }
}

impl UpdateSettings {
    pub fn load() -> Self {
        Self::load_from(&paths::update_config_file())
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(text) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str::<Value>(&text)
            .ok()
            .map(|value| serde_json::from_value(value).unwrap_or_default())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        self.save_to(&paths::update_config_file());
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

/// Details of an available release asset.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub tag: String,
    pub name: String,
    pub notes: String,
    pub html_url: String,
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub checksum_url: Option<String>,
    pub expected_sha256: Option<String>,
    pub size: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct LatestRelease {
    pub version: String,
    pub tag: String,
    pub name: String,
    pub notes: String,
    pub html_url: String,
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub checksum_url: Option<String>,
    pub expected_sha256: Option<String>,
    pub size: Option<u64>,
}

/// Progress notifications emitted by the background update worker.
#[derive(Debug, Clone)]
pub enum UpdateEvent {
    Checking { manual: bool },
    UpToDate { latest: String, manual: bool },
    Available { info: Box<UpdateInfo>, manual: bool },
    Downloading { version: String },
    Verifying { version: String },
    Installing { version: String },
    Failed { message: String, manual: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetCandidate {
    pub name: String,
    pub url: String,
    pub size: Option<u64>,
    pub digest: Option<String>,
}

pub fn parse_version(text: &str) -> Option<Vec<u64>> {
    let trimmed = text.trim();
    let trimmed = trimmed.strip_prefix('v').or_else(|| trimmed.strip_prefix('V')).unwrap_or(trimmed);
    let core = trimmed
        .split(|c: char| c == '-' || c == '+' || c.is_whitespace())
        .next()
        .unwrap_or("");
    if core.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for segment in core.split('.') {
        if segment.is_empty() {
            return None;
        }
        parts.push(segment.parse::<u64>().ok()?);
    }
    Some(parts)
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    let (Some(latest), Some(current)) = (parse_version(latest), parse_version(current)) else {
        return false;
    };
    let len = latest.len().max(current.len());
    for index in 0..len {
        let a = latest.get(index).copied().unwrap_or(0);
        let b = current.get(index).copied().unwrap_or(0);
        if a != b {
            return a > b;
        }
    }
    false
}

fn string_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

fn asset_candidates(release: &Value) -> Vec<AssetCandidate> {
    let mut out = Vec::new();
    let Some(assets) = release.get("assets").and_then(Value::as_array) else {
        return out;
    };
    for asset in assets {
        let name = string_field(asset, "name");
        let url = string_field(asset, "browser_download_url");
        if name.is_empty() || url.is_empty() {
            continue;
        }
        let size = asset.get("size").and_then(Value::as_u64);
        let digest = asset
            .get("digest")
            .and_then(Value::as_str)
            .and_then(|d| d.strip_prefix("sha256:"))
            .map(|d| d.trim().to_ascii_lowercase())
            .filter(|d| is_hex_sha256(d));
        out.push(AssetCandidate {
            name,
            url,
            size,
            digest,
        });
    }
    out
}

fn is_hex_sha256(text: &str) -> bool {
    text.len() == 64 && text.chars().all(|c| c.is_ascii_hexdigit())
}

/// Pick the best asset for the running platform.  Windows prefers an x64 MSI,
/// then any MSI, then the portable executable.
pub fn select_asset(assets: &[AssetCandidate], target_os: &str) -> Option<AssetCandidate> {
    if target_os != "windows" {
        return None;
    }
    let mut best: Option<(u32, &AssetCandidate)> = None;
    for asset in assets {
        let low = asset.name.to_ascii_lowercase();
        let score = if low.ends_with(".msi") && low.contains("x64") {
            100
        } else if low.ends_with(".msi") {
            80
        } else if low.ends_with(".exe") && low.contains("workbuddy-quest") {
            60
        } else if low.ends_with(".exe") {
            40
        } else {
            0
        };
        if score == 0 {
            continue;
        }
        if best.map(|(s, _)| score > s).unwrap_or(true) {
            best = Some((score, asset));
        }
    }
    best.map(|(_, asset)| asset.clone())
}

fn select_checksum_asset(assets: &[AssetCandidate], asset_name: &str) -> Option<AssetCandidate> {
    let wanted = format!("{asset_name}.sha256");
    assets
        .iter()
        .find(|a| {
            let low = a.name.to_ascii_lowercase();
            low == "sha256sums.txt"
                || low == "sha256sums"
                || low == wanted.to_ascii_lowercase()
                || low == format!("{}.sha256sum", asset_name.to_ascii_lowercase())
        })
        .cloned()
}

/// Parse the GitHub `/releases/latest` JSON body.
pub fn parse_release_json(data: &Value) -> Result<LatestRelease, String> {
    let tag = string_field(data, "tag_name");
    if tag.is_empty() {
        return Err("Release metadata has no tag_name.".to_string());
    }
    let version = tag.trim_start_matches(['v', 'V']).to_string();
    if parse_version(&version).is_none() {
        return Err(format!("Release tag '{tag}' is not a numeric version."));
    }
    let assets = asset_candidates(data);
    let asset = select_asset(&assets, std::env::consts::OS);
    let checksum_asset = asset
        .as_ref()
        .and_then(|selected| select_checksum_asset(&assets, &selected.name));
    let expected_sha256 = asset
        .as_ref()
        .and_then(|selected| selected.digest.clone())
        .or_else(|| checksum_asset.as_ref().and_then(|a| a.digest.clone()));
    Ok(LatestRelease {
        version,
        tag,
        name: string_field(data, "name"),
        notes: string_field(data, "body"),
        html_url: {
            let url = string_field(data, "html_url");
            if url.is_empty() {
                RELEASES_PAGE.to_string()
            } else {
                url
            }
        },
        asset_name: asset.as_ref().map(|a| a.name.clone()),
        asset_url: asset.as_ref().map(|a| a.url.clone()),
        checksum_url: checksum_asset.map(|a| a.url),
        expected_sha256,
        size: asset.and_then(|a| a.size),
    })
}

pub fn update_from_release(current_version: &str, release: LatestRelease) -> Option<UpdateInfo> {
    if !is_newer(&release.version, current_version) {
        return None;
    }
    Some(UpdateInfo {
        current_version: current_version.to_string(),
        latest_version: release.version,
        tag: release.tag,
        name: release.name,
        notes: release.notes,
        html_url: release.html_url,
        asset_name: release.asset_name,
        asset_url: release.asset_url,
        checksum_url: release.checksum_url,
        expected_sha256: release.expected_sha256,
        size: release.size,
    })
}

/// Parse a SHA256SUMS.txt document and return the digest for `asset_name`.
pub fn parse_sha256sums(text: &str, asset_name: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        if !is_hex_sha256(hash) {
            continue;
        }
        match parts.next() {
            Some(name) => {
                let name = name.trim_start_matches('*');
                let base = name
                    .rsplit(|c| c == '/' || c == '\\')
                    .next()
                    .unwrap_or(name);
                if base.eq_ignore_ascii_case(asset_name) {
                    return Some(hash.to_ascii_lowercase());
                }
            }
            None => {
                if asset_name.is_empty() {
                    return Some(hash.to_ascii_lowercase());
                }
            }
        }
    }
    None
}

pub fn file_sha256(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path)
        .map_err(|e| format!("Could not open downloaded update: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|e| format!("Could not read downloaded update: {e}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    let mut text = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(text, "{byte:02x}");
    }
    Ok(text)
}

pub fn verify_sha256(path: &Path, expected: &str) -> Result<(), String> {
    let actual = file_sha256(path)?;
    if actual.eq_ignore_ascii_case(expected.trim()) {
        Ok(())
    } else {
        Err(format!(
            "Update checksum mismatch (expected {}, got {}).",
            expected.trim(),
            actual
        ))
    }
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout(timeout)
        .user_agent(&format!("WorkBuddyQuest-Updater/{CURRENT_VERSION}"))
        .build()
}

fn release_from_tag(tag: &str) -> Result<LatestRelease, String> {
    let tag = tag.trim().trim_end_matches('/').to_string();
    if tag.is_empty() {
        return Err("Could not determine the latest release tag.".to_string());
    }
    let version = tag.trim_start_matches(['v', 'V']).to_string();
    if parse_version(&version).is_none() {
        return Err(format!("Latest release tag '{tag}' is not a numeric version."));
    }
    let asset_name = format!("WorkBuddyQuest-{version}-x64.msi");
    let asset_url = format!(
        "https://github.com/{GITHUB_REPO}/releases/download/{tag}/{asset_name}"
    );
    let checksum_url = format!(
        "https://github.com/{GITHUB_REPO}/releases/download/{tag}/SHA256SUMS.txt"
    );
    Ok(LatestRelease {
        version: version.clone(),
        tag: tag.clone(),
        name: format!("WorkBuddy Quest {version}"),
        notes: String::new(),
        html_url: format!("https://github.com/{GITHUB_REPO}/releases/tag/{tag}"),
        asset_name: Some(asset_name),
        asset_url: Some(asset_url),
        checksum_url: Some(checksum_url),
        expected_sha256: None,
        size: None,
    })
}

fn latest_from_redirect(agent: &ureq::Agent) -> Result<LatestRelease, String> {
    let url = format!("https://github.com/{GITHUB_REPO}/releases/latest");
    let resp = agent
        .get(&url)
        .call()
        .map_err(|e| format!("GitHub releases lookup failed: {e}"))?;
    let final_url = resp.get_url().to_string();
    let Some((_, tag)) = final_url.rsplit_once("/tag/") else {
        return Err("No published GitHub release was found.".to_string());
    };
    release_from_tag(tag)
}

/// Fetch the latest release metadata from GitHub.  Uses the API first and
/// falls back to the public `/releases/latest` redirect when the API is rate
/// limited or unavailable.
pub fn fetch_latest_release() -> Result<LatestRelease, String> {
    let agent = agent(Duration::from_secs(20));
    let api_url = format!("https://api.github.com/repos/{GITHUB_REPO}/releases/latest");
    let api_result = agent
        .get(&api_url)
        .set("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| format!("GitHub API request failed: {e}"))
        .and_then(|resp| {
            resp.into_json::<Value>()
                .map_err(|e| format!("GitHub release response was invalid: {e}"))
        })
        .and_then(|data| parse_release_json(&data));
    match api_result {
        Ok(release) => Ok(release),
        Err(api_error) => latest_from_redirect(&agent).map_err(|redirect_error| {
            format!("{api_error}; fallback failed: {redirect_error}")
        }),
    }
}

pub fn check_for_update(current_version: &str) -> Result<Option<UpdateInfo>, String> {
    let release = fetch_latest_release()?;
    Ok(update_from_release(current_version, release))
}

fn temp_update_dir() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("workbuddy-quest-update-{stamp}"));
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn download_asset(agent: &ureq::Agent, url: &str, dest: &Path) -> Result<u64, String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Could not create update folder: {e}"))?;
    }
    let resp = agent
        .get(url)
        .call()
        .map_err(|e| format!("Could not download update: {e}"))?;
    let mut reader = resp.into_reader();
    let mut file = fs::File::create(dest)
        .map_err(|e| format!("Could not create update file: {e}"))?;
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|e| format!("Update download interrupted: {e}"))?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])
            .map_err(|e| format!("Could not write update file: {e}"))?;
        total += read as u64;
    }
    file.flush()
        .map_err(|e| format!("Could not finish writing update file: {e}"))?;
    Ok(total)
}

/// Download the selected release asset into a fresh temp directory.
pub fn download_update(info: &UpdateInfo) -> Result<PathBuf, String> {
    let Some(url) = info.asset_url.as_deref() else {
        return Err("This release has no downloadable installer for this platform.".to_string());
    };
    let name = info
        .asset_name
        .as_deref()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or("workbuddy-quest-update.bin");
    let safe_name = name
        .rsplit(|c| c == '/' || c == '\\')
        .next()
        .unwrap_or("workbuddy-quest-update.bin");
    let dest = temp_update_dir().join(safe_name);
    let agent = agent(Duration::from_secs(600));
    let bytes = download_asset(&agent, url, &dest)?;
    if bytes == 0 {
        let _ = fs::remove_file(&dest);
        return Err("Downloaded update file is empty.".to_string());
    }
    if let Some(expected) = info.expected_sha256.as_deref().filter(|s| is_hex_sha256(s)) {
        verify_sha256(&dest, expected)?;
        return Ok(dest);
    }
    if let Some(checksum_url) = info.checksum_url.as_deref() {
        let text = agent
            .get(checksum_url)
            .call()
            .map_err(|e| format!("Could not fetch update checksum: {e}"))?
            .into_string()
            .map_err(|e| format!("Could not read update checksum: {e}"))?;
        if let Some(expected) = parse_sha256sums(&text, safe_name) {
            verify_sha256(&dest, &expected)?;
        } else {
            let _ = fs::remove_file(&dest);
            return Err(format!(
                "Checksum file did not contain a digest for {safe_name}."
            ));
        }
    }
    Ok(dest)
}

fn installed_exe_path() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    let path = PathBuf::from(local)
        .join("WorkBuddy Quest")
        .join("workbuddy-quest.exe");
    if path.is_file() {
        Some(path)
    } else {
        None
    }
}

fn cmd_quote(path: &Path) -> String {
    format!("\"{}\"", path.to_string_lossy().replace('"', ""))
}

/// Hand installation to a detached helper that waits for this process to exit,
/// then runs the MSI (or replaces the portable executable) and relaunches the
/// app.  The caller should exit right after this returns `Ok`.
pub fn install_update(info: &UpdateInfo, downloaded: &Path) -> Result<PathBuf, String> {
    #[cfg(not(windows))]
    {
        let _ = (info, downloaded);
        return Err("Automatic installation is only supported on Windows.".to_string());
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};

        let name = info
            .asset_name
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        let current_exe = std::env::current_exe()
            .map_err(|e| format!("Could not locate the running executable: {e}"))?;
        let pid = std::process::id();
        let work_dir = downloaded
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(temp_update_dir);
        let script_path = work_dir.join("apply-update.cmd");
        let mut script = String::new();
        script.push_str("@echo off\r\n");
        script.push_str("setlocal\r\n");
        script.push_str(":wait\r\n");
        script.push_str(&format!(
            "tasklist /FI \"PID eq {pid}\" /NH 2>nul | findstr /C:\" {pid} \" >nul\r\n"
        ));
        script.push_str("if not errorlevel 1 (\r\n");
        script.push_str("  ping -n 2 127.0.0.1 >nul\r\n");
        script.push_str("  goto wait\r\n");
        script.push_str(")\r\n");
        if name.ends_with(".msi") {
            script.push_str(&format!(
                "msiexec /i {} /qn /norestart\r\n",
                cmd_quote(downloaded)
            ));
            let target = installed_exe_path().unwrap_or_else(|| current_exe.clone());
            script.push_str(&format!(
                "if exist {} start \"\" {}\r\n",
                cmd_quote(&target),
                cmd_quote(&target)
            ));
            script.push_str(&format!("del /f /q {} >nul 2>nul\r\n", cmd_quote(downloaded)));
        } else if name.ends_with(".exe") {
            script.push_str("ping -n 2 127.0.0.1 >nul\r\n");
            script.push_str(&format!(
                "copy /Y {} {} >nul\r\n",
                cmd_quote(downloaded),
                cmd_quote(&current_exe)
            ));
            script.push_str(&format!(
                "start \"\" {}\r\n",
                cmd_quote(&installed_exe_path().unwrap_or_else(|| current_exe.clone()))
            ));
            script.push_str(&format!("del /f /q {} >nul 2>nul\r\n", cmd_quote(downloaded)));
        } else {
            return Err(format!(
                "Unsupported update asset '{}'. Expected an MSI or EXE.",
                info.asset_name.as_deref().unwrap_or("")
            ));
        }
        script.push_str("(goto) 2>nul & del \"%~f0\"\r\n");
        fs::write(&script_path, script)
            .map_err(|e| format!("Could not write update script: {e}"))?;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        Command::new("cmd")
            .arg("/C")
            .arg(&script_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
            .spawn()
            .map_err(|e| format!("Could not start update installer: {e}"))?;
        Ok(script_path)
    }
}

/// True when this build may replace itself automatically in the background.
/// Debug builds only report updates unless explicitly overridden.
pub fn auto_install_allowed() -> bool {
    if cfg!(not(debug_assertions)) {
        return true;
    }
    std::env::var("WORKBUDDY_QUEST_DEV_AUTO_UPDATE")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[test]
    fn version_comparison() {
        assert!(is_newer("1.0.1", "1.0.0"));
        assert!(is_newer("v1.2.0", "1.1.9"));
        assert!(is_newer("2.0", "1.9.9"));
        assert!(!is_newer("1.0.0", "1.0.0"));
        assert!(!is_newer("1.0.0", "1.0.1"));
        assert!(!is_newer("banana", "1.0.0"));
        assert_eq!(parse_version("v1.2.3"), Some(vec![1, 2, 3]));
        assert_eq!(parse_version("1.2.3-beta"), Some(vec![1, 2, 3]));
        assert_eq!(parse_version(""), None);
    }

    #[test]
    fn release_json_selects_msi_and_checksum() {
        let release = serde_json::json!({
            "tag_name": "v1.2.0",
            "name": "WorkBuddy Quest 1.2.0",
            "body": "Auto-update support",
            "html_url": "https://github.com/example/releases/tag/v1.2.0",
            "assets": [
                {"name": "workbuddy-quest.exe", "browser_download_url": "https://example/app.exe", "size": 100},
                {"name": "WorkBuddyQuest-1.2.0-x64.msi", "browser_download_url": "https://example/app.msi", "size": 200},
                {"name": "SHA256SUMS.txt", "browser_download_url": "https://example/SHA256SUMS.txt", "size": 80}
            ]
        });
        let parsed = parse_release_json(&release).unwrap();
        assert_eq!(parsed.version, "1.2.0");
        assert_eq!(parsed.tag, "v1.2.0");
        assert_eq!(parsed.asset_name.as_deref(), Some("WorkBuddyQuest-1.2.0-x64.msi"));
        assert_eq!(parsed.checksum_url.as_deref(), Some("https://example/SHA256SUMS.txt"));
        let info = update_from_release("1.0.0", parsed).unwrap();
        assert_eq!(info.latest_version, "1.2.0");
        assert_eq!(info.current_version, "1.0.0");
        assert!(update_from_release("1.2.0", release_from_tag("v1.2.0").unwrap()).is_none());
        assert!(update_from_release("1.2.1", release_from_tag("v1.2.0").unwrap()).is_none());
    }

    #[test]
    fn checksum_parsing_and_verification() {
        let tmp = TempDir::new("update_verify");
        let file = tmp.join("WorkBuddyQuest-1.0.1-x64.msi");
        fs::write(&file, b"hello update").unwrap();
        let digest = file_sha256(&file).unwrap();
        let sums = format!(
            "{}  WorkBuddyQuest-1.2.0-x64.msi\r\n{} *WorkBuddyQuest-1.0.1-x64.msi\r\n",
            "a".repeat(64),
            digest
        );
        assert_eq!(
            parse_sha256sums(&sums, "WorkBuddyQuest-1.0.1-x64.msi").as_deref(),
            Some(digest.as_str())
        );
        assert!(parse_sha256sums(&sums, "missing.msi").is_none());
        assert!(verify_sha256(&file, &digest).is_ok());
        assert!(verify_sha256(&file, &"0".repeat(64)).is_err());
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn update_settings_roundtrip() {
        let tmp = TempDir::new("update_settings");
        let path = tmp.join("update_config.json");
        let defaults = UpdateSettings::load_from(&path);
        assert!(defaults.auto_check);
        assert!(defaults.auto_install);
        let custom = UpdateSettings {
            auto_check: false,
            auto_install: false,
        };
        custom.save_to(&path);
        assert_eq!(UpdateSettings::load_from(&path), custom);
    }

    #[test]
    fn asset_selection_fallback_and_non_windows() {
        let assets = vec![
            AssetCandidate {
                name: "workbuddy-quest.exe".to_string(),
                url: "https://example/a.exe".to_string(),
                size: Some(10),
                digest: None,
            },
            AssetCandidate {
                name: "WorkBuddyQuest-1.1.0-x64.msi".to_string(),
                url: "https://example/a.msi".to_string(),
                size: Some(20),
                digest: None,
            },
        ];
        assert_eq!("WorkBuddyQuest-1.1.0-x64.msi", select_asset(&assets, "windows").unwrap().name);
        assert!(select_asset(&assets, "linux").is_none());
    }

    #[test]
    fn update_rejects_invalid_tag() {
        // Sanity: update errors must stay English and actionable.
        let release = release_from_tag("not-a-version");
        assert!(release.is_err());
        let msg = release.err().unwrap();
        assert!(msg.is_ascii());
    }
}
