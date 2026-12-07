//! API client + OpenAPI against a real `paddockd` in a sandbox.
#![cfg(unix)]

mod common;
use common::*;

use std::io::{Read, Write};
use std::net::TcpStream;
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

const SPEC: &str = r##"{"openapi":"3.0.3","info":{"title":"Demo","version":"1"},"paths":{
 "/api/users":{"get":{"tags":["users"],"responses":{"200":{"description":"ok","content":{"application/json":{"example":[{"id":1}]}}}}}},
 "/api/users/{id}":{"get":{"tags":["users"],"parameters":[{"name":"id","in":"path","required":true,"schema":{"type":"integer"}}],"responses":{"200":{"description":"ok","content":{"application/json":{"schema":{"type":"object","properties":{"id":{"type":"integer"}}}}}}}}}}}"##;

#[test]
fn api_client_sends_only_to_local_sites_masks_secrets_and_mocks_a_spec() {
    let sb = Sandbox::new("api");
    sb.start_daemon();
    let dir = sb.static_site("demo-api", "<!doctype html><title>x</title>");
    std::fs::write(dir.join("openapi.json"), SPEC).unwrap();
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "demo-api"]);
    let token =
        std::fs::read_to_string(sb.root.join("r/paddock/tinker-token")).expect("token file");
    let tok = Some(token.trim());

    // Writes and sends need the token; reads do not.
    assert_eq!(viewer(&sb, "POST", "/api/send", None, "{}").0, 403);
    assert_eq!(viewer(&sb, "POST", "/api/save", None, "{}").0, 403);
    assert_eq!(viewer(&sb, "POST", "/api/discover", None, "{}").0, 403);
    assert_eq!(viewer(&sb, "POST", "/api/mock", None, "{}").0, 403);
    assert_eq!(viewer(&sb, "GET", "/api", None, "").0, 200);
    let list = json_of(viewer(&sb, "GET", "/api.json", None, ""));
    let host = list["sites"][0]["host"].as_str().unwrap().to_string();
    assert_eq!(list["collections"].as_array().unwrap().len(), 0);

    // A collection with a secret variable; the page never gets the secret back.
    let envs = json!({"local": {"base": {"value": format!("http://{host}"), "secret": false}, "token": {"value": "s3cr3t-value", "secret": true}}});
    assert_eq!(
        json_of(viewer(
            &sb,
            "POST",
            "/api/env",
            tok,
            &json!({"collection": "shop", "envs": envs}).to_string()
        ))["ok"],
        true
    );
    let req = json!({"method": "GET", "url": "{{base}}/openapi.json", "query": [["k", "{{token}}"]], "headers": [["Authorization", "Bearer {{token}}"]]});
    assert_eq!(
        json_of(viewer(
            &sb,
            "POST",
            "/api/save",
            tok,
            &json!({"collection": "shop", "name": "spec", "request": req}).to_string()
        ))["ok"],
        true
    );
    let (_, raw) = viewer(&sb, "GET", "/api.json", None, "");
    assert!(!raw.contains("s3cr3t-value"), "{raw}");
    let list: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(list["collections"][0]["requests"][0]["name"], "spec");
    // Files: 0600 plain JSON.
    use std::os::unix::fs::PermissionsExt;
    let f = sb.paddock_dir().join("api/shop/spec.json");
    assert_eq!(
        std::fs::metadata(&f).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // Send through the proxy: the response is the site's own file; history carries `{{token}}`, not the value.
    let sent = json_of(viewer(
        &sb,
        "POST",
        "/api/send",
        tok,
        &json!({"collection": "shop", "env": "local", "request": req}).to_string(),
    ));
    assert_eq!(sent["ok"], true, "{sent}\n{}", sb.log_tail());
    assert_eq!(sent["status"], 200);
    assert!(sent["body"].as_str().unwrap().contains("\"openapi\""));
    assert!(
        sent["curl"].as_str().unwrap().contains("{{token}}")
            && !sent.to_string().contains("s3cr3t-value"),
        "{sent}"
    );
    let (_, raw) = viewer(&sb, "GET", "/api.json", None, "");
    assert!(!raw.contains("s3cr3t-value"));
    assert!(raw.contains("k={{token}}"), "{raw}");

    // Anything that is not a registry site is refused, as is an undefined variable.
    for url in [
        "http://example.com/",
        "http://127.0.0.1:9912/",
        "{{nope}}/x",
    ] {
        let bad = json_of(viewer(&sb, "POST", "/api/send", tok, &json!({"collection": "shop", "env": "local", "request": {"method": "GET", "url": url}}).to_string()));
        assert_eq!(bad["ok"], false, "{url}: {bad}");
    }

    // OpenAPI: discovered at /openapi.json, then a mock from it (not clobbering a second time).
    let found = json_of(viewer(
        &sb,
        "POST",
        "/api/discover",
        tok,
        &json!({"site": "demo-api"}).to_string(),
    ));
    assert_eq!(found["ok"], true, "{found}");
    assert_eq!(found["source"], "/openapi.json");
    assert_eq!(found["spec"]["op_count"], 2);
    let made = json_of(viewer(
        &sb,
        "POST",
        "/api/mock",
        tok,
        &json!({"site": "demo-api", "path": "/openapi.json"}).to_string(),
    ));
    assert_eq!(made["ok"], true, "{made}");
    let toml = std::fs::read_to_string(sb.paddock_dir().join("mocks/demo-api.toml")).unwrap();
    assert!(toml.contains("/api/users/:id"), "{toml}");
    let again = json_of(viewer(
        &sb,
        "POST",
        "/api/mock",
        tok,
        &json!({"site": "demo-api", "path": "/openapi.json"}).to_string(),
    ));
    assert_eq!(again["ok"], false);
    let none = json_of(viewer(
        &sb,
        "POST",
        "/api/discover",
        tok,
        &json!({"site": "demo-api", "path": "/missing.json"}).to_string(),
    ));
    assert_eq!(none["ok"], false);

    // Names that try to leave the store are refused.
    let evil = json_of(viewer(
        &sb,
        "POST",
        "/api/save",
        tok,
        &json!({"collection": "../x", "name": "a", "request": req}).to_string(),
    ));
    assert_eq!(evil["ok"], false);
    assert!(!sb.paddock_dir().join("x").exists());
}
