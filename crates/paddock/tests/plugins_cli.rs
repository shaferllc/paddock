//! The shipped example plugins through the real binary, with a throwaway
//! config dir. No daemon.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Output, Stdio};

fn paddock(home: &Path, args: &[&str], marked: bool) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_paddock"));
    c.arg("--config-dir")
        .arg(home)
        .args(args)
        .env_remove("PADDOCK_NO_PLUGIN_TRUST")
        .stdin(Stdio::null());
    if marked {
        c.env("PADDOCK_NO_PLUGIN_TRUST", "1");
    }
    c.output().unwrap()
}

#[test]
fn example_plugins_work_and_the_marker_blocks_trust() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let proj = tmp.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(proj.join(".env.example"), "A=1\nB=2\n").unwrap();
    std::fs::write(proj.join(".env"), "A=x\n").unwrap();
    let proj = proj.to_str().unwrap();
    let ok = |args: &[&str]| {
        let o = paddock(&home, args, false);
        assert!(
            o.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8(o.stdout).unwrap()
    };
    let refused = |args: &[&str], marked, why: &str| {
        let o = paddock(&home, args, marked);
        let err = String::from_utf8_lossy(&o.stderr).into_owned();
        assert!(!o.status.success() && err.contains(why), "{args:?}: {err}");
    };
    let json = |args: &[&str]| -> serde_json::Value { serde_json::from_str(&ok(args)).unwrap() };

    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    let source = |n: &str| examples.join(n).to_string_lossy().into_owned();
    refused(
        &["plugin", "install", &source("env-check")],
        true,
        "only you",
    );
    for n in ["env-check", "disk-report", "starters"] {
        ok(&["plugin", "install", &source(n)]);
    }
    refused(&["env-check:check", proj], false, "not approved");
    refused(&["plugin", "approve", "env-check"], false, "--hash");

    for n in ["env-check", "disk-report", "starters"] {
        let info = json(&["--json", "plugin", "info", n]);
        let hash = info["hash"].as_str().unwrap();
        let approve = ["plugin", "approve", n, "--hash", hash];
        refused(&approve, true, "only you");
        ok(&approve);
    }
    for verb in ["enable", "update", "remove"] {
        refused(&["plugin", verb, "env-check"], true, "only you");
    }

    assert!(ok(&["env-check:check", proj]).contains("  B"));
    ok(&["disk-report:record"]);
    let page = json(&["--json", "plugin", "page", "disk-report", "history"]);
    assert_eq!(page["title"], "Paddock disk history");
    assert!(page["html"].as_str().unwrap().contains("<pre>"));
    let new = tmp.path().join("new");
    ok(&[
        "plugin",
        "template",
        "starters:static",
        new.to_str().unwrap(),
    ]);
    assert!(new.join("index.html").is_file());

    // Approved without --read-only-mcp: a read-only client is not offered the
    // tool, and naming it anyway runs nothing.
    let mut mcp = Command::new(env!("CARGO_BIN_EXE_paddock"))
        .arg("--config-dir")
        .arg(&home)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let call = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "plugin_env-check_missing", "arguments": {"args": proj}}});
    std::io::Write::write_all(
        &mut mcp.stdin.take().unwrap(),
        format!("{call}\n").as_bytes(),
    )
    .unwrap();
    let reply = String::from_utf8(mcp.wait_with_output().unwrap().stdout).unwrap();
    assert!(reply.contains("unknown tool"), "{reply}");

    let script = home.join(".paddock/plugins/env-check/check.sh");
    std::fs::write(script, "echo changed\n").unwrap();
    refused(&["env-check:check", proj], false, "not approved");
}
