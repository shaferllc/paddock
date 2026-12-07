//! End-to-end: the Databases-screen backend (service instances, `db`, dump /
//! load / backup / restore, clone, adopt) through the real daemon and CLI,
//! inside a scratch HOME. Engines come from the machine's installed binaries
//! (Homebrew/DBngin); a test skips cleanly when its engine is absent.
//!
//! SAFETY: every instance lives on a port from a `:0` bind and every command
//! names its port explicitly, so nothing here touches the databases a developer
//! runs on :5432/:3306/:6379. The daemon runs isolated, which also stops it
//! scanning those default ports for external servers (see
//! `PADDOCKD_EXTERNAL_PORTS`).
#![cfg(unix)]

mod common;
use common::*;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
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

fn wait_for(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// An installed PostgreSQL: the version label `service create` takes and its bin dir.
struct Pg {
    version: String,
    bin: PathBuf,
}

fn pg_engine() -> Option<Pg> {
    let mut cands: Vec<(String, PathBuf)> = Vec::new();
    for v in ["17", "16", "18", "15"] {
        for prefix in ["/opt/homebrew/opt", "/usr/local/opt"] {
            cands.push((
                v.to_string(),
                PathBuf::from(format!("{prefix}/postgresql@{v}/bin")),
            ));
        }
    }
    cands
        .into_iter()
        .find(|(_, b)| {
            ["postgres", "initdb", "psql", "pg_dump"]
                .iter()
                .all(|t| b.join(t).is_file())
        })
        .map(|(version, bin)| Pg { version, bin })
}

impl Pg {
    /// The instance's own psql, as a bare TCP client with a clean environment.
    fn psql(&self, port: u16, db: &str, sql: &str) -> String {
        let out = Command::new(self.bin.join("psql"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .args(["-h", "127.0.0.1", "-p", &port.to_string(), "-U", "postgres"])
            .args(["-d", db, "-At", "-c", sql])
            .output()
            .expect("run psql");
        assert!(
            out.status.success(),
            "psql `{sql}` on :{port}/{db}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn create(&self, sb: &Sandbox, name: &str, port: u16) -> String {
        sb.paddock_ok(&[
            "service",
            "create",
            name,
            "--engine",
            "postgres",
            "--version",
            &self.version,
            "--port",
            &port.to_string(),
        ])
    }
}

/// `paddock service list --json` row by name.
fn row(sb: &Sandbox, name: &str) -> Option<serde_json::Value> {
    sb.json(&["service", "list"])
        .as_array()?
        .iter()
        .find(|r| r["name"] == name)
        .cloned()
}

fn running(sb: &Sandbox, name: &str) -> bool {
    row(sb, name).is_some_and(|r| r["running"] == true)
}

/// A failing CLI run: its combined output.
fn fails(sb: &Sandbox, args: &[&str]) -> String {
    let out = sb.paddock(args);
    assert!(
        !out.status.success(),
        "paddock {args:?} should have failed: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    )
}

/// Tear the sandbox down and prove nothing of it survives: no process whose
/// command line names the sandbox, and none of the ports still listening.
fn finish(sb: Sandbox, ports: &[u16]) {
    let root = sb.root.to_string_lossy().into_owned();
    // Stop what is still running through the daemon (a clean shutdown): the
    // harness sweep is SIGKILL, which would leak Postgres' SysV shm segment,
    // and macOS only has 32 of those for the whole machine.
    for r in sb.json(&["service", "list"]).as_array().unwrap() {
        if r["running"] == true && r["external"] == false {
            sb.paddock_ok(&["service", "stop", r["name"].as_str().unwrap()]);
        }
    }
    drop(sb);
    wait_for("instance ports to close", 15, || {
        ports.iter().all(|p| !port_open(*p))
    });
    let ps = Command::new("ps")
        .args(["-A", "-o", "command="])
        .output()
        .unwrap();
    let left: Vec<_> = String::from_utf8_lossy(&ps.stdout)
        .lines()
        .filter(|l| l.contains(&root))
        .map(str::to_string)
        .collect();
    assert!(left.is_empty(), "processes survived the sandbox: {left:?}");
    for p in ports {
        // Postgres' default unix socket lives in /tmp.
        let _ = std::fs::remove_file(format!("/tmp/.s.PGSQL.{p}"));
        let _ = std::fs::remove_file(format!("/tmp/.s.PGSQL.{p}.lock"));
    }
}

#[test]
fn postgres_lifecycle_starts_with_no_locale_in_the_environment() {
    let Some(pg) = pg_engine() else {
        return skip("no Homebrew postgresql@N binaries");
    };
    let sb = Sandbox::new("pglife");
    sb.start_daemon(); // env_clear: no LANG / LC_* reach the daemon
    let port = free_port();
    let out = pg.create(&sb, "main", port);
    assert!(out.contains("(healthy)"), "{out}\n{}", sb.log_tail());
    assert!(running(&sb, "main"));
    assert_eq!(row(&sb, "main").unwrap()["port"], port);

    // REGRESSION: the server must come up with a UTF-8 locale of the daemon's
    // choosing ("postmaster became multithreaded during startup - set LC_ALL").
    assert!(pg
        .psql(
            port,
            "postgres",
            "SELECT datcollate FROM pg_database WHERE datname='template1'"
        )
        .contains("UTF-8"));
    assert_eq!(pg.psql(port, "postgres", "SHOW server_encoding"), "UTF8");
    let data = sb.paddock_dir().join("services/main/data");
    let pid = std::fs::read_to_string(data.join("postmaster.pid")).unwrap();
    let pid = pid.lines().next().unwrap().trim().to_string();
    let env = Command::new("ps")
        .args(["eww", "-p", &pid])
        .output()
        .unwrap();
    let env = String::from_utf8_lossy(&env.stdout).into_owned();
    if env.contains("PADDOCKD_ISOLATED") {
        // The postmaster inherits the daemon's env, so the env is visible.
        assert!(
            env.contains("LC_ALL=") && env.contains("UTF-8"),
            "postmaster has no UTF-8 LC_ALL: {env}"
        );
    }

    assert!(sb
        .paddock_ok(&["service", "start", "main"])
        .contains("already running"));

    sb.paddock_ok(&["service", "stop", "main"]);
    assert!(!running(&sb, "main"));
    wait_for("postgres to exit", 15, || !port_open(port));
    // A clean (fast) shutdown, not a SIGKILL: no pid file is left behind.
    assert!(
        !data.join("postmaster.pid").exists(),
        "stop must shut postgres down cleanly"
    );

    let out = sb.paddock_ok(&["service", "start", "main"]);
    assert!(out.contains("(healthy)"), "{out}");
    assert!(running(&sb, "main"));

    let out = sb.paddock_ok(&["service", "restart", "main"]);
    assert!(out.contains("(healthy)"), "{out}\n{}", sb.log_tail());
    assert!(running(&sb, "main"));
    assert_eq!(pg.psql(port, "postgres", "SELECT 1"), "1");

    finish(sb, &[port]);
}

#[test]
fn dump_load_backup_and_restore_round_trip() {
    let Some(pg) = pg_engine() else {
        return skip("no Homebrew postgresql@N binaries");
    };
    let sb = Sandbox::new("pgdump");
    sb.start_daemon();
    let port = free_port();
    let p = port.to_string();
    pg.create(&sb, "main", port);

    sb.paddock_ok(&["db", "create", "shop", "--port", &p]);
    assert!(sb
        .paddock_ok(&["db", "list", "--port", &p])
        .lines()
        .any(|l| l.trim() == "shop"));
    pg.psql(
        port,
        "shop",
        "CREATE TABLE items(id int primary key, name text); \
         INSERT INTO items VALUES (1,'apple'),(2,'pear'),(3,'plum')",
    );
    let count = || pg.psql(port, "shop", "SELECT count(*) FROM items");

    // dump -> drop -> load
    let dump = sb.root.join("shop.sql");
    let dump_s = dump.to_str().unwrap();
    sb.paddock_ok(&["service", "dump", "main", "--db", "shop", "--file", dump_s]);
    let sql = std::fs::read_to_string(&dump).unwrap();
    assert!(sql.contains("items") && sql.contains("plum"), "{sql}");
    pg.psql(port, "shop", "DROP TABLE items");
    sb.paddock_ok(&["service", "load", "main", "--db", "shop", "--file", dump_s]);
    assert_eq!(count(), "3");
    assert_eq!(
        pg.psql(port, "shop", "SELECT name FROM items WHERE id=2"),
        "pear"
    );
    let missing = fails(
        &sb,
        &[
            "service", "load", "main", "--db", "shop", "--file", "nope.sql",
        ],
    );
    assert!(missing.contains("no such file"), "{missing}");

    // backup -> damage -> restore (takes a pre-restore backup first)
    let out = sb.paddock_ok(&["service", "backup", "main", "nightly"]);
    assert!(out.contains("shop") && out.contains("Backup id"), "{out}");
    let backups = sb.json(&["service", "backups", "main"]);
    let backups = backups.as_array().unwrap();
    assert_eq!(backups.len(), 1, "{backups:?}");
    assert_eq!(backups[0]["label"], "nightly");
    assert!(backups[0]["databases"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d == "shop"));
    pg.psql(port, "shop", "DELETE FROM items WHERE id > 1");
    assert_eq!(count(), "1");
    let out = sb.paddock_ok(&["service", "restore", "main"]);
    assert!(out.contains("pre-restore"), "{out}");
    assert_eq!(count(), "3");
    let backups = sb.json(&["service", "backups", "main"]);
    let labels: Vec<_> = backups
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["label"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(labels.len(), 2, "{labels:?}");
    assert!(labels.contains(&"pre-restore".to_string()), "{labels:?}");
    assert!(labels.contains(&"nightly".to_string()), "{labels:?}");

    // `db backup` / `db restore` on the bare database too.
    let f = sb.root.join("db.sql");
    let f = f.to_str().unwrap();
    sb.paddock_ok(&["db", "backup", "shop", "--port", &p, "--file", f]);
    pg.psql(port, "shop", "DROP TABLE items");
    sb.paddock_ok(&["db", "restore", "shop", "--port", &p, "--file", f]);
    assert_eq!(count(), "3");

    // A stopped instance refuses dump.
    sb.paddock_ok(&["service", "stop", "main"]);
    wait_for("postgres to exit", 15, || !port_open(port));
    let m = fails(
        &sb,
        &["service", "dump", "main", "--db", "shop", "--file", dump_s],
    );
    assert!(m.contains("not running"), "{m}");

    finish(sb, &[port]);
}

#[test]
fn clone_keeps_data_and_delete_then_purge_frees_the_name() {
    let Some(pg) = pg_engine() else {
        return skip("no Homebrew postgresql@N binaries");
    };
    let sb = Sandbox::new("pgclone");
    sb.start_daemon();
    let port = free_port();
    pg.create(&sb, "src", port);
    sb.paddock_ok(&["db", "create", "shop", "--port", &port.to_string()]);
    pg.psql(
        port,
        "shop",
        "CREATE TABLE t(v int); INSERT INTO t VALUES (1),(2)",
    );

    let out = sb.paddock_ok(&["service", "clone", "src", "copy"]);
    assert!(out.contains("Cloned"), "{out}");
    let copy = row(&sb, "copy").expect("clone is listed");
    let cport = copy["port"].as_u64().unwrap() as u16;
    assert_ne!(cport, port);
    assert_eq!(copy["running"], true, "{copy}");
    assert_eq!(copy["version"], pg.version.as_str());
    assert_eq!(pg.psql(cport, "shop", "SELECT count(*) FROM t"), "2");
    // Source came back up, and the two now diverge independently.
    assert!(running(&sb, "src"), "source must be restarted after clone");
    pg.psql(port, "shop", "INSERT INTO t VALUES (3)");
    pg.psql(cport, "shop", "INSERT INTO t VALUES (4),(5),(6)");
    assert_eq!(pg.psql(port, "shop", "SELECT count(*) FROM t"), "3");
    assert_eq!(pg.psql(cport, "shop", "SELECT count(*) FROM t"), "5");

    // Name collisions.
    let m = fails(&sb, &["service", "clone", "src", "copy"]);
    assert!(m.contains("already exists"), "{m}");
    let spare = free_port().to_string();
    let m = fails(
        &sb,
        &[
            "service", "create", "copy", "--engine", "postgres", "--port", &spare,
        ],
    );
    assert!(m.contains("already exists"), "{m}");

    // delete keeps the data folder; the name stays taken until purged.
    let copy_dir = sb.paddock_dir().join("services/copy");
    let out = sb.paddock_ok(&["service", "delete", "copy"]);
    assert!(out.contains("purge"), "{out}");
    assert!(row(&sb, "copy").is_none());
    assert!(copy_dir.is_dir(), "delete must keep the data");
    wait_for("clone to exit", 15, || !port_open(cport));
    let m = fails(&sb, &["service", "clone", "src", "copy"]);
    assert!(m.contains("purge"), "{m}");
    let out = sb.paddock_ok(&["service", "purge", "copy"]);
    assert!(out.contains("leftover"), "{out}");
    assert!(!copy_dir.exists(), "purge must remove the leftover data");

    // The name is reusable and starts empty.
    let again = free_port();
    pg.create(&sb, "copy", again);
    assert_eq!(
        pg.psql(
            again,
            "postgres",
            "SELECT count(*) FROM pg_database WHERE datname='shop'"
        ),
        "0"
    );
    // purge of a live instance stops it and erases the lot.
    let out = sb.paddock_ok(&["service", "purge", "copy"]);
    assert!(out.contains("Deleted"), "{out}");
    assert!(!copy_dir.exists());
    assert!(row(&sb, "copy").is_none());
    wait_for("purged instance to exit", 15, || !port_open(again));

    finish(sb, &[port, cport, again]);
}

#[test]
fn autostart_persists_and_boot_honours_it_and_port_changes_are_checked() {
    let Some(pg) = pg_engine() else {
        return skip("no Homebrew postgresql@N binaries");
    };
    let sb = Sandbox::new("pgauto");
    sb.start_daemon();
    let (pa, pb) = (free_port(), free_port());
    pg.create(&sb, "a", pa);
    pg.create(&sb, "b", pb);
    assert_eq!(row(&sb, "b").unwrap()["autostart"], true);

    sb.paddock_ok(&["service", "autostart", "b", "off"]);
    let cfg = paddock_core::config::ServicesConfig::load(&sb.paddock_dir().join("services.toml"))
        .unwrap();
    let on_disk = |n: &str| {
        cfg.instances
            .iter()
            .find(|i| i.name == n)
            .unwrap()
            .autostart
    };
    assert!(!on_disk("b"));
    assert!(on_disk("a"));
    let m = fails(&sb, &["service", "autostart", "b", "maybe"]);
    assert!(m.contains("on or off"), "{m}");

    // Port conflicts: another instance's port, and a foreign listener.
    let held = TcpListener::bind("127.0.0.1:0").unwrap();
    let hp = held.local_addr().unwrap().port();
    for bad in [pa, hp] {
        let m = fails(&sb, &["service", "port", "b", &bad.to_string()]);
        assert!(m.contains("already in use"), "{m}");
        assert_eq!(row(&sb, "b").unwrap()["port"], pb, "port must not change");
        assert!(running(&sb, "b"), "b must be left running");
    }
    drop(held);
    let m = fails(&sb, &["service", "port", "b", "notaport"]);
    assert!(m.contains("valid port"), "{m}");

    // A real port change restarts it on the new port.
    let pc = free_port();
    sb.paddock_ok(&["service", "port", "b", &pc.to_string()]);
    assert_eq!(row(&sb, "b").unwrap()["port"], pc);
    assert!(port_open(pc) && !port_open(pb));
    pg.psql(pc, "postgres", "SELECT 1");

    // Daemon boot: only autostart instances come up.
    // (Stop them cleanly first: a SIGKILLed postmaster leaks a SysV segment.)
    sb.paddock_ok(&["service", "stop", "a"]);
    sb.paddock_ok(&["service", "stop", "b"]);
    wait_for("instances to stop", 15, || !port_open(pa) && !port_open(pc));
    sb.kill9_daemon();
    sb.start_daemon();
    wait_for("autostart instance a", 40, || port_open(pa));
    std::thread::sleep(Duration::from_secs(2));
    assert!(running(&sb, "a"));
    assert!(!running(&sb, "b"), "autostart=off must not boot");
    assert!(!port_open(pc));
    assert_eq!(row(&sb, "b").unwrap()["autostart"], false);
    pg.psql(pa, "postgres", "SELECT 1");

    // It still starts on demand, on its (moved) port.
    sb.paddock_ok(&["service", "start", "b"]);
    assert!(port_open(pc));

    finish(sb, &[pa, pb, pc]);
}

/// An external Postgres the test starts itself, killed on drop.
struct External {
    child: Child,
    dir: PathBuf,
}
impl Drop for External {
    fn drop(&mut self) {
        // SIGINT = fast shutdown (SIGKILL would leak a SysV shm segment).
        let _ = Command::new("/bin/kill")
            .args(["-INT", &self.child.id().to_string()])
            .status();
        let end = Instant::now() + Duration::from_secs(10);
        while self.child.try_wait().ok().flatten().is_none() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn adopted_external_instance_is_never_stopped_or_deleted() {
    let Some(pg) = pg_engine() else {
        return skip("no Homebrew postgresql@N binaries");
    };
    let sb = Sandbox::new("pgext");
    // Outside the sandbox root on purpose: it is "another app's" server, so
    // the harness sweep (which kills anything under the root) must not own it.
    let ext_dir = std::env::temp_dir().join(format!("pdkext-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&ext_dir);
    let data = ext_dir.join("data");
    std::fs::create_dir_all(&ext_dir).unwrap();
    let init = Command::new(pg.bin.join("initdb"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "en_US.UTF-8")
        .args([
            "-D",
            data.to_str().unwrap(),
            "-U",
            "postgres",
            "--auth=trust",
            "-E",
            "UTF8",
        ])
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    let eport = free_port();
    let ext = External {
        child: Command::new(pg.bin.join("postgres"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "en_US.UTF-8")
            .args(["-D", data.to_str().unwrap(), "-p", &eport.to_string()])
            .args(["-k", ext_dir.to_str().unwrap()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
        dir: ext_dir.clone(),
    };
    wait_for("external postgres", 30, || port_open(eport));
    pg.psql(
        eport,
        "postgres",
        "CREATE TABLE keep(v int); INSERT INTO keep VALUES (42)",
    );
    let alive = || pg.psql(eport, "postgres", "SELECT v FROM keep") == "42";

    sb.set_env("PADDOCKD_EXTERNAL_PORTS", &format!("postgres:{eport}"));
    sb.start_daemon();

    // Seen as external, not yet adopted.
    let list = sb.json(&["service", "list"]);
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), 1, "only the scanned external port: {list:?}");
    let seen = &list[0];
    assert_eq!(seen["port"], eport);
    assert_eq!(seen["external"], true, "{seen}");
    assert_eq!(seen["adopted"], false, "{seen}");
    assert_eq!(seen["running"], true);
    let listed = seen["name"].as_str().unwrap().to_string();

    let out = sb.paddock_ok(&["service", "import", &listed, "legacy"]);
    assert!(out.contains("legacy"), "{out}");
    let r = row(&sb, "legacy").expect("adopted instance listed");
    assert_eq!(r["adopted"], true);
    assert_eq!(r["external"], true);
    assert_eq!(r["autostart"], false);
    // Adopting the same port again is refused.
    assert!(fails(&sb, &["service", "import", &listed, "other"]).contains("no external service"));

    // Every lifecycle verb is refused, and the server stays up.
    for args in [
        vec!["service", "start", "legacy"],
        vec!["service", "stop", "legacy"],
        vec!["service", "restart", "legacy"],
        vec!["service", "port", "legacy", "54999"],
        vec!["service", "autostart", "legacy", "on"],
        vec!["service", "clone", "legacy", "copy"],
        vec!["service", "purge", "legacy"],
    ] {
        let m = fails(&sb, &args);
        assert!(m.contains("another app"), "{args:?}: {m}");
        assert!(port_open(eport) && alive(), "{args:?} disturbed the server");
    }
    assert!(row(&sb, "legacy").is_some());

    // It is usable, though: connection info and databases through paddock.
    let c = sb.json(&["service", "connection", "legacy"]);
    assert_eq!(c["adopted"], true);
    assert_eq!(c["port"], eport);
    assert!(c["data_dir"].is_null(), "paddock must not guess its layout");
    sb.paddock_ok(&["db", "create", "viaadopt", "--port", &eport.to_string()]);
    assert_eq!(
        pg.psql(
            eport,
            "postgres",
            "SELECT count(*) FROM pg_database WHERE datname='viaadopt'"
        ),
        "1"
    );

    // Delete only forgets it; the server and its data are untouched.
    let out = sb.paddock_ok(&["service", "delete", "legacy"]);
    assert!(out.contains("untouched"), "{out}");
    assert!(row(&sb, "legacy").is_none());
    assert!(port_open(eport) && alive());
    assert!(data.join("PG_VERSION").is_file(), "data dir was removed");
    // ...and it is offered for adoption again.
    assert_eq!(row(&sb, &listed).unwrap()["adopted"], false);

    // A daemon crash never touches it either.
    sb.kill9_daemon();
    assert!(port_open(eport) && alive());

    drop(sb);
    assert!(port_open(eport), "external server was killed by teardown");
    drop(ext);
    wait_for("external postgres to exit", 15, || !port_open(eport));
    let _ = std::fs::remove_file(format!("/tmp/.s.PGSQL.{eport}"));
}

#[test]
fn connection_json_and_catalog_have_the_shapes_the_screen_reads() {
    let Some(pg) = pg_engine() else {
        return skip("no Homebrew postgresql@N binaries");
    };
    let sb = Sandbox::new("pgconn");
    sb.start_daemon();
    let port = free_port();
    pg.create(&sb, "main", port);

    let c = sb.json(&["service", "connection", "main", "--db", "shop"]);
    for k in [
        "name",
        "engine",
        "version",
        "running",
        "external",
        "adopted",
        "autostart",
        "host",
        "port",
        "username",
        "password",
        "database",
        "url",
        "cli",
        "env",
        "env_text",
        "can_dump",
        "data_dir",
        "size_bytes",
        "clients",
    ] {
        assert!(c.get(k).is_some(), "connection lacks `{k}`: {c}");
    }
    assert_eq!(c["name"], "main");
    assert_eq!(c["engine"], "postgres");
    assert_eq!(c["port"], port);
    assert_eq!(c["host"], "127.0.0.1");
    assert_eq!(c["username"], "postgres");
    assert_eq!(c["database"], "shop");
    assert_eq!(c["running"], true);
    assert_eq!(c["can_dump"], true);
    assert!(c["cli"].as_str().unwrap().contains("psql"), "{c}");
    assert!(
        c["cli"].as_str().unwrap().contains(&port.to_string()),
        "{c}"
    );
    assert!(c["url"].as_str().unwrap().contains(&port.to_string()));
    let env = c["env"].as_object().expect("env is a map");
    assert_eq!(env["DB_CONNECTION"], "pgsql");
    assert_eq!(env["DB_PORT"], port.to_string().as_str());
    assert_eq!(env["DB_DATABASE"], "shop");
    assert_eq!(env["DB_HOST"], "127.0.0.1");
    assert!(c["env_text"]
        .as_str()
        .unwrap()
        .contains(&format!("DB_PORT={port}")));
    assert!(c["size_bytes"].as_u64().unwrap() > 1_000_000, "{c}");
    assert!(Path::new(c["data_dir"].as_str().unwrap()).starts_with(&sb.root));
    let clients = c["clients"].as_array().unwrap();
    assert!(!clients.is_empty());
    for cl in clients {
        assert!(cl["id"].is_string() && cl["label"].is_string() && cl["installed"].is_boolean());
    }
    // Text form names the same facts.
    let text = sb.paddock_ok(&["service", "connection", "main"]);
    assert!(
        text.contains(&port.to_string()) && text.contains("psql"),
        "{text}"
    );
    assert!(fails(&sb, &["service", "connection", "ghost"]).contains("no service named"));

    // Catalog: every installable version, newest first per engine.
    let cat = sb.json(&["service", "catalog"]);
    let cat = cat.as_array().unwrap();
    assert!(cat.len() > 10);
    for r in cat {
        assert!(r["engine"].is_string() && r["version"].is_string());
        assert!(
            matches!(r["source"].as_str(), Some("homebrew" | "download")),
            "{r}"
        );
    }
    let pgv: Vec<_> = cat.iter().filter(|r| r["engine"] == "postgres").collect();
    assert_eq!(pgv[0]["version"], "18");
    let text = sb.paddock_ok(&["service", "catalog", "postgres"]);
    assert!(text.contains("postgres") && text.contains("18"), "{text}");

    // Versions the daemon can actually start.
    let vs = sb.json(&["service", "versions", "postgres"]);
    assert!(vs
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["version"] == pg.version.as_str()));

    finish(sb, &[port]);
}

/// First installed version of an engine, per the daemon.
fn first_version(sb: &Sandbox, engine: &str) -> Option<String> {
    sb.json(&["service", "versions", engine])
        .as_array()?
        .first()?["version"]
        .as_str()
        .map(str::to_string)
}

#[test]
fn mysql_family_create_start_db_dump_load() {
    let sb = Sandbox::new("mysql");
    sb.start_daemon();
    let Some((engine, version)) = ["mysql", "mariadb"]
        .iter()
        .find_map(|e| first_version(&sb, e).map(|v| (*e, v)))
    else {
        return skip("no mysql/mariadb server binaries");
    };
    let port = free_port();
    let p = port.to_string();
    let out = sb.paddock(&[
        "service",
        "create",
        "my",
        "--engine",
        engine,
        "--version",
        &version,
        "--port",
        &p,
    ]);
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr).into_owned();
        // A keg without a usable server (client-only) is a skip, not a failure.
        if msg.contains("binaries not found") || msg.contains("initialising") {
            eprintln!("{msg}\n{}", sb.log_tail());
            return skip(&format!("{engine} {version} not runnable here"));
        }
        panic!("create failed: {msg}\n{}", sb.log_tail());
    }
    wait_for("mysql to listen", 60, || port_open(port));
    assert!(running(&sb, "my"));

    sb.paddock_ok(&["db", "create", "shop", "--engine", engine, "--port", &p]);
    assert!(sb
        .paddock_ok(&["db", "list", "--engine", engine, "--port", &p])
        .lines()
        .any(|l| l.trim() == "shop"));
    let q = |sql: &str, write: bool| {
        // Trailing-varargs: `--write` must precede the positionals.
        let mut a = vec!["db"];
        if write {
            a.push("--write");
        }
        a.extend(["browse", "my", "shop", "query", sql]);
        sb.paddock_ok(&a)
    };
    q(
        "CREATE TABLE items(id INT PRIMARY KEY, name VARCHAR(20))",
        true,
    );
    q("INSERT INTO items VALUES (1,'apple'),(2,'pear')", true);
    assert!(q("SELECT name FROM items ORDER BY id", false).contains("pear"));

    let dump = sb.root.join("my.sql");
    let dump = dump.to_str().unwrap();
    sb.paddock_ok(&["service", "dump", "my", "--db", "shop", "--file", dump]);
    assert!(std::fs::read_to_string(dump).unwrap().contains("apple"));
    q("DROP TABLE items", true);
    sb.paddock_ok(&["service", "load", "my", "--db", "shop", "--file", dump]);
    let rows = q("SELECT name FROM items ORDER BY id", false);
    assert!(rows.contains("apple") && rows.contains("pear"), "{rows}");

    sb.paddock_ok(&["service", "stop", "my"]);
    wait_for("mysql to exit", 30, || !port_open(port));
    finish(sb, &[port]);
}

/// Backstop for servers whose command line names no sandbox path (so the
/// sandbox sweep misses them if a test panics): kill whatever listens on our
/// own random port.
struct KillListener(u16);
impl Drop for KillListener {
    fn drop(&mut self) {
        if let Ok(o) = Command::new("lsof")
            .args(["-ti", &format!("tcp:{}", self.0), "-sTCP:LISTEN"])
            .output()
        {
            for pid in String::from_utf8_lossy(&o.stdout).split_whitespace() {
                let _ = Command::new("kill").args(["-KILL", pid]).status();
            }
        }
    }
}

#[test]
fn redis_family_create_start_stop() {
    let sb = Sandbox::new("redis");
    sb.start_daemon();
    let Some((engine, version)) = ["valkey", "redis"]
        .iter()
        .find_map(|e| first_version(&sb, e).map(|v| (*e, v)))
    else {
        return skip("no valkey/redis server binaries");
    };
    let port = free_port();
    let _kill = KillListener(port);
    let out = sb.paddock_ok(&[
        "service",
        "create",
        "cache",
        "--engine",
        engine,
        "--version",
        &version,
        "--port",
        &port.to_string(),
    ]);
    assert!(out.contains("healthy"), "{out}\n{}", sb.log_tail());
    let ping = || -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(b"PING\r\n").unwrap();
        let mut b = [0u8; 16];
        let n = s.read(&mut b).unwrap_or(0);
        String::from_utf8_lossy(&b[..n]).into_owned()
    };
    assert!(ping().starts_with("+PONG"));
    // Key/value stores cannot be dumped.
    assert!(fails(
        &sb,
        &["service", "dump", "cache", "--db", "0", "--file", "x.sql"]
    )
    .contains("postgres, mysql and mariadb"));
    sb.paddock_ok(&["service", "stop", "cache"]);
    wait_for("redis to exit", 15, || !port_open(port));
    assert!(!running(&sb, "cache"));
    sb.paddock_ok(&["service", "start", "cache"]);
    wait_for("redis back", 15, || port_open(port));
    assert!(ping().starts_with("+PONG"));
    // redis-server's command line names no path, so the sandbox sweep cannot
    // find it: stop it through the daemon.
    sb.paddock_ok(&["service", "stop", "cache"]);
    wait_for("redis to exit", 15, || !port_open(port));
    finish(sb, &[port]);
}

#[test]
fn pgvector_is_enabled_per_database_through_the_cli() {
    // The first Homebrew PostgreSQL that ships the extension's files.
    let found = ["18", "17", "16", "15"].into_iter().find_map(|v| {
        ["/opt/homebrew/opt", "/usr/local/opt"]
            .into_iter()
            .find_map(|p| {
                let keg = PathBuf::from(format!("{p}/postgresql@{v}"));
                keg.join(format!("share/postgresql@{v}/extension/vector.control"))
                    .is_file()
                    .then(|| Pg {
                        version: v.to_string(),
                        bin: keg.join("bin"),
                    })
            })
    });
    let Some(pg) = found else {
        return skip("no Homebrew PostgreSQL with pgvector");
    };
    let sb = Sandbox::new("pgvector");
    sb.start_daemon();
    let port = free_port();
    pg.create(&sb, "pg", port);
    let p = port.to_string();
    sb.paddock_ok(&["db", "create", "shop", "--port", &p]);
    let out = sb.paddock_ok(&["db", "vector-status", "shop", "--port", &p]);
    assert!(out.contains("not enabled"), "{out}");
    let out = sb.paddock_ok(&["db", "vector", "shop", "--port", &p]);
    assert!(out.contains("Enabled pgvector"), "{out}");
    let out = sb.paddock_ok(&["db", "vector", "shop", "--port", &p]);
    assert!(out.contains("is enabled"), "{out}");
    assert_eq!(pg.psql(port, "shop", "SELECT '[1,2,3]'::vector"), "[1,2,3]");
    finish(sb, &[port]);
}

#[test]
fn ollama_lists_models_and_never_pulls_without_a_yes() {
    if !Path::new("/opt/homebrew/bin/ollama").is_file() {
        return skip("ollama is not installed");
    }
    let sb = Sandbox::new("ollama");
    sb.start_daemon();
    let port = free_port();
    sb.paddock_ok(&[
        "service",
        "create",
        "o",
        "--engine",
        "ollama",
        "--port",
        &port.to_string(),
    ]);
    wait_for("ollama to listen", 60, || port_open(port));
    // The sandbox HOME has no models.
    assert!(sb.json(&["service", "models", "o"]).is_array());
    let out = sb.paddock_with_stdin(&["service", "pull", "o", "llama3.2:1b"], "\n");
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("not downloaded"), "{err}");
    finish(sb, &[port]);
}
