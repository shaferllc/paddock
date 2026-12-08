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
