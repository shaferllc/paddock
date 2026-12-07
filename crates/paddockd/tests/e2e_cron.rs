//! Cron monitor (ping endpoint, state file) and the general log tail's source
//! discovery, against a real `paddockd` in a sandbox.
#![cfg(unix)]

mod common;
use common::*;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use serde_json::Value;

/// One request to the viewer listener with raw extra header lines: (status, body).
fn req(sb: &Sandbox, method: &str, path: &str, headers: &str, body: &str) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", sb.ports.dumps)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n{headers}Content-Length: {}\r\n\r\n{body}",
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

const BROWSER: &str = "Sec-Fetch-Site: same-origin\r\n";

fn json_of(r: (u16, String)) -> Value {
    assert_eq!(r.0, 200, "{}", r.1);
    serde_json::from_str(&r.1).unwrap_or_else(|e| panic!("{e}: {}", r.1))
}

#[test]
fn ping_urls_record_runs_with_durations_and_stay_loopback_script_only() {
    let sb = Sandbox::new("cron");
    sb.start_daemon();
    // start -> success records a duration; a script (no Origin, no Sec-Fetch-*) is fine.
    assert_eq!(req(&sb, "GET", "/cron/ping/nightly/start", "", "").0, 200);
    std::thread::sleep(Duration::from_millis(1100));
    assert_eq!(
        req(&sb, "POST", "/cron/ping/nightly", "", "backed up 12 files").0,
        200
    );
    assert_eq!(
        req(
            &sb,
            "POST",
            "/cron/ping/nightly/fail",
            "",
            "login failed password=hunter2"
        )
        .0,
        200
    );

    let v = json_of(req(&sb, "GET", "/cron.json", BROWSER, ""));
    let job = v["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["id"] == "ping:nightly")
        .expect("job listed")
        .clone();
    assert_eq!(job["ping_fed"], true);
    assert_eq!(job["total"], 2);
    assert_eq!(job["streak"], 1, "the newest run failed: {job}");
    assert_eq!(job["last"]["status"], "failed");
    let runs = json_of(req(
        &sb,
        "GET",
        "/cron/runs.json?job=ping%3Anightly",
        BROWSER,
        "",
    ));
    let runs = runs["runs"].as_array().unwrap();
    assert_eq!(
        runs[0]["tail"], "login failed password=***",
        "secrets are masked before they are stored"
    );
    assert_eq!(runs[1]["status"], "ok");
    assert!(runs[1]["duration_ms"].as_u64().unwrap() >= 1000, "{runs:?}");
    assert_eq!(req(&sb, "GET", "/cron", BROWSER, "").0, 200);

    // State is persisted 0600.
    let file = sb.paddock_dir().join("state/cron.json");
    assert!(file.exists());
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // Refusals: bad slug, a browser (Origin / cross-site) cannot ping, and acting needs the token.
    assert_eq!(req(&sb, "GET", "/cron/ping/Bad%20Slug", "", "").0, 400);
    assert_eq!(req(&sb, "GET", "/cron/ping/ok/nonsense", "", "").0, 400);
    let origin = format!(
        "Origin: http://127.0.0.1:{}\r\nSec-Fetch-Site: same-origin\r\n",
        sb.ports.dumps
    );
    assert_eq!(req(&sb, "POST", "/cron/ping/nightly", &origin, "").0, 403);
    assert_eq!(
        req(
            &sb,
            "GET",
            "/cron/ping/nightly",
            "Sec-Fetch-Site: cross-site\r\n",
            ""
        )
        .0,
        403
    );
    assert_eq!(
        req(&sb, "POST", "/cron/ping/nightly", "", &"x".repeat(9000)).0,
        413
    );
    for p in ["/cron/run", "/cron/expect", "/cron/forget"] {
        let h = format!("Origin: http://127.0.0.1:{}\r\n{BROWSER}", sb.ports.dumps);
        assert_eq!(
            req(
                &sb,
                "POST",
                p,
                &h,
                "{\"job\":\"ping:nightly\",\"site\":\"x\"}"
            )
            .0,
            403,
            "{p} needs the token"
        );
    }
    assert_eq!(
        json_of(req(&sb, "GET", "/cron.json", BROWSER, ""))["jobs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // The history survives a hard restart.
    sb.kill9_daemon();
    sb.start_daemon();
    let again = json_of(req(&sb, "GET", "/cron.json", BROWSER, ""));
    assert_eq!(again["jobs"][0]["total"], 2, "{again}");
}

#[test]
fn log_sources_come_from_known_places_and_ids_never_become_paths() {
    let sb = Sandbox::new("logs");
    sb.start_daemon();
    let dir = sb.static_site("logsite", "<h1>x</h1>");
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "logsite"]);
    std::fs::create_dir_all(dir.join("log")).unwrap();
    std::fs::write(
        dir.join("log/app.log"),
        "{\"level\":\"error\",\"msg\":\"queue exploded\",\"time\":1796371201250}\n2026-12-04 08:00:00 INFO plain line\n",
    )
    .unwrap();
    // A symlink out of the project is never a source.
    std::fs::write(sb.root.join("outside.log"), "TOP SECRET\n").unwrap();
    std::os::unix::fs::symlink(sb.root.join("outside.log"), dir.join("log/escape.log")).unwrap();

    let src = json_of(req(&sb, "GET", "/logs/sources.json", BROWSER, ""));
    let ids: Vec<&str> = src["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"app:logsite/log/app.log"), "{ids:?}");
    assert!(!ids.iter().any(|i| i.contains("escape")), "{ids:?}");
    let tail = json_of(req(
        &sb,
        "GET",
        "/logs/tail.json?source=app%3Alogsite%2Flog%2Fapp.log",
        BROWSER,
        "",
    ));
    let lines = tail["lines"].as_array().unwrap();
    assert_eq!(
        (
            lines[0]["level"].as_str(),
            lines[0]["text"].as_str(),
            lines[0]["json"].as_bool()
        ),
        (Some("ERROR"), Some("queue exploded"), Some(true)),
        "{tail}"
    );
    assert_eq!(lines[1]["level"], "INFO");
    // Anything that is not an id from the list is unknown, whatever it looks like.
    for bad in [
        "../../etc/passwd",
        "/etc/passwd",
        "app:logsite/log/escape.log",
        "app:logsite/../../outside.log",
    ] {
        let r = req(
            &sb,
            "GET",
            &format!("/logs/tail.json?source={}", bad.replace('/', "%2F")),
            BROWSER,
            "",
        );
        assert_eq!(r.0, 404, "{bad}");
    }
    // Read-only, same-origin only.
    assert_eq!(req(&sb, "POST", "/logs/tail.json", BROWSER, "").0, 405);
    assert_eq!(
        req(
            &sb,
            "GET",
            "/logs/sources.json",
            "Sec-Fetch-Site: cross-site\r\n",
            ""
        )
        .0,
        403
    );
}
