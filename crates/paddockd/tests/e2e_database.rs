//! End-to-end: the Database browser (`/database`) against a real managed Postgres and
//! MySQL/MariaDB in a scratch HOME, over the dumps listener. Skips when an engine is absent.
//!
//! SAFETY: same as e2e_services: random ports, isolated daemon, nothing on :5432/:3306.
#![cfg(unix)]

mod common;
use common::*;

use serde_json::Value;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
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

/// One request to the dumps listener as the page would send it: (status, json body).
fn http(sb: &Sandbox, method: &str, path: &str, token: Option<&str>, body: &str) -> (u16, Value) {
    let dumps = sb.ports.dumps;
    let mut s = TcpStream::connect(("127.0.0.1", dumps)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(40))).unwrap();
    let tok = token
        .map(|t| format!("x-paddock-tinker: {t}\r\n"))
        .unwrap_or_default();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{dumps}\r\nOrigin: http://127.0.0.1:{dumps}\r\nSec-Fetch-Site: same-origin\r\n{tok}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("");
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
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

/// Everything the page does, against a database `shop` holding `users` (3 rows) and `orders`.
fn scenario(sb: &Sandbox, svc: &str, engine: &str, port: u16, serial: &str) {
    let p = port.to_string();
    sb.paddock_ok(&["db", "create", "shop", "--engine", engine, "--port", &p]);
    let w = |sql: &str| {
        sb.paddock_ok(&["db", "--write", "browse", svc, "shop", "query", sql]);
    };
    w(&format!("CREATE TABLE users(id {serial} PRIMARY KEY, email VARCHAR(40), password VARCHAR(40), bio TEXT)"));
    w(&format!("INSERT INTO users(email, password, bio) VALUES ('b@x.test','hunter2','{}'),('a@x.test','s3cret','hi'),('c@x.test','pw3','yo')", "z".repeat(2000)));
    w("CREATE TABLE orders(id INT PRIMARY KEY, total INT)");
    w("CREATE INDEX orders_total ON orders(total)");
    if engine == "postgres" {
        w("ANALYZE");
    }
    let tok = token(sb);
    let q = |path: &str| http(sb, "GET", &format!("/database/{path}"), None, "");
    let qt = |path: &str| http(sb, "GET", &format!("/database/{path}"), Some(&tok), "");

    let (c, v) = q("instances.json");
    assert_eq!(c, 200);
    assert!(
        v.as_array().unwrap().iter().any(|i| i["port"] == port),
        "{v}"
    );
    let (_, v) = q(&format!("dbs.json?port={port}"));
    assert!(v.as_array().unwrap().iter().any(|d| d == "shop"), "{v}");
    let (_, v) = q(&format!("tables.json?port={port}&db=shop"));
    let names: Vec<_> = v["tables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(names, ["orders", "users"], "{v}");

    // Columns, indexes, total, truncated cells, masking.
    let base = format!("table.json?port={port}&db=shop&table=users");
    let (c, v) = q(&base);
    assert_eq!(c, 200, "{v}");
    assert_eq!(v["columns"].as_array().unwrap().len(), 4);
    assert_eq!(v["total"], 3);
    assert!(!v["indexes"].as_array().unwrap().is_empty());
    let rows = v["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert!(
        rows.iter().all(|r| r[2] == "••••••"),
        "password must be masked: {v}"
    );
    assert!(
        rows.iter()
            .any(|r| r[3].as_str().unwrap().chars().count() == 501),
        "long cell cut at 500 + ellipsis"
    );
    let (_, v) = qt(&base);
    assert!(
        v["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r[2] == "hunter2"),
        "token shows secrets"
    );

    // Sort + pagination happen in the database.
    let (_, v) = q(&format!("{base}&sort=email&dir=desc&size=2&page=0"));
    assert_eq!(v["rows"][0][1], "c@x.test");
    assert_eq!(v["rows"].as_array().unwrap().len(), 2);
    let (_, v) = q(&format!("{base}&sort=email&dir=desc&size=2&page=1"));
    assert_eq!(v["rows"].as_array().unwrap().len(), 1);
    assert_eq!(v["rows"][0][1], "a@x.test");
    // A sort column that does not exist is ignored, not interpolated.
    let (c, v) = q(&format!("{base}&sort=email%3Bdrop%20table%20users"));
    assert_eq!((c, v["sort"].is_null()), (200, true));
    let (_, v) = q(&format!("table.json?port={port}&db=shop&table=orders"));
    assert_eq!(v["total"], 0);
    assert!(
        v["indexes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["name"] == "orders_total"),
        "{v}"
    );

    // Names that are not plain identifiers never reach SQL; unknown ports are refused.
    for t in ["users'%3Bdrop", "users%22", "no_such_table"] {
        let (c, _) = q(&format!("table.json?port={port}&db=shop&table={t}"));
        assert!(c == 400 || c == 502, "{t} -> {c}");
    }
    assert_eq!(q("dbs.json?port=1").0, 400);

    // The runner: token required, classified, read-only, limited.
    let run = |sql: &str, t: Option<&str>| {
        http(
            sb,
            "POST",
            "/database/sql",
            t,
            &serde_json::json!({"port": port, "db": "shop", "sql": sql}).to_string(),
        )
    };
    assert_eq!(run("select 1", None).0, 403);
    let (c, v) = run("select email from users order by email", Some(&tok));
    assert_eq!(
        (c, v["rows"].as_array().map(|r| r.len())),
        (200, Some(3)),
        "{v}"
    );
    assert_eq!(v["columns"][0], "email");
    for bad in [
        "select 1; drop table users",
        "delete from users",
        "select * from users /* c */",
        "with d as (delete from users returning *) select * from d",
    ] {
        assert_eq!(run(bad, Some(&tok)).0, 400, "{bad}");
    }
    assert_eq!(
        run(
            if engine == "postgres" {
                "show server_version"
            } else {
                "show tables"
            },
            Some(&tok)
        )
        .0,
        200
    );
    let n = q(&format!("table.json?port={port}&db=shop&table=users")).1["total"]
        .as_i64()
        .unwrap();
    assert_eq!(n, 3, "nothing was modified");
    // Row cap.
    let series = if engine == "postgres" {
        "select * from generate_series(1, 2000)"
    } else {
        "select a.ORDINAL_POSITION from information_schema.COLUMNS a, information_schema.COLUMNS b limit 2000"
    };
    let (_, v) = run(series, Some(&tok));
    assert_eq!(
        (v["rows"].as_array().map(|r| r.len()), &v["truncated"]),
        (Some(500), &Value::Bool(true)),
        "{v}"
    );
    // Time limit (10 s).
    let sleep = if engine == "postgres" {
        "select pg_sleep(30)"
    } else {
        "select sleep(30)"
    };
    let t0 = Instant::now();
    let (c, v) = run(sleep, Some(&tok));
    assert!(
        t0.elapsed() < Duration::from_secs(20),
        "took {:?}",
        t0.elapsed()
    );
    // MySQL's sleep() is interrupted by max_execution_time and returns 1, so only Postgres errors.
    if engine == "postgres" {
        assert!(c == 502 && v["error"].as_str().is_some(), "{c} {v}");
    }
}

fn finish(sb: Sandbox, svc: &str, port: u16) {
    sb.paddock_ok(&["service", "stop", svc]);
    wait_for("instance to exit", 30, || !port_open(port));
}

#[test]
fn postgres_database_browser() {
    let sb = Sandbox::new("dbpg");
    sb.start_daemon();
    let Some(version) = sb
        .json(&["service", "versions", "postgres"])
        .as_array()
        .and_then(|a| a.first().cloned())
        .and_then(|v| v["version"].as_str().map(str::to_string))
    else {
        return skip("no postgres server binaries");
    };
    let port = free_port();
    sb.paddock_ok(&[
        "service",
        "create",
        "main",
        "--engine",
        "postgres",
        "--version",
        &version,
        "--port",
        &port.to_string(),
    ]);
    wait_for("postgres to listen", 60, || port_open(port));
    scenario(&sb, "main", "postgres", port, "SERIAL");
    finish(sb, "main", port);
}

#[test]
fn mysql_database_browser() {
    let sb = Sandbox::new("dbmy");
    sb.start_daemon();
    let Some((engine, version)) = ["mysql", "mariadb"].iter().find_map(|e| {
        sb.json(&["service", "versions", e]).as_array()?.first()?["version"]
            .as_str()
            .map(|v| (*e, v.to_string()))
    }) else {
        return skip("no mysql/mariadb server binaries");
    };
    let port = free_port();
    let out = sb.paddock(&[
        "service",
        "create",
        "my",
        "--engine",
        engine,
        "--version",
        &version,
        "--port",
        &port.to_string(),
    ]);
    if !out.status.success() {
        return skip(&format!(
            "{engine} {version} not runnable here: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    wait_for("mysql to listen", 60, || port_open(port));
    scenario(&sb, "my", engine, port, "INT AUTO_INCREMENT");
    finish(sb, "my", port);
}
