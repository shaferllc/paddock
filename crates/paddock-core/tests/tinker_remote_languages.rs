//! Non-PHP Tinker over connections, against fake `ssh` / `docker` / `kubectl`
//! that run the planned command on this machine. The ssh fake hands the command
//! string to a real `sh -c`, so the quoting is exercised for real. No server is
//! contacted. One test function: it changes `PATH` for the whole process.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use paddock_core::tinker::conn::{ConnStore, Connection, Kind};
use paddock_core::tinker::{self, Event, Request, Target};

const SSH: &str = r#"#!/bin/sh
echo "$@" >> "$(dirname "$0")/argv.log"
while [ "$1" != "--" ]; do shift; done
exec sh -c "$3"
"#;
const DOCKER: &str = r#"#!/bin/sh
echo "$@" >> "$(dirname "$0")/argv.log"
if [ "$1" = compose ]; then shift 3; else shift 2; fi
while :; do
  case "$1" in
    -w) cd "$2" || exit 1; shift 2 ;;
    -e) export "$2"; shift 2 ;;
    *) break ;;
  esac
done
shift
exec "$@"
"#;
const KUBECTL: &str = r#"#!/bin/sh
echo "$@" >> "$(dirname "$0")/argv.log"
while [ "$1" != "--" ]; do shift; done
shift
exec "$@"
"#;
const PSQL: &str = r#"#!/bin/sh
echo password,options,sql
printf '%s,%s,"' "$PGPASSWORD" "$PGOPTIONS"; cat; echo '"'
"#;

fn script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn have(tool: &str) -> bool {
    let ok = tinker::conn::find_on_path(tool).is_some();
    if !ok {
        eprintln!("skipping {tool}: not installed");
    }
    ok
}

#[test]
fn interpreted_languages_run_over_connections() {
    let root = std::env::temp_dir().join(format!("paddock-remote-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    // A directory name a shell would mangle if it were not quoted.
    let app = root.join("app dir's $HOME");
    let bin = root.join("bin");
    fs::create_dir_all(&app).unwrap();
    fs::create_dir_all(&bin).unwrap();
    for (name, body) in [
        ("ssh", SSH),
        ("docker", DOCKER),
        ("kubectl", KUBECTL),
        ("psql", PSQL),
    ] {
        script(&bin.join(name), body);
    }
    let mut path = vec![bin.clone()];
    path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    std::env::set_var("PATH", std::env::join_paths(path).unwrap());

    let home = root.to_str().unwrap();
    let store = ConnStore::open(Some(home)).unwrap();
    for kind in [
        Kind::Ssh,
        Kind::Docker,
        Kind::Kubectl,
        Kind::Sail,
        Kind::Vapor,
    ] {
        let c = Connection {
            id: kind.to_string(),
            label: kind.to_string(),
            kind,
            host: Some("fake.invalid".into()),
            container: (kind == Kind::Docker).then(|| "app".into()),
            pod: Some("app".into()),
            environment: Some("production".into()),
            path: Some(app.to_str().unwrap().into()),
            ..Default::default()
        };
        store.add(c, false).unwrap();
    }

    let target = Target {
        dir: root.clone(),
        php: "php".into(),
        site: None,
    };
    let run = |conn: &str, language: &str, code: &str, write: bool| {
        let mut req = Request::run(code, root.to_str().unwrap());
        req.language = language.into();
        req.options.allow_write = write;
        let mut out = String::new();
        let outcome = tinker::run(
            Some(home),
            &target,
            Some(conn),
            req,
            None,
            &mut |ev, raw| {
                if !matches!(ev, Event::Start { .. } | Event::End { .. }) {
                    out.push_str(&raw);
                    out.push('\n');
                }
            },
        );
        outcome.map(|o| (o.ok, out))
    };

    // Shell metacharacters in the code come back as text and never execute.
    let hostile = r#"'"; $(touch PWNED) `touch PWNED` \ ]] é"#;
    let literal = |q: &str| {
        format!(
            "{q}{}{q}",
            hostile.replace('\\', "\\\\").replace('"', "\\\"")
        )
    };
    let programs = [
        ("python", "python3", literal("\"")),
        ("javascript", "node", literal("\"")),
        (
            "typescript",
            "node",
            format!("const s: string = {}\ns", literal("\"")),
        ),
        ("ruby", "ruby", format!("<<~'X'.chomp\n  {hostile}\nX")),
        ("lua", "lua", literal("\"")),
        (
            "perl",
            "perl",
            format!("my $s = <<'X';\n{hostile}\nX\nchomp $s;\n$s"),
        ),
        ("bash", "bash", format!("cat <<'X'\n{hostile}\nX")),
    ];
    let expected = serde_json::to_string(hostile).unwrap();
    let expected = &expected[1..expected.len() - 1];
    for conn in ["ssh", "docker", "kubectl"] {
        for (language, tool, code) in &programs {
            if !have(tool) {
                continue;
            }
            let (ok, out) = run(conn, language, code, false).unwrap();
            assert!(ok, "{conn} {language}: {out}");
            // The Lua runner escapes quotes and backslashes as \uXXXX.
            let seen = out.replace("\\u0022", "\\\"").replace("\\u005c", "\\\\");
            assert!(seen.contains(expected), "{conn} {language}: {out}");
        }
    }
    assert!(!app.join("PWNED").exists() && !root.join("PWNED").exists());
    // The code itself is on no command line, only stdin or base64.
    let logged = fs::read_to_string(bin.join("argv.log")).unwrap();
    assert!(!logged.is_empty() && !logged.contains("touch PWNED"));
    // Sail execs into /var/www/html, which this machine does not have, so only
    // its plan can be checked: the fake would fail on `-w`.
    let sail = store.get("sail").unwrap().unwrap().transport(None).unwrap();
    let plan = sail
        .program(&[("A", "b c".into())], &["bash".into(), "-s".into()])
        .unwrap();
    let words = "docker compose exec -T -w /var/www/html -e A=b c laravel.test bash -s";
    // Without the per-run `-e PADDOCK_TINKER_RUN=<random>` pair.
    let mut argv = plan.argv.clone();
    let at = argv
        .iter()
        .position(|a| a.starts_with("PADDOCK_TINKER_RUN="))
        .unwrap();
    argv.drain(at - 1..=at);
    assert_eq!(argv.join(" "), words);
    assert!(!plan.stdin_script && plan.cwd.as_deref() == Some(app.as_path()));

    // The code runs in the connection's directory.
    let (_, out) = run("ssh", "bash", "pwd", false).unwrap();
    assert!(out.contains("app dir's $HOME"), "{out}");

    // SQL: settings come from the target's .env; read-only unless asked.
    if have("sqlite3") {
        fs::create_dir_all(app.join("database")).unwrap();
        let db = app.join("database/database.sqlite");
        let made = std::process::Command::new("sqlite3")
            .arg(&db)
            .arg("create table t(a); insert into t values('kept');")
            .status()
            .unwrap();
        assert!(made.success());
        for conn in ["ssh", "docker", "kubectl"] {
            let (ok, out) = run(conn, "sql", "select a from t;", false).unwrap();
            assert!(ok && out.contains("kept"), "{conn}: {out}");
            let (ok, out) = run(conn, "sql", "delete from t;", false).unwrap();
            assert!(!ok && out.contains("readonly"), "{conn}: {out}");
        }
        fs::write(
            app.join(".env"),
            "DB_CONNECTION=sqlite\nDB_DATABASE=../x.db\n",
        )
        .unwrap();
        let err = run("ssh", "sql", "select 1;", false).unwrap_err();
        assert!(err.to_string().contains("outside"), "{err:#}");
    }

    // A server database: the password goes on stdin, never on a command line.
    let password = "p w'$(touch PWNED)";
    fs::write(
        app.join(".env"),
        format!("DB_CONNECTION=pgsql\nDB_DATABASE=app\nDB_PASSWORD={password}\n"),
    )
    .unwrap();
    let (ok, out) = run("ssh", "sql", "select 'x';", false).unwrap();
    assert!(
        ok && out.contains(password) && out.contains("default_transaction_read_only=on"),
        "{out}"
    );
    let (ok, out) = run("ssh", "sql", "delete from t", false).unwrap();
    assert!(!ok && out.contains("Refused"), "{out}");
    assert!(!app.join("PWNED").exists());

    // Compiled languages, and connections that only reach the vendor's tinker.
    for language in ["go", "rust", "java", "swift", "elixir"] {
        let err = run("ssh", language, "1", false).unwrap_err();
        assert!(
            err.to_string().contains("cannot run over a connection"),
            "{err}"
        );
    }
    let err = run("vapor", "python", "1", false).unwrap_err();
    assert!(err.to_string().contains("PHP only"), "{err}");

    let _ = fs::remove_dir_all(&root);
}
