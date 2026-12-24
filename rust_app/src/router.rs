//! Automatic WorkBuddy account router.
//!
//! Watches the configured free model's daily quota for the signed-in account.
//! When a real HTTP 429 quota error is seen in the client log (or the client
//! state reports a numeric remaining count at/below the safety margin), it
//! picks another saved account with quota, hands the interrupted conversation
//! over to that account, switches the credentials and restarts WorkBuddy.

use chrono::{Local, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::accounts::{self, SavedAccount};
use crate::client_control;
use crate::paths::{self, Edition};
use crate::process;
use crate::quota::{self, AccountQuota, ModelQuota, QuotaEvent};
use crate::session;

pub const DEFAULT_POLL_SEC: u64 = 60;
pub const DEFAULT_COOLDOWN_SEC: u64 = 300;
pub const DEFAULT_MAX_SWITCHES_PER_DAY: u64 = 0;
pub const WATCH_TICK_SEC: f64 = 0.1;
pub const CONTINUE_WINDOW_MIN: i64 = 20;

pub const MODE_FREE_QUOTA: &str = "free_quota";
pub const MODE_CREDIT: &str = "credit";

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn now_ms() -> f64 {
    now_secs() * 1000.0
}

/// Persisted router settings (`auto_router_config.json`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RouterConfig {
    pub edition: String,
    pub custom_dir: String,
    pub model: String,
    pub poll_interval_sec: u64,
    pub instant_trigger: bool,
    pub safety_margin: i64,
    pub resume_session: bool,
    pub restart_app: bool,
    pub restore_chat: bool,
    pub auto_continue: bool,
    pub continue_prompt: String,
    pub debug_port: u16,
    pub dry_run: bool,
    pub cooldown_sec: u64,
    pub max_switches_per_day: u64,
    pub resume_monitor: bool,
    /// Routing trigger: `free_quota` (rotate on free quota exhaustion) or
    /// `credit` (rotate on paid-credit exhaustion).
    pub mode: String,
    /// Account UIDs allowed to fall back to paid credits after their free
    /// quota is exhausted (free_quota mode).
    pub credit_uids: Vec<String>,
}

impl Default for RouterConfig {
    fn default() -> Self {
        Self {
            edition: "intl".to_string(),
            custom_dir: String::new(),
            model: "deepseek-v4.1-flash".to_string(),
            poll_interval_sec: DEFAULT_POLL_SEC,
            instant_trigger: true,
            safety_margin: 0,
            resume_session: true,
            restart_app: true,
            restore_chat: true,
            auto_continue: true,
            continue_prompt: String::new(),
            debug_port: 9333,
            dry_run: false,
            cooldown_sec: DEFAULT_COOLDOWN_SEC,
            max_switches_per_day: DEFAULT_MAX_SWITCHES_PER_DAY,
            resume_monitor: false,
            mode: MODE_FREE_QUOTA.to_string(),
            credit_uids: Vec::new(),
        }
    }
}

impl RouterConfig {
    pub fn edition_value(&self) -> Edition {
        Edition::parse(&self.edition).unwrap_or(Edition::Intl)
    }

    pub fn custom_dir_opt(&self) -> Option<&str> {
        let trimmed = self.custom_dir.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    }

    pub fn mode_is_credit(&self) -> bool {
        self.mode == MODE_CREDIT
    }

    /// True when `uid` opted into using paid credits after free quota runs out.
    pub fn uses_credits_for(&self, uid: &str) -> bool {
        !uid.is_empty() && self.credit_uids.iter().any(|u| u == uid)
    }

    pub fn mode_label(&self) -> &'static str {
        if self.mode_is_credit() {
            "Auto router on credit"
        } else {
            "Auto router on free quota"
        }
    }

    pub fn from_dict(data: &Value) -> Self {
        // Be lenient about malformed `credit_uids` entries (the Python parity
        // casts each entry to a string) without discarding the rest of config.
        let mut raw = data.clone();
        if let Some(obj) = raw.as_object_mut() {
            if let Some(value) = obj.remove("credit_uids") {
                let items = value.as_array().cloned().unwrap_or_default();
                let uids: Vec<Value> = items
                    .into_iter()
                    .filter_map(|item| match item {
                        Value::String(s) => Some(Value::String(s)),
                        Value::Number(n) => Some(Value::String(n.to_string())),
                        _ => None,
                    })
                    .collect();
                obj.insert("credit_uids".to_string(), Value::Array(uids));
            }
        }
        let mut cfg: RouterConfig = serde_json::from_value(raw).unwrap_or_default();
        if cfg.poll_interval_sec == 0 {
            cfg.poll_interval_sec = DEFAULT_POLL_SEC;
        }
        cfg.poll_interval_sec = cfg.poll_interval_sec.max(10);
        cfg.safety_margin = cfg.safety_margin.max(0);
        if cfg.debug_port == 0 {
            cfg.debug_port = 9333;
        }
        cfg.debug_port = cfg.debug_port.clamp(1024, 65535);
        if Edition::parse(&cfg.edition).is_none() {
            cfg.edition = "intl".to_string();
        } else {
            cfg.edition = cfg.edition_value().as_str().to_string();
        }
        let edition = cfg.edition_value();
        let custom_trimmed = cfg.custom_dir.trim().to_string();
        let custom_opt = if custom_trimmed.is_empty() {
            None
        } else {
            Some(custom_trimmed.as_str())
        };
        let choices = quota::free_model_choices(edition, custom_opt);
        if !choices.iter().any(|(k, _)| *k == cfg.model) {
            cfg.model = if choices.iter().any(|(k, _)| k == "deepseek-v4.1-flash") {
                "deepseek-v4.1-flash".to_string()
            } else {
                choices
                    .first()
                    .map(|(k, _)| k.clone())
                    .unwrap_or_else(|| "deepseek-v4.1-flash".to_string())
            };
        }
        if cfg.mode != MODE_CREDIT && cfg.mode != MODE_FREE_QUOTA {
            cfg.mode = MODE_FREE_QUOTA.to_string();
        }
        let mut cleaned_uids: Vec<String> = Vec::new();
        for uid in cfg.credit_uids {
            let trimmed = uid.trim();
            if !trimmed.is_empty() && !cleaned_uids.iter().any(|u| u == trimmed) {
                cleaned_uids.push(trimmed.to_string());
            }
        }
        cfg.credit_uids = cleaned_uids;
        cfg
    }

    pub fn load() -> Self {
        Self::load_from(&paths::router_config_file())
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(text) = fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(data) = serde_json::from_str::<Value>(&text) else {
            return Self::default();
        };
        Self::from_dict(&data)
    }

    pub fn save(&self) {
        self.save_to(&paths::router_config_file());
    }

    pub fn save_to(&self, path: &Path) {
        if let Ok(text) = serde_json::to_string_pretty(self) {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(path, text);
        }
    }
}

/// Runtime state kept outside the config (cooldowns, history).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RouterState {
    #[serde(default)]
    pub last_switch: HashMap<String, f64>,
    #[serde(default)]
    pub history: Vec<Value>,
    /// UID -> epoch-ms when its conversation was moved to paid credits.
    #[serde(default)]
    pub using_credit: HashMap<String, f64>,
    /// UID -> epoch-ms when its paid credits were reported exhausted.
    #[serde(default)]
    pub credit_exhausted: HashMap<String, f64>,
}

impl RouterState {
    pub fn load() -> Self {
        Self::load_from(&paths::router_state_file())
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(text) = fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(data) = serde_json::from_str::<Value>(&text) else {
            return Self::default();
        };
        let mut last_switch = HashMap::new();
        if let Some(map) = data.get("last_switch").and_then(Value::as_object) {
            for (k, v) in map {
                let ts = v
                    .as_f64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
                    .unwrap_or(0.0);
                last_switch.insert(k.clone(), ts);
            }
        }
        let history = data
            .get("history")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut using_credit = HashMap::new();
        if let Some(map) = data.get("using_credit").and_then(Value::as_object) {
            for (k, v) in map {
                let ts = v
                    .as_f64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
                    .unwrap_or(0.0);
                if ts > 0.0 {
                    using_credit.insert(k.clone(), ts);
                }
            }
        }
        let mut credit_exhausted = HashMap::new();
        if let Some(map) = data.get("credit_exhausted").and_then(Value::as_object) {
            for (k, v) in map {
                let ts = v
                    .as_f64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
                    .unwrap_or(0.0);
                if ts > 0.0 {
                    credit_exhausted.insert(k.clone(), ts);
                }
            }
        }
        Self {
            last_switch,
            history,
            using_credit,
            credit_exhausted,
        }
    }

    pub fn save(&self) {
        self.save_to(&paths::router_state_file());
    }

    pub fn save_to(&self, path: &Path) {
        let start = self.history.len().saturating_sub(200);
        let payload = json!({
            "last_switch": self.last_switch,
            "history": &self.history[start..],
            "using_credit": self.using_credit,
            "credit_exhausted": self.credit_exhausted,
        });
        if let Ok(text) = serde_json::to_string_pretty(&payload) {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(path, text);
        }
    }

    /// Number of switches since local midnight.
    pub fn switch_count_today(&self) -> usize {
        let now = Local::now();
        let midnight = now
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .and_then(|dt| Local.from_local_datetime(&dt).single())
            .map(|dt| dt.timestamp() as f64)
            .unwrap_or(0.0);
        self.history
            .iter()
            .filter(|item| {
                let has_to = item
                    .get("to")
                    .and_then(Value::as_str)
                    .map(|s| !s.is_empty())
                    .unwrap_or(false);
                let ts = item
                    .get("ts")
                    .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                    .unwrap_or(0.0);
                has_to && ts >= midnight
            })
            .count()
    }

    pub fn switch_count_last_day(&self) -> usize {
        self.switch_count_today()
    }
}

// ---------------------------------------------------------------------------
// Logging
// ---------------------------------------------------------------------------

fn append_router_log(message: &str) -> String {
    let line = format!(
        "[{}] {}",
        Local::now().format("%Y-%m-%d %H:%M:%S"),
        message
    );
    let dir = paths::router_log_dir();
    let _ = fs::create_dir_all(&dir);
    let file = dir.join(format!("{}.log", Local::now().format("%Y-%m-%d")));
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&file) {
        let _ = writeln!(f, "{line}");
    }
    line
}

// ---------------------------------------------------------------------------
// Session selection helpers
// ---------------------------------------------------------------------------

/// Pick the conversation that should follow an account switch.
/// Prefers the most recent titled conversation, falling back to the newest row.
pub fn select_session_for_handoff(
    uid: &str,
    edition: Edition,
    custom_dir: Option<&str>,
) -> Option<Value> {
    if uid.is_empty() {
        return None;
    }
    let ep = paths::resolve_edition_with_custom(edition, custom_dir);
    if !ep.db.exists() {
        return None;
    }
    let conn = crate::db::open_ro(&ep.db).ok()?;
    let sql = "SELECT id, COALESCE(custom_title, title, '') AS title, \
               COALESCE(last_activity_at, updated_at, created_at, 0) AS ts \
               FROM sessions \
               WHERE user_id = ?1 AND (deleted_at IS NULL OR deleted_at < 0) \
               ORDER BY CASE WHEN TRIM(COALESCE(custom_title, title, '')) = '' THEN 1 ELSE 0 END, \
                        COALESCE(last_activity_at, updated_at, created_at, 0) DESC \
               LIMIT 1";
    let mut stmt = conn.prepare(sql).ok()?;
    let mut rows = stmt
        .query_map([uid], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                row.get::<_, Option<f64>>(2)?.unwrap_or(0.0),
            ))
        })
        .ok()?;
    let (id, title, ts) = rows.next()?.ok()?;
    if id.is_empty() {
        return None;
    }
    Some(json!({ "id": id, "title": title, "ts": ts }))
}

/// Return one conversation row (id, user_id, title, timestamp) if it exists.
pub fn fetch_session(
    session_id: &str,
    uid: &str,
    edition: Edition,
    custom_dir: Option<&str>,
) -> Option<Value> {
    if session_id.is_empty() {
        return None;
    }
    let ep = paths::resolve_edition_with_custom(edition, custom_dir);
    if !ep.db.exists() {
        return None;
    }
    let conn = crate::db::open_ro(&ep.db).ok()?;
    let sql = if uid.is_empty() {
        "SELECT id, user_id, COALESCE(custom_title, title, '') AS title, \
         COALESCE(last_activity_at, updated_at, created_at, 0) AS ts \
         FROM sessions WHERE id = ?1 AND (deleted_at IS NULL OR deleted_at < 0)"
    } else {
        "SELECT id, user_id, COALESCE(custom_title, title, '') AS title, \
         COALESCE(last_activity_at, updated_at, created_at, 0) AS ts \
         FROM sessions WHERE id = ?1 AND (deleted_at IS NULL OR deleted_at < 0) AND user_id = ?2"
    };
    let mut stmt = conn.prepare(sql).ok()?;
    let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<(String, String, String, f64)> {
        Ok((
            row.get::<_, Option<String>>(0)?.unwrap_or_default(),
            row.get::<_, Option<String>>(1)?.unwrap_or_default(),
            row.get::<_, Option<String>>(2)?.unwrap_or_default(),
            row.get::<_, Option<f64>>(3)?.unwrap_or(0.0),
        ))
    };
    let row = if uid.is_empty() {
        let mut rows = stmt.query_map([session_id], map_row).ok()?;
        rows.next()?.ok()?
    } else {
        let mut rows = stmt.query_map([session_id, uid], map_row).ok()?;
        rows.next()?.ok()?
    };
    Some(json!({
        "id": row.0,
        "user_id": row.1,
        "title": row.2,
        "ts": row.3,
    }))
}

/// Return `(args, env, auto_continue)` for the client restart.
pub fn build_launch_plan(
    config: &RouterConfig,
    session_id: &str,
    interrupted_session_id: &str,
    recently_active: bool,
) -> (Vec<String>, Vec<(String, String)>, bool) {
    let mut args = Vec::new();
    let mut env = Vec::new();
    if !session_id.is_empty() && config.restore_chat {
        args.push(process::chat_deep_link(session_id, &config.edition));
    }
    let same_conversation =
        interrupted_session_id.is_empty() || interrupted_session_id == session_id;
    let continue_ok = !session_id.is_empty()
        && config.restore_chat
        && config.auto_continue
        && same_conversation
        && recently_active;
    if continue_ok {
        env = process::debug_env(config.debug_port);
    }
    (args, env, continue_ok)
}

// ---------------------------------------------------------------------------
// Account snapshot
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountSnapshot {
    pub uid: String,
    pub email: String,
    pub mtime: f64,
    pub is_current: bool,
    pub quota: AccountQuota,
}

impl AccountSnapshot {
    pub fn model_state(&self, model: &str) -> Option<&ModelQuota> {
        self.quota.models.get(model)
    }
}

fn model_state_json(state: Option<&ModelQuota>) -> Value {
    match state {
        Some(s) => serde_json::to_value(s).unwrap_or(Value::Null),
        None => json!({}),
    }
}

// ---------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------

pub struct AccountRouter {
    pub config: RouterConfig,
    pub state: RouterState,
    pub logs: Vec<String>,
    pub last_events: Vec<QuotaEvent>,
    pub last_credit_events: Vec<QuotaEvent>,
    pub last_activation_ms: f64,
}

impl AccountRouter {
    pub fn new(config: RouterConfig) -> Self {
        Self {
            config,
            state: RouterState::load(),
            logs: Vec::new(),
            last_events: Vec::new(),
            last_credit_events: Vec::new(),
            last_activation_ms: 0.0,
        }
    }

    pub fn log(&mut self, message: &str) {
        let line = append_router_log(message);
        self.logs.push(line);
    }

    /// Drain buffered log lines for a UI consumer.
    pub fn take_logs(&mut self) -> Vec<String> {
        std::mem::take(&mut self.logs)
    }

    /// Return `(uid, nickname)` from the client's account snapshot.
    pub fn current_account(&self) -> (String, String) {
        let ep = paths::resolve_edition_with_custom(
            self.config.edition_value(),
            self.config.custom_dir_opt(),
        );
        let Ok(text) = fs::read_to_string(&ep.account_snapshot) else {
            return (String::new(), String::new());
        };
        let Ok(data) = serde_json::from_str::<Value>(&text) else {
            return (String::new(), String::new());
        };
        let primary = data.get("primary").cloned().unwrap_or_else(|| json!({}));
        let uid = crate::db::json_str(&primary, "uid");
        let nickname = crate::db::json_str(&primary, "nickname");
        (uid, nickname)
    }

    /// Best-effort epoch-ms when the signed-in account became active.
    pub fn account_activation_ms(&self) -> f64 {
        let mut candidates: Vec<f64> = Vec::new();
        let ep = paths::resolve_edition_with_custom(
            self.config.edition_value(),
            self.config.custom_dir_opt(),
        );
        if let Ok(meta) = fs::metadata(&ep.account_snapshot) {
            if let Ok(modified) = meta.modified() {
                if let Ok(d) = modified.duration_since(UNIX_EPOCH) {
                    candidates.push(d.as_secs_f64() * 1000.0);
                }
            }
        }
        let (current_uid, _) = self.current_account();
        if let Some(last_switch) = self.state.last_switch.get(&current_uid) {
            if *last_switch > 0.0 {
                candidates.push(*last_switch * 1000.0);
            }
        }
        candidates.into_iter().fold(0.0, f64::max)
    }

    /// Newest 429 that happened under the current account and window.
    pub fn latest_live_event(
        events: &[QuotaEvent],
        now_ms: f64,
        activation_ms: f64,
    ) -> Option<QuotaEvent> {
        let floor = activation_ms.max(now_ms - 15.0 * 60.0 * 1000.0);
        events
            .iter()
            .filter(|event| event.ts_ms >= floor)
            .next_back()
            .cloned()
    }

    /// Mark the active account exhausted if it hit a 429 after activation.
    pub fn apply_live_quota_error(
        &self,
        quota: &mut AccountQuota,
        events: &[QuotaEvent],
        now_ms: f64,
        activation_ms: f64,
    ) {
        let model = self.config.model.clone();
        if !quota.models.contains_key(&model) {
            return;
        }
        let Some(event) = Self::latest_live_event(events, now_ms, activation_ms) else {
            return;
        };
        if let Some(reset_at) = event.reset_at {
            if reset_at <= now_ms {
                return;
            }
        }
        let reset_friendly = quota::friendly_reset(event.reset_at);
        let reset_dt_str = event.reset_at.and_then(|ms| {
            Local
                .timestamp_millis_opt(ms as i64)
                .single()
                .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
        });
        let status_str = match &reset_friendly {
            Some(f) => format!("Exhausted (resets {f})"),
            None => "Exhausted".to_string(),
        };
        if let Some(state) = quota.models.get_mut(&model) {
            state.is_capped = true;
            state.status = "exhausted".to_string();
            state.evidence = "live-quota-error".to_string();
            state.evidence_ts_ms = Some(event.ts_ms);
            state.reset_at = event.reset_at;
            state.reset_friendly = reset_friendly;
            state.reset_dt_str = reset_dt_str;
            state.status_str = status_str;
        }
    }

    /// Mark the active account credit-exhausted after a live paid-model 429.
    pub fn apply_live_credit_error(
        &self,
        quota: &mut AccountQuota,
        credit_events: &[QuotaEvent],
        now_ms: f64,
        activation_ms: f64,
    ) {
        let using_ms = self
            .state
            .using_credit
            .get(&quota.uid)
            .copied()
            .unwrap_or(0.0)
            * 1000.0;
        let floor = activation_ms.max(using_ms);
        if let Some(event) = Self::latest_live_event(credit_events, now_ms, floor) {
            if event.kind == quota::QUOTA_KIND_CREDIT {
                quota.credit_exhausted = true;
                quota.credit_evidence_ts_ms = Some(event.ts_ms);
            }
        }
    }

    /// Newest paid-credit exhaustion event for the current account window.
    pub fn latest_live_credit_event(&self, now_ms: f64) -> Option<QuotaEvent> {
        let (uid, _) = self.current_account();
        let using_ms = self
            .state
            .using_credit
            .get(&uid)
            .copied()
            .unwrap_or(0.0)
            * 1000.0;
        let floor = self.last_activation_ms.max(using_ms);
        let event = Self::latest_live_event(&self.last_credit_events, now_ms, floor)?;
        if event.kind == quota::QUOTA_KIND_CREDIT {
            Some(event)
        } else {
            None
        }
    }

    /// Ignore caps that were copied in by a handed-off conversation.
    pub fn drop_inherited_caps(&self, accounts: &mut [AccountSnapshot], model: &str) {
        for acc in accounts.iter_mut() {
            let last_switch = *self.state.last_switch.get(&acc.uid).unwrap_or(&0.0);
            let Some(state) = acc.quota.models.get_mut(model) else {
                continue;
            };
            if state.evidence != "quota-error" {
                continue;
            }
            let Some(event_ts) = state.evidence_ts_ms else {
                continue;
            };
            let cap_ms = state.cap_mtime_ms.unwrap_or(0.0);
            if cap_ms <= 0.0 || last_switch <= 0.0 {
                continue;
            }
            let activation_ms = last_switch * 1000.0;
            if event_ts < activation_ms && activation_ms <= cap_ms {
                state.is_capped = false;
                state.status = "available".to_string();
                state.status_str = "Available".to_string();
                state.evidence = "inherited-cap".to_string();
                state.reset_friendly = None;
                state.reset_dt_str = None;
            }
        }
    }

    /// Saved accounts with their current quota snapshot.
    pub fn accounts(&mut self) -> Vec<AccountSnapshot> {
        let edition = self.config.edition_value();
        let custom = self.config.custom_dir_opt().map(str::to_string);
        let custom_ref = custom.as_deref();
        let saved = accounts::get_saved_accounts(edition, custom_ref);
        let labels = accounts::get_account_labels(edition, custom_ref);
        let (current_uid, _) = self.current_account();
        let events = quota::get_quota_events(&self.config.model, edition, custom_ref, 2);
        let credit_events =
            quota::get_credit_events(&self.config.model, edition, custom_ref, 2);
        let now = now_ms();
        let activation_ms = self.account_activation_ms();
        self.last_events = events.clone();
        self.last_credit_events = credit_events.clone();
        self.last_activation_ms = activation_ms;

        let mut model_events: HashMap<String, Vec<QuotaEvent>> = HashMap::new();
        model_events.insert(self.config.model.clone(), events.clone());

        let mut result: Vec<AccountSnapshot> = Vec::new();
        for acc in &saved {
            let mut account_quota =
                quota::get_account_quota(&acc.uid, edition, custom_ref, Some(&model_events));
            if acc.uid == current_uid {
                self.apply_live_quota_error(&mut account_quota, &events, now, activation_ms);
                self.apply_live_credit_error(
                    &mut account_quota,
                    &credit_events,
                    now,
                    activation_ms,
                );
            }
            let email = if acc.email.is_empty() {
                labels
                    .get(&acc.uid)
                    .cloned()
                    .unwrap_or_else(|| acc.uid.clone())
            } else {
                acc.email.clone()
            };
            result.push(AccountSnapshot {
                uid: acc.uid.clone(),
                email,
                mtime: acc.mtime,
                is_current: acc.uid == current_uid,
                quota: account_quota,
            });
        }
        self.drop_inherited_caps(&mut result, &self.config.model.clone());
        result
    }

    fn cooldown_ok(&self, uid: &str) -> bool {
        let last = *self.state.last_switch.get(uid).unwrap_or(&0.0);
        (now_secs() - last) >= self.config.cooldown_sec as f64
    }

    // ------------------------------------------------------------- decisions

    /// Decide what to do next without changing any account or conversation.
    pub fn evaluate(&mut self) -> Value {
        let model = self.config.model.clone();
        let edition = self.config.edition_value();
        let custom_owned = self.config.custom_dir_opt().map(str::to_string);
        let custom = custom_owned.as_deref();
        let model_name = quota::display_name_for(&model, edition, custom);
        let paid_id = quota::paid_model_id(&model, edition, custom);
        let paid_name = paid_id
            .as_deref()
            .map(|pid| quota::display_name_for(pid, edition, custom));
        let credit_mode = self.config.mode_is_credit();
        let (current_uid, current_nick) = self.current_account();
        let accounts = self.accounts();
        let now = now_ms();

        let current = accounts.iter().find(|a| a.uid == current_uid).cloned();
        let current_state = current.as_ref().and_then(|c| c.model_state(&model)).cloned();

        let capped = current_state.as_ref().map(|s| s.is_capped).unwrap_or(false);
        let remaining = current_state.as_ref().and_then(|s| s.remaining);
        let safety = self.config.safety_margin.max(0);
        let free_needs_switch = capped || remaining.map(|r| r <= safety).unwrap_or(false);
        let current_credit_exhausted = current
            .as_ref()
            .map(|c| c.quota.credit_exhausted)
            .unwrap_or(false);
        let credit_marked = self.state.credit_exhausted.contains_key(&current_uid);

        // A credit fallback is only meaningful while the free quota is still
        // exhausted.  Once the free quota resets, allow a future fallback.
        if self.state.using_credit.contains_key(&current_uid) && !free_needs_switch {
            self.state.using_credit.remove(&current_uid);
            let _ = self.state.save();
        }
        let using_credit = self.state.using_credit.contains_key(&current_uid);
        let credit_exhausted = current_credit_exhausted
            || (credit_mode && credit_marked)
            || (using_credit && credit_marked && free_needs_switch);
        if credit_exhausted
            && !current_uid.is_empty()
            && !self.state.credit_exhausted.contains_key(&current_uid)
        {
            self.state
                .credit_exhausted
                .insert(current_uid.clone(), now_secs());
            let _ = self.state.save();
        }

        let current_email = current
            .as_ref()
            .map(|c| c.email.clone())
            .filter(|e| !e.is_empty())
            .unwrap_or_else(|| current_nick.clone());

        let mut base = json!({
            "model": model,
            "model_name": model_name,
            "mode": self.config.mode,
            "mode_label": self.config.mode_label(),
            "paid_model": paid_id,
            "paid_model_name": paid_name,
            "current_uid": current_uid,
            "current_email": current_email,
            "current_quota": model_state_json(current_state.as_ref()),
            "credit_exhausted": credit_exhausted,
            "using_credit": using_credit,
            "candidates": [],
        });

        let set_stay = |base: &mut Value, action: &str, reason: String| {
            base["action"] = json!(action);
            base["reason"] = json!(reason);
        };

        if current_uid.is_empty() {
            set_stay(&mut base, "stay", "No signed-in account detected.".to_string());
            return base;
        }
        let Some(_current) = current else {
            set_stay(
                &mut base,
                "stay",
                "Current account is not in saved_accounts.".to_string(),
            );
            return base;
        };

        // `trigger`, `reason`, target conversation model and whether credit
        // availability filters candidates are filled by the branch below.
        let trigger: &'static str;
        let reason: String;
        let target_model_id: String;
        let target_model_name: String;
        let filter_credit: bool;
        let credit_trigger_event: Option<QuotaEvent>;

        if credit_mode {
            let Some(pid) = paid_id.clone() else {
                set_stay(
                    &mut base,
                    "stay",
                    format!(
                        "No paid credit model is mapped for {model_name}; credit routing is unavailable."
                    ),
                );
                return base;
            };
            let pname = quota::display_name_for(&pid, edition, custom);
            if !credit_exhausted {
                set_stay(
                    &mut base,
                    "stay",
                    format!(
                        "No credit exhaustion reported for {pname} on {}.",
                        if current_email.is_empty() {
                            "the current account".to_string()
                        } else {
                            current_email.clone()
                        }
                    ),
                );
                return base;
            }
            trigger = "credit";
            reason = format!("Credits exhausted for {pname} on {current_email}.");
            target_model_id = pid;
            target_model_name = pname;
            filter_credit = true;
            credit_trigger_event = self.latest_live_credit_event(now);
        } else {
            if !free_needs_switch {
                let reason = if let Some(rem) = remaining {
                    format!("{model_name} still has {rem} request(s) left.")
                } else {
                    let who = if current_email.is_empty() {
                        "the current account".to_string()
                    } else {
                        current_email.clone()
                    };
                    format!("No quota error reported for {model_name} on {who}.")
                };
                set_stay(&mut base, "stay", reason);
                return base;
            }

            if using_credit {
                if credit_exhausted {
                    trigger = "credit";
                    let pname = paid_name
                        .clone()
                        .unwrap_or_else(|| "the paid model".to_string());
                    reason = format!("Credits exhausted for {pname} on {current_email}.");
                    target_model_id = model.clone();
                    target_model_name = model_name.clone();
                    filter_credit = false;
                    credit_trigger_event = self.latest_live_credit_event(now);
                } else {
                    let pname = paid_name
                        .clone()
                        .unwrap_or_else(|| "paid credits".to_string());
                    set_stay(
                        &mut base,
                        "stay",
                        format!(
                            "Free quota is exhausted, but {current_email} is already using {pname}."
                        ),
                    );
                    return base;
                }
            } else {
                let mut fallback_name = String::new();
                if self.config.uses_credits_for(&current_uid)
                    && paid_id.is_some()
                    && !credit_marked
                    && !current_credit_exhausted
                {
                    // Same account, same login: continue on the mapped paid
                    // model using its credits instead of rotating away.
                    let pid = paid_id.clone().unwrap();
                    let pname = paid_name
                        .clone()
                        .unwrap_or_else(|| quota::display_name_for(&pid, edition, custom));
                    fallback_name = pname.clone();
                    let live_event =
                        Self::latest_live_event(&self.last_events, now, self.last_activation_ms);
                    let interrupted_id = live_event
                        .as_ref()
                        .map(|e| e.conversation_id.clone())
                        .unwrap_or_default();
                    let mut session_value: Option<Value> = None;
                    if !interrupted_id.is_empty() {
                        session_value =
                            fetch_session(&interrupted_id, &current_uid, edition, custom);
                    }
                    if session_value.is_none() && self.config.resume_session {
                        session_value = select_session_for_handoff(&current_uid, edition, custom);
                    }
                    if let Some(session_value) = session_value {
                        base["action"] = json!("use_credit");
                        base["trigger"] = json!("free_quota");
                        base["reason"] = json!(format!(
                            "{model_name} free quota is exhausted on {current_email}; switching this conversation to {pname} using credits."
                        ));
                        base["target_uid"] = json!(current_uid);
                        base["target_email"] = json!(current_email);
                        base["target_model"] = json!(pid);
                        base["target_model_name"] = json!(pname);
                        base["session"] = session_value;
                        base["interrupted_session_id"] = json!(interrupted_id);
                        base["skipped"] = json!([]);
                        return base;
                    }
                    // No conversation is available to switch to the paid model
                    // (resume is off and the 429 was not tied to a live chat):
                    // fall through and rotate accounts instead of getting stuck.
                }
                trigger = "free_quota";
                reason = if !fallback_name.is_empty() {
                    format!(
                        "{model_name} free quota is exhausted on {current_email}; no conversation was found to switch to {fallback_name}, rotating accounts."
                    )
                } else if capped {
                    let mut r = format!("{model_name} reported a quota error on {current_email}");
                    match current_state.as_ref().and_then(|s| s.reset_friendly.clone()) {
                        Some(reset) => r.push_str(&format!(" (resets {reset}).")),
                        None => r.push('.'),
                    }
                    r
                } else {
                    format!(
                        "{model_name} has only {} request(s) left.",
                        remaining.unwrap_or(0)
                    )
                };
                target_model_id = model.clone();
                target_model_name = model_name.clone();
                filter_credit = false;
                credit_trigger_event = None;
            }
        }

        let limit = self.config.max_switches_per_day;
        if limit > 0 && self.state.switch_count_today() as u64 >= limit {
            set_stay(
                &mut base,
                "none",
                format!("Daily switch limit ({limit}) reached."),
            );
            return base;
        }

        let mut candidates: Vec<AccountSnapshot> = Vec::new();
        let mut skipped: Vec<String> = Vec::new();
        for acc in &accounts {
            if acc.uid == current_uid {
                continue;
            }
            let state = acc.model_state(&model);
            if filter_credit
                && (self.state.credit_exhausted.contains_key(&acc.uid)
                    || acc.quota.credit_exhausted)
            {
                skipped.push(format!("{} (credits exhausted)", acc.email));
                continue;
            }
            if !filter_credit {
                let rem = state.and_then(|s| s.remaining);
                if state.map(|s| s.is_capped).unwrap_or(false) {
                    skipped.push(format!("{} (used up)", acc.email));
                    continue;
                }
                if let Some(r) = rem {
                    if r <= safety {
                        skipped.push(format!("{} (only {r} left)", acc.email));
                        continue;
                    }
                }
            }
            if !self.cooldown_ok(&acc.uid) {
                skipped.push(format!("{} (cooldown)", acc.email));
                continue;
            }
            candidates.push(acc.clone());
        }

        if candidates.is_empty() {
            let mut reason_text = if filter_credit {
                "No other saved account has usable credits".to_string()
            } else {
                "No other saved account has quota left".to_string()
            };
            if !skipped.is_empty() {
                reason_text.push_str(&format!("; skipped: {}", skipped.join(", ")));
            } else {
                reason_text.push('.');
            }
            set_stay(&mut base, "none", reason_text);
            base["trigger"] = json!(trigger);
            base["skipped"] = json!(skipped);
            return base;
        }

        // Free-quota mode prefers the most remaining quota, then unknown
        // counts, then the least recently used account.  Credit mode rotates
        // towards the least recently used account whose credits are not known
        // to be exhausted.
        let rank = |acc: &AccountSnapshot| -> (i32, f64, f64) {
            if filter_credit {
                (0, 0.0, acc.mtime)
            } else {
                let rem = acc.model_state(&model).and_then(|s| s.remaining);
                (
                    if rem.is_some() { 0 } else { 1 },
                    -(rem.unwrap_or(0) as f64),
                    acc.mtime,
                )
            }
        };
        candidates.sort_by(|a, b| {
            let (a0, a1, a2) = rank(a);
            let (b0, b1, b2) = rank(b);
            a0.cmp(&b0)
                .then(a1.partial_cmp(&b1).unwrap_or(std::cmp::Ordering::Equal))
                .then(a2.partial_cmp(&b2).unwrap_or(std::cmp::Ordering::Equal))
        });
        let chosen = candidates[0].clone();
        let chosen_state = chosen.model_state(&model).cloned();

        let mut session_value: Option<Value> = None;
        let interrupted_id = if let Some(event) = &credit_trigger_event {
            event.conversation_id.clone()
        } else {
            let live_event =
                Self::latest_live_event(&self.last_events, now, self.last_activation_ms);
            live_event
                .as_ref()
                .map(|e| e.conversation_id.clone())
                .unwrap_or_default()
        };
        if self.config.resume_session {
            if !interrupted_id.is_empty() {
                session_value = fetch_session(&interrupted_id, &current_uid, edition, custom);
            }
            if session_value.is_none() {
                session_value = select_session_for_handoff(&current_uid, edition, custom);
            }
        }

        let candidate_list: Vec<Value> = candidates
            .iter()
            .take(8)
            .map(|a| {
                let state = a.model_state(&model);
                json!({
                    "uid": a.uid,
                    "email": a.email,
                    "remaining": state.and_then(|s| s.remaining),
                    "capped": state.map(|s| s.is_capped).unwrap_or(false),
                    "credit_exhausted": a.quota.credit_exhausted
                        || self.state.credit_exhausted.contains_key(&a.uid),
                })
            })
            .collect();

        base["action"] = json!("switch");
        base["trigger"] = json!(trigger);
        base["reason"] = json!(reason);
        base["target_uid"] = json!(chosen.uid);
        base["target_email"] = json!(if chosen.email.is_empty() { chosen.uid.clone() } else { chosen.email.clone() });
        base["target_quota"] = model_state_json(chosen_state.as_ref());
        base["target_model"] = json!(target_model_id);
        base["target_model_name"] = json!(target_model_name);
        base["session"] = session_value.unwrap_or(Value::Null);
        base["interrupted_session_id"] = json!(interrupted_id);
        base["skipped"] = json!(skipped);
        base["candidates"] = json!(candidate_list);
        base
    }

    // -------------------------------------------------------- resume support

    fn session_recently_active(&self, session_id: &str) -> bool {
        let edition = self.config.edition_value();
        let custom = self.config.custom_dir_opt();
        let Some(row) = fetch_session(session_id, "", edition, custom) else {
            return false;
        };
        let last_ts = row.get("ts").and_then(|v| v.as_f64()).unwrap_or(0.0);
        if last_ts <= 0.0 {
            return true;
        }
        (now_ms() - last_ts) <= (CONTINUE_WINDOW_MIN as f64) * 60.0 * 1000.0
    }

    fn start_continue_worker(&mut self, session_id: &str, port: u16) {
        let prompt = {
            let custom = self.config.continue_prompt.trim();
            if custom.is_empty() {
                client_control::CONTINUE_PROMPT.to_string()
            } else {
                custom.to_string()
            }
        };
        let edition = self.config.edition.clone();
        let sid = session_id.to_string();
        self.log("Waiting for the restarted client to become ready...");
        thread::spawn(move || {
            if !client_control::wait_for_client(port, 180.0) {
                let line = append_router_log(
                    "The client debug endpoint did not appear; auto-continue skipped.",
                );
                let _ = line;
                return;
            }
            let mut log = |msg: &str| {
                append_router_log(msg);
            };
            let (ok, message) = client_control::send_continue_prompt(
                &prompt, &sid, port, 150.0, &mut log, &edition,
            );
            append_router_log(&format!(
                "{} {message}",
                if ok { "OK:" } else { "Warning:" }
            ));
            let mut state = RouterState::load();
            state.history.push(json!({
                "ts": now_secs(),
                "event": "auto_continue",
                "session_id": sid,
                "ok": ok,
            }));
            state.save();
        });
    }

    // -------------------------------------------------------------- actions

    /// Keep the current account and move one conversation onto the mapped paid
    /// model so it continues on paid credits instead of rotating accounts.
    pub fn use_credit_for_session(
        &mut self,
        target_model: &str,
        target_model_name: &str,
        session_id: Option<&str>,
        interrupted_session_id: &str,
    ) -> (bool, String) {
        if self.config.dry_run {
            return (
                false,
                "Dry run: credit fallback was not performed.".to_string(),
            );
        }
        let Some(session_id) = session_id.filter(|s| !s.trim().is_empty()) else {
            return (
                false,
                "No conversation was found to switch to paid credits.".to_string(),
            );
        };
        if target_model.trim().is_empty() {
            return (
                false,
                "No paid credit model is mapped for the selected free model.".to_string(),
            );
        }
        let edition = self.config.edition_value();
        let custom = self.config.custom_dir_opt().map(str::to_string);
        let custom_ref = custom.as_deref();
        let (current_uid, _) = self.current_account();
        let ep = paths::resolve_edition_with_custom(edition, custom_ref);
        let display = if target_model_name.trim().is_empty() {
            quota::display_name_for(target_model, edition, custom_ref)
        } else {
            target_model_name.trim().to_string()
        };

        self.log(&format!(
            "Switching conversation {} to {display} using paid credits.",
            session_id.chars().take(8).collect::<String>()
        ));

        // 1. Close the client so the DB is not locked while the model changes.
        let (_killed, kill_msg) = process::kill_workbuddy_processes();
        self.log(&kill_msg);
        thread::sleep(Duration::from_millis(1200));

        // 2. Persist the per-conversation model switch.
        let (model_ok, model_msg) =
            session::set_session_model(&ep, session_id, target_model, &display);
        self.log(&model_msg);
        if !model_ok {
            if self.config.restart_app {
                let _ = process::launch_workbuddy("", &[], &[]);
            }
            return (
                false,
                format!("Could not switch the conversation model: {model_msg}"),
            );
        }

        // 3. Restart the client and reopen the same conversation on credits.
        let recently_active = !interrupted_session_id.is_empty()
            || self.session_recently_active(session_id);
        let (launch_args, launch_env, can_continue) = build_launch_plan(
            &self.config,
            session_id,
            interrupted_session_id,
            recently_active,
        );
        if !launch_args.is_empty() {
            self.log("The client will reopen the conversation on the paid model.");
        }
        if !launch_env.is_empty() {
            self.log(&format!(
                "A follow-up message will be sent after the restart (debug port {}).",
                self.config.debug_port
            ));
        }
        let mut launched = true;
        if self.config.restart_app {
            let (ok, launch_msg) = process::launch_workbuddy("", &launch_args, &launch_env);
            launched = ok;
            self.log(&launch_msg);
        } else {
            self.log("Restart is disabled; open the client manually to continue on credits.");
        }

        // 4. Remember the fallback so live credit evidence is tracked from now.
        let now = now_secs();
        if !current_uid.is_empty() {
            self.state.using_credit.insert(current_uid.clone(), now);
            self.state.credit_exhausted.remove(&current_uid);
        }
        self.state.history.push(json!({
            "ts": now,
            "event": "use_credit",
            "uid": current_uid,
            "session_id": session_id,
            "to_model": target_model,
        }));
        self.state.save();

        if launched && self.config.restart_app && can_continue {
            self.start_continue_worker(session_id, self.config.debug_port);
        }

        let mut summary = format!("Conversation switched to {display} using paid credits.");
        if self.config.restart_app && !launched {
            summary.push_str(" WorkBuddy could not be restarted automatically.");
        }
        (true, summary)
    }

    /// Hand off the session, switch credentials and restart WorkBuddy.
    pub fn switch_to(
        &mut self,
        target_uid: &str,
        session_id: Option<&str>,
        session_title: &str,
        interrupted_session_id: &str,
    ) -> (bool, String) {
        if self.config.dry_run {
            return (false, "Dry run: account switch was not performed.".to_string());
        }
        let edition = self.config.edition_value();
        let custom = self.config.custom_dir_opt().map(str::to_string);
        let custom_ref = custom.as_deref();
        let saved = accounts::get_saved_accounts(edition, custom_ref);
        let Some(target) = saved.iter().find(|a| a.uid == target_uid).cloned() else {
            return (
                false,
                format!("Account {target_uid} has no saved credentials."),
            );
        };
        let (current_uid, current_nick) = self.current_account();
        let target_email = if target.email.is_empty() {
            target_uid.to_string()
        } else {
            target.email.clone()
        };
        if current_uid == target_uid {
            return (false, format!("{target_email} is already the active account."));
        }

        let mut session_id = session_id.unwrap_or("").to_string();
        let mut session_title = session_title.to_string();
        if self.config.resume_session && session_id.is_empty() {
            if let Some(picked) = select_session_for_handoff(&current_uid, edition, custom_ref) {
                session_id = crate::db::json_str(&picked, "id");
                if session_title.is_empty() {
                    session_title = crate::db::json_str(&picked, "title");
                }
            }
        }

        let from_label = if current_nick.is_empty() {
            current_uid.clone()
        } else {
            current_nick.clone()
        };
        self.log(&format!("Switching account: {from_label} -> {target_email}"));
        if !session_id.is_empty() {
            let title = if session_title.is_empty() {
                session_id.clone()
            } else {
                session_title.clone()
            };
            self.log(&format!(
                "Resume target: {title} ({}...)",
                session_id.chars().take(8).collect::<String>()
            ));
        }

        // 1. Close the client so the DB and auth files are not locked.
        let (_killed, kill_msg) = process::kill_workbuddy_processes();
        self.log(&kill_msg);
        thread::sleep(Duration::from_millis(1200));

        // 2. Move the conversation before the new account starts.
        let mut handoff_msg = String::new();
        if !session_id.is_empty() {
            let ep = paths::resolve_edition_with_custom(edition, custom_ref);
            let mut handoff_logs: Vec<String> = Vec::new();
            let (ok, msg) = session::handoff_session(
                &ep,
                &session_id,
                target_uid,
                &mut |line| handoff_logs.push(line.to_string()),
            );
            for line in handoff_logs {
                self.log(&line);
            }
            self.log(&msg);
            if !ok {
                self.log("Handoff failed; switching anyway so the task is not blocked.");
            }
            handoff_msg = msg;
        }

        let desired_model = if self.config.mode_is_credit() {
            let edition = self.config.edition_value();
            let custom = self.config.custom_dir_opt().map(str::to_string);
            quota::paid_model_id(&self.config.model, edition, custom.as_deref())
                .unwrap_or_else(|| self.config.model.clone())
        } else {
            self.config.model.clone()
        };
        // 2b. Make the moved conversation use the mode's target model before
        // the new account starts (paid model in credit mode, free model
        // otherwise, including when resetting after a credit fallback).
        if !session_id.is_empty() {
            let ep = paths::resolve_edition_with_custom(edition, custom_ref);
            let model_name = quota::display_name_for(&desired_model, edition, custom_ref);
            let (ok, msg) =
                session::set_session_model(&ep, &session_id, &desired_model, &model_name);
            self.log(&msg);
            if !ok {
                self.log("Conversation model could not be updated; continuing with handoff.");
            }
        }

        // 3. Activate the target credentials + account snapshot.
        let activation = accounts::activate_account_files(target_uid, edition, custom_ref);
        if !activation.ok {
            self.log(&activation.message);
            if self.config.restart_app {
                let _ = process::launch_workbuddy("", &[], &[]);
            }
            return (false, activation.message);
        }
        let target_email = if activation.email.is_empty() {
            target_email
        } else {
            activation.email
        };

        // 4. Restart the client under the new account.
        let mut launched = true;
        let recently_active = !interrupted_session_id.is_empty()
            || (!session_id.is_empty() && self.session_recently_active(&session_id));
        let (launch_args, launch_env, can_continue) = build_launch_plan(
            &self.config,
            &session_id,
            interrupted_session_id,
            recently_active,
        );
        if !launch_args.is_empty() {
            self.log("The client will reopen the switched conversation.");
        }
        if !launch_env.is_empty() {
            self.log(&format!(
                "A follow-up message will be sent after the restart (debug port {}).",
                self.config.debug_port
            ));
        }
        if !session_id.is_empty() && !can_continue && self.config.auto_continue {
            self.log(
                "Auto-continue does not apply here (chat reopen disabled, \
                 another chat hit the limit, or the conversation was idle).",
            );
        }
        if self.config.restart_app {
            let (ok, launch_msg) = process::launch_workbuddy("", &launch_args, &launch_env);
            launched = ok;
            self.log(&launch_msg);
        } else {
            self.log("Restart is disabled; open the client manually to continue.");
        }

        // 5. Remember the switch for cooldown / rate limiting.
        let now = now_secs();
        self.state.last_switch.insert(target_uid.to_string(), now);
        self.state.history.push(json!({
            "ts": now,
            "from": current_uid,
            "to": target_uid,
            "session_id": session_id,
            "handoff": handoff_msg.contains("Handed off"),
        }));
        self.state.save();

        if launched && self.config.restart_app && can_continue && !session_id.is_empty() {
            let port = self.config.debug_port;
            self.start_continue_worker(&session_id, port);
        }

        let mut summary = format!("Switched to {target_email}.");
        if !session_id.is_empty() {
            if handoff_msg.contains("Handed off") {
                summary.push_str(&format!(
                    " Session {}... handed over.",
                    session_id.chars().take(8).collect::<String>()
                ));
            } else {
                summary.push_str(" Session handoff failed (see log).");
            }
        }
        if self.config.restart_app && !launched {
            summary.push_str(" WorkBuddy could not be restarted automatically.");
        }
        (true, summary)
    }

    /// Evaluate quota and perform at most one switch.
    pub fn run_once(&mut self) -> Value {
        let mut decision = self.evaluate();
        let action = decision
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        if action == "switch" {
            let reason = decision
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("Quota exhausted.")
                .to_string();
            self.log(&reason);
            if self.config.dry_run {
                let target_email = decision
                    .get("target_email")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let session_title = decision
                    .get("session")
                    .and_then(|s| s.get("title"))
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                self.log(&format!(
                    "Dry run: would switch to {target_email} and resume {session_title}"
                ));
            } else {
                let target_uid = decision
                    .get("target_uid")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let session_id = decision
                    .get("session")
                    .and_then(|s| s.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let session_title = decision
                    .get("session")
                    .and_then(|s| s.get("title"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let interrupted = decision
                    .get("interrupted_session_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let trigger = decision
                    .get("trigger")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let current_uid = decision
                    .get("current_uid")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let (ok, msg) = self.switch_to(
                    &target_uid,
                    session_id.as_deref(),
                    &session_title,
                    &interrupted,
                );
                if ok && trigger == "credit" && !current_uid.is_empty() {
                    self.state
                        .credit_exhausted
                        .insert(current_uid.clone(), now_secs());
                    self.state.using_credit.remove(&current_uid);
                    self.state.save();
                }
                decision["switch_ok"] = json!(ok);
                decision["switch_message"] = json!(msg);
                self.log(&msg);
            }
        } else if action == "use_credit" {
            let reason = decision
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("Free quota exhausted; using credits.")
                .to_string();
            self.log(&reason);
            if self.config.dry_run {
                let target_model = decision
                    .get("target_model_name")
                    .and_then(Value::as_str)
                    .unwrap_or("the paid model");
                self.log(&format!(
                    "Dry run: would switch this conversation to {target_model} using credits."
                ));
            } else {
                let target_model = decision
                    .get("target_model")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let target_model_name = decision
                    .get("target_model_name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let (ok, msg) = self.use_credit_for_session(
                    &target_model,
                    &target_model_name,
                    decision
                        .get("session")
                        .and_then(|s| s.get("id"))
                        .and_then(Value::as_str),
                    decision
                        .get("interrupted_session_id")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                );
                decision["switch_ok"] = json!(ok);
                decision["switch_message"] = json!(msg);
                self.log(&msg);
            }
        } else if action == "none" {
            let reason = decision
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("No eligible account.")
                .to_string();
            self.log(&reason);
        } else if self.config.dry_run {
            let reason = decision
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("No switch needed.")
                .to_string();
            self.log(&reason);
        }
        decision
    }

    // -------------------------------------------------------------- monitor

    /// Cheap fingerprint of the evidence the monitor reacts to.
    pub fn watch_key(&self) -> Option<String> {
        let edition = self.config.edition_value();
        let custom = self.config.custom_dir_opt();
        let events = quota::get_quota_events(&self.config.model, edition, custom, 2);
        let credit_events = quota::get_credit_events(&self.config.model, edition, custom, 2);
        let (uid, _) = self.current_account();
        let latest_ts = events.last().map(|e| e.ts_ms).unwrap_or(0.0);
        let latest_credit_ts = credit_events.last().map(|e| e.ts_ms).unwrap_or(0.0);
        let ep = paths::resolve_edition_with_custom(edition, custom);
        let snapshot_ns: u128 = fs::metadata(&ep.account_snapshot)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        Some(format!(
            "{uid}|{snapshot_ns}|{}|{latest_ts:.3}|{}|{latest_credit_ts:.3}",
            events.len(),
            credit_events.len()
        ))
    }
}

/// Shared helper used by the UI monitor thread.
pub fn shared_config(config: &RouterConfig) -> Arc<std::sync::Mutex<RouterConfig>> {
    Arc::new(std::sync::Mutex::new(config.clone()))
}

/// Convert a decision's candidate map for compact display.
pub fn decision_candidates(decision: &Value) -> Vec<Value> {
    decision
        .get("candidates")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// Return a copy of a saved account's display email.
pub fn saved_email(saved: &SavedAccount) -> String {
    if saved.email.is_empty() {
        saved.uid.clone()
    } else {
        saved.email.clone()
    }
}

/// Ensure a JSON object exists (helper for UI summaries).
pub fn empty_object() -> Map<String, Value> {
    Map::new()
}

/// Re-export so callers can check elapsed monotonic time for polling.
pub fn elapsed_secs(since: Instant) -> f64 {
    since.elapsed().as_secs_f64()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[test]
    fn config_sanitizes_and_roundtrips() {
        let defaults = RouterConfig::from_dict(&json!({}));
        assert_eq!(defaults, RouterConfig::default());
        assert_eq!(defaults.edition_value(), Edition::Intl);
        assert_eq!(defaults.custom_dir_opt(), None);
        assert_eq!(defaults.poll_interval_sec, DEFAULT_POLL_SEC);

        let cleaned = RouterConfig::from_dict(&json!({
            "edition": "CN",
            "custom_dir": "  /tmp/data  ",
            "model": "unknown-model",
            "poll_interval_sec": 1,
            "safety_margin": -5,
            "debug_port": 80
        }));
        assert_eq!(cleaned.edition, "domestic");
        assert_eq!(cleaned.edition_value(), Edition::Domestic);
        assert_eq!(cleaned.custom_dir_opt(), Some("/tmp/data"));
        assert_eq!(cleaned.model, "deepseek-v4.1-flash");
        assert_eq!(cleaned.poll_interval_sec, 10);
        assert_eq!(cleaned.safety_margin, 0);
        assert_eq!(cleaned.debug_port, 1024);

        let zero_port = RouterConfig::from_dict(&json!({"debug_port": 0, "poll_interval_sec": 0}));
        assert_eq!(zero_port.debug_port, 9333);
        assert_eq!(zero_port.poll_interval_sec, DEFAULT_POLL_SEC);

        let low_port = RouterConfig::from_dict(&json!({"debug_port": 100}));
        assert_eq!(low_port.debug_port, 1024);
        let high_port = RouterConfig::from_dict(&json!({"debug_port": 65535, "model": "hy4-flash-free"}));
        assert_eq!(high_port.debug_port, 65535);
        assert_eq!(high_port.model, "hy4-flash-free");

        let bad_edition = RouterConfig::from_dict(&json!({"edition": "mars"}));
        assert_eq!(bad_edition.edition, "intl");

        // New routing modes and credit opt-in account list.
        let defaults = RouterConfig::default();
        assert_eq!(defaults.mode, MODE_FREE_QUOTA);
        assert!(defaults.credit_uids.is_empty());
        assert_eq!(defaults.mode_label(), "Auto router on free quota");
        assert!(!defaults.uses_credits_for("uid1"));
        let credit_cfg = RouterConfig::from_dict(&json!({
            "mode": "credit",
            "credit_uids": [" uid1 ", "uid1", "", "uid2", 7]
        }));
        assert_eq!(credit_cfg.mode, MODE_CREDIT);
        assert!(credit_cfg.mode_is_credit());
        assert_eq!(credit_cfg.mode_label(), "Auto router on credit");
        assert_eq!(credit_cfg.credit_uids, vec!["uid1".to_string(), "uid2".to_string(), "7".to_string()]);
        assert!(credit_cfg.uses_credits_for("uid2"));
        assert_eq!(
            RouterConfig::from_dict(&json!({"mode": "nonsense"})).mode,
            MODE_FREE_QUOTA
        );

        let tmp = TempDir::new("router_config");
        let path = tmp.join("auto_router_config.json");
        let mut cfg = RouterConfig::default();
        cfg.edition = "domestic".to_string();
        cfg.custom_dir = " C:/data ".to_string();
        cfg.safety_margin = 2;
        cfg.max_switches_per_day = 4;
        cfg.dry_run = true;
        cfg.save_to(&path);
        let loaded = RouterConfig::load_from(&path);
        assert_eq!(loaded, cfg);
        assert_eq!(
            RouterConfig::load_from(&tmp.join("missing.json")),
            RouterConfig::default()
        );
    }

    #[test]
    fn state_persistence_and_daily_switch_count() {
        let tmp = TempDir::new("router_state");
        let path = tmp.join("state.json");
        assert_eq!(RouterState::load_from(&path).history.len(), 0);

        let now = Local::now().timestamp() as f64;
        let old = now - 2.0 * 86_400.0;
        let mut state = RouterState::default();
        state.last_switch.insert("uid1".to_string(), now);
        state.history = vec![
            json!({"ts": now, "to": "uid2"}),
            json!({"ts": now.to_string(), "to": "uid3"}),
            json!({"ts": now, "to": ""}),
            json!({"ts": now}),
            json!({"ts": old, "to": "uid4"}),
            json!({"ts": now + 5.0, "to": "uid5"}),
        ];
        assert_eq!(state.switch_count_today(), 3);
        assert_eq!(state.switch_count_last_day(), 3);

        state.save_to(&path);
        let loaded = RouterState::load_from(&path);
        assert_eq!(loaded.history.len(), 6);
        assert!((loaded.last_switch["uid1"] - now).abs() < 1e-6);
        assert_eq!(loaded.switch_count_today(), 3);

        // Credit tracking maps survive a state save/load roundtrip.
        let mut credit_state = RouterState::default();
        credit_state.using_credit.insert("uid1".to_string(), now);
        credit_state.credit_exhausted.insert("uid2".to_string(), now);
        credit_state.save_to(&path);
        let loaded = RouterState::load_from(&path);
        assert_eq!(loaded.using_credit.get("uid1"), Some(&now));
        assert_eq!(loaded.credit_exhausted.get("uid2"), Some(&now));

        // History is capped at 200 entries when saved.
        let mut big = RouterState::default();
        big.history = (0..250).map(|i| json!({"ts": i, "to": "x"})).collect();
        big.save_to(&path);
        let capped = RouterState::load_from(&path);
        assert_eq!(capped.history.len(), 200);
        assert_eq!(capped.history[0]["ts"], json!(50));
    }

    #[test]
    fn launch_plan_respects_restore_and_continue_rules() {
        let cfg = RouterConfig::default();
        let (args, env, cont) = build_launch_plan(&cfg, "abc-123", "abc-123", true);
        assert_eq!(args.len(), 1);
        assert!(args[0].ends_with("://chat/abc-123"));
        assert_eq!(env.len(), 1);
        assert_eq!(env[0].0, "WORKBUDDY_REMOTE_DEBUGGING_PORT");
        assert_eq!(env[0].1, "9333");
        assert!(cont);

        // Interrupted conversation differs -> no auto-continue.
        let (args, env, cont) = build_launch_plan(&cfg, "abc-123", "other", true);
        assert_eq!(args.len(), 1);
        assert!(env.is_empty());
        assert!(!cont);

        // Not recently active -> no auto-continue.
        let (_, env, cont) = build_launch_plan(&cfg, "abc-123", "abc-123", false);
        assert!(env.is_empty());
        assert!(!cont);

        // restore_chat off -> no deep link, no auto-continue.
        let mut no_restore = cfg.clone();
        no_restore.restore_chat = false;
        let (args, env, cont) = build_launch_plan(&no_restore, "abc-123", "abc-123", true);
        assert!(args.is_empty());
        assert!(env.is_empty());
        assert!(!cont);

        // auto_continue off -> deep link still passed, no debug env.
        let mut no_continue = cfg.clone();
        no_continue.auto_continue = false;
        let (args, env, cont) = build_launch_plan(&no_continue, "abc-123", "", true);
        assert_eq!(args.len(), 1);
        assert!(env.is_empty());
        assert!(!cont);

        // Empty session id -> nothing launched.
        let (args, env, cont) = build_launch_plan(&cfg, "", "", true);
        assert!(args.is_empty());
        assert!(env.is_empty());
        assert!(!cont);

        // Session ids are percent-encoded in the deep link.
        let (args, _, _) = build_launch_plan(&cfg, "a b/c", "a b/c", true);
        assert!(args[0].ends_with("://chat/a%20b%2Fc"));
    }

    #[test]
    fn small_router_helpers() {
        let decision = json!({"candidates": [{"uid": "u1"}, {"uid": "u2"}]});
        assert_eq!(decision_candidates(&decision).len(), 2);
        assert!(decision_candidates(&json!({})).is_empty());
        assert!(decision_candidates(&json!({"candidates": "nope"})).is_empty());

        let mut saved = SavedAccount {
            uid: "uid-1".to_string(),
            email: String::new(),
            uin: String::new(),
            mtime: 0.0,
            file: String::new(),
        };
        assert_eq!(saved_email(&saved), "uid-1");
        saved.email = "user@example.com".to_string();
        assert_eq!(saved_email(&saved), "user@example.com");

        assert!(empty_object().is_empty());
        assert!(elapsed_secs(Instant::now()) >= 0.0);
    }

    #[test]
    fn handoff_session_selection_and_fetch() {
        let tmp = TempDir::new("router_sessions");
        let custom = tmp.path().to_string_lossy().into_owned();
        let ep = paths::resolve_edition_with_custom(Edition::Intl, Some(&custom));
        std::fs::create_dir_all(ep.root.join("storage")).unwrap();
        let conn = rusqlite::Connection::open(&ep.db).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                user_id TEXT,
                title TEXT,
                custom_title TEXT,
                last_activity_at INTEGER,
                updated_at INTEGER,
                created_at INTEGER,
                deleted_at INTEGER
            );
            INSERT INTO sessions VALUES ('untitled-new','uid1','',NULL,500,0,0,NULL);
            INSERT INTO sessions VALUES ('titled-old','uid1','Older titled',NULL,300,0,0,NULL);
            INSERT INTO sessions VALUES ('deleted','uid1','Deleted',NULL,900,0,0,123);
            INSERT INTO sessions VALUES ('other','uid2','Other',NULL,800,0,0,NULL);",
        )
        .unwrap();
        drop(conn);

        let picked = select_session_for_handoff("uid1", Edition::Intl, Some(&custom)).unwrap();
        assert_eq!(picked["id"], json!("titled-old"));
        assert_eq!(picked["title"], json!("Older titled"));
        assert_eq!(picked["ts"].as_f64(), Some(300.0));
        assert!(select_session_for_handoff("", Edition::Intl, Some(&custom)).is_none());
        assert!(select_session_for_handoff("nobody", Edition::Intl, Some(&custom)).is_none());

        let row = fetch_session("titled-old", "uid1", Edition::Intl, Some(&custom)).unwrap();
        assert_eq!(row["title"], json!("Older titled"));
        assert_eq!(row["user_id"], json!("uid1"));
        assert!(fetch_session("other", "uid1", Edition::Intl, Some(&custom)).is_none());
        assert!(fetch_session("other", "", Edition::Intl, Some(&custom)).is_some());
        assert!(fetch_session("deleted", "uid1", Edition::Intl, Some(&custom)).is_none());
        assert!(fetch_session("", "uid1", Edition::Intl, Some(&custom)).is_none());
        assert!(fetch_session("nope", "uid1", Edition::Intl, Some(&custom)).is_none());
    }
}
