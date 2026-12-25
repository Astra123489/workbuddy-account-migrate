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

/// One process in a Toolhelp snapshot: executable name, PID and parent PID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcNode {
    pub name: String,
    pub pid: u32,
    pub ppid: u32,
}

/// Environment marker set on the relaunched instance so it does not relocate
/// itself again.
pub const DETACHED_ENV: &str = "WORKBUDDY_QUEST_DETACHED";

/// Walk the parent chain of `own_pid` and return the PID of the nearest
/// WorkBuddy client ancestor, if any.  When Quest was started from inside
/// WorkBuddy (its terminal, a tool process, a chat link...), switching accounts
/// kills WorkBuddy and WorkBuddy's kill-on-close job object / tree kill would
/// take Quest down with it — unless Quest first moves itself out of that tree.
pub fn workbuddy_ancestor_pid(tree: &[ProcNode], own_pid: u32) -> Option<u32> {
    let mut cur = own_pid;
    for _ in 0..64 {
        let node = tree.iter().find(|n| n.pid == cur)?;
        if cur != own_pid && is_client_process_name(&node.name) {
            return Some(node.pid);
        }
        if node.ppid == 0 || node.ppid == node.pid || node.ppid == cur {
            return None;
        }
        cur = node.ppid;
    }
    None
}

/// PIDs of every ancestor of `own_pid` (parents, grandparents, ...).
pub fn ancestor_pids(tree: &[ProcNode], own_pid: u32) -> Vec<u32> {
    let mut out = Vec::new();
    let mut cur = own_pid;
    for _ in 0..64 {
        let Some(node) = tree.iter().find(|n| n.pid == cur) else {
            break;
        };
        if node.ppid == 0 || node.ppid == node.pid || node.ppid == cur || out.contains(&node.ppid) {
            break;
        }
        out.push(node.ppid);
        cur = node.ppid;
    }
    out
}

/// `taskkill` arguments for one PID.  A tree kill (`/T`) is skipped when the
/// target is one of our own ancestors: killing the tree of a parent would
/// terminate this process as well.
pub fn taskkill_args(pid: u32, tree: bool) -> Vec<String> {
    let mut args = vec!["/F".to_string()];
    if tree {
        args.push("/T".to_string());
    }
    args.push("/PID".to_string());
    args.push(pid.to_string());
    args
}

/// True when the GUI should relaunch itself outside WorkBuddy's process tree.
/// Returns the WorkBuddy ancestor PID when relocation is needed.
pub fn relocation_target(tree: &[ProcNode], own_pid: u32, already_detached: bool) -> Option<u32> {
    if already_detached {
        return None;
    }
    workbuddy_ancestor_pid(tree, own_pid)
}

/// Decide whether this instance must relaunch itself detached: either a
/// WorkBuddy client is one of its ancestors (tree kill / job of that client),
/// or it lives in a kill-on-close job object (the kind WorkBuddy's runtime
/// creates for its child processes, so killing WorkBuddy kills every member
/// even when the parent chain has already been broken).
pub fn should_relocate(
    already_detached: bool,
    workbuddy_ancestor: Option<u32>,
    in_kill_on_close_job: bool,
) -> bool {
    !already_detached && (workbuddy_ancestor.is_some() || in_kill_on_close_job)
}

/// True when this process is assigned to a job object that terminates its
/// members when the job closes (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`).
#[cfg(windows)]
fn in_kill_on_close_job() -> bool {
    use windows_sys::Win32::System::JobObjects::{
        IsProcessInJob, JobObjectExtendedLimitInformation, QueryInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let mut in_job: i32 = 0;
        if IsProcessInJob(GetCurrentProcess(), std::ptr::null_mut(), &mut in_job) == 0
            || in_job == 0
        {
            return false;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        let mut ret: u32 = 0;
        let ok = QueryInformationJobObject(
            std::ptr::null_mut(),
            JobObjectExtendedLimitInformation,
            &mut info as *mut _ as *mut std::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            &mut ret,
        );
        ok != 0 && (info.BasicLimitInformation.LimitFlags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE) != 0
    }
}

#[cfg(not(windows))]
fn in_kill_on_close_job() -> bool {
    false
}

/// True when this process is assigned to a kill-on-close job object (for
/// example because Quest was started from inside WorkBuddy or its terminal).
/// Such a process is terminated when the job closes, even if Quest itself is
/// not the one being switched.
pub fn running_in_kill_on_close_job() -> bool {
    in_kill_on_close_job()
}

#[cfg(windows)]
fn win_process_tree_snapshot() -> Vec<ProcNode> {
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
            found.push(ProcNode {
                name: String::from_utf16_lossy(&entry.szExeFile[..len]),
                pid: entry.th32ProcessID,
                ppid: entry.th32ParentProcessID,
            });
            ok = Process32NextW(snap, &mut entry);
        }
        CloseHandle(snap);
    }
    found
}

#[cfg(not(windows))]
fn win_process_tree_snapshot() -> Vec<ProcNode> {
    Vec::new()
}

/// Environment marker set on a relaunched instance that should restart the
/// client with the automation port as soon as it is up.
pub const PENDING_RESTART_ENV: &str = "WORKBUDDY_QUEST_PENDING_RESTART";

/// How many times a Quest instance may relaunch itself detached before it
/// gives up (guards against loops when the outer job forbids breakaway).
const RELOCATE_ATTEMPTS_ENV: &str = "WORKBUDDY_QUEST_RELOCATE_ATTEMPTS";
const MAX_RELOCATE_ATTEMPTS: u32 = 2;

fn env_u32(name: &str) -> u32 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0)
}

/// True when the detached relaunch budget for this process is not spent yet.
pub fn detach_attempt_allowed(attempts: u32) -> bool {
    attempts < MAX_RELOCATE_ATTEMPTS
}

/// True when killing WorkBuddy would also terminate this process: Quest lives
/// in WorkBuddy's kill-on-close job object or below it in the process tree.
/// Restarting the client in-place would then close Quest before it can launch
/// the client again, so the work has to be handed to a detached copy.
pub fn shares_workbuddy_job() -> bool {
    #[cfg(windows)]
    {
        if in_kill_on_close_job() {
            return true;
        }
        let tree = win_process_tree_snapshot();
        workbuddy_ancestor_pid(&tree, std::process::id()).is_some()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// True when this instance was started by a detached relaunch that asked it to
/// restart the client with automation.
pub fn pending_restart_requested() -> bool {
    std::env::var_os(PENDING_RESTART_ENV).is_some()
}

/// Script that waits for this instance to exit, then starts the executable
/// again with the detached marker set, and deletes itself.
#[cfg(windows)]
fn relocation_script_with_env(
    exe: &str,
    args: &[String],
    delay_secs: u32,
    env: &[(&str, &str)],
) -> String {
    let safe = exe.replace('"', "");
    let mut arg_line = String::new();
    for a in args {
        arg_line.push_str(&format!(" \"{}\"", a.replace('"', "")));
    }
    let mut env_lines = String::new();
    for (k, v) in env {
        env_lines.push_str(&format!("set \"{k}={v}\"\r\n"));
    }
    let pings = delay_secs.max(1) + 1; // `ping -n N` waits N-1 seconds
    format!(
        "@echo off\r\nsetlocal\r\nping -n {pings} 127.0.0.1 >nul\r\nset \"{DETACHED_ENV}=1\"\r\n{env_lines}start \"\" \"{safe}\"{arg_line}\r\n(goto) 2>nul & del \"%~f0\"\r\n"
    )
}

#[cfg(windows)]
fn relocation_script(exe: &str, args: &[String], delay_secs: u32) -> String {
    relocation_script_with_env(exe, args, delay_secs, &[])
}

/// Start a helper script outside this process's job object so it survives when
/// the job (or WorkBuddy) closes.
#[cfg(windows)]
fn spawn_detached_script(script_path: &Path) -> bool {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let spawn_with = |flags: u32| -> bool {
        Command::new("cmd")
            .arg("/C")
            .arg(script_path)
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
    // The job object did not allow breakaway: let the desktop shell start the
    // script outside our job.
    Command::new("explorer.exe")
        .arg(script_path)
        .spawn()
        .is_ok()
}

/// If Quest was launched from inside WorkBuddy's process tree, start a fresh
/// instance outside it (detached from WorkBuddy's job object) and return true
/// so the in-tree instance can exit.  The new instance carries
/// [`DETACHED_ENV`] and therefore will not relocate again.
///
/// This is what keeps Quest alive when an account switch kills WorkBuddy.
#[cfg(windows)]
pub fn relocate_out_of_workbuddy_tree() -> bool {
    if std::env::var_os(DETACHED_ENV).is_some() {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let tree = win_process_tree_snapshot();
    let own_pid = std::process::id();
    let ancestor = workbuddy_ancestor_pid(&tree, own_pid);
    if !should_relocate(false, ancestor, in_kill_on_close_job()) {
        return false;
    }
    let exe_str = exe.to_string_lossy().into_owned();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let script_path = std::env::temp_dir().join(format!(
        "workbuddy-quest-relaunch-{own_pid}.cmd"
    ));
    if fs::write(&script_path, relocation_script(&exe_str, &args, 2)).is_err() {
        return false;
    }
    spawn_detached_script(&script_path)
}

#[cfg(not(windows))]
pub fn relocate_out_of_workbuddy_tree() -> bool {
    false
}

/// Start a detached copy of Quest that restarts the client with the automation
/// debug port on startup (used when this instance shares WorkBuddy's job).
/// Returns true when the helper was started; the caller should then exit.
#[cfg(windows)]
pub fn relaunch_detached_for_client_restart() -> bool {
    let attempts = env_u32(RELOCATE_ATTEMPTS_ENV);
    if !detach_attempt_allowed(attempts) {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe_str = exe.to_string_lossy().into_owned();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let next = (attempts + 1).to_string();
    let script_path = std::env::temp_dir().join(format!(
        "workbuddy-quest-detach-{}.cmd",
        std::process::id()
    ));
    let script = relocation_script_with_env(
        &exe_str,
        &args,
        1,
        &[(PENDING_RESTART_ENV, "1"), (RELOCATE_ATTEMPTS_ENV, next.as_str())],
    );
    if fs::write(&script_path, script).is_err() {
        return false;
    }
    spawn_detached_script(&script_path)
}

#[cfg(not(windows))]
pub fn relaunch_detached_for_client_restart() -> bool {
    false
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
        let own_ancestors = ancestor_pids(&win_process_tree_snapshot(), own_pid);
        let failures = win_terminate_pids(&pids, 1.5);
        let mut killed = pids.len().saturating_sub(failures.len());
        for pid in failures {
            // Never tree-kill one of our own ancestors: /T would terminate
            // this process too when Quest was started from inside WorkBuddy.
            let tree = !own_ancestors.contains(&pid);
            let args = taskkill_args(pid, tree);
            match hidden_command("taskkill").args(&args).output() {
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
fn restart_script_with(
    target: &str,
    delay_secs: u32,
    args: &[String],
    env: &[(String, String)],
) -> String {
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
    let mut env_lines = String::new();
    for (k, v) in env {
        env_lines.push_str(&format!("set \"{k}={}\"\r\n", v.replace('"', "")));
    }
    let mut arg_line = String::new();
    for a in args {
        arg_line.push_str(&format!(" \"{}\"", a.replace('"', "")));
    }
    let pings = delay_secs.max(1) + 1; // `ping -n N` waits N-1 seconds
    format!(
        "@echo off\r\nsetlocal\r\nping -n {pings} 127.0.0.1 >nul\r\n{cd_line}{env_lines}if exist \"{safe}\" start \"\" \"{safe}\"{arg_line}\r\n(goto) 2>nul & del \"%~f0\"\r\n"
    )
}

#[cfg(all(windows, test))]
fn restart_script(target: &str, delay_secs: u32) -> String {
    restart_script_with(target, delay_secs, &[], &[])
}

/// Start the relaunch helper detached from this process (and its job object).
///
/// Spawning the helper *before* killing the client guarantees the client is
/// relaunched even if this process is terminated as a side effect of closing
/// WorkBuddy (for example when Quest itself was launched inside WorkBuddy's
/// kill-on-close job object).
#[cfg(windows)]
fn spawn_restart_helper_with(
    target: &str,
    delay_secs: u32,
    args: &[String],
    env: &[(String, String)],
) -> bool {
    let script_path = std::env::temp_dir().join(format!(
        "workbuddy-quest-restart-{}.cmd",
        std::process::id()
    ));
    if fs::write(&script_path, restart_script_with(target, delay_secs, args, env)).is_err() {
        return false;
    }
    spawn_detached_script(&script_path)
}

#[cfg(windows)]
fn spawn_restart_helper(target: &str, delay_secs: u32) -> bool {
    spawn_restart_helper_with(target, delay_secs, &[], &[])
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

/// Restart the client with the automation debug port and reopen the queue's
/// conversation.
///
/// The relaunch helper is started *before* the client is killed so WorkBuddy
/// always comes back with the debug port, even when Quest itself is terminated
/// together with the client (Quest running inside WorkBuddy's job object).
pub fn restart_client_with_automation(
    session_id: &str,
    edition: &str,
    port: u16,
) -> (bool, String) {
    let target = find_workbuddy_executable();
    if target.is_empty() || !Path::new(&target).exists() {
        return (
            false,
            "Could not find the WorkBuddy executable to restart automatically.".to_string(),
        );
    }
    let mut args: Vec<String> = Vec::new();
    if !session_id.trim().is_empty() {
        args.push(chat_deep_link(session_id, edition));
    }
    let env = debug_env(port);
    #[cfg(windows)]
    {
        if spawn_restart_helper_with(&target, 3, &args, &env) {
            let (_killed, kill_msg) = kill_workbuddy_processes();
            return (
                true,
                format!("{kill_msg} WorkBuddy is reopening with the automation debug port {port}."),
            );
        }
    }
    let (_killed, kill_msg) = kill_workbuddy_processes();
    std::thread::sleep(Duration::from_millis(1500));
    let (ok, msg) = launch_workbuddy(&target, &args, &env);
    (
        ok,
        format!("{kill_msg} {msg} Automation debug port: {port}."),
    )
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

    fn proc(name: &str, pid: u32, ppid: u32) -> ProcNode {
        ProcNode {
            name: name.to_string(),
            pid,
            ppid,
        }
    }

    #[test]
    fn workbuddy_ancestor_detects_client_in_the_parent_chain() {
        // WorkBuddy -> bash -> sandbox -> quest
        let tree = vec![
            proc("explorer.exe", 10, 0),
            proc("WorkBuddyAI-app.exe", 20, 10),
            proc("bash.exe", 30, 20),
            proc("workbuddy-quest.exe", 40, 30),
        ];
        assert_eq!(workbuddy_ancestor_pid(&tree, 40), Some(20));
        // Direct child of the client (terminal / tool process).
        let tree = vec![
            proc("WorkBuddyAI-app.exe", 20, 10),
            proc("workbuddy-quest.exe", 40, 20),
        ];
        assert_eq!(workbuddy_ancestor_pid(&tree, 40), Some(20));
        assert_eq!(ancestor_pids(&tree, 40), vec![20, 10]);
    }

    #[test]
    fn workbuddy_ancestor_ignores_shell_and_self_launched_chains() {
        // Started by the desktop shell (shortcut, Flow Launcher, explorer).
        let tree = vec![
            proc("explorer.exe", 10, 0),
            proc("Flow.Launcher.exe", 15, 10),
            proc("workbuddy-quest.exe", 40, 15),
        ];
        assert_eq!(workbuddy_ancestor_pid(&tree, 40), None);
        // The client launched by Quest is a child, not an ancestor.
        let tree = vec![
            proc("explorer.exe", 10, 0),
            proc("workbuddy-quest.exe", 40, 10),
            proc("WorkBuddyAI-app.exe", 50, 40),
        ];
        assert_eq!(workbuddy_ancestor_pid(&tree, 40), None);
        // Lookalike names are not the client.
        let tree = vec![
            proc("workbuddy-quest.exe", 41, 0),
            proc("workbuddy-quest.exe", 40, 41),
        ];
        assert_eq!(workbuddy_ancestor_pid(&tree, 40), None);
    }

    #[test]
    fn workbuddy_ancestor_survives_cycles_and_missing_parents() {
        let tree = vec![
            proc("workbuddy-quest.exe", 40, 41),
            proc("bash.exe", 41, 40),
        ];
        assert_eq!(workbuddy_ancestor_pid(&tree, 40), None);
        // Parent PID no longer exists (process exited).
        let tree = vec![proc("workbuddy-quest.exe", 40, 999)];
        assert_eq!(workbuddy_ancestor_pid(&tree, 40), None);
        assert_eq!(ancestor_pids(&tree, 40), vec![999]);
        // Self-parented node.
        let tree = vec![proc("workbuddy-quest.exe", 40, 40)];
        assert_eq!(workbuddy_ancestor_pid(&tree, 40), None);
    }

    #[test]
    fn relocation_target_respects_the_detached_marker() {
        let tree = vec![
            proc("WorkBuddyAI-app.exe", 20, 10),
            proc("workbuddy-quest.exe", 40, 20),
        ];
        assert_eq!(relocation_target(&tree, 40, false), Some(20));
        assert_eq!(
            relocation_target(&tree, 40, true),
            None,
            "the relaunched instance must not relocate again"
        );
        let tree = vec![
            proc("explorer.exe", 10, 0),
            proc("workbuddy-quest.exe", 40, 10),
        ];
        assert_eq!(relocation_target(&tree, 40, false), None);
    }

    #[test]
    fn relocation_covers_broken_parent_chains_in_kill_on_close_jobs() {
        // Launched through a short-lived shell: the parent is already gone, so
        // the ancestor walk finds nothing, but the process is still inside the
        // kill-on-close job of WorkBuddy's runtime.
        let tree = vec![proc("workbuddy-quest.exe", 40, 999)];
        assert_eq!(workbuddy_ancestor_pid(&tree, 40), None);
        assert!(should_relocate(
            false,
            workbuddy_ancestor_pid(&tree, 40),
            true
        ));
        // Normal desktop launch: no job, no WorkBuddy ancestor -> nothing to do.
        assert!(!should_relocate(false, None, false));
        // Ancestor chain without a job still needs relocation (tree kill).
        assert!(should_relocate(false, Some(20), false));
        // Already relaunched: never again, even inside a job.
        assert!(!should_relocate(true, Some(20), true));
    }

    #[test]
    fn taskkill_never_tree_kills_own_ancestors() {
        assert_eq!(taskkill_args(1234, true), vec!["/F", "/T", "/PID", "1234"]);
        assert_eq!(taskkill_args(1234, false), vec!["/F", "/PID", "1234"]);
        // An account switch must not use /T on a WorkBuddy process that is our
        // own ancestor (that tree kill would terminate Quest itself).
        let tree = vec![
            proc("WorkBuddyAI-app.exe", 20, 10),
            proc("bash.exe", 30, 20),
            proc("workbuddy-quest.exe", 40, 30),
        ];
        let own = 40;
        let ancestors = ancestor_pids(&tree, own);
        let target = workbuddy_ancestor_pid(&tree, own).unwrap();
        assert!(ancestors.contains(&target));
        let args = taskkill_args(target, !ancestors.contains(&target));
        assert!(!args.contains(&"/T".to_string()), "{args:?}");
        // An unrelated WorkBuddy process may still be tree-killed.
        let other = 55;
        let args = taskkill_args(other, !ancestors.contains(&other));
        assert!(args.contains(&"/T".to_string()), "{args:?}");
    }

    #[cfg(windows)]
    #[test]
    fn relocation_script_starts_detached_and_cleans_up() {
        let script = relocation_script(
            r#"C:\Users\Me\AppData\Local\WorkBuddy Quest\workbuddy-quest.exe"#,
            &[],
            2,
        );
        assert!(script.contains("ping -n 3 127.0.0.1 >nul"), "{script}");
        assert!(
            script.contains("set \"WORKBUDDY_QUEST_DETACHED=1\""),
            "{script}"
        );
        assert!(
            script.contains(
                r#"start "" "C:\Users\Me\AppData\Local\WorkBuddy Quest\workbuddy-quest.exe""#
            ),
            "{script}"
        );
        assert!(script.contains(r#"del "%~f0""#), "{script}");
        // Arguments survive and embedded quotes cannot break out.
        let script = relocation_script(r#"C:\bad"path\x.exe"#, &["--check-update".into()], 1);
        assert!(!script.contains(r#""C:\bad"path\x.exe""#), "{script}");
        assert!(script.contains(r#""--check-update""#), "{script}");
    }

    #[test]
    fn relocation_script_carries_the_pending_restart_markers() {
        let script = relocation_script_with_env(
            r#"C:\Apps\workbuddy-quest.exe"#,
            &[],
            1,
            &[
                (PENDING_RESTART_ENV, "1"),
                (RELOCATE_ATTEMPTS_ENV, "2"),
            ],
        );
        assert!(script.contains("set \"WORKBUDDY_QUEST_DETACHED=1\""), "{script}");
        assert!(
            script.contains("set \"WORKBUDDY_QUEST_PENDING_RESTART=1\""),
            "{script}"
        );
        assert!(
            script.contains("set \"WORKBUDDY_QUEST_RELOCATE_ATTEMPTS=2\""),
            "{script}"
        );
        // The pending-restart marker is only set by the relaunch helper, never
        // by a plain relocation.
        let plain = relocation_script(r#"C:\Apps\workbuddy-quest.exe"#, &[], 2);
        assert!(!plain.contains(PENDING_RESTART_ENV), "{plain}");
    }

    #[test]
    fn detach_attempts_are_bounded() {
        assert!(detach_attempt_allowed(0));
        assert!(detach_attempt_allowed(1));
        assert!(!detach_attempt_allowed(2));
        assert!(!detach_attempt_allowed(7));
    }

    #[test]
    fn restart_script_with_automation_sets_the_debug_port_and_deep_link() {
        let args = vec!["workbuddy-ai://chat/abc-123".to_string()];
        let env = debug_env(9333);
        let script = restart_script_with(
            r#"G:\Code\WorkBuddyAI\versions\5.13.4\WorkBuddyAI-app.exe"#,
            3,
            &args,
            &env,
        );
        assert!(script.contains("ping -n 4 127.0.0.1 >nul"), "{script}");
        assert!(
            script.contains("set \"WORKBUDDY_REMOTE_DEBUGGING_PORT=9333\""),
            "{script}"
        );
        assert!(
            script.contains(r#"start "" "G:\Code\WorkBuddyAI\versions\5.13.4\WorkBuddyAI-app.exe" "workbuddy-ai://chat/abc-123""#),
            "{script}"
        );
        // No deep link and no debug env for a plain restart.
        let plain = restart_script(r#"C:\wb\WorkBuddy.exe"#, 3);
        assert!(!plain.contains("WORKBUDDY_REMOTE_DEBUGGING_PORT"), "{plain}");
        assert!(!plain.contains("workbuddy-ai://"), "{plain}");
    }
}
