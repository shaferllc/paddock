//! The outbound proxy against a real `paddockd` in a sandbox.
#![cfg(unix)]

mod common;
use common::*;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

use serde_json::{json, Value};

fn viewer(
    sb: &Sandbox,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: &str,
) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", sb.ports.dumps)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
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

/// Raw request to the proxy; whole response text.
fn via(port: u16, req: &str) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    s.write_all(req.as_bytes()).unwrap();
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw);
    String::from_utf8_lossy(&raw).into_owned()
}

#[test]
fn outbound_proxy_records_relays_refuses_and_needs_the_token() {
    // A fake third party on loopback, reachable only through the explicit RESOLVE override.
    let up = TcpListener::bind("127.0.0.1:0").unwrap();
    let up_addr = up.local_addr().unwrap();
    std::thread::spawn(move || {
        while let Ok((mut c, _)) = up.accept() {
            let mut b = [0u8; 4096];
            let _ = c.read(&mut b);
            let body = r#"{"id":"ch_1","paid":true}"#;
            let _ = write!(c, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
        }
    });
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let sb = Sandbox::new("outbound");
    sb.set_env("PADDOCK_OUTBOUND_PORT", &port.to_string());
    sb.set_env(
        "PADDOCK_OUTBOUND_RESOLVE",
        &format!("api.stripe.example={up_addr}"),
    );
    sb.start_daemon();

    // CLI: url, on (unknown site refused), on, status.
    assert_eq!(
        sb.paddock_ok(&["outbound", "url"]).trim(),
        format!("http://127.0.0.1:{port}")
    );
    assert!(!sb.paddock(&["outbound", "on", "nope"]).status.success());
    let dir = sb.static_site("shop", "<h1>shop</h1>");
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "shop"]);
    sb.paddock_ok(&["outbound", "on", "shop"]);
    assert_eq!(sb.json(&["outbound", "status"])["sites"][0], "shop");

    // Plain http to a "third party": relayed, recorded, secrets masked.
    let out = via(port, "GET http://api.stripe.example/v1/charges/ch_1?api_key=sk_live_1 HTTP/1.1\r\nHost: api.stripe.example\r\nProxy-Authorization: Basic c2hvcDo=\r\nAuthorization: Bearer sk_live_1\r\nConnection: close\r\n\r\n");
    assert!(
        out.starts_with("HTTP/1.1 200") && out.contains("ch_1"),
        "{out}"
    );
    let list = json_of(viewer(&sb, "GET", "/outbound.json", None, ""));
    let rec = list["recs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["host"] == "api.stripe.example")
        .expect("recorded");
    assert_eq!(
        (rec["site"].as_str(), rec["status"].as_u64()),
        (Some("shop"), Some(200))
    );
    assert_eq!(rec["target"], "/v1/charges/ch_1?api_key=[REDACTED]");
    let id = rec["id"].as_u64().unwrap();
    let detail = json_of(viewer(
        &sb,
        "GET",
        &format!("/outbound.json?id={id}"),
        None,
        "",
    ));
    let all = detail.to_string();
    assert!(!all.contains("sk_live_1"), "a secret leaked: {all}");
    assert!(detail["curl"].as_str().unwrap().starts_with(
        "curl -X 'GET' 'http://api.stripe.example/v1/charges/ch_1?api_key=[REDACTED]'"
    ));

    // A registry (.test) site is reachable through the proxy; loopback and private targets are not.
    let local = via(
        port,
        "GET http://shop.test/ HTTP/1.1\r\nHost: shop.test\r\nConnection: close\r\n\r\n",
    );
    assert!(local.contains("<h1>shop</h1>"), "{local}");
    for t in ["127.0.0.1:22", "10.0.0.1:443", "localhost:5432"] {
        let r = via(
            port,
            &format!("CONNECT {t} HTTP/1.1\r\nHost: {t}\r\nConnection: close\r\n\r\n"),
        );
        assert!(r.starts_with("HTTP/1.1 403"), "{t}: {r}");
    }
    let r = via(
        port,
        &format!(
            "GET http://127.0.0.1:{}/ HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
            sb.ports.dumps
        ),
    );
    assert!(
        r.starts_with("HTTP/1.1 403"),
        "the daemon's own viewer must not be reachable through the proxy: {r}"
    );

    // Switching things needs the token; with it, bodies and "mock this" work.
    let token =
        std::fs::read_to_string(sb.root.join("r/paddock/tinker-token")).expect("token file");
    let t = token.trim();
    let ctl = json!({"action": "bodies", "on": true}).to_string();
    assert_eq!(viewer(&sb, "POST", "/outbound/ctl", None, &ctl).0, 403);
    assert_eq!(
        json_of(viewer(&sb, "POST", "/outbound/ctl", Some(t), &ctl))["bodies"],
        true
    );
    via(port, "GET http://api.stripe.example/v1/charges/ch_2 HTTP/1.1\r\nHost: api.stripe.example\r\nConnection: close\r\n\r\n");
    let list = json_of(viewer(&sb, "GET", "/outbound.json", None, ""));
    let id = list["recs"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|r| r["target"] == "/v1/charges/ch_2")
        .unwrap()["id"]
        .as_u64()
        .unwrap();
    let mock = json!({"id": id, "name": "stripe-copy"}).to_string();
    assert_eq!(viewer(&sb, "POST", "/outbound/mock", None, &mock).0, 403);
    let m = json_of(viewer(&sb, "POST", "/outbound/mock", Some(t), &mock));
    assert_eq!(m["ok"], true, "{m}");
    let toml = std::fs::read_to_string(sb.paddock_dir().join("mocks/stripe-copy.toml")).unwrap();
    assert!(
        toml.contains("/v1/charges/ch_2") && toml.contains("ch_1"),
        "{toml}"
    );

    // The page is served; a cross-site fetch is not.
    assert_eq!(viewer(&sb, "GET", "/outbound", None, "").0, 200);
}
