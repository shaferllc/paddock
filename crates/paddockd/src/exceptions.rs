//! Exceptions inbox: errors from each Laravel site's own log, grouped like
//! Flare or Telescope do — one row per distinct failure, with a count and the
//! latest stack trace. Served at `http://127.0.0.1:9912/exceptions`.
//!
//! It reads `storage/logs/laravel*.log` rather than needing a package in the
//! app, so it works on any Laravel site, including ones that predate Paddock.
//! A brand-new fingerprint raises a `type:"alert"` event (the app turns it into
//! a notification); repeats only bump the count.

use bytes::Bytes;
use http_body_util::{BodyExt, Limited};
use hyper::body::Incoming;
use hyper::{Method, Request, Response, StatusCode};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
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
const MAX_FRAMES: usize = 100;
/// Occurrence timestamps kept per group (the sparkline only needs the last day).
const MAX_TIMES: usize = 500;
/// Resolve/ignore marks kept on disk.
const MAX_STATE: usize = 2000;

#[derive(Debug, Default, PartialEq)]
pub struct Entry {
    pub timestamp: String,
    pub level: String,
    pub class: String,
    pub message: String,
    pub location: String,
    pub trace: String,
    /// "php" for Laravel entries; "go", "rust", "python", "node" or "ruby" from plain output.
    pub language: &'static str,
    /// Pre-parsed frames (newest first) for non-PHP entries; PHP ones are parsed from `trace`.
    pub frames: Vec<Frame>,
}

/// One stack-trace frame. `open` is true only when the file lies inside the
/// site's own root, so the page never builds an editor link to a stray path.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub file: String,
    pub line: u32,
    pub call: String,
    pub vendor: bool,
    pub open: bool,
}

#[derive(Clone)]
struct Group {
    id: String,
    language: &'static str,
    level: String,
    frames: Vec<Frame>,
    times: Vec<i64>,
    site: String,
    /// `local`, `staging`, `production`, ... (the Sentry event's `environment`, or the token's).
    environment: String,
    /// `log` (read from a log file) or `sentry` (posted to the Sentry ingest).
    source: &'static str,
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
pub(crate) fn header(line: &str) -> Option<(&str, &str, &str)> {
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

/// A PHP error-log line: `[05-Dec-2026 10:12:01 UTC] PHP Warning:  msg in /f.php on line 3`
/// (WordPress's `wp-content/debug.log`, php-fpm's `error_log`). Returns the
/// timestamp as local `YYYY-MM-DD HH:MM:SS`, a level name and the rest of the line.
pub(crate) fn php_header(line: &str) -> Option<(String, &'static str, &str)> {
    use chrono::TimeZone;
    let rest = line.strip_prefix('[')?;
    let (stamp, body) = rest.split_once("] ")?;
    let b = stamp.as_bytes();
    if b.len() < 20 || !b[0].is_ascii_digit() || b[2] != b'-' {
        return None;
    }
    // `05-Dec-2026 10:12:01 UTC`: the zone is a name or absent; WordPress writes UTC.
    let (when, zone) = stamp.split_once(' ').and_then(|(d, t)| {
        let (t, z) = t.split_once(' ').unwrap_or((t, ""));
        Some((format!("{d} {t}"), z))
    })?;
    let naive = chrono::NaiveDateTime::parse_from_str(&when, "%d-%b-%Y %H:%M:%S").ok()?;
    let local = if zone.is_empty() || !zone.eq_ignore_ascii_case("UTC") {
        naive
    } else {
        chrono::Utc
            .from_utc_datetime(&naive)
            .with_timezone(&chrono::Local)
            .naive_local()
    };
    let lower = body.trim_start_matches("PHP ");
    let level = if lower.starts_with("Fatal error") || lower.starts_with("Parse error") {
        "CRITICAL"
    } else if lower.starts_with("Warning") {
        "WARNING"
    } else if lower.starts_with("Notice")
        || lower.starts_with("Deprecated")
        || lower.starts_with("Strict")
    {
        "NOTICE"
    } else if body.starts_with("WordPress database error") {
        "ERROR"
    } else {
        "INFO"
    };
    Some((local.format("%Y-%m-%d %H:%M:%S").to_string(), level, body))
}

/// Parse the failures out of a PHP error log (WordPress `debug.log`): fatals,
/// parse errors, warnings and `WordPress database error` lines. Notices and
/// deprecations are skipped: a stock WordPress on a new PHP prints hundreds.
/// Continuation lines (`Stack trace:`, `#0 ...`, `thrown in ...`) join the entry.
pub fn parse_php_log(text: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut cur: Option<(String, &'static str, String)> = None;
    let flush = |cur: &mut Option<(String, &'static str, String)>, out: &mut Vec<Entry>| {
        if let Some((ts, level, body)) = cur.take() {
            if matches!(level, "CRITICAL" | "ERROR" | "WARNING") {
                out.push(php_entry(ts, level, &body));
            }
        }
    };
    for line in text.lines() {
        if let Some((ts, level, rest)) = php_header(line) {
            flush(&mut cur, &mut out);
            cur = Some((ts, level, rest.to_string()));
        } else if let Some((_, _, body)) = cur.as_mut() {
            body.push('\n');
            body.push_str(line);
        }
    }
    flush(&mut cur, &mut out);
    out
}

fn php_entry(timestamp: String, level: &'static str, body: &str) -> Entry {
    let first = body.lines().next().unwrap_or("");
    let (mut class, mut message, mut location) = (String::new(), String::new(), String::new());
    // `PHP Fatal error:  Uncaught Exception: boom in /f.php:12`
    let after = first
        .trim_start_matches("PHP ")
        .split_once(":  ")
        .map(|(k, m)| (k.to_string(), m.to_string()));
    if let Some((kind, msg)) = after {
        if let Some(u) = msg.strip_prefix("Uncaught ") {
            let (cls, m) = u.split_once(": ").unwrap_or((u, ""));
            class = cls.to_string();
            let (m, loc) = m.rsplit_once(" in ").unwrap_or((m, ""));
            message = m.to_string();
            location = loc.trim().to_string();
        } else {
            class = format!("PHP {kind}");
            // `Undefined variable $x in /f.php on line 12`
            match msg
                .rsplit_once(" on line ")
                .and_then(|(head, n)| head.rsplit_once(" in ").map(|(m, f)| (m, f, n)))
            {
                Some((m, f, n)) => {
                    message = m.to_string();
                    location = format!("{f}:{}", n.trim());
                }
                None => message = msg,
            }
        }
    } else if first.starts_with("WordPress database error") {
        class = "WordPress database error".into();
        let m = first.trim_start_matches("WordPress database error").trim();
        message = m.split(" for query ").next().unwrap_or(m).to_string();
        if let Some((_, q)) = m.split_once(" for query ") {
            location = q
                .rsplit_once(" made by ")
                .map(|(_, by)| by.chars().take(200).collect())
                .unwrap_or_default();
        }
    } else {
        class = format!("log.{level}");
        message = first.to_string();
    }
    let mut trace: String = body.chars().take(MAX_TRACE).collect();
    if body.chars().count() > MAX_TRACE {
        trace.push_str("\n…");
    }
    Entry {
        timestamp,
        level: level.to_string(),
        class,
        message,
        location,
        trace,
        language: "php",
        frames: vec![],
    }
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
        class = after
            .split("(code:")
            .next()
            .unwrap_or("")
            .trim()
            .replace("\\\\", "\\");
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
    Entry {
        timestamp,
        level,
        class,
        message,
        location,
        trace,
        language: "php",
        frames: vec![],
    }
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
    // Laravel keeps its original key so saved resolve/ignore marks still match.
    let lang = if e.language == "php" || e.language.is_empty() {
        String::new()
    } else {
        format!("{}|", e.language)
    };
    format!("{site}|{lang}{}|{}|{msg}", e.class, e.location)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Record one entry; true when its fingerprint is new.
fn record(site: &str, root: &Path, e: Entry) -> bool {
    record_src(site, site, root, e, "log", paddock_core::ingest::LOCAL)
}

/// `key_site` is what the fingerprint is built from: the site for log entries, `<site>|sentry` for
/// Sentry ones, so the same failure seen both ways stays two groups with their own marks.
fn record_src(
    site: &str,
    key_site: &str,
    root: &Path,
    e: Entry,
    source: &'static str,
    environment: &str,
) -> bool {
    let key = fingerprint(key_site, &e);
    let ts = parse_ts(&e.timestamp);
    let frames = if e.frames.is_empty() {
        frames(&e.location, &e.trace, root)
    } else {
        e.frames.clone()
    };
    let mut groups = store().lock().unwrap();
    if let Some(g) = groups.get_mut(&key) {
        g.count += 1;
        g.last = e.timestamp;
        g.last_ms = now_ms();
        g.trace = e.trace;
        g.frames = frames;
        g.level = e.level;
        if g.times.len() >= MAX_TIMES {
            g.times.remove(0);
        }
        g.times.push(ts);
        return false;
    }
    if groups.len() >= MAX_GROUPS {
        if let Some(oldest) = groups
            .iter()
            .min_by_key(|(_, g)| g.last_ms)
            .map(|(k, _)| k.clone())
        {
            groups.remove(&oldest);
        }
    }
    groups.insert(
        key.clone(),
        Group {
            id: id_of(&key),
            language: if e.language.is_empty() {
                "php"
            } else {
                e.language
            },
            level: e.level,
            frames,
            times: vec![ts],
            site: site.to_string(),
            environment: environment.to_string(),
            source,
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

/// Stable short id for a group, used by the resolve/ignore marks (FNV-1a).
fn id_of(key: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Log timestamps are local wall-clock; only differences matter here.
fn parse_ts(ts: &str) -> i64 {
    ts.get(..19)
        .and_then(|t| chrono::NaiveDateTime::parse_from_str(t, "%Y-%m-%d %H:%M:%S").ok())
        .map_or(0, |d| d.and_utc().timestamp())
}

/// The throw site plus each `#n /a/b.php(54): Foo->bar()` line of a trace.
pub fn frames(location: &str, trace: &str, root: &Path) -> Vec<Frame> {
    let mk = |file: &str, line: u32, call: &str| Frame {
        file: file.to_string(),
        line,
        call: call.to_string(),
        vendor: file.is_empty() || file.contains("/vendor/"),
        open: inside(root, file),
    };
    let mut out = Vec::new();
    if let Some((f, l)) = location.rsplit_once(':') {
        if let Ok(l) = l.parse() {
            out.push(mk(f, l, "thrown here"));
        }
    }
    for l in trace.lines() {
        if out.len() >= MAX_FRAMES {
            break;
        }
        let Some(rest) = l.strip_prefix('#') else {
            continue;
        };
        let Some((n, rest)) = rest.split_once(' ') else {
            continue;
        };
        if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) || rest.starts_with('{') {
            continue;
        }
        let rest = rest.replace("\\\\", "\\");
        let parsed = rest.split_once("): ").and_then(|(loc, call)| {
            let (f, l) = loc.rsplit_once('(')?;
            Some((f.to_string(), l.parse().ok()?, call.to_string()))
        });
        match parsed {
            Some((f, l, call)) => out.push(mk(&f, l, &call)),
            None => out.push(mk(
                "",
                0,
                rest.strip_prefix("[internal function]: ").unwrap_or(&rest),
            )),
        }
    }
    out
}

/// Is `file` an absolute path inside `root`, with no `..` tricks? Lexical on
/// purpose: nothing here touches the filesystem.
fn inside(root: &Path, file: &str) -> bool {
    let p = Path::new(file);
    !root.as_os_str().is_empty()
        && p.is_absolute()
        && p.starts_with(root)
        && !p.components().any(|c| matches!(c, Component::ParentDir))
}

// ---- resolve / ignore marks -------------------------------------------------

/// id -> (state, count when marked). `resolved` reopens when the count grows.
type Marks = HashMap<String, (String, u64)>;

fn marks() -> &'static Mutex<Marks> {
    static M: OnceLock<Mutex<Marks>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(state_file().map(|p| load_marks(&p)).unwrap_or_default()))
}

fn state_file() -> Option<PathBuf> {
    paddock_core::paths::state_dir(None)
        .ok()
        .map(|d| d.join("exceptions-state.json"))
}

fn load_marks(path: &Path) -> Marks {
    let v: Value = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    v.as_object()
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| {
                    let s = v["s"]
                        .as_str()
                        .filter(|s| matches!(*s, "resolved" | "ignored"))?;
                    Some((k.clone(), (s.to_string(), v["n"].as_u64().unwrap_or(0))))
                })
                .take(MAX_STATE)
                .collect()
        })
        .unwrap_or_default()
}

fn save_marks(path: &Path, m: &Marks) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let body: serde_json::Map<String, Value> = m
        .iter()
        .map(|(k, (s, n))| (k.clone(), json!({"s": s, "n": n})))
        .collect();
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(Value::Object(body).to_string().as_bytes())?;
    std::fs::rename(&tmp, path)
}

/// Apply `open` / `resolved` / `ignored` to a group id. False for an unknown id or state.
fn set_mark(id: &str, state: &str) -> bool {
    let (count, live) = {
        let g = store().lock().unwrap();
        let Some(found) = g.values().find(|g| g.id == id) else {
            return false;
        };
        (
            found.count,
            g.values()
                .map(|g| g.id.clone())
                .collect::<std::collections::HashSet<_>>(),
        )
    };
    let mut m = marks().lock().unwrap();
    match state {
        "open" => {
            m.remove(id);
        }
        "resolved" | "ignored" => {
            if m.len() >= MAX_STATE && !m.contains_key(id) {
                // Full: forget marks for groups that no longer exist, then any.
                m.retain(|k, _| live.contains(k));
                if m.len() >= MAX_STATE {
                    if let Some(k) = m.keys().next().cloned() {
                        m.remove(&k);
                    }
                }
            }
            m.insert(id.to_string(), (state.to_string(), count));
        }
        _ => return false,
    }
    if let Some(p) = state_file() {
        let _ = save_marks(&p, &m);
    }
    true
}

fn status_of(m: &Marks, g: &Group) -> &'static str {
    match m.get(&g.id) {
        Some((s, _)) if s == "ignored" => "ignored",
        Some((s, n)) if s == "resolved" && g.count <= *n => "resolved",
        _ => "open",
    }
}

fn is_ignored(site: &str, e: &Entry) -> bool {
    let id = id_of(&fingerprint(site, e));
    marks()
        .lock()
        .unwrap()
        .get(&id)
        .is_some_and(|(s, _)| s == "ignored")
}

/// Read-only feed for the request timeline: every remembered occurrence at or after
/// `since_ms` (epoch ms, second resolution from the log's local clock), oldest first.
pub(crate) fn hits_since(since_ms: u64) -> Vec<crate::timeline::ExcHit> {
    use chrono::TimeZone;
    let floor = (since_ms / 1000) as i64 - 86_400; // log times are local-as-UTC; skip anything a full day older
    let mut out = Vec::new();
    for g in store().lock().unwrap().values() {
        for &t in g.times.iter().filter(|t| **t >= floor) {
            let Some(naive) = chrono::DateTime::from_timestamp(t, 0).map(|d| d.naive_utc()) else {
                continue;
            };
            let Some(local) = chrono::Local.from_local_datetime(&naive).earliest() else {
                continue;
            };
            let at_ms = local.timestamp_millis().max(0) as u64;
            if at_ms >= since_ms {
                out.push(crate::timeline::ExcHit {
                    site: g.site.clone(),
                    id: g.id.clone(),
                    class: g.class.clone(),
                    message: g.message.clone(),
                    at_ms,
                });
            }
        }
    }
    out.sort_by_key(|h| h.at_ms);
    out
}

/// Groups of `site` that saw an occurrence at or after `since_ms` (cheap; for the debug bar).
pub(crate) fn count_since(site: &str, since_ms: u64) -> u64 {
    store()
        .lock()
        .unwrap()
        .values()
        .filter(|g| g.site == site && g.last_ms >= since_ms)
        .count() as u64
}

/// What the proxy's error page shows of the newest group for `site` seen at or after `since_ms`.
pub(crate) struct Latest {
    pub language: &'static str,
    pub class: String,
    pub message: String,
    pub location: String,
    pub frames: Vec<Frame>,
    pub count: u64,
}

pub(crate) fn latest_for(site: &str, since_ms: u64) -> Option<Latest> {
    let s = store().lock().unwrap();
    let g = s
        .values()
        .filter(|g| g.site == site && g.last_ms >= since_ms)
        .max_by_key(|g| g.last_ms)?;
    Some(Latest {
        language: g.language,
        class: g.class.clone(),
        message: g.message.clone(),
        location: g.location.clone(),
        frames: g.frames.iter().take(MAX_FRAMES).cloned().collect(),
        count: g.count,
    })
}

/// The grouped exceptions, newest first, as JSON for the page.
pub fn json() -> String {
    let mut v: Vec<Group> = store().lock().unwrap().values().cloned().collect();
    v.sort_by(|a, b| b.last_ms.cmp(&a.last_ms));
    let newest = v
        .iter()
        .filter_map(|g| g.times.last().copied())
        .max()
        .unwrap_or(0);
    let m = marks().lock().unwrap();
    let rows: Vec<Value> = v
        .iter()
        .map(|g| {
            // 24 hourly buckets ending at the newest occurrence seen anywhere.
            let mut spark = [0u32; 24];
            for t in &g.times {
                let ago = ((newest - t).max(0) / 3600) as usize;
                if ago < 24 {
                    spark[23 - ago] += 1;
                }
            }
            let fr: Vec<Value> = g
                .frames
                .iter()
                .map(|f| json!({"file": f.file, "line": f.line, "call": f.call, "vendor": f.vendor, "in_app": !f.vendor, "open": f.open}))
                .collect();
            json!({"id": g.id, "site": g.site, "environment": g.environment, "source": g.source, "language": g.language, "level": g.level, "class": g.class, "message": g.message,
                   "location": g.location, "trace": g.trace, "frames": fr, "count": g.count,
                   "first": g.first, "last": g.last, "spark": spark, "status": status_of(&m, g)})
        })
        .collect();
    json!(rows).to_string()
}

/// Replay snippets for a site's recent PHP exception groups (newest first, capped).
fn tinker_list(site: &str) -> Vec<Value> {
    let mut v: Vec<Group> = store()
        .lock()
        .unwrap()
        .values()
        .filter(|g| g.site == site && g.language == "php")
        .cloned()
        .collect();
    v.sort_by(|a, b| b.last_ms.cmp(&a.last_ms));
    v.iter()
        .take(MAX_TINKER)
        .filter_map(|g| {
            let snippet = tinker_snippet(&g.class, &g.message, &g.trace, &g.frames, g.language)?;
            Some(json!({"id": g.id, "class": g.class, "message": mask(&g.message).chars().take(160).collect::<String>(), "last": g.last, "snippet": snippet}))
        })
        .collect()
}

const MAX_TINKER: usize = 20;
const SECRET_KEYS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "api-key",
    "authorization",
    "bearer",
    "cookie",
    "session",
    "credential",
    "private_key",
    "signature",
];

/// Hide secret-looking values (`password=..`, `"token":".."`, `Bearer ..`, `user:pass@`, long opaque tokens).
/// Conservative: it masks too much rather than too little.
pub(crate) fn mask(s: &str) -> String {
    let (low, b) = (s.to_ascii_lowercase(), s.as_bytes());
    let stop = |c: u8| {
        c.is_ascii_whitespace()
            || matches!(c, b',' | b'"' | b'\'' | b'}' | b'&' | b')' | b';' | b'@')
    };
    let (mut out, mut i) = (String::new(), 0);
    while i < b.len() {
        if let Some(k) = SECRET_KEYS.iter().find(|k| low[i..].starts_with(**k)) {
            let mut j = i + k.len();
            let mut sep = false;
            while j < b.len()
                && matches!(
                    b[j],
                    b'"' | b'\'' | b']' | b' ' | b'-' | b'_' | b'=' | b':' | b'>'
                )
            {
                sep |= matches!(b[j], b'=' | b':' | b'>') || (*k == "bearer" && b[j] == b' ');
                j += 1;
            }
            if sep {
                let mut e = j;
                while e < b.len() && !stop(b[e]) {
                    e += 1;
                }
                if matches!(&low[j..e], "bearer" | "basic") {
                    while e < b.len() && b[e] == b' ' {
                        e += 1;
                    }
                    while e < b.len() && !stop(b[e]) {
                        e += 1;
                    }
                }
                out.push_str(&s[i..j]);
                out.push_str("***");
                i = e;
                continue;
            }
        }
        // `scheme://user:pass@host`
        if b[i] == b':'
            && low[..i]
                .rsplit(|c: char| c.is_whitespace())
                .next()
                .is_some_and(|w| {
                    w.contains("://") && !w[w.find("://").unwrap() + 3..].contains('/')
                })
        {
            if let Some(at) = s[i..]
                .find('@')
                .filter(|&a| !s[i + 1..i + a].contains(|c: char| c.is_whitespace() || c == '/'))
            {
                out.push_str(":***");
                i += at;
                continue;
            }
        }
        let c = s[i..].chars().next().unwrap();
        out.push(c);
        i += c.len_utf8();
    }
    // Long opaque runs that mix letters and digits (API keys, JWT parts, hashes).
    let mut res = String::new();
    let mut run = String::new();
    let flush = |run: &mut String, res: &mut String| {
        let opaque = run.len() >= 32
            && run.bytes().any(|c| c.is_ascii_digit())
            && run.bytes().any(|c| c.is_ascii_alphabetic());
        res.push_str(if opaque { "***" } else { run });
        run.clear();
    };
    for c in out.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            run.push(c);
        } else {
            flush(&mut run, &mut res);
            res.push(c);
        }
    }
    flush(&mut run, &mut res);
    res
}

/// A PHP class name safe to put in code: `\App\Models\User` shaped, nothing else.
fn php_class(s: &str) -> Option<String> {
    let s = s.trim().trim_start_matches('\\');
    let ok = !s.is_empty()
        && s.len() <= 200
        && s.split('\\').all(|p| {
            p.chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
    ok.then(|| format!("\\{s}"))
}

/// One safe PHP literal for an id: digits stay bare, short slug/uuid-like strings are quoted.
fn php_id(s: &str) -> Option<String> {
    let ok = !s.is_empty()
        && s.len() <= 40
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_');
    ok.then(|| {
        if s.bytes().all(|c| c.is_ascii_digit()) && s.len() <= 18 {
            s.to_string()
        } else {
            format!("'{s}'")
        }
    })
}

/// `// ` comment text on one line, so nothing in a log line can end the comment or open PHP code.
fn comment(s: &str) -> String {
    mask(s)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(300)
        .collect::<String>()
        .replace("?>", "? >")
}

/// A scratch Tinker snippet for a PHP exception: the facts as comments, then a few conservative
/// starter lines (read-only lookups) derived from the message, stack and log context. `None` for
/// other languages: Web Tinker only runs PHP.
pub(crate) fn tinker_snippet(
    class: &str,
    message: &str,
    trace: &str,
    frames: &[Frame],
    language: &str,
) -> Option<String> {
    if language != "php" {
        return None;
    }
    let mut l = vec![
        "// Paddock: replay of an exception. Nothing has run; press Run when ready.".to_string(),
        format!("// Exception: {}", comment(class)),
        format!("// Message: {}", comment(message)),
    ];
    if let Some(f) = frames.iter().find(|f| !f.vendor && !f.file.is_empty()) {
        l.push(format!("// Thrown at: {}:{}", comment(&f.file), f.line));
    }
    l.push(String::new());
    let mut starters: Vec<String> = vec![];
    // "No query results for model [App\Models\User] 5" (also "1, 2").
    if let Some((_, rest)) = message.split_once("No query results for model [") {
        if let Some((m, ids)) = rest.split_once(']') {
            let ids: Vec<String> = ids
                .split(',')
                .filter_map(|i| php_id(i.split_whitespace().next()?.trim_end_matches('.')))
                .take(10)
                .collect();
            if let (Some(m), false) = (php_class(m), ids.is_empty()) {
                let arg = if ids.len() == 1 {
                    ids[0].clone()
                } else {
                    format!("[{}]", ids.join(", "))
                };
                starters.push(format!("{m}::find({arg});"));
            }
        }
    }
    // A model named in the app's own frames: look at one row.
    for f in frames.iter().filter(|f| !f.vendor).take(8) {
        let cls = f
            .call
            .split("->")
            .next()
            .unwrap_or("")
            .split("::")
            .next()
            .unwrap_or("");
        if cls.contains("\\Models\\") {
            if let Some(m) = php_class(cls) {
                if !starters.iter().any(|x| x.starts_with(&format!("{m}::"))) {
                    starters.push(format!("{m}::query()->first();"));
                }
                break;
            }
        }
    }
    // Ids in the log context (`{"userId":12}`): suggested, not active, because the model is a guess.
    let head = trace.lines().next().unwrap_or("");
    let ctx = head.split("\"exception\"").next().unwrap_or(head);
    let mut hints = 0;
    for kv in ctx.split(['{', ',']) {
        let Some((k, v)) = kv.split_once("\":") else {
            continue;
        };
        let key = k.trim_start_matches('"');
        let base = key
            .strip_suffix("_id")
            .or_else(|| key.strip_suffix("Id"))
            .unwrap_or("");
        let num: String = v
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .take(18)
            .collect();
        let model: String = base
            .split('_')
            .filter(|w| !w.is_empty())
            .map(|w| {
                let mut c = w.chars();
                c.next()
                    .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                    .unwrap_or_default()
            })
            .collect();
        if hints < 3
            && !num.is_empty()
            && !model.is_empty()
            && model.chars().all(|c| c.is_ascii_alphanumeric())
        {
            starters.push(format!("// \\App\\Models\\{model}::find({num});  // from the log context; adjust the model"));
            hints += 1;
        }
    }
    if class.contains("QueryException") || message.contains("SQLSTATE") {
        starters.push("\\DB::connection()->getDatabaseName();".to_string());
    }
    if starters.is_empty() {
        starters.push(
            "// No starter derived. Try the failing call here, e.g. app()->make(...).".to_string(),
        );
    }
    l.extend(starters);
    Some(l.join("\n") + "\n")
}

pub fn handles(path: &str) -> bool {
    matches!(
        path,
        "/exceptions" | "/exceptions.json" | "/exceptions/state" | "/exceptions/tinker.json"
    )
}

pub async fn handle(req: Request<Incoming>) -> Response<crate::dumps::DumpsBody> {
    use crate::tinker::{reply, same_origin, token_ok};
    let hdr = |n: &str| {
        req.headers()
            .get(n)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    if !same_origin(
        hdr("host").as_deref(),
        hdr("origin").as_deref(),
        crate::dumps::port(),
    ) {
        return reply(StatusCode::FORBIDDEN, "text/plain", "forbidden");
    }
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    match (&method, path.as_str()) {
        (&Method::GET, "/exceptions") => reply(StatusCode::OK, "text/html; charset=utf-8", PAGE),
        (&Method::GET, "/exceptions.json") => reply(StatusCode::OK, "application/json", &json()),
        (&Method::GET, "/exceptions/tinker.json") => {
            let site = req
                .uri()
                .query()
                .and_then(|q| crate::dbbrowse::param(q, "site"))
                .unwrap_or_default();
            if site.is_empty() || site.len() > 128 {
                return reply(StatusCode::BAD_REQUEST, "application/json", "[]");
            }
            reply(
                StatusCode::OK,
                "application/json",
                &json!(tinker_list(&site)).to_string(),
            )
        }
        (&Method::POST, "/exceptions/state") => {
            if !token_ok(hdr("x-paddock-tinker").as_deref()) {
                return reply(StatusCode::FORBIDDEN, "text/plain", "forbidden");
            }
            let body: Bytes = match Limited::new(req.into_body(), 4096).collect().await {
                Ok(c) => c.to_bytes(),
                Err(_) => return reply(StatusCode::PAYLOAD_TOO_LARGE, "text/plain", "too large"),
            };
            let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let ok = match (v["id"].as_str(), v["state"].as_str()) {
                (Some(id), Some(state)) => tokio::task::spawn_blocking({
                    let (id, state) = (id.to_string(), state.to_string());
                    move || set_mark(&id, &state)
                })
                .await
                .unwrap_or(false),
                _ => false,
            };
            if ok {
                reply(StatusCode::OK, "application/json", "{\"ok\":true}")
            } else {
                reply(
                    StatusCode::BAD_REQUEST,
                    "application/json",
                    "{\"error\":\"unknown group or state\"}",
                )
            }
        }
        _ => reply(StatusCode::NOT_FOUND, "text/plain", "not found"),
    }
}

pub const PAGE: &str = include_str!("exceptions.html");

/// The newest `laravel*.log` in a project (daily channels roll the filename).
pub(crate) fn newest_log(project: &std::path::Path) -> Option<PathBuf> {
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
pub(crate) fn read_new(path: &std::path::Path, offset: Option<u64>) -> Option<(String, u64, bool)> {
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
        text = text
            .split_once('\n')
            .map(|(_, r)| r.to_string())
            .unwrap_or_default();
    }
    Some((text, start + upto as u64, seeding))
}

/// Non-Laravel logs worth scanning for panics: the supervised processes' output and the app's own log files.
fn plain_logs(site: &str, root: &Path, laravel: Option<&Path>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = crate::logs::app_logs(root, laravel)
        .into_iter()
        .map(|(_, p)| p)
        .collect();
    if let (Ok(dir), false) = (
        paddock_core::paths::logs_dir(None),
        site.contains(['/', '\\']),
    ) {
        for (suffix, _) in crate::logs::PROC_LOGS {
            let p = dir.join(format!("{site}-{suffix}.log"));
            if std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_file()) {
                out.push(p);
            }
        }
    }
    out
}

/// How a log file is read.
#[derive(Clone, Copy)]
enum Fmt {
    Laravel,
    /// PHP's error-log format (WordPress `debug.log`).
    Php,
    /// Go/Rust/Node/Python/Ruby process output.
    Plain,
}

use crate::logs;

/// Rebuild the site -> log-file plan every this many polls. The plan costs a config load plus
/// several directory scans and canonicalisations per site; with 100+ sites doing that every poll
/// was most of the daemon's idle CPU. New sites and log files are noticed within `RESCAN_EVERY * POLL`.
const RESCAN_EVERY: u32 = 3;

/// Per site: name, project path, and the log files to tail (with its format).
type LogPlan = Vec<(String, PathBuf, Vec<(PathBuf, Fmt)>)>;

fn build_plan() -> LogPlan {
    let Some(cfg) = paddock_core::paths::local_config(None)
        .ok()
        .and_then(|p| paddock_core::config::LocalConfig::load(&p).ok())
    else {
        return Vec::new();
    };
    paddock_core::sites::resolve(&cfg)
        .into_iter()
        .map(|s| {
            let (site, path) = (s.name, s.path);
            let laravel = newest_log(&path);
            // Laravel's own log, then the site's captured process output and app logs (Go, Rust, Node, Python, Ruby...).
            let mut logs: Vec<(PathBuf, Fmt)> =
                laravel.iter().map(|p| (p.clone(), Fmt::Laravel)).collect();
            logs.extend(
                plain_logs(&site, &path, laravel.as_deref())
                    .into_iter()
                    .map(|p| {
                        let fmt = if logs::is_wp_debug_log(&p, &path) {
                            Fmt::Php
                        } else {
                            Fmt::Plain
                        };
                        (p, fmt)
                    }),
            );
            (site, path, logs)
        })
        .collect()
}

// ---- Sentry events ----------------------------------------------------------------

/// How often one failure may raise an alert again (matches `notify`'s cooldown).
const ALERT_COOLDOWN: Duration = Duration::from_secs(300);
const MAX_ALERT_KEYS: usize = 1000;

fn language_of(platform: &str) -> &'static str {
    match platform {
        "php" => "php",
        "python" => "python",
        "go" => "go",
        "rust" => "rust",
        "ruby" => "ruby",
        "node" | "javascript" => "node",
        "java" => "java",
        "csharp" => "dotnet",
        _ => "other",
    }
}

/// Turn a parsed Sentry error event (see `traces::parse_event`) into an inbox entry.
/// `None` for transactions and for levels below warning.
pub fn entry_from_sentry(ev: &Value) -> Option<Entry> {
    if ev["kind"] != "error" {
        return None;
    }
    let level = match ev["level"].as_str().unwrap_or("error") {
        "fatal" => "CRITICAL",
        "error" => "ERROR",
        "warning" => "WARNING",
        _ => return None,
    };
    // The cause chain runs oldest first; the last value is the one that was thrown.
    let top = ev["exceptions"].as_array().and_then(|a| a.last());
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let frames: Vec<Frame> = top
        .and_then(|e| e["frames"].as_array())
        .into_iter()
        .flatten()
        .take(MAX_FRAMES)
        .map(|f| Frame {
            file: text(&f["file"]),
            line: f["line"].as_u64().unwrap_or(0).min(u32::MAX as u64) as u32,
            call: text(&f["func"]),
            vendor: f["in_app"] == false,
            open: false,
        })
        .collect();
    let class = top
        .map(|e| text(&e["type"]))
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| format!("sentry.{level}"));
    let message = top
        .map(|e| text(&e["value"]))
        .filter(|m| !m.is_empty())
        .or_else(|| Some(text(&ev["message"])).filter(|m| !m.is_empty()))
        .unwrap_or_else(|| text(&ev["title"]));
    let at = frames.iter().find(|f| !f.vendor).or(frames.first());
    let location = at
        .map(|f| format!("{}:{}", f.file, f.line))
        .unwrap_or_default();
    let mut trace = String::new();
    for (i, f) in frames.iter().enumerate() {
        let l = format!("#{i} {}({}): {}\n", f.file, f.line, f.call);
        if trace.len() + l.len() > MAX_TRACE {
            break;
        }
        trace.push_str(&l);
    }
    use chrono::TimeZone;
    let ms = ev["timestamp_ms"]
        .as_i64()
        .filter(|m| *m > 0)
        .unwrap_or_else(|| now_ms() as i64);
    let timestamp = chrono::Local
        .timestamp_millis_opt(ms)
        .earliest()
        .unwrap_or_else(chrono::Local::now)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    Some(Entry {
        timestamp,
        level: level.into(),
        class,
        message,
        location,
        trace,
        language: language_of(ev["platform"].as_str().unwrap_or("")),
        frames,
    })
}

/// True (and remembered) when `id` has not raised an alert within the cooldown.
fn should_alert(
    seen: &mut HashMap<String, std::time::Instant>,
    id: &str,
    now: std::time::Instant,
) -> bool {
    if seen
        .get(id)
        .is_some_and(|t| now.duration_since(*t) < ALERT_COOLDOWN)
    {
        return false;
    }
    if seen.len() >= MAX_ALERT_KEYS {
        seen.retain(|_, t| now.duration_since(*t) < ALERT_COOLDOWN);
        if seen.len() >= MAX_ALERT_KEYS {
            seen.clear();
        }
    }
    seen.insert(id.to_string(), now);
    true
}

/// At most this many Sentry-sourced alerts per minute, over every site and failure.
const SENTRY_ALERTS_PER_MIN: usize = 10;

fn sentry_alert_budget(now: std::time::Instant) -> bool {
    static WINDOW: Mutex<Vec<std::time::Instant>> = Mutex::new(Vec::new());
    let mut w = WINDOW.lock().unwrap_or_else(|p| p.into_inner());
    w.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
    if w.len() >= SENTRY_ALERTS_PER_MIN {
        return false;
    }
    w.push(now);
    true
}

/// Record one Sentry error event as a group (`source: "sentry"`) and raise the same in-app alert
/// the log path raises, at most once per [`ALERT_COOLDOWN`] per failure. `sink` is where alerts go.
pub fn ingest_sentry(sink: Option<&crate::dumps::Dumps>, site: &str, ev: &Value) {
    static SEEN: Mutex<Option<HashMap<String, std::time::Instant>>> = Mutex::new(None);
    let Some(e) = entry_from_sentry(ev) else {
        return;
    };
    let env = paddock_core::ingest::normalize_env(ev["environment"].as_str().unwrap_or(""));
    // Staging and production failures of the same bug stay separate groups (and separate marks).
    let key_site = if env == paddock_core::ingest::LOCAL {
        format!("{site}|sentry")
    } else {
        format!("{site}|sentry|{env}")
    };
    let ignored = is_ignored(&key_site, &e);
    let id = id_of(&fingerprint(&key_site, &e));
    let (loud, class, message) = (e.level != "WARNING", e.class.clone(), e.message.clone());
    let new = record_src(site, &key_site, Path::new(""), e, "sentry", &env);
    let go = loud && !ignored && {
        let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
        let now = std::time::Instant::now();
        // Cap across all failures too: a page that forges many distinct events cannot flood the alert stream.
        crate::notify::env_alerts(&env)
            && sentry_alert_budget(now)
            && should_alert(seen.get_or_insert_with(Default::default), &id, now)
    };
    if let (true, Some(d)) = (go, sink) {
        let body: String = format!("{class}: {message}").chars().take(200).collect();
        let title = if new {
            format!("New exception · {site}")
        } else {
            format!("Exception again · {site}")
        };
        d.push_alert(json!({"type": "alert", "kind": "exception", "site": site, "title": crate::notify::tag_title(title, &env), "body": body, "environment": env}));
    }
}

/// Poll every linked site's log forever.
pub async fn watch(dumps: Arc<crate::dumps::Dumps>) {
    let mut offsets: HashMap<PathBuf, u64> = HashMap::new();
    let mut plan: LogPlan = Vec::new();
    let mut tick = 0u32;
    loop {
        tokio::time::sleep(POLL).await;
        if tick % RESCAN_EVERY == 0 {
            plan = tokio::task::spawn_blocking(build_plan)
                .await
                .unwrap_or_default();
        }
        tick = tick.wrapping_add(1);
        let mut alerts = Vec::new();
        for (site, path, logs) in plan
            .iter()
            .map(|(s, p, l)| (s.clone(), p.clone(), l.clone()))
        {
            for (log, fmt) in logs {
                let Some((text, next, seeding)) = read_new(&log, offsets.get(&log).copied()) else {
                    continue;
                };
                offsets.insert(log, next);
                let mut entries = match fmt {
                    Fmt::Laravel => parse(&text),
                    Fmt::Php => parse_php_log(&text),
                    Fmt::Plain => crate::langtrace::parse(&text, &path),
                };
                for e in &mut entries {
                    if e.timestamp.is_empty() {
                        e.timestamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
                    }
                }
                for e in entries {
                    let (class, message) = (e.class.clone(), e.message.clone());
                    let ignored = is_ignored(&site, &e);
                    if record(&site, &path, e) && !seeding && !ignored {
                        alerts.push((site.clone(), class, message));
                    }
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
        assert_eq!(
            es[0].location,
            "/app/Http/Controllers/UserController.php:42"
        );
        assert!(es[0].message.starts_with("Call to undefined method"));
        assert!(es[0].trace.contains("#1 {main}"));
        assert_eq!(es[1].class, "log.ERROR");
        assert_eq!(es[1].message, "Payment 4411 failed");
    }

    #[test]
    fn frames_split_vendor_from_app_and_only_open_inside_the_site() {
        let e = &parse(LOG)[0];
        let fr = frames(&e.location, &e.trace, Path::new("/app"));
        assert_eq!(
            fr[0],
            Frame {
                file: "/app/Http/Controllers/UserController.php".into(),
                line: 42,
                call: "thrown here".into(),
                vendor: false,
                open: true
            }
        );
        assert_eq!(fr.len(), 2, "{{main}} is not a frame");
        assert!(fr[1].vendor && !fr[1].open);
        assert_eq!(fr[1].line, 54);
        assert_eq!(fr[1].call, "App\\Http\\Controllers\\UserController->show()");
        // A different root: nothing is openable.
        assert!(frames(&e.location, &e.trace, Path::new("/other"))
            .iter()
            .all(|f| !f.open));
    }

    fn f(file: &str, call: &str, vendor: bool) -> Frame {
        Frame {
            file: file.into(),
            line: 7,
            call: call.into(),
            vendor,
            open: !vendor,
        }
    }

    #[test]
    fn mask_hides_secrets_and_keeps_the_rest() {
        for (i, want) in [
            ("password=hunter2 failed", "password=*** failed"),
            (
                "{\"api_key\":\"abc123\",\"id\":4}",
                "{\"api_key\":\"***\",\"id\":4}",
            ),
            ("Authorization: Bearer abc.def", "Authorization: ***"),
            (
                "mysql://root:s3cr3t@127.0.0.1/db",
                "mysql://root:***@127.0.0.1/db",
            ),
            (
                "key sk_live_0123456789abcdef0123456789abcdef used",
                "key *** used",
            ),
            ("Undefined index: name", "Undefined index: name"),
        ] {
            assert_eq!(mask(i), want, "{i}");
        }
    }

    #[test]
    fn snippet_is_php_only_and_derives_conservative_starters() {
        assert!(tinker_snippet("Err", "x", "", &[], "go").is_none());
        let fr = [
            f("/s/vendor/x.php", "Illuminate\\Foo->bar()", true),
            f("/s/app/Http/C.php", "App\\Models\\Post->publish()", false),
        ];
        let s = tinker_snippet(
            "Illuminate\\Database\\Eloquent\\ModelNotFoundException",
            "No query results for model [App\\Models\\User] 5",
            "",
            &fr,
            "php",
        )
        .unwrap();
        assert!(s.contains("// Thrown at: /s/app/Http/C.php:7"));
        assert!(s.contains("\n\\App\\Models\\User::find(5);\n"));
        assert!(s.contains("\\App\\Models\\Post::query()->first();"));
        let multi = tinker_snippet(
            "E",
            "No query results for model [App\\Models\\User] 1, 2",
            "",
            &[],
            "php",
        )
        .unwrap();
        assert!(multi.contains("::find([1, 2]);"));
        // Hostile model names and ids never reach code.
        let evil = tinker_snippet(
            "E",
            "No query results for model [A\\B;system('x')] 5",
            "",
            &[],
            "php",
        )
        .unwrap();
        assert!(
            evil.lines()
                .filter(|l| !l.starts_with("//"))
                .all(|l| !l.contains("system")),
            "{evil}"
        );
        let evil = tinker_snippet(
            "E",
            "No query results for model [App\\U] 5);system('x'",
            "",
            &[],
            "php",
        )
        .unwrap();
        assert!(
            evil.lines()
                .filter(|l| !l.starts_with("//"))
                .all(|l| !l.contains("system")),
            "{evil}"
        );
    }

    #[test]
    fn snippet_comments_cannot_break_out_and_hide_secrets() {
        let s = tinker_snippet(
            "E\nsystem('x');",
            "boom ?> <?php evil(); password=hunter2\nrm -rf",
            "",
            &[],
            "php",
        )
        .unwrap();
        assert!(
            s.lines()
                .filter(|l| !l.is_empty())
                .all(|l| l.starts_with("//")),
            "{s}"
        );
        assert!(!s.contains("?>") && !s.contains("hunter2"), "{s}");
    }

    #[test]
    fn snippet_suggests_log_context_ids_as_comments_only() {
        let trace = "Payment failed {\"userId\":12,\"order_id\":99,\"exception\":\"x\"}";
        let s = tinker_snippet("RuntimeException", "Payment failed", trace, &[], "php").unwrap();
        assert!(s.contains("\n// \\App\\Models\\User::find(12);"), "{s}");
        assert!(s.contains("// \\App\\Models\\Order::find(99);"), "{s}");
        let q = tinker_snippet(
            "Illuminate\\Database\\QueryException",
            "SQLSTATE[42S02]: Base table",
            "",
            &[],
            "php",
        )
        .unwrap();
        assert!(q.contains("\\DB::connection()->getDatabaseName();"));
    }

    #[test]
    fn open_in_editor_refuses_paths_outside_the_root() {
        let root = Path::new("/srv/site");
        assert!(inside(root, "/srv/site/app/A.php"));
        assert!(!inside(root, "/srv/site/../etc/passwd"));
        assert!(!inside(root, "/srv/sitemap/a.php"));
        assert!(!inside(root, "/etc/passwd"));
        assert!(!inside(root, "relative/a.php"));
        assert!(!inside(Path::new(""), "/a.php"));
    }

    #[test]
    fn marks_round_trip_privately_and_reject_junk() {
        let p = std::env::temp_dir().join(format!("paddock-exc-{}.json", std::process::id()));
        let mut m = Marks::new();
        m.insert("abc".into(), ("ignored".into(), 3));
        save_marks(&p, &m).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(load_marks(&p), m);
        std::fs::write(&p, r#"{"x":{"s":"bogus"},"y":5}"#).unwrap();
        assert!(load_marks(&p).is_empty());
        let _ = std::fs::remove_file(&p);
    }

    const WP_LOG: &str = "[05-Dec-2026 10:12:01 UTC] PHP Warning:  Undefined variable $x in /srv/wp/wp-content/themes/t/functions.php on line 12\n[05-Dec-2026 10:12:02 UTC] PHP Deprecated:  Creation of dynamic property is deprecated in /srv/wp/a.php on line 3\n[05-Dec-2026 10:12:03 UTC] PHP Fatal error:  Uncaught Exception: boom 7 in /srv/wp/wp-content/plugins/p/p.php:20\nStack trace:\n#0 /srv/wp/wp-includes/plugin.php(517): p_hook()\n#1 {main}\n  thrown in /srv/wp/wp-content/plugins/p/p.php on line 20\n[05-Dec-2026 10:12:04 UTC] WordPress database error Table 'wp.wp_nope' doesn't exist for query SELECT * FROM wp_nope made by require('wp-blog-header.php'), wp()\n";

    #[test]
    fn wordpress_debug_log_yields_fatals_warnings_and_db_errors_but_not_deprecations() {
        let es = parse_php_log(WP_LOG);
        assert_eq!(es.len(), 3, "{es:?}");
        assert_eq!(
            (es[0].class.as_str(), es[0].level.as_str()),
            ("PHP Warning", "WARNING")
        );
        assert_eq!(es[0].message, "Undefined variable $x");
        assert_eq!(
            es[0].location,
            "/srv/wp/wp-content/themes/t/functions.php:12"
        );
        assert_eq!(
            (
                es[1].class.as_str(),
                es[1].message.as_str(),
                es[1].level.as_str()
            ),
            ("Exception", "boom 7", "CRITICAL")
        );
        assert_eq!(es[1].location, "/srv/wp/wp-content/plugins/p/p.php:20");
        assert!(es[1].trace.contains("#1 {main}") && es[1].trace.contains("thrown in"));
        let fr = frames(&es[1].location, &es[1].trace, Path::new("/srv/wp"));
        assert!(fr[0].open && !fr[0].vendor);
        assert_eq!(fr[1].line, 517);
        assert_eq!(es[2].class, "WordPress database error");
        assert!(es[2].message.contains("doesn't exist") && !es[2].message.contains("SELECT"));
        // timestamps are normalised to local YYYY-MM-DD HH:MM:SS so the sparkline can parse them
        assert!(parse_ts(&es[0].timestamp) > 0, "{}", es[0].timestamp);
        assert!(
            php_header("[2026-12-04 08:12:01] local.ERROR: x").is_none(),
            "Laravel lines are not PHP-log lines"
        );
    }

    #[test]
    fn numbers_do_not_split_a_group() {
        let a = Entry {
            class: "log.ERROR".into(),
            message: "Payment 4411 failed".into(),
            ..Default::default()
        };
        let b = Entry {
            class: "log.ERROR".into(),
            message: "Payment 9 failed".into(),
            ..Default::default()
        };
        assert_eq!(fingerprint("s", &a), fingerprint("s", &b));
    }

    #[test]
    fn go_panic_from_process_output_becomes_a_language_tagged_group() {
        let out =
            "panic: boom 7\n\ngoroutine 1 [running]:\nmain.main()\n\t/srv/gosite/main.go:9 +0x1\n";
        let mk = |n: &str| {
            let mut e =
                crate::langtrace::parse(&out.replace('7', n), Path::new("/srv/gosite")).remove(0);
            e.timestamp = "2026-12-05 10:00:00".into();
            e
        };
        assert!(record("go-test-site", Path::new("/srv/gosite"), mk("7")));
        assert!(
            !record("go-test-site", Path::new("/srv/gosite"), mk("8")),
            "digits do not split the group"
        );
        let v: Value = serde_json::from_str(&json()).unwrap();
        let row = v
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["site"] == "go-test-site")
            .unwrap();
        assert_eq!(
            (row["language"].as_str(), row["count"].as_u64()),
            (Some("go"), Some(2))
        );
        assert_eq!(row["frames"][0]["in_app"], true);
        assert_eq!(row["frames"][0]["file"], "/srv/gosite/main.go");
    }

    #[test]
    fn records_count_repeats_and_flag_new_groups_once() {
        let mk = || parse("[2026-12-04 08:00:00] local.ERROR: Boom 1 {\"a\":1}\n").remove(0);
        assert!(record("test-site-x", Path::new("/p"), mk()));
        assert!(!record("test-site-x", Path::new("/p"), mk()));
        let v: Value = serde_json::from_str(&json()).unwrap();
        let row = v
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["site"] == "test-site-x")
            .unwrap();
        assert_eq!(row["count"], 2);
    }

    fn sentry_ev(platform: &str, level: &str, kind: &str, ty: &str, value: &str) -> Value {
        json!({"kind": kind, "level": level, "platform": platform, "title": format!("{ty}: {value}"), "message": "",
            "timestamp_ms": 1_796_000_000_000u64,
            "exceptions": [{"type": ty, "value": value, "frames": [
                {"file": "/srv/app/handlers.py", "line": 12, "func": "charge", "in_app": true},
                {"file": "/usr/lib/python3/site-packages/flask/app.py", "line": 99, "func": "dispatch", "in_app": false}]}]})
    }

    #[test]
    fn sentry_events_become_language_aware_entries() {
        let e = entry_from_sentry(&sentry_ev(
            "python",
            "error",
            "error",
            "ValueError",
            "bad amount 42",
        ))
        .unwrap();
        assert_eq!(
            (
                e.class.as_str(),
                e.message.as_str(),
                e.level.as_str(),
                e.language
            ),
            ("ValueError", "bad amount 42", "ERROR", "python")
        );
        assert_eq!(e.location, "/srv/app/handlers.py:12");
        assert!(
            e.frames[1].vendor && !e.frames[0].vendor && e.frames.iter().all(|f| !f.open),
            "never an editor link: the site root is unknown"
        );
        assert!(e.trace.starts_with("#0 /srv/app/handlers.py(12): charge"));
        for (platform, lang) in [
            ("javascript", "node"),
            ("node", "node"),
            ("go", "go"),
            ("rust", "rust"),
            ("php", "php"),
            ("ruby", "ruby"),
            ("cobol", "other"),
            ("", "other"),
        ] {
            assert_eq!(
                entry_from_sentry(&sentry_ev(platform, "error", "error", "E", "m"))
                    .unwrap()
                    .language,
                lang,
                "{platform}"
            );
        }
        assert_eq!(
            entry_from_sentry(&sentry_ev("go", "fatal", "error", "E", "m"))
                .unwrap()
                .level,
            "CRITICAL"
        );
        assert_eq!(
            entry_from_sentry(&sentry_ev("go", "warning", "error", "E", "m"))
                .unwrap()
                .level,
            "WARNING"
        );
        assert!(entry_from_sentry(&sentry_ev("go", "info", "error", "E", "m")).is_none());
        assert!(entry_from_sentry(&sentry_ev("go", "error", "transaction", "E", "m")).is_none());
        // A message-only event (capture_message) still gets a class and text.
        let m = entry_from_sentry(&json!({"kind": "error", "level": "error", "platform": "go", "message": "disk full", "title": "disk full", "exceptions": []})).unwrap();
        assert_eq!(
            (m.class.as_str(), m.message.as_str()),
            ("sentry.ERROR", "disk full")
        );
    }

    #[test]
    fn sentry_alerts_are_capped_per_minute() {
        let t0 = std::time::Instant::now();
        assert!((0..SENTRY_ALERTS_PER_MIN).all(|_| sentry_alert_budget(t0)));
        assert!(!sentry_alert_budget(t0));
        assert!(sentry_alert_budget(t0 + Duration::from_secs(61)));
    }

    #[test]
    fn alert_cooldown_dedupes_then_expires() {
        let mut seen = HashMap::new();
        let t0 = std::time::Instant::now();
        assert!(should_alert(&mut seen, "a", t0));
        assert!(!should_alert(&mut seen, "a", t0 + Duration::from_secs(299)));
        assert!(
            should_alert(&mut seen, "b", t0 + Duration::from_secs(1)),
            "other failures are independent"
        );
        assert!(should_alert(&mut seen, "a", t0 + ALERT_COOLDOWN));
        for i in 0..(MAX_ALERT_KEYS * 2) {
            should_alert(&mut seen, &i.to_string(), t0);
        }
        assert!(seen.len() <= MAX_ALERT_KEYS, "bounded");
    }

    #[test]
    fn sentry_errors_group_alert_once_and_are_marked_source_sentry() {
        let sink = crate::dumps::Dumps::new();
        let site = "sentry-unit-site";
        let ev = |v: &str| {
            sentry_ev(
                "python",
                "error",
                "error",
                "KeyError",
                &format!("missing {v}"),
            )
        };
        ingest_sentry(Some(&sink), site, &ev("7"));
        ingest_sentry(Some(&sink), site, &ev("8")); // same failure, digits differ: cooled down
        let alerts = || {
            sink.snapshot()
                .into_iter()
                .filter(|p| p["type"] == "alert")
                .collect::<Vec<_>>()
        };
        assert_eq!(alerts().len(), 1, "{:?}", alerts());
        assert_eq!(
            (alerts()[0]["kind"].as_str(), alerts()[0]["site"].as_str()),
            (Some("exception"), Some(site))
        );
        assert!(alerts()[0]["title"]
            .as_str()
            .unwrap()
            .starts_with("New exception"));
        assert!(alerts()[0]["body"].as_str().unwrap().contains("KeyError"));
        // A warning is recorded but never interrupts.
        ingest_sentry(
            Some(&sink),
            site,
            &sentry_ev("python", "warning", "error", "UserWarning", "careful"),
        );
        assert_eq!(alerts().len(), 1);
        let v: Value = serde_json::from_str(&json()).unwrap();
        let rows: Vec<&Value> = v
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["site"] == site)
            .collect();
        assert_eq!(rows.len(), 2);
        let key = rows.iter().find(|r| r["class"] == "KeyError").unwrap();
        assert_eq!(
            (
                key["source"].as_str(),
                key["language"].as_str(),
                key["count"].as_u64()
            ),
            (Some("sentry"), Some("python"), Some(2))
        );
        // Laravel-log groups say so.
        assert!(record(
            "log-source-site",
            Path::new("/p"),
            parse("[2026-12-04 08:00:00] local.ERROR: Boom {\"a\":1}\n").remove(0)
        ));
        let v: Value = serde_json::from_str(&json()).unwrap();
        assert_eq!(
            v.as_array()
                .unwrap()
                .iter()
                .find(|r| r["site"] == "log-source-site")
                .unwrap()["source"],
            "log"
        );
    }
}
