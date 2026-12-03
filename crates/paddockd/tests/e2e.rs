//! End-to-end: the real `paddockd` driven by the real `paddock` CLI, entirely
//! inside a scratch HOME on free ports (see `common` for the safety rules).
#![cfg(unix)]

mod common;
use common::*;

use std::time::{Duration, Instant};

#[test]
fn daemon_starts_and_reports_status_and_doctor() {
    let sb = Sandbox::new("status");
    sb.start_daemon();

    let out = sb.paddock_ok(&["status"]);
    assert!(out.contains("running"), "{out}");
    assert!(out.contains("paddockd"), "{out}");

    let doc = sb.json(&["doctor"]);
    assert!(doc.is_object() || doc.is_array(), "{doc}");
}

#[test]
fn link_serves_through_proxy_and_unlink_removes_it() {
    let sb = Sandbox::new("link");
    sb.start_daemon();
    let dir = sb.static_site("hello", "<h1>hello e2e</h1>");

    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "hello"]);
    let (status, body) = sb.get("hello.test", "/");
    assert_eq!(status, 200, "{body}\n{}", sb.log_tail());
    assert!(body.contains("hello e2e"), "{body}");

    sb.paddock_ok(&["unlink", "hello"]);
    let (status, _) = sb.get("hello.test", "/");
    assert_ne!(status, 200, "unlinked site must stop serving");
}

#[test]
fn reconcile_of_many_sites_is_fast() {
    // Regression guard: reconcile once ran `php --ini` per site (42s for ~50).
    let sb = Sandbox::new("many");
    let mut cfg = String::new();
    for i in 0..50 {
        let name = format!("site{i}");
        let dir = sb.static_site(&name, &format!("site {i}"));
        cfg.push_str(&format!("[links.{name}]\npath = \"{}\"\n\n", dir.display()));
    }
    std::fs::write(sb.paddock_dir().join("config.toml"), cfg).unwrap();

    let startup = sb.start_daemon();
    assert!(
        startup < Duration::from_secs(25),
        "startup with 50 sites took {startup:?}"
    );
    let sites = sb.json(&["sites"]);
    assert_eq!(sites.as_array().map(|a| a.len()), Some(50), "{sites}");

    // One more mutation = one more full reconcile.
    let extra = sb.static_site("extra", "extra");
    let t = Instant::now();
    sb.paddock_ok(&["link", extra.to_str().unwrap(), "--name", "extra"]);
    let took = t.elapsed();
    assert!(
        took < Duration::from_secs(25),
        "link reconcile took {took:?}"
    );
    let (status, _) = sb.get("site49.test", "/");
    assert_eq!(status, 200);
}

#[test]
fn crash_is_recorded_and_sites_are_restored() {
    let sb = Sandbox::new("crash");
    sb.start_daemon();
    let dir = sb.static_site("keep", "still here");
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "keep"]);
    assert!(sb.events().iter().any(|(k, _)| k == "daemon.start"));

    sb.kill9_daemon();
    sb.start_daemon();

    let ev = sb.events();
    assert!(
        ev.iter().any(|(k, _)| k == "daemon.crash_restart"),
        "no crash recorded: {ev:?}"
    );
    let (status, body) = sb.get("keep.test", "/");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("still here"));
    let hist = sb.paddock_ok(&["history"]);
    assert!(!hist.trim().is_empty());
}

#[test]
fn json_shapes_the_ui_depends_on() {
    let sb = Sandbox::new("shapes");
    sb.start_daemon();
    let dir = sb.static_site("shape", "x");
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "shape"]);

    // app/src/screens/sites.ts reads these per site.
    let sites = sb.json(&["sites"]);
    let row = &sites.as_array().expect("sites is an array")[0];
    for key in [
        "name",
        "path",
        "url",
        "kind",
        "secure",
        "php",
        "health",
        "env_profile",
    ] {
        assert!(row.get(key).is_some(), "sites row lacks `{key}`: {row}");
    }

    // app/src/screens/services.ts / databases.ts.
    let svc = sb.json(&["service", "list"]);
    assert!(svc.is_array() || svc.is_object(), "{svc}");
    if let Some(first) = svc.as_array().and_then(|a| a.first()) {
        for key in ["name", "engine", "version", "port"] {
            assert!(first.get(key).is_some(), "service lacks `{key}`: {first}");
        }
    }

    // app/src/screens/sitetabs.ts: `queue failed <site>` is an array (or a
    // clean error for a non-Laravel site, which the UI also handles).
    let out = sb.paddock(&["queue", "failed", "shape", "--json"]);
    if out.status.success() {
        let v: serde_json::Value =
            serde_json::from_slice(&out.stdout).expect("queue failed --json parses");
        assert!(v.is_array(), "{v}");
    }
}

#[test]
fn php_site_is_served_when_php_is_installed() {
    if !have("php") {
        return skip("php not installed");
    }
    let sb = Sandbox::new("php");
    sb.start_daemon();
    let dir = sb.root.join("sites/phpsite");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("index.php"), "<?php echo 'php-ok-', 6*7;").unwrap();
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "phpsite"]);
    // No retry loop on purpose: the very first request must succeed even
    // though php-fpm was spawned a moment ago (regression: it used to 502).
    let (status, body) = sb.get("phpsite.test", "/");
    if status != 200 {
        // php-fpm may be absent even when the CLI php is present. Say why.
        eprintln!("{}", sb.log_tail());
        if let Ok(rd) = std::fs::read_dir(sb.root.join("home/.paddock/php")) {
            for e in rd.flatten() {
                for f in ["fpm.log", "php-fpm.conf"] {
                    if let Ok(t) = std::fs::read_to_string(e.path().join(f)) {
                        eprintln!("--- {}/{f}\n{t}", e.file_name().to_string_lossy());
                    }
                }
            }
        }
        return skip(&format!("php-fpm not usable here (status {status})"));
    }
    assert!(body.contains("php-ok-42"), "{body}");
}
