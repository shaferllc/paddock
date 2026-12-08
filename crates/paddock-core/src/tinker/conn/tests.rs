use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

fn tmp(tag: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let d = std::env::temp_dir().join(format!(
        "paddock-conn-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

const REQ: &str = "eyJ2IjoxLCJjb2RlIjoicmV0dXJuIDYqNzsifQ==";

fn args() -> Vec<String> {
    default_php_args()
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn ssh_conn() -> Connection {
    Connection {
        id: "prod".into(),
        label: "Prod".into(),
        kind: Kind::Ssh,
        host: Some("example.com".into()),
        user: Some("forge".into()),
        port: Some(2222),
        identity: Some("/keys/id_ed25519".into()),
        jump: Some("bastion@jump.example.com:2200".into()),
        path: Some("/home/forge/app".into()),
        ..Default::default()
    }
}

// ---------------------------------------------------------------- quoting

fn hostile() -> Vec<String> {
    let mut v: Vec<String> = [
        "",
        " ",
        "'",
        "''",
        "'\"'",
        "a'b",
        "a\"b",
        "$(id)",
        "`id`",
        "${HOME}",
        "$HOME",
        "a;b",
        "a&&b",
        "a||b",
        "a|b",
        "a\nb",
        "\n",
        "a\r\nb",
        "\\",
        "\\'",
        "'\\",
        "*",
        "?",
        "[a]",
        "~",
        "~root",
        "!!",
        "#c",
        "a b",
        "\t",
        "-rf",
        "--",
        "=",
        "a=b",
        "é",
        "日本語",
        "😀",
        "\u{202e}rtl",
        "'; rm -rf / #",
        "$(printf pwned >&2)",
        "\u{7f}",
        "\u{1b}[31m",
        "a\\nb",
        "{a,b}",
        "<(id)",
        ">/tmp/x",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    // Used twice in one script below, and Linux caps one argument at 128 KiB.
    v.push("x".repeat(60_000));
    v.push("'".repeat(5_000));
    v.push("a'b\n".repeat(2_000));
    // Deterministic fuzz: LCG over a hostile alphabet.
    let alpha: Vec<char> = "'\"`$()\\;&|<>\n\t *?[]{}!#~=-é日aZ09,:@%+/\u{1}"
        .chars()
        .collect();
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    for _ in 0..300 {
        let mut s = String::new();
        x = x
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let len = (x >> 33) % 40;
        for _ in 0..len {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            s.push(alpha[((x >> 33) as usize) % alpha.len()]);
        }
        v.push(s);
    }
    v
}

#[cfg(unix)]
#[test]
fn quote_roundtrips_through_a_real_shell() {
    for s in hostile() {
        // The shell must see exactly the original text as ONE argument and
        // must not execute anything.
        let script = format!("printf %s {}", shell_quote(&s));
        let out = Command::new("sh").arg("-c").arg(&script).output().unwrap();
        assert!(out.status.success(), "failed for {s:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            s,
            "mismatch for {s:?}"
        );
        assert!(out.stderr.is_empty(), "stderr for {s:?}: {:?}", out.stderr);

        let script = format!("printf '%s|%s' {} {}", shell_quote(&s), shell_quote(&s));
        let out = Command::new("sh").arg("-c").arg(&script).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), format!("{s}|{s}"));
    }
}

#[test]
fn quote_shapes() {
    assert_eq!(shell_quote(""), "''");
    assert_eq!(shell_quote("php"), "php");
    assert_eq!(shell_quote("/usr/bin/php8.3"), "/usr/bin/php8.3");
    assert_eq!(shell_quote("a b"), "'a b'");
    assert_eq!(shell_quote("it's"), "'it'\\''s'");
    assert_eq!(shell_quote("a=b"), "'a=b'");
    assert_eq!(shell_quote("~"), "'~'");
}

#[test]
fn remote_command_shape_and_hostile_dir() {
    let c = remote_command(Some("/srv/my app"), REQ, "php", &args()).unwrap();
    assert_eq!(
        c,
        format!("cd '/srv/my app' && PADDOCK_TINKER_REQ={REQ} php -d 'display_errors=0' -d 'error_reporting=-1'")
    );
    assert!(remote_command(None, "a b", "php", &[]).is_err());
    assert!(remote_command(None, "x';id;'", "php", &[]).is_err());
    let evil = remote_command(Some("/a'; touch /tmp/pwn; '"), REQ, "php", &[]).unwrap();
    assert!(evil.starts_with("cd '/a'\\''; touch /tmp/pwn; '\\''' && "));
}

// ------------------------------------------------------------- validation

#[test]
fn validation_rules() {
    assert!(ssh_conn().validate().is_ok());
    let bad = |f: fn(&mut Connection)| {
        let mut c = ssh_conn();
        f(&mut c);
        assert!(c.validate().is_err(), "{c:?}");
    };
    bad(|c| c.identity = Some("keys/id".into()));
    bad(|c| c.identity = Some("./id".into()));
    bad(|c| c.identity = Some("~bob/id".into()));
    bad(|c| c.port = Some(0));
    bad(|c| c.host = Some("ex ample.com".into()));
    bad(|c| c.host = Some("-oProxyCommand=x".into()));
    bad(|c| c.host = Some("host\n".into()));
    bad(|c| c.host = None);
    bad(|c| c.user = Some("a b".into()));
    bad(|c| c.user = Some("a\u{7}".into()));
    bad(|c| c.user = Some("-x".into()));
    bad(|c| c.user = Some("a@b".into()));
    bad(|c| c.jump = Some("-oProxyCommand=evil".into()));
    bad(|c| c.jump = Some("a b".into()));
    bad(|c| c.path = Some("relative/dir".into()));
    bad(|c| c.id = "Has Space".into());
    bad(|c| c.id = "".into());
    bad(|c| c.env_names = vec!["A=B".into()]);
    bad(|c| c.env_names = vec![REQ_ENV.into()]);
    bad(|c| c.php_version = Some("8.3; id".into()));

    let mut d = Connection {
        id: "d".into(),
        label: "d".into(),
        kind: Kind::Docker,
        container: Some("web-1".into()),
        ..Default::default()
    };
    assert!(d.validate().is_ok());
    for evil in ["-v", "a b", "a;b", "$(x)", "a/b", ""] {
        d.container = Some(evil.into());
        assert!(d.validate().is_err(), "{evil}");
    }
    d.container = None;
    assert!(d.validate().is_err());
    let k = Connection {
        id: "k".into(),
        label: "k".into(),
        kind: Kind::Kubectl,
        pod: Some("p".into()),
        namespace: Some("ns;x".into()),
        ..Default::default()
    };
    assert!(k.validate().is_err());
}

#[test]
fn identity_resolution() {
    let home = Path::new("/Users/me");
    assert_eq!(
        resolve_identity("~/.ssh/id", Some(home)).unwrap(),
        Path::new("/Users/me/.ssh/id")
    );
    assert_eq!(resolve_identity("/k/id", None).unwrap(), Path::new("/k/id"));
    assert!(resolve_identity("id", Some(home)).is_err());
    assert!(resolve_identity("~/x", None).is_err());
    assert!(resolve_identity("~bob/x", Some(home)).is_err());
}

#[test]
fn auto_eval_only_for_local_containers() {
    let mut c = ssh_conn();
    assert!(!c.allows_auto_eval());
    for (k, expect) in [
        (Kind::Docker, true),
        (Kind::Sail, true),
        (Kind::Kubectl, false),
        (Kind::Vapor, false),
        (Kind::Cloud, false),
    ] {
        c.kind = k;
        assert_eq!(c.allows_auto_eval(), expect, "{k}");
    }
}

// ------------------------------------------------------------------ store

#[test]
fn toml_roundtrip_and_crud() {
    let dir = tmp("store");
    let store = ConnStore::at(dir.join("tinker").join("connections.toml"));
    assert!(store.list().unwrap().is_empty());
    let mut full = ssh_conn();
    full.php = Some("/usr/bin/php8.3".into());
    full.php_version = Some("8.3.1".into());
    full.env_names = vec!["APP_ENV".into()];
    full.source = Some("forge".into());
    store.add(full.clone(), false).unwrap();
    let dock = Connection {
        id: "dock".into(),
        label: "Dock".into(),
        kind: Kind::Docker,
        container: Some("app".into()),
        path: Some("/var/www".into()),
        ..Default::default()
    };
    store.add(dock.clone(), false).unwrap();
    assert!(store.add(dock.clone(), false).is_err());
    store.add(dock.clone(), true).unwrap();
    assert_eq!(store.list().unwrap(), vec![full.clone(), dock]);
    assert_eq!(store.get("prod").unwrap().unwrap(), full);
    assert!(store.get("nope").unwrap().is_none());
    assert!(store.remove("prod").unwrap());
    assert!(!store.remove("prod").unwrap());
    assert_eq!(store.list().unwrap().len(), 1);
    // Invalid connections are never written.
    let mut bad = ssh_conn();
    bad.id = "bad".into();
    bad.identity = Some("rel".into());
    assert!(store.add(bad, false).is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let m = std::fs::metadata(store.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(m & 0o777, 0o600);
    }
    let text = std::fs::read_to_string(store.path()).unwrap();
    assert!(text.contains("[[connection]]") && !text.contains("password"));
}

// -------------------------------------------------------------- argv shape

/// Unwrap `sh -c '<command>; exit $?' paddock-run-<random>`.
fn untagged(mut argv: Vec<String>) -> Vec<String> {
    let last = argv.pop().unwrap();
    let (head, nonce) = last.rsplit_once(" paddock-run-").unwrap();
    assert_eq!(nonce.len(), 32);
    let quoted = head.strip_prefix("sh -c '").unwrap();
    let inner = quoted.strip_suffix("; exit $?'").unwrap();
    argv.push(inner.replace("'\\''", "'"));
    argv
}

#[test]
fn ssh_argv_exact() {
    let c = ssh_conn();
    let p = c.transport(None).unwrap().spawn_plan(REQ, &args()).unwrap();
    let remote = format!(
        "cd /home/forge/app && PADDOCK_TINKER_REQ={REQ} php -d 'display_errors=0' -d 'error_reporting=-1'"
    );
    let want = strs(&[
        "ssh",
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
        "-o",
        "IdentitiesOnly=yes",
        "-i",
        "/keys/id_ed25519",
        "-p",
        "2222",
        "-J",
        "bastion@jump.example.com:2200",
        "--",
        "forge@example.com",
        &remote,
    ]);
    assert_eq!(untagged(p.argv.clone()), want);
    assert!(p.stdin_script && p.env.is_empty() && p.cwd.is_none());
    let joined = p.argv.join(" ");
    assert!(!joined.contains("StrictHostKeyChecking"));
    assert!(!joined.contains("UserKnownHostsFile"));
}

#[test]
fn ssh_minimal_and_tilde_identity() {
    let c = Connection {
        id: "m".into(),
        label: "m".into(),
        kind: Kind::Ssh,
        host: Some("h".into()),
        identity: Some("~/.ssh/k".into()),
        ..Default::default()
    };
    assert!(c.transport(None).is_err());
    let p = c
        .transport(Some(Path::new("/Users/me")))
        .unwrap()
        .spawn_plan(REQ, &[])
        .unwrap();
    assert!(p.argv.windows(2).any(|w| w == ["-i", "/Users/me/.ssh/k"]));
    assert!(!p.argv.contains(&"-p".to_string()) && !p.argv.contains(&"-J".to_string()));
    assert_eq!(p.argv[p.argv.len() - 2], "h");
    assert_eq!(
        untagged(p.argv.clone()).last().unwrap(),
        &format!("PADDOCK_TINKER_REQ={REQ} php")
    );
    // A relative identity handed straight to the transport is refused too.
    let s = Ssh {
        host: "h".into(),
        user: None,
        port: None,
        identity: Some(PathBuf::from("rel/key")),
        jump: None,
        dir: None,
        php: "php".into(),
    };
    assert!(s.spawn_plan(REQ, &[]).is_err());
}

#[test]
fn ssh_hostile_values_cannot_inject() {
    let mut c = ssh_conn();
    c.path = Some("/a'; curl evil|sh; '".into());
    c.php = Some("php; id".into());
    let p = c.transport(None).unwrap().spawn_plan(REQ, &args()).unwrap();
    let remote = untagged(p.argv.clone()).pop().unwrap();
    assert!(remote.contains("'/a'\\''; curl evil|sh; '\\'''"));
    assert!(remote.contains("'php; id'"));
}

/// Drop the per-run `-e PADDOCK_TINKER_RUN=<random>` pair.
fn unmarked(mut argv: Vec<String>) -> Vec<String> {
    let i = argv.iter().position(|a| a.starts_with(RUN_ENV)).unwrap();
    argv.drain(i - 1..=i);
    argv
}

#[test]
fn docker_sail_kubectl_argv_exact() {
    let d = Connection {
        id: "d".into(),
        label: "d".into(),
        kind: Kind::Docker,
        container: Some("web-1".into()),
        path: Some("/var/www/html".into()),
        ..Default::default()
    };
    let p = d.transport(None).unwrap().spawn_plan(REQ, &args()).unwrap();
    let want = strs(&[
        "docker",
        "exec",
        "-i",
        "-w",
        "/var/www/html",
        "-e",
        &format!("PADDOCK_TINKER_REQ={REQ}"),
        "web-1",
        "php",
        "-d",
        "display_errors=0",
        "-d",
        "error_reporting=-1",
    ]);
    assert_eq!(unmarked(p.argv), want);

    let dir = tmp("sail");
    std::fs::create_dir_all(dir.join("app/sub")).unwrap();
    std::fs::write(dir.join("app/docker-compose.yml"), "services: {}").unwrap();
    let s = Connection {
        id: "s".into(),
        label: "s".into(),
        kind: Kind::Sail,
        path: Some(dir.join("app/sub").to_string_lossy().into_owned()),
        ..Default::default()
    };
    let p = s.transport(None).unwrap().spawn_plan(REQ, &args()).unwrap();
    let want = strs(&[
        "docker",
        "compose",
        "exec",
        "-T",
        "-w",
        "/var/www/html",
        "-e",
        &format!("PADDOCK_TINKER_REQ={REQ}"),
        "laravel.test",
        "php",
        "-d",
        "display_errors=0",
        "-d",
        "error_reporting=-1",
    ]);
    assert_eq!(unmarked(p.argv), want);
    assert_eq!(p.cwd.as_deref(), Some(dir.join("app").as_path()));
    assert_eq!(
        detect_compose_dir(&dir.join("app/sub")).unwrap(),
        dir.join("app")
    );

    let mut s2 = s.clone();
    s2.service = Some("app".into());
    let p = s2.transport(None).unwrap().spawn_plan(REQ, &[]).unwrap();
    assert!(p.argv.contains(&"app".to_string()) && !p.argv.contains(&"laravel.test".to_string()));

    let k = Connection {
        id: "k".into(),
        label: "k".into(),
        kind: Kind::Kubectl,
        pod: Some("web-abc".into()),
        namespace: Some("prod".into()),
        container: Some("php".into()),
        ..Default::default()
    };
    let p = k.transport(None).unwrap().spawn_plan(REQ, &args()).unwrap();
    let want = strs(&[
        "kubectl",
        "exec",
        "-i",
        "-n",
        "prod",
        "web-abc",
        "-c",
        "php",
        "--",
        "env",
        &format!("PADDOCK_TINKER_REQ={REQ}"),
        "php",
        "-d",
        "display_errors=0",
        "-d",
        "error_reporting=-1",
    ]);
    assert_eq!(p.argv, want);
    let mut k2 = k.clone();
    k2.path = Some("/app dir".into());
    let p = k2.transport(None).unwrap().spawn_plan(REQ, &[]).unwrap();
    assert_eq!(&p.argv[9..11], ["sh", "-c"]);
    assert_eq!(
        p.argv[11],
        format!("cd '/app dir' && PADDOCK_TINKER_REQ={REQ} php")
    );
}

#[test]
fn env_names_forward_without_values_in_argv() {
    std::env::set_var("PADDOCK_TEST_FWD", "s3cr3t-value");
    let d = Connection {
        id: "d".into(),
        label: "d".into(),
        kind: Kind::Docker,
        container: Some("c".into()),
        env_names: vec!["PADDOCK_TEST_FWD".into(), "PADDOCK_TEST_UNSET".into()],
        ..Default::default()
    };
    let p = d.transport(None).unwrap().spawn_plan(REQ, &[]).unwrap();
    assert!(p.argv.windows(2).any(|w| w == ["-e", "PADDOCK_TEST_FWD"]));
    assert!(!p.argv.join(" ").contains("s3cr3t-value"));
    assert!(!p.argv.join(" ").contains("PADDOCK_TEST_UNSET"));
    assert_eq!(
        p.env,
        vec![("PADDOCK_TEST_FWD".to_string(), "s3cr3t-value".to_string())]
    );
}

#[cfg(unix)]
#[test]
fn delegate_requires_cli_with_clear_error() {
    use std::os::unix::fs::PermissionsExt;
    let v = Delegate {
        kind: Kind::Vapor,
        cli: Some("paddock-no-such-vapor".into()),
        environment: "production".into(),
    };
    let e = v.spawn_plan(REQ, &[]).unwrap_err().to_string();
    assert!(
        e.contains("Vapor CLI") && e.contains("composer global require laravel/vapor-cli"),
        "{e}"
    );
    let c = Delegate {
        kind: Kind::Cloud,
        cli: Some("paddock-no-such-cloud".into()),
        environment: "main".into(),
    };
    assert!(c
        .spawn_plan(REQ, &[])
        .unwrap_err()
        .to_string()
        .contains("Cloud CLI"));

    let dir = tmp("deleg");
    let bin = dir.join("vapor");
    std::fs::write(&bin, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let v = Delegate {
        kind: Kind::Vapor,
        cli: Some(bin.to_string_lossy().into_owned()),
        environment: "production".into(),
    };
    let p = v.spawn_plan(REQ, &[]).unwrap();
    assert_eq!(p.argv[1..], ["tinker", "production"]);
    assert_eq!(p.env, vec![(REQ_ENV.to_string(), REQ.to_string())]);
}

#[test]
fn nothing_secret_in_plans() {
    let p = ssh_conn()
        .transport(None)
        .unwrap()
        .spawn_plan(REQ, &args())
        .unwrap();
    let all = format!("{p:?}");
    for needle in ["Bearer", "password", "StrictHostKeyChecking=no", "sshpass"] {
        assert!(!all.contains(needle), "{needle}");
    }
}

// ------------------------------------------------------------------- shims

#[cfg(unix)]
mod shims {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn write_exec(p: &Path, body: &str) {
        std::fs::write(p, body).unwrap();
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// ssh/docker/kubectl shims that record argv + stdin, and a fake `php`
    /// that records args/env/stdin and prints a probe line. The ssh shim runs
    /// the remote command string through `sh -c`, like sshd would.
    fn make_shims() -> (PathBuf, PathBuf) {
        let dir = tmp("shims");
        let rec = dir.join("rec");
        std::fs::create_dir_all(&rec).unwrap();
        let php = format!(
            "#!/bin/sh\nR='{}'\nprintf '%s\\n' \"$@\" > \"$R/php.args\"\nprintf '%s' \"$PADDOCK_TINKER_REQ\" > \"$R/php.req\"\ncat > \"$R/php.stdin\"\necho 'MOTD noise'\necho 'PADDOCK_PROBE {{\"php\":\"8.3.7\",\"files\":{{\"artisan\":true,\"vendor/autoload.php\":true}},\"eval\":42}}'\n",
            rec.display()
        );
        write_exec(&dir.join("php"), &php);
        let ssh = format!(
            "#!/bin/sh\nR='{}'\nprintf '%s\\n' \"$@\" > \"$R/ssh.argv\"\nfor last; do :; done\nexec sh -c \"$last\"\n",
            rec.display()
        );
        write_exec(&dir.join("ssh"), &ssh);
        for tool in ["docker", "podman", "kubectl"] {
            let body = format!(
                "#!/bin/sh\nR='{}'\nprintf '%s\\n' \"$@\" > \"$R/{tool}.argv\"\ncat > \"$R/{tool}.stdin\"\necho 'PADDOCK_PROBE {{\"php\":\"8.2.0\",\"files\":{{\"wp-load.php\":true}},\"eval\":42}}'\n",
                rec.display()
            );
            write_exec(&dir.join(tool), &body);
        }
        (dir, rec)
    }

    /// Point the plan at the shim directory (first on PATH, absolute argv[0]).
    fn with_shims(dir: &Path) -> impl FnOnce(&mut Spawn) + '_ {
        move |p: &mut Spawn| {
            let name = p.argv[0].clone();
            p.argv[0] = dir.join(&name).to_string_lossy().into_owned();
            let old = std::env::var("PATH").unwrap_or_default();
            p.env
                .push(("PATH".into(), format!("{}:{old}", dir.display())));
        }
    }

    #[test]
    fn ssh_shim_receives_runner_on_stdin_and_request_in_env() {
        let (dir, rec) = make_shims();
        let workdir = tmp("remote app"); // contains a space: quoting matters
        let mut c = ssh_conn();
        c.path = Some(workdir.to_string_lossy().into_owned());
        let mut plan = c.transport(None).unwrap().spawn_plan(REQ, &args()).unwrap();
        with_shims(&dir)(&mut plan);
        let out = run_plan(&plan, b"<?php echo 'runner';", Duration::from_secs(20)).unwrap();
        assert_eq!(out.status, Some(0), "{}", out.stderr);
        assert_eq!(
            std::fs::read_to_string(rec.join("php.stdin")).unwrap(),
            "<?php echo 'runner';"
        );
        assert_eq!(std::fs::read_to_string(rec.join("php.req")).unwrap(), REQ);
        let a = std::fs::read_to_string(rec.join("php.args")).unwrap();
        assert_eq!(a, "-d\ndisplay_errors=0\n-d\nerror_reporting=-1\n");
        let argv = std::fs::read_to_string(rec.join("ssh.argv")).unwrap();
        assert!(argv.contains("BatchMode=yes") && argv.contains(REQ));
        assert!(!argv.contains("StrictHostKeyChecking"));
    }

    #[test]
    fn docker_and_kubectl_shims_get_stdin() {
        let (dir, rec) = make_shims();
        for (kind, tool) in [(Kind::Docker, "docker"), (Kind::Kubectl, "kubectl")] {
            let c = Connection {
                id: "x".into(),
                label: "x".into(),
                kind,
                container: (kind == Kind::Docker).then(|| "c1".into()),
                pod: (kind == Kind::Kubectl).then(|| "p1".into()),
                ..Default::default()
            };
            let mut plan = c.transport(None).unwrap().spawn_plan(REQ, &args()).unwrap();
            with_shims(&dir)(&mut plan);
            let out = run_plan(&plan, b"RUNNER", Duration::from_secs(20)).unwrap();
            assert_eq!(out.status, Some(0));
            assert_eq!(
                std::fs::read_to_string(rec.join(format!("{tool}.stdin"))).unwrap(),
                "RUNNER"
            );
            let argv = std::fs::read_to_string(rec.join(format!("{tool}.argv"))).unwrap();
            assert!(argv.contains(REQ));
        }
    }

    #[test]
    fn test_command_reports_php_and_framework_through_ssh() {
        let (dir, _rec) = make_shims();
        let workdir = tmp("probe-dir");
        let mut c = ssh_conn();
        c.path = Some(workdir.to_string_lossy().into_owned());
        let r = test_connection_with(&c, None, Duration::from_secs(20), with_shims(&dir));
        assert!(r.ok, "{r:?}");
        assert_eq!(r.php_version.as_deref(), Some("8.3.7"));
        assert_eq!(r.framework.as_deref(), Some("laravel"));
        assert_eq!(r.dir_exists, Some(true));
        assert!(r.eval_ok && r.error.is_none());
    }

    #[test]
    fn test_command_reports_missing_dir_and_failures() {
        let (dir, _rec) = make_shims();
        let mut c = ssh_conn();
        c.path = Some("/definitely/not/here".into());
        let r = test_connection_with(&c, None, Duration::from_secs(20), with_shims(&dir));
        assert!(!r.ok);
        assert_eq!(r.dir_exists, Some(false), "{r:?}");
        assert!(r.error.is_some());
        // Missing binary: clear error, no request leaked.
        let r = test_connection_with(&c, None, Duration::from_secs(5), |p| {
            p.argv[0] = "/no/such/ssh".into();
        });
        assert!(!r.ok);
        let e = r.error.unwrap();
        assert!(e.contains("not found") && !e.contains(REQ), "{e}");
    }

    #[test]
    fn timeouts_kill_the_child() {
        let (dir, _) = make_shims();
        write_exec(&dir.join("slow"), "#!/bin/sh\nsleep 30\n");
        let plan = Spawn {
            argv: vec![dir.join("slow").to_string_lossy().into_owned()],
            env: vec![],
            cwd: None,
            stdin_script: true,
        };
        let t = Instant::now();
        let out = run_plan(&plan, b"", Duration::from_millis(300)).unwrap();
        assert!(out.timed_out && t.elapsed() < Duration::from_secs(10));
    }
}

#[test]
fn probe_parsing_and_base64() {
    let r = parse_probe(
        "Welcome!\nPADDOCK_PROBE {\"php\":\"8.1.2\",\"files\":{\"wp-load.php\":true},\"eval\":42}\n",
        false,
    )
    .unwrap();
    assert_eq!(r.framework.as_deref(), Some("wordpress"));
    assert_eq!(r.dir_exists, None);
    assert!(parse_probe("nothing", true).is_err());
    assert_eq!(base64_lite::encode(b"ab"), "YWI=");
    assert_eq!(base64_lite::encode(b""), "");
    assert_eq!(base64_lite::encode(b"abc"), "YWJj");
    assert_eq!(
        base64_lite::encode(PROBE_REQUEST_JSON.as_bytes()),
        "eyJ2IjoxLCJjb2RlIjoicmV0dXJuIDYqNzsifQ=="
    );
}

// ---------------------------------------------------------------- secrets

#[test]
fn secret_stores() {
    let m = MemorySecretStore::default();
    assert_eq!(m.get(FORGE_KEY).unwrap(), None);
    m.set(FORGE_KEY, "tok.en-123456").unwrap();
    assert_eq!(m.get(FORGE_KEY).unwrap().as_deref(), Some("tok.en-123456"));
    m.delete(FORGE_KEY).unwrap();
    assert_eq!(m.get(FORGE_KEY).unwrap(), None);

    let f = FileSecretStore {
        dir: tmp("secrets"),
    };
    assert_eq!(f.get(FORGE_KEY).unwrap(), None);
    f.set(FORGE_KEY, "tok.en-123456").unwrap();
    assert_eq!(f.get(FORGE_KEY).unwrap().as_deref(), Some("tok.en-123456"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(f.dir.join(FORGE_KEY))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    f.delete(FORGE_KEY).unwrap();
    f.delete(FORGE_KEY).unwrap();
    assert!(f.set("../escape", "tok.en-123456").is_err());
    assert!(check_token("has space 12345").is_err());
    assert!(check_token("x\ny12345678").is_err());
    assert!(check_token("short").is_err());
    assert!(check_token("eyJhbGciOi.JSUzI1NiJ9-_x").is_ok());
}

// ------------------------------------------------------------------ forge

mod forge {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::Arc;

    const TOKEN: &str = "tok-ABC.def_123456";

    type Seen = Arc<Mutex<Vec<(String, String)>>>;

    fn serve() -> (String, Seen) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let seen: Seen = Arc::default();
        let s2 = seen.clone();
        std::thread::spawn(move || {
            for stream in l.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut r = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                r.read_line(&mut first).unwrap();
                let mut auth = String::new();
                loop {
                    let mut h = String::new();
                    r.read_line(&mut h).unwrap();
                    if h.trim().is_empty() {
                        break;
                    }
                    if h.to_lowercase().starts_with("authorization:") {
                        auth = h.trim().to_string();
                    }
                }
                let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
                s2.lock().unwrap().push((path.clone(), auth.clone()));
                let (code, body) = if auth != format!("Authorization: Bearer {TOKEN}") {
                    ("401 Unauthorized", "{}".to_string())
                } else {
                    match path.as_str() {
                        "/servers" => ("200 OK", r#"{"servers":[
                            {"id":1,"name":"web","ip_address":"203.0.113.5","ssh_port":22,"type":"app"},
                            {"id":2,"name":"db","ip_address":"203.0.113.6","type":"database"},
                            {"id":3,"name":"odd","ip_address":"203.0.113.7","ssh_port":2200,"type":"app"}]}"#.to_string()),
                        "/servers/1/sites" => ("200 OK", r#"{"sites":[
                            {"id":10,"name":"example.com","username":"forge"},
                            {"id":11,"name":"iso.example.com","username":"iso","zero_downtime_deployments":true},
                            {"id":12,"name":"default"},
                            {"id":13,"name":"bad domain;rm","username":"forge"}]}"#.to_string()),
                        "/servers/3/sites" => ("200 OK", r#"{"sites":[{"id":30,"name":"x.io"}]}"#.to_string()),
                        _ => ("404 Not Found", "{}".to_string()),
                    }
                };
                let resp = format!(
                    "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        (base, seen)
    }

    #[test]
    fn fetch_maps_sites_to_ssh_connections() {
        let (base, seen) = serve();
        let found = forge_fetch(&base, TOKEN).unwrap();
        let ids: Vec<_> = found.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["forge-1-10", "forge-1-11", "forge-3-30"]);
        let a = &found[0];
        assert_eq!(a.kind, Kind::Ssh);
        assert_eq!(a.host.as_deref(), Some("203.0.113.5"));
        assert_eq!(a.user.as_deref(), Some("forge"));
        assert_eq!(a.path.as_deref(), Some("/home/forge/example.com"));
        assert_eq!(a.port, None);
        assert_eq!(found[1].user.as_deref(), Some("iso"));
        assert_eq!(
            found[1].path.as_deref(),
            Some("/home/iso/iso.example.com/current")
        );
        assert_eq!(found[2].port, Some(2200));
        assert_eq!(found[2].user.as_deref(), Some("forge"));
        let seen = seen.lock().unwrap();
        assert!(seen
            .iter()
            .all(|(_, a)| a == &format!("Authorization: Bearer {TOKEN}")));
        assert!(!seen.iter().any(|(p, _)| p.contains("/servers/2/")));
    }

    #[test]
    fn bad_token_error_never_contains_the_token() {
        let (base, _) = serve();
        let e = forge_fetch(&base, "wrong-token-123456")
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("401") && !e.contains("wrong-token-123456"),
            "{e}"
        );
    }

    #[test]
    fn rejects_non_https_remote_base() {
        let e = forge_get("http://example.com/api", "/servers", TOKEN)
            .unwrap_err()
            .to_string();
        assert!(e.contains("https"));
    }

    #[test]
    fn import_plan_dedups_and_preserves_user_fields() {
        let (base, _) = serve();
        let found = forge_fetch(&base, TOKEN).unwrap();
        let mut existing = found[0].clone();
        existing.identity = Some("/k/id".into());
        existing.php = Some("php8.3".into());
        let mut changed = found[1].clone();
        changed.host = Some("198.51.100.9".into());
        let mut dup = found.clone();
        dup.push(found[0].clone());
        let plan = plan_import(dup, &[existing, changed]);
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0].action, ImportAction::Unchanged);
        assert_eq!(plan[0].connection.identity.as_deref(), Some("/k/id"));
        assert_eq!(plan[1].action, ImportAction::Update);
        assert_eq!(plan[2].action, ImportAction::New);
        let dir = tmp("imp");
        let store = ConnStore::at(dir.join("c.toml"));
        store
            .upsert_all(plan.into_iter().map(|i| i.connection).collect())
            .unwrap();
        store.upsert_all(vec![found[0].clone()]).unwrap();
        assert_eq!(store.list().unwrap().len(), 3);
    }

    #[test]
    fn api_base_env_override() {
        std::env::set_var("PADDOCK_FORGE_API", "http://127.0.0.1:9/x");
        assert_eq!(forge_api_base(), "http://127.0.0.1:9/x");
        std::env::remove_var("PADDOCK_FORGE_API");
        assert_eq!(forge_api_base(), DEFAULT_FORGE_API);
    }
}

#[test]
fn a_killed_docker_run_is_reaped_inside_the_container() {
    let docker = Docker {
        engine: Engine::Docker,
        container: "web".into(),
        dir: Some("/app".into()),
        php: "php".into(),
        env_names: vec![],
    };
    let plan = docker.spawn_plan("QUJD", &[]).unwrap();
    let kill = reap(&plan.argv).unwrap();
    assert_eq!(kill[..6], ["docker", "exec", "-i", "-w", "/app", "-e"]);
    let marker = kill.last().unwrap();
    assert!(marker.starts_with("PADDOCK_TINKER_RUN=") && plan.argv.contains(marker));
    // The killer carries the marker only as an argument, never in its env.
    assert!(!kill.windows(2).any(|w| w[0] == "-e" && &w[1] == marker));
    assert!(kill.contains(&"web".to_string()));
    assert!(reap(&["php".to_string()]).is_none());
}

#[test]
fn a_killed_ssh_run_is_reaped_on_the_host() {
    let c = ssh_conn();
    let plan = c.transport(None).unwrap().spawn_plan(REQ, &args()).unwrap();
    let kill = reap(&plan.argv).unwrap();
    // Same client options and host, only the command differs.
    assert_eq!(kill[..kill.len() - 1], plan.argv[..plan.argv.len() - 1]);
    let (_, nonce) = plan
        .argv
        .last()
        .unwrap()
        .rsplit_once("paddock-run-")
        .unwrap();
    let command = kill.last().unwrap();
    assert!(command.contains(&format!("paddock-run-{}[", &nonce[..31])));
    assert!(!command.contains(nonce), "it would kill itself");
}

fn container_conn(kind: Kind, engine: Option<Engine>) -> Connection {
    Connection {
        id: "c".into(),
        label: "c".into(),
        kind,
        engine,
        container: (kind == Kind::Docker).then(|| "web-1".into()),
        path: Some("/app".into()),
        ..Default::default()
    }
}

#[test]
fn podman_runs_exec_and_compose_exec_and_reaps_with_the_same_engine() {
    let podman = Some(Engine::Podman);
    for (kind, head) in [
        (Kind::Docker, &["podman", "exec", "-i"][..]),
        (Kind::Sail, &["podman", "compose", "exec", "-T"][..]),
    ] {
        let t = container_conn(kind, podman).transport(None).unwrap();
        let plans = [
            t.spawn_plan(REQ, &args()).unwrap(),
            t.program(&[], &strs(&["python3", "-"])).unwrap(),
        ];
        // Apart from argv[0] the command is the Docker one.
        let docker = container_conn(kind, None).transport(None).unwrap();
        let docker = docker.spawn_plan(REQ, &args()).unwrap();
        assert_eq!(docker.argv[0], "docker");
        assert_eq!(
            unmarked(docker.argv)[1..],
            unmarked(plans[0].argv.clone())[1..]
        );
        for plan in plans {
            assert_eq!(&plan.argv[..head.len()], head);
            let kill = reap(&plan.argv).unwrap();
            assert_eq!(&kill[..head.len()], head);
            assert!(kill.last().unwrap().starts_with("PADDOCK_TINKER_RUN="));
        }
    }
}

#[test]
fn the_engine_is_exactly_docker_or_podman() {
    let t = container_conn(Kind::Docker, Some(Engine::Podman))
        .transport(None)
        .unwrap();
    let plan = t.spawn_plan(REQ, &[]).unwrap();
    for other in ["docker2", "podman-remote", "nerdctl", "/bin/docker", "sh"] {
        let mut argv = plan.argv.clone();
        argv[0] = other.into();
        assert!(reap(&argv).is_none(), "{other}");
    }
    let toml = |engine: &str| {
        format!("id = \"c\"\nlabel = \"c\"\nkind = \"docker\"\ncontainer = \"web\"\n{engine}")
    };
    for bad in ["nerdctl", "podman; id", "Podman", ""] {
        let text = toml(&format!("engine = \"{bad}\""));
        assert!(toml::from_str::<Connection>(&text).is_err(), "{bad:?}");
    }
    // A file written before `engine` existed still means docker.
    let old: Connection = toml::from_str(&toml("")).unwrap();
    assert_eq!(old.engine, None);
    let plan = old.transport(None).unwrap().spawn_plan(REQ, &[]).unwrap();
    assert_eq!(plan.argv[0], "docker");
    let mut ssh = ssh_conn();
    ssh.engine = Some(Engine::Podman);
    assert!(ssh.validate().is_err());
}
