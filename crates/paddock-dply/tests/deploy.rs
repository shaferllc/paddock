//! The dply and dply Edge deploy providers against a fake server on loopback.

mod common;

use common::{home_with_token, serve};
use paddock_core::deploy::provider::{DeployRequest, Provider};
use paddock_core::deploy::Target;
use paddock_dply::deploy::open;

const TOKEN: &str = "tok_SECRET_0123456789abcdef";

fn clean_env() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        std::env::remove_var("DPLY_TOKEN");
        std::env::remove_var("DPLY_HOST");
    });
}

fn target(provider: &str, host: &str) -> Target {
    Target {
        name: "production".into(),
        provider: provider.into(),
        remote: "my-site".into(),
        branch: Some("main".into()),
        host: Some(host.into()),
    }
}

#[test]
fn edge_deploy_pins_the_commit_and_authenticates() {
    clean_env();
    let fake = serve(|r| match (r.method.as_str(), r.path.as_str()) {
        ("POST", "/api/v1/edge/sites/my-site/deployments") => (
            202,
            r#"{"data":{"id":"dep_1","status":"Queued","url":"https://x.example"}}"#.into(),
        ),
        _ => (404, "{}".into()),
    });
    let home = home_with_token("edge", &fake.base, TOKEN);
    let t = target("dply-edge", &fake.base);
    let p = open(&t, None, Some(home)).unwrap();
    assert!(p.authenticated());
    let out = p
        .deploy(
            &t,
            &DeployRequest {
                commit: Some("abc123".into()),
                branch: Some("main".into()),
            },
        )
        .unwrap();
    assert_eq!(out.id.as_deref(), Some("dep_1"));
    assert_eq!(out.status, "queued");
    let seen = fake.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].auth.as_deref(), Some(&*format!("Bearer {TOKEN}")));
    let body: serde_json::Value = serde_json::from_str(&seen[0].body).unwrap();
    assert_eq!(body["git_commit"], "abc123");
    assert_eq!(body["git_branch"], "main");
}

#[test]
fn dply_sites_deploy_sends_no_commit_and_reads_status() {
    clean_env();
    let fake = serve(|r| {
        match (r.method.as_str(), r.path.as_str()) {
        ("POST", "/api/v1/sites/my-site/deploy") => (200, r#"{"data":{"id":7,"status":"running"}}"#.into()),
        ("GET", "/api/v1/sites/my-site/deployments/7") => (
            200,
            r#"{"data":{"id":7,"status":"finished","log":"line one\nline two\u0007","started_at":"2026-01-01T00:00:00Z"}}"#.into(),
        ),
        ("GET", "/api/v1/sites/my-site/deployments") => (
            200,
            r#"{"data":[{"id":7,"status":"finished","commit":"abc"},{"id":6,"status":"failed"}]}"#.into(),
        ),
        _ => (404, "{}".into()),
    }
    });
    let home = home_with_token("sites", &fake.base, TOKEN);
    let t = target("dply", &fake.base);
    let p = open(&t, None, Some(home)).unwrap();
    let out = p.deploy(&t, &DeployRequest::default()).unwrap();
    assert_eq!(out.id.as_deref(), Some("7"));
    assert_eq!(fake.requests()[0].body.trim(), "{}");
    let st = p.status(&t, Some("7")).unwrap();
    assert!(st.finished() && st.succeeded());
    assert_eq!(st.log_tail.as_deref(), Some("line one\nline two"));
    let latest = p.status(&t, None).unwrap();
    assert_eq!(latest.commit.as_deref(), Some("abc"));
    assert_eq!(p.deployments(&t, 5).unwrap().len(), 2);
    // An id is spliced into a path: nothing path-like gets through.
    assert!(p.status(&t, Some("../../x")).is_err());
}

#[test]
fn env_keys_never_keep_values() {
    clean_env();
    let fake = serve(|_| {
        (
            200,
            r#"{"data":[{"key":"APP_KEY","value":"base64:topsecret"},{"key":"DB_HOST","value":"h"}]}"#.into(),
        )
    });
    let home = home_with_token("env", &fake.base, TOKEN);
    let t = target("dply-edge", &fake.base);
    let p = open(&t, None, Some(home)).unwrap();
    let keys = p.env_keys(&t).unwrap();
    assert_eq!(keys, vec!["APP_KEY", "DB_HOST"]);
}

#[test]
fn the_token_never_survives_a_hostile_response() {
    clean_env();
    // The server echoes the Authorization header into an error body and into a
    // 200 body's fields.
    let fake = serve(|r| {
        let echo = r.auth.clone().unwrap_or_default();
        if r.path.ends_with("/deploy") {
            (
                500,
                format!(r#"{{"message":"bad credentials {echo}","raw":"{echo}"}}"#),
            )
        } else {
            (
                200,
                format!(
                    r#"{{"data":{{"id":"{echo}","status":"{echo}","name":"{echo}","url":"{echo}"}}}}"#
                ),
            )
        }
    });
    let home = home_with_token("echo", &fake.base, TOKEN);
    let t = target("dply", &fake.base);
    let p = open(&t, None, Some(home)).unwrap();
    let e = p
        .deploy(&t, &DeployRequest::default())
        .unwrap_err()
        .to_string();
    assert!(!e.contains(TOKEN), "error leaked the token: {e}");
    assert!(e.contains("500"));
    let info = serde_json::to_string(&p.remote_info(&t).unwrap()).unwrap();
    assert!(!info.contains(TOKEN), "{info}");
    let st = serde_json::to_string(&p.status(&t, Some("1")).unwrap()).unwrap();
    assert!(!st.contains(TOKEN), "{st}");
}

#[test]
fn an_enormous_response_is_refused() {
    clean_env();
    let fake = serve(|_| {
        (
            200,
            format!(r#"{{"data":"{}"}}"#, "a".repeat(5 * 1024 * 1024)),
        )
    });
    let home = home_with_token("big", &fake.base, TOKEN);
    let t = target("dply", &fake.base);
    let p = open(&t, None, Some(home)).unwrap();
    let e = p.remote_info(&t).unwrap_err().to_string();
    assert!(e.contains("larger than"), "{e}");
}

#[test]
fn a_plain_http_host_is_refused_before_any_request() {
    clean_env();
    let home = home_with_token("http", "https://dply.io", TOKEN);
    let mut t = target("dply", "https://dply.io");
    t.host = Some("http://example.com".into());
    assert!(open(&t, None, Some(home.clone())).is_err());
    // The same goes for a host that arrives through --host.
    t.host = None;
    assert!(open(&t, Some("http://example.com"), Some(home)).is_err());
}

#[test]
fn not_signed_in_is_a_clear_error_not_a_request() {
    clean_env();
    let fake = serve(|_| (200, "{}".into()));
    let home = std::env::temp_dir().join(format!("paddock-dply-anon-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let t = target("dply", &fake.base);
    let p = open(&t, None, Some(home.to_string_lossy().into_owned())).unwrap();
    assert!(!p.authenticated());
    assert!(p
        .whoami()
        .unwrap_err()
        .to_string()
        .contains("not signed in"));
    assert!(fake.requests().is_empty());
}

#[cfg(unix)]
#[test]
fn a_symlinked_config_is_refused_and_never_uploaded() {
    use paddock_core::deploy::preflight::Status;
    clean_env();
    let fake = serve(|_| (200, r#"{"ok":true}"#.into()));
    let home = home_with_token("lint", &fake.base, TOKEN);
    let t = target("dply-edge", &fake.base);
    let p = open(&t, None, Some(home)).unwrap();

    let root = std::env::temp_dir().join(format!("paddock-dply-lint-{}", std::process::id()));
    let proj = root.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(root.join("id_rsa"), "PRIVATE KEY MATERIAL").unwrap();
    std::os::unix::fs::symlink(root.join("id_rsa"), proj.join("dply.yaml")).unwrap();
    let checks = p.lint(&t, &proj);
    assert_eq!(checks[0].status, Status::Fail);
    assert!(checks[0].detail.contains("dply.yaml"));
    assert!(fake.requests().is_empty(), "nothing may be sent");

    // A normal file is linted.
    std::fs::remove_file(proj.join("dply.yaml")).unwrap();
    std::fs::write(proj.join("dply.yaml"), "name: x\n").unwrap();
    assert_eq!(p.lint(&t, &proj)[0].status, Status::Ok);
    assert!(fake.requests()[0].body.contains("name: x"));
    let _ = std::fs::remove_dir_all(&root);
}
