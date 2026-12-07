//! The Processes tool against a real `paddockd` in a sandbox.
#![cfg(unix)]

mod common;
use common::*;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// One request to the viewer listener: (status, body).
fn viewer(
    sb: &Sandbox,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: &str,
) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", sb.ports.dumps)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let tok = token
        .map(|t| format!("x-paddock-tinker: {t}\r\n"))
        .unwrap_or_default();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nSec-Fetch-Site: same-origin\r\n{tok}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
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
fn the_sampler_sees_the_daemon_and_the_page_serves() {
    let sb = Sandbox::new("procs");
    sb.start_daemon();
    assert_eq!(viewer(&sb, "GET", "/processes", None, "").0, 200);
    // The first poll turns the 1 s tick on; the daemon's own row appears within a few seconds.
    let t = Instant::now();
    let v = loop {
        let v = json_of(viewer(&sb, "GET", "/processes.json", None, ""));
        if !v["procs"].as_array().unwrap().is_empty() || t.elapsed() > Duration::from_secs(20) {
            break v;
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    let me = &v["procs"][0];
    assert_eq!(me["kind"], "daemon", "{v}");
    assert_eq!(me["depth"], 0);
    assert!(me["rss_kb"].as_u64().unwrap() > 0);
    assert!(me["threads"].as_u64().unwrap() >= 1);
    // Profiler discovery answers without a pid.
    let p = json_of(viewer(&sb, "GET", "/processes/profile.json", None, ""));
    assert!(p["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "py-spy"));
    assert!(p["profiles"].as_array().unwrap().is_empty());
}

#[test]
fn scrape_import_and_flame_need_the_token_and_stay_in_bounds() {
    let sb = Sandbox::new("procs2");
    sb.start_daemon();
    let dir = sb.static_site("metricsy", "<!doctype html><title>x</title>");
    std::fs::write(
        dir.join("metrics"),
        "# TYPE hits_total counter\nhits_total{path=\"/\"} 4\nup 1\n",
    )
    .unwrap();
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "metricsy"]);
    let token =
        std::fs::read_to_string(sb.root.join("r/paddock/tinker-token")).expect("token file");
    let tok = Some(token.trim());
    let body = json!({"site": "metricsy", "path": "/metrics"}).to_string();

    assert_eq!(viewer(&sb, "POST", "/processes/scrape", None, &body).0, 403);
    assert_eq!(
        viewer(
            &sb,
            "POST",
            "/processes/profile/import?name=x",
            None,
            "a;b 1"
        )
        .0,
        403
    );
    let bad = json_of(viewer(
        &sb,
        "POST",
        "/processes/scrape",
        tok,
        &json!({"site": "nope"}).to_string(),
    ));
    assert_eq!(bad["ok"], false);
    let bad = json_of(viewer(
        &sb,
        "POST",
        "/processes/scrape",
        tok,
        &json!({"site": "metricsy", "path": "//evil.test/"}).to_string(),
    ));
    assert_eq!(bad["ok"], false);

    let first = json_of(viewer(&sb, "POST", "/processes/scrape", tok, &body));
    assert_eq!(first["ok"], true, "{first}\n{}", sb.log_tail());
    assert_eq!(first["scrape"]["metrics"].as_array().unwrap().len(), 2);
    json_of(viewer(&sb, "POST", "/processes/scrape", tok, &body));
    let again = json_of(viewer(
        &sb,
        "GET",
        "/processes/scrape.json?site=metricsy",
        None,
        "",
    ));
    assert_eq!(again["metrics"][0]["kind"], "counter");
    assert_eq!(again["metrics"][0]["series"].as_array().unwrap().len(), 2);

    // Import collapsed stacks, read the flame layout and the download back; names cannot escape the folder.
    let imp = json_of(viewer(
        &sb,
        "POST",
        "/processes/profile/import?name=demo",
        tok,
        "main;work;hash 8\nmain;io 2\n",
    ));
    assert_eq!(imp["ok"], true, "{imp}");
    let name = imp["name"].as_str().unwrap().to_string();
    let f = json_of(viewer(
        &sb,
        "GET",
        &format!("/processes/profile/flame?name={name}"),
        None,
        "",
    ));
    assert_eq!(f["total"], 10);
    assert_eq!(f["rects"][0], json!([0, 0, 10, "all"]));
    assert_eq!(
        viewer(
            &sb,
            "GET",
            &format!("/processes/profile/dl?name={name}"),
            None,
            ""
        )
        .1,
        "main;work;hash 8\nmain;io 2\n"
    );
    assert_eq!(
        viewer(
            &sb,
            "GET",
            "/processes/profile/dl?name=..%2F..%2Ftinker-token",
            None,
            ""
        )
        .0,
        404
    );
    let file = sb.paddock_dir().join("state/profiles").join(&name);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(file).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // Capturing a pid Paddock does not supervise is refused.
    let r = json_of(viewer(
        &sb,
        "POST",
        "/processes/profile/run",
        tok,
        &json!({"pid": 1, "tool": "sample", "secs": 1}).to_string(),
    ));
    assert_eq!(r["ok"], false);
}
