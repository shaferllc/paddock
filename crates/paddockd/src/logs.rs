//! Live log tail: `http://127.0.0.1:9912/logs`. Read-only view of
//!
//! * each linked site's newest `storage/logs/laravel*.log` (`site:`),
//! * the daemon's php-fpm master logs (`fpm:`),
//! * the logs of processes Paddock supervises (`proc:`: dev server, queue worker,
//!   scheduler, Reverb) and the daemon's own log (`daemon:`),
//! * the newest [`PER_SITE`] `*.log` / `*.jsonl` files a project keeps in `log/`,
//!   `logs/`, `storage/logs/` or `tmp/` (`app:`, Node, Python, Ruby, anything),
//!
//! polled by the page with a byte offset. Plain-text sources get timestamp, level
//! and JSON-lines detection ([`json_line`]); every line is secret-masked.
//!
//! The request names a source *id*, never a path: ids are re-derived from the
//! site config, `~/.paddock/logs` and `~/.paddock/php/*/fpm-*/fpm.log` on every
//! discovery, and app log files must canonicalize to inside their site's root (a
//! symlink out is dropped), so nothing outside those known log locations can be
//! read. Paddock serves sites itself, so there are no nginx logs to offer.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use hyper::body::Incoming;
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{json, Value};

use crate::dumps::DumpsBody;
use crate::tinker::{reply, same_origin};

const PAGE: &str = include_str!("logs.html");
/// Entries returned per poll; the page keeps its own bounded buffer.
const MAX_ENTRIES: usize = 500;
const MAX_TEXT: usize = 4000;

pub fn handles(path: &str) -> bool {
    path == "/logs" || path.starts_with("/logs/")
}

const PER_SITE: usize = 3;
const MAX_MERGE: usize = 8;
const APP_LOG_DIRS: [&str; 7] = ["log", "logs", "storage/logs", "tmp", "wp-content", "web/app", "wordpress/wp-content"];

/// `wp-content/debug.log` (Bedrock: `web/app/debug.log`): PHP's error-log format.
pub(crate) fn is_wp_debug_log(file: &Path, root: &Path) -> bool {
    let Ok(root) = root.canonicalize() else { return false };
    let rel = file.strip_prefix(&root).or_else(|_| file.strip_prefix(root.as_path())).unwrap_or(file);
    file.file_name().is_some_and(|n| n == "debug.log")
        && ["wp-content", "web/app", "wordpress/wp-content"].iter().any(|d| rel.parent().is_some_and(|p| p == Path::new(d)))
}
pub(crate) const PROC_LOGS: [(&str, &str); 4] = [("dev", "dev server"), ("queue", "queue worker"), ("schedule", "scheduler"), ("reverb", "Reverb")];
/// Discovery walks a few directories per site; the tail polls reuse it for this long.
const SOURCES_TTL: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq)]
struct Line {
    ts: String,
    level: String,
    text: String,
    /// Unix milliseconds, when the timestamp could be understood (for the merged view).
    t: Option<i64>,
    json: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Laravel,
    Fpm,
    /// PHP's error-log format: WordPress `wp-content/debug.log`.
    Php,
    /// Anything else: timestamps, levels and JSON lines are detected per line.
    Plain,
}

#[derive(Clone)]
struct Source {
    id: String,
    label: String,
    kind: Kind,
    path: PathBuf,
}

/// `[04-Dec-2026 08:12:01] WARNING: msg` → (timestamp, level, msg).
fn fpm_header(line: &str) -> Option<(&str, &str, &str)> {
    let rest = line.strip_prefix('[')?;
    let (ts, rest) = rest.split_once("] ")?;
    if !ts.as_bytes().first()?.is_ascii_digit() {
        return None;
    }
    let (level, msg) = rest.split_once(": ")?;
    (!level.is_empty() && level.bytes().all(|b| b.is_ascii_uppercase())).then_some((ts, level, msg))
}

/// A timestamp in any of the shapes logs use, as unix milliseconds.
fn parse_ts(raw: &str) -> Option<i64> {
    use chrono::{DateTime, Local, NaiveDateTime, TimeZone};
    let s = raw.trim().trim_matches(|c| c == '[' || c == ']').replace(',', ".");
    if s.is_empty() || s.len() > 40 {
        return None;
    }
    if let Ok(d) = DateTime::parse_from_rfc3339(&s) {
        return Some(d.timestamp_millis());
    }
    if let Ok(d) = DateTime::parse_from_str(&s, "%Y-%m-%d %H:%M:%S%.f %z") {
        return Some(d.timestamp_millis());
    }
    for f in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f", "%d-%b-%Y %H:%M:%S", "%Y/%m/%d %H:%M:%S"] {
        if let Ok(n) = NaiveDateTime::parse_from_str(&s, f) {
            return Local.from_local_datetime(&n).earliest().map(|d| d.timestamp_millis());
        }
    }
    let n: f64 = s.parse().ok().filter(|n: &f64| n.is_finite())?;
    // Epoch seconds, milliseconds or microseconds.
    match n {
        n if (1e9..1e11).contains(&n) => Some((n * 1000.0) as i64),
        n if (1e11..1e14).contains(&n) => Some(n as i64),
        n if (1e14..1e17).contains(&n) => Some((n / 1000.0) as i64),
        _ => None,
    }
}

/// `warn` / `ERR` / `fatal` ... -> the names the page ranks (DEBUG INFO NOTICE WARNING ERROR CRITICAL).
fn norm_level(s: &str) -> String {
    match s.trim().to_ascii_lowercase().as_str() {
        "trace" | "debug" | "dbg" | "verbose" | "finest" | "fine" => "DEBUG".into(),
        "info" | "information" | "informational" | "log" => "INFO".into(),
        "notice" => "NOTICE".into(),
        "warn" | "warning" => "WARNING".into(),
        "err" | "error" | "severe" => "ERROR".into(),
        "fatal" | "crit" | "critical" | "panic" | "emerg" | "emergency" | "alert" => "CRITICAL".into(),
        other => other.chars().take(8).collect::<String>().to_uppercase(),
    }
}

/// pino/bunyan numeric levels.
fn num_level(n: i64) -> &'static str {
    match n {
        ..=29 => "DEBUG",
        30..=39 => "INFO",
        40..=49 => "WARNING",
        50..=59 => "ERROR",
        _ => "CRITICAL",
    }
}

/// One JSON-lines record (`{"level":"error","msg":"...","time":...}`): winston, pino,
/// bunyan, structlog, Rails lograge, zap and friends. Level, message and time are
/// pulled out; remaining scalar fields are appended as `key=value`.
fn json_line(l: &str) -> Option<Line> {
    let t = l.trim();
    if !t.starts_with('{') || !t.ends_with('}') {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(t).ok()?;
    let o = v.as_object()?;
    const LEVEL: [&str; 6] = ["level", "severity", "lvl", "levelname", "log_level", "@level"];
    const MSG: [&str; 5] = ["msg", "message", "@message", "text", "event"];
    const TIME: [&str; 7] = ["time", "timestamp", "ts", "@timestamp", "asctime", "datetime", "t"];
    let pick = |keys: &'static [&'static str]| keys.iter().find_map(|k| o.get(*k).map(|v| (*k, v)));
    let level = match pick(&LEVEL).map(|(_, v)| v).or_else(|| o.get("log").and_then(|l| l.get("level"))) {
        Some(serde_json::Value::String(s)) => norm_level(s),
        Some(serde_json::Value::Number(n)) => n.as_i64().map_or("LOG", num_level).to_string(),
        _ => "LOG".into(),
    };
    let (mut used, mut text) = (vec![], String::new());
    if let Some((k, v)) = pick(&MSG) {
        used.push(k);
        text = v.as_str().map_or_else(|| v.to_string(), str::to_string);
    } else if let Some(e) = o.get("error").and_then(|e| e.get("message").and_then(|m| m.as_str()).or_else(|| e.as_str())) {
        used.push("error");
        text = e.to_string();
    }
    let (mut ts, mut t_ms) = (String::new(), None);
    if let Some((k, v)) = pick(&TIME) {
        used.push(k);
        let raw = v.as_str().map_or_else(|| v.to_string(), str::to_string);
        t_ms = parse_ts(&raw);
        ts = match (t_ms, v.is_number()) {
            (Some(ms), true) => chrono::DateTime::from_timestamp_millis(ms)
                .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S").to_string())
                .unwrap_or(raw),
            _ => raw,
        };
    }
    let mut extra = String::new();
    for (k, v) in o {
        if used.contains(&k.as_str()) || LEVEL.contains(&k.as_str()) || matches!(k.as_str(), "pid" | "hostname" | "v" | "log") || extra.len() > 300 {
            continue;
        }
        match v {
            serde_json::Value::String(_) | serde_json::Value::Number(_) | serde_json::Value::Bool(_) => {
                extra.push_str(&format!(" {k}={}", v.as_str().map_or_else(|| v.to_string(), str::to_string)));
            }
            _ => {}
        }
    }
    if text.is_empty() && extra.is_empty() {
        text = t.to_string();
    }
    let text: String = format!("{text}{extra}").trim().chars().take(MAX_TEXT).collect();
    Some(Line { ts, level, text, t: t_ms, json: true })
}

/// A plain-text log line: leading timestamp (ISO, `YYYY-MM-DD HH:MM:SS[,ms]`, ...),
/// a level word near the start, or logfmt `level=warn`. Unknown level is `LOG`.
fn plain_line(l: &str) -> Line {
    if let Some(j) = json_line(l) {
        return j;
    }
    let mut it = l.split_whitespace();
    let (t1, t2) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
    let (mut ts, mut t_ms, mut rest) = (String::new(), None, l);
    for (cand, words) in [(t1.to_string(), 1), (format!("{t1} {t2}"), 2)] {
        if let Some(ms) = parse_ts(&cand) {
            (ts, t_ms) = (cand.trim_matches(|c| c == '[' || c == ']').replace(',', "."), Some(ms));
            let mut r = l.trim_start();
            for _ in 0..words {
                r = r.trim_start().split_once(char::is_whitespace).map_or("", |(_, x)| x);
            }
            rest = r.trim_start();
            break;
        }
    }
    let head: String = rest.chars().take(120).collect();
    let level = head
        .find("level=")
        .map(|i| norm_level(head[i + 6..].split(|c: char| !c.is_ascii_alphabetic()).next().unwrap_or("")))
        .or_else(|| {
            head.split(|c: char| !c.is_ascii_alphabetic()).find_map(|w| {
                matches!(w, "TRACE" | "DEBUG" | "INFO" | "NOTICE" | "WARN" | "WARNING" | "ERROR" | "FATAL" | "CRITICAL" | "PANIC").then(|| norm_level(w))
            })
        })
        .unwrap_or_else(|| "LOG".into());
    Line { ts, level, text: rest.chars().take(MAX_TEXT).collect(), t: t_ms, json: false }
}

/// Group raw log text into entries; continuation lines (stack traces) join the
/// entry above them. Lines before the first header are dropped (plain text keeps
/// them: every non-indented line is its own entry).
fn parse(text: &str, kind: Kind) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::new();
    for l in text.lines() {
        let head = match kind {
            Kind::Laravel => crate::exceptions::header(l),
            Kind::Fpm => fpm_header(l),
            Kind::Plain | Kind::Php => None,
        };
        if kind == Kind::Php {
            if let Some((ts, level, rest)) = crate::exceptions::php_header(l) {
                out.push(Line { t: parse_ts(&ts), ts, level: level.to_string(), text: rest.chars().take(MAX_TEXT).collect(), json: false });
                continue;
            }
        }
        let cont = kind == Kind::Plain && l.starts_with(char::is_whitespace) && !out.is_empty();
        if let Some((ts, level, rest)) = head {
            out.push(Line { ts: ts.to_string(), level: level.to_string(), text: rest.chars().take(MAX_TEXT).collect(), t: parse_ts(ts), json: false });
        } else if kind == Kind::Plain && !cont {
            if !l.trim().is_empty() {
                out.push(plain_line(l));
            }
        } else if let Some(last) = out.last_mut() {
            if last.text.chars().count() < MAX_TEXT {
                last.text.push('\n');
                last.text.extend(l.chars().take(MAX_TEXT));
            }
        }
    }
    if out.len() > MAX_ENTRIES {
        out.drain(..out.len() - MAX_ENTRIES);
    }
    out
}

/// The newest [`PER_SITE`] log files in a project's usual log directories, as
/// `(path relative to the root, canonical path)`. Only files whose canonical path is
/// inside the canonical root count, so a `log -> /var/log` symlink or a symlinked
/// file contributes nothing.
pub(crate) fn app_logs(root: &Path, skip: Option<&Path>) -> Vec<(String, PathBuf)> {
    let Ok(root) = root.canonicalize() else { return vec![] };
    let skip = skip.and_then(|p| p.canonicalize().ok());
    let mut found: Vec<(std::time::SystemTime, String, PathBuf)> = Vec::new();
    for d in APP_LOG_DIRS {
        let Ok(dir) = root.join(d).canonicalize() else { continue };
        if !dir.starts_with(&root) {
            continue;
        }
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !(name.ends_with(".log") || name.ends_with(".jsonl") || name.ends_with(".ndjson")) {
                continue;
            }
            let Ok(path) = e.path().canonicalize() else { continue };
            let Ok(meta) = path.metadata() else { continue };
            if !path.starts_with(&root) || !meta.is_file() || skip.as_ref() == Some(&path) || found.iter().any(|f| f.2 == path) {
                continue;
            }
            let rel = path.strip_prefix(&root).map(|r| r.to_string_lossy().into_owned()).unwrap_or(name);
            found.push((meta.modified().unwrap_or(std::time::UNIX_EPOCH), rel, path));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    found.into_iter().take(PER_SITE).map(|(_, rel, p)| (rel, p)).collect()
}

fn sources() -> Vec<Source> {
    let mut out = Vec::new();
    let sites = paddock_core::paths::local_config(None)
        .ok()
        .and_then(|p| paddock_core::config::LocalConfig::load(&p).ok())
        .map(|cfg| paddock_core::sites::resolve(&cfg))
        .unwrap_or_default();
    for s in sites {
        let laravel = crate::exceptions::newest_log(&s.path);
        if let Some(path) = laravel.clone() {
            out.push(Source { id: format!("site:{}", s.name), label: format!("{} · laravel", s.name), kind: Kind::Laravel, path });
        }
        for (rel, path) in app_logs(&s.path, laravel.as_deref()) {
            let kind = if is_wp_debug_log(&path, &s.path) { Kind::Php } else { Kind::Plain };
            out.push(Source { id: format!("app:{}/{rel}", s.name), label: format!("{} · {rel}", s.name), kind, path });
        }
        if let (Ok(logs), false) = (paddock_core::paths::logs_dir(None), s.name.contains(['/', '\\'])) {
            for (suffix, what) in PROC_LOGS {
                let path = logs.join(format!("{}-{suffix}.log", s.name));
                if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
                    out.push(Source { id: format!("proc:{}/{suffix}", s.name), label: format!("{} · {what}", s.name), kind: Kind::Plain, path });
                }
            }
        }
    }
    if let Ok(path) = paddock_core::paths::logs_dir(None).map(|d| d.join("paddockd.err.log")) {
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            out.push(Source { id: "daemon:paddockd".into(), label: "Paddock daemon".into(), kind: Kind::Plain, path });
        }
    }
    let php = paddock_core::paths::paddock_dir(None).map(|d| d.join("php")).ok();
    for key in php.iter().flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten()) {
        for pool in std::fs::read_dir(key.path()).into_iter().flatten().flatten() {
            let (k, p) = (key.file_name().to_string_lossy().into_owned(), pool.file_name().to_string_lossy().into_owned());
            let log = pool.path().join("fpm.log");
            if p.starts_with("fpm-") && log.is_file() {
                out.push(Source { id: format!("fpm:{k}/{p}"), label: format!("php-fpm · {p}"), kind: Kind::Fpm, path: log });
            }
        }
    }
    out
}

/// [`sources`], reused for a few seconds: every tail poll needs the list to resolve an id.
fn cached_sources() -> Vec<Source> {
    static CACHE: Mutex<Option<(Instant, Vec<Source>)>> = Mutex::new(None);
    let mut g = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    match &*g {
        Some((at, v)) if at.elapsed() < SOURCES_TTL => v.clone(),
        _ => {
            let v = sources();
            *g = Some((Instant::now(), v.clone()));
            v
        }
    }
}

pub async fn handle(req: Request<Incoming>) -> Response<DumpsBody> {
    let hdr = |n: &str| req.headers().get(n).and_then(|v| v.to_str().ok()).map(str::to_string);
    if !same_origin(hdr("host").as_deref(), hdr("origin").as_deref(), crate::dumps::port()) {
        return reply(StatusCode::FORBIDDEN, "text/plain", "forbidden");
    }
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    if method != Method::GET {
        return reply(StatusCode::METHOD_NOT_ALLOWED, "text/plain", "read-only");
    }
    let query = req.uri().query().unwrap_or("").to_string();
    if path == "/logs" {
        return reply(StatusCode::OK, "text/html; charset=utf-8", PAGE);
    }
    let body = tokio::task::spawn_blocking(move || route(&path, &query)).await.unwrap_or(None);
    match body {
        Some(v) => reply(StatusCode::OK, "application/json", &v.to_string()),
        None => reply(StatusCode::NOT_FOUND, "application/json", "{\"error\":\"unknown log source\"}"),
    }
}

fn route(path: &str, query: &str) -> Option<Value> {
    let srcs = cached_sources();
    match path {
        "/logs/sources.json" => Some(json!({
            "sources": srcs.iter().map(|s| json!({"id": s.id, "label": s.label})).collect::<Vec<_>>(),
            "notes": ["nginx: Paddock serves sites itself, so there is no nginx log to tail."],
            "max_merge": MAX_MERGE,
        })),
        "/logs/tail.json" => {
            let param = |n: &str| {
                query.split('&').find_map(|kv| {
                    let (k, v) = kv.split_once('=')?;
                    (k == n).then(|| percent_encoding::percent_decode_str(v).decode_utf8_lossy().into_owned())
                })
            };
            let src = srcs.iter().find(|s| Some(s.id.as_str()) == param("source").as_deref())?;
            let after = param("after").and_then(|a| a.parse::<u64>().ok());
            let (text, next, _) = crate::exceptions::read_new(&src.path, after).unwrap_or((String::new(), after.unwrap_or(0), false));
            let lines: Vec<Value> = parse(&text, src.kind)
                .into_iter()
                .map(|l| json!({"ts": l.ts, "level": l.level, "text": crate::cron::mask_tail(&l.text), "t": l.t, "json": l.json}))
                .collect();
            Some(json!({"lines": lines, "next": next, "reset": after.is_some_and(|a| a > next)}))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn laravel_entries_keep_their_stack_lines() {
        let t = "[2026-12-04 08:00:00] local.ERROR: Boom {\"a\":1}\n#0 /x.php(1): f()\n[2026-12-04 08:00:01] local.INFO: ok\n";
        let l = parse(t, Kind::Laravel);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].level, "ERROR");
        assert!(l[0].text.contains("#0 /x.php(1)"));
        assert_eq!(l[1].level, "INFO");
    }

    #[test]
    fn wordpress_debug_log_lines_get_levels_and_keep_their_stack_traces() {
        let text = "[05-Dec-2026 10:12:03 UTC] PHP Fatal error:  Uncaught Exception: boom in /w/p.php:20\nStack trace:\n#0 {main}\n[05-Dec-2026 10:12:04 UTC] PHP Warning:  careful in /w/q.php on line 3\n";
        let lines = parse(text, Kind::Php);
        assert_eq!(lines.len(), 2);
        assert_eq!((lines[0].level.as_str(), lines[1].level.as_str()), ("CRITICAL", "WARNING"));
        assert!(lines[0].text.contains("Stack trace:") && lines[0].t.is_some());
        let root = std::env::temp_dir().join(format!("pdk-wplog-{}", std::process::id()));
        std::fs::create_dir_all(root.join("wp-content")).unwrap();
        std::fs::write(root.join("wp-content/debug.log"), "x").unwrap();
        let found = app_logs(&root, None);
        assert!(found.iter().any(|(rel, p)| rel == "wp-content/debug.log" && is_wp_debug_log(p, &root)), "{found:?}");
        assert!(!is_wp_debug_log(&root.join("tmp/debug.log"), &root));
    }

    #[test]
    fn fpm_lines_parse_and_noise_before_a_header_is_dropped() {
        let t = "garbage\n[04-Dec-2026 08:12:01] WARNING: [pool www] child 9 said into stderr: \"x\"\n[04-Dec-2026 08:12:02] NOTICE: ready\n";
        let l = parse(t, Kind::Fpm);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].level, "WARNING");
        assert_eq!(l[1].text, "ready");
    }

    #[test]
    fn json_lines_yield_level_message_and_time() {
        let l = json_line(r#"{"level":"error","message":"db down","timestamp":"2026-12-04T08:00:01.250Z","retries":3,"ctx":{"a":1}}"#).unwrap();
        assert_eq!((l.level.as_str(), l.text.as_str(), l.ts.as_str()), ("ERROR", "db down retries=3", "2026-12-04T08:00:01.250Z"));
        assert_eq!(l.t, Some(1_796_371_201_250));
        // pino: numeric level and epoch-ms time.
        let l = json_line(r#"{"level":50,"time":1796371201250,"pid":9,"hostname":"h","msg":"boom"}"#).unwrap();
        assert_eq!((l.level.as_str(), l.text.as_str(), l.t), ("ERROR", "boom", Some(1_796_371_201_250)));
        assert_eq!(json_line(r#"{"level":30,"msg":"hi"}"#).unwrap().level, "INFO");
        assert_eq!(json_line(r#"{"level":60,"msg":"x"}"#).unwrap().level, "CRITICAL");
        // structlog / python-json-logger / zap spellings.
        assert_eq!(json_line(r#"{"levelname":"WARNING","event":"slow","@timestamp":"2026-12-04T08:00:00+00:00"}"#).unwrap().level, "WARNING");
        assert_eq!(json_line(r#"{"severity":"fatal","msg":"x"}"#).unwrap().level, "CRITICAL");
        assert_eq!(json_line(r#"{"log":{"level":"debug"},"message":"m"}"#).unwrap().level, "DEBUG");
        // No known keys: level LOG, the record itself is the text.
        let l = json_line(r#"{"a":[1]}"#).unwrap();
        assert_eq!((l.level.as_str(), l.text.as_str()), ("LOG", r#"{"a":[1]}"#));
        for not in ["plain text", "{broken", "[1,2]", "{\"a\":1} trailing"] {
            assert!(json_line(not).is_none(), "{not}");
        }
    }

    #[test]
    fn plain_lines_get_timestamp_level_and_json() {
        let t = "2026-12-04 08:00:00,123 - app - ERROR - payment failed\n  File \"x.py\", line 3\nTraceback tail\n[2026-12-04T08:00:02Z] [WARN] slow query\nE, [2026-12-04T08:00:03.1 #9] ERROR -- : rails boom\nts=1 level=warn msg=x\n{\"level\":\"info\",\"msg\":\"j\"}\nlistening on :3000\n";
        let l = parse(t, Kind::Plain);
        assert_eq!(l.len(), 7, "{l:?}");
        assert_eq!((l[0].level.as_str(), l[0].ts.as_str(), l[0].text.as_str()), ("ERROR", "2026-12-04 08:00:00.123", "- app - ERROR - payment failed\n  File \"x.py\", line 3"));
        assert!(l[0].t.is_some());
        assert_eq!((l[1].level.as_str(), l[1].text.as_str()), ("LOG", "Traceback tail"));
        assert_eq!((l[2].level.as_str(), l[2].ts.as_str()), ("WARNING", "2026-12-04T08:00:02Z"));
        assert_eq!(l[3].level, "ERROR");
        assert_eq!(l[4].level, "WARNING");
        assert!(l[5].json && l[5].level == "INFO");
        assert_eq!((l[6].level.as_str(), l[6].t), ("LOG", None));
        // Timestamps in the shapes the other sources use.
        assert_eq!(parse_ts("04-Dec-2026 08:12:01").is_some(), true);
        assert_eq!(parse_ts("1796371201"), Some(1_796_371_201_000));
        assert_eq!(parse_ts("1796371201.5"), Some(1_796_371_201_500));
        assert!(parse_ts("hello").is_none() && parse_ts("").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn app_log_discovery_stays_inside_the_site_root() {
        use std::os::unix::fs::symlink;
        let base = std::env::temp_dir().join(format!("paddock-logs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (root, outside) = (base.join("site"), base.join("outside"));
        for d in ["log", "logs", "storage/logs", "tmp", "other"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.log"), "TOP SECRET").unwrap();
        // Files: three real ones plus noise, then escapes.
        for (i, f) in ["log/development.log", "logs/app.log", "tmp/debug.log", "log/old.log", "log/notes.txt", "other/hidden.log", "storage/logs/laravel.log", "log/extra.log"].iter().enumerate() {
            let p = root.join(f);
            std::fs::write(&p, "x").unwrap();
            let t = std::time::SystemTime::now() - Duration::from_secs(1000 - 100 * i as u64);
            std::fs::File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
        }
        symlink(outside.join("secret.log"), root.join("log/evil.log")).unwrap();
        symlink(&outside, root.join("logs/linkdir")).unwrap();
        std::fs::remove_dir_all(root.join("tmp")).unwrap();
        symlink(&outside, root.join("tmp")).unwrap();
        let found = app_logs(&root, Some(&root.join("storage/logs/laravel.log")));
        let root = root.canonicalize().unwrap();
        assert!(found.len() <= PER_SITE && !found.is_empty(), "{found:?}");
        for (rel, p) in &found {
            assert!(p.starts_with(&root), "{p:?} escaped the root");
            assert!(!rel.contains("evil") && !rel.contains("secret") && !rel.contains("hidden") && !rel.ends_with(".txt") && !rel.contains("laravel"), "{rel}");
        }
        // Newest three, newest first: extra (7), old (3), app (1); development (0) is cut.
        let rels: Vec<&str> = found.iter().map(|f| f.0.as_str()).collect();
        assert_eq!(rels, ["log/extra.log", "log/old.log", "logs/app.log"]);
        // A root that does not exist has no logs.
        assert!(app_logs(&base.join("nope"), None).is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn output_is_bounded() {
        let t: String = (0..2000).map(|i| format!("[04-Dec-2026 08:12:01] NOTICE: n{i}\n")).collect();
        assert_eq!(parse(&t, Kind::Fpm).len(), MAX_ENTRIES);
    }
}
