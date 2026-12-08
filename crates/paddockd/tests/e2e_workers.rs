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
        "[workers]\nssr = \"touch ran; exec sleep 300\"\n",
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
    sb.paddock_ok(&["worker", "off", "shop", "mine"]);
    wait_for("it to stop", || worker(&sb, "mine")["running"] == false);
}
