//! End-to-end: the management API, the dashboard and `paddock mcp` against a
//! real `paddockd` in a scratch HOME (see `common` for the isolation rules).
#![cfg(unix)]

mod common;
use common::*;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Value};

/// One raw request to the dumps listener; returns (status, body).
fn http(
    sb: &Sandbox,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let port = sb.ports.dumps;
    let mut s = (0..100)
        .find_map(|_| {
            TcpStream::connect(("127.0.0.1", port))
                .map_err(|_| std::thread::sleep(Duration::from_millis(100)))
                .ok()
        })
        .expect("dumps listener never came up");
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let mut req = format!(
        "{method} {path} HTTP/1.0\r\nContent-Length: {}\r\n",
        body.len()
    )
    .into_bytes();
    if !headers.iter().any(|(k, _)| *k == "Host") {
        req.extend(format!("Host: 127.0.0.1:{port}\r\n").bytes());
    }
    for (k, v) in headers {
        req.extend(format!("{k}: {v}\r\n").bytes());
    }
    req.extend(format!("\r\n{body}").bytes());
    s.write_all(&req).unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    let text = String::from_utf8_lossy(&out).to_string();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = text.split_once("\r\n\r\n").map_or("", |x| x.1).to_string();
    (status, body)
}

fn api(sb: &Sandbox, token: &str, method: &str, path: &str, body: Value) -> (u16, Value) {
    let auth = format!("Bearer {token}");
    let body = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let (status, text) = http(
        sb,
        method,
        &format!("/api/v1{path}"),
        &[
            ("Authorization", &auth),
            ("Content-Type", "application/json"),
        ],
        &body,
    );
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

fn mcp(sb: &Sandbox, flags: &[&str], messages: &[Value]) -> Vec<Value> {
    let mut args = vec!["mcp"];
    args.extend(flags);
    let mut child = sb
        .command(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for m in messages {
        writeln!(stdin, "{m}").unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn tool(id: u32, name: &str, args: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args}})
}

#[test]
fn the_management_api_end_to_end() {
    let sb = Sandbox::new("manage");
    sb.start_daemon();
    let token = sb.paddock_ok(&["api", "token"]).trim().to_string();
    assert_eq!(token.len(), 64);

    // the dashboard is a static page; the API is closed without the token
    let (st, page) = http(&sb, "GET", "/dashboard", &[], "");
    assert!(st == 200 && page.contains("/api/v1"), "{st}");
    assert!(!page.contains(&token));
    assert_eq!(http(&sb, "GET", "/api/v1/sites", &[], "").0, 401);
    let auth = format!("Bearer {token}");
    for extra in [
        ("Host", "evil.test"),
        ("Origin", "http://evil.test"),
        ("Sec-Fetch-Site", "cross-site"),
    ] {
        let h = [("Authorization", auth.as_str()), extra];
        assert_eq!(
            http(&sb, "GET", "/api/v1/sites", &h, "").0,
            403,
            "{extra:?}"
        );
    }

    // link, read, organise, unlink
    let dir = sb.static_site("shop", "hi");
    let (st, v) = api(
        &sb,
        &token,
        "POST",
        "/sites",
        json!({"path": dir, "name": "shop"}),
    );
    assert_eq!(st, 200, "{v}");
    let (st, v) = api(&sb, &token, "GET", "/sites/shop", Value::Null);
    assert!(st == 200 && v["name"] == "shop", "{v}");
    let (st, v) = api(
        &sb,
        &token,
        "POST",
        "/sites/shop/project",
        json!({"name": "Store"}),
    );
    assert_eq!(st, 200, "{v}");
    let (_, v) = api(&sb, &token, "GET", "/organization", Value::Null);
    assert_eq!(v["projects"]["store"], json!(["shop"]), "{v}");

    // reads leave the config alone, and a GET cannot reach a write
    let config = || std::fs::read_to_string(sb.paddock_dir().join("config.toml")).unwrap();
    let before = config();
    for p in [
        "/status",
        "/sites",
        "/services",
        "/services/versions",
        "/organization",
        "/php",
        "/runtimes",
        "/mail",
        "/jobs",
        "/openapi.json",
    ] {
        let (st, v) = api(&sb, &token, "GET", p, Value::Null);
        assert_eq!(st, 200, "{p}: {v}");
    }
    assert_eq!(
        api(&sb, &token, "GET", "/backends/repair", Value::Null).0,
        405
    );
    // reads and jobs that go through the CLI binary
    for p in ["/doctor", "/health?site=shop"] {
        let (st, v) = api(&sb, &token, "GET", p, Value::Null);
        assert!(st == 200 && v.get("output").is_none(), "{p}: {st} {v}");
    }
    let (st, v) = api(
        &sb,
        &token,
        "DELETE",
        "/runtimes/go/0.0.1",
        json!({"confirm": "go/0.0.1"}),
    );
    assert_eq!(st, 202, "{v}");
    let job = format!("/jobs/{}", v["job"].as_str().unwrap());
    let done = (0..100)
        .find_map(|_| {
            std::thread::sleep(Duration::from_millis(100));
            let (_, j) = api(&sb, &token, "GET", &job, Value::Null);
            (j["state"] != "running").then_some(j)
        })
        .expect("job never finished");
    assert_eq!(done["state"], "failed", "{done}");
    assert_eq!(config(), before);

    // destructive needs the name
    let (st, v) = api(
        &sb,
        &token,
        "DELETE",
        "/sites/shop",
        json!({"confirm": "yes"}),
    );
    assert_eq!(st, 400, "{v}");
    assert_eq!(api(&sb, &token, "GET", "/sites/shop", Value::Null).0, 200);

    // MCP: read-only by default
    let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
    let r = mcp(
        &sb,
        &[],
        &[
            list.clone(),
            tool(2, "api_site_get", json!({"site": "shop"})),
            tool(
                3,
                "api_site_unlink",
                json!({"site": "shop", "confirm": "shop"}),
            ),
        ],
    );
    let names = r[0]["result"]["tools"].to_string();
    assert!(!names.contains("api_site_unlink") && !names.contains("start_service"));
    assert_eq!(r[1]["result"]["isError"], false, "{}", r[1]);
    assert!(r[2].get("error").is_some(), "{}", r[2]);
    assert_eq!(api(&sb, &token, "GET", "/sites/shop", Value::Null).0, 200);

    // and with the opt-in, still only with confirm
    let r = mcp(
        &sb,
        &["--allow-manage"],
        &[
            tool(1, "api_site_unlink", json!({"site": "shop"})),
            tool(
                2,
                "api_site_unlink",
                json!({"site": "shop", "confirm": "shop"}),
            ),
        ],
    );
    assert_eq!(r[0]["result"]["isError"], true);
    assert_eq!(r[1]["result"]["isError"], false, "{}", r[1]);
    assert_eq!(api(&sb, &token, "GET", "/sites/shop", Value::Null).0, 404);

    // rotate takes effect without a restart
    let new = sb.paddock_ok(&["api", "rotate"]).trim().to_string();
    assert_eq!(api(&sb, &token, "GET", "/status", Value::Null).0, 401);
    assert_eq!(api(&sb, &new, "GET", "/status", Value::Null).0, 200);

    // the audit log records the changes and no secret
    let audit = std::fs::read_to_string(sb.paddock_dir().join("logs/api-audit.log")).unwrap();
    assert!(
        audit.contains("site_unlink") && audit.contains("site_link"),
        "{audit}"
    );
    assert!(!audit.contains(&token) && !audit.contains(&new));
}
