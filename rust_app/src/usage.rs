//! Approximate usage and savings aggregates from local WorkBuddy transcripts
//! and client logs.
//!
//! Mirrors the Python `usage_stats.py` aggregator: scans
//! `projects/**/*.jsonl`, de-duplicates copied sessions by message id and
//! rolls token/credit usage up by local day, by model and by project.  Recent
//! client logs supply per-model average token speed from
//! `agent.model_call.completed` events, and the newest log tail supplies a
//! live token/s sample.  Free calls are
//! assigned an estimated credit value from rates fitted to paid DeepSeek
//! Flash calls; the dollar figure uses `117 credits ~= $1` and is an estimate,
//! not official billing data.

use chrono::{DateTime, Datelike, FixedOffset, Local, NaiveDate, TimeZone, Timelike};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const RATE_INPUT_PER_MILLION: f64 = 17.6617;
pub const RATE_CACHED_PER_MILLION: f64 = 0.3750;
pub const RATE_OUTPUT_PER_MILLION: f64 = 69.8309;
pub const CREDITS_PER_USD: f64 = 117.0;
pub const CACHE_VERSION: u32 = 2;
/// Client log date folders older than this many days are skipped for speeds.
pub const LOG_SCAN_DAYS: i64 = 30;
/// A live-speed sample younger than this is labelled as active/recent.
pub const LIVE_ACTIVE_SECS: i64 = 30;

pub const PERIOD_LABELS: [(&str, &str); 4] = [
    ("today", "Today"),
    ("week", "Last 7 days"),
    ("month", "Last 30 days"),
    ("lifetime", "Lifetime"),
];

/// Return the credit-equivalent value of the given token counts.
pub fn estimate_credits(uncached_tokens: i64, cached_tokens: i64, output_tokens: i64) -> f64 {
    let uncached = uncached_tokens.max(0) as f64;
    let cached = cached_tokens.max(0) as f64;
    let output = output_tokens.max(0) as f64;
    (uncached * RATE_INPUT_PER_MILLION
        + cached * RATE_CACHED_PER_MILLION
        + output * RATE_OUTPUT_PER_MILLION)
        / 1_000_000.0
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UsageTotals {
    #[serde(default)]
    pub calls: i64,
    #[serde(default)]
    pub paid_calls: i64,
    #[serde(default)]
    pub free_calls: i64,
    #[serde(default)]
    pub credits_used: f64,
    #[serde(default)]
    pub free_value: f64,
    #[serde(default)]
    pub uncached_tokens: i64,
    #[serde(default)]
    pub cached_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
}

impl UsageTotals {
    pub fn add(&mut self, other: &UsageTotals) {
        self.calls += other.calls;
        self.paid_calls += other.paid_calls;
        self.free_calls += other.free_calls;
        self.credits_used += other.credits_used;
        self.free_value += other.free_value;
        self.uncached_tokens += other.uncached_tokens;
        self.cached_tokens += other.cached_tokens;
        self.output_tokens += other.output_tokens;
    }

    pub fn merged(&self, other: &UsageTotals) -> UsageTotals {
        let mut result = self.clone();
        result.add(other);
        result
    }

    pub fn total_tokens(&self) -> i64 {
        self.uncached_tokens + self.cached_tokens + self.output_tokens
    }

    /// Actual paid credits plus the estimated value of free calls.
    pub fn total_credits(&self) -> f64 {
        self.credits_used + self.free_value
    }

    pub fn saved_usd(&self) -> f64 {
        self.free_value / CREDITS_PER_USD
    }

    pub fn paid_usd(&self) -> f64 {
        self.credits_used / CREDITS_PER_USD
    }

    pub fn total_usd(&self) -> f64 {
        self.total_credits() / CREDITS_PER_USD
    }

    pub fn sanitized(mut self) -> Self {
        self.credits_used = sanitize_float(self.credits_used);
        self.free_value = sanitize_float(self.free_value);
        self
    }
}

/// Average output speed for one model, aggregated from client log calls.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ModelSpeed {
    #[serde(default)]
    pub calls: i64,
    #[serde(default)]
    pub output_tokens: i64,
    #[serde(default)]
    pub duration_ms: f64,
    #[serde(default)]
    pub ttft_ms: f64,
    #[serde(default)]
    pub generation_ms: f64,
}

impl ModelSpeed {
    pub fn add_sample(&mut self, output_tokens: i64, duration_ms: f64, ttft_ms: f64) {
        if output_tokens <= 0 || !duration_ms.is_finite() || duration_ms <= 0.0 {
            return;
        }
        let ttft = if ttft_ms.is_finite() {
            ttft_ms.clamp(0.0, duration_ms)
        } else {
            0.0
        };
        self.calls += 1;
        self.output_tokens += output_tokens;
        self.duration_ms += duration_ms;
        self.ttft_ms += ttft;
        self.generation_ms += (duration_ms - ttft).max(0.0);
    }

    /// End-to-end output throughput (output tokens / full call duration).
    pub fn tokens_per_sec(&self) -> f64 {
        if self.duration_ms > 0.0 && self.output_tokens > 0 {
            self.output_tokens as f64 / (self.duration_ms / 1000.0)
        } else {
            0.0
        }
    }

    /// Throughput after the first token (output tokens / (duration - TTFT)).
    pub fn generation_tokens_per_sec(&self) -> f64 {
        if self.generation_ms > 0.0 && self.output_tokens > 0 {
            self.output_tokens as f64 / (self.generation_ms / 1000.0)
        } else {
            self.tokens_per_sec()
        }
    }

    pub fn avg_ttft_ms(&self) -> f64 {
        if self.calls > 0 {
            self.ttft_ms / self.calls as f64
        } else {
            0.0
        }
    }
}

/// Latest local model call speed sample for the live dashboard readout.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveSpeed {
    pub model: String,
    pub tokens_per_sec: f64,
    pub generation_tokens_per_sec: f64,
    pub ttft_ms: i64,
    pub output_tokens: i64,
    pub duration_ms: i64,
    pub age_secs: i64,
    pub active: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UsageReport {
    #[serde(default)]
    pub days: BTreeMap<String, UsageTotals>,
    #[serde(default)]
    pub models: BTreeMap<String, UsageTotals>,
    #[serde(default)]
    pub projects: BTreeMap<String, UsageTotals>,
    #[serde(default)]
    pub speeds: BTreeMap<String, ModelSpeed>,
    #[serde(default)]
    pub roots: Vec<String>,
    #[serde(default)]
    pub files_scanned: usize,
    #[serde(default)]
    pub generated_at: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub from_cache: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_roots: Vec<String>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone)]
pub struct DayRow {
    pub date: NaiveDate,
    pub totals: UsageTotals,
}

#[derive(Debug, Clone)]
pub struct ModelRow {
    pub model: String,
    pub totals: UsageTotals,
}

#[derive(Debug, Clone)]
pub struct ProjectRow {
    pub project: String,
    pub label: String,
    pub totals: UsageTotals,
}

impl UsageReport {
    pub fn sum_range(&self, start: Option<NaiveDate>, end: Option<NaiveDate>) -> UsageTotals {
        sum_day_totals(&self.days, start, end)
    }

    /// Totals for today, the last 7/30 days and lifetime using local dates.
    pub fn period_totals(&self, today: NaiveDate) -> BTreeMap<String, UsageTotals> {
        period_totals_for_days(&self.days, today)
    }

    pub fn model_rows(&self) -> Vec<ModelRow> {
        let mut rows: Vec<ModelRow> = self
            .models
            .iter()
            .map(|(model, totals)| ModelRow {
                model: model.clone(),
                totals: totals.clone(),
            })
            .collect();
        rows.sort_by(|a, b| {
            b.totals
                .total_credits()
                .partial_cmp(&a.totals.total_credits())
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.totals.total_tokens().cmp(&a.totals.total_tokens()))
        });
        rows
    }

    pub fn project_rows(&self) -> Vec<ProjectRow> {
        let mut rows: Vec<ProjectRow> = self
            .projects
            .iter()
            .map(|(project, totals)| ProjectRow {
                project: project.clone(),
                label: project_label(project),
                totals: totals.clone(),
            })
            .collect();
        rows.sort_by(|a, b| {
            b.totals
                .total_credits()
                .partial_cmp(&a.totals.total_credits())
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.totals.total_tokens().cmp(&a.totals.total_tokens()))
                .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
        });
        rows
    }

    pub fn latest_day(&self) -> Option<NaiveDate> {
        self.days
            .keys()
            .filter_map(|k| NaiveDate::parse_from_str(k, "%Y-%m-%d").ok())
            .max()
    }

    pub fn day_rows(&self) -> Vec<DayRow> {
        self.days
            .iter()
            .filter_map(|(key, totals)| {
                NaiveDate::parse_from_str(key, "%Y-%m-%d")
                    .ok()
                    .map(|date| DayRow {
                        date,
                        totals: totals.clone(),
                    })
            })
            .collect()
    }
}

/// Sum per-day totals between `start` and `end` (inclusive; `None` is open).
pub fn sum_day_totals(
    days: &BTreeMap<String, UsageTotals>,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
) -> UsageTotals {
    let mut total = UsageTotals::default();
    for (key, totals) in days {
        let Ok(day) = NaiveDate::parse_from_str(key, "%Y-%m-%d") else {
            continue;
        };
        if start.is_some_and(|s| day < s) || end.is_some_and(|e| day > e) {
            continue;
        }
        total.add(totals);
    }
    total
}

/// Today, the last 7/30 days and lifetime totals for a per-day map.
pub fn period_totals_for_days(
    days: &BTreeMap<String, UsageTotals>,
    today: NaiveDate,
) -> BTreeMap<String, UsageTotals> {
    let week_start = today - chrono::Duration::days(6);
    let month_start = today - chrono::Duration::days(29);
    let mut out = BTreeMap::new();
    out.insert("today".to_string(), sum_day_totals(days, Some(today), Some(today)));
    out.insert("week".to_string(), sum_day_totals(days, Some(week_start), Some(today)));
    out.insert("month".to_string(), sum_day_totals(days, Some(month_start), Some(today)));
    out.insert("lifetime".to_string(), sum_day_totals(days, None, None));
    out
}

// ---------------------------------------------------------------------------
// Transcript parsing
// ---------------------------------------------------------------------------

fn value_as_i64(value: Option<&Value>) -> i64 {
    match value {
        None | Some(Value::Null) => 0,
        Some(Value::Bool(b)) => i64::from(*b),
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_u64().map(|v| v.min(i64::MAX as u64) as i64))
            .or_else(|| n.as_f64().map(|v| v as i64))
            .unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

fn value_as_f64(value: Option<&Value>) -> f64 {
    match value {
        None | Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(i32::from(*b)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// Short display name for a project path (`c:\\work\\demo` -> `demo`).
pub fn project_label(project: &str) -> String {
    let trimmed = project.trim().trim_end_matches(['/', '\\']);
    let name = trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .trim();
    if name.is_empty() {
        "Unknown project".to_string()
    } else {
        name.to_string()
    }
}

pub fn sanitize_float(value: f64) -> f64 {
    if !value.is_finite() {
        0.0
    } else {
        value.max(0.0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageRecord {
    pub timestamp_ms: i64,
    pub message_id: String,
    pub model: String,
    pub project: String,
    pub credit: f64,
    pub uncached_tokens: i64,
    pub cached_tokens: i64,
    pub output_tokens: i64,
}

/// Extract usage fields from one decoded transcript object.
pub fn extract_usage_record(obj: &Value) -> Option<UsageRecord> {
    let provider = obj.get("providerData")?.as_object()?;
    let raw = provider.get("rawUsage")?.as_object()?;
    let timestamp_value = obj.get("timestamp")?;
    if timestamp_value.is_boolean() || !timestamp_value.is_number() {
        return None;
    }
    let timestamp = timestamp_value.as_f64()?;
    if timestamp <= 0.0 || !timestamp.is_finite() {
        return None;
    }

    let prompt_tokens = value_as_i64(raw.get("prompt_tokens"));
    let output_tokens = value_as_i64(raw.get("completion_tokens")).max(0);
    let mut cached_tokens = value_as_i64(raw.get("prompt_cache_hit_tokens"));
    if cached_tokens <= 0 {
        cached_tokens = value_as_i64(raw.get("cache_read_input_tokens"));
    }
    if cached_tokens <= 0 {
        if let Some(details) = raw.get("prompt_tokens_details").and_then(Value::as_object) {
            cached_tokens = value_as_i64(details.get("cached_tokens"));
        }
    }
    let mut uncached_tokens = value_as_i64(raw.get("prompt_cache_miss_tokens"));
    if uncached_tokens <= 0 && prompt_tokens > cached_tokens {
        uncached_tokens = prompt_tokens - cached_tokens;
    }
    let cached_tokens = cached_tokens.max(0);
    let uncached_tokens = uncached_tokens.max(0);

    let credit = sanitize_float(value_as_f64(raw.get("credit")));
    let model_value = provider
        .get("model")
        .filter(|v| !v.is_null())
        .or_else(|| provider.get("requestModelId").filter(|v| !v.is_null()))
        .or_else(|| provider.get("requestModelName").filter(|v| !v.is_null()));
    let model = match model_value {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        Some(Value::String(_)) | None => "unknown".to_string(),
        Some(other) => other.to_string(),
    };
    let text_of = |v: Option<&Value>| -> String {
        match v {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => String::new(),
        }
    };
    let session_id = {
        let s = text_of(obj.get("sessionId"));
        if s.is_empty() {
            text_of(provider.get("sessionId"))
        } else {
            s
        }
    };
    let request_id = {
        let s = text_of(provider.get("conversationRequestId"));
        if s.is_empty() {
            text_of(obj.get("conversationRequestId"))
        } else {
            s
        }
    };
    let step = provider.get("stepSeq").filter(|v| !v.is_null()).or_else(|| provider.get("step"));
    let step_text = match step {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Null) | None => "None".to_string(),
        Some(other) => other.to_string(),
    };
    let message_id = {
        let from_provider = text_of(provider.get("messageId"));
        let from_obj = text_of(obj.get("id"));
        if !from_provider.is_empty() {
            from_provider
        } else if !from_obj.is_empty() {
            from_obj
        } else {
            format!(
                "{}:{}:{}:{}",
                session_id, request_id, step_text, timestamp as i64
            )
        }
    };

    let project = obj
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .trim_end_matches(['/', '\\'])
        .to_string();

    Some(UsageRecord {
        timestamp_ms: timestamp as i64,
        message_id,
        model,
        project,
        credit,
        uncached_tokens,
        cached_tokens,
        output_tokens,
    })
}

fn add_record(totals: &mut UsageTotals, record: &UsageRecord) {
    totals.calls += 1;
    totals.uncached_tokens += record.uncached_tokens;
    totals.cached_tokens += record.cached_tokens;
    totals.output_tokens += record.output_tokens;
    if record.credit > 0.0 {
        totals.paid_calls += 1;
        totals.credits_used += record.credit;
    } else {
        totals.free_calls += 1;
        totals.free_value += estimate_credits(
            record.uncached_tokens,
            record.cached_tokens,
            record.output_tokens,
        );
    }
}

fn timestamp_to_date(
    timestamp_ms: i64,
    tz: Option<FixedOffset>,
) -> Option<NaiveDate> {
    if let Some(offset) = tz {
        return offset
            .timestamp_millis_opt(timestamp_ms)
            .single()
            .map(|dt| dt.date_naive());
    }
    Local
        .timestamp_millis_opt(timestamp_ms)
        .single()
        .map(|dt| dt.date_naive())
}

fn tz_cache_key(tz: Option<FixedOffset>) -> String {
    if let Some(offset) = tz {
        return format!("fixed:{}", offset.local_minus_utc());
    }
    let now = Local::now();
    format!(
        "local:{}:{}",
        now.offset().local_minus_utc(),
        now.format("%Z")
    )
}

// ---------------------------------------------------------------------------
// Path discovery and cache
// ---------------------------------------------------------------------------

pub fn find_projects_roots() -> Vec<PathBuf> {
    crate::paths::projects_roots()
        .into_iter()
        .filter(|p| p.is_dir())
        .collect()
}

pub fn default_cache_path() -> PathBuf {
    crate::paths::usage_cache_path()
}

fn transcript_files(roots: &[PathBuf]) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                walk(&path, out);
            } else if ft.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"))
            {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    for root in roots {
        walk(root, &mut files);
    }
    files.sort_by_key(|p| p.to_string_lossy().to_lowercase());
    files
}

fn resolved_string(path: &Path) -> String {
    fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn mtime_ns(meta: &fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn fingerprint(
    roots: &[PathBuf],
    files: &[PathBuf],
    tz_key: &str,
    log_files: &[PathBuf],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("usage-cache-v{CACHE_VERSION}\n"));
    hasher.update(format!(
        "{}|{}|{}|{}|{}\n",
        RATE_INPUT_PER_MILLION,
        RATE_CACHED_PER_MILLION,
        RATE_OUTPUT_PER_MILLION,
        CREDITS_PER_USD,
        tz_key
    ));
    let mut root_strings: Vec<String> = roots.iter().map(|r| resolved_string(r)).collect();
    root_strings.sort();
    for root in root_strings {
        hasher.update(root.as_bytes());
        hasher.update(b"\n");
    }
    for path in files.iter().chain(log_files.iter()) {
        let Ok(stat) = fs::metadata(path) else { continue };
        hasher.update(resolved_string(path).as_bytes());
        hasher.update(b"\0");
        hasher.update(mtime_ns(&stat).to_string().as_bytes());
        hasher.update(b"\0");
        hasher.update(stat.len().to_string().as_bytes());
        hasher.update(b"\n");
    }
    format!("{:x}", hasher.finalize())
}

#[derive(Debug, Serialize, Deserialize)]
struct CachePayload {
    version: u32,
    fingerprint: String,
    generated_at: String,
    roots: Vec<String>,
    files_scanned: usize,
    days: BTreeMap<String, UsageTotals>,
    models: BTreeMap<String, UsageTotals>,
    #[serde(default)]
    projects: BTreeMap<String, UsageTotals>,
    #[serde(default)]
    speeds: BTreeMap<String, ModelSpeed>,
}

fn load_cache(cache_path: &Path, fingerprint: &str) -> Option<UsageReport> {
    let text = fs::read_to_string(cache_path).ok()?;
    let data: Value = serde_json::from_str(&text).ok()?;
    if data.get("version").and_then(Value::as_u64) != Some(CACHE_VERSION as u64) {
        return None;
    }
    if data.get("fingerprint").and_then(Value::as_str) != Some(fingerprint) {
        return None;
    }
    let days_value = data.get("days")?.as_object()?;
    let models_value = data.get("models")?.as_object()?;
    let parse_totals = |value: &Value| -> UsageTotals {
        let mut t = UsageTotals {
            calls: value_as_i64(value.get("calls")),
            paid_calls: value_as_i64(value.get("paid_calls")),
            free_calls: value_as_i64(value.get("free_calls")),
            credits_used: sanitize_float(value_as_f64(value.get("credits_used"))),
            free_value: sanitize_float(value_as_f64(value.get("free_value"))),
            uncached_tokens: value_as_i64(value.get("uncached_tokens")).max(0),
            cached_tokens: value_as_i64(value.get("cached_tokens")).max(0),
            output_tokens: value_as_i64(value.get("output_tokens")).max(0),
        };
        if t.calls == 0 && t.total_tokens() == 0 {
            t = UsageTotals::default();
        }
        t
    };
    let mut days = BTreeMap::new();
    for (k, v) in days_value {
        days.insert(k.clone(), parse_totals(v));
    }
    let mut models = BTreeMap::new();
    for (k, v) in models_value {
        models.insert(k.clone(), parse_totals(v));
    }
    let mut projects = BTreeMap::new();
    if let Some(projects_value) = data.get("projects").and_then(Value::as_object) {
        for (k, v) in projects_value {
            projects.insert(k.clone(), parse_totals(v));
        }
    }
    let speeds = data
        .get("speeds")
        .and_then(|v| serde_json::from_value::<BTreeMap<String, ModelSpeed>>(v.clone()).ok())
        .unwrap_or_default();
    let roots = data
        .get("roots")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Some(UsageReport {
        days,
        models,
        projects,
        speeds,
        roots,
        files_scanned: value_as_i64(data.get("files_scanned")).max(0) as usize,
        generated_at: data
            .get("generated_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        from_cache: true,
        missing_roots: Vec::new(),
    })
}

fn save_cache(cache_path: &Path, fingerprint: &str, report: &UsageReport) {
    let payload = CachePayload {
        version: CACHE_VERSION,
        fingerprint: fingerprint.to_string(),
        generated_at: report.generated_at.clone(),
        roots: report.roots.clone(),
        files_scanned: report.files_scanned,
        days: report.days.clone(),
        models: report.models.clone(),
        projects: report.projects.clone(),
        speeds: report.speeds.clone(),
    };
    let Ok(text) = serde_json::to_string(&payload) else {
        return;
    };
    if let Some(parent) = cache_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = cache_path.with_file_name(format!(
        "{}.tmp",
        cache_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("usage_dashboard_cache.json")
    ));
    if fs::write(&tmp, text).is_ok() {
        if fs::rename(&tmp, cache_path).is_err() {
            let _ = fs::remove_file(&tmp);
        }
    }
}

/// Options for a transcript scan (timezone and cache overrides aid tests).
#[derive(Debug, Clone, Default)]
pub struct ScanOptions {
    pub tz: Option<FixedOffset>,
    pub now: Option<DateTime<FixedOffset>>,
    pub use_cache: bool,
    pub cache_path: Option<PathBuf>,
    /// Client log roots for per-model speed samples.  `None` scans the
    /// default WorkBuddy log folders only when scanning the default projects
    /// roots; an explicit `Some(vec![])` disables log scanning.
    pub log_roots: Option<Vec<PathBuf>>,
}

impl ScanOptions {
    pub fn cached() -> Self {
        Self {
            use_cache: true,
            ..Default::default()
        }
    }
}

/// Scan local transcripts and return daily/model usage totals.
pub fn scan_usage(roots: Option<Vec<PathBuf>>, options: &ScanOptions) -> UsageReport {
    let roots_were_default = roots.is_none();
    let roots = match roots {
        Some(list) => list,
        None => crate::paths::projects_roots(),
    };
    let existing: Vec<PathBuf> = roots.iter().filter(|r| r.is_dir()).cloned().collect();
    let missing: Vec<String> = roots
        .iter()
        .filter(|r| !r.is_dir())
        .map(|r| r.to_string_lossy().into_owned())
        .collect();

    let logs_now = options.now.map(|n| n.with_timezone(&Local));
    let today = logs_now
        .map(|n| n.date_naive())
        .unwrap_or_else(|| Local::now().date_naive());
    let log_roots = match &options.log_roots {
        Some(list) => list.clone(),
        None if roots_were_default => crate::paths::log_roots(),
        None => Vec::new(),
    };
    let existing_logs: Vec<PathBuf> = log_roots.into_iter().filter(|r| r.is_dir()).collect();
    let log_files = collect_log_files(&existing_logs, today, LOG_SCAN_DAYS);

    let files = transcript_files(&existing);
    let tz_key = tz_cache_key(options.tz);
    let fp = fingerprint(&existing, &files, &tz_key, &log_files);
    let cache_file = options
        .cache_path
        .clone()
        .unwrap_or_else(default_cache_path);

    if options.use_cache && !existing.is_empty() {
        if let Some(mut cached) = load_cache(&cache_file, &fp) {
            cached.missing_roots = missing.clone();
            return cached;
        }
    }

    let mut days: BTreeMap<String, UsageTotals> = BTreeMap::new();
    let mut models: BTreeMap<String, UsageTotals> = BTreeMap::new();
    let mut projects: BTreeMap<String, UsageTotals> = BTreeMap::new();
    let mut seen_message_ids: HashSet<String> = HashSet::new();
    let mut files_scanned = 0usize;

    for path in &files {
        files_scanned += 1;
        let Ok(file) = fs::File::open(path) else {
            continue;
        };
        let reader = BufReader::new(file);
        for line in reader.lines() {
            let Ok(line) = line else { continue };
            if !line.contains("\"rawUsage\"") {
                continue;
            }
            let Ok(obj) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let Some(record) = extract_usage_record(&obj) else {
                continue;
            };
            if !seen_message_ids.insert(record.message_id.clone()) {
                continue;
            }
            let Some(day) = timestamp_to_date(record.timestamp_ms, options.tz) else {
                continue;
            };
            let day_key = day.format("%Y-%m-%d").to_string();
            add_record(days.entry(day_key).or_default(), &record);
            add_record(models.entry(record.model.clone()).or_default(), &record);
            let project_key = if record.project.trim().is_empty() {
                fallback_project_name(path)
            } else {
                record.project.clone()
            };
            add_record(projects.entry(project_key).or_default(), &record);
        }
    }

    let mut speeds: BTreeMap<String, ModelSpeed> = BTreeMap::new();
    for path in &log_files {
        scan_log_speeds(path, &mut speeds);
    }

    let generated_at = match options.now {
        Some(now) => now.format("%Y-%m-%dT%H:%M:%S%:z").to_string(),
        None => Local::now().format("%Y-%m-%dT%H:%M:%S%:z").to_string(),
    };

    let report = UsageReport {
        days,
        models,
        projects,
        speeds,
        roots: existing
            .iter()
            .map(|r| r.to_string_lossy().into_owned())
            .collect(),
        files_scanned,
        generated_at,
        from_cache: false,
        missing_roots: missing,
    };
    if options.use_cache && !existing.is_empty() {
        save_cache(&cache_file, &fp, &report);
    }
    report
}

// ---------------------------------------------------------------------------
// Client log speed samples
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct SpeedSample {
    pub model: String,
    pub output_tokens: i64,
    pub duration_ms: f64,
    pub ttft_ms: f64,
    pub timestamp_ms: Option<i64>,
}

fn fallback_project_name(path: &Path) -> String {
    path.parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Unknown project")
        .to_string()
}

fn collect_log_files(roots: &[PathBuf], today: NaiveDate, max_days: i64) -> Vec<PathBuf> {
    let cutoff = today - chrono::Duration::days(max_days);
    let mut files = Vec::new();
    for root in roots {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(date) = NaiveDate::parse_from_str(name, "%Y-%m-%d").ok() else {
                continue;
            };
            if date < cutoff || date > today {
                continue;
            }
            let Ok(inner) = fs::read_dir(&path) else {
                continue;
            };
            for item in inner.flatten() {
                let log_path = item.path();
                if log_path.is_file()
                    && log_path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("log"))
                {
                    files.push(log_path);
                }
            }
        }
    }
    files.sort_by_key(|p| p.to_string_lossy().to_lowercase());
    files
}

/// Parse the `[MM/DD/YYYY, H:MM:SS AM.mmm]` prefix used by client logs.
pub fn parse_log_line_timestamp(line: &str) -> Option<i64> {
    let start = line.find('[')? + 1;
    let end = line[start..].find(']')? + start;
    let inside = &line[start..end];
    let (date_part, time_part) = inside.split_once(", ")?;
    let mut date_parts = date_part.split('/');
    let month: u32 = date_parts.next()?.trim().parse().ok()?;
    let day: u32 = date_parts.next()?.trim().parse().ok()?;
    let year: i32 = date_parts.next()?.trim().parse().ok()?;
    if date_parts.next().is_some() {
        return None;
    }
    let time_part = time_part.trim();
    let (clock_raw, suffix) = match time_part.rsplit_once(' ') {
        Some((c, p)) => (c.trim(), p.trim()),
        None => (time_part, ""),
    };
    let suffix_upper = suffix.to_ascii_uppercase();
    let ampm = if suffix_upper.starts_with("AM") {
        "AM"
    } else if suffix_upper.starts_with("PM") {
        "PM"
    } else {
        ""
    };
    let millis_text = match clock_raw.split_once('.') {
        Some((_, ms)) => ms,
        None => suffix.split_once('.').map(|(_, ms)| ms).unwrap_or(""),
    };
    let mut digits: String = millis_text.trim().chars().take(3).collect();
    while digits.len() < 3 {
        digits.push('0');
    }
    let millis = if digits.is_empty() {
        0
    } else {
        digits.parse::<u32>().ok()?
    };
    let clock = clock_raw.split_once('.').map(|(c, _)| c.trim()).unwrap_or(clock_raw);
    let mut time_parts = clock.split(':');
    let mut hour: u32 = time_parts.next()?.trim().parse().ok()?;
    let minute: u32 = time_parts.next()?.trim().parse().ok()?;
    let second: u32 = time_parts.next()?.trim().parse().ok()?;
    if time_parts.next().is_some() {
        return None;
    }
    if ampm == "PM" && hour < 12 {
        hour += 12;
    } else if ampm == "AM" && hour == 12 {
        hour = 0;
    }
    let naive = NaiveDate::from_ymd_opt(year, month, day)?
        .and_hms_milli_opt(hour, minute, second, millis)?;
    let local = Local.from_local_datetime(&naive).single()
        .or_else(|| Local.from_local_datetime(&naive).earliest())?;
    Some(local.timestamp_millis())
}

/// Parse one `agent.model_call.completed` client log line into a speed sample.
pub fn parse_speed_log_line(line: &str) -> Option<SpeedSample> {
    if !line.contains("agent.model_call.completed") {
        return None;
    }
    let json_start = line
        .find("{\"model\"")
        .or_else(|| line[line.find("agent.model_call.completed")?..].find('{').map(|i| i + line.find("agent.model_call.completed").unwrap_or(0)))
        .or_else(|| line.find('{'))?;
    let value: Value = serde_json::from_str(line[json_start..].trim()).ok()?;
    if value.get("event_name").and_then(Value::as_str) != Some("agent.model_call.completed") {
        return None;
    }
    if let Some(result) = value.get("result").and_then(Value::as_str) {
        if !result.eq_ignore_ascii_case("success") {
            return None;
        }
    }
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let output_tokens = value_as_i64(
        value
            .get("output_tokens")
            .or_else(|| value.get("completion_tokens")),
    );
    let duration_ms = value_as_f64(value.get("duration_ms"));
    let ttft_ms = value_as_f64(
        value
            .get("time_to_first_token_ms")
            .or_else(|| value.get("ttft_ms")),
    );
    if output_tokens <= 0 || !duration_ms.is_finite() || duration_ms <= 0.0 {
        return None;
    }
    Some(SpeedSample {
        model,
        output_tokens,
        duration_ms,
        ttft_ms: if ttft_ms.is_finite() { ttft_ms.max(0.0) } else { 0.0 },
        timestamp_ms: parse_log_line_timestamp(line),
    })
}

fn scan_log_speeds(path: &Path, speeds: &mut BTreeMap<String, ModelSpeed>) {
    let Ok(file) = fs::File::open(path) else {
        return;
    };
    let reader = BufReader::new(file);
    for line in reader.lines() {
        let Ok(line) = line else { continue };
        if !line.contains("agent.model_call.completed") {
            continue;
        }
        let Some(sample) = parse_speed_log_line(&line) else {
            continue;
        };
        speeds
            .entry(sample.model)
            .or_default()
            .add_sample(sample.output_tokens, sample.duration_ms, sample.ttft_ms);
    }
}

fn file_mtime_ms(path: &Path) -> i64 {
    fs::metadata(path)
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn tail_last_speed_sample(path: &Path) -> Option<SpeedSample> {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL_BYTES: u64 = 512 * 1024;
    let mut file = fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::with_capacity((len - start) as usize);
    file.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    for line in text.lines().rev() {
        if !line.contains("agent.model_call.completed") {
            continue;
        }
        if let Some(sample) = parse_speed_log_line(line) {
            return Some(sample);
        }
    }
    None
}

/// Latest local call speed sample read from the tail of the newest logs.
pub fn live_speed(log_roots: Option<Vec<PathBuf>>, now_ms: i64) -> Option<LiveSpeed> {
    let roots = log_roots.unwrap_or_else(crate::paths::log_roots);
    let existing: Vec<PathBuf> = roots.into_iter().filter(|r| r.is_dir()).collect();
    if existing.is_empty() {
        return None;
    }
    let today = Local
        .timestamp_millis_opt(now_ms)
        .single()
        .map(|dt| dt.date_naive())
        .unwrap_or_else(|| Local::now().date_naive());
    let mut files = collect_log_files(&existing, today, 3);
    files.sort_by(|a, b| file_mtime_ms(b).cmp(&file_mtime_ms(a)));
    files.truncate(8);
    let mut best: Option<(i64, SpeedSample)> = None;
    for path in files {
        let fallback = file_mtime_ms(&path);
        let Some(sample) = tail_last_speed_sample(&path) else {
            continue;
        };
        let at_ms = sample.timestamp_ms.unwrap_or(fallback);
        if best.as_ref().map(|(t, _)| at_ms > *t).unwrap_or(true) {
            best = Some((at_ms, sample));
        }
    }
    let (at_ms, sample) = best?;
    let age_secs = ((now_ms - at_ms).max(0)) / 1000;
    let duration_s = sample.duration_ms / 1000.0;
    let tokens_per_sec = sample.output_tokens as f64 / duration_s;
    let ttft = sample.ttft_ms.clamp(0.0, sample.duration_ms);
    let generation_s = (sample.duration_ms - ttft) / 1000.0;
    let generation_tokens_per_sec = if generation_s > 0.0 {
        sample.output_tokens as f64 / generation_s
    } else {
        tokens_per_sec
    };
    Some(LiveSpeed {
        model: sample.model,
        tokens_per_sec,
        generation_tokens_per_sec,
        ttft_ms: ttft.round() as i64,
        output_tokens: sample.output_tokens,
        duration_ms: sample.duration_ms.round() as i64,
        age_secs,
        active: age_secs <= LIVE_ACTIVE_SECS,
    })
}

/// Format a token-per-second value consistently across the UI.
pub fn format_tps(value: f64) -> String {
    if !value.is_finite() || value <= 0.0 {
        "0.0".to_string()
    } else if value >= 100.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    }
}

// ---------------------------------------------------------------------------
// Display helpers
// ---------------------------------------------------------------------------

fn add_thousands(formatted: &str) -> String {
    let (sign, unsigned) = if let Some(rest) = formatted.strip_prefix('-') {
        ("-", rest)
    } else {
        ("", formatted)
    };
    let (int_part, frac_part) = match unsigned.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (unsigned, None),
    };
    let mut out = String::new();
    for (i, ch) in int_part.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    let grouped: String = out.chars().rev().collect();
    match frac_part {
        Some(frac) => format!("{sign}{grouped}.{frac}"),
        None => format!("{sign}{grouped}"),
    }
}

pub fn format_tokens(value: i64) -> String {
    let sign = if value < 0 { "-" } else { "" };
    let number = value.unsigned_abs();
    if number >= 1_000_000_000 {
        format!("{sign}{:.2}B", number as f64 / 1_000_000_000.0)
    } else if number >= 1_000_000 {
        format!("{sign}{:.1}M", number as f64 / 1_000_000.0)
    } else if number >= 1_000 {
        format!("{sign}{:.1}K", number as f64 / 1_000.0)
    } else {
        format!("{sign}{number}")
    }
}

pub fn format_credits(value: f64) -> String {
    let value = if value.is_finite() { value } else { 0.0 };
    let sign = if value < 0.0 { "-" } else { "" };
    let number = value.abs();
    if number >= 1000.0 {
        format!("{sign}{}", add_thousands(&format!("{number:.0}")))
    } else if number >= 100.0 {
        format!("{sign}{}", add_thousands(&format!("{number:.1}")))
    } else if number >= 1.0 {
        format!("{sign}{}", add_thousands(&format!("{number:.2}")))
    } else if number == 0.0 {
        "0".to_string()
    } else {
        let s = format!("{number:.3}");
        let s = s.trim_end_matches('0').trim_end_matches('.');
        format!("{sign}{s}")
    }
}

pub fn format_usd(value: f64) -> String {
    let value = if value.is_finite() { value } else { 0.0 };
    let sign = if value < 0.0 { "-" } else { "" };
    format!("{sign}${}", add_thousands(&format!("{:.2}", value.abs())))
}

/// Start of a 53-week heatmap calendar ending on the week containing `today`.
pub fn heatmap_start(today: NaiveDate) -> NaiveDate {
    // GitHub-style calendar: 53 columns of weeks, weeks start on Sunday.
    let weekday_from_sun = today.weekday().num_days_from_sunday() as i64;
    let end_of_week = today + chrono::Duration::days(6 - weekday_from_sun);
    end_of_week - chrono::Duration::days(53 * 7 - 1)
}

/// Local date helper used by the UI.
pub fn local_today() -> NaiveDate {
    Local::now().date_naive()
}

/// Format a local time-of-day string for a millisecond timestamp.
pub fn format_time_ms(ms: i64) -> String {
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "-".to_string())
}

/// Convert a local naive date/time to epoch milliseconds.
pub fn local_datetime_ms(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> Option<i64> {
    let date = NaiveDate::from_ymd_opt(year, month, day)?;
    let naive = date.and_hms_opt(hour, minute, 0)?;
    Local
        .from_local_datetime(&naive)
        .single()
        .map(|dt| dt.timestamp_millis())
}

/// Kept for callers that want the local UTC offset in seconds.
pub fn local_offset_seconds() -> i32 {
    let now = Local::now();
    now.offset().local_minus_utc() + if now.nanosecond() == 0 { 0 } else { 0 }
}

/// Empty report helper for callers before the first scan finishes.
pub fn empty_report() -> UsageReport {
    UsageReport::default()
}

/// Convenience: aggregate totals for a model name.
pub fn model_totals<'a>(report: &'a UsageReport, model: &str) -> Option<&'a UsageTotals> {
    report.models.get(model)
}

/// Convenience: map of ISO date -> totals for heatmap drawing.
pub fn day_map(report: &UsageReport) -> HashMap<String, UsageTotals> {
    report
        .days
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// Used by tests and the dashboard to format the date label.
pub fn format_day(date: NaiveDate) -> String {
    date.format("%Y-%m-%d").to_string()
}

/// Ensure a datetime is converted to a fixed offset for cache keys.
pub fn fixed_offset(hours: i32) -> Option<FixedOffset> {
    FixedOffset::east_opt(hours * 3600)
}

/// Current time in a fixed offset, helpful for deterministic tests.
pub fn now_at_offset(hours: i32) -> Option<DateTime<FixedOffset>> {
    let offset = FixedOffset::east_opt(hours * 3600)?;
    Some(chrono::Utc::now().with_timezone(&offset))
}

/// Last modified helper retained for callers that fingerprint files.
pub fn file_modified_ns(path: &Path) -> u128 {
    fs::metadata(path).map(|m| mtime_ns(&m)).unwrap_or(0)
}

/// Build a deterministic system timestamp string (seconds precision).
pub fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn unix_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[allow(dead_code)]
fn _keep_datelike_imports(d: DateTime<FixedOffset>) -> i32 {
    d.day() as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use serde_json::json;

    fn utc_ms(y: i32, m: u32, d: u32, h: u32, min: u32) -> i64 {
        FixedOffset::east_opt(0)
            .unwrap()
            .with_ymd_and_hms(y, m, d, h, min, 0)
            .single()
            .unwrap()
            .timestamp_millis()
    }

    #[test]
    fn estimate_credits_uses_fitted_rates() {
        let one_million_each = estimate_credits(1_000_000, 1_000_000, 1_000_000);
        let expected = RATE_INPUT_PER_MILLION + RATE_CACHED_PER_MILLION + RATE_OUTPUT_PER_MILLION;
        assert!((one_million_each - expected).abs() < 1e-9);
        assert_eq!(estimate_credits(0, 0, 0), 0.0);
        assert_eq!(estimate_credits(-100, -100, -100), 0.0);
        assert!((estimate_credits(1_000_000, 0, 0) - RATE_INPUT_PER_MILLION).abs() < 1e-9);
    }

    #[test]
    fn totals_helpers_and_sanitizing() {
        let mut a = UsageTotals {
            calls: 2,
            paid_calls: 1,
            free_calls: 1,
            credits_used: 100.0,
            free_value: 117.0,
            uncached_tokens: 10,
            cached_tokens: 20,
            output_tokens: 30,
        };
        assert_eq!(a.total_tokens(), 60);
        assert_eq!(a.total_credits(), 217.0);
        assert!((a.paid_usd() - 100.0 / 117.0).abs() < 1e-9);
        assert!((a.saved_usd() - 1.0).abs() < 1e-9);
        assert!((a.total_usd() - 217.0 / 117.0).abs() < 1e-9);

        let b = UsageTotals {
            calls: 1,
            ..Default::default()
        };
        a.add(&b);
        assert_eq!(a.calls, 3);
        assert_eq!(a.merged(&b).calls, 4);

        let cleaned = UsageTotals {
            credits_used: f64::NAN,
            free_value: -5.0,
            ..Default::default()
        }
        .sanitized();
        assert_eq!(cleaned.credits_used, 0.0);
        assert_eq!(cleaned.free_value, 0.0);
    }

    #[test]
    fn extract_usage_record_handles_fields_and_fallbacks() {
        let obj = json!({
            "timestamp": 1_700_000_000_000i64,
            "sessionId": "sess-1",
            "id": "fallback-id",
            "providerData": {
                "rawUsage": {
                    "prompt_tokens": 1000,
                    "completion_tokens": 200,
                    "prompt_cache_hit_tokens": 300,
                    "prompt_cache_miss_tokens": 700,
                    "credit": 4.25
                },
                "model": "deepseek-v4.1-flash",
                "conversationRequestId": "req-1",
                "stepSeq": 2
            }
        });
        let rec = extract_usage_record(&obj).expect("record");
        assert_eq!(rec.timestamp_ms, 1_700_000_000_000);
        assert_eq!(rec.message_id, "fallback-id");
        assert_eq!(rec.model, "deepseek-v4.1-flash");
        assert_eq!(rec.credit, 4.25);
        assert_eq!(rec.uncached_tokens, 700);
        assert_eq!(rec.cached_tokens, 300);
        assert_eq!(rec.output_tokens, 200);

        // Cache details fallback, derived message id, and model fallback.
        let obj2 = json!({
            "timestamp": 1_700_000_000_000i64,
            "providerData": {
                "rawUsage": {
                    "prompt_tokens": 500,
                    "completion_tokens": 50,
                    "prompt_tokens_details": {"cached_tokens": 200},
                    "credit": "2.5"
                },
                "requestModelName": "glm-5.3-flash",
                "sessionId": "s",
                "step": 3
            }
        });
        let rec2 = extract_usage_record(&obj2).expect("record");
        assert_eq!(rec2.model, "glm-5.3-flash");
        assert_eq!(rec2.cached_tokens, 200);
        assert_eq!(rec2.uncached_tokens, 300);
        assert_eq!(rec2.credit, 2.5);
        assert_eq!(rec2.message_id, "s::3:1700000000000");

        // Invalid/missing timestamps and provider data are ignored.
        let bad_ts = json!({
            "timestamp": "1700000000000",
            "providerData": {"rawUsage": {}, "model": "m"}
        });
        assert!(extract_usage_record(&bad_ts).is_none());
        let zero_ts = json!({
            "timestamp": 0,
            "providerData": {"rawUsage": {}, "model": "m"}
        });
        assert!(extract_usage_record(&zero_ts).is_none());
        assert!(extract_usage_record(&json!({"timestamp": 1})).is_none());
    }

    #[test]
    fn display_formatters() {
        assert_eq!(format_tokens(0), "0");
        assert_eq!(format_tokens(999), "999");
        assert_eq!(format_tokens(1_500), "1.5K");
        assert_eq!(format_tokens(2_500_000), "2.5M");
        assert_eq!(format_tokens(25_030_000_000), "25.03B");
        assert_eq!(format_tokens(-1_500), "-1.5K");

        assert_eq!(format_credits(0.0), "0");
        assert_eq!(format_credits(0.375), "0.375");
        assert_eq!(format_credits(12.345), "12.35");
        assert_eq!(format_credits(196.4), "196.4");
        assert_eq!(format_credits(1234.5), "1,234");
        assert_eq!(format_credits(23_186.2), "23,186");
        assert_eq!(format_credits(f64::NAN), "0");

        assert_eq!(format_usd(0.0), "$0.00");
        assert_eq!(format_usd(161.88), "$161.88");
        assert_eq!(format_usd(1234.5), "$1,234.50");
        assert_eq!(format_usd(-2.5), "-$2.50");

        let today = NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        let start = heatmap_start(today);
        assert_eq!(start.weekday().num_days_from_sunday(), 0);
        assert!((today - start).num_days() >= 364);
        assert!((today - start).num_days() < 53 * 7);
        assert_eq!(format_day(today), "2026-12-22");
        assert!(local_datetime_ms(2026, 12, 22, 10, 30).is_some());
        assert!(local_datetime_ms(2026, 13, 22, 10, 30).is_none());
        assert_eq!(format_time_ms(0).is_empty(), false);
    }

    #[test]
    fn scan_usage_dedupes_and_estimates_free_value() {
        let tmp = TempDir::new("usage_scan");
        let root = tmp.join("projects");
        std::fs::create_dir_all(root.join("demo")).unwrap();

        let paid_ms = utc_ms(2026, 12, 20, 10, 0);
        let free_ms = utc_ms(2026, 12, 21, 10, 0);
        let paid = json!({
            "timestamp": paid_ms,
            "sessionId": "s1",
            "providerData": {
                "rawUsage": {
                    "prompt_tokens": 1000,
                    "completion_tokens": 500,
                    "prompt_cache_hit_tokens": 200,
                    "prompt_cache_miss_tokens": 800,
                    "credit": 12.5
                },
                "model": "deepseek-v4.1-flash",
                "messageId": "m1"
            }
        });
        let free = json!({
            "timestamp": free_ms,
            "sessionId": "s1",
            "providerData": {
                "rawUsage": {
                    "prompt_tokens": 2_000_000,
                    "completion_tokens": 1_000_000,
                    "prompt_tokens_details": {"cached_tokens": 1_000_000},
                    "credit": 0
                },
                "model": "glm-5.3-flash",
                "messageId": "m2"
            }
        });
        let invalid_ts = json!({
            "timestamp": "not-a-number",
            "providerData": {"rawUsage": {"credit": 1}, "model": "x"}
        });
        tmp.write(
            "projects/demo/a.jsonl",
            &format!(
                "{}\nnot json\n{}\n{}\n{}\n",
                paid, free, invalid_ts, paid
            ),
        );
        // Duplicate message id in a second file must be ignored.
        tmp.write("projects/demo/b.jsonl", &format!("{paid}\n"));

        let missing = tmp.join("does_not_exist");
        let opts = ScanOptions {
            tz: FixedOffset::east_opt(0),
            now: None,
            use_cache: false,
            cache_path: None,
            log_roots: Some(Vec::new()),
        };
        let report = scan_usage(Some(vec![root.clone(), missing.clone()]), &opts);
        assert_eq!(report.files_scanned, 2);
        assert_eq!(report.missing_roots.len(), 1);
        assert_eq!(report.days.len(), 2);

        let lifetime = report.sum_range(None, None);
        assert_eq!(lifetime.calls, 2);
        assert_eq!(lifetime.paid_calls, 1);
        assert_eq!(lifetime.free_calls, 1);
        assert!((lifetime.credits_used - 12.5).abs() < 1e-9);
        let expected_free = estimate_credits(1_000_000, 1_000_000, 1_000_000);
        assert!((lifetime.free_value - expected_free).abs() < 1e-9);
        assert_eq!(lifetime.uncached_tokens, 1_000_800);
        assert_eq!(lifetime.cached_tokens, 1_000_200);
        assert_eq!(lifetime.output_tokens, 1_000_500);

        let today = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
        let periods = report.period_totals(today);
        assert_eq!(periods["today"].calls, 1);
        assert_eq!(periods["today"].free_calls, 1);
        assert_eq!(periods["week"].calls, 2);
        assert_eq!(periods["month"].calls, 2);
        assert_eq!(periods["lifetime"].calls, 2);

        assert_eq!(report.models.len(), 2);
        let rows = report.model_rows();
        assert_eq!(rows[0].model, "glm-5.3-flash"); // higher credit value first
        assert_eq!(report.latest_day(), Some(today));
        assert_eq!(report.day_rows().len(), 2);
        assert_eq!(model_totals(&report, "deepseek-v4.1-flash").unwrap().calls, 1);
    }

    #[test]
    fn scan_usage_cache_roundtrip_and_invalidation() {
        let tmp = TempDir::new("usage_cache");
        let root = tmp.join("projects");
        let paid_ms = utc_ms(2026, 12, 20, 10, 0);
        let line = |id: &str, credit: f64| {
            json!({
                "timestamp": paid_ms,
                "providerData": {
                    "rawUsage": {"prompt_tokens": 100, "completion_tokens": 10, "credit": credit},
                    "model": "deepseek-v4.1-flash",
                    "messageId": id
                }
            })
            .to_string()
        };
        tmp.write("projects/demo/a.jsonl", &format!("{}\n", line("m1", 1.0)));

        let cache_path = tmp.join("cache.json");
        let opts = ScanOptions {
            tz: FixedOffset::east_opt(0),
            now: None,
            use_cache: true,
            cache_path: Some(cache_path.clone()),
            log_roots: Some(Vec::new()),
        };
        let first = scan_usage(Some(vec![root.clone()]), &opts);
        assert!(!first.from_cache);
        assert_eq!(first.sum_range(None, None).calls, 1);
        assert!(cache_path.is_file());

        let second = scan_usage(Some(vec![root.clone()]), &opts);
        assert!(second.from_cache);
        assert_eq!(second.sum_range(None, None).calls, 1);
        assert!((second.sum_range(None, None).credits_used - 1.0).abs() < 1e-9);

        tmp.write(
            "projects/demo/a.jsonl",
            &format!("{}\n{}\n", line("m1", 1.0), line("m2", 2.0)),
        );
        let third = scan_usage(Some(vec![root]), &opts);
        assert!(!third.from_cache);
        assert_eq!(third.sum_range(None, None).calls, 2);
        assert!((third.sum_range(None, None).credits_used - 3.0).abs() < 1e-9);
    }

    #[test]
    fn log_speed_parsing_and_live_sample() {
        let line = "[12/21/2026, 10:00:00 AM.500] [Info] [pid=1] {\"model\":\"kimi-k3.2-flash\",\"time_to_first_token_ms\":1000,\"output_tokens\":200,\"duration_ms\":4000,\"result\":\"success\",\"event_name\":\"agent.model_call.completed\"}";
        let ts = parse_log_line_timestamp(line).expect("timestamp");
        let expected_ts = local_datetime_ms(2026, 12, 21, 10, 0).unwrap() + 500;
        assert_eq!(ts, expected_ts);
        let sample = parse_speed_log_line(line).expect("speed sample");
        assert_eq!(sample.model, "kimi-k3.2-flash");
        assert_eq!(sample.output_tokens, 200);
        assert_eq!(sample.duration_ms, 4000.0);
        assert_eq!(sample.ttft_ms, 1000.0);

        let failed = line.replace("\"success\"", "\"failed\"");
        assert!(parse_speed_log_line(&failed).is_none());
        assert!(parse_speed_log_line("[Info] unrelated").is_none());

        let tmp = TempDir::new("live_speed");
        let logs = tmp.join("logs");
        std::fs::create_dir_all(logs.join("2026-12-21")).unwrap();
        tmp.write("logs/2026-12-21/client.log", &format!("{line}\n"));
        let live = live_speed(Some(vec![logs.clone()]), expected_ts + 5_500).expect("live");
        assert_eq!(live.model, "kimi-k3.2-flash");
        assert_eq!(live.age_secs, 5);
        assert!(live.active);
        assert!((live.tokens_per_sec - 50.0).abs() < 1e-9);
        assert!((live.generation_tokens_per_sec - (200.0 / 3.0)).abs() < 1e-9);
        assert_eq!(live.ttft_ms, 1000);

        let idle = live_speed(Some(vec![logs]), expected_ts + 120_000).expect("idle");
        assert!(!idle.active);
        assert_eq!(idle.age_secs, 120);
    }

    #[test]
    fn scan_groups_projects_and_model_speeds() {
        let tmp = TempDir::new("usage_projects");
        let root = tmp.join("projects");
        let logs = tmp.join("logs");
        std::fs::create_dir_all(root.join("ws-a")).unwrap();
        std::fs::create_dir_all(logs.join("2026-12-21")).unwrap();
        let ts = utc_ms(2026, 12, 21, 10, 0);
        let alpha = json!({
            "timestamp": ts,
            "cwd": "C:\\work\\alpha",
            "providerData": {
                "rawUsage": {"prompt_tokens": 100, "completion_tokens": 20, "credit": 2.0},
                "model": "kimi-k3.2-flash",
                "messageId": "p1"
            }
        });
        let beta = json!({
            "timestamp": ts + 1000,
            "cwd": "",
            "providerData": {
                "rawUsage": {"prompt_tokens": 300, "completion_tokens": 40, "credit": 0},
                "model": "deepseek-v4.1-flash",
                "messageId": "p2"
            }
        });
        tmp.write("projects/ws-a/session.jsonl", &format!("{alpha}\n{beta}\n"));
        let log_line = "[12/21/2026, 10:00:00 AM.500] [Info] [pid=1] {\"model\":\"kimi-k3.2-flash\",\"time_to_first_token_ms\":1000,\"output_tokens\":200,\"duration_ms\":4000,\"result\":\"success\",\"event_name\":\"agent.model_call.completed\"}";
        tmp.write("logs/2026-12-21/client.log", &format!("{log_line}\n"));

        let opts = ScanOptions {
            tz: FixedOffset::east_opt(0),
            now: FixedOffset::east_opt(0).unwrap().with_ymd_and_hms(2026, 12, 21, 12, 0, 0).single(),
            use_cache: false,
            cache_path: None,
            log_roots: Some(vec![logs]),
        };
        let report = scan_usage(Some(vec![root]), &opts);
        assert_eq!(report.projects.len(), 2);
        let rows = report.project_rows();
        assert_eq!(rows[0].label, "alpha");
        assert_eq!(rows[0].totals.calls, 1);
        assert_eq!(rows[1].label, "ws-a");
        assert_eq!(rows[1].totals.calls, 1);
        assert_eq!(project_label("C:\\work\\alpha"), "alpha");
        assert_eq!(project_label(""), "Unknown project");

        let speed = report.speeds.get("kimi-k3.2-flash").expect("model speed");
        assert_eq!(speed.calls, 1);
        assert_eq!(speed.output_tokens, 200);
        assert!((speed.tokens_per_sec() - 50.0).abs() < 1e-9);
        assert!((speed.generation_tokens_per_sec() - (200.0 / 3.0)).abs() < 1e-9);
        assert!((speed.avg_ttft_ms() - 1000.0).abs() < 1e-9);
        assert_eq!(format_tps(50.0), "50.0");
        assert_eq!(format_tps(123.4), "123");
        assert_eq!(format_tps(f64::NAN), "0.0");
    }
}
