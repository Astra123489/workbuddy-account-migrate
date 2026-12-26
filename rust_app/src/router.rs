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
use crate::credits::{self, AccountCredit, CreditsClient};
use crate::migrate;
use crate::paths::{self, Edition};
use crate::process;
use crate::quota::{self, AccountQuota, ModelQuota, QuotaEvent};
use crate::session;

pub const DEFAULT_POLL_SEC: u64 = 60;
pub const DEFAULT_COOLDOWN_SEC: u64 = 300;
pub const DEFAULT_MAX_SWITCHES_PER_DAY: u64 = 0;
/// Accounts known to hold fewer credits than this are ignored for paid-credit
/// routing and for the free → paid fallback.
pub const DEFAULT_MIN_CREDIT_BALANCE: f64 = 10.0;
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

/// Render a credit threshold without a trailing `.0` for whole numbers.
fn format_credit_threshold(value: f64) -> String {
    if (value.fract()).abs() < 1e-9 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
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
    /// Minimum credit balance an account must have to be used for the paid
    /// model. Accounts known to hold fewer credits are skipped.
    pub min_credit_balance: f64,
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
            min_credit_balance: DEFAULT_MIN_CREDIT_BALANCE,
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
        if !cfg.min_credit_balance.is_finite() || cfg.min_credit_balance < 0.0 {
            cfg.min_credit_balance = DEFAULT_MIN_CREDIT_BALANCE;
        }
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

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&paths::router_config_file())
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| format!("could not encode router settings: {e}"))?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
        }
        fs::write(path, text).map_err(|e| format!("could not write {}: {e}", path.display()))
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
    /// UID -> epoch-ms when its conversation was moved back to the free model
    /// because no saved account had enough credits left.
    #[serde(default)]
    pub using_free: HashMap<String, f64>,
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
        let mut using_free = HashMap::new();
        if let Some(map) = data.get("using_free").and_then(Value::as_object) {
            for (k, v) in map {
                let ts = v
                    .as_f64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
                    .unwrap_or(0.0);
                if ts > 0.0 {
                    using_free.insert(k.clone(), ts);
                }
            }
        }
        Self {
            last_switch,
            history,
            using_credit,
            credit_exhausted,
            using_free,
        }
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&paths::router_state_file())
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let start = self.history.len().saturating_sub(200);
        let payload = json!({
            "last_switch": self.last_switch,
            "history": &self.history[start..],
            "using_credit": self.using_credit,
            "credit_exhausted": self.credit_exhausted,
            "using_free": self.using_free,
        });
        let text = serde_json::to_string_pretty(&payload)
            .map_err(|e| format!("could not encode router state: {e}"))?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
        }
        fs::write(path, text).map_err(|e| format!("could not write {}: {e}", path.display()))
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

pub type CreditBalanceProvider =
    Arc<dyn Fn(&[SavedAccount]) -> Vec<AccountCredit> + Send + Sync>;

/// How long one router instance reuses a live credit-balance snapshot.
/// The monitor polls every `poll_interval_sec` (default 60 s), so this keeps
/// at most one balance lookup per poll while a manual "Check Now" on a fresh
/// router always refetches.
pub const CREDIT_BALANCE_TTL: Duration = Duration::from_secs(45);

pub struct AccountRouter {
    pub config: RouterConfig,
    pub state: RouterState,
    pub logs: Vec<String>,
    pub last_events: Vec<QuotaEvent>,
    pub last_credit_events: Vec<QuotaEvent>,
    pub last_activation_ms: f64,
    credit_provider: Option<CreditBalanceProvider>,
    credit_cache: Option<(Instant, HashMap<String, AccountCredit>)>,
    /// Unit tests swap the disk-backed inputs for in-memory fixtures.
    #[cfg(test)]
    test_accounts: Option<Vec<AccountSnapshot>>,
    #[cfg(test)]
    test_current: Option<(String, String)>,
    #[cfg(test)]
    persist_state: bool,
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
            credit_provider: None,
            credit_cache: None,
            #[cfg(test)]
            test_accounts: None,
            #[cfg(test)]
            test_current: None,
            #[cfg(test)]
            persist_state: true,
        }
    }

    /// Override the live credit-balance source (used by offline tests).
    pub fn with_credit_provider(mut self, provider: CreditBalanceProvider) -> Self {
        self.credit_provider = Some(provider);
        self.credit_cache = None;
        self
    }

    /// Drop the cached balance snapshot so the next decision refetches it.
    pub fn invalidate_credit_cache(&mut self) {
        self.credit_cache = None;
    }

    fn fetch_live_credit_balances(&self, saved: &[SavedAccount]) -> Vec<AccountCredit> {
        if let Some(provider) = &self.credit_provider {
            return provider(saved);
        }
        if saved.is_empty() {
            return Vec::new();
        }
        let edition = self.config.edition_value();
        let custom = self.config.custom_dir_opt().map(str::to_string);
        CreditsClient::new(edition, custom.as_deref()).fetch_balances(saved)
    }

    /// Live credit balances keyed by uid, cached briefly for the monitor loop.
    fn live_credit_balances(&mut self) -> HashMap<String, AccountCredit> {
        if let Some((stamp, map)) = &self.credit_cache {
            if stamp.elapsed() < CREDIT_BALANCE_TTL {
                return map.clone();
            }
        }
        let saved = accounts::get_saved_accounts(
            self.config.edition_value(),
            self.config.custom_dir_opt(),
        );
        let map: HashMap<String, AccountCredit> = self
            .fetch_live_credit_balances(&saved)
            .into_iter()
            .map(|credit| (credit.uid.clone(), credit))
            .collect();
        self.credit_cache = Some((Instant::now(), map.clone()));
        map
    }

    fn save_state(&self) {
        #[cfg(test)]
        if !self.persist_state {
            return;
        }
        let _ = self.state.save();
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
        #[cfg(test)]
        if let Some((uid, nickname)) = &self.test_current {
            return (uid.clone(), nickname.clone());
        }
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

    /// Ignore caps that were copied in by a handed-off conversation. Applies
    /// to every model in the snapshot, not only the router's tracked one, so
    /// the header (which can show another model's free quota) sees the same
    /// state as the accounts table.
    pub fn drop_inherited_caps(&self, accounts: &mut [AccountSnapshot]) {
        for acc in accounts.iter_mut() {
            let last_switch = *self.state.last_switch.get(&acc.uid).unwrap_or(&0.0);
            if last_switch <= 0.0 {
                continue;
            }
            let activation_ms = last_switch * 1000.0;
            for state in acc.quota.models.values_mut() {
                if state.evidence != "quota-error" {
                    continue;
                }
                let Some(event_ts) = state.evidence_ts_ms else {
                    continue;
                };
                let cap_ms = state.cap_mtime_ms.unwrap_or(0.0);
                if cap_ms <= 0.0 {
                    continue;
                }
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
    }

    /// Saved accounts with their current quota snapshot.
    pub fn accounts(&mut self) -> Vec<AccountSnapshot> {
        #[cfg(test)]
        if let Some(list) = &self.test_accounts {
            return list.clone();
        }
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
        self.drop_inherited_caps(&mut result);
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
        let min_credit = self.config.min_credit_balance;
        let min_credit_text = format_credit_threshold(min_credit);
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

        // In free-quota routing a credit fallback is only meaningful while the
        // free quota is still exhausted; once it resets, allow a future
        // fallback.  In credit routing the mark means the account runs the
        // paid model, so keep it until the balance recovers or another account
        // takes over.
        if !credit_mode
            && self.state.using_credit.contains_key(&current_uid)
            && !free_needs_switch
        {
            self.state.using_credit.remove(&current_uid);
            self.save_state();
        }
        let using_credit = self.state.using_credit.contains_key(&current_uid);

        // Other accounts that still have free quota.  Cheap (cap files only),
        // and it tells us whether live credit balances are needed at all.
        let mut free_candidates: Vec<AccountSnapshot> = Vec::new();
        let mut free_skipped: Vec<String> = Vec::new();
        for acc in &accounts {
            if acc.uid == current_uid {
                continue;
            }
            let state = acc.model_state(&model);
            let rem = state.and_then(|s| s.remaining);
            if state.map(|s| s.is_capped).unwrap_or(false) {
                free_skipped.push(format!("{} (used up)", acc.email));
                continue;
            }
            if let Some(r) = rem {
                if r <= safety {
                    free_skipped.push(format!("{} (only {r} left)", acc.email));
                    continue;
                }
            }
            if !self.cooldown_ok(&acc.uid) {
                free_skipped.push(format!("{} (cooldown)", acc.email));
                continue;
            }
            free_candidates.push(acc.clone());
        }

        // Live credit balances are consulted only when credits decide the
        // outcome: credit routing, an active paid-credit fallback, an opted-in
        // fallback, a free quota that is exhausted on every account, or a
        // credit-exhausted 429 on the tracked model.
        let wants_credit_balance = credit_mode
            || using_credit
            || (paid_id.is_some()
                && (current_credit_exhausted
                    || (free_needs_switch
                        && (self.config.uses_credits_for(&current_uid)
                            || free_candidates.is_empty()))));
        let live_balances = if wants_credit_balance && !current_uid.is_empty() {
            self.live_credit_balances()
        } else {
            HashMap::new()
        };
        // Credits that came back (for example from a daily check-in) clear a
        // stale exhaustion mark so the account can be chosen again.
        let mut marks_changed = false;
        for credit in live_balances.values() {
            if credits::balance_is_positive(credit)
                && self.state.credit_exhausted.remove(&credit.uid).is_some()
            {
                marks_changed = true;
            }
        }
        if marks_changed {
            self.save_state();
        }
        let live_zero: Vec<String> = live_balances
            .values()
            .filter(|credit| credits::balance_is_zero(credit))
            .map(|credit| credit.uid.clone())
            .collect();
        // Accounts known to hold fewer than `min_credit_balance` credits.
        let below_min: Vec<String> = live_balances
            .values()
            .filter(|credit| credits::balance_below_minimum(credit, min_credit))
            .map(|credit| credit.uid.clone())
            .collect();
        let current_balance_zero = live_zero.iter().any(|uid| uid == &current_uid);
        let current_below_min = below_min.iter().any(|uid| uid == &current_uid);
        // Exact live balance of the current account when it is known to be
        // below the usable minimum (used in the decision reason).
        let current_balance_text: Option<String> = live_balances
            .get(&current_uid)
            .filter(|credit| credits::balance_below_minimum(credit, min_credit))
            .map(|credit| credit.balance.trim().to_string());
        let credit_marked = self.state.credit_exhausted.contains_key(&current_uid);

        // An account holding fewer credits than the configured minimum is not
        // usable for the paid model, exactly like one that hit a credit 429.
        let credit_exhausted = current_credit_exhausted
            || current_below_min
            || (credit_mode && credit_marked)
            || (using_credit && credit_marked && free_needs_switch);
        if credit_exhausted
            && !current_uid.is_empty()
            && !self.state.credit_exhausted.contains_key(&current_uid)
        {
            self.state
                .credit_exhausted
                .insert(current_uid.clone(), now_secs());
            self.save_state();
        }

        // "Moved back to free" only lasts while credits are still exhausted.
        if self.state.using_free.contains_key(&current_uid) && !credit_exhausted {
            self.state.using_free.remove(&current_uid);
            self.save_state();
        }
        let using_free = self.state.using_free.contains_key(&current_uid);

        let current_email = current
            .as_ref()
            .map(|c| c.email.clone())
            .filter(|e| !e.is_empty())
            .unwrap_or_else(|| current_nick.clone());

        // Other accounts that can run the paid model: not marked exhausted,
        // no live credit-exhaustion evidence and not known to hold fewer than
        // `min_credit_balance` credits.
        let mut credit_candidates: Vec<AccountSnapshot> = Vec::new();
        let mut credit_skipped: Vec<String> = Vec::new();
        for acc in &accounts {
            if acc.uid == current_uid {
                continue;
            }
            if self.state.credit_exhausted.contains_key(&acc.uid)
                || acc.quota.credit_exhausted
                || live_zero.iter().any(|uid| uid == &acc.uid)
            {
                credit_skipped.push(format!("{} (credits exhausted)", acc.email));
                continue;
            }
            if below_min.iter().any(|uid| uid == &acc.uid) {
                credit_skipped.push(format!(
                    "{} (fewer than {min_credit_text} credits)",
                    acc.email
                ));
                continue;
            }
            if !self.cooldown_ok(&acc.uid) {
                credit_skipped.push(format!("{} (cooldown)", acc.email));
                continue;
            }
            credit_candidates.push(acc.clone());
        }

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
            "credit_balance_zero": current_balance_zero,
            "min_credit_balance": min_credit,
            "using_credit": using_credit,
            "using_free": using_free,
            "candidates": [],
        });

        let set_stay = |base: &mut Value, action: &str, reason: String| {
            base["action"] = json!(action);
            base["reason"] = json!(reason);
        };
        // Shared wording for a credit-exhausted current account.
        let exhausted_reason = |pname: &str| -> String {
            if !current_credit_exhausted && !credit_marked {
                if let Some(balance) = &current_balance_text {
                    return format!(
                        "Credits exhausted for {pname} on {current_email} (balance {balance}, minimum {min_credit_text})."
                    );
                }
            }
            format!("Credits exhausted for {pname} on {current_email}.")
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

        // `trigger` drives post-action state updates in run_once: "credit"
        // marks the current account credit-exhausted, and `credit_target`
        // records whether the target conversation runs the paid model.
        let trigger: &'static str;
        let reason: String;
        let target_model_id: String;
        let target_model_name: String;
        let credit_target: bool;
        let candidates: Vec<AccountSnapshot>;
        let skipped: Vec<String>;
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
            if using_free && !free_needs_switch {
                set_stay(
                    &mut base,
                    "stay",
                    format!(
                        "Paid credits are exhausted; {current_email} is already using {model_name} free quota."
                    ),
                );
                return base;
            }
            if !credit_candidates.is_empty() {
                trigger = "credit";
                reason = exhausted_reason(&pname);
                target_model_id = pid;
                target_model_name = pname;
                credit_target = true;
                candidates = credit_candidates;
                skipped = credit_skipped;
                credit_trigger_event = self.latest_live_credit_event(now);
            } else {
                // Every account is short of credits: move back to the free
                // model when its free quota is available.
                let no_credit =
                    format!("No saved account has at least {min_credit_text} credits");
                if !free_needs_switch {
                    let interrupted = self.interrupted_session_id(now, true);
                    let session =
                        self.pick_session_to_move(&current_uid, edition, custom, &interrupted);
                    if let Some(session_value) = session {
                        base["action"] = json!("use_free");
                        base["trigger"] = json!("credit");
                        base["reason"] = json!(format!(
                            "{no_credit}; moving this conversation back to {model_name} free quota on {current_email}."
                        ));
                        base["target_uid"] = json!(current_uid);
                        base["target_email"] = json!(current_email);
                        base["target_model"] = json!(model);
                        base["target_model_name"] = json!(model_name);
                        base["session"] = session_value;
                        base["interrupted_session_id"] = json!(interrupted);
                        base["skipped"] = json!(credit_skipped);
                        base["credit_target"] = json!(false);
                        return base;
                    }
                }
                if !free_candidates.is_empty() {
                    trigger = "credit";
                    reason = format!(
                        "{no_credit}; switching to {model_name} free quota on another account."
                    );
                    target_model_id = model.clone();
                    target_model_name = model_name.clone();
                    credit_target = false;
                    candidates = free_candidates;
                    skipped = {
                        let mut v = credit_skipped.clone();
                        v.extend(free_skipped.clone());
                        v
                    };
                    credit_trigger_event = self.latest_live_credit_event(now);
                } else {
                    set_stay(
                        &mut base,
                        "none",
                        format!(
                            "{no_credit} and no saved account has {model_name} free quota left."
                        ),
                    );
                    base["trigger"] = json!("credit");
                    base["skipped"] = json!(credit_skipped);
                    return base;
                }
            }
        } else {
            // In free-quota routing the client can still be refused for the
            // tracked model when it falls back to paid credits and the
            // account's balance is empty: the log then carries a
            // `quota_balance_exhausted` 429 instead of a free-quota error.
            // Treat that as an exhausted account too, so the router rotates.
            let credit_blocked = !using_credit && current_credit_exhausted;
            if !free_needs_switch && !credit_blocked {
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
                    let pname = paid_name
                        .clone()
                        .unwrap_or_else(|| "the paid model".to_string());
                    let credit_reason = exhausted_reason(&pname);
                    if !credit_candidates.is_empty() {
                        trigger = "credit";
                        reason = credit_reason;
                        target_model_id = paid_id.clone().unwrap_or_else(|| model.clone());
                        target_model_name = paid_name.clone().unwrap_or_else(|| model_name.clone());
                        credit_target = true;
                        candidates = credit_candidates;
                        skipped = credit_skipped;
                        credit_trigger_event = self.latest_live_credit_event(now);
                    } else if !free_candidates.is_empty() {
                        trigger = "credit";
                        reason = format!(
                            "{credit_reason} No saved account has at least {min_credit_text} credits; switching to {model_name} free quota on another account."
                        );
                        target_model_id = model.clone();
                        target_model_name = model_name.clone();
                        credit_target = false;
                        candidates = free_candidates;
                        skipped = {
                            let mut v = credit_skipped.clone();
                            v.extend(free_skipped.clone());
                            v
                        };
                        credit_trigger_event = self.latest_live_credit_event(now);
                    } else {
                        set_stay(
                            &mut base,
                            "none",
                            format!(
                                "{credit_reason} No saved account has at least {min_credit_text} credits or {model_name} free quota left."
                            ),
                        );
                        base["trigger"] = json!("credit");
                        base["skipped"] = json!(credit_skipped);
                        return base;
                    }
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
                // Per-account opt-in: keep the login and use credits early,
                // unless the account is known to hold too few credits.
                let mut fallback_name = String::new();
                let mut low_credit_fallback = false;
                if self.config.uses_credits_for(&current_uid)
                    && paid_id.is_some()
                    && !credit_marked
                    && !current_credit_exhausted
                {
                    if current_below_min {
                        low_credit_fallback = true;
                    } else {
                        let pid = paid_id.clone().unwrap();
                        let pname = paid_name
                            .clone()
                            .unwrap_or_else(|| quota::display_name_for(&pid, edition, custom));
                        fallback_name = pname.clone();
                        let interrupted = self.interrupted_session_id(now, false);
                        let session =
                            self.pick_session_to_move(&current_uid, edition, custom, &interrupted);
                        if let Some(session_value) = session {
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
                            base["interrupted_session_id"] = json!(interrupted);
                            base["skipped"] = json!([]);
                            base["credit_target"] = json!(true);
                            return base;
                        }
                        // No conversation is available to switch to the paid
                        // model (resume is off and the 429 was not tied to a
                        // live chat): fall through and rotate accounts.
                    }
                }

                if !free_candidates.is_empty() {
                    trigger = "free_quota";
                    reason = if low_credit_fallback {
                        let pname = paid_name
                            .clone()
                            .unwrap_or_else(|| "paid credits".to_string());
                        format!(
                            "{model_name} free quota is exhausted on {current_email}; {pname} has fewer than {min_credit_text} credits, rotating accounts."
                        )
                    } else if !fallback_name.is_empty() {
                        format!(
                            "{model_name} free quota is exhausted on {current_email}; no conversation was found to switch to {fallback_name}, rotating accounts."
                        )
                    } else if credit_blocked {
                        format!(
                            "{model_name} was refused on {current_email} because its paid credits are exhausted; rotating accounts."
                        )
                    } else if capped {
                        let mut r =
                            format!("{model_name} reported a quota error on {current_email}");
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
                    credit_target = false;
                    candidates = free_candidates;
                    skipped = free_skipped;
                    credit_trigger_event = None;
                } else {
                    // Every saved account's free quota is exhausted: fall back
                    // to paid credits on an account with enough credits.
                    let Some(pid) = paid_id.clone() else {
                        set_stay(
                            &mut base,
                            "none",
                            format!(
                                "{model_name} free quota is exhausted on every saved account and no paid credit model is mapped."
                            ),
                        );
                        base["skipped"] = json!(free_skipped);
                        return base;
                    };
                    let pname = paid_name
                        .clone()
                        .unwrap_or_else(|| quota::display_name_for(&pid, edition, custom));
                    let current_can_pay =
                        !credit_marked && !current_credit_exhausted && !current_below_min;
                    if current_can_pay {
                        let interrupted = self.interrupted_session_id(now, false);
                        let session =
                            self.pick_session_to_move(&current_uid, edition, custom, &interrupted);
                        if let Some(session_value) = session {
                            base["action"] = json!("use_credit");
                            base["trigger"] = json!("free_quota");
                            base["reason"] = json!(format!(
                                "{model_name} free quota is exhausted on every saved account; switching this conversation to {pname} using credits on {current_email}."
                            ));
                            base["target_uid"] = json!(current_uid);
                            base["target_email"] = json!(current_email);
                            base["target_model"] = json!(pid);
                            base["target_model_name"] = json!(pname);
                            base["session"] = session_value;
                            base["interrupted_session_id"] = json!(interrupted);
                            base["skipped"] = json!(free_skipped);
                            base["credit_target"] = json!(true);
                            return base;
                        }
                    }
                    if !credit_candidates.is_empty() {
                        trigger = "free_quota";
                        reason = if current_can_pay {
                            format!(
                                "{model_name} free quota is exhausted on every saved account; no conversation was found to switch to {pname} on {current_email}, switching to another funded account."
                            )
                        } else if credit_blocked && !free_needs_switch {
                            format!(
                                "{model_name} was refused on {current_email} because its paid credits are exhausted; switching to a funded account for {pname}."
                            )
                        } else if current_below_min {
                            format!(
                                "{model_name} free quota is exhausted on every saved account; {current_email} has fewer than {min_credit_text} credits, switching to a funded account for {pname}."
                            )
                        } else {
                            format!(
                                "{model_name} free quota is exhausted on every saved account; {current_email} has no usable credits left, switching to a funded account for {pname}."
                            )
                        };
                        target_model_id = pid;
                        target_model_name = pname;
                        credit_target = true;
                        candidates = credit_candidates;
                        skipped = credit_skipped;
                        credit_trigger_event = None;
                    } else {
                        let reason = if credit_blocked && !free_needs_switch {
                            format!(
                                "{model_name} was refused on {current_email} because its paid credits are exhausted and no saved account has at least {min_credit_text} credits."
                            )
                        } else {
                            format!(
                                "{model_name} free quota is exhausted on every saved account and no account has at least {min_credit_text} credits."
                            )
                        };
                        set_stay(&mut base, "none", reason);
                        base["skipped"] = json!(credit_skipped);
                        return base;
                    }
                }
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

        let mut candidates = candidates;
        // Paid-credit targets rotate towards the least recently used account;
        // free-quota targets prefer the most remaining quota, then unknown
        // counts, then the least recently used account.
        let rank = |acc: &AccountSnapshot| -> (i32, f64, f64) {
            if credit_target {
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
            Self::latest_live_event(&self.last_events, now, self.last_activation_ms)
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
                        || self.state.credit_exhausted.contains_key(&a.uid)
                        || live_zero.iter().any(|uid| uid == &a.uid),
                })
            })
            .collect();

        base["action"] = json!("switch");
        base["trigger"] = json!(trigger);
        base["reason"] = json!(reason);
        base["credit_target"] = json!(credit_target);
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

    /// Conversation id of the newest live 429 in the current account window.
    fn interrupted_session_id(&self, now: f64, prefer_credit: bool) -> String {
        if prefer_credit {
            if let Some(event) = self.latest_live_credit_event(now) {
                return event.conversation_id;
            }
        }
        Self::latest_live_event(&self.last_events, now, self.last_activation_ms)
            .map(|e| e.conversation_id)
            .unwrap_or_default()
    }

    /// Pick the conversation to move for a same-account model switch.
    fn pick_session_to_move(
        &self,
        current_uid: &str,
        edition: Edition,
        custom: Option<&str>,
        interrupted: &str,
    ) -> Option<Value> {
        if !self.config.resume_session {
            return None;
        }
        if !interrupted.is_empty() {
            if let Some(session) = fetch_session(interrupted, current_uid, edition, custom) {
                return Some(session);
            }
        }
        select_session_for_handoff(current_uid, edition, custom)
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

    /// Launch plan for a conversation move.  When the prompt queue owns the
    /// in-flight turn, keep the debug port available so the queue can resume
    /// the conversation itself, and let the queue decide when to continue.
    fn launch_plan_for_move(
        &self,
        session_id: &str,
        interrupted_session_id: &str,
        recently_active: bool,
    ) -> (Vec<String>, Vec<(String, String)>, bool) {
        let (args, mut env, can_continue) = build_launch_plan(
            &self.config,
            session_id,
            interrupted_session_id,
            recently_active,
        );
        if crate::prompt_queue::queue_owns_turn()
            && env.is_empty()
            && !session_id.is_empty()
            && self.config.restore_chat
        {
            env = process::debug_env(self.config.debug_port);
        }
        (args, env, can_continue)
    }

    fn start_continue_worker(
        &mut self,
        session_id: &str,
        port: u16,
        model_id: &str,
        model_name: &str,
    ) {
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
        let model_id = model_id.to_string();
        let model_name = model_name.to_string();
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
            let (ok, message) = client_control::send_continue_prompt_on_model(
                &prompt,
                &sid,
                &model_id,
                &model_name,
                port,
                150.0,
                &mut log,
                &edition,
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
                "model": model_id,
                "ok": ok,
            }));
            let _ = state.save();
        });
    }

    /// After the client was relaunched on `model_id`, keep the moved
    /// conversation on that model even when no continue prompt is sent
    /// automatically (so a message typed by the user runs on the same model).
    fn start_model_guard(
        &mut self,
        session_id: &str,
        port: u16,
        model_id: &str,
        model_name: &str,
    ) {
        if session_id.trim().is_empty() || model_id.trim().is_empty() {
            return;
        }
        let sid = session_id.to_string();
        let model_id = model_id.to_string();
        let model_name = model_name.to_string();
        thread::spawn(move || {
            let mut log = |msg: &str| {
                append_router_log(msg);
            };
            let (ok, message) = client_control::ensure_conversation_model(
                &sid,
                &model_id,
                &model_name,
                port,
                120.0,
                &mut log,
            );
            if ok {
                append_router_log(&format!("Model guard: {message}"));
            } else {
                append_router_log(&format!("Model guard warning: {message}"));
            }
        });
    }

    /// Keep the WorkBuddy client's paid-line cap state in sync with the model
    /// the router just moved a conversation to.
    ///
    /// WorkBuddy treats a free model and its paid twin as one line and only
    /// keeps a conversation on the paid id while it believes the free line is
    /// rate-limited for the signed-in account. In credit mode the router wants
    /// the paid model to be used even when the new account's free quota is
    /// available, so the free line is marked as used up for that account;
    /// moving the conversation to the free model clears that mark again.
    fn sync_paid_line_cap(
        &mut self,
        ep: &paths::EditionPaths,
        account_uid: &str,
        model_id: &str,
        account_label: &str,
    ) {
        let edition = self.config.edition_value();
        let custom = self.config.custom_dir_opt().map(str::to_string);
        let Some((free_id, paid_id)) =
            quota::paid_line_for_model(model_id, edition, custom.as_deref())
        else {
            return;
        };
        let who = if account_label.trim().is_empty() {
            account_uid
        } else {
            account_label.trim()
        };
        if model_id.trim().eq_ignore_ascii_case(&paid_id) {
            let reset_at = now_ms() + crate::client_state::CREDIT_CAP_HORIZON_MS;
            match crate::client_state::mark_paid_line_cap(&ep.root, account_uid, &free_id, reset_at)
            {
                Ok(true) => self.log(&format!(
                    "Marked {free_id} free quota as used up for {who} so the conversation stays on {model_id} (credits)."
                )),
                Ok(false) => {}
                Err(err) => self.log(&format!(
                    "Could not mark {free_id} as used up for {who} in WorkBuddy's cap state: {err}"
                )),
            }
        } else {
            match crate::client_state::clear_paid_line_cap(&ep.root, account_uid, &free_id) {
                Ok(true) => self.log(&format!(
                    "Cleared the paid-line cap mark for {free_id} on {who}; the free quota is used again."
                )),
                Ok(false) => {}
                Err(err) => self.log(&format!(
                    "Could not clear the {free_id} cap mark for {who}: {err}"
                )),
            }
        }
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
        self.move_conversation_model(
            true,
            target_model,
            target_model_name,
            session_id,
            interrupted_session_id,
            true,
            false,
        )
    }

    /// Move a conversation back to the free model on the same account.
    ///
    /// Used when credit routing finds that no saved account has enough credits
    /// left and the current account still has free quota for the same model.
    pub fn use_free_for_session(
        &mut self,
        target_model: &str,
        target_model_name: &str,
        session_id: Option<&str>,
        interrupted_session_id: &str,
    ) -> (bool, String) {
        self.move_conversation_model(
            false,
            target_model,
            target_model_name,
            session_id,
            interrupted_session_id,
            true,
            false,
        )
    }

    /// Switch one conversation between free quota and paid credits because the
    /// user pressed the header's switch button.
    ///
    /// Unlike the router's credit fallbacks this never sends a continue prompt
    /// after the client restarts: the user is not recovering from a 429, so the
    /// conversation is only reopened on the other side of the paid line.
    pub fn switch_conversation_side(
        &mut self,
        to_paid: bool,
        target_model: &str,
        target_model_name: &str,
        session_id: &str,
    ) -> (bool, String) {
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return (
                false,
                "No conversation was found to switch models.".to_string(),
            );
        }
        self.move_conversation_model(
            to_paid,
            target_model,
            target_model_name,
            Some(session_id),
            "",
            false,
            true,
        )
    }

    /// Shared body of the credit/free conversation moves: close the client,
    /// persist the conversation's model, keep the client's paid-line cap state
    /// in sync, relaunch the client on the same conversation and make sure the
    /// reopened composer uses the target model.
    #[allow(clippy::too_many_arguments)]
    fn move_conversation_model(
        &mut self,
        to_paid: bool,
        target_model: &str,
        target_model_name: &str,
        session_id: Option<&str>,
        interrupted_session_id: &str,
        auto_continue_ok: bool,
        manual: bool,
    ) -> (bool, String) {
        if self.config.dry_run {
            let msg = if manual {
                "Dry run: the model switch was not performed."
            } else if to_paid {
                "Dry run: credit fallback was not performed."
            } else {
                "Dry run: free-model fallback was not performed."
            };
            return (false, msg.to_string());
        }
        let Some(session_id) = session_id.filter(|s| !s.trim().is_empty()) else {
            let msg = if manual {
                "No conversation was found to switch models."
            } else if to_paid {
                "No conversation was found to switch to paid credits."
            } else {
                "No conversation was found to move back to the free model."
            };
            return (false, msg.to_string());
        };
        if target_model.trim().is_empty() {
            let msg = if manual {
                "No target model is mapped for this conversation."
            } else if to_paid {
                "No paid credit model is mapped for the selected free model."
            } else {
                "No free model is configured for the credit fallback."
            };
            return (false, msg.to_string());
        }
        let edition = self.config.edition_value();
        let custom = self.config.custom_dir_opt().map(str::to_string);
        let custom_ref = custom.as_deref();
        let (current_uid, current_nick) = self.current_account();
        let ep = paths::resolve_edition_with_custom(edition, custom_ref);
        let display = if target_model_name.trim().is_empty() {
            quota::display_name_for(target_model, edition, custom_ref)
        } else {
            target_model_name.trim().to_string()
        };
        let side = if to_paid { "paid credits" } else { "free quota" };

        self.log(&format!(
            "Switching conversation {} to {display} using {side}.",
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
        // 2b. Keep WorkBuddy's paid-line cap state in sync: the client only
        // keeps the conversation on the paid model while it believes the free
        // line is rate-limited for this account; moving back to the free model
        // drops that mark again (restoring a genuine cap if one was active).
        self.sync_paid_line_cap(&ep, &current_uid, target_model, &current_nick);

        // 3. Restart the client and reopen the same conversation on the target side.
        let recently_active = auto_continue_ok
            && (!interrupted_session_id.is_empty()
                || self.session_recently_active(session_id));
        let (launch_args, launch_env, can_continue) =
            self.launch_plan_for_move(session_id, interrupted_session_id, recently_active);
        if !launch_args.is_empty() {
            self.log(&format!(
                "The client will reopen the conversation on the {} model.",
                if to_paid { "paid" } else { "free" }
            ));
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
            self.log(&format!(
                "Restart is disabled; open the client manually to continue on {}.",
                if to_paid { "credits" } else { "the free model" }
            ));
        }

        // 4. Remember which side this account is on.
        let now = now_secs();
        if !current_uid.is_empty() {
            if to_paid {
                self.state.using_credit.insert(current_uid.clone(), now);
                self.state.credit_exhausted.remove(&current_uid);
            } else {
                self.state.using_credit.remove(&current_uid);
                self.state.using_free.insert(current_uid.clone(), now);
            }
        }
        let mut event = json!({
            "ts": now,
            "event": if to_paid { "use_credit" } else { "use_free" },
            "uid": current_uid,
            "session_id": session_id,
            "to_model": target_model,
        });
        if manual {
            event["via"] = json!("header");
        }
        self.state.history.push(event);
        let _ = self.state.save();

        let continue_now = launched
            && self.config.restart_app
            && can_continue
            && !crate::prompt_queue::queue_owns_turn();
        if continue_now {
            self.start_continue_worker(session_id, self.config.debug_port, target_model, &display);
        } else if launched && self.config.restart_app {
            self.start_model_guard(session_id, self.config.debug_port, target_model, &display);
        }

        let mut summary = if to_paid {
            format!("Conversation switched to {display} using paid credits.")
        } else {
            format!("Conversation moved back to {display} free quota.")
        };
        if self.config.restart_app && !launched {
            summary.push_str(" WorkBuddy could not be restarted automatically.");
        }
        (true, summary)
    }

    /// Run a full account merge (sessions, groups, memory, connectors, cloud
    /// mapping) from the current account into the switch target.  Returns
    /// `(completed, message)`; `false` lets the caller fall back to the old
    /// single-conversation handoff.
    fn full_merge_for_switch(
        &mut self,
        ep: &paths::EditionPaths,
        current_uid: &str,
        target_uid: &str,
    ) -> (bool, String) {
        let mut merge_logs: Vec<String> = Vec::new();
        match migrate::run_account_migration(
            ep,
            current_uid,
            target_uid,
            true,
            &mut |line| merge_logs.push(line.to_string()),
        ) {
            Ok(summary) => {
                for line in &merge_logs {
                    self.log(line);
                }
                let msg = if summary.skipped {
                    "No account data needed merging.".to_string()
                } else {
                    format!(
                        "Full account merge completed: {} session(s), {} group(s), {} cloud mapping(s) removed. Backup: {}.",
                        summary.migrated_sessions,
                        summary.migrated_spaces,
                        summary.cloud_mappings_deleted,
                        summary.backup_tag
                    )
                };
                self.log(&msg);
                (true, msg)
            }
            Err(e) => {
                for line in &merge_logs {
                    self.log(line);
                }
                let msg = format!(
                    "Full account merge failed: {e}; falling back to single-conversation handoff."
                );
                self.log(&msg);
                (false, msg)
            }
        }
    }

    /// Hand off the session, switch credentials and restart WorkBuddy.
    pub fn switch_to(
        &mut self,
        target_uid: &str,
        session_id: Option<&str>,
        session_title: &str,
        interrupted_session_id: &str,
        target_model: &str,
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

        // 2. Full account merge before the new account starts: move every
        // session, group (merged by name), memory file and connector of the
        // old account into the target, like Full Account Merge does.  If the
        // merge fails, fall back to moving just the active conversation so the
        // switch is never blocked.
        let mut handoff_msg = String::new();
        let ep = paths::resolve_edition_with_custom(edition, custom_ref);
        let (merge_completed, merge_msg) =
            self.full_merge_for_switch(&ep, &current_uid, target_uid);

        if !merge_completed && !session_id.is_empty() {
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

        let desired_model = if !target_model.trim().is_empty() {
            target_model.trim().to_string()
        } else if self.config.mode_is_credit() {
            let edition = self.config.edition_value();
            let custom = self.config.custom_dir_opt().map(str::to_string);
            quota::paid_model_id(&self.config.model, edition, custom.as_deref())
                .unwrap_or_else(|| self.config.model.clone())
        } else {
            self.config.model.clone()
        };
        // 2b. Make the moved conversation use the requested target model before
        // the new account starts (the decision names the paid model for credit
        // targets and the free model otherwise).
        let model_name = quota::display_name_for(&desired_model, edition, custom_ref);
        if !session_id.is_empty() {
            let (ok, msg) =
                session::set_session_model(&ep, &session_id, &desired_model, &model_name);
            self.log(&msg);
            if !ok {
                self.log("Conversation model could not be updated; continuing with handoff.");
            }
        }
        // 2c. Credit targets must keep using the paid model on the new account
        // even when its free quota is available: mark the free line as used up
        // (free targets clear the mark instead).
        self.sync_paid_line_cap(&ep, target_uid, &desired_model, &target_email);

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
        let (launch_args, launch_env, can_continue) =
            self.launch_plan_for_move(&session_id, interrupted_session_id, recently_active);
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
            "handoff": merge_completed || handoff_msg.contains("Handed off"),
            "full_merge": merge_completed,
            "merge": merge_msg,
        }));
        let _ = self.state.save();

        let continue_now = launched
            && self.config.restart_app
            && can_continue
            && !session_id.is_empty()
            && !crate::prompt_queue::queue_owns_turn();
        if continue_now {
            let port = self.config.debug_port;
            self.start_continue_worker(&session_id, port, &desired_model, &model_name);
        } else if launched && self.config.restart_app && !session_id.is_empty() {
            self.start_model_guard(&session_id, self.config.debug_port, &desired_model, &model_name);
        }

        let mut summary = format!("Switched to {target_email}.");
        if merge_completed {
            summary.push_str(&format!(" {merge_msg}"));
        } else if !session_id.is_empty() {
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
                let target_model = decision
                    .get("target_model")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let credit_target = decision
                    .get("credit_target")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let (ok, msg) = self.switch_to(
                    &target_uid,
                    session_id.as_deref(),
                    &session_title,
                    &interrupted,
                    &target_model,
                );
                if ok {
                    let now = now_secs();
                    if trigger == "credit" && !current_uid.is_empty() {
                        self.state
                            .credit_exhausted
                            .insert(current_uid.clone(), now);
                        self.state.using_credit.remove(&current_uid);
                    }
                    // Remember whether the new active account runs the paid
                    // model (credits) or the free model.
                    self.state.using_free.remove(&target_uid);
                    if credit_target {
                        self.state.using_credit.insert(target_uid.clone(), now);
                    } else {
                        self.state.using_credit.remove(&target_uid);
                    }
                    let _ = self.state.save();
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
        } else if action == "use_free" {
            let reason = decision
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("Credits exhausted; moving back to the free model.")
                .to_string();
            self.log(&reason);
            if self.config.dry_run {
                let target_model = decision
                    .get("target_model_name")
                    .and_then(Value::as_str)
                    .unwrap_or("the free model");
                self.log(&format!(
                    "Dry run: would move this conversation back to {target_model} free quota."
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
                let (ok, msg) = self.use_free_for_session(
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
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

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
        assert_eq!(defaults.min_credit_balance, DEFAULT_MIN_CREDIT_BALANCE);
        assert_eq!(defaults.mode_label(), "Auto router on free quota");
        assert!(!defaults.uses_credits_for("uid1"));
        let credit_cfg = RouterConfig::from_dict(&json!({
            "mode": "credit",
            "credit_uids": [" uid1 ", "uid1", "", "uid2", 7],
            "min_credit_balance": 25
        }));
        assert_eq!(credit_cfg.mode, MODE_CREDIT);
        assert!(credit_cfg.mode_is_credit());
        assert_eq!(credit_cfg.min_credit_balance, 25.0);
        assert_eq!(credit_cfg.mode_label(), "Auto router on credit");
        assert_eq!(credit_cfg.credit_uids, vec!["uid1".to_string(), "uid2".to_string(), "7".to_string()]);
        assert!(credit_cfg.uses_credits_for("uid2"));
        assert_eq!(
            RouterConfig::from_dict(&json!({"mode": "nonsense"})).mode,
            MODE_FREE_QUOTA
        );
        assert_eq!(
            RouterConfig::from_dict(&json!({"min_credit_balance": -5})).min_credit_balance,
            DEFAULT_MIN_CREDIT_BALANCE
        );
        assert_eq!(
            RouterConfig::from_dict(&json!({"min_credit_balance": 0})).min_credit_balance,
            0.0
        );

        let tmp = TempDir::new("router_config");
        let path = tmp.join("auto_router_config.json");
        let mut cfg = RouterConfig::default();
        cfg.edition = "domestic".to_string();
        cfg.custom_dir = " C:/data ".to_string();
        cfg.safety_margin = 2;
        cfg.max_switches_per_day = 4;
        cfg.dry_run = true;
        cfg.save_to(&path).unwrap();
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

        state.save_to(&path).unwrap();
        let loaded = RouterState::load_from(&path);
        assert_eq!(loaded.history.len(), 6);
        assert!((loaded.last_switch["uid1"] - now).abs() < 1e-6);
        assert_eq!(loaded.switch_count_today(), 3);

        // Credit tracking maps survive a state save/load roundtrip.
        let mut credit_state = RouterState::default();
        credit_state.using_credit.insert("uid1".to_string(), now);
        credit_state.credit_exhausted.insert("uid2".to_string(), now);
        credit_state.using_free.insert("uid3".to_string(), now);
        credit_state.save_to(&path).unwrap();
        let loaded = RouterState::load_from(&path);
        assert_eq!(loaded.using_credit.get("uid1"), Some(&now));
        assert_eq!(loaded.credit_exhausted.get("uid2"), Some(&now));
        assert_eq!(loaded.using_free.get("uid3"), Some(&now));

        // History is capped at 200 entries when saved.
        let mut big = RouterState::default();
        big.history = (0..250).map(|i| json!({"ts": i, "to": "x"})).collect();
        big.save_to(&path).unwrap();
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

    #[test]
    fn switch_full_merge_moves_everything_to_target() {
        let tmp = TempDir::new("router_full_merge");
        let custom = tmp.path().to_string_lossy().into_owned();
        let ep = paths::resolve_edition_with_custom(Edition::Intl, Some(&custom));
        std::fs::create_dir_all(ep.root.join("storage")).unwrap();
        std::fs::create_dir_all(&ep.memory_dir).unwrap();
        std::fs::write(ep.memory_dir.join("cur_memory.md"), "cur memory").unwrap();
        let conn = rusqlite::Connection::open(&ep.db).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY, user_id TEXT, title TEXT, custom_title TEXT,
                model TEXT, last_activity_at INTEGER, updated_at INTEGER,
                created_at INTEGER, deleted_at INTEGER, space_id TEXT
            );
            CREATE TABLE spaces (id TEXT PRIMARY KEY, user_id TEXT NOT NULL, name TEXT NOT NULL);
            CREATE TABLE space_folders (space_id TEXT NOT NULL, path TEXT NOT NULL, PRIMARY KEY (space_id, path));
            INSERT INTO sessions VALUES ('s1','cur','Chat A',NULL,'deepseek-v4.1-flash',10,0,0,NULL,'sp1');
            INSERT INTO sessions VALUES ('s2','cur','Chat B',NULL,'deepseek-v4.1-flash',20,0,0,NULL,'sp2');
            INSERT INTO sessions VALUES ('t1','target','Existing',NULL,'deepseek-v4.1-flash',30,0,0,NULL,'sp3');
            INSERT INTO spaces VALUES ('sp1','cur','Macro Wheel');
            INSERT INTO spaces VALUES ('sp2','cur','Only Cur');
            INSERT INTO spaces VALUES ('sp3','target','Macro Wheel');
            INSERT INTO space_folders VALUES ('sp1','G:/mw');
            INSERT INTO space_folders VALUES ('sp3','G:/mw');",
        )
        .unwrap();
        drop(conn);

        let (mut router, _) = test_router_in(
            MODE_FREE_QUOTA,
            vec![
                test_snapshot("cur", true, false),
                test_snapshot("target", false, false),
            ],
            vec![],
            &custom,
            true,
        );
        let (ok, msg) = router.full_merge_for_switch(&ep, "cur", "target");
        assert!(ok, "{msg}");
        assert!(msg.contains("Full account merge completed"), "{msg}");

        let conn = rusqlite::Connection::open(&ep.db).unwrap();
        let cur_sessions: i64 = conn
            .query_row("SELECT COUNT(*) FROM sessions WHERE user_id='cur'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cur_sessions, 0);
        let target_sessions: i64 = conn
            .query_row("SELECT COUNT(*) FROM sessions WHERE user_id='target'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(target_sessions, 3);
        let macro_groups: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM spaces WHERE lower(name)='macro wheel'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(macro_groups, 1);
        let cur_groups: i64 = conn
            .query_row("SELECT COUNT(*) FROM spaces WHERE user_id='cur'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cur_groups, 0);
        assert!(ep.memory_dir.join("target_memory.md").exists());
        let logs = router.take_logs().join("\n");
        assert!(logs.contains("Full account merge completed"), "{logs}");
    }

    #[test]
    fn credit_target_marks_the_free_line_used_up_and_free_target_clears_it() {
        let tmp = TempDir::new("router_paid_line_cap");
        let custom = tmp.path().to_string_lossy().into_owned();
        let ep = paths::resolve_edition_with_custom(Edition::Intl, Some(&custom));
        let scoped = ep
            .root
            .join("storage")
            .join("user-target-personal")
            .join("scoped")
            .join("scope1");
        std::fs::create_dir_all(&scoped).unwrap();
        std::fs::write(scoped.join("model-rate-limit-cap.json"), "{}").unwrap();

        let (mut router, _) = test_router_in(
            MODE_CREDIT,
            vec![test_snapshot("target", false, false)],
            vec![],
            &custom,
            true,
        );
        // A credit target is the paid model: the account's free line must count
        // as used up so the client keeps using credits when free quota exists.
        router.sync_paid_line_cap(&ep, "target", "deepseek-v4.1-flash-sg", "target@example.com");
        assert!(crate::client_state::has_paid_line_cap(
            &ep.root,
            "target",
            "deepseek-v4.1-flash"
        ));
        let logs = router.take_logs().join("\n");
        assert!(
            logs.contains("Marked deepseek-v4.1-flash free quota as used up for target@example.com"),
            "{logs}"
        );

        // Moving the conversation to the free model clears the mark again.
        router.sync_paid_line_cap(&ep, "target", "deepseek-v4.1-flash", "target@example.com");
        assert!(!crate::client_state::has_paid_line_cap(
            &ep.root,
            "target",
            "deepseek-v4.1-flash"
        ));
        let logs = router.take_logs().join("\n");
        assert!(logs.contains("Cleared the paid-line cap mark for deepseek-v4.1-flash"), "{logs}");
    }

    #[test]
    fn manual_header_switch_guards_and_never_auto_continues() {
        let tmp = TempDir::new("router_manual_switch");
        let custom = tmp.path().to_string_lossy().into_owned();
        let (mut router, _) = test_router_in(
            MODE_FREE_QUOTA,
            vec![test_snapshot("cur", false, false)],
            vec![],
            &custom,
            true,
        );
        // No conversation: refused before touching the client.
        let (ok, msg) = router.switch_conversation_side(true, "deepseek-v4.1-flash-sg", "", "");
        assert!(!ok);
        assert_eq!(msg, "No conversation was found to switch models.");

        // Dry run: refused without killing or relaunching the client.
        router.config.dry_run = true;
        let (ok, msg) = router.switch_conversation_side(true, "deepseek-v4.1-flash-sg", "", "sid-1");
        assert!(!ok);
        assert_eq!(msg, "Dry run: the model switch was not performed.");

        // The manual switch passes `recently_active = false`, so even with
        // auto-continue enabled a reopened conversation never gets a
        // "Continue from where you left off" prompt (only the model guard).
        let cfg = RouterConfig {
            auto_continue: true,
            restore_chat: true,
            ..RouterConfig::default()
        };
        let (_, env, can_continue) =
            build_launch_plan(&cfg, "sid-1", "", false);
        assert!(!can_continue, "manual switches must not auto-continue");
        assert!(env.is_empty());
        let (_, _, router_continue) = build_launch_plan(&cfg, "sid-1", "sid-1", true);
        assert!(router_continue, "router fallbacks keep auto-continue");
    }

    fn test_snapshot(uid: &str, capped: bool, credit_exhausted: bool) -> AccountSnapshot {
        let mut models = BTreeMap::new();
        models.insert(
            "deepseek-v4.1-flash".to_string(),
            ModelQuota {
                name: "DeepSeek-V4.1-Flash".to_string(),
                is_capped: capped,
                status: if capped { "exhausted" } else { "available" }.to_string(),
                status_str: String::new(),
                remaining: None,
                reset_at: None,
                reset_friendly: None,
                reset_dt_str: None,
                cap_present: capped,
                cap_mtime_ms: None,
                evidence: String::new(),
                evidence_ts_ms: None,
            },
        );
        AccountSnapshot {
            uid: uid.to_string(),
            email: format!("{uid}@example.com"),
            mtime: 1.0,
            is_current: uid == "cur",
            quota: AccountQuota {
                uid: uid.to_string(),
                is_capped: capped,
                status: String::new(),
                status_str: String::new(),
                reset_friendly: None,
                reset_dt_str: None,
                models,
                credit_exhausted,
                credit_evidence_ts_ms: None,
            },
        }
    }

    fn test_credit(uid: &str, balance: &str, ok: bool) -> AccountCredit {
        AccountCredit {
            uid: uid.to_string(),
            email: format!("{uid}@example.com"),
            balance: balance.to_string(),
            balance_ok: ok,
            balance_error: if ok { String::new() } else { "lookup failed".to_string() },
            is_paid: None,
            subscription: String::new(),
            checked_in_today: None,
            checkin_active: None,
            checkin_state: String::new(),
            checkin_message: String::new(),
            checkin_credit: String::new(),
            streak_days: None,
            daily_credit: None,
        }
    }

    fn test_router(
        mode: &str,
        accounts: Vec<AccountSnapshot>,
        credits: Vec<AccountCredit>,
    ) -> (AccountRouter, Arc<AtomicUsize>) {
        test_router_in(mode, accounts, credits, "", false)
    }

    fn test_router_in(
        mode: &str,
        accounts: Vec<AccountSnapshot>,
        credits: Vec<AccountCredit>,
        custom_dir: &str,
        resume_session: bool,
    ) -> (AccountRouter, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let mut cfg = RouterConfig::default();
        cfg.mode = mode.to_string();
        cfg.resume_session = resume_session;
        cfg.cooldown_sec = 0;
        cfg.custom_dir = custom_dir.to_string();
        let mut router =
            AccountRouter::new(cfg).with_credit_provider(Arc::new(move |_saved| {
                counter.fetch_add(1, Ordering::SeqCst);
                credits.clone()
            }));
        router.state = RouterState::default();
        router.persist_state = false;
        router.test_current = Some(("cur".to_string(), "cur@example.com".to_string()));
        router.test_accounts = Some(accounts);
        (router, calls)
    }

    #[test]
    fn drop_inherited_caps_applies_to_every_model_in_the_snapshot() {
        let (mut router, _) = test_router("free_quota", vec![], vec![]);
        // "acc" became active at t=4s; the 429 behind its cap file happened at
        // t=1s and the client rewrote the file at t=5s (a copied-in cap).
        router.state.last_switch.insert("acc".to_string(), 4.0);
        let mut acc = test_snapshot("acc", true, false);
        let mut base_model = acc.quota.models["deepseek-v4.1-flash"].clone();
        base_model.is_capped = true;
        base_model.status = "exhausted".to_string();
        base_model.evidence = "quota-error".to_string();
        base_model.evidence_ts_ms = Some(1_000.0);
        base_model.cap_mtime_ms = Some(5_000.0);
        for key in ["deepseek-v4.1-flash", "kimi-k3.2-flash"] {
            acc.quota.models.insert(key.to_string(), base_model.clone());
        }
        // "other" was already active when its 429 happened: a genuine cap.
        router.state.last_switch.insert("other".to_string(), 1.0);
        let mut other = test_snapshot("other", true, false);
        let state = other.quota.models.get_mut("deepseek-v4.1-flash").unwrap();
        state.evidence = "quota-error".to_string();
        state.evidence_ts_ms = Some(1_000.0);
        state.cap_mtime_ms = Some(5_000.0);

        let mut accounts = vec![acc, other];
        router.drop_inherited_caps(&mut accounts);
        for key in ["deepseek-v4.1-flash", "kimi-k3.2-flash"] {
            let state = &accounts[0].quota.models[key];
            assert!(!state.is_capped, "{key}: {state:?}");
            assert_eq!(state.status, "available");
            assert_eq!(state.evidence, "inherited-cap");
        }
        let kept = &accounts[1].quota.models["deepseek-v4.1-flash"];
        assert!(kept.is_capped);
        assert_eq!(kept.evidence, "quota-error");
    }

    fn session_fixture_dir(name: &str) -> TempDir {
        let tmp = TempDir::new(name);
        let custom = tmp.path().to_string_lossy().into_owned();
        let ep = paths::resolve_edition_with_custom(Edition::Intl, Some(&custom));
        std::fs::create_dir_all(ep.root.join("storage")).unwrap();
        let conn = rusqlite::Connection::open(&ep.db).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY, user_id TEXT, title TEXT, custom_title TEXT,
                model TEXT, last_activity_at INTEGER, updated_at INTEGER,
                created_at INTEGER, deleted_at INTEGER
            );
            INSERT INTO sessions VALUES ('cur-session','cur','Credit chat',NULL,'deepseek-v4.1-flash',9000000000000,0,0,NULL);",
        )
        .unwrap();
        tmp
    }

    #[test]
    fn credit_mode_zero_balance_triggers_switch() {
        let accounts = vec![
            test_snapshot("cur", false, false),
            test_snapshot("rich", false, false),
            test_snapshot("broke", false, false),
        ];
        let credits = vec![
            test_credit("cur", "0", true),
            test_credit("rich", "25.5", true),
            test_credit("broke", "0", true),
        ];
        let (mut router, calls) = test_router(MODE_CREDIT, accounts, credits);

        let decision = router.evaluate();
        assert_eq!(decision["action"], json!("switch"));
        assert_eq!(decision["trigger"], json!("credit"));
        assert_eq!(decision["target_uid"], json!("rich"));
        assert_eq!(decision["credit_balance_zero"], json!(true));
        assert_eq!(decision["credit_exhausted"], json!(true));
        assert_ne!(decision["target_model"], json!("deepseek-v4.1-flash"));
        assert!(decision["reason"].as_str().unwrap().contains("balance 0"));
        let skipped = decision["skipped"].as_array().unwrap();
        assert!(skipped.iter().any(|s| s.as_str().unwrap().contains("broke@example.com")));
        assert!(router.state.credit_exhausted.contains_key("cur"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn credit_mode_failed_balance_lookup_does_not_trigger() {
        let accounts = vec![test_snapshot("cur", false, false), test_snapshot("other", false, false)];
        let credits = vec![test_credit("cur", "", false), test_credit("other", "10", true)];
        let (mut router, _) = test_router(MODE_CREDIT, accounts, credits);

        let decision = router.evaluate();
        assert_eq!(decision["action"], json!("stay"));
        assert_eq!(decision["credit_balance_zero"], json!(false));
        assert!(decision["reason"]
            .as_str()
            .unwrap()
            .contains("No credit exhaustion reported"));
    }

    #[test]
    fn credit_mode_positive_balance_clears_stale_mark() {
        let accounts = vec![test_snapshot("cur", false, false), test_snapshot("other", false, false)];
        let credits = vec![test_credit("cur", "14.5", true), test_credit("other", "0", true)];
        let (mut router, _) = test_router(MODE_CREDIT, accounts, credits);
        router.state.credit_exhausted.insert("cur".to_string(), 123.0);

        let decision = router.evaluate();
        assert_eq!(decision["action"], json!("stay"));
        assert!(!router.state.credit_exhausted.contains_key("cur"));
    }

    #[test]
    fn credit_mode_below_minimum_balance_counts_as_exhausted() {
        let accounts = vec![
            test_snapshot("cur", false, false),
            test_snapshot("rich", false, false),
            test_snapshot("low", false, false),
        ];
        let credits = vec![
            test_credit("cur", "5", true),
            test_credit("rich", "50", true),
            test_credit("low", "9", true),
        ];
        let (mut router, _) = test_router(MODE_CREDIT, accounts, credits);

        let decision = router.evaluate();
        assert_eq!(decision["action"], json!("switch"));
        assert_eq!(decision["trigger"], json!("credit"));
        assert_eq!(decision["target_uid"], json!("rich"));
        assert_eq!(decision["credit_exhausted"], json!(true));
        let reason = decision["reason"].as_str().unwrap();
        assert!(
            reason.contains("balance 5") && reason.contains("minimum 10"),
            "{reason}"
        );
        let skipped = decision["skipped"].as_array().unwrap();
        assert!(skipped
            .iter()
            .any(|s| s.as_str().unwrap().contains("fewer than 10 credits")));
    }

    #[test]
    fn free_quota_mode_skips_balance_lookup_without_credit_use() {
        let accounts = vec![test_snapshot("cur", false, false), test_snapshot("other", false, false)];
        let credits = vec![test_credit("cur", "0", true), test_credit("other", "0", true)];
        let (mut router, calls) = test_router(MODE_FREE_QUOTA, accounts, credits);

        let decision = router.evaluate();
        assert_eq!(decision["action"], json!("stay"));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(decision["reason"]
            .as_str()
            .unwrap()
            .contains("No quota error reported"));
    }

    #[test]
    fn free_quota_using_credit_zero_balance_switches() {
        let accounts = vec![
            test_snapshot("cur", true, false),
            test_snapshot("other", false, false),
        ];
        let credits = vec![test_credit("cur", "0", true), test_credit("other", "8", true)];
        let (mut router, _) = test_router(MODE_FREE_QUOTA, accounts, credits);
        router.state.using_credit.insert("cur".to_string(), now_secs());

        let decision = router.evaluate();
        assert_eq!(decision["action"], json!("switch"));
        assert_eq!(decision["trigger"], json!("credit"));
        assert_eq!(decision["target_uid"], json!("other"));
        assert_eq!(decision["target_model"], json!("deepseek-v4.1-flash"));
        assert!(decision["reason"].as_str().unwrap().contains("balance 0"));
        assert!(router.state.credit_exhausted.contains_key("cur"));
    }

    #[test]
    fn free_mode_credit_429_on_tracked_model_rotates_accounts() {
        // The client fell back to paid credits for the tracked free model and
        // was refused with quota_balance_exhausted (no free-quota cap file was
        // written), so the snapshot still looks available.
        let accounts = vec![
            test_snapshot("cur", false, true),
            test_snapshot("other", false, false),
        ];
        let credits = vec![
            test_credit("cur", "0", true),
            test_credit("other", "40", true),
        ];
        let (mut router, _) = test_router(MODE_FREE_QUOTA, accounts, credits);

        let decision = router.evaluate();
        assert_eq!(decision["action"], json!("switch"));
        assert_eq!(decision["trigger"], json!("free_quota"));
        assert_eq!(decision["target_uid"], json!("other"));
        assert_eq!(decision["target_model"], json!("deepseek-v4.1-flash"));
        assert!(decision["reason"]
            .as_str()
            .unwrap()
            .contains("paid credits are exhausted"));
    }

    #[test]
    fn free_mode_credit_429_without_free_candidates_switches_to_funded_account() {
        let accounts = vec![
            test_snapshot("cur", false, true),
            test_snapshot("rich", true, false),
        ];
        let credits = vec![
            test_credit("cur", "0", true),
            test_credit("rich", "40", true),
        ];
        let (mut router, _) = test_router(MODE_FREE_QUOTA, accounts, credits);

        let decision = router.evaluate();
        assert_eq!(decision["action"], json!("switch"));
        assert_eq!(decision["trigger"], json!("free_quota"));
        assert_eq!(decision["target_uid"], json!("rich"));
        assert_eq!(decision["target_model"], json!("deepseek-v4.1-flash-sg"));
        assert_eq!(decision["credit_target"], json!(true));
    }

    #[test]
    fn credit_mode_keeps_using_credit_mark_when_free_quota_is_available() {
        let accounts = vec![
            test_snapshot("cur", false, false),
            test_snapshot("rich", false, false),
        ];
        let credits = vec![
            test_credit("cur", "50", true),
            test_credit("rich", "40", true),
        ];
        let (mut router, _) = test_router(MODE_CREDIT, accounts, credits);
        router.state.using_credit.insert("cur".to_string(), now_secs());

        let decision = router.evaluate();
        assert_eq!(decision["action"], json!("stay"));
        assert_eq!(decision["using_credit"], json!(true));
        assert!(router.state.using_credit.contains_key("cur"));
    }

    #[test]
    fn free_quota_opt_in_zero_balance_rotates_instead_of_fallback() {
        let accounts = vec![
            test_snapshot("cur", true, false),
            test_snapshot("other", false, false),
        ];
        let credits = vec![test_credit("cur", "0", true), test_credit("other", "8", true)];
        let (mut router, _) = test_router(MODE_FREE_QUOTA, accounts.clone(), credits.clone());
        router.config.credit_uids = vec!["cur".to_string()];

        let decision = router.evaluate();
        assert_eq!(decision["action"], json!("switch"));
        assert_eq!(decision["trigger"], json!("free_quota"));
        assert_eq!(decision["target_uid"], json!("other"));
        assert_eq!(decision["target_model"], json!("deepseek-v4.1-flash"));
        assert!(decision["reason"]
            .as_str()
            .unwrap()
            .contains("fewer than 10 credits, rotating accounts"));

        // A funded account still tries the paid-model fallback first.
        let funded = vec![test_credit("cur", "12", true), test_credit("other", "8", true)];
        let (mut funded_router, _) = test_router(MODE_FREE_QUOTA, accounts, funded);
        funded_router.config.credit_uids = vec!["cur".to_string()];
        let decision = funded_router.evaluate();
        assert_eq!(decision["action"], json!("switch"));
        assert_eq!(decision["trigger"], json!("free_quota"));
        assert!(decision["reason"]
            .as_str()
            .unwrap()
            .contains("no conversation was found"));
    }

    #[test]
    fn free_mode_all_quota_gone_uses_credits_on_current_account() {
        let tmp = session_fixture_dir("router_global_fallback");
        let custom = tmp.path().to_string_lossy().into_owned();
        let accounts = vec![
            test_snapshot("cur", true, false),
            test_snapshot("other", true, false),
        ];
        let credits = vec![
            test_credit("cur", "50", true),
            test_credit("other", "3", true),
        ];
        let (mut router, _) = test_router_in(MODE_FREE_QUOTA, accounts, credits, &custom, true);

        let decision = router.evaluate();
        assert_eq!(decision["action"], json!("use_credit"));
        assert_eq!(decision["trigger"], json!("free_quota"));
        assert_eq!(decision["target_uid"], json!("cur"));
        assert_eq!(decision["target_model"], json!("deepseek-v4.1-flash-sg"));
        assert_eq!(decision["credit_target"], json!(true));
        assert_eq!(decision["session"]["id"], json!("cur-session"));
        assert!(decision["reason"]
            .as_str()
            .unwrap()
            .contains("every saved account"));
    }

    #[test]
    fn free_mode_all_quota_gone_rotates_to_funded_account() {
        let tmp = session_fixture_dir("router_global_rotate");
        let custom = tmp.path().to_string_lossy().into_owned();
        let accounts = vec![
            test_snapshot("cur", true, false),
            test_snapshot("rich", true, false),
            test_snapshot("broke", true, false),
        ];
        let credits = vec![
            test_credit("cur", "4", true),
            test_credit("rich", "40", true),
            test_credit("broke", "2", true),
        ];
        let (mut router, _) = test_router_in(MODE_FREE_QUOTA, accounts, credits, &custom, true);

        let decision = router.evaluate();
        assert_eq!(decision["action"], json!("switch"));
        assert_eq!(decision["trigger"], json!("free_quota"));
        assert_eq!(decision["target_uid"], json!("rich"));
        assert_eq!(decision["target_model"], json!("deepseek-v4.1-flash-sg"));
        assert_eq!(decision["credit_target"], json!(true));
        let reason = decision["reason"].as_str().unwrap();
        assert!(reason.contains("fewer than 10 credits"), "{reason}");
        let skipped = decision["skipped"].as_array().unwrap();
        assert!(skipped
            .iter()
            .any(|s| s.as_str().unwrap().contains("broke@example.com")));
    }

    #[test]
    fn free_mode_all_quota_gone_without_credits_reports_none() {
        let accounts = vec![
            test_snapshot("cur", true, false),
            test_snapshot("other", true, false),
        ];
        let credits = vec![
            test_credit("cur", "4", true),
            test_credit("other", "3", true),
        ];
        let (mut router, _) = test_router(MODE_FREE_QUOTA, accounts, credits);

        let decision = router.evaluate();
        assert_eq!(decision["action"], json!("none"));
        assert!(decision["reason"]
            .as_str()
            .unwrap()
            .contains("at least 10 credits"));
    }

    #[test]
    fn credit_mode_all_balances_low_moves_back_to_free_on_same_account() {
        let tmp = session_fixture_dir("router_back_to_free");
        let custom = tmp.path().to_string_lossy().into_owned();
        let accounts = vec![
            test_snapshot("cur", false, false),
            test_snapshot("other", false, false),
        ];
        let credits = vec![
            test_credit("cur", "0", true),
            test_credit("other", "4", true),
        ];
        let (mut router, _) = test_router_in(MODE_CREDIT, accounts, credits, &custom, true);

        let decision = router.evaluate();
        assert_eq!(decision["action"], json!("use_free"));
        assert_eq!(decision["trigger"], json!("credit"));
        assert_eq!(decision["target_uid"], json!("cur"));
        assert_eq!(decision["target_model"], json!("deepseek-v4.1-flash"));
        assert_eq!(decision["credit_target"], json!(false));
        assert_eq!(decision["session"]["id"], json!("cur-session"));
        let reason = decision["reason"].as_str().unwrap();
        assert!(reason.contains("No saved account has at least 10 credits"), "{reason}");
        assert!(reason.contains("moving this conversation back"), "{reason}");

        // Loop prevention: while credits stay exhausted the router stays on
        // free quota instead of restarting the client again.
        router.state.using_free.insert("cur".to_string(), now_secs());
        router.invalidate_credit_cache();
        let again = router.evaluate();
        assert_eq!(again["action"], json!("stay"));
        assert!(again["reason"].as_str().unwrap().contains("already using"));
    }

    #[test]
    fn credit_mode_all_balances_low_rotates_to_free_quota_account() {
        let accounts = vec![
            test_snapshot("cur", true, false),
            test_snapshot("other", false, false),
        ];
        let credits = vec![
            test_credit("cur", "0", true),
            test_credit("other", "3", true),
        ];
        let (mut router, _) = test_router(MODE_CREDIT, accounts, credits);

        let decision = router.evaluate();
        assert_eq!(decision["action"], json!("switch"));
        assert_eq!(decision["trigger"], json!("credit"));
        assert_eq!(decision["target_uid"], json!("other"));
        assert_eq!(decision["target_model"], json!("deepseek-v4.1-flash"));
        assert_eq!(decision["credit_target"], json!(false));
        assert!(decision["reason"]
            .as_str()
            .unwrap()
            .contains("free quota on another account"));
    }

    #[test]
    fn credit_mode_recovers_after_balance_tops_up() {
        let accounts = vec![
            test_snapshot("cur", false, false),
            test_snapshot("other", false, false),
        ];
        let credits = vec![
            test_credit("cur", "30", true),
            test_credit("other", "0", true),
        ];
        let (mut router, _) = test_router(MODE_CREDIT, accounts, credits);
        router.state.credit_exhausted.insert("cur".to_string(), 123.0);
        router.state.using_free.insert("cur".to_string(), 123.0);

        let decision = router.evaluate();
        assert_eq!(decision["action"], json!("stay"));
        assert!(!router.state.credit_exhausted.contains_key("cur"));
        assert!(!router.state.using_free.contains_key("cur"));
    }
}
