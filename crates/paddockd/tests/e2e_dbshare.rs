//! End-to-end: `paddock db test|share|unshare|export|import` against a real managed
//! Postgres and MySQL/MariaDB in a scratch HOME. Skips when an engine is absent.
//!
//! SAFETY: same as e2e_database: random ports, isolated daemon, nothing on :5432/:3306.
#![cfg(unix)]

mod common;
use common::*;

use std::net::{TcpListener, TcpStream};
use std::path::Path;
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

fn sha256(p: &Path) -> String {
    let out = std::process::Command::new("shasum")
        .args(["-a", "256"])
        .arg(p)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

/// GET one page route as the viewer would: (status, json body).
fn get_json(sb: &Sandbox, path: &str) -> (u16, serde_json::Value) {
    use std::io::{Read, Write};
    let dumps = sb.ports.dumps;
    let mut s = TcpStream::connect(("127.0.0.1", dumps)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(40))).unwrap();
    write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{dumps}\r\nOrigin: http://127.0.0.1:{dumps}\r\nSec-Fetch-Site: same-origin\r\nConnection: close\r\n\r\n").unwrap();
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (
        status,
        serde_json::from_str(text.split("\r\n\r\n").nth(1).unwrap_or(""))
            .unwrap_or(serde_json::Value::Null),
    )
}

struct Ctx<'a> {
    sb: &'a Sandbox,
    svc: &'a str,
    conn: &'a str,
    port: u16,
}

impl Ctx<'_> {
    fn write(&self, db: &str, sql: &str) {
        self.sb
            .paddock_ok(&["db", "--write", "browse", self.svc, db, "query", sql]);
    }
    fn read(&self, db: &str, sql: &str) -> String {
        self.sb
            .paddock_ok(&["db", "browse", self.svc, db, "query", sql])
    }
    fn dbs(&self) -> String {
        self.sb.paddock_ok(&[
            "db",
            "list",
            "--engine",
            self.conn_engine(),
            "--port",
            &self.port.to_string(),
        ])
    }
    fn conn_engine(&self) -> &str {
        if self.conn == "pgsql" {
            "postgres"
        } else {
            "mysql"
        }
    }
    /// A linked site whose `.env` points at `db` on this service.
    fn site(&self, name: &str, db: &str) -> std::path::PathBuf {
        let dir = self.sb.static_site(name, "ok");
        std::fs::write(
            dir.join(".env"),
            format!("APP_NAME={name}\nDB_CONNECTION={}\nDB_HOST=127.0.0.1\nDB_PORT={}\nDB_DATABASE={db}\nDB_USERNAME=app\nDB_PASSWORD=\n", self.conn, self.port),
        )
        .unwrap();
        self.sb
            .paddock_ok(&["link", dir.to_str().unwrap(), "--name", name]);
        dir
    }
}

fn scenario(sb: &Sandbox, svc: &str, conn: &str, port: u16, serial: &str) {
    let c = Ctx {
        sb,
        svc,
        conn,
        port,
    };
    let p = port.to_string();
    let eng = c.conn_engine().to_string();
    sb.paddock_ok(&["db", "create", "shop", "--engine", &eng, "--port", &p]);
    c.write("shop", &format!("CREATE TABLE users(id {serial} PRIMARY KEY, email VARCHAR(40), password VARCHAR(30), bio TEXT)"));
    c.write("shop", "INSERT INTO users(email, password, bio) VALUES ('b@x.test','hunter2','one'),('a@x.test','s3cret','two')");
    let shop = c.site("demoshop", "shop");

    // ---- (A) test databases
    let out = sb.paddock_ok(&["db", "test", "demoshop"]);
    assert!(
        out.contains("Created `shop_test`") && out.contains("schema only"),
        "{out}"
    );
    assert!(
        out.contains("DATABASE_URL=")
            && out.contains("DB_DATABASE=shop_test")
            && out.contains("phpunit"),
        "{out}"
    );
    assert!(c.dbs().contains("shop_test"));
    assert!(
        c.read("shop_test", "select count(*) as n from users")
            .contains('0'),
        "schema only: no rows"
    );
    assert!(sb
        .paddock_ok(&["db", "test", "demoshop"])
        .contains("already exists"));
    // Refresh with data, then dirty it and refresh back.
    let out = sb.paddock_ok(&["db", "test", "demoshop", "refresh", "--data"]);
    assert!(
        out.contains("Refreshed `shop_test`") && out.contains("schema and data"),
        "{out}"
    );
    if conn == "pgsql" {
        assert!(
            out.contains("template copy"),
            "Postgres should clone via TEMPLATE: {out}"
        );
    }
    assert!(c
        .read("shop_test", "select count(*) as n from users")
        .contains('2'));
    c.write("shop_test", "DELETE FROM users");
    sb.paddock_ok(&["db", "test", "demoshop", "refresh", "--data"]);
    assert!(
        c.read("shop_test", "select count(*) as n from users")
            .contains('2'),
        "refresh restores the template state"
    );
    // Parallel workers and TEST_TOKEN.
    sb.paddock_ok(&["db", "test", "demoshop", "create", "--workers", "2"]);
    sb.paddock_ok(&["db", "test", "demoshop", "create", "--token", "7"]);
    let dbs = c.dbs();
    for n in ["shop_test_1", "shop_test_2", "shop_test_7"] {
        assert!(dbs.contains(n), "{n} in {dbs}");
    }
    let list = sb.paddock_ok(&["db", "test", "demoshop", "list"]);
    assert!(
        list.contains("shop_test_7") && !list.lines().any(|l| l.trim() == "shop"),
        "{list}"
    );
    // The viewer panel lists them, read-only.
    let (code, v) = get_json(sb, &format!("/database/links.json?port={port}"));
    assert_eq!(code, 200, "{v}");
    let names: Vec<_> = v["tests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        names,
        ["shop_test", "shop_test_1", "shop_test_2", "shop_test_7"],
        "{v}"
    );
    assert!(v["tests"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| t["base"] == "shop" && t["base_exists"] == true));
    // Guards: a bad token never reaches SQL; a test DB is never the source; the real DB survives drops.
    assert!(!sb
        .paddock(&[
            "db",
            "test",
            "demoshop",
            "create",
            "--token",
            "1; drop database shop"
        ])
        .status
        .success());
    sb.paddock_ok(&["db", "test", "demoshop", "drop", "--workers", "2"]);
    sb.paddock_ok(&["db", "test", "demoshop", "drop", "--token", "7"]);
    sb.paddock_ok(&["db", "test", "demoshop", "drop"]);
    let dbs = c.dbs();
    assert!(dbs.contains("shop") && !dbs.contains("shop_test"), "{dbs}");
    assert!(
        c.read("shop", "select count(*) as n from users")
            .contains('2'),
        "the real database is untouched"
    );
    let t = c.site("demotest", "shop_test");
    let out = sb.paddock(&["db", "test", "demotest"]);
    assert!(
        !out.status.success()
            && String::from_utf8_lossy(&out.stderr).contains("already a test database")
    );
    let _ = t;

    // ---- (B) sharing between sites
    let other = c.site("demoother", "other_db");
    let before = std::fs::read_to_string(other.join(".env")).unwrap();
    let out = sb.paddock_ok(&["db", "share", "demoshop", "--with", "demoother"]);
    assert!(out.contains("will use demoshop's database `shop`"), "{out}");
    let env = std::fs::read_to_string(other.join(".env")).unwrap();
    assert!(
        env.contains("DB_DATABASE=shop") && !env.contains("other_db"),
        "{env}"
    );
    assert!(other.join(".env.paddock.bak").is_file());
    let (_, v) = get_json(sb, &format!("/database/links.json?port={port}"));
    assert_eq!(
        (
            v["shares"][0]["sharer"].as_str(),
            v["shares"][0]["owner"].as_str()
        ),
        (Some("demoother"), Some("demoshop")),
        "{v}"
    );
    let list = sb.paddock_ok(&["db", "list", "--engine", &eng, "--port", &p]);
    assert!(
        list.contains("shared: demoother uses shop (owner demoshop"),
        "{list}"
    );
    assert!(
        !sb.paddock(&["db", "share", "demoshop", "--with", "demoother"])
            .status
            .success(),
        "no double share"
    );
    assert!(
        !sb.paddock(&["db", "share", "demoshop", "--with", "demoshop"])
            .status
            .success(),
        "no self share"
    );
    sb.paddock_ok(&["db", "unshare", "demoother"]);
    assert_eq!(
        std::fs::read_to_string(other.join(".env")).unwrap(),
        before,
        ".env restored byte for byte"
    );
    assert!(!sb.paddock_ok(&["db", "shares"]).contains("shared:"));
    let (_, v) = get_json(sb, &format!("/database/links.json?port={port}"));
    assert!(v["shares"].as_array().unwrap().is_empty(), "{v}");

    // ---- (C) export / import
    sb.paddock_ok(&["db", "create", "other_db", "--engine", &eng, "--port", &p]);
    c.write(
        "other_db",
        &format!("CREATE TABLE legacy(id {serial} PRIMARY KEY)"),
    );
    let bundle = sb.root.join("shop.paddockdb");
    let out = sb.paddock_ok(&[
        "db",
        "export",
        "demoshop",
        "--redact",
        "--file",
        bundle.to_str().unwrap(),
    ]);
    assert!(
        out.contains("Redacted 2 column(s)")
            && out.contains("users.email")
            && out.contains("users.password"),
        "{out}"
    );
    assert!(!c.dbs().contains("pdk_export_"), "scratch database removed");
    assert!(
        c.read("shop", "select password from users order by id")
            .contains("hunter2"),
        "live data not redacted"
    );
    assert!(bundle.is_file());
    assert!(
        !sb.paddock(&[
            "db",
            "export",
            "demoshop",
            "--file",
            bundle.to_str().unwrap()
        ])
        .status
        .success(),
        "won't overwrite"
    );
    let stage = sb.root.join("bundle-x");
    std::fs::create_dir_all(&stage).unwrap();
    assert!(std::process::Command::new("tar")
        .args(["-xzf"])
        .arg(&bundle)
        .arg("-C")
        .arg(&stage)
        .status()
        .unwrap()
        .success());
    let m: serde_json::Value =
        serde_json::from_slice(&std::fs::read(stage.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(m["database"], "shop");
    assert_eq!(m["redacted"], true);
    assert_eq!(m["data"], true);
    assert_eq!(m["tables"][0]["name"], "users");
    assert_eq!(m["tables"][0]["rows"], 2);
    let dump = std::fs::read_to_string(stage.join("dump.sql")).unwrap();
    assert!(
        !dump.contains("hunter2") && !dump.contains("a@x.test") && dump.contains("@example.test")
    );

    // Import replaces the other site's database, after a safety snapshot.
    let _ = c.site("demoimp", "other_db");
    let denied = sb.paddock(&[
        "db",
        "import",
        bundle.to_str().unwrap(),
        "--site",
        "demoimp",
    ]);
    assert!(!denied.status.success(), "no tty and no --yes: refuses");
    let out = sb.paddock_ok(&[
        "db",
        "import",
        bundle.to_str().unwrap(),
        "--site",
        "demoimp",
        "--yes",
    ]);
    assert!(
        out.contains("Safety snapshot") && out.contains("Imported into `other_db`"),
        "{out}"
    );
    let rows = c.read("other_db", "select email, password from users order by id");
    assert!(
        rows.contains("@example.test") && !rows.contains("hunter2"),
        "{rows}"
    );
    if conn == "mysql" {
        assert!(
            !c.read("other_db", "show tables").contains("legacy"),
            "old tables are gone"
        );
    }
    assert!(sb
        .paddock_ok(&["snapshot", "list", "demoimp"])
        .contains("pre-import"));

    // Schema-only export.
    let schema = sb.root.join("schema.paddockdb");
    sb.paddock_ok(&[
        "db",
        "export",
        "demoshop",
        "--no-data",
        "--file",
        schema.to_str().unwrap(),
    ]);
    let st = sb.root.join("bundle-s");
    std::fs::create_dir_all(&st).unwrap();
    assert!(std::process::Command::new("tar")
        .args(["-xzf"])
        .arg(&schema)
        .arg("-C")
        .arg(&st)
        .status()
        .unwrap()
        .success());
    assert!(!std::fs::read_to_string(st.join("dump.sql"))
        .unwrap()
        .contains("hunter2"));

    // Hostile bundles: altered dump, and a dump with a client meta-command (checksum fixed up).
    let evil = sb.root.join("evil");
    std::fs::create_dir_all(&evil).unwrap();
    std::fs::copy(stage.join("manifest.json"), evil.join("manifest.json")).unwrap();
    std::fs::write(evil.join("dump.sql"), "\\! touch /tmp/paddock-pwned\n").unwrap();
    let pack = |name: &str| {
        let f = sb.root.join(name);
        assert!(std::process::Command::new("tar")
            .args(["-czf"])
            .arg(&f)
            .arg("-C")
            .arg(&evil)
            .args(["manifest.json", "dump.sql"])
            .status()
            .unwrap()
            .success());
        f
    };
    let bad_sum = pack("badsum.paddockdb");
    let out = sb.paddock(&[
        "db",
        "import",
        bad_sum.to_str().unwrap(),
        "--site",
        "demoimp",
        "--yes",
    ]);
    assert!(
        !out.status.success() && String::from_utf8_lossy(&out.stderr).contains("checksum"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut mj: serde_json::Value =
        serde_json::from_slice(&std::fs::read(evil.join("manifest.json")).unwrap()).unwrap();
    mj["dump_sha256"] = sha256(&evil.join("dump.sql")).into();
    std::fs::write(evil.join("manifest.json"), mj.to_string()).unwrap();
    let meta = pack("meta.paddockdb");
    let out = sb.paddock(&[
        "db",
        "import",
        meta.to_str().unwrap(),
        "--site",
        "demoimp",
        "--yes",
    ]);
    assert!(
        !out.status.success() && String::from_utf8_lossy(&out.stderr).contains("meta-command"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!Path::new("/tmp/paddock-pwned").exists());
    // A bundle with an extra member is refused before extraction.
    std::fs::write(evil.join("extra"), "x").unwrap();
    let f = sb.root.join("extra.paddockdb");
    assert!(std::process::Command::new("tar")
        .args(["-czf"])
        .arg(&f)
        .arg("-C")
        .arg(&evil)
        .args(["manifest.json", "dump.sql", "extra"])
        .status()
        .unwrap()
        .success());
    assert!(!sb
        .paddock(&[
            "db",
            "import",
            f.to_str().unwrap(),
            "--site",
            "demoimp",
            "--yes"
        ])
        .status
        .success());
    let _ = shop;
}

/// Postgres only: tables and secret columns outside `public` are counted, scrubbed, and
/// guarded like the ones inside it.
fn pg_schemas(sb: &Sandbox, svc: &str, port: u16) {
    let c = Ctx {
        sb,
        svc,
        conn: "pgsql",
        port,
    };
    let p = port.to_string();
    sb.paddock_ok(&[
        "db", "create", "multi", "--engine", "postgres", "--port", &p,
    ]);
    c.write("multi", "CREATE SCHEMA crm");
    c.write("multi", "CREATE TABLE crm.contacts(id serial PRIMARY KEY, email varchar(40), api_key char(12), note text)");
    c.write(
        "multi",
        "INSERT INTO crm.contacts(email, api_key, note) VALUES ('zed@x.test', 'KEY-ABC', 'hi')",
    );
    c.write("multi", "CREATE TABLE public.plain(id int)");
    let _ = c.site("demomulti", "multi");
    let bundle = sb.root.join("multi.paddockdb");
    let out = sb.paddock_ok(&[
        "db",
        "export",
        "demomulti",
        "--redact",
        "--file",
        bundle.to_str().unwrap(),
    ]);
    assert!(
        out.contains("crm.contacts.email") && out.contains("crm.contacts.api_key"),
        "{out}"
    );
    let stage = sb.root.join("bundle-multi");
    std::fs::create_dir_all(&stage).unwrap();
    assert!(std::process::Command::new("tar")
        .args(["-xzf"])
        .arg(&bundle)
        .arg("-C")
        .arg(&stage)
        .status()
        .unwrap()
        .success());
    let m: serde_json::Value =
        serde_json::from_slice(&std::fs::read(stage.join("manifest.json")).unwrap()).unwrap();
    let tables = m["tables"].as_array().unwrap();
    assert!(
        tables
            .iter()
            .any(|t| t["name"] == "crm.contacts" && t["rows"] == 1),
        "{tables:?}"
    );
    let dump = std::fs::read_to_string(stage.join("dump.sql")).unwrap();
    assert!(
        !dump.contains("zed@x.test") && !dump.contains("KEY-ABC"),
        "unscrubbed secret in dump"
    );

    // A secret column of a type the plan cannot scrub, in another schema: refuse the export.
    c.write("multi", "CREATE TABLE crm.vault(id int, secret_blob bytea)");
    let bundle2 = sb.root.join("multi2.paddockdb");
    let denied = sb.paddock(&[
        "db",
        "export",
        "demomulti",
        "--redact",
        "--file",
        bundle2.to_str().unwrap(),
    ]);
    assert!(!denied.status.success());
    let err = String::from_utf8_lossy(&denied.stderr);
    assert!(
        err.contains("cannot redact") && err.contains("crm.vault.secret_blob"),
        "{err}"
    );
    assert!(!bundle2.exists());
}

fn finish(sb: Sandbox, svc: &str, port: u16) {
    sb.paddock_ok(&["service", "stop", svc]);
    wait_for("instance to exit", 30, || !port_open(port));
}

#[test]
fn postgres_sharing_and_testing() {
    let sb = Sandbox::new("dbsharepg");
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
    scenario(&sb, "main", "pgsql", port, "SERIAL");
    pg_schemas(&sb, "main", port);
    finish(sb, "main", port);
}

#[test]
fn mysql_sharing_and_testing() {
    let sb = Sandbox::new("dbsharemy");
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
    scenario(&sb, "my", "mysql", port, "INT AUTO_INCREMENT");
    finish(sb, "my", port);
}
