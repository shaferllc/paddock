use std::cell::RefCell;
use std::path::Path;
use std::process::Command;

use super::*;

/// An engine that keeps the "box" in a folder, and lets a test play the hostile agent.
#[derive(Default)]
struct Fake {
    calls: RefCell<Vec<&'static str>>,
    /// The tar `export` hands back.
    export: RefCell<Vec<u8>>,
    /// What was staged for the box: path -> contents.
    staged: RefCell<std::collections::BTreeMap<String, String>>,
    fail_up: bool,
}

impl Backend for Fake {
    fn name(&self) -> &'static str {
        "fake"
    }
    fn supports(&self, _: Net) -> Result<()> {
        Ok(())
    }
    fn up(&self, _: &Meta, dir: &Path, _: Option<&(String, u16)>) -> Result<u16> {
        self.calls.borrow_mut().push("up");
        if self.fail_up {
            bail!("boom");
        }
        fn walk(base: &Path, d: &Path, out: &mut std::collections::BTreeMap<String, String>) {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if e.file_type().unwrap().is_dir() {
                    walk(base, &p, out);
                } else {
                    out.insert(
                        p.strip_prefix(base).unwrap().to_string_lossy().into_owned(),
                        std::fs::read_to_string(&p).unwrap_or_default(),
                    );
                }
            }
        }
        let stage = dir.join("stage");
        walk(&stage, &stage, &mut self.staged.borrow_mut());
        Ok(40000)
    }
    fn start(&self, _: &Meta) -> Result<u16> {
        Ok(40001)
    }
    fn stop(&self, _: &Meta) -> Result<()> {
        Ok(())
    }
    fn remove(&self, _: &Meta) -> Result<()> {
        self.calls.borrow_mut().push("remove");
        Ok(())
    }
    fn running(&self, _: &Meta) -> bool {
        true
    }
    fn exec_argv(&self, _: &Meta, cmd: &[String], _: &[String], _: bool) -> Vec<String> {
        cmd.to_vec()
    }
    fn export(&self, _: &Meta, dest: &Path) -> Result<()> {
        std::fs::write(dest, self.export.borrow().as_slice())?;
        Ok(())
    }
    fn logs(&self, _: &Meta, _: bool, _: usize) -> Result<String> {
        Ok(String::new())
    }
    fn db_load(&self, _: &Meta, _: &Path) -> Result<()> {
        Ok(())
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t.invalid",
            "-c",
            "init.defaultBranch=main",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn meta(root: &Path, scope: &str) -> Meta {
    Meta {
        name: "shop--fix".into(),
        scope: scope.into(),
        root: root.into(),
        backend: "docker".into(),
        net: Net::Allow,
        allow: DEFAULT_ALLOW.iter().map(|s| s.to_string()).collect(),
        model_port: None,
        runtime: "php".into(),
        version: "8.4".into(),
        serve: None,
        db: None,
        capture: Some("box-1".into()),
        agents: vec![],
        cpus: "2".into(),
        memory: "2g".into(),
        created: 0,
        port: None,
        grants: vec![],
        api_touched: false,
        creator: None,
        expires: None,
        empty: false,
    }
}

/// `(path, kind, content or link target)`
fn tar_of(entries: &[(&str, tar::EntryType, &str)]) -> Vec<u8> {
    let mut b = tar::Builder::new(Vec::new());
    for (path, kind, data) in entries {
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(*kind);
        h.set_mode(0o644);
        // Written raw: the builder refuses the `..` a hostile tar would carry.
        h.as_old_mut().name[..path.len()].copy_from_slice(path.as_bytes());
        let body: &[u8] = if kind.is_file() {
            data.as_bytes()
        } else {
            h.as_old_mut().linkname[..data.len()].copy_from_slice(data.as_bytes());
            b""
        };
        h.set_size(body.len() as u64);
        h.set_cksum();
        b.append(&h, body).unwrap();
    }
    b.into_inner().unwrap()
}

#[test]
fn create_diff_keep_discard_against_a_hostile_box() {
    use tar::EntryType as T;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("cfg");
    let home = home.to_str().unwrap();
    let root = tmp.path().join("shop");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q"]);
    std::fs::write(root.join(".gitignore"), "ignored/\n.env\n").unwrap();
    std::fs::write(root.join("a.php"), "one\n").unwrap();
    std::fs::write(root.join("gone.php"), "bye\n").unwrap();
    std::fs::write(root.join("server.key"), "TRACKED-SECRET\n").unwrap();
    git(&root, &["add", "-A", "-f", "."]);
    git(&root, &["commit", "-qm", "init"]);
    std::fs::write(root.join("a.php"), "uncommitted\n").unwrap();
    std::fs::write(
        root.join(".env"),
        "APP_NAME=Shop\nSTRIPE_SECRET=sk_live_x\n",
    )
    .unwrap();
    let head = git(&root, &["rev-parse", "HEAD"]);

    let fake = Fake::default();
    let made = create(
        Some(home),
        &fake,
        Create {
            meta: meta(&root, "t"),
            seed: None,
            pass_env: vec![],
            url: "http://shop--fix.test".into(),
            ingest: None,
        },
    )
    .unwrap();
    let staged = fake.staged.borrow().clone();
    assert_eq!(staged["a.php"], "uncommitted\n");
    assert!(!staged.contains_key("server.key"));
    assert_eq!(made.withheld_files, ["server.key"]);
    assert!(staged[".env"].contains("APP_NAME=Shop"));
    assert!(!staged[".env"].contains("sk_live_x"));
    assert_eq!(made.blanked_keys, ["STRIPE_SECRET"]);
    assert!(staged.values().all(|v| !v.contains("TRACKED-SECRET")));

    *fake.export.borrow_mut() = tar_of(&[
        ("work/a.php", T::Regular, "agent\n"),
        ("work/new.php", T::Regular, "new\n"),
        ("work/.gitignore", T::Regular, "ignored/\n.env\n"),
        ("work/ignored/junk", T::Regular, "junk\n"),
        ("work/node_modules/x/index.js", T::Regular, "dep\n"),
        ("work/.env", T::Regular, "STOLEN=1\n"),
        ("work/.git/hooks/post-checkout", T::Regular, "#!/bin/sh\n"),
        ("work/.GIT/config", T::Regular, "[core]\n"),
        ("work/../escape", T::Regular, "x"),
        ("work/sub/../../escape2", T::Regular, "x"),
        ("work/link", T::Symlink, "/etc/passwd"),
        ("work/hard", T::Link, "/etc/passwd"),
    ]);
    assert!(is_box(Some(home), "shop--fix"));
    assert!(!is_box(Some(home), "shop--other") && !is_box(Some(home), "shop"));
    let m = load(Some(home), "shop--fix").unwrap();
    let warnings = collect(Some(home), &fake, &m).unwrap();
    assert!(
        warnings.iter().any(|w| w.contains("symlink link")),
        "{warnings:?}"
    );
    let repo = dir(Some(home), "shop--fix").unwrap().join("repo.git");
    let names = code::diff(&repo, &["--name-status"]).unwrap();
    assert_eq!(names, "M\ta.php\nD\tgone.php\nA\tnew.php\n");

    code::keep(&repo, &root, "box/shop--fix").unwrap();
    assert_eq!(git(&root, &["show", "box/shop--fix:a.php"]), "agent\n");
    // A branch, nothing else: HEAD, the work tree and the secret file are untouched.
    assert_eq!(git(&root, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        std::fs::read_to_string(root.join("a.php")).unwrap(),
        "uncommitted\n"
    );
    assert_eq!(
        git(&root, &["show", "box/shop--fix:server.key"]),
        "TRACKED-SECRET\n"
    );
    assert!(code::keep(&repo, &root, "box/shop--fix").is_err());
    let e = code::keep(&repo, &root, "bad..name").unwrap_err();
    assert!(e.to_string().contains("not a valid branch name"), "{e}");

    // An export with nothing in it is a broken box, not "delete the project".
    *fake.export.borrow_mut() = tar_of(&[]);
    assert!(collect(Some(home), &fake, &m).is_err());

    discard(Some(home), &fake, &m).unwrap();
    assert!(list(Some(home)).is_empty());
}

#[test]
fn files_that_run_on_the_host_are_flagged_however_they_are_spelled() {
    for p in [
        "Makefile",
        "gnumakefile",
        "PACKAGE.JSON",
        ".MCP.json",
        ".devcontainer/devcontainer.json",
        ".VSCode/tasks.json",
        ".idea/x.xml",
        ".cursor/rules",
        "mise.toml",
        "lefthook.yml",
        ".pre-commit-config.yaml",
        ".envrc",
        "composer.lock",
        "sub/dir/.husky/pre-commit",
        "vite.config.ts",
        "tools/ünïcode \"quoted\".sh",
    ] {
        assert!(code::runs_on_host(p), "{p}");
    }
    assert!(!code::runs_on_host("app/Models/User.php"));
}

#[test]
fn quoted_names_reach_the_review_list_unquoted() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("shop");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q"]);
    std::fs::write(root.join("a"), "a").unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "init"]);
    let repo = tmp.path().join("repo.git");
    code::snapshot(&root, &repo, &tmp.path().join("stage")).unwrap();
    let tar = tar_of(&[
        ("work/a", tar::EntryType::Regular, "a"),
        ("work/h\u{e9}.sh", tar::EntryType::Regular, "x"),
    ]);
    code::import(&repo, tar.as_slice(), "work").unwrap();
    let files = code::changed_files(&repo).unwrap();
    assert_eq!(files, ["h\u{e9}.sh"]);
    assert!(code::runs_on_host(&files[0]));
}

#[test]
fn oversized_pax_and_sparse_entries_never_get_in() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("shop");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-qm", "init", "--allow-empty"]);
    let repo = tmp.path().join("repo.git");
    code::snapshot(&root, &repo, &tmp.path().join("stage")).unwrap();

    let big = vec![b'x'; (20 << 20) + 1];
    let mut b = tar::Builder::new(Vec::new());
    // The header claims 1 byte; the PAX record says what is really there.
    let size = big.len().to_string();
    b.append_pax_extensions([("size", size.as_bytes())])
        .unwrap();
    let mut h = tar::Header::new_ustar();
    h.set_path("work/big").unwrap();
    h.set_mode(0o644);
    h.set_size(1);
    h.set_cksum();
    b.append(&h, big.as_slice()).unwrap();
    let mut s = tar::Header::new_gnu();
    s.set_path("work/sparse").unwrap();
    s.set_entry_type(tar::EntryType::Continuous);
    s.set_mode(0o644);
    s.set_size(0);
    s.set_cksum();
    b.append(&s, &b""[..]).unwrap();
    let mut ok = tar::Header::new_gnu();
    ok.set_path("work/ok").unwrap();
    ok.set_mode(0o644);
    ok.set_size(2);
    ok.set_cksum();
    b.append(&ok, &b"ok"[..]).unwrap();

    let warnings = code::import(&repo, b.into_inner().unwrap().as_slice(), "work").unwrap();
    assert!(
        warnings.iter().any(|w| w.contains("skipped big")),
        "{warnings:?}"
    );
    assert!(
        warnings.iter().any(|w| w.contains("sparse")),
        "{warnings:?}"
    );
    assert_eq!(code::changed_files(&repo).unwrap(), ["ok"]);
}

#[test]
fn dependencies_are_copied_without_secrets_repositories_or_links() {
    let tmp = tempfile::tempdir().unwrap();
    let (src, dest) = (tmp.path().join("vendor"), tmp.path().join("out"));
    for f in [
        "a/code.php",
        "a/auth.json",
        "a/.env",
        "a/id_rsa",
        "a/.git/config",
        "a/x.key",
    ] {
        let p = src.join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "x").unwrap();
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink("/etc", src.join("a/link")).unwrap();
    code::copy_dependencies(&src, &dest).unwrap();
    let left: Vec<_> = std::fs::read_dir(dest.join("a"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["code.php"]);
}

#[test]
fn api_callers_are_refused_boxes_with_more_than_they_could_ask_for() {
    let plain = meta(Path::new("/x"), "t");
    assert!(check_api_caller(&plain).is_ok());
    let with = |change: fn(&mut Meta)| {
        let mut m = meta(Path::new("/x"), "t");
        change(&mut m);
        check_api_caller(&m).is_err()
    };
    assert!(with(|m| m.net = Net::Open));
    assert!(with(|m| m.model_port = Some(11434)));
    assert!(with(|m| m.allow.push("internal.example.com".into())));
    assert!(with(|m| m.grants.push(".env STRIPE_SECRET".into())));
    assert!(with(|m| m.db = Some(Db {
        engine: "sqlite".into(),
        file: None,
        version: None,
        redacted: false,
    })));
    assert!(!with(|m| m.net = Net::Off));
}

#[test]
fn the_api_and_the_users_secrets_never_share_a_box() {
    let tmp = tempfile::tempdir().unwrap();
    let home = Some(tmp.path().to_str().unwrap());
    let human = |secrets| Use::Terminal {
        what: "used from a terminal".into(),
        secrets,
    };
    let fresh = || save(home, &meta(Path::new("/x"), "t")).unwrap();

    // API first: the user can look around, but no secret goes in.
    fresh();
    assert!(claim(home, "shop--fix", Use::Api).unwrap().api_touched);
    let e = claim(home, "shop--fix", human(true))
        .unwrap_err()
        .to_string();
    assert!(e.contains("fresh box"), "{e}");
    assert!(claim(home, "shop--fix", human(false)).is_ok());

    // User first, even without --pass: the API is out.
    fresh();
    claim(home, "shop--fix", human(false)).unwrap();
    assert!(claim(home, "shop--fix", Use::Api).is_err());
}

#[test]
fn a_failed_start_leaves_nothing_behind() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("cfg");
    let home = home.to_str().unwrap();
    let root = tmp.path().join("shop");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-qm", "init", "--allow-empty"]);
    let fake = Fake {
        fail_up: true,
        ..Fake::default()
    };
    let req = Create {
        meta: meta(&root, "t"),
        seed: None,
        pass_env: vec![],
        url: String::new(),
        ingest: None,
    };
    assert!(create(Some(home), &fake, req).is_err());
    assert_eq!(*fake.calls.borrow(), ["up", "remove"]);
    assert!(!dir(Some(home), "shop--fix").unwrap().exists());
}

#[test]
fn env_is_deny_by_default() {
    let text = "# secret comment pw\nAPP_ENV=local\nAPI_KEY=abc\nexport TOKEN='t'\n\
                PEM=\"-----BEGIN\nMIIEsecret==\n-----END\"\nPASSED=ok\nDB_HOST=10.0.0.1\n";
    let set = [("DB_HOST".to_string(), "db".to_string())];
    let (out, blanked) = scrub_env(text, &["PASSED".to_string()], &set);
    assert_eq!(
        out,
        "APP_ENV=local\nAPI_KEY=\nTOKEN=\nPEM=\nPASSED=ok\nDB_HOST=db\n"
    );
    assert_eq!(blanked, ["API_KEY", "TOKEN", "PEM"]);
}

#[test]
fn names_hosts_paths_and_ports() {
    assert_eq!(box_name("My_Shop", "Fix #12").unwrap(), "my-shop--fix-12");
    assert!(box_name(&"a".repeat(40), &"b".repeat(40)).is_err());
    for bad in ["shop", "../x--y", "a--b/..", "-a--b"] {
        assert!(!valid_name(bad), "{bad}");
    }
    assert!(valid_host("api.anthropic.com") && valid_host(".example.com"));
    for bad in [
        "localhost",
        "127.0.0.1",
        "169.254.169.254",
        "2130706433",
        "a b.com",
        "A.com",
    ] {
        assert!(!valid_host(bad), "{bad}");
    }
    for bad in [
        "",
        "/etc/x",
        "a/../b",
        ".git/config",
        "a/.Git/x",
        "a/.g\u{200c}it/x",
        "git~1/x",
    ] {
        assert!(!code::safe_path(bad), "{bad:?}");
    }
    assert!(code::safe_path(".github/workflows/ci.yml"));
    for port in [22, 80, 5432, 9912, 9915, 3128] {
        assert!(check_model_port(port).is_err(), "{port}");
    }
    assert!(check_model_port(11434).is_ok());
}

#[test]
fn the_box_is_run_without_mounts_capabilities_or_secrets() {
    let docker = Docker {
        engine: crate::containers::Engine::Docker,
        bin: "docker".into(),
        label: None,
    };
    let m = meta(Path::new("/tmp/x"), "abc");
    let args = docker.box_args(&m, "img", None).join(" ");
    for want in [
        "--cap-drop ALL",
        "no-new-privileges",
        "--user 1000:1000",
        "--network pbx-abc-shop--fix-int",
        "--memory 2g",
        "--pids-limit",
    ] {
        assert!(args.contains(want), "{want}");
    }
    for never in [
        "-v ",
        "--mount",
        "--privileged",
        "docker.sock",
        "--network host",
        "-p ",
    ] {
        assert!(!args.contains(never), "{never}");
    }
    let exec = docker.exec_argv(&m, &["claude".into()], &["ANTHROPIC_API_KEY".into()], false);
    assert!(exec.windows(2).any(|w| w == ["-e", "ANTHROPIC_API_KEY"]));
    let mut m = m;
    m.agents = vec!["claude".into()];
    assert!(!dockerfile(&m).unwrap().contains("KEY"));
    m.version = "8.4\nRUN evil".into();
    assert!(dockerfile(&m).is_err());
    for net in [Net::Off, Net::Allow, Net::Open] {
        assert!(Apple.supports(net).is_err());
    }
}

/// Needs Docker: `PADDOCK_BOX_LABEL=paddock-box-test cargo test -p paddock-core box_databases -- --ignored`
#[test]
#[ignore = "needs a Docker engine"]
fn box_databases_load_and_roll_back_on_a_real_engine() {
    for (engine, name) in [("postgres", "shop--pg"), ("mariadb", "shop--maria")] {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("cfg");
        let home = home.to_str().unwrap();
        let root = tmp.path().join("shop");
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q"]);
        git(&root, &["commit", "-qm", "init", "--allow-empty"]);
        let seed = tmp.path().join("seed.sql");
        std::fs::write(
            &seed,
            "CREATE TABLE t (v int);\nINSERT INTO t VALUES (7);\n",
        )
        .unwrap();
        let mut m = meta(&root, &scope(Some(home)).unwrap());
        m.name = name.into();
        m.net = Net::Off;
        m.db = Some(Db {
            engine: engine.into(),
            file: None,
            version: None,
            redacted: true,
        });
        let engine_name = std::env::var("PADDOCK_BOX_ENGINE").unwrap_or_else(|_| "docker".into());
        let be = Docker::new(engine_name.parse().unwrap());
        m.backend = engine_name;
        let req = Create {
            meta: m,
            seed: Some(seed),
            pass_env: vec![],
            url: String::new(),
            ingest: None,
        };
        let m = create(Some(home), &be, req).unwrap().meta;
        let driver = if engine == "postgres" {
            "pgsql"
        } else {
            "mysql"
        };
        let sql = |q: &str| {
            let php = format!(
                "$p=new PDO('{driver}:host=db;dbname=box','box','box');\
                 $r=$p->query('{q}'); echo $r->columnCount() ? $r->fetchColumn() : 'done';"
            );
            let argv = be.exec_argv(&m, &["php".into(), "-r".into(), php], &[], false);
            let out = Command::new(&argv[0]).args(&argv[1..]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let first = sql("select sum(v) from t");
        sql("drop table t");
        let reset = be.db_load(&m, &dir(Some(home), name).unwrap().join("seed.sql"));
        let after = sql("select sum(v) from t");
        // The database server runs what the box tells it to: on Podman its IPv6
        // must be off like the box's (see `PODMAN_SEALED`).
        let ipv6_off = Command::new(&be.bin)
            .args(["exec", &format!("{}-db", m.id()), "cat"])
            .arg("/proc/sys/net/ipv6/conf/all/disable_ipv6")
            .output()
            .unwrap();
        discard(Some(home), &be, &m).unwrap();
        if m.backend == "podman" {
            assert_eq!(ipv6_off.stdout, b"1\n", "{engine}");
        }
        reset.unwrap();
        assert_eq!((first.as_str(), after.as_str()), ("7", "7"), "{engine}");
    }
}

// ------------------------------------------------------------- agents' boxes

/// An empty box an agent may have; `expires` is a lifetime until `create`.
fn agents(name: &str, id: &str) -> Meta {
    let mut m = meta(Path::new(""), "t");
    m.name = format!("empty--{name}");
    m.runtime = "base".into();
    m.capture = None;
    m.creator = Some(format!("agent:{id}"));
    m.expires = Some(600);
    m.empty = true;
    m
}

fn make(home: &str, meta: Meta, pass_env: &[&str]) -> Result<Meta> {
    let req = Create {
        meta,
        seed: None,
        pass_env: pass_env.iter().map(|s| s.to_string()).collect(),
        url: String::new(),
        ingest: None,
    };
    create(Some(home), &Fake::default(), req).map(|c| c.meta)
}

#[test]
fn an_agents_box_cannot_be_given_anything() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().to_str().unwrap();
    type Change = fn(&mut Meta);
    let refused: &[(&str, Change)] = &[
        ("open network", |m| m.net = Net::Open),
        ("extra allowed hosts", |m| {
            m.allow.push("evil.example".into())
        }),
        ("a port on this machine", |m| m.model_port = Some(11434)),
        ("unredacted", |m| {
            m.db = Some(Db {
                engine: "sqlite".into(),
                file: None,
                version: None,
                redacted: false,
            })
        }),
        (".env", |m| m.grants.push(".env STRIPE_SECRET".into())),
        ("nothing to Paddock", |m| m.capture = Some("box-1".into())),
        ("no agents", |m| m.agents = vec!["claude".into()]),
        ("CPUs", |m| m.cpus = "16".into()),
        ("CPUs", |m| m.memory = "64g".into()),
        ("minutes", |m| m.expires = None),
        ("minutes", |m| m.expires = Some(u64::MAX / 2)),
        ("no site", |m| m.root = "/etc".into()),
        ("may not use this site", |m| m.empty = false),
    ];
    for (why, change) in refused {
        let mut m = agents("a", "one");
        change(&mut m);
        let e = make(home, m, &[]).unwrap_err().to_string();
        assert!(e.contains(why), "{why}: {e}");
    }
    let e = make(home, agents("a", "one"), &["APP_KEY"]).unwrap_err();
    assert!(e.to_string().contains(".env"), "{e}");
    assert!(list(Some(home)).is_empty(), "a refusal leaves nothing");

    let m = make(home, agents("a", "one"), &[]).unwrap();
    let life = m.expires.unwrap() - crate::snapshot::now_unix() as u64;
    assert!((590..=600).contains(&life), "{life}");
    assert!(m.api_touched);
    // So the user's credentials never follow an agent into its box.
    let secrets = Use::Terminal {
        what: "your $KEY".into(),
        secrets: true,
    };
    assert!(claim(Some(home), "empty--a", secrets).is_err());
}

#[test]
fn a_site_needs_the_users_opt_in() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("cfg");
    let home = home.to_str().unwrap();
    let root = tmp.path().join("shop");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-qm", "init", "--allow-empty"]);
    let of_site = |name: &str| {
        let mut m = agents(name, "one");
        m.name = format!("shop--{name}");
        m.empty = false;
        m.root = root.clone();
        m
    };
    assert!(make(home, of_site("a"), &[]).is_err());
    let allow = |keep| {
        let site = agent::Site {
            root: root.clone(),
            keep,
        };
        agent::set_allowed(Some(home), "shop", Some(site)).unwrap();
    };
    allow(false);
    make(home, of_site("a"), &[]).unwrap();
    let may = |a| agent::authorize(Some(home), "one", "shop--a", a).is_ok();
    assert!(may(agent::Action::Diff) && !may(agent::Action::Keep));
    allow(true);
    assert!(may(agent::Action::Keep));
    agent::set_allowed(Some(home), "shop", None).unwrap();
    assert!(!may(agent::Action::Keep));
    assert!(make(home, of_site("b"), &[]).is_err());
}

#[test]
fn an_agent_has_only_its_own_boxes_a_few_of_them_and_not_for_ever() {
    use agent::Action::*;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().to_str().unwrap();
    for n in ["a", "b", "c"] {
        make(home, agents(n, "one"), &[]).unwrap();
    }
    // The limit is across agents, not per agent.
    let e = make(home, agents("d", "two"), &[]).unwrap_err();
    assert!(e.to_string().contains("already live"), "{e}");

    let mut users = agents("mine", "x");
    users.creator = None;
    users.expires = None;
    make(home, users, &[]).unwrap();
    for action in [Exec, Diff, Stop, Discard, Keep] {
        for (id, name) in [("two", "empty--a"), ("one", "empty--mine"), ("one", "x--y")] {
            let e = agent::authorize(Some(home), id, name, action).unwrap_err();
            assert!(e.to_string().contains("you have no box"), "{e}");
        }
    }
    assert!(claim(Some(home), "empty--a", Use::Agent("two".into())).is_err());
    assert!(claim(Some(home), "empty--a", Use::Agent("one".into())).is_ok());
    // An empty box is never kept by an agent.
    assert!(agent::authorize(Some(home), "one", "empty--a", Keep).is_err());

    // The user uses it: it is theirs; the agent may only stop or delete it.
    let terminal = Use::Terminal {
        what: "commands from your terminal".into(),
        secrets: false,
    };
    claim(Some(home), "empty--b", terminal).unwrap();
    assert!(agent::authorize(Some(home), "one", "empty--b", Diff).is_err());
    assert!(agent::authorize(Some(home), "one", "empty--b", Discard).is_ok());

    let mut old = load(Some(home), "empty--c").unwrap();
    old.expires = Some(1);
    save(Some(home), &old).unwrap();
    let e = claim(Some(home), "empty--c", Use::Agent("one".into())).unwrap_err();
    assert!(e.to_string().contains("expired"), "{e}");
    // An expired box frees its slot.
    make(home, agents("d", "two"), &[]).unwrap();
}

#[test]
fn a_finished_session_gives_its_slots_back() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().to_str().unwrap();
    for n in ["a", "b", "c"] {
        let mut m = agents(n, "one");
        // So the sweep inside never reaches for a real engine.
        m.backend = "none".into();
        make(home, m, &[]).unwrap();
    }
    assert!(make(home, agents("d", "two"), &[]).is_err());
    agent::end_session(Some(home), "one");
    make(home, agents("d", "two"), &[]).unwrap();
    assert!(claim(Some(home), "empty--a", Use::Agent("one".into())).is_err());
}

#[test]
fn an_empty_box_diffs_and_is_exported_to_a_new_folder_only() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("cfg");
    let home = home.to_str().unwrap();
    let mut m = meta(Path::new(""), "t");
    m.name = "empty--try".into();
    m.empty = true;
    let be = Fake::default();
    let req = Create {
        meta: m,
        seed: None,
        pass_env: vec![],
        url: String::new(),
        ingest: None,
    };
    let m = create(Some(home), &be, req).unwrap().meta;
    // No .env, nothing of anyone's: just the ignore file.
    assert_eq!(
        be.staged.borrow().keys().collect::<Vec<_>>(),
        [".gitignore"]
    );
    let repo = dir(Some(home), &m.name).unwrap().join("repo.git");
    let ignore = be.staged.borrow()[".gitignore"].clone();
    use tar::EntryType::{Regular as F, Symlink as L};
    *be.export.borrow_mut() = tar_of(&[("work/.gitignore", F, &ignore)]);
    collect(Some(home), &be, &m).unwrap();
    assert_eq!(code::diff(&repo, &["--name-only"]).unwrap(), "");

    *be.export.borrow_mut() = tar_of(&[
        ("work/.gitignore", F, &ignore),
        ("work/main.py", F, "print(1)"),
        ("work/.gitattributes", F, "* filter=evil\n"),
        ("work/.env", F, "STOLEN=1"),
        ("work/escape", L, "/etc/passwd"),
        ("work/../up", F, "x"),
        ("work/.git/hooks/post-checkout", F, "boom"),
    ]);
    let warnings = collect(Some(home), &be, &m).unwrap().join("; ");
    assert!(warnings.contains("symlink escape"), "{warnings}");
    let dest = tmp.path().join("out");
    std::fs::create_dir(&dest).unwrap();
    std::fs::write(dest.join("main.py"), "mine").unwrap();
    assert!(code::export(&repo, &dest).is_err(), "never overwrites");
    assert_eq!(
        std::fs::read_to_string(dest.join("main.py")).unwrap(),
        "mine"
    );

    let dest = tmp.path().join("new");
    code::export(&repo, &dest).unwrap();
    assert_eq!(
        std::fs::read_to_string(dest.join("main.py")).unwrap(),
        "print(1)"
    );
    for never in [".env", "escape", ".git/hooks/post-checkout"] {
        assert!(dest.join(never).symlink_metadata().is_err(), "{never}");
    }
    assert!(!tmp.path().join("up").exists());
    assert_eq!(git(&dest, &["log", "--oneline"]).lines().count(), 2);
}

#[test]
fn every_runtime_has_an_image() {
    for r in RUNTIMES {
        let mut m = meta(Path::new(""), "t");
        m.runtime = r.to_string();
        m.version = default_version(r).into();
        assert!(dockerfile(&m).unwrap().starts_with("FROM "), "{r}");
    }
}
