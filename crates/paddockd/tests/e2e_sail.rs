//! `paddock import sail` against real containers. Ignored by default: it needs
//! Docker, the images, and local database servers.
//!
//!     cargo test -p paddockd --test e2e_sail -- --ignored
//!
//! Everything it creates in Docker is named `pdktest-sail-…` and removed.

#![cfg(unix)]

mod common;

use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use common::Sandbox;

fn docker(args: &[&str]) -> (bool, String) {
    let o = Command::new("docker").args(args).output().expect("docker");
    let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&o.stderr));
    (o.status.success(), s)
}

struct Compose(String);

impl Drop for Compose {
    fn drop(&mut self) {
        docker(&["compose", "-f", &self.0, "down", "-v", "--remove-orphans"]);
    }
}

fn wait(what: &str, f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(90);
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// A checksum of every file in the volume, read through a read-only mount.
fn volume_sum(volume: &str, image: &str) -> String {
    let (ok, out) = docker(&[
        "run",
        "--rm",
        "--network",
        "none",
        "-v",
        &format!("{volume}:/d:ro"),
        "--entrypoint",
        "sh",
        image,
        "-c",
        "find /d -type f -exec md5sum {} + | sort",
    ]);
    assert!(ok, "{out}");
    out
}

struct Case<'a> {
    engine: &'a str,
    version_prefix: &'a str,
    image: &'a str,
    env: &'a str,
    target: &'a str,
    client: &'a str,
}

fn run(c: Case) {
    let project = format!("pdktest-sail-{}-{}", c.engine, std::process::id());
    let sb = Sandbox::new("sail");
    // The sandbox HOME hides the Docker context and the compose plugin.
    let real = std::env::var("HOME").unwrap();
    sb.set_env("DOCKER_CONFIG", &format!("{real}/.docker"));
    let dir = sb.root.join("shop");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("docker-compose.yml");
    std::fs::write(
        &file,
        format!(
            "name: {project}\nservices:\n  db:\n    image: {}\n    environment:\n{}    volumes:\n      - 'data:{}'\nvolumes:\n  data:\n",
            c.image, c.env, c.target
        ),
    )
    .unwrap();
    std::fs::write(dir.join(".env"), "DB_HOST=db\nAPP_KEY=keep\n").unwrap();
    let file_s = file.to_string_lossy().into_owned();
    let _down = Compose(file_s.clone());
    let (ok, out) = docker(&["compose", "-f", &file_s, "up", "-d"]);
    assert!(ok, "{out}");
    let sql = |q: &str| {
        docker(&[
            "compose",
            "-f",
            &file_s,
            "exec",
            "-T",
            "db",
            "sh",
            "-c",
            &format!("{} \"{q}\"", c.client),
        ])
    };
    // The official images restart once after initialising.
    std::thread::sleep(Duration::from_secs(8));
    wait("the source database", || sql("SELECT 1").0);
    let (ok, out) = sql(
        "CREATE TABLE notes(body VARCHAR(40)); INSERT INTO notes VALUES ('from-sail'), ('it''s'); CREATE VIEW v AS SELECT body FROM notes",
    );
    assert!(ok, "{out}");
    // A trigger carries a DEFINER the limited loading user may not claim.
    if c.engine == "mariadb" {
        let (ok, out) =
            sql("CREATE TRIGGER tg BEFORE INSERT ON notes FOR EACH ROW SET NEW.body = NEW.body");
        assert!(ok, "{out}");
    }

    sb.start_daemon();
    let versions = sb.json(&["service", "versions", c.engine]);
    let version = versions
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v["version"].as_str())
        .find(|v| v.starts_with(c.version_prefix))
        .expect("a local server version")
        .to_string();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let p = port.to_string();
    sb.paddock_ok(&[
        "service",
        "create",
        "target",
        "--engine",
        c.engine,
        "--version",
        &version,
        "--port",
        &p,
    ]);
    wait("the target database", || {
        TcpStream::connect(("127.0.0.1", port)).is_ok()
    });
    let path = dir.to_string_lossy().into_owned();
    let unapproved = sb.paddock(&["import", "sail", "--path", &path, "--apply"]);
    assert!(!unapproved.status.success());
    assert!(String::from_utf8_lossy(&unapproved.stderr).contains("--approve"));
    let token = sb.json(&["import", "sail", "--path", &path])["approve"]
        .as_str()
        .unwrap()
        .to_string();
    let args = [
        "import",
        "sail",
        "--path",
        &path,
        "--apply",
        "--write-env",
        "--approve",
        &token,
    ];

    let refused = sb.paddock(&args);
    let text = String::from_utf8_lossy(&refused.stdout).into_owned();
    assert!(
        !refused.status.success() && text.contains("running"),
        "{text}"
    );

    let (ok, out) = docker(&["compose", "-f", &file_s, "stop"]);
    assert!(ok, "{out}");
    let volume = format!("{project}_data");
    let before = volume_sum(&volume, c.image);
    let out = sb.paddock_ok(&args);
    assert!(out.contains("Imported `shop`"), "{out}");
    assert_eq!(before, volume_sum(&volume, c.image), "source changed");

    let rows = sb.paddock_ok(&[
        "db",
        "browse",
        "target",
        "shop",
        "query",
        "SELECT body FROM notes",
    ]);
    assert!(rows.contains("from-sail"), "{rows}");
    let env = std::fs::read_to_string(dir.join(".env")).unwrap();
    assert!(
        env.contains(&format!("DB_PORT={port}")) && env.contains("APP_KEY=keep"),
        "{env}"
    );
    assert!(Path::new(&dir.join(".env.sail-backup")).is_file());
    assert!(
        env.contains("DB_USERNAME=pdk_") && !env.contains("DB_PASSWORD=\n"),
        "{env}"
    );
    let (_, left) = docker(&[
        "volume",
        "ls",
        "-q",
        "--filter",
        "label=dev.paddock.import=1",
    ]);
    assert!(left.trim().is_empty(), "{left}");

    // A second run must not load over the database.
    let again = sb.paddock(&args);
    assert!(String::from_utf8_lossy(&again.stdout).contains("already has a database"));
    sb.paddock_ok(&["service", "stop", "target"]);
}

#[test]
#[ignore = "needs Docker, postgres:17 and a local PostgreSQL 17"]
fn postgres_data_is_copied_and_the_source_untouched() {
    run(Case {
        engine: "postgres",
        version_prefix: "17",
        image: "postgres:17",
        env: "      POSTGRES_DB: shop\n      POSTGRES_USER: sail\n      POSTGRES_PASSWORD: password\n",
        target: "/var/lib/postgresql/data",
        client: "psql -U sail -h 127.0.0.1 -d shop -v ON_ERROR_STOP=1 -c",
    });
}

#[test]
#[ignore = "needs Docker, mariadb:11 and a local MariaDB"]
fn mariadb_data_is_copied_and_the_source_untouched() {
    run(Case {
        engine: "mariadb",
        version_prefix: "",
        image: "mariadb:11",
        env: "      MARIADB_DATABASE: shop\n      MARIADB_ROOT_PASSWORD: password\n",
        target: "/var/lib/mysql",
        client: "mariadb -uroot -ppassword -h 127.0.0.1 shop -e",
    });
}
