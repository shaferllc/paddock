//! `paddock worker` against a real sandboxed daemon: a `paddock.toml` command
//! needs the repository approval, and a command you added does not.

#![cfg(unix)]

mod common;

use std::time::{Duration, Instant};

use common::Sandbox;

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while Instant::now() < end {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    panic!("timed out waiting for {what}");
}

fn worker(sb: &Sandbox, name: &str) -> serde_json::Value {
    sb.json(&["worker", "list", "shop"])["workers"]
        .as_array()
        .and_then(|a| a.iter().find(|w| w["name"] == name).cloned())
        .unwrap_or_default()
}

#[test]
fn repo_workers_need_approval_and_user_workers_do_not() {
    let sb = Sandbox::new("workers");
    let dir = sb.static_site("shop", "hi");
    std::fs::write(
        dir.join("paddock.toml"),
        "[workers]\nssr = \"touch ran; exec sleep 300 #\\u001b[2K\"\n",
    )
    .unwrap();
    sb.start_daemon();
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "shop"]);

    let refused = sb.paddock(&["worker", "on", "shop", "ssr"]);
    let text = String::from_utf8_lossy(&refused.stderr).into_owned()
        + &String::from_utf8_lossy(&refused.stdout);
    assert!(!refused.status.success(), "{text}");
    assert!(
        text.contains("touch ran") && text.contains("--approve"),
        "{text}"
    );
    assert!(!text.contains('\u{1b}'), "{text:?}");
    let listed = sb.paddock_ok(&["worker", "list", "shop"]);
    assert!(!listed.contains('\u{1b}'), "{listed:?}");
    std::thread::sleep(Duration::from_secs(3));
    assert!(!dir.join("ran").exists(), "ran before approval");

    let token = text.rsplit("--approve ").next().unwrap();
    let token = token.split_whitespace().next().unwrap();
    sb.paddock_ok(&["worker", "on", "shop", "ssr", "--approve", token]);
    wait_for("the approved worker", || dir.join("ran").exists());
    assert_eq!(worker(&sb, "ssr")["running"], true);

    sb.paddock_ok(&[
        "worker",
        "add",
        "shop",
        "mine",
        "--",
        "echo hello-from-mine; exec sleep 300",
    ]);
    sb.paddock_ok(&["worker", "on", "shop", "mine"]);
    wait_for("the user worker's output", || {
        sb.paddock_ok(&["worker", "logs", "shop", "mine"])
            .contains("hello-from-mine")
    });
    // Pausing stops the workers and answers 503; unpausing brings both back.
    sb.paddock_ok(&["pause", "shop"]);
    wait_for("pause to stop the worker", || {
        worker(&sb, "ssr")["running"] == false
    });
    let (status, body) = sb.get("shop.test", "/");
    assert_eq!(status, 503, "{body}");
    assert!(body.contains("is paused"), "{body}");
    sb.paddock_ok(&["unpause", "shop"]);
    wait_for("unpause to restart it", || {
        worker(&sb, "ssr")["running"] == true
    });
    assert_ne!(sb.get("shop.test", "/").0, 503);

    sb.paddock_ok(&["worker", "off", "shop", "mine"]);
    wait_for("it to stop", || worker(&sb, "mine")["running"] == false);
}

#[test]
fn a_new_git_worktree_is_served_and_repo_workers_still_wait_for_approval() {
    if !common::have("git") {
        return common::skip("git is not installed");
    }
    let sb = Sandbox::new("autowt");
    let dir = sb.static_site("shop", "hi");
    std::fs::write(
        dir.join("paddock.toml"),
        "[workers]\nssr = \"touch ran; exec sleep 300\"\n",
    )
    .unwrap();
    let git = |args: &[&str]| {
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(st.status.success(), "git {args:?}: {st:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    git(&["commit", "-qm", "init"]);
    sb.start_daemon();
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "shop"]);
    // The parent's worker is approved and on; the worktree is a new folder.
    let out = sb.paddock(&["worker", "on", "shop", "ssr"]);
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    let token = text.rsplit("--approve ").next().unwrap();
    let token = token.split_whitespace().next().unwrap();
    sb.paddock_ok(&["worker", "on", "shop", "ssr", "--approve", token]);
    sb.paddock_ok(&["worktree", "auto", "on", "shop"]);

    let wt = sb.root.join("wt-login");
    git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "feat/login",
        wt.to_str().unwrap(),
    ]);
    let names = |sb: &Sandbox| sb.json(&["sites"]).to_string();
    wait_for("the worktree site", || {
        names(&sb).contains("feat-login.shop")
    });
    let ssr = || sb.json(&["worker", "list", "feat-login.shop"])["workers"][0].clone();
    wait_for("the copied worker", || ssr()["needs_approval"] == true);
    assert!(!wt.join("ran").exists(), "unapproved repository code ran");

    git(&["worktree", "remove", "--force", wt.to_str().unwrap()]);
    wait_for("it to be unlinked", || {
        !names(&sb).contains("feat-login.shop")
    });
}

#[test]
fn browser_logs_are_local_only_and_opt_in() {
    use std::io::{Read, Write};
    let sb = Sandbox::new("jslogs");
    let dir = sb.static_site("shop", "<html><head></head><body>hi</body></html>");
    sb.start_daemon();
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "shop"]);
    let http = |req: String| {
        let mut s = std::net::TcpStream::connect(("127.0.0.1", sb.ports.http)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    };
    let page = |extra: &str| {
        http(format!(
            "GET / HTTP/1.1\r\nHost: shop.test\r\nAccept: text/html\r\n{extra}Connection: close\r\n\r\n"
        ))
    };
    let report = |extra: &str| {
        let body = r#"{"level":"error","message":"boom-from-browser"}"#;
        http(format!(
            "POST /__paddock/js HTTP/1.1\r\nHost: shop.test\r\nOrigin: http://shop.test\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ))
    };
    assert!(!page("").contains("data-paddock-js"), "off by default");
    sb.paddock_ok(&["browser-logs", "on", "shop"]);
    assert!(page("").contains("data-paddock-js"));
    assert!(report("").starts_with("HTTP/1.1 204"), "{}", report(""));
    let tunnelled = "X-Forwarded-For: 203.0.113.9\r\n";
    assert!(!page(tunnelled).contains("data-paddock-js"));
    assert!(!report(tunnelled).starts_with("HTTP/1.1 204"));
}
