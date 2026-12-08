//! End-to-end tests for `paddock share`: the supervised Cloudflare tunnels, the
//! basic-auth gate in the proxy, expiry, and the rule that a connector token
//! never leaves the keychain/token file.
//!
//! Nothing here touches the network. `cloudflared` is a shell shim that prints
//! the banner a real one does and then idles, selected through
//! `CLOUDFLARED_BIN` (a real install in /opt/homebrew/bin would otherwise win).
//! The token store falls back to a 0600 file in the scratch HOME because the
//! harness sets `PADDOCKD_ISOLATED`, so the login keychain is never written.

mod common;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::Sandbox;

const TOKEN: &str = "eyJhIjoiZTJlLWFjY291bnQiLCJ0IjoiZTJlLXR1bm5lbCIsInMiOiJzZWNyZXQifQ==";

/// Install a fake `cloudflared` under the sandbox. It logs argv, whether
/// `TUNNEL_TOKEN` was present and right (never its value), and its pid.
fn install_shim(sb: &Sandbox) -> PathBuf {
    let dir = sb.root.join("shims");
    std::fs::create_dir_all(&dir).unwrap();
    let rec = dir.join("rec");
    std::fs::create_dir_all(&rec).unwrap();
    let script = format!(
        r#"#!/bin/sh
D="{rec}"
n=$(( $(cat "$D/count" 2>/dev/null || echo 0) + 1 ))
echo $n > "$D/count"
echo "$@" >> "$D/argv"
if [ -n "$TUNNEL_TOKEN" ]; then
  if [ "$TUNNEL_TOKEN" = "{TOKEN}" ]; then echo token-env-ok >> "$D/env"; else echo token-env-wrong >> "$D/env"; fi
else
  echo token-env-absent >> "$D/env"
fi
echo "$$" >> "$D/pids"
case " $* " in
  *" run "*)
    echo "2025-01-01T00:00:00Z INF Registered tunnel connection connIndex=0 connection=abc location=ams01 protocol=quic" >&2 ;;
  *)
    echo "2025-01-01T00:00:00Z INF Requesting new quick Tunnel on trycloudflare.com..." >&2
    echo "2025-01-01T00:00:01Z INF +----------------------------------------------+" >&2
    echo "2025-01-01T00:00:01Z INF |  https://quiet-river-$n.trycloudflare.com    |" >&2
    echo "2025-01-01T00:00:01Z INF +----------------------------------------------+" >&2 ;;
esac
trap 'exit 0' TERM
while :; do sleep 1; done
"#,
        rec = rec.display()
    );
    let bin = dir.join("cloudflared");
    std::fs::write(&bin, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    sb.set_env("CLOUDFLARED_BIN", bin.to_str().unwrap());
    rec
}

fn shares(sb: &Sandbox) -> Vec<serde_json::Value> {
    sb.json(&["share", "status"])["shares"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn share_of(sb: &Sandbox, site: &str) -> Option<serde_json::Value> {
    shares(sb).into_iter().find(|s| s["site"] == site)
}

fn wait_for(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    panic!("timed out waiting for {what}");
}

/// Processes whose command line mentions the sandbox's shim.
fn shim_processes(sb: &Sandbox) -> Vec<String> {
    let needle = sb.root.join("shims").to_string_lossy().into_owned();
    let out = Command::new("ps")
        .args(["-A", "-o", "pid=,command="])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains(&needle))
        .map(str::to_string)
        .collect()
}

/// A raw HTTP/1.1 request through the proxy: (status, lowercased head, body).
fn http(sb: &Sandbox, host: &str, headers: &[(&str, String)]) -> (u16, String, String) {
    let mut s = TcpStream::connect(("127.0.0.1", sb.ports.http)).expect("connect proxy");
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let mut req = format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).unwrap();
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    (status, head.to_lowercase(), body.to_string())
}

fn basic(user: &str, pw: &str) -> String {
    use base64::Engine;
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pw}"))
    )
}

/// A fake app: records every request head it receives, answers 200.
fn upstream() -> (u16, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for conn in l.incoming() {
            let Ok(mut c) = conn else { continue };
            let log = log.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                let n = c.read(&mut buf).unwrap_or(0);
                log.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf[..n]).to_lowercase());
                let _ = c.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\nupstream-ok",
                );
            });
        }
    });
    (port, seen)
}

/// Every regular file under `root`, except those named in `skip`.
fn files_under(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(root) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() => files_under(&p, out),
            Ok(t) if t.is_file() => out.push(p),
            _ => {}
        }
    }
}

#[test]
fn a_cloudflare_quick_tunnel_is_supervised_restarted_and_stopped() {
    let sb = Sandbox::new("cfquick");
    let rec = install_shim(&sb);
    sb.start_daemon();
    let dir = sb.static_site("hello", "<h1>hello</h1>");
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "hello"]);

    // Providers: the shim counts as installed cloudflared; Jetty is whatever.
    let providers = sb.json(&["share", "providers"]);
    let cf = providers["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "cloudflare")
        .unwrap();
    assert_eq!(cf["installed"], true);
    assert_eq!(cf["token"], false);

    let out = sb.paddock_ok(&["share", "on", "hello", "--provider", "cloudflare"]);
    assert!(
        out.contains("changes every time"),
        "the CLI says the URL is not stable: {out}"
    );

    // The URL is parsed out of the banner and shown by status --json.
    wait_for("the quick URL", 30, || {
        share_of(&sb, "hello").is_some_and(|s| s["url"].is_string())
    });
    let s = share_of(&sb, "hello").unwrap();
    assert_eq!(s["provider"], "cloudflare");
    assert_eq!(s["mode"], "quick");
    assert_eq!(s["state"], "live");
    assert_eq!(s["url_changes"], true);
    let url1 = s["url"].as_str().unwrap().to_string();
    assert!(url1.starts_with("https://quiet-river-") && url1.ends_with(".trycloudflare.com"));
    let pgid1 = s["pgid"].as_u64().unwrap();

    // The agent got the Host rewrite, the proxy's own port, and no token.
    // (`--version` lines are the providers probe.)
    let argv = std::fs::read_to_string(rec.join("argv")).unwrap();
    let argv = argv
        .lines()
        .filter(|l| l.starts_with("tunnel"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(argv.contains("--http-host-header hello.test"), "{argv}");
    assert!(
        argv.contains(&format!("--url http://127.0.0.1:{}", sb.ports.http)),
        "{argv}"
    );
    assert!(argv.contains("--no-autoupdate"), "{argv}");
    assert!(std::fs::read_to_string(rec.join("env"))
        .unwrap()
        .lines()
        .all(|l| l == "token-env-absent"));

    // Kill the whole agent group the way a crash would.
    let st = Command::new("/bin/kill")
        .args(["-KILL", "--", &format!("-{pgid1}")])
        .status()
        .unwrap();
    assert!(st.success());
    // It is noticed (reconnecting, with the reason), then restarted after the
    // backoff — and, being a quick tunnel, under a different URL.
    wait_for("the tunnel to be seen dead", 30, || {
        share_of(&sb, "hello").is_some_and(|s| {
            s["state"] == "reconnecting"
                && s["detail"]
                    .as_str()
                    .is_some_and(|d| d.contains("reconnecting"))
        })
    });
    wait_for("the tunnel to restart", 60, || {
        share_of(&sb, "hello")
            .is_some_and(|s| s["state"] == "live" && s["pgid"].as_u64() != Some(pgid1))
    });
    let url2 = share_of(&sb, "hello").unwrap()["url"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(
        url1, url2,
        "a restarted quick tunnel must report its NEW url"
    );

    // `restart` is the user's lever and also changes the URL.
    let msg = sb.paddock_ok(&["share", "restart", "hello"]);
    assert!(msg.contains("changes on restart"), "{msg}");
    wait_for("the manual restart", 30, || {
        share_of(&sb, "hello").is_some_and(|s| s["state"] == "live" && s["url"] != url2.as_str())
    });

    // `off` stops it and leaves nothing behind.
    sb.paddock_ok(&["share", "off", "hello"]);
    wait_for("the agent to exit", 20, || shim_processes(&sb).is_empty());
    assert!(shares(&sb).is_empty());
}

#[test]
fn cloudflare_without_cloudflared_is_a_clear_refusal_not_a_silent_failure() {
    let sb = Sandbox::new("cfmissing");
    sb.set_env("CLOUDFLARED_BIN", "/nonexistent/cloudflared");
    sb.start_daemon();
    let dir = sb.static_site("hello", "x");
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "hello"]);

    let out = sb.paddock(&["share", "on", "hello", "--provider", "cloudflare"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("brew install cloudflared"), "{err}");
    // A named tunnel without a token says what to run.
    let out = sb.paddock(&[
        "share",
        "on",
        "hello",
        "--provider",
        "cloudflare",
        "--hostname",
        "demo.example.com",
    ]);
    assert!(!out.status.success());
    assert!(shares(&sb).is_empty());
}

#[test]
fn basic_auth_is_enforced_by_the_proxy_and_never_forwarded() {
    let sb = Sandbox::new("cfauth");
    install_shim(&sb);
    sb.start_daemon();
    // A linked site fronted by a recording upstream, so what the app would see
    // is observable.
    let (port, seen) = upstream();
    let dir = sb.static_site("gated", "static-body");
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "gated"]);
    sb.paddock_ok(&["proxy", "gated", &port.to_string()]);

    sb.paddock_ok(&["requests", "on", "gated"]);
    let out = sb.paddock_ok(&[
        "share",
        "on",
        "gated",
        "--provider",
        "cloudflare",
        "--auth",
        "demo",
    ]);
    let password = out
        .lines()
        .find_map(|l| l.strip_prefix("Password (shown once, not stored): "))
        .unwrap_or_else(|| panic!("a generated password is shown once: {out}"))
        .trim()
        .to_string();
    assert!(password.len() >= 16);

    // Without credentials: 401 with a Basic challenge, and the app is never reached.
    let (status, head, _) = http(&sb, "gated.test", &[]);
    assert_eq!(status, 401);
    assert!(head.contains("www-authenticate: basic realm="), "{head}");
    // Wrong password, wrong user: the same 401.
    for creds in [basic("demo", "nope"), basic("other", &password)] {
        let (status, _, _) = http(&sb, "gated.test", &[("Authorization", creds)]);
        assert_eq!(status, 401);
    }
    // Proxy headers an attacker controls do not open the gate.
    let (status, _, _) = http(
        &sb,
        "gated.test",
        &[
            ("CF-Connecting-IP", "127.0.0.1".into()),
            ("X-Forwarded-For", "127.0.0.1".into()),
            ("X-Real-IP", "127.0.0.1".into()),
        ],
    );
    assert_eq!(status, 401);
    assert!(
        seen.lock().unwrap().is_empty(),
        "denied requests reached the app"
    );

    // With credentials: through, and the Authorization header is not forwarded.
    let (status, _, body) = http(
        &sb,
        "gated.test",
        &[
            ("Authorization", basic("demo", &password)),
            ("X-Keep-Me", "yes".into()),
        ],
    );
    assert_eq!(status, 200);
    assert_eq!(body, "upstream-ok");
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(!seen[0].contains("authorization"), "{}", seen[0]);
        assert!(seen[0].contains("x-keep-me: yes"));
    }

    // The password is stored hashed.
    let cfg = std::fs::read_to_string(sb.paddock_dir().join("config.json"))
        .or_else(|_| std::fs::read_to_string(sb.paddock_dir().join("local.json")))
        .unwrap_or_else(|_| {
            let mut v = Vec::new();
            files_under(&sb.paddock_dir(), &mut v);
            v.iter()
                .filter_map(|p| std::fs::read_to_string(p).ok())
                .collect::<Vec<_>>()
                .join("\n")
        });
    assert!(cfg.contains("share_auth"), "auth is persisted");
    assert!(!cfg.contains(&password), "the password was written to disk");

    // Tunnel traffic is capturable, and the credential isn't in the capture.
    let listing = sb.paddock_ok(&["requests", "list", "gated", "--raw"]);
    assert!(
        listing.contains("401") && listing.contains("200"),
        "{listing}"
    );
    assert!(!listing.contains(&password), "{listing}");

    // Rotating the password invalidates the old one at once.
    let out = sb.paddock_ok(&["share", "auth", "gated", "--user", "demo"]);
    let new_pw = out
        .lines()
        .find_map(|l| l.strip_prefix("Password (shown once, not stored): "))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(new_pw, password);
    let (status, _, _) = http(
        &sb,
        "gated.test",
        &[("Authorization", basic("demo", &password))],
    );
    assert_eq!(status, 401);
    let (status, _, _) = http(
        &sb,
        "gated.test",
        &[("Authorization", basic("demo", &new_pw))],
    );
    assert_eq!(status, 200);

    // Turning sharing off lifts the gate and forgets the credential.
    sb.paddock_ok(&["share", "off", "gated"]);
    let (status, _, body) = http(&sb, "gated.test", &[]);
    assert_eq!((status, body.as_str()), (200, "upstream-ok"));
}

#[test]
fn a_named_tunnel_token_goes_to_the_agent_by_env_and_nowhere_else() {
    let sb = Sandbox::new("cfnamed");
    let rec = install_shim(&sb);
    sb.start_daemon();
    let dir = sb.static_site("hello", "named");
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "hello"]);

    // Stdin only: the token is not an argument anywhere.
    let st = sb.paddock_stdin(
        &["share", "token", "set", "cloudflare"],
        &format!("{TOKEN}\n"),
    );
    assert!(
        st.status.success(),
        "{}",
        String::from_utf8_lossy(&st.stderr)
    );
    let on = sb.paddock_stdin(
        &[
            "share",
            "on",
            "hello",
            "--provider",
            "cloudflare",
            "--hostname",
            "demo.example.com",
        ],
        "",
    );
    assert!(
        on.status.success(),
        "{}",
        String::from_utf8_lossy(&on.stderr)
    );
    let on_text = String::from_utf8_lossy(&on.stdout).into_owned();
    assert!(
        on_text.contains("http://127.0.0.1:"),
        "tells the user where to point Cloudflare"
    );

    wait_for("the named tunnel to register", 30, || {
        share_of(&sb, "hello").is_some_and(|s| s["state"] == "live")
    });
    let s = share_of(&sb, "hello").unwrap();
    assert_eq!(s["mode"], "named");
    assert_eq!(s["url"], "https://demo.example.com");
    assert_eq!(s["hostname"], "demo.example.com");

    // The agent received the token by environment, and argv has no secret.
    assert_eq!(
        std::fs::read_to_string(rec.join("env")).unwrap().trim(),
        "token-env-ok"
    );
    let argv = std::fs::read_to_string(rec.join("argv")).unwrap();
    assert!(argv.contains("tunnel") && argv.contains("run"), "{argv}");
    assert!(!argv.contains(TOKEN));
    for line in shim_processes(&sb) {
        assert!(!line.contains(TOKEN), "token visible in ps: {line}");
    }

    // A request for the public hostname routes to the site (exact-host alias).
    let (status, _, body) = http(&sb, "demo.example.com", &[]);
    assert_eq!((status, body.as_str()), (200, "named"));
    let (_, _, body) = http(&sb, "evil.demo.example.com", &[]);
    assert_ne!(body, "named", "a suffix must not be claimed");

    // Every CLI surface and every file the sandbox holds is free of the token,
    // except the one 0600 token file.
    for args in [
        vec!["share", "status"],
        vec!["share", "providers"],
        vec!["share", "logs", "hello"],
    ] {
        let o = sb.paddock(&args);
        assert!(
            !String::from_utf8_lossy(&o.stdout).contains(TOKEN),
            "{args:?}"
        );
        assert!(
            !String::from_utf8_lossy(&o.stderr).contains(TOKEN),
            "{args:?}"
        );
    }
    let json = sb.paddock_ok(&["share", "status", "--json"]);
    assert!(!json.contains(TOKEN));
    let token_file = sb.paddock_dir().join("share/cloudflared.token");
    assert!(token_file.is_file(), "isolated runs use the file store");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&token_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let mut all = Vec::new();
    files_under(&sb.root, &mut all);
    for f in all {
        // The shim is a fixture that has to know the token to check it.
        if f == token_file || f.starts_with(sb.root.join("shims/cloudflared")) {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&f) {
            let hay = String::from_utf8_lossy(&bytes);
            assert!(!hay.contains(TOKEN), "token found in {}", f.display());
        }
    }

    // A bad token is refused without echoing it.
    let bad = sb.paddock_stdin(
        &["share", "token", "set", "cloudflare"],
        "not a token with spaces SECRETWORDS\n",
    );
    assert!(!bad.status.success());
    assert!(!String::from_utf8_lossy(&bad.stderr).contains("SECRETWORDS"));

    // Clearing forgets it.
    sb.paddock_ok(&["share", "off", "hello"]);
    sb.paddock_ok(&["share", "token", "clear", "cloudflare"]);
    assert!(!token_file.exists());
    wait_for("the agent to exit", 20, || shim_processes(&sb).is_empty());
}

#[test]
fn an_expiry_switches_sharing_off_by_itself() {
    let sb = Sandbox::new("cfexpiry");
    install_shim(&sb);
    sb.start_daemon();
    let dir = sb.static_site("hello", "x");
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "hello"]);

    let out = sb.paddock(&[
        "share",
        "on",
        "hello",
        "--provider",
        "cloudflare",
        "--expires",
        "soon",
    ]);
    assert!(!out.status.success(), "a bad duration is refused up front");

    sb.paddock_ok(&[
        "share",
        "on",
        "hello",
        "--provider",
        "cloudflare",
        "--expires",
        "4s",
    ]);
    let s = share_of(&sb, "hello").expect("shared");
    assert!(s["expires_at"].as_i64().is_some());
    wait_for("the share to expire", 40, || {
        share_of(&sb, "hello").is_none()
    });
    wait_for("the agent to exit", 20, || shim_processes(&sb).is_empty());
}

/// Fake ngrok / expose / ssh. Nothing leaves the machine: the daemon is
/// isolated, so it only ever runs the binary the env var names.
#[test]
fn ngrok_expose_and_pinggy_run_through_the_shim() {
    let sb = Sandbox::new("agents");
    let dir = sb.root.join("agent-shims");
    std::fs::create_dir_all(&dir).unwrap();
    for (var, name, line) in [
        (
            "NGROK_BIN",
            "ngrok",
            "lvl=info msg=\\\"started tunnel\\\" obj=tunnels url=https://a1.ngrok-free.app",
        ),
        (
            "EXPOSE_BIN",
            "expose",
            "Public URL https://a2.sharedwithexpose.com",
        ),
        (
            "PINGGY_SSH_BIN",
            "pinggy-ssh",
            "https://a3.a.free.pinggy.link",
        ),
    ] {
        let bin = dir.join(name);
        std::fs::write(
            &bin,
            format!("#!/bin/sh\necho \"$@\" > \"$0.argv\"\necho \"{line}\"\nexec sleep 600\n"),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        sb.set_env(var, bin.to_str().unwrap());
    }
    let site = sb.static_site("shop", "hi");
    sb.start_daemon();
    sb.paddock_ok(&["link", site.to_str().unwrap(), "--name", "shop"]);
    for (provider, url, argv, host) in [
        (
            "ngrok",
            "https://a1.ngrok-free.app",
            "ngrok.argv",
            "--host-header=shop.test",
        ),
        (
            "expose",
            "https://a2.sharedwithexpose.com",
            "expose.argv",
            "http://shop.test:",
        ),
        (
            "pinggy",
            "https://a3.a.free.pinggy.link",
            "pinggy-ssh.argv",
            "u:Host:shop.test",
        ),
    ] {
        sb.paddock_ok(&["share", "on", "shop", "--provider", provider]);
        wait_for(provider, 30, || {
            share_of(&sb, "shop").is_some_and(|s| s["url"] == url)
        });
        let got = std::fs::read_to_string(dir.join(argv)).unwrap();
        assert!(got.contains(host), "{provider}: {got}");
    }
    sb.paddock_ok(&["share", "off", "shop"]);
}
