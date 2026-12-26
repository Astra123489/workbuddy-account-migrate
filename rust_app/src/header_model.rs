//! Header model indicator: which model the open conversation runs on and
//! whether that is the free daily quota or paid credits, plus the target of
//! the header's free <-> credits switch button and why it may be disabled.
//!
//! The resolution is a pure function over a cheap probe snapshot (live
//! composer state read over the client debug port, or the account's latest
//! conversation from WorkBuddy's database, or the router's configured model),
//! the current account's credit balance, the client's per-account cap state
//! and the router's account snapshot.

use crate::client_state;
use crate::credits;
use crate::db;
use crate::paths::{self, Edition};
use crate::quota;
use crate::router::AccountSnapshot;
use std::path::Path;

/// Where the resolved model id came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelSource {
    /// The running client's composer (debug port reachable).
    Live,
    /// The account's latest conversation in WorkBuddy's database.
    Database,
    /// The auto router's configured model (no conversation found).
    RouterConfig,
}

/// Live composer state of the open conversation, read over CDP.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LiveComposer {
    /// Real conversation id of the open chat; empty for a new/unsaved chat.
    pub conversation_id: String,
    /// Model id the composer's draft selection shows.
    pub model: String,
    /// Runtime model id the client resolved for the next send.
    pub runtime: String,
    /// True while the agent is generating in the visible conversation.
    pub streaming: bool,
}

/// The account's latest conversation row (same pick as the router's handoff).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LatestConversation {
    pub id: String,
    pub title: String,
    pub model: String,
    pub ts_ms: f64,
}

/// What one header probe found.
#[derive(Debug, Clone, Default)]
pub struct HeaderProbe {
    pub live: Option<LiveComposer>,
    pub latest: Option<LatestConversation>,
    /// Title of the live open conversation when it is not the latest row.
    pub live_title: String,
}

/// Current account's paid-credit balance.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CreditInfo {
    /// True when the balance is known (a successful fetch).
    pub known: bool,
    pub balance: f64,
    pub error: String,
}

/// Free daily quota state of the account for the model's free line.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FreeState {
    /// True when the state is known (the client's cap state or the router's
    /// account snapshot has data for this model on the current account).
    pub known: bool,
    /// The free quota is used up (genuine cap, not Quest's credit-mode mark).
    pub exhausted: bool,
    /// When the free quota resets (epoch ms), when known.
    pub reset_at_ms: Option<f64>,
    /// Friendly reset label ("Tomorrow, 01:30"), when known.
    pub reset_text: Option<String>,
}

/// The free/paid pair of the selected model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaidLine {
    pub free_id: String,
    pub paid_id: String,
    /// Display name of the model without any "(Credits)" suffix.
    pub base_name: String,
    /// Display name of the paid side (used for the switch target).
    pub paid_name: String,
}

/// Everything the header needs to draw the model block.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HeaderModel {
    pub source: ModelSource,
    /// Conversation the switch acts on (empty when none is known).
    pub session_id: String,
    pub session_title: String,
    /// Resolved model id (free or paid side of the line).
    pub model_id: String,
    /// Display name shown in the header (without a "(Credits)" suffix).
    pub model_name: String,
    /// Free/paid pair when the model belongs to a paid line.
    pub paid_line: Option<PaidLine>,
    /// True when the conversation currently runs on the paid (credits) model.
    pub on_paid: bool,
    pub free: FreeState,
    pub credits: CreditInfo,
    /// WorkBuddy is generating in the visible conversation.
    pub streaming: bool,
    /// Why the switch button is disabled; `None` when it can be pressed.
    pub blocked: Option<String>,
    /// Model id the switch button moves the conversation to.
    pub target_id: String,
    /// Display name of the switch target.
    pub target_name: String,
}

impl Default for ModelSource {
    fn default() -> Self {
        ModelSource::RouterConfig
    }
}

impl HeaderModel {
    /// True when the conversation runs on the free model of a paid line.
    pub fn on_free(&self) -> bool {
        self.paid_line.is_some() && !self.on_paid
    }

    /// True when the switch button is available and can be pressed.
    pub fn can_switch(&self) -> bool {
        self.paid_line.is_some() && self.blocked.is_none() && !self.target_id.is_empty()
    }

    /// Free-quota availability of the selected model on the current account,
    /// the same state the Auto Router accounts table shows for that model:
    /// `Some(true)` available, `Some(false)` exhausted, `None` while unknown.
    pub fn free_available(&self) -> Option<bool> {
        if !self.free.known {
            return None;
        }
        Some(!self.free.exhausted)
    }

    /// Hover text for the header's account availability pill.
    pub fn account_quota_tip(&self) -> String {
        let model = if self.model_name.trim().is_empty() {
            self.model_id.trim()
        } else {
            self.model_name.trim()
        };
        match self.free_available() {
            Some(true) => format!("Free quota for {model} is available on this account."),
            Some(false) => match &self.free.reset_text {
                Some(reset) => format!(
                    "Free quota for {model} is exhausted on this account \u{b7} resets {reset}."
                ),
                None => format!("Free quota for {model} is exhausted on this account."),
            },
            None => format!("Free quota state for {model} is not known yet."),
        }
    }
}

/// Inputs for [`resolve`].
pub struct HeaderInputs<'a> {
    pub edition: Edition,
    pub custom_dir: Option<&'a str>,
    /// Edition root (holds `storage/` with the client's cap state).
    pub root: &'a Path,
    pub account_uid: &'a str,
    pub probe: &'a HeaderProbe,
    /// Auto router's tracked model (free key).
    pub router_model: &'a str,
    pub router_credit_mode: bool,
    pub credits: CreditInfo,
    /// Router account snapshot of the current account (free-quota fallback).
    pub snapshot: Option<&'a AccountSnapshot>,
    pub dry_run: bool,
    /// A header switch is currently running.
    pub switching: bool,
    pub now_ms: f64,
}

fn short(text: &str, limit: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= limit {
        flat
    } else {
        let mut out: String = flat.chars().take(limit.saturating_sub(1)).collect();
        out.push('\u{2026}');
        out
    }
}

/// Resolve the header model block from the probe snapshot and account state.
pub fn resolve(input: &HeaderInputs) -> HeaderModel {
    let custom = input.custom_dir;

    // 1. Which model is selected, and for which conversation?
    let mut source = ModelSource::RouterConfig;
    let mut model_id = String::new();
    let mut session_id = String::new();
    let mut session_title = String::new();
    let mut streaming = false;

    if let Some(live) = input.probe.live.as_ref() {
        let live_model = if !live.runtime.trim().is_empty() {
            live.runtime.trim()
        } else {
            live.model.trim()
        };
        if !live_model.is_empty() {
            source = ModelSource::Live;
            model_id = live_model.to_string();
            session_id = live.conversation_id.trim().to_string();
            streaming = live.streaming;
            if !session_id.is_empty() {
                session_title = match input.probe.latest.as_ref() {
                    Some(latest) if latest.id == session_id => latest.title.clone(),
                    _ => input.probe.live_title.clone(),
                };
            }
        }
    }
    if model_id.is_empty() {
        if let Some(latest) = input
            .probe
            .latest
            .as_ref()
            .filter(|row| !row.model.trim().is_empty())
        {
            source = ModelSource::Database;
            model_id = latest.model.trim().to_string();
            session_id = latest.id.trim().to_string();
            session_title = latest.title.clone();
        }
    }
    if model_id.is_empty() {
        source = ModelSource::RouterConfig;
        let configured = input.router_model.trim();
        model_id = if configured.is_empty() {
            "auto".to_string()
        } else {
            configured.to_string()
        };
        if input.router_credit_mode {
            if let Some(paid) = quota::paid_model_id(&model_id, input.edition, custom) {
                model_id = paid;
            }
        }
    }

    // 2. Free/paid pair of the model.
    let paid_line = quota::paid_line_for_model(&model_id, input.edition, custom).map(
        |(free_id, paid_id)| {
            let base_name = quota::display_name_for(&free_id, input.edition, custom);
            let paid_name = quota::display_name_for(&paid_id, input.edition, custom);
            PaidLine {
                free_id,
                paid_id,
                base_name,
                paid_name,
            }
        },
    );
    let on_paid = paid_line
        .as_ref()
        .map(|line| line.paid_id.eq_ignore_ascii_case(model_id.trim()))
        .unwrap_or(false);
    let model_name = match &paid_line {
        Some(line) => line.base_name.clone(),
        None => quota::display_name_for(&model_id, input.edition, custom),
    };

    // 3. Free-quota state of the account for the selected model's free line.
    //    Follows the Auto Router accounts & credits table (the router's
    //    account snapshot: cap files matched to 429 log events, caps the
    //    router dropped as inherited from a handed-off conversation, live
    //    429s and caps synced from other machines) whenever the snapshot has
    //    this model.  The client's own cap file is only the fallback while the
    //    snapshot has no entry yet, plus one case the snapshot cannot see: a
    //    genuine cap Quest's credit-mode mark overwrote, which the client's
    //    sidecar still remembers.
    let mut free = FreeState::default();
    let free_id = paid_line
        .as_ref()
        .map(|line| line.free_id.clone())
        .or_else(|| quota::free_model_key(&model_id, input.edition, custom));
    if let Some(free_id) = free_id.filter(|id| !id.trim().is_empty()) {
        let snapshot_key = quota::free_model_key(&free_id, input.edition, custom)
            .unwrap_or_else(|| free_id.trim().to_ascii_lowercase());
        let snapshot_model = input
            .snapshot
            .and_then(|snap| snap.quota.models.get(&snapshot_key));
        // Same rule as the table's quota state label.
        let snap_capped = snapshot_model
            .map(|m| m.is_capped || m.status == "exhausted")
            .unwrap_or(false);
        let snap_reset = if snap_capped {
            snapshot_model.and_then(|m| m.reset_at)
        } else {
            None
        };
        let snap_reset_text = if snap_capped {
            snapshot_model.and_then(|m| m.reset_friendly.clone())
        } else {
            None
        };
        let reading = client_state::read_free_line(input.root, input.account_uid, &free_id);
        // A genuine cap hidden under Quest's credit-mode mark: the quota
        // scanner skips marked entries, so only the client sidecar knows it.
        let preserved_genuine = reading
            .as_ref()
            .map(|state| state.quest_marked && state.genuinely_exhausted)
            .unwrap_or(false);
        free.known = snapshot_model.is_some() || reading.is_some();
        if snapshot_model.is_some() {
            // The router dropped this account's cap as inherited (it was copied
            // in from the previous account's 429). A local cap pointing at a
            // different reset is a new cap this account earned itself.
            let inherited_reset = snapshot_model
                .filter(|m| m.evidence == "inherited-cap")
                .and_then(|m| m.reset_at);
            let newer_local_cap = inherited_reset
                .map(|old_reset| {
                    reading
                        .as_ref()
                        .map(|state| {
                            state.genuinely_exhausted
                                && state
                                    .reset_at_ms
                                    .map(|local| (local - old_reset).abs() > 1000.0)
                                    .unwrap_or(false)
                        })
                        .unwrap_or(false)
                })
                .unwrap_or(false);
            if snap_capped {
                free.exhausted = true;
                free.reset_at_ms = snap_reset.or_else(|| {
                    reading
                        .as_ref()
                        .filter(|state| state.genuinely_exhausted)
                        .and_then(|state| state.reset_at_ms)
                });
            } else if preserved_genuine || newer_local_cap {
                free.exhausted = true;
                free.reset_at_ms = reading
                    .as_ref()
                    .and_then(|state| state.reset_at_ms)
                    .or(snap_reset);
            }
        } else if let Some(state) = reading {
            free.exhausted = state.genuinely_exhausted;
            free.reset_at_ms = if state.genuinely_exhausted {
                state.reset_at_ms
            } else {
                None
            };
        }
        if free.exhausted {
            free.reset_text = free
                .reset_at_ms
                .filter(|ms| *ms > input.now_ms)
                .and_then(|ms| quota::friendly_reset(Some(ms)))
                .or(snap_reset_text);
        }
    }

    // 4. Switch target and why the button may be disabled.
    let mut target_id = String::new();
    let mut target_name = String::new();
    let mut blocked: Option<String> = None;
    if let Some(line) = &paid_line {
        if on_paid {
            target_id = line.free_id.clone();
            target_name = quota::display_name_for(&line.free_id, input.edition, custom);
        } else {
            target_id = line.paid_id.clone();
            target_name = line.paid_name.clone();
        }
        if input.switching {
            blocked = Some("Switching the conversation model\u{2026}".to_string());
        } else if input.dry_run {
            blocked = Some(
                "Dry run is on in Auto Router settings \u{2014} turn it off to switch models."
                    .to_string(),
            );
        } else if session_id.is_empty() {
            blocked = Some(
                "No conversation to switch yet \u{2014} open a chat or send a message first."
                    .to_string(),
            );
        } else if streaming {
            blocked = Some(
                "WorkBuddy is still answering \u{2014} switch when this turn finishes.".to_string(),
            );
        } else if input.account_uid.trim().is_empty() {
            blocked = Some("No active account detected.".to_string());
        } else if on_paid {
            if free.exhausted {
                blocked = Some(match &free.reset_text {
                    Some(reset) => format!("Free quota exhausted \u{b7} resets {reset}"),
                    None => "Free quota exhausted on this account.".to_string(),
                });
            }
        } else if !input.credits.known {
            blocked = Some(if input.credits.error.trim().is_empty() {
                "Checking paid credits\u{2026}".to_string()
            } else {
                format!("Paid credits unavailable: {}", short(&input.credits.error, 60))
            });
        } else if input.credits.balance <= 0.0 {
            blocked = Some("No paid credits on this account.".to_string());
        }
    }

    HeaderModel {
        source,
        session_id,
        session_title,
        model_id,
        model_name,
        paid_line,
        on_paid,
        free,
        credits: input.credits.clone(),
        streaming,
        blocked,
        target_id,
        target_name,
    }
}

/// Latest conversation row of `uid` (same ordering as the router's handoff
/// pick: titled conversations first, then newest activity).
pub fn latest_conversation(
    uid: &str,
    edition: Edition,
    custom_dir: Option<&str>,
) -> Option<LatestConversation> {
    let uid = uid.trim();
    if uid.is_empty() {
        return None;
    }
    let ep = paths::resolve_edition_with_custom(edition, custom_dir);
    if !ep.db.exists() {
        return None;
    }
    let conn = db::open_ro(&ep.db).ok()?;
    let sql = "SELECT id, COALESCE(custom_title, title, '') AS title, \
               COALESCE(model, '') AS model, \
               COALESCE(last_activity_at, updated_at, created_at, 0) AS ts \
               FROM sessions \
               WHERE user_id = ?1 AND (deleted_at IS NULL OR deleted_at < 0) \
               ORDER BY CASE WHEN TRIM(COALESCE(custom_title, title, '')) = '' THEN 1 ELSE 0 END, \
                        COALESCE(last_activity_at, updated_at, created_at, 0) DESC \
               LIMIT 1";
    let mut stmt = conn.prepare(sql).ok()?;
    let mut rows = stmt
        .query_map([uid], |row| {
            Ok(LatestConversation {
                id: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                title: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                model: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                ts_ms: row.get::<_, Option<f64>>(3)?.unwrap_or(0.0),
            })
        })
        .ok()?;
    let row = rows.next()?.ok()?;
    if row.id.trim().is_empty() {
        return None;
    }
    Some(row)
}

/// Convert the current account's credit entry into [`CreditInfo`].
pub fn credit_info(credit: Option<&credits::AccountCredit>) -> CreditInfo {
    match credit {
        Some(entry) if entry.balance_ok => CreditInfo {
            known: true,
            balance: credits::balance_value(entry).unwrap_or(0.0),
            error: String::new(),
        },
        Some(entry) => CreditInfo {
            known: false,
            balance: 0.0,
            error: entry.balance_error.clone(),
        },
        None => CreditInfo::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client_state::{mark_paid_line_cap, CREDIT_CAP_HORIZON_MS};
    use crate::quota::{AccountQuota, ModelQuota};
    use crate::testutil::TempDir;
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::fs;

    const UID: &str = "5fc2c209-39b3-4f0d-ba2c-239f4b3b0421";
    const FREE: &str = "deepseek-v4.1-flash";
    const PAID: &str = "deepseek-v4.1-flash-sg";

    fn fixture(name: &str, cap_json: &str) -> (TempDir, String) {
        let dir = TempDir::new(name);
        let scoped = dir
            .path()
            .join("storage")
            .join(format!("user-{UID}-personal"))
            .join("scoped")
            .join("c7389fe09fa872c0");
        fs::create_dir_all(&scoped).unwrap();
        if !cap_json.is_empty() {
            fs::write(scoped.join(client_state::CAP_FILE_NAME), cap_json).unwrap();
        }
        let custom = dir.path().to_string_lossy().into_owned();
        (dir, custom)
    }

    fn live(model: &str, runtime: &str) -> HeaderProbe {
        HeaderProbe {
            live: Some(LiveComposer {
                conversation_id: "conv-1".to_string(),
                model: model.to_string(),
                runtime: runtime.to_string(),
                streaming: false,
            }),
            latest: None,
            live_title: String::new(),
        }
    }

    fn inputs<'a>(
        dir: &'a TempDir,
        custom: &'a str,
        probe: &'a HeaderProbe,
        credits: CreditInfo,
    ) -> HeaderInputs<'a> {
        HeaderInputs {
            edition: Edition::Intl,
            custom_dir: Some(custom),
            root: dir.path(),
            account_uid: UID,
            probe,
            router_model: FREE,
            router_credit_mode: false,
            credits,
            snapshot: None,
            dry_run: false,
            switching: false,
            now_ms: 1_800_000_000_000.0,
        }
    }

    fn known(balance: f64) -> CreditInfo {
        CreditInfo {
            known: true,
            balance,
            error: String::new(),
        }
    }

    fn snapshot_with(
        model_key: &str,
        is_capped: bool,
        status: &str,
        reset_at: Option<f64>,
        reset_friendly: Option<&str>,
        evidence: &str,
    ) -> AccountSnapshot {
        let mut models = BTreeMap::new();
        models.insert(
            model_key.to_string(),
            ModelQuota {
                name: "DeepSeek-V4.1-Flash".to_string(),
                is_capped,
                status: status.to_string(),
                status_str: if is_capped {
                    "Exhausted".to_string()
                } else {
                    "Available".to_string()
                },
                remaining: None,
                reset_at,
                reset_friendly: reset_friendly.map(str::to_string),
                reset_dt_str: None,
                cap_present: is_capped,
                cap_mtime_ms: None,
                evidence: evidence.to_string(),
                evidence_ts_ms: None,
            },
        );
        AccountSnapshot {
            uid: UID.to_string(),
            email: "a@b.c".to_string(),
            mtime: 0.0,
            is_current: true,
            quota: AccountQuota {
                uid: UID.to_string(),
                is_capped,
                status: status.to_string(),
                status_str: String::new(),
                reset_friendly: None,
                reset_dt_str: None,
                models,
                credit_exhausted: false,
                credit_evidence_ts_ms: None,
            },
        }
    }

    fn snapshot(
        model_key: &str,
        is_capped: bool,
        status: &str,
        reset_at: Option<f64>,
        reset_friendly: Option<&str>,
    ) -> AccountSnapshot {
        snapshot_with(model_key, is_capped, status, reset_at, reset_friendly, "none")
    }

    #[test]
    fn live_model_on_the_free_side_offers_the_paid_switch() {
        let (dir, custom) = fixture("hm_free", "");
        let probe = live(FREE, FREE);
        let model = resolve(&inputs(&dir, &custom, &probe, known(330.0)));
        assert_eq!(model.source, ModelSource::Live);
        assert_eq!(model.model_id, FREE);
        assert_eq!(model.model_name, "DeepSeek-V4.1-Flash");
        assert_eq!(model.session_id, "conv-1");
        let line = model.paid_line.as_ref().unwrap();
        assert_eq!(line.free_id, FREE);
        assert_eq!(line.paid_id, PAID);
        assert!(!model.on_paid && model.on_free());
        assert!(!model.free.exhausted);
        assert_eq!(model.target_id, PAID);
        assert_eq!(model.target_name, "DeepSeek-V4.1-Flash (Credits)");
        assert!(model.can_switch(), "{:?}", model.blocked);
    }

    #[test]
    fn free_side_with_zero_credits_disables_the_switch() {
        let (dir, custom) = fixture("hm_zero", "");
        let probe = live(FREE, FREE);
        let model = resolve(&inputs(&dir, &custom, &probe, known(0.0)));
        assert_eq!(model.target_id, PAID);
        assert_eq!(model.blocked.as_deref(), Some("No paid credits on this account."));
        assert!(!model.can_switch());
    }

    #[test]
    fn unknown_credits_disable_the_switch_with_a_reason() {
        let (dir, custom) = fixture("hm_unknown", "");
        let probe = live(FREE, FREE);
        let checking = resolve(&inputs(&dir, &custom, &probe, CreditInfo::default()));
        assert_eq!(checking.blocked.as_deref(), Some("Checking paid credits\u{2026}"));
        let failed = resolve(&inputs(
            &dir,
            &custom,
            &probe,
            CreditInfo {
                known: false,
                balance: 0.0,
                error: "network down".to_string(),
            },
        ));
        assert_eq!(
            failed.blocked.as_deref(),
            Some("Paid credits unavailable: network down")
        );
    }

    #[test]
    fn paid_side_offers_the_free_switch_when_the_free_quota_is_available() {
        let (dir, custom) = fixture("hm_paid", "");
        let probe = live(PAID, PAID);
        let model = resolve(&inputs(&dir, &custom, &probe, known(330.0)));
        assert!(model.on_paid);
        assert_eq!(model.model_name, "DeepSeek-V4.1-Flash");
        assert_eq!(model.target_id, FREE);
        assert_eq!(model.target_name, "DeepSeek-V4.1-Flash");
        assert!(model.can_switch(), "{:?}", model.blocked);
    }

    #[test]
    fn a_quest_credit_mark_alone_keeps_the_free_quota_available() {
        let (dir, custom) = fixture("hm_mark", "{}");
        let mark_reset = 1_800_000_000_000.0 + CREDIT_CAP_HORIZON_MS;
        mark_paid_line_cap(dir.path(), UID, FREE, mark_reset).unwrap();
        let probe = live(PAID, PAID);
        let model = resolve(&inputs(&dir, &custom, &probe, known(330.0)));
        assert!(model.on_paid);
        assert!(!model.free.exhausted);
        assert!(model.can_switch(), "{:?}", model.blocked);
    }

    #[test]
    fn paid_side_with_exhausted_free_quota_disables_the_switch() {
        let reset: f64 = 1_800_000_000_000.0 + 2.0 * 3600.0 * 1000.0;
        let cap = format!(
            r#"{{"{UID}:":{{"{FREE}":{{"resetAt":{},"optedIn":true}}}}}}"#,
            reset.round() as i64
        );
        let (dir, custom) = fixture("hm_exhausted", &cap);
        let probe = live(PAID, PAID);
        let model = resolve(&inputs(&dir, &custom, &probe, known(330.0)));
        assert!(model.on_paid);
        assert!(model.free.exhausted);
        assert_eq!(model.free.reset_at_ms, Some(reset));
        assert!(model.free.reset_text.is_some());
        let reason = model.blocked.clone().unwrap();
        assert!(reason.starts_with("Free quota exhausted"), "{reason}");
        assert!(!model.can_switch());
    }

    #[test]
    fn a_genuine_cap_overwritten_by_the_credit_mark_still_blocks_the_free_switch() {
        let reset: f64 = 1_800_000_000_000.0 + 2.0 * 3600.0 * 1000.0;
        let cap = format!(
            r#"{{"{UID}:":{{"{FREE}":{{"resetAt":{},"optedIn":true}}}}}}"#,
            reset.round() as i64
        );
        let (dir, custom) = fixture("hm_overwritten", &cap);
        // The router marks the free line for credit mode, overwriting the cap.
        mark_paid_line_cap(dir.path(), UID, FREE, reset + CREDIT_CAP_HORIZON_MS).unwrap();
        let probe = live(PAID, PAID);
        let model = resolve(&inputs(&dir, &custom, &probe, known(330.0)));
        assert!(model.free.exhausted);
        assert_eq!(model.free.reset_at_ms, Some(reset));
        assert!(model
            .blocked
            .as_deref()
            .unwrap_or("")
            .starts_with("Free quota exhausted"));
    }

    #[test]
    fn a_model_without_a_paid_line_has_nothing_to_switch() {
        let (dir, custom) = fixture("hm_auto", "");
        let probe = live("auto", "auto");
        let model = resolve(&inputs(&dir, &custom, &probe, known(330.0)));
        assert!(model.paid_line.is_none());
        assert_eq!(model.model_name, "auto");
        assert_eq!(model.target_id, "");
        assert!(model.blocked.is_none());
        assert!(!model.can_switch());
        assert!(!model.on_free() && !model.on_paid);
    }

    #[test]
    fn account_free_quota_follows_the_router_snapshot_for_the_selected_model() {
        let (dir, custom) = fixture("hm_snap_capped", "{}");
        let reset: f64 = 1_800_000_000_000.0 + 5.0 * 3600.0 * 1000.0;
        let snap = snapshot(FREE, true, "exhausted", Some(reset), Some("Tomorrow, 07:44"));
        let probe = live(FREE, FREE);
        let mut inp = inputs(&dir, &custom, &probe, known(510.0));
        inp.snapshot = Some(&snap);
        let model = resolve(&inp);
        // The conversation still runs on the free line, but the account's
        // free quota for it is exhausted (the router table says the same).
        assert!(!model.on_paid);
        assert!(model.free.known);
        assert!(model.free.exhausted);
        assert_eq!(model.free.reset_at_ms, Some(reset));
        assert!(model.free.reset_text.is_some());
        assert_eq!(model.free_available(), Some(false));
        let tip = model.account_quota_tip();
        assert!(tip.contains("DeepSeek-V4.1-Flash"), "{tip}");
        assert!(tip.contains("exhausted"), "{tip}");
        // Switching to paid credits is still offered when credits are known.
        assert!(model.can_switch(), "{:?}", model.blocked);
    }

    #[test]
    fn snapshot_available_keeps_the_selected_model_available_without_a_cap_file() {
        // No storage folder at all: only the router snapshot knows the state.
        let dir = TempDir::new("hm_snap_only");
        let custom = dir.path().to_string_lossy().into_owned();
        let snap = snapshot(FREE, false, "available", None, None);
        let probe = live(FREE, FREE);
        let mut inp = inputs(&dir, &custom, &probe, known(510.0));
        inp.snapshot = Some(&snap);
        let model = resolve(&inp);
        assert!(model.free.known);
        assert!(!model.free.exhausted);
        assert_eq!(model.free_available(), Some(true));
        assert!(model.account_quota_tip().contains("available"));

        // The snapshot's friendly reset label is used when no epoch is given.
        let capped = snapshot(FREE, false, "exhausted", None, Some("Tomorrow, 07:44"));
        inp.snapshot = Some(&capped);
        let model = resolve(&inp);
        assert!(model.free.exhausted);
        assert_eq!(model.free.reset_text.as_deref(), Some("Tomorrow, 07:44"));
        assert_eq!(model.free_available(), Some(false));
    }

    #[test]
    fn an_inherited_cap_keeps_the_free_quota_available_like_the_router_table() {
        // The client copied the previous account's cap into this account's
        // storage when the conversation was handed off. The router dropped it
        // as inherited (the table says Available), so the header must agree
        // even though the client's cap file still carries the future reset.
        let reset: f64 = 1_800_000_000_000.0 + 2.0 * 3600.0 * 1000.0;
        let cap = format!(
            r#"{{"{UID}:":{{"{FREE}":{{"resetAt":{}}}}}}}"#,
            reset.round() as i64
        );
        let (dir, custom) = fixture("hm_inherited", &cap);
        let snap = snapshot_with(
            FREE,
            false,
            "available",
            Some(reset),
            None,
            "inherited-cap",
        );
        let probe = live(FREE, FREE);
        let mut inp = inputs(&dir, &custom, &probe, known(160.87));
        inp.snapshot = Some(&snap);
        let model = resolve(&inp);
        assert!(model.free.known);
        assert!(!model.free.exhausted, "{:?}", model.free);
        assert_eq!(model.free.reset_at_ms, None);
        assert_eq!(model.free_available(), Some(true));
        assert!(model.account_quota_tip().contains("available"));
        assert!(model.can_switch(), "{:?}", model.blocked);
    }

    #[test]
    fn a_newer_local_cap_still_counts_after_the_router_dropped_an_older_one() {
        // The router dropped an inherited cap resetting at `old`; the client
        // now holds a cap resetting at `newer` (a real 429 for this account).
        let old: f64 = 1_800_000_000_000.0 + 2.0 * 3600.0 * 1000.0;
        let newer: f64 = 1_800_000_000_000.0 + 9.0 * 3600.0 * 1000.0;
        let cap = format!(
            r#"{{"{UID}:":{{"{FREE}":{{"resetAt":{}}}}}}}"#,
            newer.round() as i64
        );
        let (dir, custom) = fixture("hm_inherited_newer", &cap);
        let snap = snapshot_with(
            FREE,
            false,
            "available",
            Some(old),
            None,
            "inherited-cap",
        );
        let probe = live(PAID, PAID);
        let mut inp = inputs(&dir, &custom, &probe, known(160.87));
        inp.snapshot = Some(&snap);
        let model = resolve(&inp);
        assert!(model.free.exhausted);
        assert_eq!(model.free.reset_at_ms, Some(newer));
        assert_eq!(model.free_available(), Some(false));
        assert!(model.blocked.as_deref().unwrap_or("").starts_with("Free quota exhausted"));
    }

    #[test]
    fn an_available_router_snapshot_wins_over_an_unmatched_local_cap() {
        // The table says Available (no 429 log event backs the cap file);
        // the header follows the table instead of trusting the bare file.
        let reset: f64 = 1_800_000_000_000.0 + 2.0 * 3600.0 * 1000.0;
        let cap = format!(
            r#"{{"{UID}:":{{"{FREE}":{{"resetAt":{}}}}}}}"#,
            reset.round() as i64
        );
        let (dir, custom) = fixture("hm_unmatched", &cap);
        let snap = snapshot_with(FREE, false, "available", Some(reset), None, "none");
        let probe = live(FREE, FREE);
        let mut inp = inputs(&dir, &custom, &probe, known(160.87));
        inp.snapshot = Some(&snap);
        let model = resolve(&inp);
        assert!(!model.free.exhausted);
        assert_eq!(model.free_available(), Some(true));
    }

    #[test]
    fn a_genuine_cap_under_the_credit_mark_still_counts_with_a_router_snapshot() {
        // The quota scanner skips Quest's credit-mode mark, so the router
        // snapshot says Available; the sidecar's preserved genuine cap still
        // marks the free quota exhausted.
        let reset: f64 = 1_800_000_000_000.0 + 2.0 * 3600.0 * 1000.0;
        let cap = format!(
            r#"{{"{UID}:":{{"{FREE}":{{"resetAt":{},"optedIn":true}}}}}}"#,
            reset.round() as i64
        );
        let (dir, custom) = fixture("hm_mark_snap", &cap);
        mark_paid_line_cap(dir.path(), UID, FREE, reset + CREDIT_CAP_HORIZON_MS).unwrap();
        let snap = snapshot(FREE, false, "available", None, None);
        let probe = live(PAID, PAID);
        let mut inp = inputs(&dir, &custom, &probe, known(330.0));
        inp.snapshot = Some(&snap);
        let model = resolve(&inp);
        assert!(model.free.exhausted);
        assert_eq!(model.free.reset_at_ms, Some(reset));
        assert_eq!(model.free_available(), Some(false));
        assert!(model.blocked.as_deref().unwrap_or("").starts_with("Free quota exhausted"));
    }

    #[test]
    fn a_free_only_model_reports_its_free_quota_state_without_a_paid_line() {
        let reset: f64 = 1_800_000_000_000.0 + 3.0 * 3600.0 * 1000.0;
        let cap = format!(
            r#"{{"{UID}:":{{"glm-5.3-flash":{{"resetAt":{},"optedIn":true}}}}}}"#,
            reset.round() as i64
        );
        let (dir, custom) = fixture("hm_free_only", &cap);
        let probe = live("glm-5.3-flash", "glm-5.3-flash");
        let model = resolve(&inputs(&dir, &custom, &probe, known(510.0)));
        assert!(model.paid_line.is_none());
        assert!(model.free.known);
        assert!(model.free.exhausted);
        assert_eq!(model.free.reset_at_ms, Some(reset));
        assert_eq!(model.free_available(), Some(false));
        assert!(model.account_quota_tip().contains("exhausted"));
        assert!(!model.can_switch());
    }

    #[test]
    fn a_model_without_a_free_line_reports_unknown_free_quota() {
        let (dir, custom) = fixture("hm_auto_free", "{}");
        let probe = live("auto", "auto");
        let model = resolve(&inputs(&dir, &custom, &probe, known(510.0)));
        assert!(!model.free.known);
        assert!(!model.free.exhausted);
        assert_eq!(model.free_available(), None);
        assert!(model.account_quota_tip().contains("not known"));
    }

    #[test]
    fn a_streaming_client_disables_the_switch() {
        let (dir, custom) = fixture("hm_stream", "");
        let mut probe = live(FREE, FREE);
        probe.live.as_mut().unwrap().streaming = true;
        let model = resolve(&inputs(&dir, &custom, &probe, known(330.0)));
        assert!(model.streaming);
        assert!(model
            .blocked
            .as_deref()
            .unwrap_or("")
            .starts_with("WorkBuddy is still answering"));
        assert!(!model.can_switch());
    }

    #[test]
    fn runtime_model_wins_over_the_draft_selection() {
        let (dir, custom) = fixture("hm_runtime", "");
        // The composer draft still says paid, but the client resolved the
        // runtime to the free model (no cap mark), so the next send is free.
        let probe = live(PAID, FREE);
        let model = resolve(&inputs(&dir, &custom, &probe, known(330.0)));
        assert_eq!(model.model_id, FREE);
        assert!(!model.on_paid);
        assert_eq!(model.target_id, PAID);
    }

    #[test]
    fn offline_client_falls_back_to_the_latest_conversation_then_the_router_model() {
        let (dir, custom) = fixture("hm_fallback", "");
        let mut probe = HeaderProbe {
            live: None,
            latest: Some(LatestConversation {
                id: "conv-9".to_string(),
                title: "Fix the router".to_string(),
                model: PAID.to_string(),
                ts_ms: 10.0,
            }),
            live_title: String::new(),
        };
        let from_db = resolve(&inputs(&dir, &custom, &probe, known(50.0)));
        assert_eq!(from_db.source, ModelSource::Database);
        assert_eq!(from_db.model_id, PAID);
        assert_eq!(from_db.session_id, "conv-9");
        assert_eq!(from_db.session_title, "Fix the router");
        assert!(from_db.on_paid);
        assert!(from_db.can_switch());

        probe.latest = None;
        let from_router = resolve(&inputs(&dir, &custom, &probe, known(50.0)));
        assert_eq!(from_router.source, ModelSource::RouterConfig);
        assert_eq!(from_router.model_id, FREE);
        assert_eq!(from_router.session_id, "");
        assert!(from_router
            .blocked
            .as_deref()
            .unwrap_or("")
            .starts_with("No conversation to switch yet"));

        let mut credit_inputs = inputs(&dir, &custom, &probe, known(50.0));
        credit_inputs.router_credit_mode = true;
        let credit_mode = resolve(&credit_inputs);
        assert_eq!(credit_mode.model_id, PAID);
        assert!(credit_mode.on_paid);
    }

    #[test]
    fn dry_run_and_missing_account_disable_the_switch() {
        let (dir, custom) = fixture("hm_blocked", "");
        let probe = live(FREE, FREE);
        let mut dry = inputs(&dir, &custom, &probe, known(330.0));
        dry.dry_run = true;
        let model = resolve(&dry);
        assert!(model.blocked.as_deref().unwrap_or("").starts_with("Dry run"));

        let mut no_account = inputs(&dir, &custom, &probe, known(330.0));
        no_account.account_uid = "";
        let model = resolve(&no_account);
        assert_eq!(model.blocked.as_deref(), Some("No active account detected."));
    }

    #[test]
    fn latest_conversation_reads_the_router_handoff_pick_and_its_model() {
        let tmp = TempDir::new("hm_db");
        let custom = tmp.path().to_string_lossy().into_owned();
        let ep = paths::resolve_edition_with_custom(Edition::Intl, Some(&custom));
        fs::create_dir_all(ep.root.join("storage")).unwrap();
        let conn = rusqlite::Connection::open(&ep.db).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY, user_id TEXT, title TEXT, custom_title TEXT,
                model TEXT, last_activity_at INTEGER, updated_at INTEGER,
                created_at INTEGER, deleted_at INTEGER
            );
            INSERT INTO sessions VALUES ('untitled-new','uid1','',NULL,'deepseek-v4.1-flash',900,0,0,NULL);
            INSERT INTO sessions VALUES ('titled-old','uid1','Older titled',NULL,'deepseek-v4.1-flash-sg',300,0,0,NULL);
            INSERT INTO sessions VALUES ('other','uid2','Other',NULL,'auto',800,0,0,NULL);",
        )
        .unwrap();
        drop(conn);

        let row = latest_conversation("uid1", Edition::Intl, Some(&custom)).unwrap();
        assert_eq!(row.id, "titled-old");
        assert_eq!(row.title, "Older titled");
        assert_eq!(row.model, "deepseek-v4.1-flash-sg");
        assert_eq!(row.ts_ms, 300.0);
        assert!(latest_conversation("", Edition::Intl, Some(&custom)).is_none());
        assert!(latest_conversation("nobody", Edition::Intl, Some(&custom)).is_none());
    }

    #[test]
    fn credit_info_maps_known_unknown_and_missing_entries() {
        let ok = credits::AccountCredit {
            uid: UID.to_string(),
            email: "a@b.c".to_string(),
            balance: "12.5".to_string(),
            balance_ok: true,
            balance_error: String::new(),
            is_paid: None,
            subscription: String::new(),
            checked_in_today: None,
            checkin_active: None,
            checkin_state: String::new(),
            checkin_message: String::new(),
            checkin_credit: String::new(),
            streak_days: None,
            daily_credit: None,
        };
        let info = credit_info(Some(&ok));
        assert!(info.known);
        assert_eq!(info.balance, 12.5);
        let mut failed = ok.clone();
        failed.balance_ok = false;
        failed.balance_error = "timeout".to_string();
        let info = credit_info(Some(&failed));
        assert!(!info.known);
        assert_eq!(info.error, "timeout");
        assert!(!credit_info(None).known);
        let _ = json!(null);
    }
}
