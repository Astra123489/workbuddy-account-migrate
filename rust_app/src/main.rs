#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;
use workbuddy_quest::accounts;
use workbuddy_quest::paths::Edition;
use workbuddy_quest::router::RouterConfig;
use workbuddy_quest::ui::QuestApp;
use workbuddy_quest::update;

fn print_help() {
    println!("WorkBuddy Quest - native Rust desktop companion for WorkBuddy");
    println!();
    println!("Usage:");
    println!("  workbuddy-quest                         Launch the desktop app");
    println!("  workbuddy-quest --switch <email_or_uid> Switch active login and restart WorkBuddy");
    println!("  workbuddy-quest --list-accounts         List all saved switchable accounts");
    println!("  workbuddy-quest --check-update          Check GitHub Releases for a newer version");
    println!("  workbuddy-quest --update                Download, verify and install the latest release");
    println!("  workbuddy-quest --version               Show the current version");
    println!("  workbuddy-quest --help                  Show this help message");
    println!();
    println!("The edition (INTL / DOMESTIC) and optional custom directory come from the");
    println!("saved Router settings, matching what the desktop app uses.");
}

#[cfg(all(windows, not(debug_assertions)))]
fn attach_console() {
    use std::ptr;
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE,
        STD_OUTPUT_HANDLE,
    };

    let has_handle = |id| {
        let handle = unsafe { GetStdHandle(id) };
        !handle.is_null() && handle != INVALID_HANDLE_VALUE
    };
    let out_ok = has_handle(STD_OUTPUT_HANDLE);
    let err_ok = has_handle(STD_ERROR_HANDLE);
    if out_ok && err_ok {
        return;
    }
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            return;
        }
    }
    // A GUI-subsystem process has no standard handles after attaching to the
    // parent console; bind the missing ones to CONOUT$ so CLI output appears in
    // the caller's terminal while leaving redirected pipes/files untouched.
    let device: Vec<u16> = "CONOUT$\0".encode_utf16().collect();
    let handle = unsafe {
        CreateFileW(
            device.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            ptr::null(),
            OPEN_EXISTING,
            0,
            ptr::null_mut(),
        )
    };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return;
    }
    if !out_ok {
        unsafe { SetStdHandle(STD_OUTPUT_HANDLE, handle) };
    }
    if !err_ok {
        unsafe { SetStdHandle(STD_ERROR_HANDLE, handle) };
    }
}

#[cfg(not(all(windows, not(debug_assertions))))]
fn attach_console() {}

fn cli_edition() -> (Edition, Option<String>) {
    let cfg = RouterConfig::load();
    let edition = cfg.edition_value();
    let custom = cfg.custom_dir.trim();
    let custom = if custom.is_empty() {
        None
    } else {
        Some(custom.to_string())
    };
    (edition, custom)
}

fn run_list_accounts() {
    let (edition, custom) = cli_edition();
    let diag = accounts::get_diagnose_info(edition, custom.as_deref());
    let mut rows: Vec<_> = diag
        .accounts
        .into_iter()
        .filter(|a| a.has_saved_login)
        .collect();
    rows.sort_by(|a, b| {
        b.last_used_ts
            .partial_cmp(&a.last_used_ts)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    println!(
        "Discovered {} switchable account(s) in {} (sorted by Last Used):",
        rows.len(),
        edition.label()
    );
    println!(
        "  {:<4} {:<36} {:<24} {:<22} {}",
        "#", "Gmail / Account", "HY4 Flash Quota", "Last Used", "UID"
    );
    println!("  {}", "-".repeat(112));
    for (index, acc) in rows.iter().enumerate() {
        let email = if acc.email.trim().is_empty() {
            "(unknown)"
        } else {
            acc.email.as_str()
        };
        let quota = if acc.hy4_quota_str.trim().is_empty() {
            "-"
        } else {
            acc.hy4_quota_str.as_str()
        };
        let last_used = if acc.last_used_str.trim().is_empty() {
            "-"
        } else {
            acc.last_used_str.as_str()
        };
        println!(
            "  {}. {:<36} {:<24} {:<22} {}",
            index + 1,
            email,
            quota,
            last_used,
            acc.user_id
        );
    }
}

fn run_switch(target: &str) -> i32 {
    let (edition, custom) = cli_edition();
    let saved = accounts::get_saved_accounts(edition, custom.as_deref());
    let target_low = target.trim().to_ascii_lowercase();
    let matched = saved.iter().find(|acc| {
        acc.uid.to_ascii_lowercase() == target_low || acc.email.to_ascii_lowercase() == target_low
    });
    let Some(acc) = matched else {
        println!("Account '{target}' was not found in saved accounts.");
        println!("Available accounts:");
        if saved.is_empty() {
            println!("  (none saved for this edition)");
        }
        for acc in &saved {
            let email = if acc.email.trim().is_empty() {
                "(unknown)"
            } else {
                acc.email.as_str()
            };
            println!("  - {email} ({})", acc.uid);
        }
        return 1;
    };
    let (ok, msg) = accounts::switch_active_account(&acc.uid, edition, custom.as_deref(), true);
    println!("{msg}");
    if ok { 0 } else { 1 }
}

fn run_check_update() -> i32 {
    println!("WorkBuddy Quest v{}", update::CURRENT_VERSION);
    match update::check_for_update(update::CURRENT_VERSION) {
        Ok(Some(info)) => {
            println!(
                "Update available: v{} (current v{})",
                info.latest_version, info.current_version
            );
            if let Some(asset) = &info.asset_name {
                println!("Asset: {asset}");
            } else {
                println!("No Windows installer asset is attached to this release.");
            }
            if !info.html_url.trim().is_empty() {
                println!("Release: {}", info.html_url);
            }
            0
        }
        Ok(None) => {
            println!("WorkBuddy Quest is up to date.");
            0
        }
        Err(message) => {
            println!("Update check failed: {message}");
            1
        }
    }
}

fn run_update() -> i32 {
    let info = match update::check_for_update(update::CURRENT_VERSION) {
        Ok(Some(info)) => info,
        Ok(None) => {
            println!("WorkBuddy Quest is already up to date.");
            return 0;
        }
        Err(message) => {
            println!("Update check failed: {message}");
            return 1;
        }
    };
    println!(
        "Downloading v{} ({})...",
        info.latest_version,
        info.asset_name.as_deref().unwrap_or("installer")
    );
    let path = match update::download_update(&info) {
        Ok(path) => path,
        Err(message) => {
            println!("Update download failed: {message}");
            return 1;
        }
    };
    println!("Downloaded and verified {}", path.display());
    match update::install_update(&info, &path) {
        Ok(_) => {
            println!(
                "Update v{} installer launched. WorkBuddy Quest is closing and will reopen automatically.",
                info.latest_version
            );
            0
        }
        Err(message) => {
            println!("Update installation failed: {message}");
            1
        }
    }
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        match args[1].as_str() {
            "--help" | "-h" => {
                attach_console();
                print_help();
                return Ok(());
            }
            "--list-accounts" | "-l" => {
                attach_console();
                run_list_accounts();
                return Ok(());
            }
            "--check-update" => {
                attach_console();
                let code = run_check_update();
                if code != 0 {
                    std::process::exit(code);
                }
                return Ok(());
            }
            "--update" => {
                attach_console();
                let code = run_update();
                if code != 0 {
                    std::process::exit(code);
                }
                return Ok(());
            }
            "--version" | "-V" => {
                attach_console();
                println!("workbuddy-quest {}", update::CURRENT_VERSION);
                return Ok(());
            }
            "--switch" | "-s" => {
                attach_console();
                if args.len() < 3 {
                    println!("Usage: workbuddy-quest --switch <email_or_uid>");
                    std::process::exit(1);
                }
                let code = run_switch(&args[2]);
                std::process::exit(code);
            }
            _ => {}
        }
    }

    // If Quest was started from inside WorkBuddy's process tree (its terminal,
    // a tool process, a chat link...), move to a fresh instance outside that
    // tree first: an account switch kills WorkBuddy, and WorkBuddy's
    // kill-on-close job object / tree kill would otherwise close Quest too.
    if workbuddy_quest::process::relocate_out_of_workbuddy_tree() {
        return Ok(());
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1240.0, 760.0])
            .with_min_inner_size([1000.0, 640.0])
            .with_title("WorkBuddy Quest"),
        ..Default::default()
    };
    eframe::run_native(
        "WorkBuddy Quest",
        options,
        Box::new(|cc| Ok(Box::new(QuestApp::new(cc)))),
    )
}
