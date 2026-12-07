//! `paddock repo` end to end: a throwaway repository served over HTTPS from
//! loopback, a sandbox Postgres, and the real CLI doing clone, action,
//! start/stop (one site and a project), update and reset-with-snapshot.

mod common;

use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::{have, skip, Sandbox};

const SERVE: &str = r#"
import functools, http.server, ssl, sys
h = functools.partial(http.server.SimpleHTTPRequestHandler, directory=sys.argv[1])
s = http.server.ThreadingHTTPServer(("127.0.0.1", int(sys.argv[2])), h)
c = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
c.load_cert_chain(sys.argv[3], sys.argv[4])
s.socket = c.wrap_socket(s.socket, server_side=True)
s.serve_forever()
"#;

const ARTISAN: &str = r#"<?php
$a = $argv[1] ?? '';
$env = parse_ini_file(__DIR__.'/.env', false, INI_SCANNER_RAW);
if ($a === 'key:generate' || $a === 'config:clear') { echo "ok\n"; exit; }
$db = new PDO("pgsql:host={$env['DB_HOST']};port={$env['DB_PORT']};dbname={$env['DB_DATABASE']}", $env['DB_USERNAME'], $env['DB_PASSWORD'] ?? '');
$db->setAttribute(PDO::ATTR_ERRMODE, PDO::ERRMODE_EXCEPTION);
if ($a === 'sql') { foreach ($db->query($argv[2]) as $r) echo $r[0], "\n"; exit; }
if ($a === 'migrate:fresh') $db->exec('DROP TABLE IF EXISTS items');
$db->exec('CREATE TABLE IF NOT EXISTS items (name text)');
if (in_array('--seed', $argv)) $db->exec("INSERT INTO items VALUES ('seeded')");
echo "artisan $a\n";
"#;

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run(dir: &Path, program: &str, args: &[&str]) {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn commit(work: &Path, message: &str) {
    run(work, "git", &["add", "-A"]);
    let id = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
    let mut args = id.to_vec();
    args.extend(["-c", "commit.gpgsign=false", "commit", "-qm", message]);
    run(work, "git", &args);
}

/// The approval token a `--json` run asks with, then the run with it.
fn approved(sb: &Sandbox, args: &[&str]) -> String {
    let mut a = args.to_vec();
    a.push("--json");
    let first = sb.paddock(&a);
    let out = String::from_utf8_lossy(&first.stdout).into_owned();
    let confirm = out
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v["event"] == "confirm");
    let out = match &confirm {
        Some(v) => {
            let token = v["approve"].as_str().unwrap().to_string();
            // `clone` leaves the checkout behind: approve with the command it names.
            let mut again: Vec<String> = v["rerun"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s.as_str().unwrap().to_string())
                .collect();
            again.extend(["--approve".into(), token, "--json".into()]);
            let again: Vec<&str> = again.iter().map(String::as_str).collect();
            let o = sb.paddock(&again);
            assert!(
                o.status.success(),
                "paddock {again:?}: {}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            );
            String::from_utf8_lossy(&o.stdout).into_owned()
        }
        None => {
            assert!(
                first.status.success(),
                "paddock {args:?}: {out}{}",
                String::from_utf8_lossy(&first.stderr)
            );
            out
        }
    };
    assert!(out.contains(r#""event":"finished""#), "{args:?}: {out}");
    out
}

fn sql(sb: &Sandbox, site: &Path, query: &str) -> Vec<String> {
    let out = Command::new("php")
        .args(["artisan", "sql", query])
        .current_dir(site)
        .env("HOME", &sb.home)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(String::from)
        .collect()
}

fn wait(what: &str, f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while !f() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn clone_action_start_stop_update_reset() {
    for tool in ["git", "python3", "openssl", "php", "npm", "pg_dump"] {
        if !have(tool) {
            return skip(&format!("{tool} is not on PATH"));
        }
    }
    let sb = Sandbox::new("repo");
    sb.start_daemon();
    if sb
        .json(&["service", "versions", "postgres"])
        .as_array()
        .is_none_or(Vec::is_empty)
    {
        return skip("no postgres");
    }
    let free = || {
        TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    };
    let pg = free().to_string();
    sb.paddock_ok(&[
        "service", "create", "pg", "--engine", "postgres", "--port", &pg,
    ]);

    // The origin: only https/ssh remotes are accepted, so serve it over TLS.
    let work = sb.root.join("work");
    std::fs::create_dir_all(work.join("public")).unwrap();
    for (file, text) in [
        ("artisan", ARTISAN),
        (".env.example", "APP_ENV=local\nDB_CONNECTION=pgsql\nDB_HOST=127.0.0.1\nDB_PORT=5432\nDB_DATABASE=app\nDB_USERNAME=x\nDB_PASSWORD=\n"),
        ("paddock.toml", "name = \"shop\"\nservices = [\"postgres\"]\n[actions]\nhello = \"echo hello-from-action\"\nfail = \"exit 3\"\n"),
        ("package.json", r#"{"scripts":{"dev":"node dev.js"}}"#),
        ("dev.js", "setInterval(() => console.log('dev tick'), 200);\n"),
        ("public/index.php", "<?php echo 'v1';\n"),
        (".gitignore", ".env\nnode_modules\npackage-lock.json\n"),
    ] {
        std::fs::write(work.join(file), text).unwrap();
    }
    run(&work, "git", &["init", "-q", "-b", "main"]);
    commit(&work, "v1");
    run(
        &sb.root,
        "git",
        &["clone", "-q", "--bare", "work", "srv/o.git"],
    );
    let bare = sb.root.join("srv/o.git");
    run(&bare, "git", &["update-server-info"]);
    run(
        &sb.root,
        "openssl",
        &[
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            "key.pem",
            "-out",
            "crt.pem",
            "-days",
            "1",
            "-subj",
            "/CN=127.0.0.1",
        ],
    );
    std::fs::write(sb.home.join(".gitconfig"), "[http]\nsslVerify = false\n").unwrap();
    std::fs::write(sb.root.join("serve.py"), SERVE).unwrap();
    let port = free();
    let _server = Server(
        Command::new("python3")
            .args([
                "-I",
                "serve.py",
                "srv",
                &port.to_string(),
                "crt.pem",
                "key.pem",
            ])
            .current_dir(&sb.root)
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait("git server", || {
        TcpStream::connect(("127.0.0.1", port)).is_ok()
    });

    // clone + setup
    let url = format!("https://127.0.0.1:{port}/o.git");
    let sites = sb.root.join("sites");
    std::fs::create_dir_all(&sites).unwrap();
    approved(
        &sb,
        &[
            "repo",
            "clone",
            &url,
            "--dir",
            sites.to_str().unwrap(),
            "--name",
            "shop",
            "--no-secure",
            "--no-open",
        ],
    );
    let site: PathBuf = sites.join("shop").canonicalize().unwrap();
    assert_eq!(sql(&sb, &site, "select name from items"), ["seeded"]);
    assert_eq!(sb.get("shop.test", "/"), (200, "v1".into()));

    // actions
    assert!(approved(&sb, &["repo", "action", "hello", "shop"]).contains("hello-from-action"));
    let bad = sb.paddock(&["repo", "action", "fail", "shop", "--json"]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stdout).contains(r#""event":"fail""#));

    // start / stop, one site then its project
    let dev_on = || {
        let v = sb.json(&["sites"]);
        let shop = v.as_array().unwrap().iter().find(|s| s["name"] == "shop");
        shop.unwrap()["dev_running"] == true
    };
    approved(&sb, &["repo", "start", "shop"]);
    assert!(dev_on(), "{}", sb.json(&["sites"]));
    approved(&sb, &["repo", "stop", "shop"]);
    assert!(!dev_on(), "{}", sb.json(&["sites"]));
    sb.paddock_ok(&["project", "add", "client", "shop"]);
    approved(&sb, &["repo", "start", "--project", "client"]);
    assert!(dev_on());

    // update: pulls, migrates and restarts the running dev server
    std::fs::write(work.join("public/index.php"), "<?php echo 'v2';\n").unwrap();
    commit(&work, "v2");
    run(
        &work,
        "git",
        &["push", "-q", bare.to_str().unwrap(), "main"],
    );
    run(&bare, "git", &["update-server-info"]);
    approved(&sb, &["repo", "update", "shop"]);
    assert_eq!(sb.get("shop.test", "/"), (200, "v2".into()));
    assert!(dev_on(), "update must leave the dev server running");

    // reset: snapshot first, and the snapshot restores
    sql(&sb, &site, "insert into items values ('precious')");
    approved(&sb, &["repo", "reset", "shop", "--yes"]);
    assert_eq!(sql(&sb, &site, "select name from items"), ["seeded"]);
    sb.paddock_ok(&["snapshot", "restore", "shop", "--yes"]);
    assert_eq!(
        sql(&sb, &site, "select name from items order by name"),
        ["precious", "seeded"]
    );

    approved(&sb, &["repo", "stop", "--project", "client", "--services"]);
    assert!(!dev_on());
    wait("postgres stopped", || {
        TcpStream::connect(("127.0.0.1", pg.parse::<u16>().unwrap())).is_err()
    });
}

/// A pinned managed runtime runs the project's installs, with its own
/// variables, instead of whatever is on `PATH`.
#[test]
fn setup_uses_the_pinned_managed_runtime() {
    use std::os::unix::fs::PermissionsExt;
    let sb = Sandbox::new("repo-rt");
    sb.set_env("GEM_PATH", "/someone/elses/gems");
    sb.start_daemon();
    let bin = sb.paddock_dir().join("runtimes/ruby/9.9.9/bin");
    std::fs::create_dir_all(&bin).unwrap();
    for (name, body) in [
        ("ruby", "#!/bin/sh\n"),
        (
            "bundle",
            "#!/bin/sh\necho \"$GEM_HOME|${GEM_PATH-unset}\" > bundled\n",
        ),
    ] {
        std::fs::write(bin.join(name), body).unwrap();
        std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let site = sb.root.join("sites/gemmy");
    std::fs::create_dir_all(&site).unwrap();
    std::fs::write(site.join(".ruby-version"), "9.9.9\n").unwrap();
    std::fs::write(site.join("Gemfile"), "source 'https://rubygems.org'\n").unwrap();
    approved(
        &sb,
        &[
            "repo",
            "setup",
            site.to_str().unwrap(),
            "--no-secure",
            "--no-open",
        ],
    );
    let seen = std::fs::read_to_string(site.join("bundled")).unwrap();
    assert!(
        seen.trim().ends_with("ruby/9.9.9/gems-home|unset"),
        "{seen}"
    );
}

/// A database that outlives its daemon is taken back by the next one, not
/// reported as stopped with its port "in use".
#[test]
fn a_restarted_daemon_takes_its_database_back() {
    if !have("lsof") || !have("postgres") {
        return skip("lsof or postgres is not on PATH");
    }
    let sb = Sandbox::new("adopt");
    sb.start_daemon();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let p = port.to_string();
    sb.paddock_ok(&[
        "service", "create", "pg", "--engine", "postgres", "--port", &p,
    ]);
    sb.term_daemon();
    sb.start_daemon();
    let running = || {
        let v = sb.json(&["service", "list"]);
        let pg = v.as_array().unwrap().iter().find(|s| s["name"] == "pg");
        pg.unwrap()["running"] == true
    };
    assert!(running(), "{}", sb.json(&["service", "list"]));
    sb.paddock_ok(&["service", "stop", "pg"]);
    wait("postgres stopped", || {
        TcpStream::connect(("127.0.0.1", port)).is_err()
    });
}

/// With a managed Ruby, Rails comes from that Ruby's own gems, whatever other
/// `rails` is on `PATH`.
#[test]
fn rails_comes_from_the_managed_ruby() {
    use std::os::unix::fs::PermissionsExt;
    let sb = Sandbox::new("rails");
    let bin = sb.paddock_dir().join("runtimes/ruby/9.9.9/bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("ruby"), "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(bin.join("ruby"), std::fs::Permissions::from_mode(0o755)).unwrap();
    sb.paddock_ok(&["runtime", "default", "ruby", "9.9.9"]);
    let sites = sb.root.join("sites");
    std::fs::create_dir_all(&sites).unwrap();
    let out = sb.paddock_ok(&[
        "new",
        "blog",
        "--stack",
        "rails",
        "--db",
        "sqlite",
        "--dir",
        sites.to_str().unwrap(),
        "--dry-run",
        "--json",
    ]);
    let plan: serde_json::Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
    assert_eq!(plan["steps"][0]["label"], "Install the rails gem", "{plan}");
}
