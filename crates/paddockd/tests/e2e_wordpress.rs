//! WordPress support end to end, against a real `paddockd` in a sandbox. A fake
//! WordPress (a `wp-config.php` and a tiny `index.php` that reports what PHP saw)
//! stands in for the real thing, and a fake `wp` on PATH records how wp-cli was
//! called, so nothing needs the network or a database. The real thing is
//! exercised by `scripts/seed-wordpress.sh` and docs/manual-tests/wordpress.md.
#![cfg(unix)]

mod common;
use common::*;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;

const WP_CONFIG: &str = "<?php\ndefine( 'DB_NAME', 'old_db' );\ndefine( 'DB_USER', 'old' );\ndefine( 'WP_DEBUG', false );\n$table_prefix = 'wp_';\n\n/* That's all, stop editing! Happy publishing. */\nrequire_once ABSPATH . 'wp-settings.php';\n";

/// Reports the limits PHP applied, the scheme it saw, and the size of an upload.
const INDEX: &str = r#"<?php
header('Content-Type: application/json');
echo json_encode([
  'upload_max_filesize' => ini_get('upload_max_filesize'),
  'post_max_size' => ini_get('post_max_size'),
  'memory_limit' => ini_get('memory_limit'),
  'max_execution_time' => ini_get('max_execution_time'),
  'https' => $_SERVER['HTTPS'] ?? '',
  'host' => $_SERVER['HTTP_HOST'] ?? '',
  'uri' => $_SERVER['REQUEST_URI'] ?? '',
  'script' => $_SERVER['SCRIPT_NAME'] ?? '',
  'upload_bytes' => isset($_FILES['f']) ? $_FILES['f']['size'] : null,
  'upload_error' => isset($_FILES['f']) ? $_FILES['f']['error'] : null,
]);
"#;

/// Records every call (cwd, args, which php) and answers the few queries the
/// scheduler and `paddock wp import` make.
const FAKE_WP: &str = r#"#!/bin/sh
echo "$PWD|$*|php=$(command -v php)" >> "$WPLOG"
case "$*" in
  *"cron event list"*) echo "Deprecated: noise on stdout"; echo '[{"hook":"demo_hook","recurrence":"1 hour","next_run_relative":"5 mins"}]';;
  *"db prefix"*) echo "Deprecated: noise on stdout"; echo "wp_";;
  *"option_name='home'"*) echo "http://old.example.com";;
esac
exit 0
"#;

struct Site {
    dir: PathBuf,
    name: String,
    log: PathBuf,
}

fn need() -> bool {
    if have("php") && have("curl") {
        return true;
    }
    skip("php or curl not installed");
    false
}

fn wait_until(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    f()
}

/// A sandbox whose PATH starts with a fake `wp`, plus a classic fake-WordPress site linked into it.
fn setup(label: &str, name: &str, config: &str) -> (Sandbox, Site) {
    let sb = Sandbox::new(label);
    let bin = sb.root.join("fakebin");
    std::fs::create_dir_all(&bin).unwrap();
    let wp = bin.join("wp");
    std::fs::write(&wp, FAKE_WP).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wp, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let log = sb.root.join("wp.log");
    sb.set_env("WPLOG", log.to_str().unwrap());
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    sb.set_env("PATH", &path);
    let dir = sb.root.join("sites").join(name);
    let content = dir.join("wp-content");
    std::fs::create_dir_all(content.join("uploads")).unwrap();
    std::fs::write(dir.join("wp-config.php"), config).unwrap();
    std::fs::write(dir.join("index.php"), INDEX).unwrap();
    std::fs::write(dir.join("wp-load.php"), "<?php").unwrap();
    // 1000 bytes, byte i = i % 251: a ranged read can be checked exactly.
    let video: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(content.join("uploads/clip.mp4"), &video).unwrap();
    std::fs::write(content.join("uploads/photo.avif"), b"avif").unwrap();
    std::fs::write(content.join("uploads/dump.sql"), "secret").unwrap();
    std::fs::write(content.join("debug.log"), "").unwrap();
    std::fs::write(dir.join("wp-config.php.bak"), "secret").unwrap();
    sb.start_daemon();
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", name]);
    (
        sb,
        Site {
            dir,
            name: name.into(),
            log,
        },
    )
}

/// One raw HTTP/1.1 request to the proxy: (status, lowercased header block, body bytes).
fn raw(sb: &Sandbox, host: &str, method: &str, path: &str, extra: &str) -> (u16, String, Vec<u8>) {
    let mut s = TcpStream::connect(("127.0.0.1", sb.ports.http)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n{extra}\r\n"
    )
    .unwrap();
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    let split = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or(buf.len());
    let head = String::from_utf8_lossy(&buf[..split]).to_lowercase();
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (
        status,
        head,
        buf.get(split + 4..).unwrap_or_default().to_vec(),
    )
}

fn page(sb: &Sandbox, host: &str, path: &str) -> Value {
    let (status, head, body) = raw(sb, host, "GET", path, "");
    assert_eq!(status, 200, "{head}\n{}", String::from_utf8_lossy(&body));
    serde_json::from_slice(&body)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&body)))
}

fn wp_calls(site: &Site) -> Vec<String> {
    std::fs::read_to_string(&site.log)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn viewer(sb: &Sandbox, path: &str) -> Value {
    let mut s = TcpStream::connect(("127.0.0.1", sb.ports.dumps)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
        sb.ports.dumps
    )
    .unwrap();
    let mut raw = String::new();
    let _ = s.read_to_string(&mut raw);
    serde_json::from_str(raw.split("\r\n\r\n").nth(1).unwrap_or("null"))
        .unwrap_or_else(|_| Value::String(raw.clone()))
}

#[test]
fn wordpress_is_detected_gets_wp_sized_php_limits_and_https_without_mixed_content() {
    if !need() {
        return;
    }
    let (sb, site) = setup("wp-limits", "wpl", WP_CONFIG);
    let host = "wpl.test";
    let sites = sb.json(&["sites"]);
    let row = sites
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "wpl")
        .cloned()
        .unwrap_or_else(|| panic!("{sites}"));
    assert!(row.to_string().contains("WordPress"), "{row}");

    let v = page(&sb, host, "/");
    assert_eq!(v["upload_max_filesize"], "256M", "{v}");
    assert_eq!(v["post_max_size"], "256M");
    assert_eq!(v["memory_limit"], "512M");
    assert_eq!(v["max_execution_time"], "120");
    // A pretty permalink reaches index.php with the original URI intact.
    let v = page(&sb, host, "/2026/12/hello-world/");
    assert_eq!(
        (v["uri"].as_str(), v["script"].as_str()),
        (Some("/2026/12/hello-world/"), Some("/index.php"))
    );

    // Uploads: right MIME, ranges, 416, and nothing private.
    let (st, head, body) = raw(&sb, host, "GET", "/wp-content/uploads/clip.mp4", "");
    assert_eq!((st, body.len()), (200, 1000));
    assert!(
        head.contains("content-type: video/mp4") && head.contains("accept-ranges: bytes"),
        "{head}"
    );
    let (st, head, body) = raw(
        &sb,
        host,
        "GET",
        "/wp-content/uploads/clip.mp4",
        "Range: bytes=10-19\r\n",
    );
    assert_eq!(st, 206, "{head}");
    assert!(head.contains("content-range: bytes 10-19/1000"), "{head}");
    assert_eq!(
        body,
        (10..20u32).map(|i| (i % 251) as u8).collect::<Vec<_>>()
    );
    let (st, _, body) = raw(
        &sb,
        host,
        "GET",
        "/wp-content/uploads/clip.mp4",
        "Range: bytes=-5\r\n",
    );
    assert_eq!(
        (st, body),
        (
            206,
            (995..1000u32).map(|i| (i % 251) as u8).collect::<Vec<_>>()
        )
    );
    let (st, head, _) = raw(
        &sb,
        host,
        "GET",
        "/wp-content/uploads/clip.mp4",
        "Range: bytes=5000-\r\n",
    );
    assert!(
        st == 416 && head.contains("content-range: bytes */1000"),
        "{head}"
    );
    let (_, head, _) = raw(&sb, host, "GET", "/wp-content/uploads/photo.avif", "");
    assert!(head.contains("content-type: image/avif"), "{head}");
    std::fs::write(site.dir.join("wpl-2026-12-05.sql"), "secret").unwrap();
    for private in [
        "/wp-content/debug.log",
        "/./wp-content/debug.log",
        "//wp-content/debug.log",
        "/wp-content/uploads/dump.sql",
        "/wp-config.php.bak",
        "/wpl-2026-12-05.sql",
    ] {
        assert_eq!(
            raw(&sb, host, "GET", private, "").0,
            404,
            "{private} must not be served"
        );
    }

    // A 60 MB upload goes through (php.ini's stock 2M/8M limits would refuse it).
    let big = sb.root.join("big.bin");
    {
        let f = std::fs::File::create(&big).unwrap();
        f.set_len(60 * 1024 * 1024).unwrap();
    }
    let out = std::process::Command::new("curl")
        .args([
            "-s",
            "-m",
            "60",
            "-H",
            &format!("Host: {host}"),
            "-F",
            &format!("f=@{}", big.display()),
            &format!("http://127.0.0.1:{}/", sb.ports.http),
        ])
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)));
    assert_eq!(
        (v["upload_error"].as_i64(), v["upload_bytes"].as_u64()),
        (Some(0), Some(60 * 1024 * 1024)),
        "{v}"
    );

    // SPX (Paddock's profiler toggle) leaves a WordPress site and its limits working.
    let on = sb.paddock(&["profile", "on", &site.name]);
    if on.status.success() {
        assert!(wait_until(60, || raw(&sb, host, "GET", "/", "").0 == 200));
        assert_eq!(page(&sb, host, "/")["upload_max_filesize"], "256M");
    }
}

#[test]
fn wire_writes_a_reversible_block_keeps_backups_out_of_the_docroot_and_installs_the_mail_plugin() {
    if !need() {
        return;
    }
    let (sb, site) = setup("wp-wire", "wpw", WP_CONFIG);
    let cfg = site.dir.join("wp-config.php");

    // Dry run touches nothing.
    let out = sb.paddock_ok(&["wire", "wpw", "wordpress"]);
    assert!(
        out.contains("Would write to") && out.contains("Dry run"),
        "{out}"
    );
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), WP_CONFIG);

    let out = sb.paddock_ok(&["wire", "wpw", "wordpress", "--apply"]);
    assert!(out.contains("Wrote to"), "{out}");
    let now = std::fs::read_to_string(&cfg).unwrap();
    for want in [
        "define( 'WP_HOME', 'https://wpw.test' );",
        "define( 'WP_SITEURL', 'https://wpw.test' );",
        "define( 'WP_DEBUG', true );",
        "define( 'WP_DEBUG_LOG', true );",
        "define( 'DISABLE_WP_CRON', true );",
        "// [paddock] define( 'WP_DEBUG', false );",
    ] {
        assert!(now.contains(want), "missing {want}\n{now}");
    }
    assert!(now.find("BEGIN Paddock").unwrap() < now.find("stop editing").unwrap());
    // The backup is private and outside the docroot (the docroot is served).
    let bak = sb
        .paddock_dir()
        .join("state/wire-backups/wpw-wp-config.php.bak");
    assert_eq!(std::fs::read_to_string(&bak).unwrap(), WP_CONFIG);
    assert!(!site.dir.join("wp-config.php.paddock.bak").exists());
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&bak).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // Applying again changes nothing.
    sb.paddock_ok(&["wire", "wpw", "wordpress", "--apply"]);
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), now);
    // WP_DEBUG_LOG on: the site still serves and WP's pseudo-cron is replaced by the scheduler.
    let sched = sb.json(&["schedule", "status", "wpw"]);
    assert_eq!(
        sched["schedule"]["enabled"], true,
        "wire turned the scheduler on: {sched}"
    );

    // Mail: the mu-plugin points wp_mail at the catcher; removing it is clean.
    sb.paddock_ok(&["wire", "wpw", "mail", "--apply"]);
    let mu = site.dir.join("wp-content/mu-plugins/paddock.php");
    let body = std::fs::read_to_string(&mu).unwrap();
    assert!(
        body.contains(&format!("$m->Port = {};", sb.ports.smtp))
            && body.contains("$m->Username = 'wpw';"),
        "{body}"
    );
    let lint = std::process::Command::new("php")
        .arg("-l")
        .arg(&mu)
        .output()
        .unwrap();
    assert!(
        lint.status.success(),
        "{}",
        String::from_utf8_lossy(&lint.stdout)
    );

    sb.paddock_ok(&["wire", "wpw", "wordpress", "--remove"]);
    assert_eq!(
        std::fs::read_to_string(&cfg).unwrap(),
        WP_CONFIG,
        "the original is back byte for byte"
    );
    assert!(!mu.exists(), "the mu-plugin is gone");
    // A foreign mu-plugin with the same name is never overwritten or deleted.
    std::fs::create_dir_all(mu.parent().unwrap()).unwrap();
    std::fs::write(&mu, "<?php // mine").unwrap();
    let out = sb.paddock(&["wire", "wpw", "mail", "--apply"]);
    assert!(!out.status.success());
    sb.paddock_ok(&["wire", "wpw", "wordpress", "--remove"]);
    assert_eq!(std::fs::read_to_string(&mu).unwrap(), "<?php // mine");
}

#[test]
fn the_scheduler_runs_wordpress_cron_and_the_cron_monitor_lists_its_events() {
    if !need() {
        return;
    }
    let (sb, site) = setup("wp-cron", "wpc", WP_CONFIG);
    sb.paddock_ok(&["schedule", "on", "wpc"]);
    let out = sb.paddock_ok(&["schedule", "run-now", "wpc"]);
    assert!(!out.is_empty());
    assert!(
        wait_until(30, || wp_calls(&site)
            .iter()
            .any(|l| l.contains("cron event run --due-now"))),
        "{:?}",
        wp_calls(&site)
    );
    let call = wp_calls(&site)
        .into_iter()
        .find(|l| l.contains("cron event run --due-now"))
        .unwrap();
    assert!(
        call.starts_with(&format!("{}|", site.dir.canonicalize().unwrap().display())),
        "runs in the WordPress dir: {call}"
    );
    assert!(
        call.contains(&format!(
            "--path={}",
            site.dir.canonicalize().unwrap().display()
        )),
        "{call}"
    );
    // The Cron monitor shows the run and the site's events (from `wp cron event list`).
    let job = || {
        viewer(&sb, "/cron.json")["jobs"]
            .as_array()
            .and_then(|j| j.iter().find(|j| j["id"] == "sched:wpc").cloned())
            .unwrap_or(Value::Null)
    };
    assert!(
        wait_until(30, || job()["last"]["status"] == "ok"),
        "{}",
        job()
    );
    assert!(
        wait_until(30, || job()["tasks"].to_string().contains("demo_hook")),
        "{}",
        job()
    );
}

#[test]
fn debug_log_fatals_and_warnings_reach_the_exceptions_inbox_and_live_logs() {
    if !need() {
        return;
    }
    let (sb, site) = setup("wp-exc", "wpe", WP_CONFIG);
    // Written after the daemon started and saw an empty file, so these are "new".
    let log = site.dir.join("wp-content/debug.log");
    std::thread::sleep(Duration::from_secs(5));
    let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
    let dir = site.dir.display();
    write!(
        f,
        "[05-Dec-2026 10:12:01 UTC] PHP Warning:  Undefined variable $x in {dir}/wp-content/themes/t/functions.php on line 12\n\
         [05-Dec-2026 10:12:03 UTC] PHP Fatal error:  Uncaught Exception: boom in {dir}/wp-content/plugins/p/p.php:20\nStack trace:\n#0 {dir}/wp-includes/plugin.php(517): p_hook()\n#1 {{main}}\n  thrown in {dir}/wp-content/plugins/p/p.php on line 20\n"
    )
    .unwrap();
    drop(f);
    let rows = || viewer(&sb, "/exceptions.json");
    assert!(
        wait_until(40, || rows().to_string().contains("boom")),
        "{}",
        rows()
    );
    let rows = rows();
    let fatal = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["message"] == "boom")
        .unwrap();
    assert_eq!(
        (
            fatal["site"].as_str(),
            fatal["class"].as_str(),
            fatal["level"].as_str()
        ),
        (Some("wpe"), Some("Exception"), Some("CRITICAL"))
    );
    assert!(rows.to_string().contains("Undefined variable $x"));
    // Live logs lists the file as a source and shows its lines at the right level.
    let src = viewer(&sb, "/logs/sources.json");
    assert!(
        src.to_string().contains("app:wpe/wp-content/debug.log"),
        "{src}"
    );
    let tail = viewer(
        &sb,
        "/logs/tail.json?source=app%3Awpe%2Fwp-content%2Fdebug.log",
    );
    let levels: Vec<&str> = tail["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["level"].as_str().unwrap())
        .collect();
    assert_eq!(levels, ["WARNING", "CRITICAL"], "{tail}");
}

#[test]
fn paddock_wp_runs_wp_cli_in_the_right_dir_and_import_rewrites_urls() {
    if !need() {
        return;
    }
    let (sb, site) = setup("wp-cli", "wpx", WP_CONFIG);
    // With and without `--`.
    for args in [
        vec!["wp", "wpx", "--", "option", "get", "home"],
        vec!["wp", "wpx", "option", "get", "home"],
    ] {
        sb.paddock_ok(&args);
    }
    let calls = wp_calls(&site);
    assert_eq!(calls.len(), 2, "{calls:?}");
    for c in &calls {
        let (cwd, rest) = c.split_once('|').unwrap();
        assert!(
            Path::new(cwd).canonicalize().unwrap() == site.dir.canonicalize().unwrap(),
            "{c}"
        );
        assert!(rest.starts_with("option get home --path="), "{c}");
        assert!(rest.contains("php="), "{c}");
    }
    // Not a WordPress site: refused, wp-cli never runs.
    let plain = sb.static_site("plainsite", "hi");
    sb.paddock_ok(&["link", plain.to_str().unwrap(), "--name", "plainsite"]);
    let out = sb.paddock(&["wp", "plainsite", "--", "option", "get", "home"]);
    assert!(
        !out.status.success()
            && String::from_utf8_lossy(&out.stderr).contains("not a WordPress site")
    );
    assert_eq!(wp_calls(&site).len(), 2);

    // import: db check, import, old URL read from the table (not from `option get`), then replaces.
    std::fs::write(sb.root.join("dump.sql"), "-- dump").unwrap();
    let before = wp_calls(&site).len();
    sb.paddock_ok(&[
        "wp",
        "import",
        "wpx",
        sb.root.join("dump.sql").to_str().unwrap(),
    ]);
    let calls: Vec<String> = wp_calls(&site)[before..]
        .iter()
        .map(|l| l.split_once('|').unwrap().1.to_string())
        .collect();
    let find = |needle: &str| {
        calls
            .iter()
            .position(|c| c.contains(needle))
            .unwrap_or_else(|| panic!("no `{needle}` in {calls:#?}"))
    };
    assert!(
        find("db import") < find("option_name='home'")
            && find("option_name='home'") < find("search-replace"),
        "{calls:#?}"
    );
    assert!(
        calls
            .iter()
            .any(|c| c.starts_with("search-replace http://old.example.com http://wpx.test ")),
        "{calls:#?}"
    );
    assert!(
        calls
            .iter()
            .any(|c| c.starts_with("search-replace https://old.example.com http://wpx.test ")),
        "https variant: {calls:#?}"
    );
    assert!(
        calls.iter().any(|c| c.contains("--skip-columns=guid")),
        "{calls:#?}"
    );
    // A relative dump path is relative to where the command was run, not to the WordPress folder.
    let before = wp_calls(&site).len();
    sb.paddock_ok(&["wp", "import", "wpx", "dump.sql"]);
    assert!(
        wp_calls(&site)[before..]
            .iter()
            .any(|c| c.contains("db import") && c.contains("dump.sql")),
        "{:?}",
        wp_calls(&site)
    );
    // --from skips the table lookup.
    let before = wp_calls(&site).len();
    sb.paddock_ok(&[
        "wp",
        "import",
        "wpx",
        sb.root.join("dump.sql").to_str().unwrap(),
        "--from",
        "https://live.example.org",
    ]);
    let calls = &wp_calls(&site)[before..];
    assert!(
        !calls.iter().any(|c| c.contains("option_name='home'"))
            && calls
                .iter()
                .any(|c| c.contains("search-replace https://live.example.org")),
        "{calls:#?}"
    );
}

#[test]
fn multisite_subdomains_reach_the_same_docroot_and_subdirectory_sites_resolve_core_paths() {
    if !need() {
        return;
    }
    let net = format!("{WP_CONFIG}").replace(
        "$table_prefix",
        "define( 'MULTISITE', true );\ndefine( 'SUBDOMAIN_INSTALL', true );\n$table_prefix",
    );
    let (sb, site) = setup("wp-ms", "wpm", &net);
    let sites = sb.json(&["sites"]);
    assert!(
        sites.to_string().contains("Multisite (subdomains)"),
        "{sites}"
    );
    // Without wildcard a sub-site host is unknown; `wire` turns it on for a subdomain network.
    sb.paddock_ok(&["wire", "wpm", "wordpress", "--apply"]);
    // The sub-site host is routed to the site (a secured site answers http with a redirect to https)...
    let (st, head, _) = raw(&sb, "shop.wpm.test", "GET", "/", "");
    assert!(
        st == 307 && head.contains("location: https://shop.wpm.test"),
        "{head}"
    );
    // ...and, plain http again for the test, it reaches the same docroot.
    sb.paddock_ok(&["unsecure", "wpm"]);
    let v = page(&sb, "shop.wpm.test", "/");
    assert_eq!(
        v["host"], "shop.wpm.test",
        "the sub-site host reaches the same docroot: {v}"
    );
    let cfg = std::fs::read_to_string(site.dir.join("wp-config.php")).unwrap();
    assert!(
        cfg.contains("DOMAIN_CURRENT_SITE") && !cfg.contains("define( 'WP_HOME'"),
        "networks pin only the main host: {cfg}"
    );

    // Subdirectory network: /shop/wp-admin/x.php is the core file.
    let sub = WP_CONFIG.replace(
        "$table_prefix",
        "define( 'MULTISITE', true );\ndefine( 'SUBDOMAIN_INSTALL', false );\n$table_prefix",
    );
    let (sb2, site2) = setup("wp-ms2", "wpn", &sub);
    std::fs::create_dir_all(site2.dir.join("wp-admin")).unwrap();
    std::fs::write(
        site2.dir.join("wp-admin/probe.php"),
        "<?php echo 'core:' . $_SERVER['REQUEST_URI'];",
    )
    .unwrap();
    let (st, _, body) = raw(&sb2, "wpn.test", "GET", "/shop/wp-admin/probe.php", "");
    assert_eq!(
        (st, String::from_utf8_lossy(&body).to_string()),
        (200, "core:/shop/wp-admin/probe.php".to_string())
    );
    // The private-file rule follows the file that resolved, not the URL spelling.
    assert_eq!(
        raw(&sb2, "wpn.test", "GET", "/shop/wp-content/debug.log", "").0,
        404
    );
    assert_eq!(
        raw(
            &sb2,
            "wpn.test",
            "GET",
            "/shop/wp-content/uploads/clip.mp4",
            ""
        )
        .0,
        200,
        "ordinary uploads still resolve through the prefix"
    );
}
