//! End-to-end: the engines added in the "more engines" pass, through the real daemon in a scratch
//! HOME. Only what is installed on the machine runs; each test skips with a note otherwise
//! (CockroachDB, SurrealDB, Elasticsearch, RabbitMQ, NATS, KeyDB and InfluxDB are covered by the
//! catalog table tests and are not started here).
//!
//! * ClickHouse: managed start/stop, then the read-only browser, including the refusals.
//! * SQLite files in a linked site: browsing, confinement and the refusals.
//!
//! SAFETY: random ports, isolated daemon, a throwaway site under the sandbox root.
#![cfg(unix)]

mod common;
use common::*;

use serde_json::Value;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

fn free_port() -> u16 {
    // Leave room for ClickHouse's native companion port (+877).
    loop {
        let p = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        if p < 60000 && TcpListener::bind(("127.0.0.1", p + 877)).is_ok() {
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
    let out = Command::new("find")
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

fn enc(s: &str) -> String {
    s.replace(':', "%3A").replace('/', "%2F")
}

fn clickhouse_bin() -> Option<PathBuf> {
    ["/opt/homebrew/bin/clickhouse", "/usr/local/bin/clickhouse"]
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

#[test]
fn clickhouse_starts_browses_read_only_and_stops() {
    let Some(bin) = clickhouse_bin() else {
        return skip("clickhouse is not installed (brew install --cask clickhouse)");
    };
    let sb = Sandbox::new("chdb");
    sb.start_daemon();
    let versions = sb.json(&["service", "versions", "clickhouse"]);
    assert_eq!(versions[0]["engine"], "clickhouse", "{versions}");
    let (http_port, name) = (free_port(), "ch");
    let native = http_port + 877;
    let out = sb.paddock_ok(&[
        "service",
        "create",
        name,
        "--engine",
        "clickhouse",
        "--version",
        "latest",
        "--port",
        &http_port.to_string(),
    ]);
    assert!(
        out.contains("healthy") || port_open(http_port),
        "{out}\n{}",
        sb.log_tail()
    );
    wait_for("clickhouse http", 120, || {
        port_open(http_port) && port_open(native)
    });
    // Loopback only, and only the two reserved ports: no MySQL/Postgres/interserver listener.
    let ps = Command::new("ps")
        .args(["-A", "-o", "pid=,command="])
        .output()
        .unwrap();
    let root = sb.root.to_string_lossy().into_owned();
    let pids: Vec<String> = String::from_utf8_lossy(&ps.stdout)
        .lines()
        .filter(|l| l.contains(&root) && l.contains("clickhouse"))
        .filter_map(|l| l.split_whitespace().next().map(str::to_string))
        .collect();
    assert!(!pids.is_empty(), "no clickhouse process of this sandbox");
    for pid in pids {
        let lsof = Command::new("lsof")
            .args(["-nP", "-a", "-iTCP", "-sTCP:LISTEN", "-p", &pid])
            .output()
            .unwrap();
        for line in String::from_utf8_lossy(&lsof.stdout).lines().skip(1) {
            assert!(
                line.contains("127.0.0.1:") || line.contains("[::1]:"),
                "not loopback: {line}"
            );
            assert!(
                line.contains(&format!(":{http_port} ")) || line.contains(&format!(":{native} ")),
                "unreserved port: {line}"
            );
        }
    }

    // Seed through the admin client (a write path the browser never has).
    let admin = |sql: &str| {
        let o = Command::new(&bin)
            .args([
                "client",
                "--host",
                "127.0.0.1",
                "--port",
                &native.to_string(),
                "--query",
                sql,
            ])
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "{sql}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    admin("CREATE DATABASE shop");
    admin("CREATE TABLE shop.users (id UInt32, email String, password String, bio Nullable(String)) ENGINE = MergeTree ORDER BY id");
    admin("INSERT INTO shop.users VALUES (1, 'b@x.test', 'hunter2', NULL), (2, 'a@x.test', 's3cret', 'hi'), (3, 'c@x.test', 'pw3', 'yo')");

    let tok = token(&sb);
    let q = |p: &str| http(&sb, "GET", &format!("/database/{p}"), None, "");
    let (c, v) = q("instances.json");
    assert_eq!(c, 200);
    let me = v
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["port"] == http_port)
        .expect("clickhouse listed");
    assert_eq!(
        (me["browse"].as_str(), me["family"].as_str()),
        (Some("clickhouse"), Some("clickhouse")),
        "{me}"
    );
    assert_eq!(me["ui"], format!("http://127.0.0.1:{http_port}/play"));
    let (_, v) = q(&format!("dbs.json?port={http_port}"));
    let dbs: Vec<_> = v
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d.as_str())
        .collect();
    assert!(
        dbs.contains(&"shop") && dbs.contains(&"default") && !dbs.contains(&"system"),
        "{v}"
    );
    let (_, v) = q(&format!("tables.json?port={http_port}&db=shop"));
    assert_eq!(v["tables"][0]["name"], "users", "{v}");
    let base = format!("table.json?port={http_port}&db=shop&table=users");
    let (c, v) = q(&base);
    assert_eq!(c, 200, "{v}");
    assert_eq!(v["total"], 3);
    assert_eq!(v["columns"].as_array().unwrap().len(), 4);
    assert_eq!(v["columns"][3]["nullable"], true);
    let rows = v["rows"].as_array().unwrap();
    assert!(
        rows.iter().all(|r| r[2] == "••••••"),
        "password masked without the token: {v}"
    );
    let (_, v) = http(
        &sb,
        "GET",
        &format!("/database/{base}&sort=email&dir=desc&size=2"),
        Some(&tok),
        "",
    );
    assert_eq!(v["rows"][0][1], "c@x.test");
    assert!(
        v["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r[2] != "••••••"),
        "token shows secrets"
    );
    // A hostile sort column is ignored, not interpolated.
    let (c, v) = q(&format!("{base}&sort=email%60%3Bdrop"));
    assert_eq!((c, v["sort"].is_null()), (200, true));

    // The runner: token, classifier, and the server's own readonly=1 behind it.
    let run = |sql: &str, t: Option<&str>| {
        http(
            &sb,
            "POST",
            "/database/sql",
            t,
            &serde_json::json!({"port": http_port, "db": "shop", "sql": sql}).to_string(),
        )
    };
    assert_eq!(run("select 1", None).0, 403);
    let (c, v) = run("select email from users order by email", Some(&tok));
    assert_eq!(
        (c, v["rows"].as_array().map(|r| r.len())),
        (200, Some(3)),
        "{v}"
    );
    for bad in [
        "insert into users values (9, 'x', 'y', NULL)",
        "create table t (a Int8) engine = Memory",
        "drop table users",
        "alter table users delete where 1",
        "set readonly = 0",
        "select * from users settings readonly = 0",
        "select * from url('http://127.0.0.1:1/x', CSV, 'a String')",
        "select * from file('/etc/passwd', CSV, 'a String')",
        "select * from remote('127.0.0.1', shop.users)",
        "select 1; drop table users",
        "select 1 /* c */",
    ] {
        assert_eq!(run(bad, Some(&tok)).0, 400, "{bad}");
    }
    assert_eq!(
        admin("SELECT count() FROM shop.users").trim(),
        "3",
        "nothing was modified"
    );

    // Second lock: even if the classifier were bypassed, the same argv the daemon uses is refused
    // by the server for writes, setting changes and table functions.
    let ro = |sql: &str| {
        Command::new(&bin)
            .args([
                "client",
                "--host",
                "127.0.0.1",
                "--port",
                &native.to_string(),
                "--user",
                "default",
                "--readonly=1",
                "--query",
                sql,
            ])
            .output()
            .unwrap()
    };
    for bad in [
        "INSERT INTO shop.users VALUES (9, 'x', 'y', NULL)",
        "DROP TABLE shop.users",
        "CREATE TABLE shop.t (a Int8) ENGINE = Memory",
        "SET readonly = 0",
        "SELECT * FROM url('http://127.0.0.1:1/x', CSV, 'a String')",
        "SELECT * FROM file('/etc/passwd', CSV, 'a String')",
        "SELECT * FROM shop.users SETTINGS readonly = 0",
    ] {
        assert!(
            !ro(bad).status.success(),
            "{bad} must be refused by readonly=1"
        );
    }
    assert!(ro("SELECT count() FROM shop.users").status.success());
    assert_eq!(admin("SELECT count() FROM shop.users").trim(), "3");

    // Unknown ports and invalid names are refused before any client runs.
    assert_eq!(q("dbs.json?port=1").0, 400);
    let (c, _) = q(&format!(
        "table.json?port={http_port}&db=shop&table=users%27%3Bdrop"
    ));
    assert_eq!(c, 400);
    let (c, _) = q(&format!("tables.json?port={http_port}&db=sh%20op"));
    assert_eq!(c, 400);

    sb.paddock_ok(&["service", "stop", name]);
    wait_for("clickhouse to exit", 60, || !port_open(http_port));
}

#[test]
fn sqlite_files_in_linked_sites_browse_read_only() {
    if !have("sqlite3") && !std::path::Path::new("/usr/bin/sqlite3").is_file() {
        return skip("no sqlite3");
    }
    let sb = Sandbox::new("litedb");
    sb.start_daemon();
    let site = sb.root.join("shop");
    std::fs::create_dir_all(site.join("database")).unwrap();
    std::fs::write(site.join("index.html"), "hi").unwrap();
    let db = site.join("database/app.sqlite");
    let seed = "create table users(id integer primary key, email text, password text, bio text); \
                create index users_email on users(email); \
                insert into users(email, password, bio) values ('b@x.test','hunter2',NULL),('a@x.test','s3cret','hi'),('c@x.test','pw3','yo');";
    let st = Command::new("sqlite3").arg(&db).arg(seed).status().unwrap();
    assert!(st.success());
    // A SQLite file outside every site, one that is not SQLite, and one reachable only by symlink.
    let outside = sb.root.join("outside.sqlite");
    Command::new("sqlite3")
        .arg(&outside)
        .arg("create table secrets(v text); insert into secrets values ('nope');")
        .status()
        .unwrap();
    std::fs::write(site.join("fake.db"), "not a database").unwrap();
    std::os::unix::fs::symlink(&outside, site.join("link.sqlite")).unwrap();
    sb.paddock_ok(&["link", site.to_str().unwrap(), "--name", "shop"]);

    let tok = token(&sb);
    let q = |p: &str| http(&sb, "GET", &format!("/database/{p}"), None, "");
    let (c, v) = q("instances.json");
    assert_eq!(c, 200);
    let lite: Vec<&Value> = v
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["engine"] == "sqlite")
        .collect();
    assert_eq!(
        lite.len(),
        1,
        "only the real in-site database is listed: {v}"
    );
    let id = lite[0]["id"].as_str().unwrap().to_string();
    assert_eq!(id, "sqlite:shop:database/app.sqlite");
    assert_eq!(
        (lite[0]["browse"].as_str(), lite[0]["port"].as_u64()),
        (Some("sqlite"), Some(0))
    );
    let key = enc(&id);

    assert_eq!(
        q(&format!("dbs.json?port={key}")).1,
        serde_json::json!(["main"])
    );
    let (_, v) = q(&format!("tables.json?port={key}&db=main"));
    assert_eq!(v["tables"][0]["name"], "users", "{v}");
    let base = format!("table.json?port={key}&db=main&table=users");
    let (c, v) = q(&base);
    assert_eq!(c, 200, "{v}");
    assert_eq!(v["total"], 3);
    assert_eq!(v["columns"].as_array().unwrap().len(), 4);
    assert!(
        v["indexes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["name"] == "users_email"),
        "{v}"
    );
    assert!(
        v["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r[2] == "••••••"),
        "masked: {v}"
    );
    let (_, v) = http(
        &sb,
        "GET",
        &format!("/database/{base}&sort=email&dir=desc&size=2"),
        Some(&tok),
        "",
    );
    assert_eq!(v["rows"][0][1], "c@x.test");
    assert!(v["rows"].as_array().unwrap().iter().any(|r| r[2] == "pw3"));

    let run = |sql: &str, t: Option<&str>, port: &str| {
        http(
            &sb,
            "POST",
            "/database/sql",
            t,
            &serde_json::json!({"port": port, "db": "main", "sql": sql}).to_string(),
        )
    };
    assert_eq!(run("select 1", None, &id).0, 403);
    let (c, v) = run("select email from users order by email", Some(&tok), &id);
    assert_eq!(
        (c, v["rows"].as_array().map(|r| r.len())),
        (200, Some(3)),
        "{v}"
    );
    let target = sb.root.join("pwned.txt");
    let w = format!("select writefile('{}', 'x')", target.display());
    for bad in [
        w.as_str(),
        "select readfile('/etc/passwd')",
        "attach database '/tmp/x.db' as x",
        "insert into users(email) values ('z')",
        "delete from users",
        "drop table users",
        "pragma writable_schema = 1",
        "select 1; drop table users",
    ] {
        assert_eq!(run(bad, Some(&tok), &id).0, 400, "{bad}");
    }
    assert!(!target.exists());
    let out = Command::new("sqlite3")
        .arg(&db)
        .arg("select count(*) from users")
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "3",
        "nothing was modified"
    );

    // Nothing but a listed id reaches a file: paths, traversal, symlinks, other sites, non-databases.
    for bad in [
        "sqlite:shop:../outside.sqlite",
        "sqlite:shop:link.sqlite",
        "sqlite:shop:fake.db",
        "sqlite:shop:/etc/passwd",
        "sqlite:other:database/app.sqlite",
        "/etc/passwd",
        "sqlite:shop:database/../database/app.sqlite",
    ] {
        let (c, v) = q(&format!("tables.json?port={}&db=main", enc(bad)));
        assert_eq!(c, 400, "{bad}: {v}");
    }
}
