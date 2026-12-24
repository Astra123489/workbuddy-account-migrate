//! Process detection/termination, detached client launch and deep links.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub const PROC_KEYWORDS: [&str; 2] = ["workbuddy", "codebuddy"];
pub const DEFAULT_DEBUG_PORT: u16 = 9333;

/// Build a command that never opens a console window on Windows.
///
/// Every helper process (PowerShell, tasklist, taskkill, reg) is spawned with
/// `CREATE_NO_WINDOW` so background probes and restarts never flash console or
/// PowerShell windows on screen.
pub fn hidden_command(program: &str) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut cmd = Command::new(program);
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }
    #[cfg(not(windows))]
    {
        Command::new(program)
    }
}

/// Executables from this project also contain "workbuddy" in their names.
/// They are not the WorkBuddy client, so detection/kill/discovery must never
/// match them (otherwise restarting the client closes WorkBuddy Quest itself).
const COMPANION_EXE_MARKERS: [&str; 4] = [
    "workbuddyquest",
    "workbuddyaccount",
    "workbuddyrouter",
    "workbuddyrotate",
];

fn exe_basename(name: &str) -> &str {
    let trimmed = name.trim();
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
}

fn normalize_exe_name(name: &str) -> String {
    exe_basename(name)
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

/// True for a companion tool from this project (for example `workbuddy-quest.exe`).
pub fn is_companion_process_name(name: &str) -> bool {
    let normalized = normalize_exe_name(name);
    if normalized.is_empty() {
        return false;
    }
    COMPANION_EXE_MARKERS.iter().any(|m| normalized.contains(m))
}

fn own_exe_file_name_lower() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
        })
        .unwrap_or_default()
}

/// True only for a real WorkBuddy / CodeBuddy client process name.
pub fn is_client_process_name(name: &str) -> bool {
    let base = exe_basename(name).to_ascii_lowercase();
    if base.is_empty() || is_companion_process_name(&base) {
        return false;
    }
    let own_name = own_exe_file_name_lower();
    if !own_name.is_empty() && base == own_name {
        return false;
    }
    PROC_KEYWORDS.iter().any(|k| base.contains(k))
}

/// True when `path` is a launchable WorkBuddy client executable/bundle.
pub fn is_client_executable_path(path: &Path) -> bool {
    let Some(file_name) = path.file_name() else {
        return false;
    };
    let name = file_name.to_string_lossy();
    if !is_client_process_name(&name) {
        return false;
    }
    let is_app_bundle = path
        .extension()
        .map(|e| e.eq_ignore_ascii_case("app"))
        .unwrap_or(false);
    if path.is_dir() && !is_app_bundle {
        return false;
    }
    if let Ok(current) = std::env::current_exe() {
        if let (Ok(a), Ok(b)) = (fs::canonicalize(path), fs::canonicalize(&current)) {
            if a == b {
                return false;
            }
        }
    }
    true
}

#[allow(dead_code)] // Used on non-Windows hosts and in cross-platform tests.
fn executable_token(command_line: &str) -> &str {
    let trimmed = command_line.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return &rest[..end];
        }
    }
    trimmed.split_whitespace().next().unwrap_or("")
}

#[allow(dead_code)] // Used on non-Windows hosts and in cross-platform tests.
fn ps_line_is_client(comm: &str, args: &str) -> bool {
    if is_client_process_name(comm) {
        return true;
    }
    let token = executable_token(args);
    if token.is_empty() {
        return false;
    }
    let low = token.replace('\\', "/").to_ascii_lowercase();
    let base = exe_basename(&low);
    if is_companion_process_name(base) {
        return false;
    }
    // Electron bundles can run with a generic executable basename while the
    // path still identifies the WorkBuddy client.
    PROC_KEYWORDS.iter().any(|k| low.contains(k))
}

#[derive(Debug, Clone)]
pub struct ProcessInfo {
    pub name: String,
    pub pid: u32,
}

#[cfg(windows)]
fn win_process_snapshot() -> Vec<(String, u32)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let mut found = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap.is_null() || snap == INVALID_HANDLE_VALUE {
            return found;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut entry);
        while ok != 0 {
            let len = entry
                .szExeFile
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            found.push((name, entry.th32ProcessID));
            ok = Process32NextW(snap, &mut entry);
        }
        CloseHandle(snap);
    }
    found
}

#[cfg(windows)]
fn win_terminate_pids(pids: &[u32], wait_total_sec: f64) -> Vec<u32> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_TERMINATE,
    };
    const PROCESS_TERMINATE_U32: u32 = PROCESS_TERMINATE;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const SYNCHRONIZE_U32: u32 = SYNCHRONIZE;

    let mut failures = Vec::new();
    let mut handles: Vec<(u32, windows_sys::Win32::Foundation::HANDLE)> = Vec::new();
    for &pid in pids {
        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE_U32 | SYNCHRONIZE_U32, 0, pid);
            if handle.is_null() {
                failures.push(pid);
                continue;
            }
            if TerminateProcess(handle, 1) == 0 {
                failures.push(pid);
                CloseHandle(handle);
                continue;
            }
            handles.push((pid, handle));
        }
    }
    let deadline = Instant::now() + Duration::from_secs_f64(wait_total_sec.max(0.0));
    for (_pid, handle) in handles {
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(u32::MAX as u128) as u32;
        unsafe {
            WaitForSingleObject(handle, remaining);
            CloseHandle(handle);
        }
    }
    failures
}

/// Find running WorkBuddy processes. Returns `(processes, trustworthy)`.
pub fn find_running_workbuddy_processes() -> (Vec<ProcessInfo>, bool) {
    #[cfg(windows)]
    {
        match std::panic::catch_unwind(|| win_process_snapshot()) {
            Ok(list) => {
                let own_pid = std::process::id();
                let found = list
                    .into_iter()
                    .filter(|(name, pid)| {
                        *pid != own_pid && is_client_process_name(name)
                    })
                    .map(|(name, pid)| ProcessInfo { name, pid })
                    .collect();
                return (found, true);
            }
            Err(_) => {}
        }
    }
    // Fallback for unusual Windows setups and non-Windows hosts.
    #[cfg(windows)]
    {
        if let Ok(output) = hidden_command("tasklist")
            .args(["/FO", "CSV", "/NH"])
            .output()
        {
            let text = String::from_utf8_lossy(&output.stdout);
            let own_pid = std::process::id();
            let mut found = Vec::new();
            for line in text.lines() {
                let cols: Vec<&str> = line.split(',').collect();
                if cols.len() >= 2 {
                    let name = cols[0].trim_matches('"').to_string();
                    let pid_text = cols[1].trim_matches('"');
                    if let Ok(pid) = pid_text.parse::<u32>() {
                        if pid != own_pid && is_client_process_name(&name) {
                            found.push(ProcessInfo { name, pid });
                        }
                    }
                }
            }
            return (found, true);
        }
        return (Vec::new(), false);
    }
    #[cfg(not(windows))]
    {
        if let Ok(output) = Command::new("ps").args(["-eo", "pid,comm,args"]).output() {
            let text = String::from_utf8_lossy(&output.stdout);
            let own_pid = std::process::id();
            let mut found = Vec::new();
            for line in text.lines() {
                let mut parts = line.trim().splitn(3, char::is_whitespace);
                let pid = parts.next().unwrap_or("");
                let comm = parts.next().unwrap_or("");
                let args = parts.next().unwrap_or(comm);
                if let Ok(pid) = pid.parse::<u32>() {
                    if pid == own_pid {
                        continue;
                    }
                    if ps_line_is_client(comm, args) {
                        let name = Path::new(comm)
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_else(|| comm.to_string());
                        found.push(ProcessInfo { name, pid });
                    }
                }
            }
            return (found, true);
        }
        (Vec::new(), false)
    }
}

pub fn is_workbuddy_running() -> bool {
    !find_running_workbuddy_processes().0.is_empty()
}

/// Terminate running WorkBuddy processes safely.
pub fn kill_workbuddy_processes() -> (usize, String) {
    let (procs, _) = find_running_workbuddy_processes();
    let own_pid = std::process::id();
    let pids: Vec<u32> = procs
        .into_iter()
        .filter(|p| p.pid != own_pid && !is_companion_process_name(&p.name))
        .map(|p| p.pid)
        .collect();
    if pids.is_empty() {
        return (0, "No running WorkBuddy processes detected.".to_string());
    }
    let mut errors: Vec<String> = Vec::new();

    #[cfg(windows)]
    let killed = {
        let failures = win_terminate_pids(&pids, 1.5);
        let mut killed = pids.len().saturating_sub(failures.len());
        for pid in failures {
            match hidden_command("taskkill")
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .output()
            {
                Ok(out) if out.status.success() => killed += 1,
                Ok(out) => errors.push(format!("PID {pid}: taskkill exited {}", out.status.code().unwrap_or(-1))),
                Err(e) => errors.push(format!("PID {pid}: {e}")),
            }
        }
        killed
    };
    #[cfg(not(windows))]
    let killed = {
        let mut killed = 0usize;
        for pid in &pids {
            match Command::new("kill").args(["-15", &pid.to_string()]).output() {
                Ok(_) => killed += 1,
                Err(e) => errors.push(format!("PID {pid}: {e}")),
            }
        }
        killed
    };

    if errors.is_empty() {
        (
            killed,
            format!("Successfully terminated {killed} WorkBuddy process(es)."),
        )
    } else {
        (
            killed,
            format!(
                "Terminated {killed} process(es), with some errors: {}",
                errors.join("; ")
            ),
        )
    }
}

// ---------------------------------------------------------------------------
// Executable discovery and launch
// ---------------------------------------------------------------------------

fn cached_exe() -> String {
    let path = crate::paths::exe_cache_file();
    if let Ok(text) = fs::read_to_string(&path) {
        let text = text.trim().to_string();
        if !text.is_empty()
            && Path::new(&text).exists()
            && is_client_executable_path(Path::new(&text))
        {
            return text;
        }
    }
    String::new()
}

fn save_cached_exe(path: &str) {
    if !path.is_empty()
        && Path::new(path).exists()
        && is_client_executable_path(Path::new(path))
    {
        let resolved = fs::canonicalize(path)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| path.to_string());
        let _ = fs::write(crate::paths::exe_cache_file(), resolved);
    }
}

pub fn find_workbuddy_executable() -> String {
    // 1. Running process path (Windows PowerShell).
    #[cfg(windows)]
    {
        if let Ok(out) = hidden_command("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "(Get-Process -ErrorAction SilentlyContinue | Where-Object { ($_.ProcessName -like '*workbuddy*' -or $_.ProcessName -like '*codebuddy*') -and $_.Path } | ForEach-Object { $_.Path })",
            ])
            .output()
        {
            let stdout = String::from_utf8_lossy(&out.stdout);
            for line in stdout.lines() {
                let p = line.trim();
                if !p.is_empty()
                    && Path::new(p).exists()
                    && is_client_executable_path(Path::new(p))
                {
                    save_cached_exe(p);
                    return p.to_string();
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = Command::new("pgrep").args(["-fl", "WorkBuddy"]).output() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                if let Some((_, rest)) = line.split_once(char::is_whitespace) {
                    let p = executable_token(rest);
                    if rest.contains("/Applications")
                        && Path::new(p).exists()
                        && is_client_executable_path(Path::new(p))
                    {
                        save_cached_exe(p);
                        return p.to_string();
                    }
                }
            }
        }
    }

    // 2. Cached path.
    let cached = cached_exe();
    if !cached.is_empty() {
        return cached;
    }

    // 3. Standard install locations.
    let mut candidates: Vec<String> = Vec::new();
    #[cfg(windows)]
    {
        let env_path = |key: &str| std::env::var(key).ok().filter(|v| !v.is_empty());
        candidates.push(r"G:\Code\WorkBuddyAI\WorkBuddyAI.exe".to_string());
        if let Some(local) = env_path("LOCALAPPDATA") {
            candidates.push(format!(r"{local}\Programs\WorkBuddyAI\WorkBuddyAI.exe"));
            candidates.push(format!(r"{local}\Programs\WorkBuddy\WorkBuddy.exe"));
        }
        if let Some(pf) = env_path("PROGRAMFILES") {
            candidates.push(format!(r"{pf}\WorkBuddyAI\WorkBuddyAI.exe"));
            candidates.push(format!(r"{pf}\WorkBuddy\WorkBuddy.exe"));
        }
        if let Some(pf86) = env_path("ProgramFiles(x86)") {
            candidates.push(format!(r"{pf86}\WorkBuddyAI\WorkBuddyAI.exe"));
            candidates.push(format!(r"{pf86}\WorkBuddy\WorkBuddy.exe"));
        }
    }
    #[cfg(target_os = "macos")]
    {
        for c in [
            "/Applications/WorkBuddyAI.app/Contents/MacOS/WorkBuddyAI",
            "/Applications/WorkBuddy.app/Contents/MacOS/WorkBuddy",
            "/Applications/WorkBuddyAI.app",
            "/Applications/WorkBuddy.app",
        ] {
            candidates.push(c.to_string());
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for c in ["/usr/bin/workbuddy", "/usr/local/bin/workbuddy", "/opt/workbuddy/workbuddy"] {
            candidates.push(c.to_string());
        }
    }
    for c in candidates {
        if !c.is_empty()
            && Path::new(&c).exists()
            && is_client_executable_path(Path::new(&c))
        {
            save_cached_exe(&c);
            return c;
        }
    }
    String::new()
}

/// Launch WorkBuddy detached from this process.
pub fn launch_workbuddy(
    exe_path: &str,
    args: &[String],
    env: &[(String, String)],
) -> (bool, String) {
    let target = if exe_path.trim().is_empty() {
        find_workbuddy_executable()
    } else {
        exe_path.trim().to_string()
    };
    if target.is_empty() || !Path::new(&target).exists() {
        return (
            false,
            "Could not find WorkBuddy executable automatically.".to_string(),
        );
    }
    if !is_client_executable_path(Path::new(&target)) {
        return (
            false,
            "Refusing to launch WorkBuddy Quest as the WorkBuddy client.".to_string(),
        );
    }
    let name = Path::new(&target)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| target.clone());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

        let build = |flags: u32| -> std::io::Result<std::process::Child> {
            let mut cmd = Command::new(&target);
            cmd.args(args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            for (k, v) in env {
                cmd.env(k, v);
            }
            cmd.creation_flags(flags);
            cmd.spawn()
        };
        let base = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
        let mut ok = build(base | CREATE_BREAKAWAY_FROM_JOB).is_ok();
        if !ok && args.is_empty() {
            // The calling process may live in a kill-on-close job object (for
            // example when started from a terminal or WorkBuddy's own job).
            // Ask the desktop shell to start the client so it lands outside
            // that job instead of being killed together with the caller.
            let mut cmd = Command::new("explorer.exe");
            cmd.arg(&target);
            ok = cmd.spawn().is_ok();
        }
        if !ok {
            ok = build(base).is_ok();
        }
        if !ok && args.is_empty() {
            let mut cmd = Command::new("explorer.exe");
            cmd.arg(&target);
            ok = cmd.spawn().is_ok();
        }
        if !ok {
            return (false, "Failed to launch WorkBuddy detached from this terminal.".to_string());
        }
        save_cached_exe(&target);
        return (true, format!("Launched WorkBuddy ({name})"));
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new(&target);
        cmd.args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        for (k, v) in env {
            cmd.env(k, v);
        }
        match cmd.spawn() {
            Ok(_) => {
                save_cached_exe(&target);
                (true, format!("Launched WorkBuddy ({name})"))
            }
            Err(e) => (false, format!("Failed to launch WorkBuddy: {e}")),
        }
    }
}

/// Build the detached relaunch script used by `restart_workbuddy`.
///
/// The script waits a few seconds for the old client processes to release
/// their single-instance lock and SQLite WAL handles, then starts the client
/// and deletes itself.
#[cfg(windows)]
fn restart_script(target: &str, delay_secs: u32) -> String {
    let safe = target.replace('"', "");
    let parent = Path::new(&safe)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cd_line = if parent.is_empty() {
        String::new()
    } else {
        format!("cd /d \"{parent}\"\r\n")
    };
    let pings = delay_secs.max(1) + 1; // `ping -n N` waits N-1 seconds
    format!(
        "@echo off\r\nsetlocal\r\nping -n {pings} 127.0.0.1 >nul\r\n{cd_line}if exist \"{safe}\" start \"\" \"{safe}\"\r\n(goto) 2>nul & del \"%~f0\"\r\n"
    )
}

/// Start the relaunch helper detached from this process (and its job object).
///
/// Spawning the helper *before* killing the client guarantees the client is
/// relaunched even if this process is terminated as a side effect of closing
/// WorkBuddy (for example when Quest itself was launched inside WorkBuddy's
/// kill-on-close job object).
#[cfg(windows)]
fn spawn_restart_helper(target: &str, delay_secs: u32) -> bool {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let script_path = std::env::temp_dir().join(format!(
        "workbuddy-quest-restart-{}.cmd",
        std::process::id()
    ));
    if fs::write(&script_path, restart_script(target, delay_secs)).is_err() {
        return false;
    }
    let spawn_with = |flags: u32| -> bool {
        Command::new("cmd")
            .arg("/C")
            .arg(&script_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(flags)
            .spawn()
            .is_ok()
    };
    if spawn_with(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB) {
        return true;
    }
    if spawn_with(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP) {
        return true;
    }
    // Last resort: let the desktop shell start the script outside our job.
    Command::new("explorer.exe")
        .arg(&script_path)
        .spawn()
        .is_ok()
}

/// Terminate running WorkBuddy processes and start a fresh instance.
pub fn restart_workbuddy(exe_path: &str) -> (bool, String) {
    let mut target = exe_path.to_string();
    if !target.is_empty()
        && (!Path::new(&target).exists() || !is_client_executable_path(Path::new(&target)))
    {
        return (
            false,
            "Refusing to use WorkBuddy Quest as the WorkBuddy client.".to_string(),
        );
    }
    if target.is_empty() {
        target = find_workbuddy_executable();
    }
    if target.is_empty() || !Path::new(&target).exists() {
        // Never close the client when we cannot start it again.
        return (
            false,
            "Could not find the WorkBuddy executable to restart automatically. Please launch WorkBuddy manually.".to_string(),
        );
    }
    #[cfg(windows)]
    {
        if spawn_restart_helper(&target, 3) {
            let (_killed, kill_msg) = kill_workbuddy_processes();
            let name = Path::new(&target)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| target.clone());
            return (
                true,
                format!("{kill_msg}\nRestarting WorkBuddy ({name}) in a moment..."),
            );
        }
    }
    let (_killed, kill_msg) = kill_workbuddy_processes();
    std::thread::sleep(Duration::from_millis(1200));
    let (ok, launch_msg) = launch_workbuddy(&target, &[], &[]);
    if ok {
        (true, format!("{kill_msg}\n{launch_msg}"))
    } else {
        (false, format!("{kill_msg}\n{launch_msg}"))
    }
}

// ---------------------------------------------------------------------------
// Deep links
// ---------------------------------------------------------------------------

pub fn scheme_for_edition(edition: &str) -> &'static str {
    match edition.trim().to_ascii_lowercase().as_str() {
        "intl" | "international" | "workbuddy-ai" => "workbuddy-ai",
        "domestic" | "cn" | "workbuddy" => "workbuddy",
        _ => "",
    }
}

#[cfg(windows)]
fn windows_scheme_registered(scheme: &str) -> bool {
    for root in ["HKCU", "HKLM"] {
        let key = format!(r"Software\Classes\{scheme}");
        if let Ok(out) = hidden_command("reg").args(["query", &key]).output() {
            if out.status.success() {
                return true;
            }
        }
        let cmd_key = format!(r"Software\Classes\{scheme}\shell\open\command");
        if let Ok(out) = hidden_command("reg").args(["query", &cmd_key]).output() {
            if out.status.success() {
                return true;
            }
        }
        let _ = root;
    }
    false
}

/// Return the deep link scheme accepted by the installed client.
pub fn deep_link_scheme(edition: &str) -> String {
    if let Ok(over) = std::env::var("WORKBUDDY_DEEPLINK_SCHEME") {
        let trimmed = over.trim().trim_matches(':').trim_matches('/').to_ascii_lowercase();
        if !trimmed.is_empty() {
            return trimmed;
        }
    }
    let preferred = scheme_for_edition(edition);
    let mut candidates: Vec<&str> = Vec::new();
    for scheme in [preferred, "workbuddy-ai", "workbuddy"] {
        if !scheme.is_empty() && !candidates.contains(&scheme) {
            candidates.push(scheme);
        }
    }
    #[cfg(windows)]
    {
        for scheme in &candidates {
            if windows_scheme_registered(scheme) {
                return (*scheme).to_string();
            }
        }
    }
    if preferred.is_empty() {
        "workbuddy".to_string()
    } else {
        preferred.to_string()
    }
}

/// Percent-encode a session id for a deep link path segment.
fn encode_component(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        let c = b as char;
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
            out.push(c);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// Return the client deep link that opens one conversation.
pub fn chat_deep_link(session_id: &str, edition: &str) -> String {
    let scheme = deep_link_scheme(edition);
    format!("{scheme}://chat/{}", encode_component(session_id))
}

/// Environment variables that enable the debugging endpoint.
pub fn debug_env(port: u16) -> Vec<(String, String)> {
    vec![(
        "WORKBUDDY_REMOTE_DEBUGGING_PORT".to_string(),
        port.to_string(),
    )]
}

/// Path of the cached executable file (for tests).
pub fn exe_cache_path() -> PathBuf {
    crate::paths::exe_cache_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_process_names_exclude_companion_tools() {
        for name in [
            "WorkBuddyAI-app.exe",
            "WorkBuddyAI.exe",
            "WorkBuddy.exe",
            "CodeBuddy.exe",
            "CodeBuddy Helper.exe",
        ] {
            assert!(is_client_process_name(name), "{name} should match the client");
        }
        for name in [
            "workbuddy-quest.exe",
            "WorkBuddyQuest.exe",
            "workbuddy_quest.exe",
            "WORKBUDDY-QUEST.EXE",
            "workbuddy-account-migrate.exe",
            "python.exe",
            "notepad.exe",
        ] {
            assert!(!is_client_process_name(name), "{name} must not match the client");
        }
    }

    #[test]
    fn client_executable_paths_exclude_companion_binaries() {
        let dir = crate::testutil::TempDir::new("process_paths");
        let client = dir.join("WorkBuddyAI-app.exe");
        let quest = dir.join("workbuddy-quest.exe");
        fs::write(&client, b"").unwrap();
        fs::write(&quest, b"").unwrap();
        assert!(is_client_executable_path(&client));
        assert!(!is_client_executable_path(&quest));
        if let Ok(me) = std::env::current_exe() {
            assert!(!is_client_executable_path(&me));
        }
    }

    #[test]
    fn posix_command_matching_uses_the_executable_token() {
        assert!(ps_line_is_client(
            "WorkBuddyAI",
            "/Applications/WorkBuddyAI.app/Contents/MacOS/WorkBuddyAI --type=renderer"
        ));
        assert!(ps_line_is_client(
            "Electron",
            "/Applications/WorkBuddyAI.app/Contents/MacOS/Electron --type=renderer"
        ));
        assert!(!ps_line_is_client(
            "workbuddy-quest",
            "/home/user/workbuddy-quest --switch user@example.com"
        ));
        assert!(!ps_line_is_client(
            "python3",
            "python3 gui.py --project /home/user/workbuddy account rotate"
        ));
    }

    #[cfg(windows)]
    #[test]
    fn restart_script_waits_then_starts_the_client_and_cleans_up() {
        let script = restart_script(r#"C:\Program Files\WorkBuddy\WorkBuddy AI.exe"#, 3);
        assert!(script.contains("ping -n 4 127.0.0.1 >nul"), "{script}");
        assert!(
            script.contains(r#"if exist "C:\Program Files\WorkBuddy\WorkBuddy AI.exe" start "" "C:\Program Files\WorkBuddy\WorkBuddy AI.exe""#),
            "{script}"
        );
        assert!(script.contains(r#"del "%~f0""#), "{script}");
        // Embedded quotes cannot break out of the generated script.
        let sanitized = restart_script(r#"C:\bad"path\x.exe"#, 2);
        assert!(!sanitized.contains(r#""C:\bad"path\x.exe""#), "{sanitized}");
        assert!(sanitized.contains(r#"C:\badpath\x.exe"#), "{sanitized}");
    }
}
