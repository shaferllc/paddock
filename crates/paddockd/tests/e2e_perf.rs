//! Cost guards: with 120 linked sites every viewer GET feed must answer inside a generous
//! budget (a regression guard against per-site subprocesses or unbounded scans, not a benchmark;
//! `scripts/bench-feeds.sh` has the real numbers), and the daemon must start quickly.
#![cfg(unix)]

mod common;
use common::*;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

const SITES: usize = 120;
/// Per feed. Real cost is tens of ms; this only has to survive a loaded CI box.
const FEED_BUDGET: Duration = Duration::from_millis(1500);

fn feed(sb: &Sandbox, path: &str) -> (u16, Duration) {
    let t = Instant::now();
    let mut s = TcpStream::connect(("127.0.0.1", sb.ports.dumps)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nSec-Fetch-Site: same-origin\r\n\r\n",
        sb.ports.dumps
    )
    .unwrap();
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw);
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (status, t.elapsed())
}

#[test]
fn every_feed_answers_inside_its_budget_with_120_sites() {
    let sb = Sandbox::new("perf");
    let up = sb.start_daemon();
    for i in 0..SITES {
        let dir = sb.static_site(&format!("p{i}"), "<h1>hi</h1>");
        std::fs::create_dir_all(dir.join("storage/logs")).unwrap();
        std::fs::write(
            dir.join("storage/logs/laravel.log"),
            "[2026-12-04 08:12:01] local.ERROR: boom {\"exception\":\"[object] (Error(code: 0): x at /a.php:1)\\n[stacktrace]\\n#0 {main}\\n\"}\n",
        )
        .unwrap();
        sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", &format!("p{i}")]);
    }
    assert!(up < Duration::from_secs(20), "daemon took {up:?} to start");
    let mut slow = Vec::new();
    for f in [
        "exceptions",
        "requests",
        "timeline",
        "pulse",
        "database/instances",
        "redis/instances",
        "logs/sources",
        "processes",
        "frontend",
        "api",
        "outbound",
        "performance",
        "mocks",
        "webhooks",
        "flags",
        "cron",
    ] {
        let path = format!("/{f}.json");
        // Second call: the first may build a cache, which is allowed to cost more.
        feed(&sb, &path);
        let (status, took) = feed(&sb, &path);
        assert_eq!(status, 200, "{path}");
        if took > FEED_BUDGET {
            slow.push(format!("{path} {took:?}"));
        }
    }
    assert!(slow.is_empty(), "feeds over {FEED_BUDGET:?}: {slow:?}");
}
