//! The local SMS catcher's on-disk model, shared by the daemon (which writes
//! it) and the CLI (which reads it).
//!
//! Each captured message is one `<millis>-<seq>.json` under `~/.paddock/sms`.
//! Only a fixed set of fields is ever stored: credentials a client sends
//! (`Authorization`, `auth_token`, `api_secret`...) are never copied in here.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub const DEFAULT_PORT: u16 = 1026;
/// Most messages kept on disk; the oldest are deleted past this.
pub const MAX_MESSAGES: usize = 500;
/// Largest request body the catcher accepts.
pub const MAX_BODY_BYTES: usize = 64 * 1024;
const FAIL_NEXT_FILE: &str = ".fail-next.json";

/// The catcher's port (`PADDOCK_SMS_PORT`, default 1026).
pub fn port() -> u16 {
    crate::env::var("PADDOCK_SMS_PORT")
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_PORT)
}

/// The base URL a client should be pointed at.
pub fn base_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SmsMessage {
    pub id: String,
    /// `twilio` | `vonage` | `vonage-messages` | `generic`
    pub provider: String,
    /// The id the provider's response carried (Twilio `SM...`, Vonage message id).
    #[serde(default)]
    pub provider_id: Option<String>,
    pub to: String,
    pub from: String,
    pub body: String,
    #[serde(default)]
    pub media_urls: Vec<String>,
    /// `queued`, or `failed` when a simulated failure was returned.
    pub status: String,
    #[serde(default)]
    pub error_code: Option<i64>,
    #[serde(default)]
    pub error_message: Option<String>,
    #[serde(default)]
    pub messaging_service_sid: Option<String>,
    #[serde(default)]
    pub status_callback: Option<String>,
    /// Twilio account SID from the URL path (an identifier, not a secret).
    #[serde(default)]
    pub account: Option<String>,
    /// Milliseconds since the epoch.
    pub received_at: u64,
    /// RFC 3339.
    pub date: String,
}

/// Does `to` match the magic "always fails" pattern: digits ending in `0000`?
pub fn is_fail_number(to: &str) -> bool {
    let digits: String = to.chars().filter(|c| c.is_ascii_digit()).collect();
    digits.ends_with("0000")
}

/// Ids are file stems the daemon generated; anything else must not escape the dir.
pub fn path_for(dir: &Path, id: &str) -> PathBuf {
    let safe = !id.is_empty()
        && !id.contains("..")
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    dir.join(if safe {
        format!("{id}.json")
    } else {
        ".invalid-id".into()
    })
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().and_then(|x| x.to_str()) == Some("json")
                && !p
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('.'))
        })
        .collect();
    v.sort_by_key(|p| id_sort_key(p));
    v
}

fn id_sort_key(p: &Path) -> (u128, u64) {
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let (a, b) = stem.split_once('-').unwrap_or((stem, "0"));
    (a.parse().unwrap_or(0), b.parse().unwrap_or(0))
}

/// Every message, newest first. Unreadable files are skipped.
pub fn load_all(dir: &Path) -> Vec<SmsMessage> {
    let mut out: Vec<SmsMessage> = files(dir)
        .iter()
        .filter_map(|p| serde_json::from_slice(&std::fs::read(p).ok()?).ok())
        .collect();
    out.reverse();
    out
}

pub fn load_one(dir: &Path, id: &str) -> Result<SmsMessage> {
    let p = path_for(dir, id);
    let bytes = std::fs::read(&p).with_context(|| format!("no message {id}"))?;
    serde_json::from_slice(&bytes).with_context(|| format!("message {id} is unreadable"))
}

/// Delete everything; returns how many were removed.
pub fn clear(dir: &Path) -> usize {
    files(dir)
        .iter()
        .filter(|p| std::fs::remove_file(p).is_ok())
        .count()
}

/// Keep only the newest `keep` messages.
pub fn rotate(dir: &Path, keep: usize) {
    let all = files(dir);
    if all.len() > keep {
        for p in &all[..all.len() - keep] {
            let _ = std::fs::remove_file(p);
        }
    }
}

// ------------------------------------------------------------ simulated failure

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FailNext {
    /// Provider error code; `None` uses each provider's default.
    pub code: Option<i64>,
    /// How many more messages fail.
    pub remaining: u32,
}

/// Arm the catcher so the next `count` messages fail.
pub fn set_fail_next(dir: &Path, code: Option<i64>, count: u32) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let v = FailNext {
        code,
        remaining: count,
    };
    std::fs::write(dir.join(FAIL_NEXT_FILE), serde_json::to_vec(&v)?)?;
    Ok(())
}

/// Consume one armed failure, if any. `Some(None)` = armed with the provider default.
pub fn take_fail_next(dir: &Path) -> Option<Option<i64>> {
    let path = dir.join(FAIL_NEXT_FILE);
    let f: FailNext = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    if f.remaining <= 1 {
        let _ = std::fs::remove_file(&path);
    } else {
        let left = FailNext {
            remaining: f.remaining - 1,
            ..f.clone()
        };
        let _ = std::fs::write(&path, serde_json::to_vec(&left).unwrap_or_default());
    }
    Some(f.code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magic_numbers() {
        assert!(is_fail_number("+15550000"));
        assert!(is_fail_number("+1 (555) 000-0000"));
        assert!(!is_fail_number("+15551234"));
    }

    #[test]
    fn ids_cannot_escape() {
        let d = Path::new("/x");
        assert_eq!(path_for(d, "../etc/passwd"), d.join(".invalid-id"));
        assert_eq!(path_for(d, "123-4"), d.join("123-4.json"));
    }

    #[test]
    fn fail_next_counts_down() {
        let d = std::env::temp_dir().join(format!("pdk-sms-core-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        set_fail_next(&d, Some(30008), 2).unwrap();
        assert_eq!(take_fail_next(&d), Some(Some(30008)));
        assert_eq!(take_fail_next(&d), Some(Some(30008)));
        assert_eq!(take_fail_next(&d), None);
        let _ = std::fs::remove_dir_all(&d);
    }
}
