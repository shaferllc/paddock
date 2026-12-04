//! Live log tail: `http://127.0.0.1:9912/logs`. Read-only view of each linked
//! site's newest `storage/logs/laravel*.log` and the daemon's php-fpm master
//! logs, polled by the page with a byte offset.
//!
//! The request names a source *id*, never a path: ids are re-derived from the
//! site config and `~/.paddock/php/*/fpm-*/fpm.log` on every call, so nothing
//! outside those known log locations can be read. Paddock serves sites itself,
//! so there are no nginx logs to offer.

use std::path::PathBuf;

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

#[derive(Debug, PartialEq)]
struct Line {
    ts: String,
    level: String,
    text: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Laravel,
    Fpm,
}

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

/// Group raw log text into entries; continuation lines (stack traces) join the
/// entry above them. Lines before the first header are dropped.
fn parse(text: &str, kind: Kind) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::new();
    for l in text.lines() {
        let head = match kind {
            Kind::Laravel => crate::exceptions::header(l),
            Kind::Fpm => fpm_header(l),
        };
        if let Some((ts, level, rest)) = head {
            out.push(Line { ts: ts.to_string(), level: level.to_string(), text: rest.chars().take(MAX_TEXT).collect() });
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

fn sources() -> Vec<Source> {
    let mut out = Vec::new();
    let sites = paddock_core::paths::local_config(None)
        .ok()
        .and_then(|p| paddock_core::config::LocalConfig::load(&p).ok())
        .map(|cfg| paddock_core::sites::resolve(&cfg))
        .unwrap_or_default();
    for s in sites {
        if let Some(path) = crate::exceptions::newest_log(&s.path) {
            out.push(Source { id: format!("site:{}", s.name), label: format!("{} · laravel", s.name), kind: Kind::Laravel, path });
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
    let srcs = sources();
    match path {
        "/logs/sources.json" => Some(json!({
            "sources": srcs.iter().map(|s| json!({"id": s.id, "label": s.label})).collect::<Vec<_>>(),
            "notes": ["nginx: Paddock serves sites itself, so there is no nginx log to tail."],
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
            let lines: Vec<Value> =
                parse(&text, src.kind).into_iter().map(|l| json!({"ts": l.ts, "level": l.level, "text": l.text})).collect();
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
    fn fpm_lines_parse_and_noise_before_a_header_is_dropped() {
        let t = "garbage\n[04-Dec-2026 08:12:01] WARNING: [pool www] child 9 said into stderr: \"x\"\n[04-Dec-2026 08:12:02] NOTICE: ready\n";
        let l = parse(t, Kind::Fpm);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].level, "WARNING");
        assert_eq!(l[1].text, "ready");
    }

    #[test]
    fn output_is_bounded() {
        let t: String = (0..2000).map(|i| format!("[04-Dec-2026 08:12:01] NOTICE: n{i}\n")).collect();
        assert_eq!(parse(&t, Kind::Fpm).len(), MAX_ENTRIES);
    }
}
