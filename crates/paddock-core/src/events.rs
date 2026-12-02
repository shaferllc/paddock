//! The daemon's health history: the event schema, the reader, the `--since`
//! parser, and the uptime summary. The writer (with rotation) lives in
//! `paddockd`; this side is pure so the CLI can read the log with the daemon down.
//!
//! Events are JSON lines in `~/.paddock/state/events.jsonl`, with the previous
//! generation in `events.jsonl.1`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::Result;

/// Event kinds the daemon records.
pub mod kind {
    pub const DAEMON_START: &str = "daemon.start";
    pub const DAEMON_STOP: &str = "daemon.stop";
    /// The previous run left its marker behind: it died without a clean stop.
    pub const DAEMON_CRASH: &str = "daemon.crash_restart";
    pub const BACKEND_START: &str = "backend.start";
    pub const BACKEND_FAIL: &str = "backend.fail";
    pub const BACKEND_RESTART: &str = "backend.restart";
    pub const FPM_DIED: &str = "fpm.died";
    pub const FPM_RESPAWNED: &str = "fpm.respawned";
    pub const FPM_RESPAWN_FAILED: &str = "fpm.respawn_failed";
    pub const SERVICE_UP: &str = "service.up";
    pub const SERVICE_DOWN: &str = "service.down";
    pub const SERVICE_FAIL: &str = "service.fail";
    pub const RECONCILE: &str = "reconcile";
    pub const RECONCILE_SLOW: &str = "reconcile.slow";
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    /// Unix seconds.
    pub ts: u64,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    #[serde(default)]
    pub msg: String,
    /// A duration, for events that have one (reconciles).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms: Option<u64>,
}

/// `~/.paddock/state/events.jsonl`.
pub fn events_path(home: Option<&str>) -> Result<PathBuf> {
    Ok(crate::paths::paddock_dir(home)?
        .join("state")
        .join("events.jsonl"))
}

/// Present while a daemon is running; left behind by one that crashed.
pub fn marker_path(home: Option<&str>) -> Result<PathBuf> {
    Ok(crate::paths::paddock_dir(home)?
        .join("state")
        .join("daemon.running"))
}

/// The rotated-out previous generation of `path`.
pub fn rotated_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".1");
    PathBuf::from(s)
}

/// Parse a log's lines; malformed lines (a torn write after a crash) are skipped.
pub fn parse_lines(text: &str) -> Vec<Event> {
    text.lines()
        .filter_map(|l| serde_json::from_str::<Event>(l.trim()).ok())
        .collect()
}

/// Every retained event, oldest first (previous generation, then current).
pub fn read_all(path: &Path) -> Vec<Event> {
    let mut out = Vec::new();
    for p in [rotated_path(path), path.to_path_buf()] {
        if let Ok(text) = std::fs::read_to_string(&p) {
            out.extend(parse_lines(&text));
        }
    }
    out.sort_by_key(|e| e.ts);
    out
}

/// `90s`, `30m`, `24h`, `7d`, `2w` -> seconds.
pub fn parse_duration(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    let split = raw.find(|c: char| !c.is_ascii_digit())?;
    let n: u64 = raw[..split].parse().ok()?;
    let unit = match &raw[split..] {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        "w" => 604_800,
        _ => return None,
    };
    Some(n * unit)
}

/// What `paddock history` summarises.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Uptime {
    pub window_secs: u64,
    pub up_secs: u64,
    /// 0..=100. `None` when there is no history to speak of.
    pub percent: Option<f64>,
    /// Daemon starts after the first one on record.
    pub restarts: usize,
    /// Of those, runs that ended without a clean stop.
    pub crashes: usize,
}

impl Uptime {
    /// "up 99.7% last 7d, 2 restarts"
    pub fn summary(&self, label: &str) -> String {
        let Some(p) = self.percent else {
            return "no daemon history recorded yet".into();
        };
        let r = |n: usize, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
        let mut s = format!("up {p:.1}% last {label}, {}", r(self.restarts, "restart"));
        if self.crashes > 0 {
            s.push_str(&format!(" ({} crashed)", self.crashes));
        }
        s
    }
}

/// Compute uptime over the last `window` seconds ending at `now`.
///
/// A run opens at `daemon.start` and closes at `daemon.stop`. A run that is
/// followed by another start with no stop in between crashed; it is taken to
/// have ended at the last event recorded before that next start (the best
/// evidence of when it was last alive). The final run is open until `now`. If
/// the log is younger than the window, the window shrinks to the log's age, so
/// a fresh install doesn't report a week of downtime it never had.
pub fn uptime(events: &[Event], now: u64, window: u64) -> Uptime {
    let first_start = events
        .iter()
        .find(|e| e.kind == kind::DAEMON_START)
        .map(|e| e.ts);
    let Some(first) = first_start else {
        return Uptime {
            window_secs: window,
            up_secs: 0,
            percent: None,
            restarts: 0,
            crashes: 0,
        };
    };
    let win_start = now.saturating_sub(window).max(first);
    let mut runs: Vec<(u64, u64)> = Vec::new();
    let mut open: Option<u64> = None;
    let mut last_ts = 0;
    let mut restarts_in_window = 0;
    let mut crashes_in_window = 0;
    let mut seen_start = false;
    for e in events {
        match e.kind.as_str() {
            kind::DAEMON_START => {
                if let Some(s) = open.take() {
                    runs.push((s, last_ts.max(s)));
                }
                if seen_start && e.ts >= win_start {
                    restarts_in_window += 1;
                }
                seen_start = true;
                open = Some(e.ts);
            }
            kind::DAEMON_STOP => {
                if let Some(s) = open.take() {
                    runs.push((s, e.ts.max(s)));
                }
            }
            kind::DAEMON_CRASH if e.ts >= win_start => crashes_in_window += 1,
            _ => {}
        }
        // The crash marker is written by the *next* run at its startup, so it is
        // no evidence the dead run was still alive.
        if e.kind != kind::DAEMON_CRASH {
            last_ts = e.ts;
        }
    }
    if let Some(s) = open {
        runs.push((s, now.max(s)));
    }
    let up: u64 = runs
        .iter()
        .map(|&(s, e)| e.min(now).saturating_sub(s.max(win_start)))
        .sum();
    let span = now.saturating_sub(win_start);
    Uptime {
        window_secs: span,
        up_secs: up.min(span),
        percent: (span > 0).then(|| (up.min(span) as f64 / span as f64) * 100.0),
        restarts: restarts_in_window,
        crashes: crashes_in_window,
    }
}

/// Keep events at or after `since` for `site` (a site filter also keeps
/// daemon-level events, which have no site, only when `site` is `None`).
pub fn filter(events: Vec<Event>, since: Option<u64>, site: Option<&str>) -> Vec<Event> {
    events
        .into_iter()
        .filter(|e| since.is_none_or(|t| e.ts >= t))
        .filter(|e| site.is_none_or(|s| e.site.as_deref() == Some(s)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(ts: u64, k: &str) -> Event {
        Event {
            ts,
            kind: k.into(),
            site: None,
            msg: String::new(),
            ms: None,
        }
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("24h"), Some(86_400));
        assert_eq!(parse_duration("7d"), Some(604_800));
        assert_eq!(parse_duration("90s"), Some(90));
        assert_eq!(parse_duration("2w"), Some(1_209_600));
        assert_eq!(parse_duration("h"), None);
        assert_eq!(parse_duration("10"), None);
        assert_eq!(parse_duration("5x"), None);
    }

    #[test]
    fn clean_stop_then_restart() {
        // up 0..1000, down 1000..1100, up 1100..2000 (now)
        let events = [
            ev(0, kind::DAEMON_START),
            ev(1000, kind::DAEMON_STOP),
            ev(1100, kind::DAEMON_START),
        ];
        let u = uptime(&events, 2000, 2000);
        assert_eq!(u.up_secs, 1900);
        assert_eq!(u.restarts, 1);
        assert_eq!(u.crashes, 0);
        assert!((u.percent.unwrap() - 95.0).abs() < 1e-9);
        assert_eq!(u.summary("7d"), "up 95.0% last 7d, 1 restart");
    }

    #[test]
    fn crash_ends_run_at_last_event() {
        let events = [
            ev(0, kind::DAEMON_START),
            ev(500, kind::RECONCILE),
            // crashed some time after 500, restarted at 900
            ev(900, kind::DAEMON_CRASH),
            ev(900, kind::DAEMON_START),
        ];
        let u = uptime(&events, 1000, 1000);
        assert_eq!(u.up_secs, 500 + 100);
        assert_eq!((u.restarts, u.crashes), (1, 1));
        assert!(u.summary("24h").contains("(1 crashed)"));
    }

    #[test]
    fn window_clips_and_young_log_shrinks_window() {
        let events = [ev(900, kind::DAEMON_START)];
        // Log is 100s old, window is a week: the window shrinks to 100s.
        let u = uptime(&events, 1000, 604_800);
        assert_eq!(u.window_secs, 100);
        assert_eq!(u.percent, Some(100.0));
        // A window shorter than the run clips it.
        let u = uptime(&events, 1000, 50);
        assert_eq!(u.up_secs, 50);
        assert_eq!(uptime(&[], 1000, 50).percent, None);
    }

    #[test]
    fn restarts_outside_the_window_are_not_counted() {
        let events = [
            ev(0, kind::DAEMON_START),
            ev(100, kind::DAEMON_STOP),
            ev(110, kind::DAEMON_START),
            ev(5000, kind::DAEMON_STOP),
            ev(5010, kind::DAEMON_START),
        ];
        assert_eq!(uptime(&events, 6000, 6000).restarts, 2);
        assert_eq!(uptime(&events, 6000, 1000).restarts, 1);
    }

    #[test]
    fn reads_skip_torn_lines_and_filter() {
        let text =
            "{\"ts\":5,\"kind\":\"fpm.died\",\"site\":\"a\",\"msg\":\"x\"}\n{\"ts\":6,\"ki\n\
                    {\"ts\":9,\"kind\":\"reconcile\",\"ms\":1200}\n";
        let evs = parse_lines(text);
        assert_eq!(evs.len(), 2);
        assert_eq!(evs[1].ms, Some(1200));
        assert_eq!(filter(evs.clone(), Some(6), None).len(), 1);
        assert_eq!(filter(evs, None, Some("a")).len(), 1);
    }
}
