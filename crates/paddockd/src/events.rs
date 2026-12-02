//! The daemon's persistent health history (`~/.paddock/state/events.jsonl`).
//!
//! Hooks elsewhere in the daemon are one-liners: `events::record(kind, site, msg)`.
//! Writing never fails the caller: a full disk or a read-only home loses the
//! event, not the daemon. The file rotates at [`MAX_BYTES`], keeping the current
//! file and one previous generation.

use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use paddock_core::events::{self, kind, Event};

/// Rotate once the file passes this size.
pub const MAX_BYTES: u64 = 2 * 1024 * 1024;
/// A full reconcile slower than this is also logged as `reconcile.slow`.
pub const SLOW_RECONCILE: Duration = Duration::from_secs(5);

pub struct Log {
    path: PathBuf,
    max_bytes: u64,
    lock: Mutex<()>,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Log {
    pub fn new(path: PathBuf, max_bytes: u64) -> Log {
        Log {
            path,
            max_bytes,
            lock: Mutex::new(()),
        }
    }

    /// Append one event, rotating first when the file is full.
    pub fn append(&self, event: &Event) {
        let Ok(mut line) = serde_json::to_string(event) else {
            return;
        };
        line.push('\n');
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        if size + line.len() as u64 > self.max_bytes && size > 0 {
            // Overwrites the older generation: two files total.
            let _ = std::fs::rename(&self.path, events::rotated_path(&self.path));
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

static LOG: OnceLock<Option<Log>> = OnceLock::new();

fn global() -> Option<&'static Log> {
    LOG.get_or_init(|| {
        events::events_path(None)
            .ok()
            .map(|p| Log::new(p, MAX_BYTES))
    })
    .as_ref()
}

/// Record an event. The whole hook surface for the rest of the daemon.
pub fn record(kind: &str, site: Option<&str>, msg: impl Into<String>) {
    record_ms(kind, site, msg, None);
}

pub fn record_ms(kind: &str, site: Option<&str>, msg: impl Into<String>, ms: Option<u64>) {
    if let Some(log) = global() {
        log.append(&Event {
            ts: now(),
            kind: kind.to_string(),
            site: site.map(str::to_string),
            msg: msg.into(),
            ms,
        });
    }
}

/// Call once the daemon has decided it will run (after the single-instance
/// check — a refused second launch must not look like a crash). Records a crash
/// if the previous run left its marker, then the start, then drops the marker.
pub fn daemon_started() {
    if let Ok(marker) = events::marker_path(None) {
        if let Ok(prev) = std::fs::read_to_string(&marker) {
            record(
                kind::DAEMON_CRASH,
                None,
                format!(
                    "previous daemon (started {}) did not stop cleanly",
                    prev.trim()
                ),
            );
        }
        if let Some(dir) = marker.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&marker, now().to_string());
    }
    record(
        kind::DAEMON_START,
        None,
        format!("paddockd {}", env!("CARGO_PKG_VERSION")),
    );
}

/// Call on any controlled exit (shutdown request, SIGINT, SIGTERM).
pub fn daemon_stopped(why: &str) {
    record(kind::DAEMON_STOP, None, why);
    if let Ok(marker) = events::marker_path(None) {
        let _ = std::fs::remove_file(marker);
    }
}

/// Times a reconcile; records its duration (and `reconcile.slow`) when dropped.
pub struct ReconcileTimer(Instant);

pub fn time_reconcile() -> ReconcileTimer {
    ReconcileTimer(Instant::now())
}

impl Drop for ReconcileTimer {
    fn drop(&mut self) {
        let took = self.0.elapsed();
        let ms = took.as_millis() as u64;
        record_ms(
            kind::RECONCILE,
            None,
            format!("reconciled in {ms} ms"),
            Some(ms),
        );
        if took >= SLOW_RECONCILE {
            record_ms(
                kind::RECONCILE_SLOW,
                None,
                format!(
                    "reconcile took {ms} ms (over {} s)",
                    SLOW_RECONCILE.as_secs()
                ),
                Some(ms),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "paddockd-events-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn ev(i: u64) -> Event {
        Event {
            ts: i,
            kind: "test".into(),
            site: None,
            msg: format!("event {i}"),
            ms: None,
        }
    }

    #[test]
    fn rotates_and_keeps_two_files() {
        let dir = tmp();
        let path = dir.join("state").join("events.jsonl");
        // ~60 bytes per line, 400-byte cap -> a rotation every ~6 events.
        let log = Log::new(path.clone(), 400);
        for i in 0..40 {
            log.append(&ev(i));
        }
        let rotated = events::rotated_path(&path);
        assert!(path.exists() && rotated.exists());
        assert!(!events::rotated_path(&rotated).exists(), "only two files");
        assert!(std::fs::metadata(&path).unwrap().len() <= 400);
        let all = events::read_all(&path);
        // Newest events survive, in order, and the oldest are gone.
        assert_eq!(all.last().unwrap().ts, 39);
        assert!(all.first().unwrap().ts > 0);
        assert!(all.windows(2).all(|w| w[0].ts < w[1].ts));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unwritable_location_is_swallowed() {
        let log = Log::new(PathBuf::from("/proc/definitely/not/here/events.jsonl"), 100);
        log.append(&ev(1)); // must not panic
    }
}
