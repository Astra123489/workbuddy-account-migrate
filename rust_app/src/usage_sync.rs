//! Cross-device usage totals through the same private GitHub Gist as the
//! quota-cap sync.
//!
//! Each machine publishes a compact summary of its local usage report (its
//! per-day credit and token totals) into `workbuddy-usage.json` inside the
//! shared gist, keyed by hostname.  The Usage Dashboard reads the other
//! machines' entries back so "This PC", "Laptop" and "Combined" totals can be
//! shown side by side without adding them up by hand.  Only aggregate numbers
//! are shared; transcripts, prompts and project names never leave the machine.

use crate::paths;
use crate::quota_sync::{self, SyncSettings};
use crate::usage::{self, UsageReport, UsageTotals};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;

pub const USAGE_FILENAME: &str = "workbuddy-usage.json";
const DOC_VERSION: u32 = 1;

/// One machine's published usage summary.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MachineUsage {
    #[serde(default)]
    pub machine: String,
    /// Last time this machine's usage numbers changed (epoch ms).
    #[serde(default)]
    pub updated_at: f64,
    /// Local report generation stamp (display only).
    #[serde(default)]
    pub generated_at: String,
    /// `YYYY-MM-DD` -> totals for that local day.
    #[serde(default)]
    pub days: BTreeMap<String, UsageTotals>,
}

impl MachineUsage {
    pub fn period_totals(&self, today: NaiveDate) -> BTreeMap<String, UsageTotals> {
        usage::period_totals_for_days(&self.days, today)
    }

    pub fn lifetime(&self) -> UsageTotals {
        usage::sum_day_totals(&self.days, None, None)
    }
}

/// Document stored in `workbuddy-usage.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UsageDoc {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub updated_at: f64,
    #[serde(default)]
    pub machines: BTreeMap<String, MachineUsage>,
}

#[derive(Debug, Clone, Default)]
pub struct UsageSyncOutcome {
    pub gist_id: String,
    pub pushed: bool,
    pub machine: String,
    pub machines: usize,
    pub synced_at_ms: f64,
    pub message: String,
    /// Merged document after the sync (this machine + every other device).
    pub doc: UsageDoc,
}

/// Stable display key for this machine (its hostname).
pub fn machine_name() -> String {
    let raw = std::env::var("COMPUTERNAME")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok().filter(|v| !v.trim().is_empty()))
        .unwrap_or_default();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "this-pc".to_string()
    } else {
        trimmed.to_string()
    }
}

fn is_active(totals: &UsageTotals) -> bool {
    totals.calls > 0
        || totals.total_tokens() > 0
        || totals.credits_used > 0.0
        || totals.free_value > 0.0
}

fn clean_totals(totals: &UsageTotals) -> UsageTotals {
    let mut clean = totals.clone().sanitized();
    clean.calls = clean.calls.max(0);
    clean.paid_calls = clean.paid_calls.max(0);
    clean.free_calls = clean.free_calls.max(0);
    clean.uncached_tokens = clean.uncached_tokens.max(0);
    clean.cached_tokens = clean.cached_tokens.max(0);
    clean.output_tokens = clean.output_tokens.max(0);
    clean
}

/// Compact per-day summary of a local usage report.
pub fn summarize_report(report: &UsageReport, machine: &str, now_ms: f64) -> MachineUsage {
    let mut days = BTreeMap::new();
    for (key, totals) in &report.days {
        let clean = clean_totals(totals);
        if is_active(&clean) {
            days.insert(key.clone(), clean);
        }
    }
    MachineUsage {
        machine: machine.to_string(),
        updated_at: now_ms,
        generated_at: report.generated_at.clone(),
        days,
    }
}

pub fn encode_doc(doc: &UsageDoc) -> String {
    serde_json::to_string_pretty(doc).unwrap_or_else(|_| "{}".to_string())
}

pub fn parse_usage_doc(text: &str) -> UsageDoc {
    let value: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    parse_usage_value(&value)
}

pub fn parse_usage_value(value: &Value) -> UsageDoc {
    let mut doc = UsageDoc::default();
    doc.version = value
        .get("version")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(u32::MAX as u64) as u32;
    doc.updated_at = value
        .get("updated_at")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(0.0);
    let Some(machines) = value.get("machines").and_then(Value::as_object) else {
        return doc;
    };
    for (key, raw) in machines {
        let Ok(mut entry) = serde_json::from_value::<MachineUsage>(raw.clone()) else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        entry.machine = key.to_string();
        if !entry.updated_at.is_finite() || entry.updated_at < 0.0 {
            entry.updated_at = 0.0;
        }
        entry.days = entry
            .days
            .into_iter()
            .map(|(day, totals)| (day, clean_totals(&totals)))
            .filter(|(_, totals)| is_active(totals))
            .collect();
        doc.machines.insert(key.to_string(), entry);
    }
    doc
}

/// Insert or replace one machine's entry, keeping every other machine.
pub fn merge_machine(mut doc: UsageDoc, entry: MachineUsage) -> UsageDoc {
    let key = entry.machine.trim().to_string();
    if key.is_empty() {
        return doc;
    }
    doc.version = DOC_VERSION;
    doc.machines.insert(key, entry);
    doc
}

/// Machines in `doc` other than this one, newest sync first.
pub fn other_machines(doc: &UsageDoc, local_machine: &str) -> Vec<MachineUsage> {
    let local = local_machine.trim();
    let mut out: Vec<MachineUsage> = doc
        .machines
        .iter()
        .filter(|(key, entry)| {
            !key.eq_ignore_ascii_case(local) && !entry.machine.eq_ignore_ascii_case(local)
        })
        .map(|(_, entry)| entry.clone())
        .collect();
    out.sort_by(|a, b| {
        b.updated_at
            .partial_cmp(&a.updated_at)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.machine.cmp(&b.machine))
    });
    out
}

/// Sum several per-day maps into one (dates missing from a map count as zero).
pub fn combine_days<'a>(
    maps: impl IntoIterator<Item = &'a BTreeMap<String, UsageTotals>>,
) -> BTreeMap<String, UsageTotals> {
    let mut out: BTreeMap<String, UsageTotals> = BTreeMap::new();
    for map in maps {
        for (day, totals) in map {
            out.entry(day.clone()).or_default().add(totals);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Local cache
// ---------------------------------------------------------------------------

/// Last merged usage document (so other devices' totals show before a sync).
pub fn load_cached_doc() -> UsageDoc {
    let text = fs::read_to_string(paths::usage_sync_cache_file()).unwrap_or_default();
    parse_usage_doc(&text)
}

fn save_cached_doc(doc: &UsageDoc) {
    let path = paths::usage_sync_cache_file();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&path, encode_doc(doc));
}

// ---------------------------------------------------------------------------
// Sync cycle
// ---------------------------------------------------------------------------

/// Publish this machine's summary into the shared gist, keep every other
/// machine's entry, cache the merged document and return it.  Runs on a worker
/// thread (network + `gh` CLI).
pub fn sync_once(
    report: &UsageReport,
    settings: &mut SyncSettings,
) -> Result<UsageSyncOutcome, String> {
    let now = quota_sync::now_ms();
    let machine = machine_name();
    let local = summarize_report(report, &machine, now);

    let mut gist_id = settings.gist_id.trim().to_string();
    if gist_id.is_empty() {
        let seed = quota_sync::encode_doc(&quota_sync::CapMap::new(), now);
        gist_id = quota_sync::find_or_create_gist(settings, &seed)?;
    }
    let remote_text = quota_sync::fetch_gist_file(&gist_id, USAGE_FILENAME)?;
    let remote = remote_text
        .as_deref()
        .map(parse_usage_doc)
        .unwrap_or_default();
    let previous = remote.machines.get(&machine).cloned();

    // Only bump this machine's timestamp when its usage numbers changed, so
    // an unchanged sync does not create a new gist revision.
    let usage_changed = previous
        .as_ref()
        .map(|prev| prev.days != local.days)
        .unwrap_or(true);
    let entry = MachineUsage {
        updated_at: if usage_changed {
            now
        } else {
            previous.as_ref().map(|prev| prev.updated_at).unwrap_or(now)
        },
        ..local
    };
    let pushed = remote_text.is_none()
        || usage_changed
        || previous.is_none()
        || remote.version != DOC_VERSION;
    let mut doc = merge_machine(remote, entry);
    if pushed {
        doc.updated_at = now;
        quota_sync::push_gist_file(&gist_id, USAGE_FILENAME, &encode_doc(&doc))?;
    }
    save_cached_doc(&doc);

    settings.gist_id = gist_id.clone();
    let machines = doc.machines.len();
    let message = format!(
        "Usage sync: {machines} machine(s) shared, {} {}{}.",
        machine,
        if pushed { "published" } else { "up to date" },
        if machines > 1 {
            format!(" ({} other device(s) combined)", machines - 1)
        } else {
            String::new()
        }
    );
    Ok(UsageSyncOutcome {
        gist_id,
        pushed,
        machine,
        machines,
        synced_at_ms: now,
        message,
        doc,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::UsageTotals;

    fn totals(calls: i64, paid: f64, free: f64, tokens: i64) -> UsageTotals {
        UsageTotals {
            calls,
            paid_calls: calls,
            free_calls: 0,
            credits_used: paid,
            free_value: free,
            uncached_tokens: tokens,
            cached_tokens: 0,
            output_tokens: 0,
        }
    }

    fn report_with_days(days: &[(&str, UsageTotals)]) -> UsageReport {
        let mut report = UsageReport::default();
        report.generated_at = "2026-12-26T09:00:00".to_string();
        for (day, t) in days {
            report.days.insert(day.to_string(), t.clone());
        }
        report
    }

    fn doc_with(machines: &[(&str, f64, &[(&str, UsageTotals)])]) -> UsageDoc {
        let mut doc = UsageDoc {
            version: DOC_VERSION,
            updated_at: 10.0,
            machines: BTreeMap::new(),
        };
        for (name, updated_at, days) in machines {
            let mut map = BTreeMap::new();
            for (day, t) in *days {
                map.insert(day.to_string(), t.clone());
            }
            doc.machines.insert(
                name.to_string(),
                MachineUsage {
                    machine: name.to_string(),
                    updated_at: *updated_at,
                    generated_at: String::new(),
                    days: map,
                },
            );
        }
        doc
    }

    #[test]
    fn summarize_report_keeps_active_days_and_sanitizes() {
        let mut bad = totals(1, f64::NAN, 2.0, 100);
        bad.credits_used = f64::NAN;
        let report = report_with_days(&[
            ("2026-12-24", totals(2, 3.5, 1.0, 500)),
            ("2026-12-25", UsageTotals::default()),
            ("2026-12-26", bad),
        ]);
        let summary = summarize_report(&report, "ARHAM", 42.0);
        assert_eq!(summary.machine, "ARHAM");
        assert_eq!(summary.updated_at, 42.0);
        assert_eq!(summary.days.len(), 2, "empty day dropped");
        assert!(!summary.days.contains_key("2026-12-25"));
        assert_eq!(summary.days["2026-12-26"].credits_used, 0.0);
        assert_eq!(summary.days["2026-12-26"].free_value, 2.0);
    }

    #[test]
    fn encode_parse_roundtrip_and_tolerance() {
        let doc = doc_with(&[
            ("ARHAM", 100.0, &[("2026-12-26", totals(4, 10.0, 1.5, 900))]),
            ("LAPTOP-X", 90.0, &[("2026-12-25", totals(1, 0.0, 4.0, 300))]),
        ]);
        let text = encode_doc(&doc);
        assert_eq!(parse_usage_doc(&text), doc);
        assert!(parse_usage_doc("not json").machines.is_empty());
        assert!(parse_usage_doc("{}").machines.is_empty());
        // Negative / unknown fields are cleaned; entries without a key are ignored.
        let dirty = serde_json::json!({
            "version": 1,
            "machines": {
                "ARHAM": { "days": { "2026-12-26": { "calls": -5, "credits_used": -2.0, "free_value": 3.0 } } },
                "": { "days": {} }
            }
        });
        let parsed = parse_usage_value(&dirty);
        assert_eq!(parsed.machines.len(), 1);
        let arham = &parsed.machines["ARHAM"];
        assert_eq!(arham.machine, "ARHAM");
        assert_eq!(arham.days["2026-12-26"].calls, 0);
        assert_eq!(arham.days["2026-12-26"].credits_used, 0.0);
        assert_eq!(arham.days["2026-12-26"].free_value, 3.0);
    }

    #[test]
    fn merge_machine_keeps_other_devices() {
        let base = doc_with(&[("LAPTOP-X", 50.0, &[("2026-12-25", totals(1, 0.0, 1.0, 10))])]);
        let entry = summarize_report(
            &report_with_days(&[("2026-12-26", totals(2, 5.0, 0.0, 200))]),
            "ARHAM",
            60.0,
        );
        let merged = merge_machine(base, entry);
        assert_eq!(merged.machines.len(), 2);
        assert_eq!(merged.machines["LAPTOP-X"].days.len(), 1);
        assert_eq!(merged.machines["ARHAM"].days["2026-12-26"].calls, 2);
        // Empty machine names never replace anything.
        let unchanged = merge_machine(merged.clone(), MachineUsage::default());
        assert_eq!(unchanged, merged);
    }

    #[test]
    fn other_machines_skips_local_case_insensitively_and_sorts_newest_first() {
        let doc = doc_with(&[
            ("ARHAM", 10.0, &[]),
            ("LAPTOP-OLD", 20.0, &[]),
            ("LAPTOP-NEW", 30.0, &[]),
        ]);
        let others = other_machines(&doc, "arham");
        assert_eq!(others.len(), 2);
        assert_eq!(others[0].machine, "LAPTOP-NEW");
        assert_eq!(others[1].machine, "LAPTOP-OLD");
    }

    #[test]
    fn combined_days_sums_pc_and_laptop_for_every_period() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 26).unwrap();
        let pc_days: BTreeMap<String, UsageTotals> = [
            ("2026-12-26".to_string(), totals(2, 10.0, 0.0, 100)),
            ("2026-12-20".to_string(), totals(1, 5.0, 0.0, 50)),
            ("2026-11-10".to_string(), totals(1, 1.0, 0.0, 10)),
        ]
        .into_iter()
        .collect();
        let laptop_days: BTreeMap<String, UsageTotals> = [
            ("2026-12-26".to_string(), totals(1, 0.0, 4.0, 300)),
            ("2026-12-24".to_string(), totals(1, 2.0, 0.0, 20)),
        ]
        .into_iter()
        .collect();
        let combined = combine_days([&pc_days, &laptop_days]);
        let periods = usage::period_totals_for_days(&combined, today);
        // Today: PC 10 + laptop 4 free value.
        assert_eq!(periods["today"].calls, 3);
        assert_eq!(periods["today"].credits_used, 10.0);
        assert_eq!(periods["today"].free_value, 4.0);
        // Last 7 days (Dec 20..26): everything except the Nov 10 entry.
        assert_eq!(periods["week"].calls, 5);
        assert_eq!(periods["week"].credits_used, 17.0);
        assert_eq!(periods["week"].free_value, 4.0);
        // Last 30 days (Nov 27..Dec 26): Nov 10 is outside.
        assert_eq!(periods["month"].calls, 5);
        // Lifetime includes every day from both devices.
        assert_eq!(periods["lifetime"].calls, 6);
        assert_eq!(periods["lifetime"].credits_used, 18.0);
        assert_eq!(periods["lifetime"].free_value, 4.0);
        assert_eq!(periods["lifetime"].total_credits(), 22.0);
        assert_eq!(periods["lifetime"].total_tokens(), 480);
    }
}
