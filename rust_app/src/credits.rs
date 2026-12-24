//! Daily credit check-in, balances and encrypted saved-credential handling.
//!
//! Decryption only happens in memory; decrypted tokens are never logged or
//! persisted.  The at-rest key is read from the running WorkBuddy client on
//! Windows, and every failure degrades to a clear English error.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use regex::bytes::Regex as BytesRegex;
use rust_decimal::prelude::*;
use rust_decimal::RoundingStrategy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::accounts::SavedAccount;
use crate::paths::Edition;

pub const INTL_BASE_URL: &str = "https://www.workbuddy.ai";
pub const DOMESTIC_BASE_URL: &str = "https://www.workbuddy.cn";
pub const CHECKIN_STATUS_PATH: &str = "/v2/billing/meter/checkin-activity-status";
pub const CHECKIN_CLAIM_PATH: &str = "/v2/billing/meter/daily-checkin";
pub const RESOURCE_SUMMARY_PATH: &str = "/billing/meter/get-user-resource-summary";
pub const CLIENT_USER_AGENT: &str = "WorkBuddyAI/5.12.5";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreditsError {
    General(String),
    CredentialsUnavailable(String),
    CredentialKeyMismatch(String),
}

impl CreditsError {
    pub fn message(&self) -> &str {
        match self {
            Self::General(s)
            | Self::CredentialsUnavailable(s)
            | Self::CredentialKeyMismatch(s) => s,
        }
    }
}

impl std::fmt::Display for CreditsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message())
    }
}

impl std::error::Error for CreditsError {}

fn general<S: Into<String>>(message: S) -> CreditsError {
    CreditsError::General(message.into())
}

/// Return a short English-only message (never echo CJK server text).
pub fn safe_message(value: Option<&Value>, fallback: &str) -> String {
    let Some(Value::String(text)) = value else {
        return fallback.to_string();
    };
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return fallback.to_string();
    }
    if collapsed.chars().any(|c| {
        matches!(c as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF)
    }) {
        return fallback.to_string();
    }
    collapsed.chars().take(200).collect()
}

pub fn optional_safe_message(value: Option<&Value>) -> String {
    safe_message(value, "")
}

pub fn safe_error(err: &CreditsError) -> String {
    err.message().to_string()
}

/// Format a credit value with at most two decimals, trimming zeros.
pub fn format_credit_amount(value: &Value) -> Result<String, CreditsError> {
    if value.is_boolean() || value.is_null() || value.is_array() || value.is_object() {
        return Err(general("WorkBuddy returned an invalid credit balance."));
    }
    let text = match value {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => return Err(general("WorkBuddy returned an invalid credit balance.")),
    };
    let Ok(dec) = Decimal::from_str_exact(text.trim()) else {
        return Err(general("WorkBuddy returned an invalid credit balance."));
    };
    let dec = dec.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero);
    if dec.is_zero() {
        return Ok("0".to_string());
    }
    let mut out = dec.to_string();
    if out.contains('.') {
        while out.ends_with('0') {
            out.pop();
        }
        if out.ends_with('.') {
            out.pop();
        }
    }
    Ok(out)
}

fn parsed_balance(credit: &AccountCredit) -> Option<Decimal> {
    if !credit.balance_ok {
        return None;
    }
    let text = credit.balance.trim();
    if text.is_empty() {
        return None;
    }
    Decimal::from_str_exact(text).ok()
}

/// Numeric credit balance, or `None` when the lookup failed.
pub fn balance_value(credit: &AccountCredit) -> Option<f64> {
    let dec = parsed_balance(credit)?;
    dec.to_string().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// True when a fetched balance is known and is zero (or below).
///
/// A failed lookup (`balance_ok == false`) is unknown, never zero.
pub fn balance_is_zero(credit: &AccountCredit) -> bool {
    parsed_balance(credit).map(|dec| dec <= Decimal::ZERO).unwrap_or(false)
}

/// True when a fetched balance is known and above zero.
pub fn balance_is_positive(credit: &AccountCredit) -> bool {
    parsed_balance(credit).map(|dec| dec > Decimal::ZERO).unwrap_or(false)
}

/// True when the account is known to hold fewer than `minimum` usable
/// credits (or none at all). Unknown balances are never treated as low.
pub fn balance_below_minimum(credit: &AccountCredit, minimum: f64) -> bool {
    match balance_value(credit) {
        Some(value) => value <= 0.0 || value < minimum,
        None => false,
    }
}

// ---------------------------------------------------------------------------
// Credential envelope decryption
// ---------------------------------------------------------------------------

fn decode_canonical_base64(value: Option<&Value>, label: &str) -> Result<Vec<u8>, CreditsError> {
    let Some(Value::String(text)) = value else {
        return Err(general(format!("Invalid {label} in saved credentials.")));
    };
    if text.is_empty() {
        return Err(general(format!("Invalid {label} in saved credentials.")));
    }
    let engine = base64::engine::general_purpose::STANDARD;
    let Ok(raw) = engine.decode(text.as_bytes()) else {
        return Err(general(format!("Invalid {label} in saved credentials.")));
    };
    if engine.encode(&raw) != *text {
        return Err(general(format!("Invalid {label} in saved credentials.")));
    }
    Ok(raw)
}

fn length_prefixed(value: &str) -> Vec<u8> {
    let raw = value.as_bytes();
    let mut out = Vec::with_capacity(4 + raw.len());
    out.extend_from_slice(&(raw.len() as u32).to_be_bytes());
    out.extend_from_slice(raw);
    out
}

fn field_aad(suite: u32, key_id: &str) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"WB-AAD\x00");
    out.push(0x01);
    out.extend_from_slice(&length_prefixed("WBEV1"));
    out.extend_from_slice(&length_prefixed("sym-v1"));
    out.extend_from_slice(&suite.to_be_bytes());
    out.extend_from_slice(&length_prefixed(key_id));
    out.push(0x02);
    out.push(0x00);
    out.push(0x00);
    out
}

/// Derive the AES-256 field key and key id from the build payload.
pub fn derive_key_material(secret_b64: &str) -> Result<(Vec<u8>, String), CreditsError> {
    let raw_secret = decode_canonical_base64(Some(&json!(secret_b64)), "at-rest key")?;
    if raw_secret.len() != 32 || raw_secret.iter().all(|b| *b == 0) {
        return Err(general("Invalid at-rest key payload."));
    }
    let key = Sha256::digest(secret_b64.as_bytes()).to_vec();
    let key_hash = Sha256::digest(&key);
    let key_id: String = key_hash.iter().take(8).map(|b| format!("{b:02x}")).collect();
    Ok((key, key_id))
}

/// Extract the `keyId` from a `$wbEncrypted` wrapper, if readable.
pub fn envelope_key_id(wrapper: &Value) -> Option<String> {
    let envelope = wrapper.get("envelope")?.as_str()?;
    if envelope.is_empty() {
        return None;
    }
    let raw = base64::engine::general_purpose::STANDARD
        .decode(envelope.as_bytes())
        .ok()?;
    let env: Value = serde_json::from_slice(&raw).ok()?;
    let key_id = env.get("keyId")?.as_str()?;
    let re = regex::Regex::new(r"^[0-9a-f]{16}$").unwrap();
    if re.is_match(key_id) {
        Some(key_id.to_string())
    } else {
        None
    }
}

/// Decrypt a `$wbEncrypted` field envelope.
pub fn decode_encrypted_field(
    wrapper: &Value,
    key: &[u8],
    key_id: &str,
) -> Result<String, CreditsError> {
    if key.len() != 32 {
        return Err(general("Invalid at-rest key length."));
    }
    let Some(envelope) = wrapper.get("envelope").and_then(Value::as_str) else {
        return Err(general(
            "Saved credentials are not in the expected format.",
        ));
    };
    let engine = base64::engine::general_purpose::STANDARD;
    let Ok(raw) = engine.decode(envelope.as_bytes()) else {
        return Err(general("Saved credential envelope is unreadable."));
    };
    let Ok(env) = serde_json::from_slice::<Value>(&raw) else {
        return Err(general("Saved credential envelope is unreadable."));
    };
    let Some(obj) = env.as_object() else {
        return Err(general("Saved credential envelope is unreadable."));
    };
    if env.get("keyId").and_then(Value::as_str) != Some(key_id) {
        return Err(CreditsError::CredentialKeyMismatch(
            "Saved credential key id does not match.".to_string(),
        ));
    }
    let suite = env.get("suite").and_then(Value::as_u64).unwrap_or(0);
    if suite != 1 {
        return Err(general("Unsupported saved credential encryption suite."));
    }
    let expected: HashSet<&str> = ["authTag", "ciphertext", "keyId", "nonce", "suite"]
        .into_iter()
        .collect();
    let keys: HashSet<&str> = obj.keys().map(String::as_str).collect();
    if keys != expected {
        return Err(general(
            "Saved credential envelope has unexpected fields.",
        ));
    }
    let nonce = decode_canonical_base64(env.get("nonce"), "nonce")?;
    let tag = decode_canonical_base64(env.get("authTag"), "authentication tag")?;
    let ciphertext = if env.get("ciphertext").and_then(Value::as_str) == Some("") {
        Vec::new()
    } else {
        decode_canonical_base64(env.get("ciphertext"), "ciphertext")?
    };
    if nonce.len() != 12 || tag.len() != 16 {
        return Err(general("Saved credential envelope has invalid lengths."));
    }
    let aad = field_aad(suite as u32, key_id);
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| general("Invalid at-rest key length."))?;
    let mut combined = ciphertext;
    combined.extend_from_slice(&tag);
    let plaintext = cipher
        .decrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &combined,
                aad: &aad,
            },
        )
        .map_err(|_| {
            CreditsError::CredentialKeyMismatch("Saved credential authentication failed.".to_string())
        })?;
    String::from_utf8(plaintext)
        .map_err(|_| general("Saved credential payload is not valid text."))
}

// ---------------------------------------------------------------------------
// At-rest key lookup (Windows client process, read-only)
// ---------------------------------------------------------------------------

static KEY_CACHE: OnceLock<Mutex<Option<(Vec<u8>, String)>>> = OnceLock::new();

fn key_cache() -> &'static Mutex<Option<(Vec<u8>, String)>> {
    KEY_CACHE.get_or_init(|| Mutex::new(None))
}

pub fn clear_at_rest_key_cache() {
    if let Ok(mut cache) = key_cache().lock() {
        *cache = None;
    }
}

#[cfg(windows)]
fn find_client_main_pids() -> Result<Vec<u32>, CreditsError> {
    use std::process::Command;
    let script = "Get-CimInstance Win32_Process -Filter \"Name like '%workbuddy%'\" | Select-Object Name,ProcessId,CommandLine | ConvertTo-Json -Compress";
    if let Ok(out) = Command::new("powershell")
        .args(["-NoProfile", "-Command", script])
        .output()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        if let Ok(value) = serde_json::from_str::<Value>(text.trim()) {
            let items: Vec<Value> = match value {
                Value::Array(items) => items,
                Value::Object(_) => vec![value],
                _ => Vec::new(),
            };
            let mut pids = Vec::new();
            let own_pid = std::process::id() as u64;
            for item in items {
                let name = item
                    .get("Name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !crate::process::is_client_process_name(name) {
                    continue;
                }
                let cmd = item
                    .get("CommandLine")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if cmd.contains("--type=") || cmd.contains("daemon-app-server-entry") {
                    continue;
                }
                if let Some(pid) = item.get("ProcessId").and_then(Value::as_u64) {
                    if pid != own_pid {
                        pids.push(pid as u32);
                    }
                }
            }
            if !pids.is_empty() {
                return Ok(pids);
            }
        }
    }
    let (procs, _) = crate::process::find_running_workbuddy_processes();
    let pids: Vec<u32> = procs
        .into_iter()
        .filter(|p| {
            let low = p.name.to_ascii_lowercase();
            crate::process::is_client_process_name(&p.name)
                && low.contains("workbuddy")
                && low.ends_with(".exe")
        })
        .map(|p| p.pid)
        .collect();
    Ok(pids)
}

#[cfg(not(windows))]
fn find_client_main_pids() -> Result<Vec<u32>, CreditsError> {
    Ok(Vec::new())
}

#[cfg(windows)]
fn iter_at_rest_secrets(pid: u32) -> Vec<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Memory::{
        VirtualQueryEx, MEMORY_BASIC_INFORMATION,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
    };

    let mut out = Vec::new();
    let key_re = BytesRegex::new(r#""atRestSecretKey"\s*:\s*"([A-Za-z0-9+/]{43}=)""#).unwrap();
    const READABLE: [u32; 7] = [0x02, 0x04, 0x08, 0x20, 0x40, 0x80, 0x10];
    const MEM_COMMIT: u32 = 0x1000;
    const MAX_REGION: usize = 64 * 1024 * 1024;

    unsafe {
        let handle = OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_INFORMATION, 0, pid);
        if handle.is_null() {
            return out;
        }
        let mut address: usize = 0;
        let mut mbi: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        let mbi_size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
        while address < 0x7FFF_FFFF_FFFF {
            let queried = VirtualQueryEx(
                handle,
                address as *const std::ffi::c_void,
                &mut mbi,
                mbi_size,
            );
            if queried == 0 {
                break;
            }
            let base = mbi.BaseAddress as usize;
            let size = mbi.RegionSize;
            if size == 0 {
                break;
            }
            if mbi.State == MEM_COMMIT
                && size > 0
                && size <= MAX_REGION
                && READABLE.contains(&(mbi.Protect & 0xFF))
            {
                let mut buffer = vec![0u8; size];
                let mut got: usize = 0;
                let ok = ReadProcessMemory(
                    handle,
                    base as *const std::ffi::c_void,
                    buffer.as_mut_ptr() as *mut std::ffi::c_void,
                    size,
                    &mut got,
                );
                if ok != 0 && got > 0 {
                    let data = &buffer[..got];
                    for caps in key_re.captures_iter(data) {
                        if let Ok(text) = std::str::from_utf8(&caps[1]) {
                            out.push(text.to_string());
                        }
                    }
                }
            }
            address = base.saturating_add(size);
        }
        CloseHandle(handle);
    }
    out
}

#[cfg(not(windows))]
fn iter_at_rest_secrets(_pid: u32) -> Vec<String> {
    Vec::new()
}

/// Return `(key_bytes, key_id)` from the running client, in memory only.
pub fn get_at_rest_key_material(
    expected_key_id: Option<&str>,
    force_refresh: bool,
) -> Result<(Vec<u8>, String), CreditsError> {
    let mut cache = match key_cache().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    if let Some((key, key_id)) = cache.as_ref() {
        if expected_key_id.is_none() || expected_key_id == Some(key_id.as_str()) {
            return Ok((key.clone(), key_id.clone()));
        }
        if !force_refresh && expected_key_id.is_some() && expected_key_id != Some(key_id.as_str()) {
            *cache = None;
        }
    }

    #[cfg(not(windows))]
    {
        return Err(general(
            "Reading saved credentials is only supported on Windows.",
        ));
    }
    #[cfg(windows)]
    {
        let pids = find_client_main_pids()?;
        if pids.is_empty() {
            return Err(general(
                "WorkBuddy is not running. Start it, then refresh credit balances.",
            ));
        }
        for pid in pids {
            for secret_b64 in iter_at_rest_secrets(pid) {
                let Ok((key, key_id)) = derive_key_material(&secret_b64) else {
                    continue;
                };
                if let Some(expected) = expected_key_id {
                    if key_id != expected {
                        continue;
                    }
                }
                *cache = Some((key.clone(), key_id.clone()));
                return Ok((key, key_id));
            }
        }
        Err(general(
            "Could not read the WorkBuddy credential key. Make sure WorkBuddy is fully started, then try again.",
        ))
    }
}

// ---------------------------------------------------------------------------
// API response parsers
// ---------------------------------------------------------------------------

fn require_success_body(body: &Value) -> Result<&serde_json::Map<String, Value>, CreditsError> {
    let Some(obj) = body.as_object() else {
        return Err(general("WorkBuddy returned an unexpected response."));
    };
    let code = obj.get("code");
    let is_zero = match code {
        Some(Value::Number(n)) => n.as_f64() == Some(0.0),
        _ => false,
    };
    if !is_zero {
        let code_text = match code {
            Some(Value::Number(n)) => n.to_string(),
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
            None => "unknown".to_string(),
        };
        let raw_msg = obj
            .get("msg")
            .filter(|v| !v.is_null())
            .or_else(|| obj.get("message"));
        let fallback = format!("WorkBuddy rejected the request (code {code_text}).");
        return Err(general(safe_message(raw_msg, &fallback)));
    }
    match obj.get("data") {
        Some(Value::Object(data)) => Ok(data),
        _ => Err(general("WorkBuddy returned no data.")),
    }
}

fn safe_int(value: Option<&Value>) -> i64 {
    match value {
        None | Some(Value::Null) => 0,
        Some(Value::Bool(b)) => i64::from(*b),
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Some(Value::String(s)) => !s.is_empty(),
        _ => false,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CheckinStatus {
    pub active: bool,
    pub today_checked_in: bool,
    pub daily_credit: String,
    pub today_credit: String,
    pub streak_days: i64,
    pub cumulative_days: i64,
    pub total_credits: Value,
}

pub fn parse_checkin_status(body: &Value) -> Result<CheckinStatus, CreditsError> {
    let data = require_success_body(body)?;
    let daily_num = data
        .get("daily_credit")
        .and_then(|v| format_credit_amount(v).ok())
        .unwrap_or_else(|| "0".to_string());
    let today_num = data
        .get("today_credit")
        .and_then(|v| format_credit_amount(v).ok())
        .unwrap_or_else(|| "0".to_string());
    Ok(CheckinStatus {
        active: truthy(data.get("active")),
        today_checked_in: truthy(data.get("today_checked_in")),
        daily_credit: daily_num,
        today_credit: today_num,
        streak_days: safe_int(data.get("streak_days")),
        cumulative_days: safe_int(data.get("cumulative_days")),
        total_credits: data.get("total_credits").cloned().unwrap_or_else(|| json!(0)),
    })
}

fn sum_resource_balances(data: &serde_json::Map<String, Value>) -> String {
    let mut total = Decimal::ZERO;
    for group_key in ["Packages", "CreditGroups"] {
        if let Some(Value::Array(items)) = data.get(group_key) {
            for item in items {
                let Some(value) = item.get("CycleRemainCapacity") else {
                    continue;
                };
                if value.is_null() {
                    continue;
                }
                let text = match value {
                    Value::Number(n) => n.to_string(),
                    Value::String(s) => s.clone(),
                    _ => continue,
                };
                if let Ok(dec) = Decimal::from_str_exact(text.trim()) {
                    total += dec;
                }
            }
        }
    }
    format_credit_amount(&json!(total.to_string())).unwrap_or_else(|_| "0".to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ResourceSummary {
    pub balance: String,
    pub is_paid: bool,
    pub subscription: String,
}

pub fn parse_resource_summary(body: &Value) -> Result<ResourceSummary, CreditsError> {
    let data = require_success_body(body)?;
    let mut balance = String::new();
    if let Some(raw_total) = data.get("TotalCredits") {
        if !raw_total.is_null() {
            if let Ok(text) = format_credit_amount(raw_total) {
                balance = text;
            }
        }
    }
    if balance.is_empty() {
        balance = sum_resource_balances(data);
    }
    let subscription = data
        .get("SubscriptionPackageName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Ok(ResourceSummary {
        balance,
        is_paid: truthy(data.get("IsPaidUser")),
        subscription,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ClaimResult {
    pub state: String,
    pub message: String,
    pub credit: String,
    pub streak_days: Option<i64>,
    pub checked_in_today: Option<bool>,
}

pub fn parse_claim_response(body: &Value) -> Result<ClaimResult, CreditsError> {
    let Some(obj) = body.as_object() else {
        return Err(general("WorkBuddy returned an unexpected response."));
    };
    let code = obj.get("code").cloned().unwrap_or(Value::Null);
    let code_num = match &code {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        _ => f64::NAN,
    };
    let payload = obj
        .get("data")
        .and_then(Value::as_object)
        .unwrap_or(obj);
    let raw_msg = payload
        .get("message")
        .filter(|v| !v.is_null() && v.as_str() != Some(""))
        .or_else(|| payload.get("msg").filter(|v| !v.is_null() && v.as_str() != Some("")))
        .or_else(|| obj.get("message").filter(|v| !v.is_null() && v.as_str() != Some("")))
        .or_else(|| obj.get("msg").filter(|v| !v.is_null() && v.as_str() != Some("")));
    let msg = optional_safe_message(raw_msg);

    if code_num == 0.0 {
        let mut credit = String::new();
        if let Some(credit_raw) = payload.get("credit") {
            if !credit_raw.is_null() {
                if let Ok(formatted) = format_credit_amount(credit_raw) {
                    if formatted != "0" {
                        credit = formatted;
                    }
                }
            }
        }
        let delayed = truthy(payload.get("credit_delayed"));
        let (state, message) = if delayed {
            (
                "claimed_delayed",
                if msg.is_empty() {
                    "Check-in accepted; credit delivery is delayed.".to_string()
                } else {
                    msg
                },
            )
        } else if !credit.is_empty() {
            ("claimed", format!("Checked in (+{credit} credits)."))
        } else {
            ("claimed", "Checked in.".to_string())
        };
        let streak_days = payload
            .get("streak_days")
            .filter(|v| !v.is_null())
            .and_then(|v| match v {
                Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
                Value::String(s) => s.trim().parse::<i64>().ok(),
                _ => None,
            });
        return Ok(ClaimResult {
            state: state.to_string(),
            message,
            credit,
            streak_days,
            checked_in_today: Some(true),
        });
    }

    let code_int = code_num as i64;
    let mapped = match code_int {
        1001 => Some(("already_checked_in", "Already checked in today.")),
        1002 => Some(("not_eligible", "This account is not eligible for check-in.")),
        1003 => Some(("event_ended", "The check-in event has ended.")),
        _ => None,
    };
    if let Some((state, default_msg)) = mapped {
        return Ok(ClaimResult {
            state: state.to_string(),
            message: if msg.is_empty() {
                default_msg.to_string()
            } else {
                msg
            },
            credit: String::new(),
            streak_days: None,
            checked_in_today: if state == "already_checked_in" {
                Some(true)
            } else {
                None
            },
        });
    }
    let code_text = match &code {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => "unknown".to_string(),
    };
    Ok(ClaimResult {
        state: "failed".to_string(),
        message: if msg.is_empty() {
            format!("Check-in failed (code {code_text}).")
        } else {
            msg
        },
        credit: String::new(),
        streak_days: None,
        checked_in_today: None,
    })
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

pub trait HttpTransport: Send + Sync {
    fn post_json(
        &self,
        url: &str,
        headers: &HashMap<String, String>,
        payload: &Value,
        timeout_secs: f64,
    ) -> Result<(u16, Option<Value>), String>;
}

pub struct UreqTransport;

impl HttpTransport for UreqTransport {
    fn post_json(
        &self,
        url: &str,
        headers: &HashMap<String, String>,
        payload: &Value,
        timeout_secs: f64,
    ) -> Result<(u16, Option<Value>), String> {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs_f64(timeout_secs.max(0.1)))
            .build();
        let mut req = agent.post(url);
        for (k, v) in headers {
            req = req.set(k, v);
        }
        match req.send_json(payload.clone()) {
            Ok(resp) => {
                let status = resp.status();
                let body = resp.into_string().ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
                Ok((status, body))
            }
            Err(ureq::Error::Status(code, resp)) => {
                let body = resp.into_string().ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
                Ok((code, body))
            }
            Err(_) => Err("Network error contacting WorkBuddy.".to_string()),
        }
    }
}

pub type KeyProvider =
    Arc<dyn Fn(Option<&str>, bool) -> Result<(Vec<u8>, String), CreditsError> + Send + Sync>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreditsAccount {
    pub uid: String,
    pub email: String,
    pub file: String,
}

impl From<&SavedAccount> for CreditsAccount {
    fn from(account: &SavedAccount) -> Self {
        Self {
            uid: account.uid.clone(),
            email: if account.email.is_empty() {
                account.uid.clone()
            } else {
                account.email.clone()
            },
            file: account.file.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountCredit {
    pub uid: String,
    pub email: String,
    pub balance: String,
    pub balance_ok: bool,
    pub balance_error: String,
    pub is_paid: Option<bool>,
    pub subscription: String,
    pub checked_in_today: Option<bool>,
    pub checkin_active: Option<bool>,
    pub checkin_state: String,
    pub checkin_message: String,
    pub checkin_credit: String,
    pub streak_days: Option<i64>,
    pub daily_credit: Option<String>,
}

impl AccountCredit {
    fn base(account: &CreditsAccount) -> Self {
        Self {
            uid: account.uid.clone(),
            email: if account.email.is_empty() {
                account.uid.clone()
            } else {
                account.email.clone()
            },
            balance: String::new(),
            balance_ok: false,
            balance_error: String::new(),
            is_paid: None,
            subscription: String::new(),
            checked_in_today: None,
            checkin_active: None,
            checkin_state: "not_run".to_string(),
            checkin_message: String::new(),
            checkin_credit: String::new(),
            streak_days: None,
            daily_credit: None,
        }
    }
}

pub struct CreditsClient {
    pub edition: Edition,
    pub custom_dir: Option<String>,
    pub base_url: String,
    pub timeout: f64,
    pub max_workers: usize,
    key_provider: Option<KeyProvider>,
    transport: Arc<dyn HttpTransport>,
    preflight_failure: String,
}

impl CreditsClient {
    pub fn new(edition: Edition, custom_dir: Option<&str>) -> Self {
        let env_url = std::env::var("WORKBUDDY_CREDITS_BASE_URL")
            .unwrap_or_default()
            .trim()
            .to_string();
        let default_url = match edition {
            Edition::Intl => INTL_BASE_URL,
            Edition::Domestic => DOMESTIC_BASE_URL,
        };
        let base_url = if env_url.is_empty() {
            default_url.to_string()
        } else {
            env_url
        }
        .trim_end_matches('/')
        .to_string();
        Self {
            edition,
            custom_dir: custom_dir.map(str::to_string),
            base_url,
            timeout: 20.0,
            max_workers: 6,
            key_provider: None,
            transport: Arc::new(UreqTransport),
            preflight_failure: String::new(),
        }
    }

    pub fn with_base_url(mut self, base_url: &str) -> Self {
        self.base_url = base_url.trim_end_matches('/').to_string();
        self
    }

    pub fn with_key_provider(mut self, provider: KeyProvider) -> Self {
        self.key_provider = Some(provider);
        self
    }

    pub fn with_transport(mut self, transport: Arc<dyn HttpTransport>) -> Self {
        self.transport = transport;
        self
    }

    fn read_info(&self, account: &CreditsAccount) -> Result<Value, CreditsError> {
        if account.file.is_empty() {
            return Err(general("Saved credentials file is missing."));
        }
        let text = fs::read_to_string(&account.file)
            .map_err(|_| general("Saved credentials file could not be read."))?;
        serde_json::from_str::<Value>(&text)
            .map_err(|_| general("Saved credentials file could not be read."))
    }

    fn resolve_key(
        &self,
        expected_key_id: Option<&str>,
        force: bool,
    ) -> Result<(Vec<u8>, String), CreditsError> {
        if let Some(provider) = &self.key_provider {
            return provider(expected_key_id, force);
        }
        get_at_rest_key_material(expected_key_id, force)
    }

    fn build_headers(
        &self,
        account: &CreditsAccount,
    ) -> Result<(HashMap<String, String>, Value), CreditsError> {
        let data = self.read_info(account)?;
        let auth = data.get("auth").cloned().unwrap_or_else(|| json!({}));
        let acc = data.get("account").cloned().unwrap_or_else(|| json!({}));
        let token_field = auth.get("accessToken");
        let token: String = match token_field {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            Some(Value::Object(_)) => {
                if !self.preflight_failure.is_empty() {
                    return Err(CreditsError::CredentialsUnavailable(
                        self.preflight_failure.clone(),
                    ));
                }
                let wrapper = token_field.unwrap();
                let expected_key_id = envelope_key_id(wrapper);
                let mut token: Option<String> = None;
                let mut last_exc: Option<CreditsError> = None;
                for attempt in 0..2 {
                    let result = self
                        .resolve_key(expected_key_id.as_deref(), attempt == 1)
                        .and_then(|(key, key_id)| decode_encrypted_field(wrapper, &key, &key_id));
                    match result {
                        Ok(value) => {
                            token = Some(value);
                            break;
                        }
                        Err(err @ CreditsError::CredentialKeyMismatch(_)) => {
                            last_exc = Some(err);
                            if self.key_provider.is_none() {
                                clear_at_rest_key_cache();
                            }
                            continue;
                        }
                        Err(err) => {
                            last_exc = Some(err);
                            break;
                        }
                    }
                }
                match token {
                    Some(value) => value,
                    None => {
                        let _ = last_exc;
                        return Err(CreditsError::CredentialsUnavailable(
                            "Could not decrypt saved credentials for this account.".to_string(),
                        ));
                    }
                }
            }
            _ => {
                return Err(CreditsError::CredentialsUnavailable(
                    "Saved credentials do not contain an access token.".to_string(),
                ))
            }
        };

        let mut uid = crate::db::json_str(&acc, "uid");
        if uid.is_empty() {
            uid = account.uid.clone();
        }
        let mut headers: HashMap<String, String> = HashMap::new();
        headers.insert("Accept".to_string(), "application/json".to_string());
        headers.insert("Authorization".to_string(), format!("Bearer {token}"));
        headers.insert("Content-Type".to_string(), "application/json".to_string());
        headers.insert("X-User-Id".to_string(), uid);
        headers.insert("User-Agent".to_string(), CLIENT_USER_AGENT.to_string());
        let domain = crate::db::json_str(&auth, "domain");
        if !domain.is_empty() {
            headers.insert("X-Domain".to_string(), domain);
        }
        let mut enterprise = crate::db::json_str(&acc, "enterpriseId");
        if enterprise.is_empty() {
            enterprise = crate::db::json_str(&acc, "enterprise_id");
        }
        if !enterprise.is_empty() {
            headers.insert("X-Enterprise-Id".to_string(), enterprise.clone());
            headers.insert("X-Tenant-Id".to_string(), enterprise);
        }
        Ok((headers, data))
    }

    fn preflight_key(&self, accounts: &[CreditsAccount]) -> Result<(), CreditsError> {
        let mut first_error: Option<String> = None;
        let mut saw_encrypted = false;
        let mut attempted: HashSet<Option<String>> = HashSet::new();
        for account in accounts {
            let Ok(data) = self.read_info(account) else {
                continue;
            };
            let Some(token_field) = data.get("auth").and_then(|a| a.get("accessToken")) else {
                continue;
            };
            if !token_field.is_object() {
                continue;
            }
            saw_encrypted = true;
            let expected = envelope_key_id(token_field);
            if attempted.contains(&expected) {
                continue;
            }
            attempted.insert(expected.clone());
            if self.resolve_key(expected.as_deref(), false).is_ok() {
                return Ok(());
            }
            if first_error.is_none() {
                first_error = Some(
                    self.resolve_key(expected.as_deref(), false)
                        .err()
                        .map(|e| safe_error(&e))
                        .unwrap_or_else(|| "Could not read saved credentials.".to_string()),
                );
            }
        }
        if saw_encrypted {
            Err(general(
                first_error.unwrap_or_else(|| "Could not read saved credentials.".to_string()),
            ))
        } else {
            Ok(())
        }
    }

    fn post_json(
        &self,
        headers: &HashMap<String, String>,
        path: &str,
        payload: Option<&Value>,
    ) -> Result<Value, CreditsError> {
        let url = format!("{}{}", self.base_url, path);
        let body = payload.cloned().unwrap_or_else(|| json!({}));
        let (status, response) = self
            .transport
            .post_json(&url, headers, &body, self.timeout)
            .map_err(CreditsError::General)?;
        if status != 200 {
            let mut msg = String::new();
            if let Some(body) = &response {
                let raw = body
                    .get("msg")
                    .filter(|v| !v.is_null())
                    .or_else(|| body.get("message"));
                msg = safe_message(raw, "");
            }
            if msg.is_empty() {
                msg = format!("HTTP {status}");
            }
            return Err(general(format!("WorkBuddy API request failed: {msg}")));
        }
        match response {
            Some(Value::Object(_)) => Ok(response.unwrap()),
            _ => Err(general("WorkBuddy returned an unreadable response.")),
        }
    }

    fn fetch_status(&self, headers: &HashMap<String, String>) -> Result<CheckinStatus, CreditsError> {
        let body = self.post_json(headers, CHECKIN_STATUS_PATH, None)?;
        parse_checkin_status(&body)
    }

    fn claim(&self, headers: &HashMap<String, String>) -> Result<ClaimResult, CreditsError> {
        let body = self.post_json(headers, CHECKIN_CLAIM_PATH, None)?;
        parse_claim_response(&body)
    }

    fn fetch_balance(
        &self,
        headers: &HashMap<String, String>,
    ) -> Result<ResourceSummary, CreditsError> {
        let body = self.post_json(headers, RESOURCE_SUMMARY_PATH, None)?;
        parse_resource_summary(&body)
    }

    fn process_account(&self, account: &CreditsAccount, do_checkin: bool) -> AccountCredit {
        let mut result = AccountCredit::base(account);
        let (headers, _data) = match self.build_headers(account) {
            Ok(value) => value,
            Err(err) => {
                let text = safe_error(&err);
                result.balance_error = text.clone();
                if do_checkin {
                    result.checkin_state = "failed".to_string();
                    result.checkin_message = text;
                }
                return result;
            }
        };

        if do_checkin {
            match self.fetch_status(&headers) {
                Ok(status) => {
                    result.checked_in_today = Some(status.today_checked_in);
                    result.checkin_active = Some(status.active);
                    result.streak_days = Some(status.streak_days);
                    result.daily_credit = Some(status.daily_credit.clone());
                    if !status.active {
                        result.checkin_state = "inactive".to_string();
                        result.checkin_message =
                            "Check-in is not active for this account.".to_string();
                    } else if status.today_checked_in {
                        result.checkin_state = "already_checked_in".to_string();
                        result.checkin_message = "Already checked in today.".to_string();
                    } else {
                        match self.claim(&headers) {
                            Ok(claim) => {
                                result.checkin_state = claim.state;
                                result.checkin_message = claim.message;
                                result.checkin_credit = claim.credit;
                                if let Some(v) = claim.checked_in_today {
                                    result.checked_in_today = Some(v);
                                }
                                if let Some(v) = claim.streak_days {
                                    result.streak_days = Some(v);
                                }
                            }
                            Err(err) => {
                                result.checkin_state = "failed".to_string();
                                result.checkin_message = safe_error(&err);
                            }
                        }
                    }
                }
                Err(err) => {
                    result.checkin_state = "failed".to_string();
                    result.checkin_message = safe_error(&err);
                }
            }
        }

        match self.fetch_balance(&headers) {
            Ok(summary) => {
                result.balance = summary.balance;
                result.balance_ok = true;
                result.is_paid = Some(summary.is_paid);
                result.subscription = summary.subscription;
            }
            Err(err) => {
                result.balance_ok = false;
                result.balance_error = safe_error(&err);
            }
        }
        result
    }

    fn run(&mut self, accounts: &[CreditsAccount], do_checkin: bool) -> Vec<AccountCredit> {
        if accounts.is_empty() {
            return Vec::new();
        }
        self.preflight_failure = String::new();
        if let Err(err) = self.preflight_key(accounts) {
            self.preflight_failure = safe_error(&err);
        }
        let workers = self.max_workers.max(1).min(accounts.len());
        if workers <= 1 {
            return accounts
                .iter()
                .map(|account| self.process_account(account, do_checkin))
                .collect();
        }
        let results: Mutex<Vec<Option<AccountCredit>>> =
            Mutex::new((0..accounts.len()).map(|_| None).collect());
        let next = Mutex::new(0usize);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| loop {
                    let index = {
                        let mut guard = match next.lock() {
                            Ok(g) => g,
                            Err(p) => p.into_inner(),
                        };
                        if *guard >= accounts.len() {
                            break;
                        }
                        let idx = *guard;
                        *guard += 1;
                        idx
                    };
                    let credit = self.process_account(&accounts[index], do_checkin);
                    if let Ok(mut slot) = results.lock() {
                        slot[index] = Some(credit);
                    }
                });
            }
        });
        results
            .into_inner()
            .unwrap_or_default()
            .into_iter()
            .map(|item| {
                item.unwrap_or_else(|| AccountCredit::base(&CreditsAccount {
                    uid: String::new(),
                    email: String::new(),
                    file: String::new(),
                }))
            })
            .collect()
    }

    /// Fetch the current credit balance for every saved account.
    pub fn fetch_balances(&mut self, saved_accounts: &[SavedAccount]) -> Vec<AccountCredit> {
        let accounts: Vec<CreditsAccount> = saved_accounts.iter().map(CreditsAccount::from).collect();
        self.run(&accounts, false)
    }

    /// Claim today's check-in where needed, then refresh every balance.
    pub fn checkin_all(&mut self, saved_accounts: &[SavedAccount]) -> Vec<AccountCredit> {
        let accounts: Vec<CreditsAccount> = saved_accounts.iter().map(CreditsAccount::from).collect();
        self.run(&accounts, true)
    }
}

/// Convenience helper to read a credential file path (never returns contents).
pub fn credential_path(uid: &str) -> PathBuf {
    crate::paths::saved_accounts_dir().join(format!("{uid}.info"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credit_amount_formatting() {
        assert_eq!(format_credit_amount(&json!(0)).unwrap(), "0");
        assert_eq!(format_credit_amount(&json!(5)).unwrap(), "5");
        assert_eq!(format_credit_amount(&json!("12.30")).unwrap(), "12.3");
        assert_eq!(format_credit_amount(&json!("12.345")).unwrap(), "12.35");
        assert_eq!(format_credit_amount(&json!(0.004)).unwrap(), "0");
        assert_eq!(format_credit_amount(&json!("100.00")).unwrap(), "100");
        assert!(format_credit_amount(&json!(true)).is_err());
        assert!(format_credit_amount(&json!(null)).is_err());
        assert!(format_credit_amount(&json!([])).is_err());
        assert!(format_credit_amount(&json!({})).is_err());
        assert!(format_credit_amount(&json!("not-a-number")).is_err());
    }

    #[test]
    fn safe_messages_never_echo_cjk() {
        assert_eq!(safe_message(Some(&json!("  hello   world ")), "fallback"), "hello world");
        assert_eq!(safe_message(Some(&json!("额度已用完")), "fallback"), "fallback");
        assert_eq!(safe_message(Some(&json!("")), "fallback"), "fallback");
        assert_eq!(safe_message(None, "fallback"), "fallback");
        assert_eq!(safe_message(Some(&json!(123)), "fallback"), "fallback");
        let long = "a".repeat(250);
        assert_eq!(safe_message(Some(&json!(long)), "fallback").chars().count(), 200);
        assert_eq!(optional_safe_message(Some(&json!("ok"))), "ok");
    }

    #[test]
    fn checkin_status_parsing() {
        let body = json!({
            "code": 0,
            "data": {
                "active": true,
                "today_checked_in": false,
                "daily_credit": "20.00",
                "today_credit": 5,
                "streak_days": "3",
                "cumulative_days": 10,
                "total_credits": 120
            }
        });
        let status = parse_checkin_status(&body).unwrap();
        assert!(status.active);
        assert!(!status.today_checked_in);
        assert_eq!(status.daily_credit, "20");
        assert_eq!(status.today_credit, "5");
        assert_eq!(status.streak_days, 3);
        assert_eq!(status.cumulative_days, 10);
        assert_eq!(status.total_credits, json!(120));

        let empty_data = parse_checkin_status(&json!({"code": 0, "data": {}})).unwrap();
        assert!(!empty_data.active);
        assert_eq!(empty_data.daily_credit, "0");
        assert_eq!(empty_data.total_credits, json!(0));

        let err = parse_checkin_status(&json!({"code": 1001, "msg": "错误信息", "data": {}}))
            .unwrap_err();
        assert_eq!(err.message(), "WorkBuddy rejected the request (code 1001).");
        assert!(parse_checkin_status(&json!({"code": 0})).is_err());
        assert!(parse_checkin_status(&json!([])).is_err());
    }

    #[test]
    fn resource_summary_parsing() {
        let direct = parse_resource_summary(&json!({
            "code": 0,
            "data": {
                "TotalCredits": "12.345",
                "IsPaidUser": true,
                "SubscriptionPackageName": "Pro"
            }
        }))
        .unwrap();
        assert_eq!(direct.balance, "12.35");
        assert!(direct.is_paid);
        assert_eq!(direct.subscription, "Pro");

        let summed = parse_resource_summary(&json!({
            "code": 0,
            "data": {
                "Packages": [
                    {"CycleRemainCapacity": 10.5},
                    {"CycleRemainCapacity": null}
                ],
                "CreditGroups": [{"CycleRemainCapacity": "2.25"}],
                "IsPaidUser": 0
            }
        }))
        .unwrap();
        assert_eq!(summed.balance, "12.75");
        assert!(!summed.is_paid);
        assert_eq!(summed.subscription, "");
    }

    #[test]
    fn claim_response_parsing() {
        let ok = parse_claim_response(&json!({"code": 0, "data": {"credit": 20}})).unwrap();
        assert_eq!(ok.state, "claimed");
        assert_eq!(ok.message, "Checked in (+20 credits).");
        assert_eq!(ok.credit, "20");
        assert_eq!(ok.checked_in_today, Some(true));

        let plain = parse_claim_response(&json!({"code": 0, "data": {}})).unwrap();
        assert_eq!(plain.state, "claimed");
        assert_eq!(plain.message, "Checked in.");

        let delayed = parse_claim_response(&json!({
            "code": 0,
            "data": {"credit": 20, "credit_delayed": true, "message": "稍后到账"}
        }))
        .unwrap();
        assert_eq!(delayed.state, "claimed_delayed");
        assert_eq!(delayed.message, "Check-in accepted; credit delivery is delayed.");

        let already = parse_claim_response(&json!({"code": 1001, "msg": "Already!"})).unwrap();
        assert_eq!(already.state, "already_checked_in");
        assert_eq!(already.message, "Already!");
        assert_eq!(already.checked_in_today, Some(true));

        let not_eligible = parse_claim_response(&json!({"code": 1002})).unwrap();
        assert_eq!(not_eligible.state, "not_eligible");
        assert_eq!(not_eligible.message, "This account is not eligible for check-in.");
        assert_eq!(not_eligible.checked_in_today, None);

        let ended = parse_claim_response(&json!({"code": 1003, "msg": "活动结束"})).unwrap();
        assert_eq!(ended.state, "event_ended");
        assert_eq!(ended.message, "The check-in event has ended.");

        let failed = parse_claim_response(&json!({"code": 42})).unwrap();
        assert_eq!(failed.state, "failed");
        assert_eq!(failed.message, "Check-in failed (code 42).");
        assert!(parse_claim_response(&json!("nope")).is_err());
    }

    #[test]
    fn key_material_derivation() {
        let secret = base64::engine::general_purpose::STANDARD.encode([9u8; 32]);
        let (key, key_id) = derive_key_material(&secret).unwrap();
        assert_eq!(key.len(), 32);
        assert_eq!(key, Sha256::digest(secret.as_bytes()).to_vec());
        let hash = Sha256::digest(&key);
        let expected_id: String = hash.iter().take(8).map(|b| format!("{b:02x}")).collect();
        assert_eq!(key_id, expected_id);
        assert_eq!(key_id.len(), 16);
        assert!(key_id.chars().all(|c| c.is_ascii_hexdigit()));

        assert!(derive_key_material("").is_err());
        assert!(derive_key_material("not base64!!").is_err());
        let short = base64::engine::general_purpose::STANDARD.encode([9u8; 31]);
        assert!(derive_key_material(&short).is_err());
        let zeros = base64::engine::general_purpose::STANDARD.encode([0u8; 32]);
        assert!(derive_key_material(&zeros).is_err());
    }

    #[test]
    fn encrypted_field_roundtrip_and_failures() {
        let engine = base64::engine::general_purpose::STANDARD;
        let key = vec![7u8; 32];
        let key_id = "0123456789abcdef";
        let nonce = [3u8; 12];
        let plaintext = "session-token-value";
        let aad = field_aad(1, key_id);
        let cipher = Aes256Gcm::new_from_slice(&key).unwrap();
        let mut combined = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: plaintext.as_bytes(),
                    aad: &aad,
                },
            )
            .unwrap();
        let tag = combined.split_off(combined.len() - 16);
        let envelope = json!({
            "suite": 1,
            "keyId": key_id,
            "nonce": engine.encode(nonce),
            "ciphertext": engine.encode(&combined),
            "authTag": engine.encode(&tag)
        });
        let wrapper = json!({
            "envelope": engine.encode(envelope.to_string().as_bytes())
        });

        assert_eq!(envelope_key_id(&wrapper), Some(key_id.to_string()));
        assert_eq!(decode_encrypted_field(&wrapper, &key, key_id).unwrap(), plaintext);

        // Wrong key id is reported as a mismatch.
        assert!(matches!(
            decode_encrypted_field(&wrapper, &key, "ffffffffffffffff"),
            Err(CreditsError::CredentialKeyMismatch(_))
        ));
        // Wrong key fails authentication.
        let other_key = vec![8u8; 32];
        assert!(matches!(
            decode_encrypted_field(&wrapper, &other_key, key_id),
            Err(CreditsError::CredentialKeyMismatch(_))
        ));
        // Bad envelope data degrades to a clear error.
        assert!(decode_encrypted_field(&json!({}), &key, key_id).is_err());
        assert!(decode_encrypted_field(&json!({"envelope": "!!!"}), &key, key_id).is_err());
        assert!(envelope_key_id(&json!({"envelope": "!!!"})).is_none());

        // Unexpected extra fields are rejected.
        let mut env_value: Value =
            serde_json::from_slice(&engine.decode(wrapper["envelope"].as_str().unwrap()).unwrap())
                .unwrap();
        env_value
            .as_object_mut()
            .unwrap()
            .insert("extra".to_string(), json!(1));
        let bad_wrapper = json!({"envelope": engine.encode(env_value.to_string().as_bytes())});
        assert!(decode_encrypted_field(&bad_wrapper, &key, key_id).is_err());
    }
}
