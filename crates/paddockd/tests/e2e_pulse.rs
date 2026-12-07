//! Pulse and the page-speed audit against a real `paddockd` in a sandbox.
#![cfg(unix)]

mod common;
use common::*;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use serde_json::{json, Value};

/// One request to the dumps/viewer listener: (status, body).
fn viewer(
    sb: &Sandbox,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: &str,
) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", sb.ports.dumps)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    // Ingest is not a viewer path: a browser-shaped request is refused there.
    let fetch = if path == "/" {
        ""
    } else {
        "Sec-Fetch-Site: same-origin\r\n"
    };
    let tok = token
        .map(|t| format!("x-paddock-tinker: {t}\r\n"))
        .unwrap_or_default();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n{fetch}{tok}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        sb.ports.dumps,
        body.len()
    )
    .unwrap();
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (
        status,
        text.split("\r\n\r\n").nth(1).unwrap_or("").to_string(),
    )
}

fn json_of(r: (u16, String)) -> Value {
    assert_eq!(r.0, 200, "{}", r.1);
    serde_json::from_str(&r.1).unwrap_or_else(|e| panic!("{e}: {}", r.1))
}

#[test]
fn pulse_rolls_up_events_and_survives_a_restart() {
    let sb = Sandbox::new("pulse");
    sb.start_daemon();
    for (url, status, ms) in [("/a", 200, 10.0), ("/a", 200, 30.0), ("/b", 500, 900.0)] {
        let ev = json!({"type": "request", "site": "demo", "method": "GET", "url": url, "status": status, "time_ms": ms});
        let (st, _) = viewer(&sb, "POST", "/", None, &ev.to_string());
        assert!(st == 200 || st == 204, "ingest -> {st}");
    }
    let day = json_of(viewer(&sb, "GET", "/pulse.json?range=24h", None, ""));
    assert_eq!(day["sites"][0]["count"], 3, "{day}");
    assert_eq!(day["sites"][0]["status"]["5xx"], 1);
    assert_eq!(day["slowest"][0]["name"], "GET /b");
    assert_eq!(viewer(&sb, "GET", "/pulse", None, "").0, 200);

    // The minute flush writes a 0600 file; wait for it, then restart and read it back.
    let file = sb.paddock_dir().join("state/pulse.json");
    let t = std::time::Instant::now();
    while !file.exists() && t.elapsed() < Duration::from_secs(75) {
        std::thread::sleep(Duration::from_millis(500));
    }
    assert!(file.exists(), "pulse.json was not flushed within 75 s");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    sb.kill9_daemon();
    sb.start_daemon();
    let again = json_of(viewer(&sb, "GET", "/pulse.json?range=7d", None, ""));
    assert_eq!(again["sites"][0]["count"], 3, "{again}");
}

#[test]
fn page_speed_audit_runs_through_the_proxy_and_needs_the_token() {
    let sb = Sandbox::new("lh");
    sb.start_daemon();
    let html = "<!doctype html><html><head><script src=\"/app.js\"></script></head><body><img src=\"/x.png\"></body></html>";
    let dir = sb.static_site("speedy", html);
    std::fs::write(dir.join("app.js"), "console.log(1)").unwrap();
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "speedy"]);
    let token =
        std::fs::read_to_string(sb.root.join("r/paddock/tinker-token")).expect("token file");
    let body = json!({"site": "speedy", "path": "/"}).to_string();

    // No token: refused. Unknown site and a hostile path: refused with a message.
    assert_eq!(viewer(&sb, "POST", "/lighthouse/run", None, &body).0, 403);
    let bad = json_of(viewer(
        &sb,
        "POST",
        "/lighthouse/run",
        Some(token.trim()),
        &json!({"site": "nope"}).to_string(),
    ));
    assert_eq!(bad["ok"], false);
    let bad = json_of(viewer(
        &sb,
        "POST",
        "/lighthouse/run",
        Some(token.trim()),
        &json!({"site": "speedy", "path": "//evil.test/"}).to_string(),
    ));
    assert_eq!(bad["ok"], false);

    let run = json_of(viewer(
        &sb,
        "POST",
        "/lighthouse/run",
        Some(token.trim()),
        &body,
    ));
    assert_eq!(run["ok"], true, "{run}\n{}", sb.log_tail());
    let r = &run["run"];
    let ids: Vec<&str> = r["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["id"].as_str())
        .collect();
    for want in ["viewport", "title", "blocking_scripts", "img_alt", "csp"] {
        assert!(ids.contains(&want), "{want} missing from {ids:?}");
    }
    assert!(r["score"].as_u64().unwrap() < 100);
    assert_eq!(r["assets"]["js"]["count"], 1);
    assert!(r["assets"]["js"]["bytes"].as_u64().unwrap() > 0, "{r}");

    // Second run: history of two, the newer one carries a diff.
    json_of(viewer(
        &sb,
        "POST",
        "/lighthouse/run",
        Some(token.trim()),
        &body,
    ));
    let h = json_of(viewer(&sb, "GET", "/lighthouse.json", None, ""));
    assert_eq!(h["runs"]["speedy"].as_array().unwrap().len(), 2);
    assert_eq!(h["runs"]["speedy"][0]["diff"]["score"], 0.0);
    assert!(h["runs"]["speedy"][1]["diff"].is_null());
    assert_eq!(h["sites"][0], "speedy");
}
