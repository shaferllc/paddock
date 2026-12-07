//! Framework adapters end to end: a project is linked, given its built-in site
//! type, and visited through the proxy. The fixtures are real tiny servers
//! (Node, Go) so the env contract each adapter promises (`PORT`, `HOST`,
//! `ADDR`, ...) is what the process actually sees. The Rails test runs a real
//! Rails app and is opt-in: set `PADDOCK_E2E_RAILS_DIR` to a Rails project and
//! `PADDOCK_E2E_RAILS_ENV` to `KEY=VALUE` lines (PATH, GEM_HOME, ...).

mod common;

use common::{have, skip, Sandbox};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::{Duration, Instant};

fn wait_body(sb: &Sandbox, host: &str, path: &str, needle: &str, secs: u64) -> String {
    let end = Instant::now() + Duration::from_secs(secs);
    let mut last = String::new();
    while Instant::now() < end {
        let (st, body) = sb.get(host, path);
        if st == 200 && body.contains(needle) {
            return body;
        }
        last = format!("{st}: {}", &body[..body.len().min(300)]);
        std::thread::sleep(Duration::from_millis(500));
    }
    panic!(
        "{host}{path} never showed `{needle}`; last {last}\n{}",
        sb.log_tail()
    );
}

fn viewer_get(sb: &Sandbox, path: &str, secs: u64) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", sb.ports.dumps)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(secs))).unwrap();
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nSec-Fetch-Site: same-origin\r\nConnection: close\r\n\r\n",
        sb.ports.dumps
    )
    .unwrap();
    let mut raw = Vec::new();
    let mut b = [0u8; 4096];
    while let Ok(n) = s.read(&mut b) {
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&b[..n]);
    }
    String::from_utf8_lossy(&raw).into_owned()
}

fn project(sb: &Sandbox, name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
    let dir = sb.root.join("sites").join(name);
    for (f, body) in files {
        let p = dir.join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
    dir
}

fn serve(sb: &Sandbox, name: &str, dir: &Path, adapter: &str) {
    sb.start_daemon();
    sb.paddock_ok(&["link", &dir.to_string_lossy(), "--name", name]);
    sb.paddock_ok(&["adapter", "set", name, adapter]);
}

#[test]
fn express_style_node_project_gets_port_and_loopback_host() {
    if !have("node") {
        return skip("node not installed");
    }
    let sb = Sandbox::new("fw-node");
    let dir = project(
        &sb,
        "api",
        &[
            (
                "package.json",
                r#"{"scripts":{"dev":"node server.js"},"dependencies":{"express":"4"}}"#,
            ),
            (
                "server.js",
                r#"require("http").createServer((q, r) => r.end(JSON.stringify({host: q.headers.host, bind: process.env.HOST, port: process.env.PORT, site: process.env.PADDOCK_SITE, dumps: process.env.DUMPS_PORT, pinned: process.env.PINNED_NODE}))).listen(Number(process.env.PORT), process.env.HOST);"#,
            ),
        ],
    );
    // A managed Node pinned by .nvmrc: its bin dir must be first on PATH, even
    // though the shell's own profile reorders PATH.
    std::fs::write(dir.join(".nvmrc"), "20.1.0\n").unwrap();
    let real = std::process::Command::new("sh")
        .args(["-c", "command -v node"])
        .output()
        .unwrap();
    let real = String::from_utf8_lossy(&real.stdout).trim().to_string();
    let bin = sb.paddock_dir().join("runtimes/node/20.1.0/bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(
        bin.join("node"),
        format!("#!/bin/sh\nPINNED_NODE=1 exec {real} \"$@\"\n"),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("node"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    serve(&sb, "api", &dir, "node-server");
    let body = wait_body(&sb, "api.test", "/", "\"bind\":\"127.0.0.1\"", 60);
    assert!(
        body.contains("\"host\":\"api.test\""),
        "Host is passed through: {body}"
    );
    assert!(body.contains("\"site\":\"api\""), "{body}");
    assert!(
        body.contains("\"pinned\":\"1\""),
        "the project's managed Node ran: {body}"
    );
    assert!(
        body.contains(&format!("\"dumps\":\"{}\"", sb.ports.dumps)),
        "{body}"
    );
}

#[test]
fn go_framework_project_gets_its_address_in_env() {
    if !have("go") {
        return skip("go not installed");
    }
    let sb = Sandbox::new("fw-go");
    // The module line in a comment is how the fixture is recognised as Gin
    // without downloading Gin; the server itself is plain net/http.
    let dir = project(
        &sb,
        "ginapp",
        &[
            ("go.mod", "module ginapp\n\ngo 1.21\n\n// uses github.com/gin-gonic/gin\n"),
            (
                "main.go",
                "package main\nimport (\"net/http\";\"os\";\"fmt\")\nfunc main(){ http.HandleFunc(\"/\", func(w http.ResponseWriter, r *http.Request){ fmt.Fprintf(w, \"addr=%s host=%s\", os.Getenv(\"ADDR\"), r.Host) }); http.ListenAndServe(os.Getenv(\"ADDR\"), nil) }\n",
            ),
        ],
    );
    serve(&sb, "ginapp", &dir, "gin");
    let body = wait_body(&sb, "ginapp.test", "/", "addr=127.0.0.1:", 120);
    assert!(body.contains("host=ginapp.test"), "{body}");
}

#[test]
fn rails_app_boots_as_a_site_and_feeds_the_debug_tools() {
    let Ok(dir) = std::env::var("PADDOCK_E2E_RAILS_DIR") else {
        return skip("PADDOCK_E2E_RAILS_DIR not set (opt-in: needs Ruby, Rails and a bundled app)");
    };
    let sb = Sandbox::new("fw-rails");
    for line in std::env::var("PADDOCK_E2E_RAILS_ENV")
        .unwrap_or_default()
        .lines()
    {
        if let Some((k, v)) = line.split_once('=') {
            sb.set_env(k.trim(), v.trim());
        }
    }
    // Ruby comes from `paddock runtime`, not the machine's PATH: an install
    // (or a link to one) in the sandbox's runtimes dir, picked by .ruby-version.
    if let Ok(ruby) = std::env::var("PADDOCK_E2E_RAILS_RUBY") {
        let ruby = Path::new(&ruby);
        let ver = ruby.file_name().unwrap().to_string_lossy().into_owned();
        let at = sb.paddock_dir().join("runtimes/ruby");
        std::fs::create_dir_all(&at).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(ruby, at.join(&ver)).unwrap();
    }
    let tport = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    sb.set_env("PADDOCK_TRACES_PORT", &tport.to_string());
    let dir = Path::new(&dir);
    assert!(dir.is_absolute(), "link with an absolute path");
    sb.start_daemon();
    sb.paddock_ok(&["link", &dir.to_string_lossy(), "--name", "demo-rails"]);
    let out = sb.paddock_ok(&["adapters"]);
    assert!(out.contains("rails"), "{out}");
    sb.paddock_ok(&["adapter", "set", "demo-rails", "rails"]);

    let body = wait_body(&sb, "demo-rails.test", "/", "demo-rails on Rails", 180);
    assert!(
        body.contains("host demo-rails.test"),
        "Rails accepts the .test host: {body}"
    );

    // The initializer posts each request and query to the dumps receiver.
    let _ = sb.get("demo-rails.test", "/");
    let (st, _) = sb.get("demo-rails.test", "/boom");
    assert_eq!(st, 500);
    let end = Instant::now() + Duration::from_secs(15);
    let (mut stream, mut exceptions) = (String::new(), String::new());
    while Instant::now() < end {
        stream = viewer_get(&sb, "/dumps/stream", 2);
        exceptions = viewer_get(&sb, "/exceptions.json", 5);
        if stream.to_lowercase().contains("notes") && exceptions.contains("exploded on purpose") {
            break;
        }
    }
    assert!(
        stream.to_lowercase().contains("select") && stream.contains("notes"),
        "queries: {stream}"
    );
    assert!(stream.contains("/boom"), "request timing: {stream}");
    assert!(
        exceptions.contains("exploded on purpose")
            && exceptions.contains("\"site\":\"demo-rails\""),
        "{exceptions}"
    );
}
