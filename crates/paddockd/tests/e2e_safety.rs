//! End-to-end: nothing destroys data without a backup first, and the restore
//! instructions printed really bring it back. Real managed Postgres in a scratch
//! HOME on a random port; skips when Homebrew Postgres is absent.
#![cfg(unix)]

mod common;
use common::*;

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn pg() -> Option<(&'static str, PathBuf)> {
    ["17", "16", "18"].into_iter().find_map(|v| {
        ["/opt/homebrew/opt", "/usr/local/opt"]
            .iter()
            .map(|p| PathBuf::from(format!("{p}/postgresql@{v}/bin")))
            .find(|b| b.join("initdb").is_file() && b.join("pg_dump").is_file())
            .map(|b| (v, b))
    })
}

fn psql(bin: &std::path::Path, port: u16, db: &str, sql: &str) -> String {
    let out = Command::new(bin.join("psql"))
        .env_clear()
        .args(["-X", "-h", "127.0.0.1", "-p", &port.to_string()])
        .args(["-U", "postgres", "-d", db, "-Atc", sql])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{sql}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Run the `paddock ...` command printed after "To get it back: ".
fn follow(sb: &Sandbox, command: &str) {
    let args: Vec<&str> = command
        .trim_start_matches("paddock ")
        .split_whitespace()
        .map(|a| a.trim_matches('\''))
        .collect();
    sb.paddock_ok(&args);
}

fn hint(out: &str) -> &str {
    out.lines()
        .find_map(|l| l.strip_prefix("To get it back: "))
        .unwrap_or_else(|| panic!("no restore instructions in: {out}"))
}

#[test]
fn drop_load_and_purge_back_up_first_and_can_be_undone() {
    let Some((version, bin)) = pg() else {
        return skip("no Homebrew Postgres");
    };
    let sb = Sandbox::new("safety");
    sb.start_daemon();
    let port = free_port();
    let p = port.to_string();
    let create = ["service", "create", "pg", "--engine", "postgres"];
    let rest = ["--version", version, "--port", &p];
    sb.paddock_ok(&[&create[..], &rest[..]].concat());
    let target = ["--engine", "postgres", "--port", &p];
    let db = |args: &[&str]| sb.paddock(&[args, &target[..]].concat());
    let ok = |args: &[&str]| sb.paddock_ok(&[args, &target[..]].concat());

    ok(&["db", "create", "shop"]);
    psql(
        &bin,
        port,
        "shop",
        "CREATE TABLE t(x int); INSERT INTO t VALUES (1),(2)",
    );

    // A backup that can't be written stops the drop.
    let auto = sb.paddock_dir().join("backups/auto");
    std::fs::create_dir_all(auto.parent().unwrap()).unwrap();
    std::fs::write(&auto, "in the way").unwrap();
    let out = db(&["db", "drop", "shop"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("nothing was changed"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(psql(&bin, port, "shop", "SELECT count(*) FROM t"), "2");
    std::fs::remove_file(&auto).unwrap();

    // Drop backs up, and the printed command restores.
    let out = ok(&["db", "drop", "shop"]);
    follow(&sb, hint(&out));
    assert_eq!(psql(&bin, port, "shop", "SELECT count(*) FROM t"), "2");

    // Dumps are whole databases: owner-only, folder and file.
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| p.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&auto), 0o700);
        for f in std::fs::read_dir(&auto).unwrap() {
            assert_eq!(mode(&f.unwrap().path()), 0o600);
        }
    }

    // Restore over a live database keeps a copy of what was there.
    let kept = hint(&out).split('\'').nth(1).unwrap().to_string();
    psql(
        &bin,
        port,
        "shop",
        "DROP TABLE t; CREATE TABLE newer(x int)",
    );
    let out = ok(&["db", "restore", "shop", "--file", &kept]);
    let before = hint(&out).split('\'').nth(1).unwrap();
    assert!(std::fs::read_to_string(before).unwrap().contains("newer"));

    // `db shell` runs the real client; piped SQL goes to it.
    let sql = "SELECT 'in', current_database();";
    let args = [&["db", "shell", "shop"][..], &target[..]].concat();
    let out = sb.paddock_with_stdin(&args, sql);
    assert!(String::from_utf8_lossy(&out.stdout).contains("shop"));

    // Dropping a database that isn't there is fine and writes nothing.
    let n = std::fs::read_dir(&auto).unwrap().count();
    ok(&["db", "drop", "nope"]);
    assert_eq!(std::fs::read_dir(&auto).unwrap().count(), n);

    // Purge moves the data aside; following the instructions brings it back.
    let out = sb.paddock_ok(&["service", "purge", "pg"]);
    let line = hint(&out);
    let (mv, again) = line.split_once(" && ").expect(line);
    let mut quoted = mv.split('\'').skip(1).step_by(2);
    let (from, to) = (quoted.next().unwrap(), quoted.next().unwrap());
    assert!(PathBuf::from(from).join("data/PG_VERSION").is_file());
    assert!(!PathBuf::from(to).exists());
    std::fs::rename(from, to).unwrap();
    follow(&sb, again);
    assert_eq!(psql(&bin, port, "shop", "SELECT count(*) FROM t"), "2");

    sb.paddock_ok(&["service", "stop", "pg"]);
}

/// The MySQL tool arguments (`--`, `--database=`) against a real MariaDB.
#[test]
fn mariadb_drop_backs_up_and_restores() {
    let have_server = [
        "/opt/homebrew/opt/mariadb/bin",
        "/usr/local/opt/mariadb/bin",
    ]
    .iter()
    .any(|d| PathBuf::from(d).join("mariadbd").is_file());
    if !have_server {
        return skip("no Homebrew MariaDB");
    }
    let sb = Sandbox::new("safemy");
    sb.start_daemon();
    let p = free_port().to_string();
    sb.paddock_ok(&[
        "service", "create", "my", "--engine", "mariadb", "--port", &p,
    ]);
    let target = ["--engine", "mariadb", "--port", &p];
    let ok = |args: &[&str]| sb.paddock_ok(&[args, &target[..]].concat());
    ok(&["db", "create", "shop"]);
    let q = |sql: &str| sb.paddock_ok(&["db", "--write", "browse", "my", "shop", "query", sql]);
    q("CREATE TABLE t(x INT)");
    q("INSERT INTO t VALUES (41),(42)");
    let args = [&["db", "shell", "shop"][..], &target[..]].concat();
    let shell = sb.paddock_with_stdin(&args, "SELECT x FROM t;");
    assert!(String::from_utf8_lossy(&shell.stdout).contains("42"));
    let out = ok(&["db", "drop", "shop"]);
    follow(&sb, hint(&out));
    assert!(q("SELECT x FROM t").contains("42"));
    sb.paddock_ok(&["service", "stop", "my"]);
}

/// 16 -> 17 for real: data, roles and a second database survive; rollback works;
/// a copy that can't be made leaves the old server alone.
#[test]
fn postgres_upgrade_verifies_then_rolls_back() {
    let bin = |v: &str| PathBuf::from(format!("/opt/homebrew/opt/postgresql@{v}/bin"));
    if !["16", "17"].iter().all(|v| bin(v).join("initdb").is_file()) {
        return skip("needs Homebrew postgresql@16 and @17");
    }
    let sb = Sandbox::new("upgrade");
    sb.start_daemon();
    let port = free_port();
    let p = port.to_string();
    sb.paddock_ok(&[
        "service",
        "create",
        "pg",
        "--engine",
        "postgres",
        "--version",
        "16",
        "--port",
        &p,
    ]);
    let q = |db: &str, sql: &str| psql(&bin("17"), port, db, sql);
    q("postgres", "CREATE ROLE shopper LOGIN");
    q("postgres", "CREATE DATABASE shop OWNER shopper");
    q(
        "shop",
        "CREATE TABLE t(id serial primary key, x text); INSERT INTO t(x) VALUES ('a'),('b')",
    );
    q(
        "postgres",
        "CREATE TABLE kept(x int); INSERT INTO kept VALUES (7)",
    );
    let major = || q("postgres", "SHOW server_version_num")[..2].to_string();

    let out = sb.paddock_ok(&["service", "upgrade", "pg", "17"]);
    assert!(out.contains("paddock service rollback pg"), "{out}");
    assert_eq!(major(), "17");
    assert_eq!(q("shop", "SELECT count(*) FROM t"), "2");
    assert_eq!(q("postgres", "SELECT x FROM kept"), "7");
    let owner = "SELECT pg_get_userbyid(datdba) FROM pg_database WHERE datname='shop'";
    assert_eq!(q("postgres", owner), "shopper");
    q("shop", "INSERT INTO t(x) VALUES ('after')");

    sb.paddock_ok(&["service", "rollback", "pg"]);
    assert_eq!(major(), "16");
    assert_eq!(q("shop", "SELECT count(*) FROM t"), "2");

    // A database that can't be copied aborts the whole upgrade.
    q("postgres", "CREATE DATABASE \"odd=name\"");
    let bad = sb.paddock(&["service", "upgrade", "pg", "17"]);
    assert!(!bad.status.success());
    let err = String::from_utf8_lossy(&bad.stderr);
    assert!(err.contains("was not changed"), "{err}");
    assert_eq!(major(), "16");
    assert_eq!(q("shop", "SELECT count(*) FROM t"), "2");
    assert!(!sb.paddock_dir().join("services/pg-upgrade").exists());
    sb.paddock_ok(&["service", "stop", "pg"]);
}

/// The MySQL-family dump, load and verify queries against a real server. The two
/// version labels may be Homebrew aliases of one binary, so no version is checked.
#[test]
fn mariadb_upgrade_carries_the_data() {
    let have =
        |v: &str| PathBuf::from(format!("/opt/homebrew/opt/mariadb@{v}/bin/mariadbd")).is_file();
    if !(have("11.7") && have("12.3")) {
        return skip("needs Homebrew mariadb@11.7 and @12.3");
    }
    let sb = Sandbox::new("myup");
    sb.start_daemon();
    let p = free_port().to_string();
    sb.paddock_ok(&[
        "service",
        "create",
        "my",
        "--engine",
        "mariadb",
        "--version",
        "11.7",
        "--port",
        &p,
    ]);
    sb.paddock_ok(&["db", "create", "shop", "--engine", "mariadb", "--port", &p]);
    let q = |sql: &str| sb.paddock_ok(&["db", "--write", "browse", "my", "shop", "query", sql]);
    q("CREATE TABLE t(x INT)");
    q("INSERT INTO t VALUES (41),(42)");
    q("CREATE VIEW v AS SELECT x FROM t");
    sb.paddock_ok(&["service", "upgrade", "my", "12.3"]);
    assert!(q("SELECT x FROM v").contains("42"));
    sb.paddock_ok(&["service", "rollback", "my"]);
    assert!(q("SELECT x FROM v").contains("42"));
    sb.paddock_ok(&["service", "stop", "my"]);
}

/// `doctor <site> --fix` starts the stopped database the site's .env points at.
#[test]
fn doctor_fix_starts_a_stopped_service() {
    let Some((version, _)) = pg() else {
        return skip("no Homebrew Postgres");
    };
    let sb = Sandbox::new("docfix");
    sb.start_daemon();
    let port = free_port();
    let p = port.to_string();
    sb.paddock_ok(&[
        "service",
        "create",
        "pg",
        "--engine",
        "postgres",
        "--version",
        version,
        "--port",
        &p,
    ]);
    sb.paddock_ok(&["service", "stop", "pg"]);
    let dir = sb.static_site("shop", "hi");
    let env = format!("DB_CONNECTION=pgsql\nDB_HOST=127.0.0.1\nDB_PORT={port}\n");
    std::fs::write(dir.join(".env"), env).unwrap();
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "shop"]);
    let out = sb.paddock_ok(&["doctor", "shop", "--fix"]);
    assert!(out.contains("fixed   paddock service start pg"), "{out}");
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
    sb.paddock_ok(&["service", "stop", "pg"]);
}
