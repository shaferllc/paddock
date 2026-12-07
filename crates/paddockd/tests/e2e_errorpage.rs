//! The proxy's error page, against a real `paddockd` in a sandbox with fake backends.
#![cfg(unix)]

mod common;
use common::*;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

fn raw(port: u16, head: &str) -> (u16, String, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    s.write_all(head.as_bytes()).unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    let text = String::from_utf8_lossy(&out).into_owned();
    let (h, b) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = h
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (status, h.to_lowercase(), b.to_string())
}

fn get(sb: &Sandbox, host: &str, accept: &str) -> (u16, String, String) {
    raw(
        sb.ports.http,
        &format!("GET /checkout?token=hunter2 HTTP/1.1\r\nHost: {host}\r\nAccept: {accept}\r\nCookie: sid=SECRETCOOKIE\r\nConnection: close\r\n\r\n"),
    )
}

fn nav(sb: &Sandbox, host: &str) -> (u16, String, String) {
    get(sb, host, "text/html,application/xhtml+xml")
}

/// A backend that answers every connection with `response`.
fn backend(response: String) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let r = response.clone();
            std::thread::spawn(move || {
                let mut s = s;
                s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                let _ = s.write_all(r.as_bytes());
            });
        }
    });
    port
}

fn resp(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn wait_until(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    f()
}

fn viewer_get(sb: &Sandbox, path: &str) -> String {
    let head = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nSec-Fetch-Site: same-origin\r\nConnection: close\r\n\r\n",
        sb.ports.dumps
    );
    raw(sb.ports.dumps, &head).2
}

#[test]
fn an_empty_500_gets_the_page_and_real_app_pages_and_non_navigations_do_not() {
    let sb = Sandbox::new("errpage");
    sb.start_daemon();
    let empty = backend(resp("500 Internal Server Error", "", ""));
    let bare = backend(resp(
        "500 Internal Server Error",
        "Content-Type: text/plain\r\n",
        "Internal Server Error\n",
    ));
    let app = backend(resp(
        "500 Internal Server Error",
        "Content-Type: text/html\r\n",
        "<h1>Whoops, the app's own page</h1>",
    ));
    let json = backend(resp(
        "500 Internal Server Error",
        "Content-Type: application/json\r\n",
        "{\"message\":\"Server Error\"}",
    ));
    let dead = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    for (n, p) in [
        ("empty", empty),
        ("bare", bare),
        ("app", app),
        ("json", json),
        ("dead", dead),
    ] {
        sb.paddock_ok(&["proxy", n, &p.to_string()]);
    }

    let (st, headers, body) = nav(&sb, "empty.test");
    assert_eq!(st, 500, "{}", sb.log_tail());
    assert!(
        headers.contains("text/html") && headers.contains("no-store"),
        "{headers}"
    );
    for want in [
        "Open in Exceptions",
        "Open in Timeline",
        "Copy for AI",
        "Retry",
        "empty response",
        "GET",
        "/checkout",
    ] {
        assert!(body.contains(want), "missing {want}: {body}");
    }
    assert!(
        !body.contains("hunter2") && !body.contains("SECRETCOOKIE"),
        "secrets must be masked: {body}"
    );
    assert!(body.contains("[REDACTED]"), "{body}");

    // A plain-text reason phrase is no page either.
    assert!(nav(&sb, "bare.test").2.contains("Open in Exceptions"));
    // The app's own page, and JSON, are left alone.
    assert_eq!(
        nav(&sb, "app.test").2,
        "<h1>Whoops, the app's own page</h1>"
    );
    assert_eq!(nav(&sb, "json.test").2, "{\"message\":\"Server Error\"}");
    // fetch()/XHR/JSON clients and non-GETs get the original, blank response.
    assert_eq!(get(&sb, "empty.test", "*/*").2, "");
    assert_eq!(get(&sb, "empty.test", "application/json").2, "");
    let (_, _, post) = raw(sb.ports.http, "POST / HTTP/1.1\r\nHost: empty.test\r\nAccept: text/html\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    assert_eq!(post, "");
    // Through a tunnel (forwarding header): the page shows local paths, so no.
    let (_, _, tunnelled) = raw(
        sb.ports.http,
        "GET / HTTP/1.1\r\nHost: empty.test\r\nAccept: text/html\r\nCF-Connecting-IP: 8.8.8.8\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(tunnelled, "");

    // The proxy's own failure: nothing listening.
    let (st, _, body) = nav(&sb, "dead.test");
    assert_eq!(st, 502);
    assert!(
        body.contains("backend is unreachable") && body.contains("Retry"),
        "{body}"
    );
    assert_eq!(
        get(&sb, "dead.test", "*/*").0,
        502,
        "still a 502 for non-navigations"
    );
    assert!(!get(&sb, "dead.test", "*/*")
        .2
        .contains("Open in Exceptions"));

    // Per-site opt-out, status, and back on.
    let out = sb.paddock_ok(&["errorpage", "off", "empty"]);
    assert!(out.contains("error page off"), "{out}");
    assert!(sb.paddock_ok(&["errorpage", "status"]).contains("empty"));
    assert_eq!(nav(&sb, "empty.test").2, "");
    assert!(
        nav(&sb, "bare.test").2.contains("Open in Exceptions"),
        "other sites keep it"
    );
    assert!(!sb.paddock(&["errorpage", "off", "../x"]).status.success());
    sb.paddock_ok(&["errorpage", "on", "empty"]);
    assert!(nav(&sb, "empty.test").2.contains("Open in Exceptions"));
}

#[test]
fn the_env_switch_turns_the_page_off_everywhere() {
    let sb = Sandbox::new("errpagekill");
    sb.set_env("PADDOCK_ERRORPAGE", "0");
    sb.start_daemon();
    let empty = backend(resp("500 Internal Server Error", "", ""));
    sb.paddock_ok(&["proxy", "k", &empty.to_string()]);
    assert_eq!(nav(&sb, "k.test").2, "");
}

#[test]
fn the_page_shows_the_latest_exception_with_source_around_the_failing_line() {
    let sb = Sandbox::new("errpagesrc");
    sb.start_daemon();
    let dir = sb.static_site("snip", "<h1>x</h1>").canonicalize().unwrap(); // the daemon sees real paths (/private/var on macOS)
    std::fs::create_dir_all(dir.join("storage/logs")).unwrap();
    std::fs::create_dir_all(dir.join("app")).unwrap();
    std::fs::write(dir.join("app/Boom.php"), "<?php\n// before\nfunction boom() {\n    throw new RuntimeException('<b>kaboom</b>');\n}\n// after\n").unwrap();
    let file = dir.join("app/Boom.php").to_string_lossy().into_owned();
    std::fs::write(
        dir.join("storage/logs/laravel.log"),
        format!(
            "[2026-12-04 08:12:01] local.ERROR: <b>kaboom</b> {{\"exception\":\"[object] (RuntimeException(code: 0): <b>kaboom</b> at {file}:4)\n[stacktrace]\n#0 {file}(9): boom()\n#1 {}/vendor/x/y.php(1): z()\n#2 {{main}}\n\"}}\n",
            dir.display()
        ),
    )
    .unwrap();
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "snip"]);
    assert!(
        wait_until(40, || viewer_get(&sb, "/exceptions.json")
            .contains("kaboom")),
        "{}",
        sb.log_tail()
    );

    let empty = backend(resp("500 Internal Server Error", "", ""));
    sb.paddock_ok(&["proxy", "snip", &empty.to_string()]);
    let (st, _, body) = nav(&sb, "snip.test");
    assert_eq!(st, 500, "{}", sb.log_tail());
    assert!(
        body.contains("RuntimeException") && body.contains("&lt;b&gt;kaboom&lt;/b&gt;"),
        "{body}"
    );
    assert!(
        !body.contains("<b>kaboom"),
        "message must be escaped: {body}"
    );
    assert!(
        body.contains("throw new RuntimeException"),
        "source snippet: {body}"
    );
    assert!(body.contains("class=\"l hit\""), "{body}");
    assert!(
        body.contains("Open in editor") && body.contains("vscode://file"),
        "{body}"
    );
    assert!(
        body.contains("vendor frame"),
        "vendor frames collapse: {body}"
    );
}
