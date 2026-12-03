//! `paddock deploy` end to end: the real binary, a scratch HOME, a fake dply on
//! loopback. Never touches the real HOME, the network or a real host.
#![cfg(all(feature = "dply", unix))]

#[path = "../../paddock-dply/tests/common/mod.rs"]
mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const TOKEN: &str = "tok_CLI_SECRET_0123456789";

struct Env {
    home: PathBuf,
    proj: PathBuf,
}

fn sh(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A linked site `shop` that is a clean, pushed git checkout on `main`, and a
/// stored dply token for `host`.
fn setup(tag: &str, host: &str) -> Env {
    let root =
        std::env::temp_dir().join(format!("paddock-deploy-cli-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let home = root.join("home");
    let proj = root.join("shop");
    let remote = root.join("remote.git");
    std::fs::create_dir_all(home.join(".paddock")).unwrap();
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::create_dir_all(&remote).unwrap();
    sh(&remote, &["init", "-q", "--bare", "-b", "main"]);
    sh(&proj, &["init", "-q", "-b", "main"]);
    std::fs::write(proj.join("composer.json"), r#"{"require":{"php":"^8.2"}}"#).unwrap();
    std::fs::write(proj.join("README.md"), "hi\n").unwrap();
    sh(&proj, &["add", "-A"]);
    sh(&proj, &["commit", "-q", "-m", "init"]);
    sh(
        &proj,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    sh(&proj, &["push", "-q", "-u", "origin", "main"]);
    std::fs::write(
        home.join(".paddock/config.toml"),
        format!("[links.shop]\npath = \"{}\"\n", proj.display()),
    )
    .unwrap();
    std::fs::create_dir_all(home.join(".dply")).unwrap();
    std::fs::write(
        home.join(".dply/config.json"),
        serde_json::json!({"default_host": host, "hosts": {host: {"token": TOKEN}}}).to_string(),
    )
    .unwrap();
    Env { home, proj }
}

fn paddock(e: &Env, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_paddock"))
        .args(["--config-dir", e.home.to_str().unwrap()])
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &e.home)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap()
}

fn text(o: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn history(e: &Env) -> String {
    std::fs::read_to_string(e.home.join(".paddock/deploys.jsonl")).unwrap_or_default()
}

fn add_edge(e: &Env, host: &str) {
    let o = paddock(
        e,
        &[
            "deploy",
            "add",
            "production",
            "--site",
            "shop",
            "--provider",
            "dply-edge",
            "--remote",
            "my-site",
            "--branch",
            "main",
            "--target-host",
            host,
            "--json",
        ],
    );
    assert!(o.status.success(), "{}", text(&o));
}

fn edge_fake() -> common::Fake {
    common::serve(|r| match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/api/v1/operator/summary") => {
            (200, r#"{"data":{"operator":{"name":"Tom"}}}"#.into())
        }
        ("GET", "/api/v1/edge/sites/my-site") => (
            200,
            r#"{"data":{"name":"My Site","php_version":"8.3","branch":"main"}}"#.into(),
        ),
        ("GET", "/api/v1/edge/sites/my-site/env") => {
            (200, r#"{"data":[{"key":"APP_KEY","value":"zzz"}]}"#.into())
        }
        ("POST", "/api/v1/edge/lint") => (200, r#"{"ok":true}"#.into()),
        ("POST", "/api/v1/edge/sites/my-site/deployments") => {
            (202, r#"{"data":{"id":"d1","status":"queued"}}"#.into())
        }
        _ => (404, "{}".into()),
    })
}

fn deploy_posts(f: &common::Fake) -> usize {
    f.requests()
        .iter()
        .filter(|r| r.method == "POST" && r.path.ends_with("/deployments"))
        .count()
}

#[test]
fn targets_round_trip_and_hold_no_secrets() {
    let fake = edge_fake();
    let e = setup("targets", &fake.base);
    add_edge(&e, &fake.base);
    let o = paddock(&e, &["deploy", "targets", "--site", "shop", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["targets"][0]["name"], "production");
    assert_eq!(v["targets"][0]["signed_in"], true);
    let toml = std::fs::read_to_string(e.proj.join("paddock.toml")).unwrap();
    assert!(toml.contains("[[deploy.targets]]") && !toml.contains(TOKEN));
    assert!(!text(&o).contains(TOKEN));
    // Plain http to a non-loopback host is refused at add time.
    let bad = paddock(
        &e,
        &[
            "deploy",
            "add",
            "x",
            "--site",
            "shop",
            "--provider",
            "dply",
            "--remote",
            "r",
            "--target-host",
            "http://example.com",
        ],
    );
    assert!(!bad.status.success());
    let o = paddock(&e, &["deploy", "remove", "production", "--site", "shop"]);
    assert!(o.status.success());
    assert!(
        !e.proj.join("paddock.toml").exists()
            || !std::fs::read_to_string(e.proj.join("paddock.toml"))
                .unwrap()
                .contains("deploy")
    );
}

#[test]
fn run_is_a_dry_run_unless_confirmed() {
    let fake = edge_fake();
    let e = setup("dry", &fake.base);
    add_edge(&e, &fake.base);
    let o = paddock(&e, &["deploy", "run", "--site", "shop", "--json"]);
    assert!(o.status.success(), "{}", text(&o));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["dry_run"], true);
    assert_eq!(v["plan"]["blocked"], false, "{v}");
    assert_eq!(deploy_posts(&fake), 0, "a plan must not deploy");
    assert!(history(&e).is_empty());

    // Now confirmed: deploys the full HEAD commit, records it, leaks nothing.
    let o = paddock(
        &e,
        &["deploy", "run", "--site", "shop", "--confirm", "--json"],
    );
    assert!(o.status.success(), "{}", text(&o));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["deployed"], true);
    assert_eq!(v["deployment_id"], "d1");
    assert_eq!(deploy_posts(&fake), 1);
    let post = fake
        .requests()
        .into_iter()
        .find(|r| r.method == "POST" && r.path.ends_with("/deployments"))
        .unwrap();
    let body: serde_json::Value = serde_json::from_str(&post.body).unwrap();
    assert_eq!(body["git_commit"].as_str().unwrap().len(), 40);
    let h = history(&e);
    assert!(
        h.contains("\"result\":\"triggered\"") && h.contains("d1"),
        "{h}"
    );
    for s in [
        text(&o),
        h,
        std::fs::read_to_string(e.proj.join("paddock.toml")).unwrap_or_default(),
    ] {
        assert!(!s.contains(TOKEN));
    }
    let o = paddock(&e, &["deploy", "history", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["deploys"][0]["target"], "production");
}

#[test]
fn a_failed_preflight_blocks_even_with_confirm() {
    let fake = edge_fake();
    let e = setup("dirty", &fake.base);
    add_edge(&e, &fake.base);
    std::fs::write(e.proj.join("README.md"), "changed\n").unwrap();
    let o = paddock(&e, &["deploy", "run", "--site", "shop", "--confirm"]);
    assert!(!o.status.success());
    assert!(text(&o).contains("blocked by preflight"), "{}", text(&o));
    assert_eq!(deploy_posts(&fake), 0);
    assert!(history(&e).contains("\"result\":\"aborted\""));
}

#[test]
fn a_hostile_server_cannot_get_the_token_into_any_output() {
    let fake = common::serve(|r| {
        let echo = r.auth.clone().unwrap_or_default();
        if r.method == "POST" && r.path.ends_with("/deployments") {
            (500, format!(r#"{{"message":"nope {echo}"}}"#))
        } else {
            (
                200,
                format!(r#"{{"data":{{"name":"{echo}","operator":{{"name":"{echo}"}}}}}}"#),
            )
        }
    });
    let e = setup("hostile", &fake.base);
    add_edge(&e, &fake.base);
    for args in [
        vec!["deploy", "run", "--site", "shop", "--confirm", "--json"],
        vec!["deploy", "run", "--site", "shop", "--json"],
        vec!["deploy", "preflight", "--site", "shop", "--json"],
        vec!["deploy", "status", "--site", "shop", "--json"],
    ] {
        let o = paddock(&e, &args);
        assert!(!text(&o).contains(TOKEN), "{args:?} leaked: {}", text(&o));
    }
    assert!(!history(&e).contains(TOKEN));
    assert!(history(&e).contains("\"result\":\"error\""));
}

#[test]
fn a_symlinked_env_file_is_a_failed_check_and_is_not_read() {
    let fake = edge_fake();
    let e = setup("symlink", &fake.base);
    add_edge(&e, &fake.base);
    let secret = e.home.join("secret.env");
    std::fs::write(&secret, "SUPER_SECRET_KEY=1\n").unwrap();
    std::os::unix::fs::symlink(&secret, e.proj.join(".env")).unwrap();
    std::fs::write(e.proj.join(".gitignore"), ".env\n").unwrap();
    sh(&e.proj, &["add", ".gitignore"]);
    sh(&e.proj, &["commit", "-q", "-m", "ignore"]);
    sh(&e.proj, &["push", "-q"]);
    let o = paddock(&e, &["deploy", "preflight", "--site", "shop", "--json"]);
    assert!(o.status.success(), "{}", text(&o));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["report"]["ok"], false);
    assert!(text(&o).contains("symlink"));
    assert!(!text(&o).contains("SUPER_SECRET_KEY"));
}

#[test]
fn the_pre_command_does_not_run_for_a_plan() {
    let fake = edge_fake();
    let e = setup("pre", &fake.base);
    add_edge(&e, &fake.base);
    let marker = e.home.join("pre-ran");
    let toml = std::fs::read_to_string(e.proj.join("paddock.toml")).unwrap();
    std::fs::write(
        e.proj.join("paddock.toml"),
        format!("[deploy]\npre = \"touch {}\"\n{toml}", marker.display())
            .replace("[deploy]\npre", "[deploy]\npre"),
    )
    .ok();
    // `[deploy]` must precede `[[deploy.targets]]` for TOML to accept both.
    let o = paddock(&e, &["deploy", "run", "--site", "shop", "--json"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(!marker.exists());
}
