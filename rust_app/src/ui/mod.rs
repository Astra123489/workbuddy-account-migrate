//! WorkBuddy Quest — native desktop UI for the WorkBuddy toolkit.
//!
//! The visual language lives in [`theme`] and [`widgets`].  State, background
//! jobs, the shell and the six tool tabs are split across small child modules.

pub mod theme;
pub mod widgets;

mod launchers;
mod messages;
mod modals;
mod rich_input;
mod shell;
mod tab_backups;
mod tab_dashboard;
mod tab_merge;
mod tab_queue;
mod tab_router;
mod tab_session;
mod tab_tasks;

use chrono::{Datelike, Local, NaiveDate};
use eframe::egui;
use egui::{Color32, RichText, Ui};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::accounts::{self, BackupRow, Diagnostics, SavedAccount, TaskListRow};
use crate::client_control;
use crate::credits::{AccountCredit, CreditsClient};
use crate::migrate;
use crate::paths::{self, Edition};
use crate::process;
use crate::prompt_queue;
use crate::quota;
use crate::quota_sync;
use crate::router::{AccountRouter, AccountSnapshot, RouterConfig, RouterState};
use crate::session;
use crate::update::{self, UpdateEvent, UpdateInfo, UpdateSettings};
use crate::ui_settings::UiSettings;
use crate::usage::{self, UsageReport};
use crate::usage_sync;

use theme::*;
use widgets::*;

// ---------------------------------------------------------------------------
// Shared types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    Dashboard,
    Merge,
    Session,
    Tasks,
    Queue,
    Backups,
    Router,
}

impl Tab {
    pub(super) const ALL: [Tab; 7] = [
        Tab::Dashboard,
        Tab::Merge,
        Tab::Session,
        Tab::Tasks,
        Tab::Queue,
        Tab::Backups,
        Tab::Router,
    ];

    #[allow(dead_code)]
    pub(super) fn label(self) -> &'static str {
        match self {
            Tab::Dashboard => "Dashboard",
            Tab::Merge => "Merge",
            Tab::Session => "Session",
            Tab::Tasks => "Tasks",
            Tab::Queue => "Queue",
            Tab::Backups => "Backups",
            Tab::Router => "Router",
        }
    }

    /// Stable key stored in `ui_settings.json`.
    pub(super) fn key(self) -> &'static str {
        match self {
            Tab::Dashboard => "dashboard",
            Tab::Merge => "merge",
            Tab::Session => "session",
            Tab::Tasks => "tasks",
            Tab::Queue => "queue",
            Tab::Backups => "backups",
            Tab::Router => "router",
        }
    }

    pub(super) fn is_visible(self, settings: &UiSettings) -> bool {
        !settings.is_hidden(self.key())
    }

    pub(super) fn description(self) -> &'static str {
        match self {
            Tab::Dashboard => "Credits, tokens, savings and the activity heatmap.",
            Tab::Merge => "Move sessions, groups, memory and connectors between accounts.",
            Tab::Session => "Copy, move or reassign a single conversation.",
            Tab::Tasks => "Browse and restore historical task and todo lists.",
            Tab::Queue => "Queue prompts, paste them into WorkBuddy and restart the client with automation.",
            Tab::Backups => "Inspect migration backups and roll them back.",
            Tab::Router => "Automatic account switching, quotas and daily credits.",
        }
    }

    pub(super) fn long_label(self) -> &'static str {
        match self {
            Tab::Dashboard => "Usage Dashboard",
            Tab::Merge => "Account Merge",
            Tab::Session => "Session Migration",
            Tab::Tasks => "Tasks & Todos",
            Tab::Queue => "Prompt Queue",
            Tab::Backups => "Backup Vault",
            Tab::Router => "Auto Router",
        }
    }

    pub(super) fn icon(self) -> Icon {
        match self {
            Tab::Dashboard => Icon::Dashboard,
            Tab::Merge => Icon::Merge,
            Tab::Session => Icon::Session,
            Tab::Tasks => Icon::Tasks,
            Tab::Queue => Icon::ArrowRight,
            Tab::Backups => Icon::Backups,
            Tab::Router => Icon::Router,
        }
    }

    #[allow(dead_code)]
    pub(super) fn accent(self) -> Color32 {
        match self {
            Tab::Dashboard => GREEN,
            Tab::Merge => GREEN_LIGHT,
            Tab::Session => PURPLE,
            Tab::Tasks => GOLD,
            Tab::Queue => BLUE,
            Tab::Backups => ORANGE,
            Tab::Router => BLUE,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Metric {
    Credits,
    Tokens,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MonitorCmd {
    CheckNow,
    Stop,
}

pub(super) enum Msg {
    Log(String),
    Diagnostics(Box<Diagnostics>),
    Sessions(Vec<Value>),
    SessionTargets(Vec<SavedAccount>),
    SessionPreview {
        info: Box<session::SessionInfo>,
        target_row: Option<Value>,
        title_clash: Option<Value>,
    },
    Backups(Vec<BackupRow>),
    Tasks {
        rows: Vec<TaskListRow>,
        sessions: Vec<Value>,
    },
    Usage(Box<UsageReport>),
    Credits(Vec<AccountCredit>),
    RouterAccounts(Vec<AccountSnapshot>),
    RouterDecision(Value),
    RouterLogs(Vec<String>),
    #[allow(dead_code)]
    RouterError(String),
    MonitorState,
    QuotaSync(Result<quota_sync::SyncOutcome, String>),
    UsageSync(Result<usage_sync::UsageSyncOutcome, String>),
    TaskCommands(Vec<Value>),
    TaskDone {
        key: String,
        ok: bool,
        summary: String,
    },
    ProcessDone {
        action: String,
        ok: bool,
        summary: String,
    },
    FolderPicked(Option<String>),
    QueueFilesPicked(Vec<String>),
    QueueQuoteCandidates(Result<client_control::ConversationMessages, String>),
    QueueSelection(Result<Option<client_control::ComposerSelection>, String>),
    QueueDraftImported(Result<client_control::TakenDraft, String>),
    QueuePasted {
        id: String,
        result: Result<String, String>,
    },
    Update(UpdateEvent),
    /// Result of one header model probe (live composer + latest conversation).
    HeaderProbe(Box<crate::header_model::HeaderProbe>),
    /// Outcome of the header's free <-> paid credits switch.
    HeaderSwitchDone {
        to_paid: bool,
        ok: bool,
        message: String,
    },
    /// Fresh balance of the current account only (header refresh).
    CreditOne(Option<Box<AccountCredit>>),
}

// ---------------------------------------------------------------------------
// Text helpers shared by the shell and tool tabs
// ---------------------------------------------------------------------------

pub(super) fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

pub(super) fn json_text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_default()
}

pub(super) fn truncate(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(width.saturating_sub(1)).collect();
        out.push('\u{2026}');
        out
    }
}

pub(super) fn edition_label(edition: Edition) -> &'static str {
    match edition {
        Edition::Intl => "International (~/.workbuddy-ai)",
        Edition::Domestic => "Domestic (~/.workbuddy)",
    }
}

pub(super) fn decision_action_style(action: &str) -> (Color32, Color32) {
    match action {
        "switch" => (GOLD, tint_bg(GOLD)),
        "use_credit" => (GREEN_LIGHT, tint_bg(GREEN)),
        "use_free" => (BLUE, tint_bg(BLUE)),
        "none" => (DANGER, tint_bg(DANGER)),
        _ => (GREEN_LIGHT, tint_bg(GREEN)),
    }
}

pub(super) fn account_display_name(email: &str, uid: &str) -> String {
    if email.trim().is_empty() {
        uid.to_string()
    } else {
        email.to_string()
    }
}

/// Human label and accent for a credit check-in state.
pub(super) fn checkin_state_info(c: &AccountCredit) -> (String, Color32) {
    match c.checkin_state.as_str() {
        "claimed" => {
            if c.checkin_credit.trim().is_empty() {
                ("Claimed".to_string(), GREEN_LIGHT)
            } else {
                (format!("Claimed +{}", c.checkin_credit.trim()), GREEN_LIGHT)
            }
        }
        "claimed_delayed" => ("Claimed (delayed)".to_string(), GOLD),
        "already_checked_in" => ("Already checked in".to_string(), BLUE),
        "inactive" => ("Inactive".to_string(), MUTED),
        "not_eligible" => ("Not eligible".to_string(), ORANGE),
        "event_ended" => ("Event ended".to_string(), MUTED),
        "failed" => ("Failed".to_string(), DANGER),
        "not_run" | "" => ("-".to_string(), MUTED),
        other => {
            let mut text = String::new();
            for (i, word) in other.split('_').filter(|w| !w.is_empty()).enumerate() {
                if i > 0 {
                    text.push(' ');
                }
                let mut chars = word.chars();
                if let Some(first) = chars.next() {
                    text.extend(first.to_uppercase());
                    text.push_str(chars.as_str());
                }
            }
            (text, MUTED)
        }
    }
}

/// Does a session row match the free-text filter used by the session tab?
pub(super) fn session_matches(row: &Value, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    ["title", "id", "user_id", "user_email", "cwd"]
        .iter()
        .any(|key| json_text(row, key).to_lowercase().contains(&q))
}

pub(super) fn filtered_sessions(sessions: &[Value], query: &str) -> Vec<Value> {
    sessions
        .iter()
        .filter(|row| session_matches(row, query))
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------
// Application state
// ---------------------------------------------------------------------------

pub struct QuestApp {
    pub(super) tab: Tab,
    edition: Edition,
    custom_dir: String,
    use_custom: bool,
    custom_dirty: bool,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    logs: Vec<String>,
    busy: HashSet<String>,
    toasts: Vec<Toast>,
    next_toast_id: u64,
    log_expanded: bool,
    scroll_top_pending: bool,
    folder_picking: bool,

    // Dashboard
    usage: Option<UsageReport>,
    pub(super) usage_metric: Metric,
    pub(super) heat_hover: Option<String>,
    pub(super) live_speed: Option<usage::LiveSpeed>,
    pub(super) last_live_refresh: Instant,

    // Full account merge
    diag: Option<Diagnostics>,
    merge_source: String,
    merge_target: String,
    reset_mapping: bool,
    selected_account: Option<String>,
    label_uid: String,
    label_value: String,
    confirm_merge: bool,
    confirm_repair: bool,

    // Single session
    sess_from: Edition,
    sess_to: Edition,
    sess_copy: bool,
    sess_conflict: usize,
    sess_dry_run: bool,
    sess_query: String,
    sessions: Vec<Value>,
    sess_selected: Option<String>,
    sess_preview: Option<(session::SessionInfo, Option<Value>, Option<Value>)>,
    sess_target_uid: String,
    sess_targets: Vec<SavedAccount>,
    sessions_loaded: bool,
    sess_confirm: bool,

    // Tasks & todos
    tasks: Vec<TaskListRow>,
    task_sessions: Vec<Value>,
    task_target: String,
    task_commands: Vec<Value>,
    tasks_loaded: bool,
    confirm_restore: bool,

    // Backups
    backups: Vec<BackupRow>,
    backup_selected: Option<String>,
    rollback_full: bool,
    confirm_rollback: bool,
    backups_loaded: bool,

    // Router & credits
    router_cfg: RouterConfig,
    shared_cfg: Arc<Mutex<RouterConfig>>,
    router_accounts: Vec<AccountSnapshot>,
    router_decision: Option<Value>,
    router_error: Option<String>,
    monitor_running: bool,
    monitor_cmd: Option<Sender<MonitorCmd>>,
    monitor_stop: Option<Arc<AtomicBool>>,
    credits: Vec<AccountCredit>,
    credits_loaded: bool,
    router_status_loaded: bool,
    router_switches_today: usize,
    last_router_refresh: Instant,
    checkin_summary: Option<Vec<AccountCredit>>,
    checkin_open: bool,
    quota_sync: quota_sync::SyncSettings,
    // Cross-device usage totals (Usage Dashboard)
    usage_sync_doc: usage_sync::UsageDoc,
    usage_sync_error: String,
    /// 0 = This PC, 1 = Laptop, 2 = Combined.
    usage_scope: usize,
    last_usage_sync: Instant,
    // Prompt queue
    queue: Arc<prompt_queue::QueueRuntime>,
    queue_tx: Sender<prompt_queue::QueueEvent>,
    queue_rx: Receiver<prompt_queue::QueueEvent>,
    /// Inline composer document of the prompt being written (text with embedded
    /// attachment / quote chips, mirroring WorkBuddy's composer).
    queue_segments: Vec<prompt_queue::Segment>,
    /// Caret, hover and drag state of the inline composer.
    queue_editor: rich_input::EditorState,
    queue_confirm_restart: bool,
    queue_files_picking: bool,
    queue_quote_open: bool,
    queue_quote_loading: bool,
    queue_quote_msgs: Vec<client_control::ConversationMessage>,
    queue_quote_error: Option<String>,
    queue_quote_conversation: String,
    /// True when the picker was opened because nothing was selected in WorkBuddy.
    queue_quote_no_selection: bool,
    /// True while "Copy from WorkBuddy" is reading the client's prompt box.
    queue_import_busy: bool,
    /// True while a queued prompt is being pasted into WorkBuddy's prompt box.
    queue_paste_busy: bool,

    // Process card
    process_running: bool,
    process_count: usize,
    process_names: Vec<String>,
    process_checked: bool,
    last_process_check: Instant,
    confirm_kill: bool,
    confirm_restart: bool,

    // Native modals
    quick_switch_open: bool,
    quick_switch_accounts: Vec<SavedAccount>,
    quick_switch_selected: Option<String>,
    quick_switch_query: String,
    guide_open: bool,
    about_open: bool,
    quotas_open: bool,
    quota_detail_uid: Option<String>,
    restart_prompt: Option<String>,
    /// Which sidebar pages are visible (persisted in `ui_settings.json`).
    ui_settings: UiSettings,
    settings_open: bool,
    /// Set when this instance was relaunched detached to restart the client.
    pending_restart: bool,

    // Header model indicator (selected model, free quota vs paid credits)
    header_probe: crate::header_model::HeaderProbe,
    header_model: Option<crate::header_model::HeaderModel>,
    /// Current account uid the header was last resolved for.
    header_uid: String,
    last_header_probe: Instant,
    last_credit_refresh: Instant,
    last_credit_uid: String,

    // Auto-update
    update_settings: UpdateSettings,
    update_info: Option<UpdateInfo>,
    update_status: String,
    update_busy: bool,
    last_update_check: Instant,
}

impl QuestApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        configure_style(&cc.egui_ctx);
        let (tx, rx) = mpsc::channel();
        let cfg = RouterConfig::load();
        let edition = cfg.edition_value();
        let custom_dir = cfg.custom_dir.clone();
        let use_custom = !custom_dir.trim().is_empty();
        let shared_cfg = Arc::new(Mutex::new(cfg.clone()));
        let (queue_tx, queue_rx) = mpsc::channel::<prompt_queue::QueueEvent>();
        let queue = prompt_queue::QueueRuntime::new();
        let update_settings = UpdateSettings::load();
        let ui_settings = UiSettings::load();
        let mut tab = Tab::Dashboard;
        if !tab.is_visible(&ui_settings) {
            tab = Tab::ALL
                .into_iter()
                .find(|t| t.is_visible(&ui_settings))
                .unwrap_or(Tab::Dashboard);
        }
        let pending_restart = process::pending_restart_requested();
        let mut app = Self {
            tab,
            edition,
            custom_dir,
            use_custom,
            custom_dirty: false,
            tx,
            rx,
            logs: Vec::new(),
            busy: HashSet::new(),
            toasts: Vec::new(),
            next_toast_id: 1,
            log_expanded: false,
            scroll_top_pending: true,
            folder_picking: false,
            usage: None,
            usage_metric: Metric::Credits,
            heat_hover: None,
            live_speed: None,
            last_live_refresh: Instant::now()
                .checked_sub(Duration::from_secs(5))
                .unwrap_or_else(Instant::now),
            diag: None,
            merge_source: String::new(),
            merge_target: String::new(),
            reset_mapping: true,
            selected_account: None,
            label_uid: String::new(),
            label_value: String::new(),
            confirm_merge: false,
            confirm_repair: false,
            sess_from: edition,
            sess_to: edition.other(),
            sess_copy: true,
            sess_conflict: 0,
            sess_dry_run: false,
            sess_query: String::new(),
            sessions: Vec::new(),
            sess_selected: None,
            sess_preview: None,
            sess_target_uid: String::new(),
            sess_targets: Vec::new(),
            sessions_loaded: false,
            sess_confirm: false,
            tasks: Vec::new(),
            task_sessions: Vec::new(),
            task_target: String::new(),
            task_commands: Vec::new(),
            tasks_loaded: false,
            confirm_restore: false,
            backups: Vec::new(),
            backup_selected: None,
            rollback_full: false,
            confirm_rollback: false,
            backups_loaded: false,
            router_cfg: cfg.clone(),
            shared_cfg,
            router_accounts: Vec::new(),
            router_decision: None,
            router_error: None,
            monitor_running: false,
            monitor_cmd: None,
            monitor_stop: None,
            credits: Vec::new(),
            credits_loaded: false,
            router_status_loaded: false,
            router_switches_today: 0,
            last_router_refresh: Instant::now(),
            checkin_summary: None,
            checkin_open: false,
            quota_sync: quota_sync::SyncSettings::load(),
            usage_sync_doc: usage_sync::load_cached_doc(),
            usage_sync_error: String::new(),
            usage_scope: 0,
            last_usage_sync: Instant::now()
                .checked_sub(Duration::from_secs(120))
                .unwrap_or_else(Instant::now),
            queue,
            queue_tx,
            queue_rx,
            queue_segments: vec![prompt_queue::Segment::text(String::new())],
            queue_editor: rich_input::EditorState::default(),
            queue_confirm_restart: false,
            queue_files_picking: false,
            queue_quote_open: false,
            queue_quote_loading: false,
            queue_quote_msgs: Vec::new(),
            queue_quote_error: None,
            queue_quote_conversation: String::new(),
            queue_quote_no_selection: false,
            queue_import_busy: false,
            queue_paste_busy: false,
            process_running: false,
            process_count: 0,
            process_names: Vec::new(),
            process_checked: false,
            last_process_check: Instant::now(),
            confirm_kill: false,
            confirm_restart: false,
            quick_switch_open: false,
            quick_switch_accounts: Vec::new(),
            quick_switch_selected: None,
            quick_switch_query: String::new(),
            guide_open: false,
            about_open: false,
            quotas_open: false,
            quota_detail_uid: None,
            restart_prompt: None,
            ui_settings,
            settings_open: false,
            pending_restart,
            header_probe: crate::header_model::HeaderProbe::default(),
            header_model: None,
            header_uid: String::new(),
            last_header_probe: Instant::now()
                .checked_sub(Duration::from_secs(10))
                .unwrap_or_else(Instant::now),
            last_credit_refresh: Instant::now()
                .checked_sub(Duration::from_secs(120))
                .unwrap_or_else(Instant::now),
            last_credit_uid: String::new(),
            update_settings,
            update_info: None,
            update_status: format!("Up to date (v{})", update::CURRENT_VERSION),
            update_busy: false,
            last_update_check: Instant::now(),
        };
        app.push_log("WorkBuddy Quest started.");
        if process::running_in_kill_on_close_job() {
            app.push_log(
                "Quest is running inside another program's job object (it was started from WorkBuddy or its terminal). Switching accounts closes WorkBuddy and can close Quest with it; start Quest from its shortcut or launcher instead.",
            );
        }
        // Use the caps synced on the previous run before the first evaluation.
        quota_sync::load_cache_into_memory();
        app.poll_processes();
        app.last_process_check = Instant::now();
        app.refresh_diagnostics();
        app.refresh_usage(true);
        app.refresh_router_status();
        app.refresh_credits(false);
        app.recompute_header_model();
        app.refresh_header_probe();
        if app.quota_sync.enabled {
            app.refresh_quota_sync(false);
        }
        if app.router_cfg.resume_monitor {
            app.start_monitor();
        }
        if app.update_settings.auto_check {
            app.start_update_check(false);
        }
        app
    }

    pub(super) fn start_update_check(&mut self, manual: bool) {
        if self.update_busy {
            return;
        }
        if !manual && !self.update_settings.auto_check {
            return;
        }
        self.update_busy = true;
        self.update_status = "Checking for updates...".to_string();
        self.last_update_check = Instant::now();
        let tx = self.tx.clone();
        let auto_install = !manual
            && self.update_settings.auto_install
            && update::auto_install_allowed();
        thread::spawn(move || {
            let _ = tx.send(Msg::Update(UpdateEvent::Checking { manual }));
            match update::check_for_update(update::CURRENT_VERSION) {
                Ok(Some(info)) => {
                    if auto_install {
                        run_install_worker(tx, info, false);
                    } else {
                        let _ = tx.send(Msg::Update(UpdateEvent::Available {
                            info: Box::new(info),
                            manual,
                        }));
                    }
                }
                Ok(None) => {
                    let _ = tx.send(Msg::Update(UpdateEvent::UpToDate {
                        latest: update::CURRENT_VERSION.to_string(),
                        manual,
                    }));
                }
                Err(message) => {
                    let _ = tx.send(Msg::Update(UpdateEvent::Failed { message, manual }));
                }
            }
        });
    }

    pub(super) fn start_update_install(&mut self) {
        if self.update_busy {
            return;
        }
        let Some(info) = self.update_info.clone() else {
            return;
        };
        self.update_busy = true;
        self.update_status = format!("Downloading v{}...", info.latest_version);
        let tx = self.tx.clone();
        thread::spawn(move || run_install_worker(tx, info, true));
    }

    fn custom_dir_opt(&self) -> Option<String> {
        if self.use_custom {
            let trimmed = self.custom_dir.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        None
    }

    /// The custom directory only applies to the currently selected edition.
    fn edition_custom(&self, edition: Edition) -> Option<String> {
        if edition == self.edition {
            self.custom_dir_opt()
        } else {
            None
        }
    }

    fn push_log(&mut self, line: impl Into<String>) {
        let line = line.into();
        let stamp = Local::now().format("%H:%M:%S").to_string();
        for part in line.lines() {
            if part.trim().is_empty() {
                continue;
            }
            self.logs.push(format!("[{stamp}] {part}"));
        }
        if self.logs.len() > 2000 {
            let drop = self.logs.len() - 2000;
            self.logs.drain(0..drop);
        }
    }

    fn push_toast(
        &mut self,
        kind: ToastKind,
        title: impl Into<String>,
        detail: impl Into<String>,
    ) {
        let toast = Toast {
            id: self.next_toast_id,
            title: title.into(),
            detail: detail.into(),
            kind,
            created: Instant::now(),
        };
        self.next_toast_id = self.next_toast_id.saturating_add(1);
        if self.toasts.len() >= 6 {
            self.toasts.remove(0);
        }
        self.toasts.push(toast);
    }

    fn is_busy(&self, key: &str) -> bool {
        self.busy.contains(key)
    }

    fn set_busy(&mut self, key: &str, value: bool) {
        if value {
            self.busy.insert(key.to_string());
        } else {
            self.busy.remove(key);
        }
    }

    fn spawn<F>(&self, work: F)
    where
        F: FnOnce(Sender<Msg>) + Send + 'static,
    {
        let tx = self.tx.clone();
        thread::spawn(move || work(tx));
    }

    fn critical_busy(&self) -> bool {
        [
            "merge",
            "repair",
            "session",
            "restore",
            "rollback",
            "switch",
            "header_switch",
            "process_restart",
            "process_kill",
        ]
        .iter()
        .any(|key| self.is_busy(key))
    }

    fn busy_label(&self) -> Option<&'static str> {
        for (key, label) in [
            ("merge", "Merging account..."),
            ("rollback", "Rolling back..."),
            ("session", "Migrating session..."),
            ("restore", "Restoring tasks..."),
            ("switch", "Switching login..."),
            ("header_switch", "Switching model..."),
            ("process_restart", "Restarting WorkBuddy..."),
            ("process_kill", "Closing WorkBuddy..."),
            ("process_launch", "Launching WorkBuddy..."),
            ("checkin", "Checking in..."),
            ("credits", "Fetching balances..."),
            ("usage", "Scanning transcripts..."),
            ("diag", "Diagnosing..."),
            ("sessions", "Loading sessions..."),
            ("tasks", "Loading tasks..."),
            ("backups", "Loading backups..."),
            ("router", "Checking quotas..."),
            ("checknow", "Running router..."),
            ("repair", "Repairing groups..."),
        ] {
            if self.is_busy(key) {
                return Some(label);
            }
        }
        None
    }

    fn close_top_modal(&mut self) -> bool {
        if self.restart_prompt.is_some() {
            self.restart_prompt = None;
        } else if self.quota_detail_uid.is_some() {
            self.quota_detail_uid = None;
        } else if self.quotas_open {
            self.quotas_open = false;
        } else if self.quick_switch_open {
            self.quick_switch_open = false;
        } else if self.checkin_open {
            self.checkin_open = false;
        } else if self.guide_open {
            self.guide_open = false;
        } else if self.about_open {
            self.about_open = false;
        } else if self.settings_open {
            self.settings_open = false;
        } else {
            return false;
        }
        true
    }

    fn close_all_other_modals(&mut self, keep: ModalKind) {
        if keep != ModalKind::QuickSwitch {
            self.quick_switch_open = false;
        }
        if keep != ModalKind::Guide {
            self.guide_open = false;
        }
        if keep != ModalKind::About {
            self.about_open = false;
        }
        if keep != ModalKind::Quotas {
            self.quotas_open = false;
        }
        if keep != ModalKind::QuotaDetail {
            self.quota_detail_uid = None;
        }
        if keep != ModalKind::Checkin {
            self.checkin_open = false;
        }
        if keep != ModalKind::RestartPrompt {
            self.restart_prompt = None;
        }
        if keep != ModalKind::Settings {
            self.settings_open = false;
        }
    }

    fn poll_processes(&mut self) {
        let (procs, ok) = process::find_running_workbuddy_processes();
        self.process_checked = ok;
        self.process_count = procs.len();
        self.process_running = !procs.is_empty();
        let mut names: Vec<String> = Vec::new();
        for proc_info in procs {
            if !names.iter().any(|n| n == &proc_info.name) {
                names.push(proc_info.name);
            }
        }
        self.process_names = names;
    }

    fn open_quick_switch(&mut self) {
        self.close_all_other_modals(ModalKind::QuickSwitch);
        self.quick_switch_accounts = accounts::get_saved_accounts(self.edition, self.custom_dir_opt().as_deref());
        self.quick_switch_query.clear();
        self.quick_switch_selected = None;
        self.quick_switch_open = true;
        // Refresh in the background as well so the list is always current.
        self.refresh_diagnostics();
    }

    fn open_guide(&mut self) {
        self.close_all_other_modals(ModalKind::Guide);
        self.guide_open = true;
    }

    fn open_about(&mut self) {
        self.close_all_other_modals(ModalKind::About);
        self.about_open = true;
    }

    fn open_settings(&mut self) {
        self.close_all_other_modals(ModalKind::Settings);
        self.settings_open = true;
    }

    /// If the open page was just hidden, move to the first visible page.
    fn ensure_visible_tab(&mut self) {
        if self.tab.is_visible(&self.ui_settings) {
            return;
        }
        if let Some(next) = Tab::ALL
            .into_iter()
            .find(|t| t.is_visible(&self.ui_settings))
        {
            self.tab = next;
            self.on_tab_opened(next);
        }
    }

    fn open_quotas(&mut self) {
        self.close_all_other_modals(ModalKind::Quotas);
        self.quotas_open = true;
        if self.diag.is_none() && !self.is_busy("diag") {
            self.refresh_diagnostics();
        }
    }

    fn open_quota_detail(&mut self, uid: &str) {
        self.close_all_other_modals(ModalKind::QuotaDetail);
        self.quota_detail_uid = Some(uid.to_string());
    }

    fn open_restart_prompt(&mut self, reason: &str) {
        self.close_all_other_modals(ModalKind::RestartPrompt);
        self.restart_prompt = Some(reason.to_string());
    }

    fn change_edition(&mut self, edition: Edition) {
        if self.edition == edition {
            return;
        }
        self.edition = edition;
        self.on_edition_path_changed();
    }

    fn on_edition_path_changed(&mut self) {
        self.custom_dirty = false;
        self.diag = None;
        self.selected_account = None;
        self.label_uid.clear();
        self.label_value.clear();
        self.merge_source.clear();
        self.merge_target.clear();
        self.sessions_loaded = false;
        self.tasks_loaded = false;
        self.backups_loaded = false;
        self.credits_loaded = false;
        self.credits.clear();
        self.checkin_summary = None;
        self.checkin_open = false;
        self.router_accounts.clear();
        self.router_decision = None;
        self.router_error = None;
        self.router_status_loaded = false;
        self.confirm_merge = false;
        self.confirm_repair = false;
        self.confirm_rollback = false;
        self.sess_confirm = false;
        self.quick_switch_open = false;
        self.quotas_open = false;
        self.quota_detail_uid = None;
        self.header_probe = crate::header_model::HeaderProbe::default();
        self.header_model = None;
        self.last_header_probe = Instant::now()
            .checked_sub(Duration::from_secs(10))
            .unwrap_or_else(Instant::now);
        self.refresh_diagnostics();
        self.refresh_router_status();
        self.refresh_header_probe();
        match self.tab {
            Tab::Session => {
                self.refresh_sessions();
                self.refresh_session_targets();
            }
            Tab::Tasks => self.refresh_tasks(),
            Tab::Backups => self.refresh_backups(),
            Tab::Router => self.refresh_credits(false),
            _ => {}
        }
    }

    fn on_tab_opened(&mut self, tab: Tab) {
        self.scroll_top_pending = true;
        self.confirm_merge = false;
        self.confirm_repair = false;
        self.confirm_rollback = false;
        self.confirm_restore = false;
        self.sess_confirm = false;
        match tab {
            Tab::Dashboard => {
                // Refresh from the cache on every visit so the dashboard is never stale.
                if !self.is_busy("usage") {
                    self.refresh_usage(true);
                }
            }
            Tab::Merge => {
                if self.diag.is_none() && !self.is_busy("diag") {
                    self.refresh_diagnostics();
                }
            }
            Tab::Session => {
                if !self.sessions_loaded && !self.is_busy("sessions") {
                    self.refresh_sessions();
                }
            }
            Tab::Tasks => {
                if !self.tasks_loaded && !self.is_busy("tasks") {
                    self.refresh_tasks();
                }
            }
            Tab::Queue => {}
            Tab::Backups => {
                if !self.backups_loaded && !self.is_busy("backups") {
                    self.refresh_backups();
                }
            }
            Tab::Router => {
                if !self.router_status_loaded && !self.is_busy("router") {
                    self.refresh_router_status();
                }
                if !self.credits_loaded && !self.is_busy("credits") {
                    self.refresh_credits(false);
                }
            }
        }
    }

    fn refresh_all(&mut self) {
        self.push_log("Refreshing all data...");
        self.push_toast(
            ToastKind::Info,
            "Refreshing all data",
            "Accounts, quotas, sessions, backups and transcripts.");
        self.last_process_check = Instant::now();
        self.poll_processes();
        self.refresh_diagnostics();
        self.refresh_usage(false);
        self.refresh_sessions();
        self.refresh_tasks();
        self.refresh_backups();
        self.refresh_router_status();
        self.refresh_credits(false);
    }
}

fn run_install_worker(tx: Sender<Msg>, info: UpdateInfo, manual: bool) {
    let version = info.latest_version.clone();
    let send = |tx: &Sender<Msg>, event: UpdateEvent| {
        let _ = tx.send(Msg::Update(event));
    };
    send(&tx, UpdateEvent::Downloading { version: version.clone() });
    match update::download_update(&info) {
        Ok(path) => {
            send(&tx, UpdateEvent::Verifying { version: version.clone() });
            send(&tx, UpdateEvent::Installing { version: version.clone() });
            match update::install_update(&info, &path) {
                Ok(_) => {
                    // The detached helper waits for this PID before installing
                    // and relaunching the new version.
                    thread::sleep(Duration::from_millis(450));
                    std::process::exit(0);
                }
                Err(message) => {
                    send(&tx, UpdateEvent::Failed { message, manual });
                }
            }
        }
        Err(message) => {
            send(&tx, UpdateEvent::Failed { message, manual });
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModalKind {
    QuickSwitch,
    Guide,
    About,
    Quotas,
    QuotaDetail,
    Checkin,
    RestartPrompt,
    Settings,
}

impl Drop for QuestApp {
    fn drop(&mut self) {
        if let Some(stop) = &self.monitor_stop {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(cmd) = &self.monitor_cmd {
            let _ = cmd.send(MonitorCmd::Stop);
        }
    }
}
