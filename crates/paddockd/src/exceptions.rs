//! Exceptions inbox: errors from each Laravel site's own log, grouped like
//! Flare or Telescope do — one row per distinct failure, with a count and the
//! latest stack trace. Served at `http://127.0.0.1:9912/exceptions`.
//!
//! It reads `storage/logs/laravel*.log` rather than needing a package in the
//! app, so it works on any Laravel site, including ones that predate Paddock.
//! A brand-new fingerprint raises a `type:"alert"` event (the app turns it into
//! a notification); repeats only bump the count.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

const POLL: Duration = Duration::from_secs(4);
/// How much of a log's tail seeds history the first time we see it.
const SEED_BYTES: u64 = 512 * 1024;
/// Most bytes read from one log per poll (a runaway log must not stall the loop).
const MAX_READ: u64 = 1024 * 1024;
const MAX_GROUPS: usize = 2000;
/// New-exception alerts per poll, so a crash loop can't flood notifications.
const MAX_ALERTS_PER_POLL: usize = 5;
const MAX_TRACE: usize = 6000;

#[derive(Debug, PartialEq)]
pub struct Entry {
    pub timestamp: String,
    pub level: String,
    pub class: String,
    pub message: String,
    pub location: String,
    pub trace: String,
}

#[derive(Clone)]
struct Group {
    site: String,
    class: String,
    message: String,
    location: String,
    trace: String,
    count: u64,
    first: String,
    last: String,
    last_ms: u64,
}

fn store() -> &'static Mutex<HashMap<String, Group>> {
    static S: OnceLock<Mutex<HashMap<String, Group>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// `[2026-12-04 08:12:01] local.ERROR: …` → (timestamp, level, rest of line).
fn header(line: &str) -> Option<(&str, &str, &str)> {
    let rest = line.strip_prefix('[')?;
    let (ts, rest) = rest.split_once("] ")?;
    let b = ts.as_bytes();
    if b.len() < 19 || !b[..4].iter().all(u8::is_ascii_digit) || b[4] != b'-' {
        return None;
    }
    let (_channel, rest) = rest.split_once('.')?;
    let (level, rest) = rest.split_once(": ")?;
    Some((ts, level, rest))
}

/// Parse the error-level entries out of a chunk of Laravel log text.
pub fn parse(text: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut cur: Option<(String, String, String)> = None; // ts, level, whole entry text
    let flush = |cur: &mut Option<(String, String, String)>, out: &mut Vec<Entry>| {
        if let Some((timestamp, level, body)) = cur.take() {
            if matches!(level.as_str(), "ERROR" | "CRITICAL" | "ALERT" | "EMERGENCY") {
                out.push(entry(timestamp, level, &body));
            }
        }
    };
    for line in text.lines() {
        if let Some((ts, level, rest)) = header(line) {
            flush(&mut cur, &mut out);
            cur = Some((ts.to_string(), level.to_string(), rest.to_string()));
        } else if let Some((_, _, body)) = cur.as_mut() {
            body.push('\n');
            body.push_str(line);
        }
    }
    flush(&mut cur, &mut out);
    out
}

fn entry(timestamp: String, level: String, body: &str) -> Entry {
    // Laravel writes `{"exception":"[object] (Class(code: 0): msg at file:line)\n[stacktrace]…"}`.
    let (mut class, mut location) = (String::new(), String::new());
    let mut message = body.lines().next().unwrap_or("").to_string();
    if let Some(i) = body.find("[object] (") {
        let after = &body[i + "[object] (".len()..];
        class = after.split("(code:").next().unwrap_or("").trim().replace("\\\\", "\\");
        if let Some(msg) = after.split_once("): ").map(|(_, m)| m) {
            if let Some((m, _)) = msg.split_once(" at ") {
                message = m.to_string();
            }
        }
        if let Some(j) = after.find(" at ") {
            location = after[j + 4..]
                .lines()
                .next()
                .unwrap_or("")
                .trim_end_matches(')')
                .to_string();
        }
    } else if let Some((m, _)) = message.split_once(" {\"") {
        message = m.to_string();
    }
    if class.is_empty() {
        class = format!("log.{level}");
    }
    let mut trace: String = body.chars().take(MAX_TRACE).collect();
    if body.chars().count() > MAX_TRACE {
        trace.push_str("\n…");
    }
    Entry { timestamp, level, class, message, location, trace }
}

/// Same failure ⇒ same fingerprint: digits and quoted values are noise.
fn fingerprint(site: &str, e: &Entry) -> String {
    // Each run of digits becomes one `#`, so `order 4411` and `order 9` group.
    let mut msg = String::new();
    for c in e.message.chars().take(160) {
        if c.is_ascii_digit() {
            if !msg.ends_with('#') {
                msg.push('#');
            }
        } else {
            msg.push(c);
        }
    }
    format!("{site}|{}|{}|{msg}", e.class, e.location)
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Record one entry; true when its fingerprint is new.
fn record(site: &str, e: Entry) -> bool {
    let key = fingerprint(site, &e);
    let mut groups = store().lock().unwrap();
    if let Some(g) = groups.get_mut(&key) {
        g.count += 1;
        g.last = e.timestamp;
        g.last_ms = now_ms();
        g.trace = e.trace;
        return false;
    }
    if groups.len() >= MAX_GROUPS {
        if let Some(oldest) = groups.iter().min_by_key(|(_, g)| g.last_ms).map(|(k, _)| k.clone()) {
            groups.remove(&oldest);
        }
    }
    groups.insert(
        key,
        Group {
            site: site.to_string(),
            class: e.class,
            message: e.message,
            location: e.location,
            trace: e.trace,
            count: 1,
            first: e.timestamp.clone(),
            last: e.timestamp,
            last_ms: now_ms(),
        },
    );
    true
}

/// The grouped exceptions, newest first, as JSON for the page.
pub fn json() -> String {
    let mut v: Vec<Group> = store().lock().unwrap().values().cloned().collect();
    v.sort_by(|a, b| b.last_ms.cmp(&a.last_ms));
    let rows: Vec<Value> = v
        .into_iter()
        .map(|g| {
            json!({"site": g.site, "class": g.class, "message": g.message, "location": g.location,
                   "trace": g.trace, "count": g.count, "first": g.first, "last": g.last})
        })
        .collect();
    json!(rows).to_string()
}

pub const PAGE: &str = include_str!("exceptions.html");

/// The newest `laravel*.log` in a project (daily channels roll the filename).
fn newest_log(project: &std::path::Path) -> Option<PathBuf> {
    std::fs::read_dir(project.join("storage/logs"))
        .ok()?
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with("laravel") && n.ends_with(".log")
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .max()
        .map(|(_, p)| p)
}

/// Read what's new in `path` since `offset`; returns the text and the new offset.
fn read_new(path: &std::path::Path, offset: Option<u64>) -> Option<(String, u64, bool)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let (start, seeding) = match offset {
        None => (len.saturating_sub(SEED_BYTES), true),
        Some(o) if o > len => (0, false), // rotated or truncated
        Some(o) => (o, false),
    };
    let end = len.min(start + MAX_READ);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::with_capacity((end - start) as usize);
    f.take(end - start).read_to_end(&mut buf).ok()?;
    // Stop at the last complete line; a half-written one is read next time.
    let upto = buf.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    buf.truncate(upto);
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if seeding && start > 0 {
        // Landed mid-line: drop up to the first newline.
        text = text.split_once('\n').map(|(_, r)| r.to_string()).unwrap_or_default();
    }
    Some((text, start + upto as u64, seeding))
}

/// Poll every linked site's log forever.
pub async fn watch(dumps: Arc<crate::dumps::Dumps>) {
    let mut offsets: HashMap<PathBuf, u64> = HashMap::new();
    loop {
        tokio::time::sleep(POLL).await;
        let sites = tokio::task::spawn_blocking(|| {
            let cfg = paddock_core::paths::local_config(None)
                .ok()
                .and_then(|p| paddock_core::config::LocalConfig::load(&p).ok())?;
            Some(paddock_core::sites::resolve(&cfg).into_iter().map(|s| (s.name, s.path)).collect::<Vec<_>>())
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
        let mut alerts = Vec::new();
        for (site, path) in sites {
            let Some(log) = newest_log(&path) else { continue };
            let Some((text, next, seeding)) = read_new(&log, offsets.get(&log).copied()) else { continue };
            offsets.insert(log, next);
            for e in parse(&text) {
                let (class, message) = (e.class.clone(), e.message.clone());
                if record(&site, e) && !seeding {
                    alerts.push((site.clone(), class, message));
                }
            }
        }
        for (site, class, message) in alerts.into_iter().take(MAX_ALERTS_PER_POLL) {
            let body: String = format!("{class}: {message}").chars().take(200).collect();
            dumps.push_alert(json!({"type": "alert", "kind": "exception", "site": site,
                                    "title": format!("New exception · {site}"), "body": body}));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "[2026-12-04 08:12:01] local.ERROR: Call to undefined method App\\\\Models\\\\User::foo() {\"userId\":1,\"exception\":\"[object] (Error(code: 0): Call to undefined method App\\\\Models\\\\User::foo() at /app/Http/Controllers/UserController.php:42)\n[stacktrace]\n#0 /vendor/x.php(54): App\\\\Http\\\\Controllers\\\\UserController->show()\n#1 {main}\n\"}\n[2026-12-04 08:12:02] local.INFO: all fine\n[2026-12-04 08:12:03] local.ERROR: Payment 4411 failed {\"order\":4411}\n";

    #[test]
    fn parses_exceptions_and_plain_error_logs_and_skips_info() {
        let es = parse(LOG);
        assert_eq!(es.len(), 2);
        assert_eq!(es[0].class, "Error");
        assert_eq!(es[0].location, "/app/Http/Controllers/UserController.php:42");
        assert!(es[0].message.starts_with("Call to undefined method"));
        assert!(es[0].trace.contains("#1 {main}"));
        assert_eq!(es[1].class, "log.ERROR");
        assert_eq!(es[1].message, "Payment 4411 failed");
    }

    #[test]
    fn numbers_do_not_split_a_group() {
        let a = Entry { timestamp: "t".into(), level: "ERROR".into(), class: "log.ERROR".into(), message: "Payment 4411 failed".into(), location: String::new(), trace: String::new() };
        let b = Entry { message: "Payment 9 failed".into(), ..Entry { timestamp: "t".into(), level: "ERROR".into(), class: "log.ERROR".into(), message: String::new(), location: String::new(), trace: String::new() } };
        assert_eq!(fingerprint("s", &a), fingerprint("s", &b));
    }

    #[test]
    fn records_count_repeats_and_flag_new_groups_once() {
        let mk = || parse("[2026-12-04 08:00:00] local.ERROR: Boom 1 {\"a\":1}\n").remove(0);
        assert!(record("test-site-x", mk()));
        assert!(!record("test-site-x", mk()));
        let v: Value = serde_json::from_str(&json()).unwrap();
        let row = v.as_array().unwrap().iter().find(|r| r["site"] == "test-site-x").unwrap();
        assert_eq!(row["count"], 2);
    }
}
