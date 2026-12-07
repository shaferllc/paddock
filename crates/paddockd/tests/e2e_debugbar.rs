//! The debug bar (proxy-injected toolbar) and Sentry errors in the Exceptions feed, against a
//! real `paddockd` in a sandbox.
#![cfg(unix)]

mod common;
use common::*;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const MARK: &str = "data-paddock-debugbar";

/// One raw HTTP/1.1 exchange: (status, header block lowercased, body).
fn raw(port: u16, head: &str, body: &[u8]) -> (u16, String, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    s.write_all(head.as_bytes()).unwrap();
    s.write_all(body).unwrap();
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

/// A browser-style navigation (or, with `accept`, anything else) through the proxy.
fn page(sb: &Sandbox, host: &str, path: &str, accept: &str) -> (u16, String, String) {
    raw(
        sb.ports.http,
        &format!(
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nAccept: {accept}\r\nConnection: close\r\n\r\n"
        ),
        b"",
    )
}

fn nav(sb: &Sandbox, host: &str, path: &str) -> (u16, String, String) {
    page(sb, host, path, "text/html,application/xhtml+xml")
}

fn content_length(headers: &str) -> usize {
    headers
        .lines()
        .find_map(|l| l.strip_prefix("content-length: "))
        .and_then(|v| v.trim().parse().ok())
        .expect("a content-length header")
}

fn viewer_get(sb: &Sandbox, path: &str) -> String {
    let head = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nSec-Fetch-Site: same-origin\r\nConnection: close\r\n\r\n",
        sb.ports.dumps
    );
    raw(sb.ports.dumps, &head, b"").2
}

fn post_dump(sb: &Sandbox, payload: &Value) {
    let body = payload.to_string();
    let head = format!(
        "POST / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        sb.ports.dumps,
        body.len()
    );
    assert_eq!(raw(sb.ports.dumps, &head, body.as_bytes()).0, 200);
}

fn wait_until(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    f()
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A backend that answers every connection with `response`, forever.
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

fn http_response(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[test]
fn the_bar_appears_only_when_on_only_on_html_navigations_and_lengths_stay_right() {
    let sb = Sandbox::new("dbar");
    sb.start_daemon();
    let dir = sb.static_site("bar", "<html><body><h1>hello bar</h1></body></html>");
    std::fs::write(dir.join("data.json"), "{\"a\":\"</body>\"}").unwrap();
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "bar"]);

    // Off by default.
    let (st, _, body) = nav(&sb, "bar.test", "/");
    assert_eq!(st, 200);
    assert!(!body.contains(MARK), "{body}");

    let out = sb.paddock_ok(&["debugbar", "on", "bar"]);
    assert!(out.contains("debug bar on"), "{out}");
    let (st, headers, body) = nav(&sb, "bar.test", "/");
    assert_eq!(st, 200, "{}", sb.log_tail());
    assert!(body.contains(MARK) && body.contains("hello bar"), "{body}");
    assert!(
        body.trim_end().ends_with("</script></body></html>"),
        "{body}"
    );
    assert_eq!(
        content_length(&headers),
        body.len(),
        "Content-Length matches the injected body"
    );
    assert!(body.contains("/timeline?q=/"), "{body}");

    // Not a navigation: fetch()/XHR defaults, JSON accepted, non-HTML files, other methods.
    assert!(!page(&sb, "bar.test", "/", "*/*").2.contains(MARK));
    assert!(!page(&sb, "bar.test", "/", "application/json")
        .2
        .contains(MARK));
    let (_, _, json_body) = nav(&sb, "bar.test", "/data.json");
    assert_eq!(json_body, "{\"a\":\"</body>\"}");
    let (_, _, xhr) = raw(
        sb.ports.http,
        "GET / HTTP/1.1\r\nHost: bar.test\r\nAccept: text/html\r\nX-Requested-With: XMLHttpRequest\r\nConnection: close\r\n\r\n",
        b"",
    );
    assert!(!xhr.contains(MARK));
    // A request that came through a tunnel (forwarding header) never gets it.
    let (_, _, tunnelled) = raw(
        sb.ports.http,
        "GET / HTTP/1.1\r\nHost: bar.test\r\nAccept: text/html\r\nCF-Connecting-IP: 8.8.8.8\r\nConnection: close\r\n\r\n",
        b"",
    );
    assert!(!tunnelled.contains(MARK));

    // Another site is untouched.
    let other = sb.static_site("other", "<body>other</body>");
    sb.paddock_ok(&["link", other.to_str().unwrap(), "--name", "other"]);
    assert!(!nav(&sb, "other.test", "/").2.contains(MARK));

    // Invalid names are refused; the CLI kill-switch turns everything off.
    assert!(!sb.paddock(&["debugbar", "on", "../x"]).status.success());
    sb.paddock_ok(&["debugbar", "on", "other"]);
    assert!(nav(&sb, "other.test", "/").2.contains(MARK));
    sb.paddock_ok(&["debugbar", "off", "--all"]);
    assert!(!nav(&sb, "bar.test", "/").2.contains(MARK));
    assert!(!nav(&sb, "other.test", "/").2.contains(MARK));
    assert!(sb
        .paddock_ok(&["debugbar", "status"])
        .contains("off for every site"));
}

#[test]
fn the_env_kill_switch_beats_the_site_setting() {
    let sb = Sandbox::new("dbarkill");
    sb.set_env("PADDOCK_DEBUGBAR", "0");
    sb.start_daemon();
    let dir = sb.static_site("k", "<body>k</body>");
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "k"]);
    sb.paddock_ok(&["debugbar", "on", "k"]);
    assert!(!nav(&sb, "k.test", "/").2.contains(MARK));
}

#[test]
fn a_backend_in_any_language_gets_query_counts_by_request_id_and_unsafe_responses_are_left_alone() {
    let sb = Sandbox::new("dbarproxy");
    sb.start_daemon();
    let html = "<!doctype html><html><body><p>app</p></body></html>";
    let ok = backend(http_response(
        "200 OK",
        "Content-Type: text/html; charset=utf-8\r\nX-Request-Id: rq1\r\nETag: \"abc\"\r\n",
        html,
    ));
    let redirect = backend(http_response(
        "302 Found",
        "Content-Type: text/html\r\nLocation: /x\r\n",
        html,
    ));
    let gz = backend(http_response(
        "200 OK",
        "Content-Type: text/html\r\nContent-Encoding: gzip\r\n",
        html,
    ));
    let csp = backend(http_response(
        "200 OK",
        "Content-Type: text/html\r\nContent-Security-Policy: default-src 'self'\r\n",
        html,
    ));
    let sse = backend(http_response(
        "200 OK",
        "Content-Type: text/event-stream\r\n",
        "data: <body></body>\n\n",
    ));
    let chunked = backend(format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{html}\r\n0\r\n\r\n",
        html.len()
    ));
    let huge = backend(http_response(
        "200 OK",
        "Content-Type: text/html\r\n",
        &format!("<body>{}</body>", "x".repeat(1_100_000)),
    ));
    let sites = [
        ("ok", ok),
        ("redir", redirect),
        ("gz", gz),
        ("csp", csp),
        ("sse", sse),
        ("chunk", chunked),
        ("huge", huge),
    ];
    for (name, port) in sites {
        sb.paddock_ok(&["proxy", name, &port.to_string()]);
        sb.paddock_ok(&["debugbar", "on", name]);
    }

    // Three queries for request rq1 (two of them the same shape), and one for someone else.
    for sql in [
        "select * from users where id = 1",
        "select * from users where id = 2",
        "select 1",
    ] {
        post_dump(
            &sb,
            &json!({"type": "query", "site": "ok", "request": "rq1", "sql": sql, "time_ms": 2.5}),
        );
    }
    post_dump(
        &sb,
        &json!({"type": "query", "site": "ok", "request": "rq2", "sql": "select 9", "time_ms": 1.0}),
    );

    let (st, headers, body) = nav(&sb, "ok.test", "/page?token=secret");
    assert_eq!(st, 200, "{}", sb.log_tail());
    assert!(body.contains(MARK) && body.contains("<p>app</p>"), "{body}");
    assert_eq!(content_length(&headers), body.len());
    assert!(
        !headers.contains("etag:"),
        "a rewritten body must not keep the old ETag: {headers}"
    );
    assert!(
        !body.contains("secret"),
        "query strings never reach the bar's links"
    );
    let cfg = body.split(&format!("({{")).last().unwrap();
    let cfg = &cfg[..cfg.find("});").unwrap()];
    for needle in [
        "\"queries\":3",
        "\"dup\":1",
        "\"dbMs\":7.5",
        "\"status\":200",
        "\"exceptions\":0",
        "/timeline?q=/page",
    ] {
        assert!(cfg.contains(needle), "missing {needle} in {cfg}");
    }

    for (name, why) in [
        ("redir", "redirect"),
        ("gz", "compressed"),
        ("csp", "csp"),
        ("sse", "event stream"),
        ("chunk", "chunked"),
        ("huge", "over the size cap"),
    ] {
        let (_, _, b) = nav(&sb, &format!("{name}.test"), "/");
        assert!(!b.contains(MARK), "{why}: {}", &b[..b.len().min(200)]);
    }
    let (st, _, b) = nav(&sb, "redir.test", "/");
    assert_eq!(st, 302);
    assert_eq!(b, html);
    assert_eq!(
        nav(&sb, "chunk.test", "/").2.matches("<p>app</p>").count(),
        1,
        "chunked bodies still arrive intact"
    );
    assert!(nav(&sb, "huge.test", "/").2.len() > 1_100_000);
}

fn envelope(dsn_key: &str, ty: &str, value: &str, level: &str, platform: &str) -> Vec<u8> {
    let ev = json!({"event_id": "9ec79c33ec9942ab8353589fcb2e04dc", "platform": platform, "level": level, "timestamp": 1_796_000_000.0,
        "exception": {"values": [{"type": ty, "value": value, "stacktrace": {"frames": [
            {"filename": "/usr/lib/x/vendor.py", "lineno": 3, "function": "dispatch", "in_app": false},
            {"filename": "/srv/shop/app.py", "lineno": 12, "function": "charge", "in_app": true}]}}]}});
    format!("{{\"event_id\":\"9ec79c33ec9942ab8353589fcb2e04dc\",\"dsn\":\"http://{dsn_key}@127.0.0.1:1/1\"}}\n{{\"type\":\"event\"}}\n{ev}\n").into_bytes()
}

fn send_envelope(port: u16, body: &[u8]) -> u16 {
    let head = format!(
        "POST /api/1/envelope/ HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Type: application/x-sentry-envelope\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    raw(port, &head, body).0
}

/// Alert events currently in the ring (the stream backfills it, then tails; stop after a moment).
fn alerts(sb: &Sandbox) -> Vec<Value> {
    let mut s = TcpStream::connect(("127.0.0.1", sb.ports.dumps)).unwrap();
    s.set_read_timeout(Some(Duration::from_millis(700)))
        .unwrap();
    write!(
        s,
        "GET /dumps/stream HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nSec-Fetch-Site: same-origin\r\nConnection: close\r\n\r\n",
        sb.ports.dumps
    )
    .unwrap();
    let (mut buf, start) = (Vec::new(), Instant::now());
    let mut chunk = [0u8; 8192];
    while start.elapsed() < Duration::from_secs(2) {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    String::from_utf8_lossy(&buf)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .filter(|v| v["type"] == "alert")
        .collect()
}

#[test]
fn sentry_errors_reach_the_exceptions_feed_and_raise_one_alert_per_cooldown() {
    let sb = Sandbox::new("sentry");
    let tport = free_port();
    sb.set_env("PADDOCK_TRACES_PORT", &tport.to_string());
    sb.start_daemon();
    // The ingest listener starts a moment after the daemon answers.
    assert!(
        wait_until(20, || TcpStream::connect(("127.0.0.1", tport)).is_ok()),
        "{}",
        sb.log_tail()
    );

    assert_eq!(
        send_envelope(
            tport,
            &envelope("shopapp", "ValueError", "bad amount 42", "error", "python")
        ),
        200
    );
    let rows = || -> Vec<Value> {
        serde_json::from_str(&viewer_get(&sb, "/exceptions.json")).unwrap_or_default()
    };
    let row = rows()
        .into_iter()
        .find(|r| r["site"] == "shopapp")
        .expect("a group for the site named by the DSN key");
    assert_eq!(row["source"], "sentry");
    assert_eq!(row["language"], "python");
    assert_eq!(row["class"], "ValueError");
    assert_eq!(row["level"], "ERROR");
    assert_eq!(row["location"], "/srv/shop/app.py:12");
    assert_eq!(row["frames"][0]["in_app"], true, "newest frame first");
    assert!(row["frames"]
        .as_array()
        .unwrap()
        .iter()
        .all(|f| f["open"] == false));

    // Same failure again (different digits), a warning, an info event and garbage: one group, one alert.
    assert_eq!(
        send_envelope(
            tport,
            &envelope("shopapp", "ValueError", "bad amount 7", "error", "python")
        ),
        200
    );
    assert_eq!(
        send_envelope(
            tport,
            &envelope("shopapp", "UserWarning", "careful", "warning", "python")
        ),
        200
    );
    assert_eq!(
        send_envelope(tport, &envelope("shopapp", "Note", "fyi", "info", "python")),
        200
    );
    assert_eq!(send_envelope(tport, b"garbage"), 400);
    assert_eq!(
        send_envelope(tport, &envelope("../evil", "GoErr", "x", "fatal", "go")),
        200
    );

    let all = rows();
    let mine: Vec<_> = all.iter().filter(|r| r["site"] == "shopapp").collect();
    assert_eq!(mine.len(), 2, "{mine:?}");
    assert_eq!(
        mine.iter().find(|r| r["class"] == "ValueError").unwrap()["count"],
        2
    );
    assert!(mine.iter().all(|r| r["class"] != "Note"));
    let evil = all.iter().find(|r| r["class"] == "GoErr").unwrap();
    assert_eq!(
        (
            evil["site"].as_str(),
            evil["language"].as_str(),
            evil["level"].as_str()
        ),
        (Some("sentry"), Some("go"), Some("CRITICAL"))
    );

    let a = alerts(&sb);
    let shop: Vec<_> = a.iter().filter(|v| v["site"] == "shopapp").collect();
    assert_eq!(
        shop.len(),
        1,
        "cooldown dedupes repeats and warnings never alert: {a:?}"
    );
    assert_eq!(shop[0]["kind"], "exception");
    assert!(shop[0]["body"].as_str().unwrap().contains("ValueError"));
    assert_eq!(
        a.iter().filter(|v| v["site"] == "sentry").count(),
        1,
        "a distinct failure alerts on its own"
    );
}

#[test]
fn php_exceptions_offer_a_masked_tinker_snippet_and_other_languages_do_not() {
    let sb = Sandbox::new("errrepl");
    let tport = free_port();
    sb.set_env("PADDOCK_TRACES_PORT", &tport.to_string());
    sb.start_daemon();
    assert!(
        wait_until(20, || TcpStream::connect(("127.0.0.1", tport)).is_ok()),
        "{}",
        sb.log_tail()
    );

    let msg = "No query results for model [App\\Models\\User] 5 password=hunter2";
    assert_eq!(
        send_envelope(
            tport,
            &envelope("shopapp", "ModelNotFoundException", msg, "error", "php")
        ),
        200
    );
    assert_eq!(
        send_envelope(
            tport,
            &envelope("shopapp", "ValueError", "bad amount", "error", "python")
        ),
        200
    );
    let list = || -> Vec<Value> {
        serde_json::from_str(&viewer_get(&sb, "/exceptions/tinker.json?site=shopapp"))
            .unwrap_or_default()
    };
    assert!(wait_until(10, || !list().is_empty()), "{}", sb.log_tail());
    let l = list();
    assert_eq!(l.len(), 1, "python is not offered: {l:?}");
    let snip = l[0]["snippet"].as_str().unwrap();
    assert!(snip.contains("\\App\\Models\\User::find(5);"), "{snip}");
    assert!(!snip.contains("hunter2") && !l[0]["message"].as_str().unwrap().contains("hunter2"));
    // The Tinker page reads the deep link and the recent-exceptions feed; it never auto-runs.
    let page = viewer_get(&sb, "/tinker");
    assert!(page.contains("/exceptions/tinker.json") && page.contains("get('exc')"));
    // Cross-site fetches and rebound hostnames are refused like the other viewer feeds.
    let head = format!("GET /exceptions/tinker.json?site=shopapp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nSec-Fetch-Site: cross-site\r\nConnection: close\r\n\r\n", sb.ports.dumps);
    assert_ne!(raw(sb.ports.dumps, &head, b"").0, 200);
    let head = "GET /exceptions/tinker.json?site=shopapp HTTP/1.1\r\nHost: evil.example\r\nSec-Fetch-Site: same-origin\r\nConnection: close\r\n\r\n";
    assert_ne!(raw(sb.ports.dumps, head, b"").0, 200);
}
