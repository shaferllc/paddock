//! Real staging/production probes and remote logs against a real `paddockd` in a sandbox.
//!
//! Nothing here reaches the network: every real-site request is refused before connecting (no
//! confirmation, a local or private address, a wrong typed host), which is exactly what must hold.
//! The positive wire paths are unit-tested in the daemon with a loopback stand-in server.
#![cfg(unix)]

mod common;
use common::*;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

fn raw(port: u16, head: &str, body: &str) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    s.write_all(head.as_bytes()).unwrap();
    s.write_all(body.as_bytes()).unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    let text = String::from_utf8_lossy(&out).into_owned();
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

fn viewer(
    sb: &Sandbox,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: &str,
) -> (u16, String) {
    let tok = token
        .map(|t| format!("x-paddock-tinker: {t}\r\n"))
        .unwrap_or_default();
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nSec-Fetch-Site: same-origin\r\nConnection: close\r\n{tok}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        sb.ports.dumps,
        body.len()
    );
    raw(sb.ports.dumps, &head, body)
}

fn json_of(r: (u16, String)) -> Value {
    assert_eq!(r.0, 200, "{}", r.1);
    serde_json::from_str(&r.1).unwrap_or_else(|e| panic!("{e}: {}", r.1))
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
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

#[test]
fn real_site_audits_and_replays_are_refused_until_confirmed_and_never_reach_private_addresses() {
    let sb = Sandbox::new("envp");
    let hooks = free_port();
    sb.set_env("PADDOCK_HOOKS_PORT", &hooks.to_string());
    sb.start_daemon();
    let dir = sb.static_site("shopsite", "<!doctype html><title>x</title>");
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "shopsite"]);
    sb.paddock_ok(&[
        "links",
        "set",
        "shopsite",
        "staging",
        "https://staging.example.com/app?secret=SHHH",
    ]);
    let token = std::fs::read_to_string(sb.root.join("r/paddock/tinker-token"))
        .expect("token file")
        .trim()
        .to_string();
    let t = Some(token.as_str());

    // ---- page speed
    // The page learns each link's origin only: never the path or query.
    let lh = json_of(viewer(&sb, "GET", "/lighthouse.json", None, ""));
    assert_eq!(
        lh["links"]["shopsite"]["staging"],
        "https://staging.example.com"
    );
    assert!(!lh.to_string().contains("SHHH"));
    let run = |body: Value| json_of(viewer(&sb, "POST", "/lighthouse/run", t, &body.to_string()));
    assert_eq!(
        viewer(
            &sb,
            "POST",
            "/lighthouse/run",
            None,
            &json!({"site": "shopsite", "env": "staging", "confirm": true}).to_string()
        )
        .0,
        403,
        "needs the access token"
    );
    let r = run(json!({"site": "shopsite", "env": "staging"}));
    assert_eq!(r["ok"], false);
    assert!(r["error"].as_str().unwrap().contains("--i-own-this"), "{r}");
    assert!(!r.to_string().contains("SHHH"));
    let r = run(json!({"site": "shopsite", "env": "production", "confirm": true}));
    assert!(
        r["error"].as_str().unwrap().contains("no production link"),
        "{r}"
    );
    for (url, why) in [
        ("http://127.0.0.1:9/", "local"),
        ("http://shopsite.test/", "local"),
        ("https://u:p@x.example.com/", "user:password"),
        ("http://10.255.255.1/", "private, loopback or link-local"),
        ("http://169.254.169.254/", "private, loopback or link-local"),
    ] {
        let r = run(json!({"site": "shopsite", "env": "staging", "url": url, "confirm": true}));
        assert_eq!(r["ok"], false, "{url}");
        assert!(r["error"].as_str().unwrap().contains(why), "{url}: {r}");
    }
    let r = run(
        json!({"site": "shopsite", "env": "staging", "url": "https://x.example.com/", "confirm": true, "path": "//evil.test/"}),
    );
    assert_eq!(r["ok"], false);
    // Full Lighthouse takes the same gate before it looks for the tool.
    let r = json_of(viewer(
        &sb,
        "POST",
        "/lighthouse/full",
        t,
        &json!({"site": "shopsite", "env": "staging"}).to_string(),
    ));
    assert!(r["error"].as_str().unwrap().contains("--i-own-this"), "{r}");
    assert_eq!(
        json_of(viewer(&sb, "GET", "/lighthouse.json", None, ""))["runs"]
            .as_object()
            .map_or(0, |m| m.len()),
        0,
        "refusals leave no history"
    );

    // ---- webhook replay
    let body = r#"{"id":"evt_1"}"#;
    let cap = format!(
        "POST /h/stripe HTTP/1.1\r\nHost: 127.0.0.1:{hooks}\r\nConnection: close\r\nCookie: session=SECRETCOOKIE\r\nStripe-Signature: t=1,v1=ab\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    assert_eq!(raw(hooks, &cap, body).0, 200);
    let id = json_of(viewer(&sb, "GET", "/webhooks.json", None, ""))[0]["id"]
        .as_u64()
        .expect("capture");
    let replay = |extra: Value| {
        let mut b = json!({"id": id, "site": "shopsite"});
        b.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        json_of(viewer(&sb, "POST", "/webhooks/replay", t, &b.to_string()))
    };
    assert_eq!(
        viewer(
            &sb,
            "POST",
            "/webhooks/replay",
            None,
            &json!({"id": id, "env": "staging"}).to_string()
        )
        .0,
        403
    );
    // A path is mandatory, and the preview is exactly what would go out.
    let r = replay(json!({"env": "staging", "url": "https://shop.example.com/"}));
    assert!(r["error"].as_str().unwrap().contains("--path"), "{r}");
    let r = replay(
        json!({"env": "staging", "url": "https://shop.example.com/", "path": "/hooks/stripe", "preview": true}),
    );
    let p = &r["preview"];
    assert_eq!(
        (
            p["method"].as_str(),
            p["url"].as_str(),
            p["confirm"].as_str()
        ),
        (
            Some("POST"),
            Some("https://shop.example.com/hooks/stripe"),
            Some("shop.example.com")
        ),
        "{r}"
    );
    assert!(
        !r.to_string().to_lowercase().contains("secretcookie")
            && p["dropped"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d == "cookie"),
        "{r}"
    );
    assert!(
        p["dropped"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d == "stripe-signature"),
        "signatures are opt-in"
    );
    let r = replay(
        json!({"env": "staging", "url": "https://shop.example.com/", "path": "/h", "preview": true, "keep_signatures": true}),
    );
    assert!(r["preview"]["headers"]
        .to_string()
        .to_lowercase()
        .contains("stripe-signature"));
    // The link of the site (with its own path) is a target too.
    let r = replay(json!({"env": "staging", "preview": true}));
    assert_eq!(
        r["preview"]["url"], "https://staging.example.com/app?secret=SHHH",
        "the staging link's path is the default; the preview shows the exact request"
    );
    // No send without the typed host; and never to a local or private address, however it is spelled.
    for confirm in ["", "wrong.example.com"] {
        let r = replay(
            json!({"env": "staging", "url": "https://shop.example.com/", "path": "/h", "confirm_host": confirm}),
        );
        assert!(
            r["error"].as_str().unwrap().contains("confirm its host"),
            "{r}"
        );
    }
    for (url, host, why) in [
        ("http://127.0.0.1:1/", "127.0.0.1", "local"),
        ("http://shopsite.test/", "shopsite.test", "local"),
        (
            "http://10.0.0.5/",
            "10.0.0.5",
            "private, loopback or link-local",
        ),
        (
            "http://169.254.169.254/",
            "169.254.169.254",
            "private, loopback or link-local",
        ),
    ] {
        let r =
            replay(json!({"env": "production", "url": url, "path": "/h", "confirm_host": host}));
        assert_eq!(r["ok"], false, "{url}");
        assert!(r["error"].as_str().unwrap().contains(why), "{url}: {r}");
    }
    // The default stays local: no env, no real-site behaviour (a capture replays to the local site).
    let r = replay(json!({"site": "nosuchsite"}));
    assert!(
        r["error"].as_str().unwrap().contains("no site named"),
        "{r}"
    );
}

#[test]
fn remote_logs_reach_live_logs_through_the_token_and_the_remote_listener_serves_nothing_else() {
    let sb = Sandbox::new("rlogs");
    let port = free_port();
    sb.set_env("PADDOCK_INGEST_PORT", &port.to_string());
    sb.paddock_ok(&[
        "ingest",
        "enable",
        "--env",
        "production",
        "--tunnel",
        "https://paddock.example.com",
    ]);
    sb.start_daemon();
    let cfg: Value = serde_json::from_str(
        &std::fs::read_to_string(sb.paddock_dir().join("state/ingest.json")).unwrap(),
    )
    .unwrap();
    let tok = cfg["tokens"][0]["token"].as_str().unwrap().to_string();
    assert!(
        wait_until(30, || TcpStream::connect(("127.0.0.1", port)).is_ok()),
        "{}",
        sb.log_tail()
    );

    let post = |path: &str, auth: Option<&str>, body: &str| {
        let a = auth
            .map(|t| format!("Authorization: Bearer {t}\r\n"))
            .unwrap_or_default();
        raw(port, &format!("POST {path} HTTP/1.1\r\nHost: paddock.example.com\r\nConnection: close\r\n{a}X-Paddock-Site: shop\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", body.len()), body)
    };
    let line = r#"{"level":"error","message":"charge failed password=hunter2 sk_live_abcdefghij","logger":"billing","environment":"local"}"#;
    assert_eq!(post("/ingest/logs", None, line).0, 401);
    assert_eq!(post("/ingest/logs", Some("pdk_nope"), line).0, 401);
    assert_eq!(post("/ingest/logs", Some(&tok), line).0, 200);
    assert_eq!(
        post(
            "/logs",
            Some(&tok),
            r#"{"lines":[{"level":"info","message":"second"}]}"#
        )
        .0,
        200
    );

    // The viewer's Live logs list the source and tail it: environment from the token, secrets masked.
    let srcs = json_of(viewer(&sb, "GET", "/logs/sources.json", None, ""));
    let s = srcs["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "remote:production/shop")
        .unwrap_or_else(|| panic!("{srcs}"));
    assert_eq!(s["environment"], "production");
    let tail = json_of(viewer(
        &sb,
        "GET",
        "/logs/tail.json?source=remote%3Aproduction%2Fshop",
        None,
        "",
    ));
    let lines = tail["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 2, "{tail}");
    assert_eq!(
        (lines[0]["environment"].as_str(), lines[0]["level"].as_str()),
        (Some("production"), Some("ERROR"))
    );
    assert!(
        lines[0]["text"].as_str().unwrap().contains("charge failed")
            && !tail.to_string().contains("hunter2")
            && !tail.to_string().contains("sk_live"),
        "{tail}"
    );
    let next = tail["next"].as_u64().unwrap();
    assert_eq!(post("/logs", Some(&tok), r#"{"message":"third"}"#).0, 200);
    let more = json_of(viewer(
        &sb,
        "GET",
        &format!("/logs/tail.json?source=remote%3Aproduction%2Fshop&after={next}"),
        None,
        "",
    ));
    assert_eq!(more["lines"].as_array().unwrap().len(), 1);
    // The page ships the environment filter and badge from the shared helpers.
    let page = viewer(&sb, "GET", "/logs", None, "").1;
    assert!(page.contains("envFilter('logs'") && page.contains("envBadge("));

    // The tunnel side never serves the viewer: GET /logs and the JSON feeds are 404 even with a valid token.
    for p in [
        "/logs",
        "/logs/sources.json",
        "/logs/tail.json?source=remote%3Aproduction%2Fshop",
        "/ingest/logs",
    ] {
        let auth = format!("Authorization: Bearer {tok}\r\n");
        let (st, _) = raw(
            port,
            &format!(
                "GET {p} HTTP/1.1\r\nHost: paddock.example.com\r\nConnection: close\r\n{auth}\r\n"
            ),
            "",
        );
        assert_eq!(st, 404, "GET {p}");
    }
}

/// Needs the internet (example.com is IANA's): `cargo test -p paddockd --test e2e_environments -- --ignored`.
/// The one place the public path (resolve, check, TLS with the web PKI, send) runs end to end.
#[test]
#[ignore = "needs the internet"]
fn live_a_public_site_can_be_audited_and_replayed_to() {
    let sb = Sandbox::new("envlive");
    let hooks = free_port();
    sb.set_env("PADDOCK_HOOKS_PORT", &hooks.to_string());
    sb.start_daemon();
    let dir = sb.static_site("livesite", "<!doctype html><title>x</title>");
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "livesite"]);
    sb.paddock_ok(&[
        "links",
        "set",
        "livesite",
        "staging",
        "https://example.com/",
    ]);
    let token = std::fs::read_to_string(sb.root.join("r/paddock/tinker-token"))
        .unwrap()
        .trim()
        .to_string();
    let t = Some(token.as_str());

    let r = json_of(viewer(
        &sb,
        "POST",
        "/lighthouse/run",
        t,
        &json!({"site": "livesite", "env": "staging", "confirm": true}).to_string(),
    ));
    assert_eq!(r["ok"], true, "{r}\n{}", sb.log_tail());
    let run = &r["run"];
    assert_eq!(
        (
            run["environment"].as_str(),
            run["target"].as_str(),
            run["key"].as_str(),
            run["tls"].as_bool()
        ),
        (
            Some("staging"),
            Some("https://example.com"),
            Some("livesite@staging"),
            Some(true)
        ),
        "{run}"
    );
    assert_eq!(run["status"], 200);
    let h = json_of(viewer(&sb, "GET", "/lighthouse.json", None, ""));
    assert_eq!(h["runs"]["livesite@staging"].as_array().unwrap().len(), 1);
    assert!(
        h["runs"]["livesite"].is_null(),
        "remote runs never land in the local history"
    );

    // The real Lighthouse (headless Chrome pinned to the checked address), when it is installed.
    if have("lighthouse") {
        let r = json_of(viewer(
            &sb,
            "POST",
            "/lighthouse/full",
            t,
            &json!({"site": "livesite", "env": "staging", "confirm": true}).to_string(),
        ));
        assert_eq!(r["ok"], true, "{r}");
        assert!(
            wait_until(150, || json_of(viewer(
                &sb,
                "GET",
                "/lighthouse.json",
                None,
                ""
            ))["full"]["livesite@staging"]["at_ms"]
                .is_u64()),
            "no full Lighthouse result"
        );
        let f = json_of(viewer(&sb, "GET", "/lighthouse.json", None, ""))["full"]
            ["livesite@staging"]
            .clone();
        assert_eq!(
            (
                f["ok"].as_bool(),
                f["environment"].as_str(),
                f["url"].as_str()
            ),
            (Some(true), Some("staging"), Some("https://example.com/")),
            "{f}"
        );
        assert!(f["scores"]["performance"]["score"].is_number(), "{f}");
        eprintln!(
            "full Lighthouse against example.com (pinned Chrome): {}",
            f["scores"]
        );
    }

    let body = r#"{"id":"evt_1"}"#;
    let cap = format!("POST /h/x HTTP/1.1\r\nHost: 127.0.0.1:{hooks}\r\nConnection: close\r\nCookie: a=b\r\nContent-Length: {}\r\n\r\n", body.len());
    assert_eq!(raw(hooks, &cap, body).0, 200);
    let id = json_of(viewer(&sb, "GET", "/webhooks.json", None, ""))[0]["id"]
        .as_u64()
        .unwrap();
    let send = json!({"id": id, "site": "livesite", "env": "staging", "path": "/", "confirm_host": "example.com"});
    let r = json_of(viewer(
        &sb,
        "POST",
        "/webhooks/replay",
        t,
        &send.to_string(),
    ));
    assert_eq!(r["ok"], true, "{r}\n{}", sb.log_tail());
    assert!(
        r["status"].as_u64().is_some() && r["to"] == "https://example.com/",
        "{r}"
    );
    assert!(
        sb.log_tail()
            .contains("remote webhook-replay env=staging target=https://example.com"),
        "{}",
        sb.log_tail()
    );
}
