//! End-to-end: the SMS catcher against a real `paddockd` in a scratch HOME
//! (see `common` for the isolation rules). Only loopback requests are made.
#![cfg(unix)]

mod common;
use common::*;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

/// One raw HTTP/1.1 request; returns (status, body).
fn http(
    sb: &Sandbox,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let mut s = None;
    for _ in 0..50 {
        match TcpStream::connect(("127.0.0.1", sb.ports.sms)) {
            Ok(c) => {
                s = Some(c);
                break;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    let mut s = s.expect("sms catcher never came up");
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    // An oversized body may be refused before we finish writing; that is fine.
    let _ = s.write_all(req.as_bytes());
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    let text = String::from_utf8_lossy(&out).to_string();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
    (status, body)
}

const FORM: (&str, &str) = ("Content-Type", "application/x-www-form-urlencoded");
const JSON: (&str, &str) = ("Content-Type", "application/json");
const TWILIO: &str = "/2010-04-01/Accounts/ACabc123/Messages.json";

fn j(s: &str) -> serde_json::Value {
    serde_json::from_str(s).unwrap_or_else(|e| panic!("not json ({e}): {s}"))
}

fn started(label: &str) -> Sandbox {
    let sb = Sandbox::new(label);
    sb.start_daemon();
    sb
}

#[test]
fn twilio_form_post_is_recorded_and_answered_in_twilio_shape() {
    let sb = started("sms-twilio");
    let (st, body) = http(
        &sb,
        "POST",
        TWILIO,
        &[FORM, ("Authorization", "Basic QUNhYmM6c3VwZXJzZWNyZXR0b2tlbg==")],
        "To=%2B15551234567&From=%2B15557654321&Body=Your+code+is+4821&MediaUrl=https%3A%2F%2Fx.test%2Fa.png&StatusCallback=https%3A%2F%2Fapp.test%2Fcb&AuthToken=supersecrettoken",
    );
    assert_eq!(st, 201, "{body}");
    let r = j(&body);
    assert!(r["sid"].as_str().unwrap().starts_with("SM"));
    assert_eq!(r["sid"].as_str().unwrap().len(), 34);
    assert_eq!(r["status"], "queued");
    assert_eq!(r["to"], "+15551234567");
    assert_eq!(r["body"], "Your code is 4821");
    assert_eq!(r["account_sid"], "ACabc123");
    assert_eq!(r["num_media"], "1");

    let list = sb.json(&["sms", "list"]);
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["provider"], "twilio");
    assert_eq!(list[0]["to"], "+15551234567");
    assert_eq!(list[0]["body"], "Your code is 4821");
    assert_eq!(list[0]["media_urls"][0], "https://x.test/a.png");
    assert_eq!(list[0]["status_callback"], "https://app.test/cb");
    let id = list[0]["id"].as_str().unwrap().to_string();
    let shown = sb.json(&["sms", "show", &id]);
    assert_eq!(shown["from"], "+15557654321");

    // Twilio-shaped listing and fetch.
    let (st, body) = http(&sb, "GET", TWILIO, &[], "");
    assert_eq!(st, 200);
    assert_eq!(j(&body)["messages"][0]["sid"], r["sid"]);
    let (st, _) = http(
        &sb,
        "GET",
        &format!(
            "/2010-04-01/Accounts/ACabc123/Messages/{}.json",
            r["sid"].as_str().unwrap()
        ),
        &[],
        "",
    );
    assert_eq!(st, 200);

    // Missing To is a Twilio-shaped 400 and records nothing.
    let (st, body) = http(&sb, "POST", TWILIO, &[FORM], "Body=hi");
    assert_eq!(st, 400);
    assert_eq!(j(&body)["code"], 21201);
    assert_eq!(sb.json(&["sms", "list"]).as_array().unwrap().len(), 1);
}

#[test]
fn vonage_legacy_messages_and_generic_endpoints() {
    let sb = started("sms-vonage");
    let (st, body) = http(
        &sb,
        "POST",
        "/sms/json",
        &[JSON],
        r#"{"api_key":"k1","api_secret":"sekrit-vonage","from":"Acme","to":"15551230001","text":"hello vonage"}"#,
    );
    assert_eq!(st, 200, "{body}");
    let r = j(&body);
    assert_eq!(r["message-count"], "1");
    assert_eq!(r["messages"][0]["status"], "0");
    assert!(r["messages"][0]["message-id"].as_str().is_some());

    // Form-encoded variant.
    let (st, body) = http(
        &sb,
        "POST",
        "/sms/json",
        &[FORM],
        "api_key=k&api_secret=sekrit-form&from=A&to=15551230002&text=form+text",
    );
    assert_eq!(
        (st, j(&body)["messages"][0]["status"].clone()),
        (200, "0".into())
    );

    // Messages API.
    let (st, body) = http(
        &sb,
        "POST",
        "/v1/messages",
        &[JSON, ("Authorization", "Bearer jwt.secret.value")],
        r#"{"message_type":"text","channel":"sms","to":"15551230003","from":"Acme","text":"via messages api"}"#,
    );
    assert_eq!(st, 202, "{body}");
    assert!(j(&body)["message_uuid"].as_str().is_some());

    // Generic.
    let (st, body) = http(
        &sb,
        "POST",
        "/sms",
        &[JSON],
        r#"{"to":"+15551230004","from":"me","body":"generic hi"}"#,
    );
    assert_eq!(st, 201);
    let id = j(&body)["id"].as_str().unwrap().to_string();
    let shown = sb.json(&["sms", "show", &id]);
    assert_eq!(shown["body"], "generic hi");
    let (st, _) = http(
        &sb,
        "POST",
        "/sms",
        &[FORM],
        "to=%2B15551230005&body=form+generic",
    );
    assert_eq!(st, 201);

    let all = sb.json(&["sms", "list"]);
    let providers: Vec<&str> = all
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["provider"].as_str().unwrap())
        .collect();
    assert_eq!(providers.len(), 5);
    for p in ["vonage", "vonage-messages", "generic"] {
        assert!(providers.contains(&p), "{providers:?}");
    }
    // Filtering by recipient.
    let one = sb.json(&["sms", "list", "--to", "+1 555 123 0003"]);
    assert_eq!(one.as_array().unwrap().len(), 1);
    assert_eq!(one[0]["body"], "via messages api");
    let latest = sb.json(&["sms", "latest"]);
    assert_eq!(latest["body"], "form generic");
}

#[test]
fn secrets_are_never_persisted_or_logged() {
    let sb = started("sms-secrets");
    http(
        &sb,
        "POST",
        TWILIO,
        &[
            FORM,
            ("Authorization", "Basic c2VjcmV0LWhlYWRlci10b2tlbg=="),
        ],
        "To=%2B15551110000x&Body=ok&AuthToken=TOKEN-IN-FORM&api_secret=SECRET-IN-FORM",
    );
    http(
        &sb,
        "POST",
        "/sms/json",
        &[JSON, ("Authorization", "Bearer BEARER-SECRET")],
        r#"{"api_key":"KEY-ID","api_secret":"SECRET-IN-JSON","from":"A","to":"15550001","text":"t"}"#,
    );
    let mut files = 0;
    for e in std::fs::read_dir(sb.paddock_dir().join("sms"))
        .unwrap()
        .flatten()
    {
        let text = std::fs::read_to_string(e.path()).unwrap_or_default();
        files += 1;
        for needle in [
            "TOKEN-IN-FORM",
            "SECRET-IN-FORM",
            "SECRET-IN-JSON",
            "BEARER-SECRET",
            "KEY-ID",
            "c2VjcmV0LWhlYWRlci10b2tlbg",
            "secret-header-token",
        ] {
            assert!(
                !text.contains(needle),
                "{needle} leaked into {}",
                e.path().display()
            );
        }
    }
    assert!(files >= 2);
    let log = sb.log_tail();
    for needle in [
        "TOKEN-IN-FORM",
        "SECRET-IN-JSON",
        "BEARER-SECRET",
        "SECRET-IN-FORM",
    ] {
        assert!(!log.contains(needle), "{needle} leaked into the daemon log");
    }
}

#[test]
fn oversized_bodies_are_rejected() {
    let sb = started("sms-big");
    let big = format!("To=%2B15551234567&Body={}", "a".repeat(70 * 1024));
    let (st, _) = http(&sb, "POST", TWILIO, &[FORM], &big);
    assert_eq!(st, 413);
    assert_eq!(sb.json(&["sms", "list"]).as_array().unwrap().len(), 0);
    // A body just under the cap still works.
    let ok = format!("To=%2B15551234567&Body={}", "b".repeat(60 * 1024));
    let (st, _) = http(&sb, "POST", TWILIO, &[FORM], &ok);
    assert_eq!(st, 201);
}

#[test]
fn magic_recipients_and_fail_next_simulate_provider_errors() {
    let sb = started("sms-fail");

    // Magic number: Twilio-shaped 400, Vonage non-zero status, recorded as failed.
    let (st, body) = http(
        &sb,
        "POST",
        TWILIO,
        &[FORM],
        "To=%2B15550000&From=%2B1555&Body=x",
    );
    assert_eq!(st, 400);
    assert_eq!(j(&body)["code"], 21211);
    assert!(j(&body)["more_info"].as_str().unwrap().contains("21211"));
    let (st, body) = http(
        &sb,
        "POST",
        "/sms/json",
        &[JSON],
        r#"{"to":"15550000","from":"A","text":"x"}"#,
    );
    assert_eq!(st, 200);
    assert_ne!(j(&body)["messages"][0]["status"], "0");
    assert!(j(&body)["messages"][0]["error-text"].as_str().is_some());
    assert_eq!(sb.json(&["sms", "latest"])["status"], "failed");

    // fail-next: exactly one message fails, with the code asked for.
    sb.paddock_ok(&["sms", "fail-next", "--code", "20429"]);
    let (st, body) = http(&sb, "POST", TWILIO, &[FORM], "To=%2B15551234567&Body=boom");
    assert_eq!(st, 429);
    assert_eq!(j(&body)["code"], 20429);
    let (st, _) = http(&sb, "POST", TWILIO, &[FORM], "To=%2B15551234567&Body=fine");
    assert_eq!(st, 201);

    // Generic endpoint: default armed failure is a 500.
    sb.paddock_ok(&["sms", "fail-next"]);
    let (st, body) = http(
        &sb,
        "POST",
        "/sms",
        &[JSON],
        r#"{"to":"+15551234567","body":"x"}"#,
    );
    assert_eq!(st, 500, "{body}");
}

#[test]
fn wait_returns_a_message_and_times_out_with_exit_1() {
    let sb = started("sms-wait");
    let out = sb.paddock(&["sms", "wait", "--timeout", "1", "--to", "15559998888"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");

    http(
        &sb,
        "POST",
        "/sms",
        &[JSON],
        r#"{"to":"+15559998888","body":"Code 777123"}"#,
    );
    let out = sb.paddock(&[
        "--json",
        "sms",
        "wait",
        "--timeout",
        "5",
        "--contains",
        "777123",
    ]);
    assert!(out.status.success(), "{out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["body"], "Code 777123");

    // --new ignores what is already there.
    let out = sb.paddock(&["sms", "wait", "--timeout", "1", "--new"]);
    assert_eq!(out.status.code(), Some(1));

    // clear + config + send
    sb.paddock_ok(&["sms", "clear"]);
    assert_eq!(sb.json(&["sms", "list"]).as_array().unwrap().len(), 0);
    let cfg = sb.json(&["sms", "config"]);
    assert_eq!(cfg["port"], sb.ports.sms);
    sb.paddock_ok(&["sms", "send", "--body", "hello from the CLI"]);
    assert_eq!(sb.json(&["sms", "latest"])["body"], "hello from the CLI");
}

#[test]
fn mail_latest_wait_delete_config() {
    let sb = started("sms-mail-cli");
    sb.paddock_ok(&[
        "mail",
        "send",
        "--to",
        "ada@example.test",
        "--subject",
        "Reset please",
    ]);
    let latest = sb.json(&["mail", "latest"]);
    assert_eq!(latest["subject"], "Reset please");
    let out = sb.paddock(&[
        "--json",
        "mail",
        "wait",
        "--timeout",
        "3",
        "--search",
        "reset",
    ]);
    assert!(out.status.success());
    let out = sb.paddock(&["mail", "wait", "--timeout", "1", "--new"]);
    assert_eq!(out.status.code(), Some(1));
    let cfg = sb.json(&["mail", "config"]);
    assert_eq!(cfg["env"]["MAIL_MAILER"], "smtp");
    assert_eq!(cfg["port"], sb.ports.smtp);
    let id = latest["id"].as_str().unwrap().to_string();
    sb.paddock_ok(&["mail", "delete", &id]);
    assert_eq!(sb.json(&["mail", "list"]).as_array().unwrap().len(), 0);
}

fn http_raw(
    sb: &Sandbox,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", sb.ports.sms)).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    let _ = s.write_all(req.as_bytes());
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    let status = out
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (
        status,
        out.split("\r\n\r\n").nth(1).unwrap_or("").to_string(),
    )
}

/// Like `http` but with an explicit Host header.
fn http_host(
    sb: &Sandbox,
    method: &str,
    path: &str,
    host: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let mut h = vec![("Host", host)];
    h.extend_from_slice(headers);
    http_raw(sb, method, path, &h, body)
}

#[test]
fn browsers_and_rebound_hosts_cannot_read_or_inject() {
    let sb = started("sms-guard");
    let port = sb.ports.sms;
    // A normal SDK-style request works (Host 127.0.0.1:<port>, no Origin).
    let (st, _) = http(
        &sb,
        "POST",
        "/sms",
        &[JSON],
        r#"{"to":"+15551234567","body":"secret otp 123456"}"#,
    );
    assert_eq!(st, 201);
    let own = format!("127.0.0.1:{port}");
    let (st, body) = http_host(&sb, "GET", TWILIO, &own, &[], "");
    assert_eq!(st, 200, "{body}");

    // DNS rebinding: attacker hostname resolving to 127.0.0.1.
    let evil = format!("evil.example:{port}");
    let (st, body) = http_host(&sb, "GET", TWILIO, &evil, &[], "");
    assert_eq!(st, 403);
    assert!(!body.contains("123456"));
    let (st, _) = http_host(
        &sb,
        "POST",
        "/sms",
        &evil,
        &[JSON],
        r#"{"to":"+1555","body":"x"}"#,
    );
    assert_eq!(st, 403);
    // Right name, wrong port.
    let (st, _) = http_host(&sb, "GET", TWILIO, "127.0.0.1:9", &[], "");
    assert_eq!(st, 403);
    // The proxied name works.
    let (st, _) = http_host(&sb, "GET", TWILIO, "sms.test", &[], "");
    assert_eq!(st, 200);

    // Cross-origin browser requests.
    let (st, body) = http_host(
        &sb,
        "GET",
        TWILIO,
        &own,
        &[("Origin", "https://evil.example")],
        "",
    );
    assert_eq!(st, 403);
    assert!(!body.contains("123456"));
    let (st, _) = http_host(
        &sb,
        "GET",
        TWILIO,
        &own,
        &[("Sec-Fetch-Site", "cross-site")],
        "",
    );
    assert_eq!(st, 403);
    let (st, _) = http_host(
        &sb,
        "POST",
        "/sms",
        &own,
        &[JSON, ("Origin", "https://evil.example")],
        r#"{"to":"+1555","body":"x"}"#,
    );
    assert_eq!(st, 403);
    // Preflight is refused.
    let (st, _) = http_host(
        &sb,
        "OPTIONS",
        "/sms",
        &own,
        &[("Access-Control-Request-Method", "POST")],
        "",
    );
    assert_eq!(st, 405);
    // A "simple" text/plain cross-site form post cannot inject.
    let (st, _) = http_host(
        &sb,
        "POST",
        "/sms",
        &own,
        &[("Content-Type", "text/plain")],
        r#"{"to":"+1555","body":"x"}"#,
    );
    assert_eq!(st, 415);
    assert_eq!(sb.json(&["sms", "list"]).as_array().unwrap().len(), 1);
}
