//! End-to-end: the Storage viewer (`/storage`) and `paddock minio bucket` against a real
//! managed MinIO in a scratch HOME. Skips when no `minio` binary is installed (nothing is downloaded).
//!
//! SAFETY: random ports, isolated daemon; nothing on :9000.
#![cfg(unix)]

mod common;
use common::*;

use serde_json::Value;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

fn free_pair() -> u16 {
    loop {
        let p = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        if p < 65000 && TcpListener::bind(("127.0.0.1", p + 1)).is_ok() {
            return p;
        }
    }
}

fn port_open(port: u16) -> bool {
    TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(200)).is_ok()
}

fn wait_for(what: &str, secs: u64, f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// (status, headers+body split) of one same-origin GET to the dumps listener.
fn http(sb: &Sandbox, path: &str, token: Option<&str>) -> (u16, String, Vec<u8>) {
    let dumps = sb.ports.dumps;
    let mut s = TcpStream::connect(("127.0.0.1", dumps)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let tok = token
        .map(|t| format!("x-paddock-tinker: {t}\r\n"))
        .unwrap_or_default();
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{dumps}\r\nOrigin: http://127.0.0.1:{dumps}\r\nSec-Fetch-Site: same-origin\r\n{tok}Connection: close\r\n\r\n"
    )
    .unwrap();
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw);
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or(raw.len());
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (status, head, raw.get(split + 4..).unwrap_or(&[]).to_vec())
}

fn json(sb: &Sandbox, path: &str, token: Option<&str>) -> (u16, Value) {
    let (c, _, b) = http(sb, path, token);
    (c, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

fn token(sb: &Sandbox) -> String {
    let out = std::process::Command::new("find")
        .arg(&sb.root)
        .args(["-name", "tinker-token"])
        .output()
        .unwrap();
    let p = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .expect("token file")
        .to_string();
    std::fs::read_to_string(p).unwrap().trim().to_string()
}

#[test]
fn storage_viewer_and_bucket_helper_against_real_minio() {
    if !have("minio") && !std::path::Path::new("/opt/homebrew/bin/minio").exists() {
        return skip("no minio binary (brew install minio)");
    }
    let sb = Sandbox::new("storage");
    sb.start_daemon();
    let port = free_pair();
    let p = port.to_string();
    let out = sb.paddock(&[
        "service", "create", "files", "--engine", "minio", "--port", &p,
    ]);
    if !out.status.success() {
        return skip(&format!(
            "minio not runnable here: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    wait_for("minio to listen", 60, || {
        port_open(port) && port_open(port + 1)
    });

    // The bucket helper: create, idempotent, listed; bad names refused before any request.
    let said = sb.paddock_ok(&["minio", "bucket", "create", "media"]);
    assert!(said.contains("Created bucket `media`"), "{said}");
    assert!(sb
        .paddock_ok(&["minio", "bucket", "create", "media"])
        .contains("Already have"));
    assert!(sb
        .paddock_ok(&["minio", "bucket", "list"])
        .contains("media"));
    assert!(!sb
        .paddock(&["minio", "bucket", "create", "Bad_Name"])
        .status
        .success());

    // Seed three objects with curl's SigV4 (the seed script does the same).
    let tmp = sb.root.join("o.txt");
    std::fs::write(&tmp, "hello storage").unwrap();
    for key in ["top.txt", "docs/r%20eport.txt", "docs/2026/deep.txt"] {
        let st = std::process::Command::new("curl")
            .args(["-s", "-o", "/dev/null", "-w", "%{http_code}", "-T"])
            .arg(&tmp)
            .args([
                "--aws-sigv4",
                "aws:amz:us-east-1:s3",
                "--user",
                "minioadmin:minioadmin",
            ])
            .arg(format!("http://127.0.0.1:{port}/media/{key}"))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&st.stdout), "200", "seeding {key}");
    }

    let tok = token(&sb);
    // Instances: the service, its console port, the secret masked without the token.
    let (c, v) = json(&sb, "/storage/instances.json", None);
    assert_eq!(c, 200);
    let i = &v["instances"][0];
    assert_eq!(
        (i["port"].as_u64(), i["console_port"].as_u64()),
        (Some(port as u64), Some(port as u64 + 1)),
        "{v}"
    );
    assert_eq!(i["env"]["AWS_SECRET_ACCESS_KEY"], "••••••••");
    assert_eq!(
        i["env"]["AWS_ENDPOINT_URL"],
        format!("http://127.0.0.1:{port}")
    );
    let (_, v) = json(&sb, "/storage/instances.json", Some(&tok));
    assert_eq!(
        v["instances"][0]["env"]["AWS_SECRET_ACCESS_KEY"],
        "minioadmin"
    );

    let (_, v) = json(&sb, &format!("/storage/buckets.json?port={port}"), None);
    assert_eq!(v["buckets"][0]["name"], "media", "{v}");

    // Prefix navigation: root, a folder, a nested folder.
    let (c, v) = json(
        &sb,
        &format!("/storage/objects.json?port={port}&bucket=media"),
        None,
    );
    assert_eq!(c, 200, "{v}");
    assert_eq!(v["listing"]["prefixes"], serde_json::json!(["docs/"]));
    assert_eq!(v["listing"]["objects"][0]["key"], "top.txt");
    assert_eq!(v["listing"]["objects"][0]["size"], 13);
    let (_, v) = json(
        &sb,
        &format!("/storage/objects.json?port={port}&bucket=media&prefix=docs%2F"),
        None,
    );
    assert_eq!(v["listing"]["prefixes"], serde_json::json!(["docs/2026/"]));
    assert_eq!(v["listing"]["objects"][0]["key"], "docs/r eport.txt");
    assert_eq!(v["parent"], "");
    // The prefix is normalised: `docs` navigates like `docs/`.
    let (_, v) = json(
        &sb,
        &format!("/storage/objects.json?port={port}&bucket=media&prefix=docs%2F2026"),
        None,
    );
    assert_eq!(
        (v["prefix"].as_str(), v["parent"].as_str()),
        (Some("docs/2026/"), Some("docs/"))
    );

    // Download: token required; bytes and headers.
    assert_eq!(
        http(
            &sb,
            &format!("/storage/object?port={port}&bucket=media&key=top.txt"),
            None
        )
        .0,
        403
    );
    let (c, head, body) = http(
        &sb,
        &format!("/storage/object?port={port}&bucket=media&key=docs%2Fr%20eport.txt"),
        Some(&tok),
    );
    assert_eq!((c, body.as_slice()), (200, &b"hello storage"[..]), "{head}");
    let lower = head.to_ascii_lowercase();
    assert!(
        lower.contains("content-disposition: attachment; filename=\"r_eport.txt\""),
        "{head}"
    );
    assert!(lower.contains("x-content-type-options: nosniff"), "{head}");

    // Negative: traversal, directory keys, bad buckets, unknown ports.
    for q in [
        format!("objects.json?port={port}&bucket=media&prefix=..%2F"),
        format!("objects.json?port={port}&bucket=media&prefix=docs%2F..%2F..%2F"),
        format!("objects.json?port={port}&bucket=media&prefix=%2Fetc"),
        format!("objects.json?port={port}&bucket=a%2Fb"),
        format!("object?port={port}&bucket=media&key=..%2Fx"),
        format!("object?port={port}&bucket=media&key=docs%2F"),
        "buckets.json?port=1".to_string(),
    ] {
        let (c, _, _) = http(&sb, &format!("/storage/{q}"), Some(&tok));
        assert_eq!(c, 400, "{q}");
    }
    // Read-only: no write verbs.
    let mut s = TcpStream::connect(("127.0.0.1", sb.ports.dumps)).unwrap();
    write!(s, "DELETE /storage/object?port={port}&bucket=media&key=top.txt HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: http://127.0.0.1:{}\r\nx-paddock-tinker: {tok}\r\nConnection: close\r\n\r\n", sb.ports.dumps, sb.ports.dumps).unwrap();
    let mut r = String::new();
    let _ = s.read_to_string(&mut r);
    assert!(!r.contains("200 OK"), "{r}");
    let (_, v) = json(
        &sb,
        &format!("/storage/objects.json?port={port}&bucket=media"),
        None,
    );
    assert_eq!(
        v["listing"]["objects"][0]["key"], "top.txt",
        "nothing was deleted"
    );

    sb.paddock_ok(&["service", "stop", "files"]);
    wait_for("minio to exit", 30, || !port_open(port));
}
