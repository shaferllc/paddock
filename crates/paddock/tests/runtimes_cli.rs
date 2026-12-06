//! `paddock runtime ...` and the terminal shims against a scratch HOME with
//! fake installed runtimes (small shell scripts that print who they are). No
//! network, no daemon, nothing outside the sandbox. The headline check: two
//! sites pinned to different versions of the same language resolve their own
//! toolchains, at the same time.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

struct Sandbox {
    root: PathBuf,
    home: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Sandbox {
        let root = std::env::temp_dir().join(format!("pdk-rt-cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home/.paddock")).unwrap();
        let root = root.canonicalize().unwrap();
        Sandbox {
            home: root.join("home"),
            root,
        }
    }

    /// A fake install whose tool prints `<lang> <version>` and the variables
    /// that matter for that language.
    fn install(&self, lang: &str, version: &str, tool: &str, show: &str) {
        let bin = self
            .home
            .join(".paddock/runtimes")
            .join(lang)
            .join(version)
            .join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        // Rust is probed by `rustc`; every other language by its main tool.
        let tools = if lang == "rust" {
            vec![tool, "rustc"]
        } else {
            vec![tool]
        };
        for t in tools {
            let p = bin.join(t);
            std::fs::write(&p, format!("#!/bin/sh\necho \"{lang} {version} {show}\"\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn site(&self, name: &str) -> PathBuf {
        let p = self.root.join("sites").join(name);
        std::fs::create_dir_all(&p).unwrap();
        let cfg = self.home.join(".paddock/config.toml");
        let mut text = std::fs::read_to_string(&cfg).unwrap_or_default();
        text.push_str(&format!(
            "[links.{name}]\npath = {:?}\n",
            p.to_str().unwrap()
        ));
        std::fs::write(&cfg, text).unwrap();
        p
    }

    fn base(&self, program: impl AsRef<std::ffi::OsStr>, cwd: &Path) -> Command {
        let mut c = Command::new(program);
        c.current_dir(cwd)
            .env_clear()
            .env("HOME", &self.home)
            .env("TMPDIR", &self.root)
            .env("PADDOCK_NO_UPDATE_CHECK", "1")
            // A leftover export that must not reach a managed Rust.
            .env("RUSTUP_TOOLCHAIN", "nightly-leftover")
            .env(
                "PATH",
                std::env::join_paths([
                    self.home.join(".paddock/bin").as_path(),
                    Path::new("/usr/bin"),
                    Path::new("/bin"),
                ])
                .unwrap(),
            );
        c
    }

    fn paddock(&self, cwd: &Path, args: &[&str]) -> Output {
        self.base(env!("CARGO_BIN_EXE_paddock"), cwd)
            .args(["--config-dir", self.home.to_str().unwrap()])
            .args(args)
            .output()
            .unwrap()
    }

    fn shim_cmd(&self, tool: &str, cwd: &Path) -> Command {
        self.base(self.home.join(".paddock/bin").join(tool), cwd)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}
fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).trim().to_string()
}
fn json(o: &Output) -> serde_json::Value {
    assert!(o.status.success(), "{}", err(o));
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", out(o)))
}

/// Two sites, each pinned to a different version of five languages.
fn two_sites(sb: &Sandbox) -> (PathBuf, PathBuf) {
    for (lang, tool, show, versions) in [
        (
            "go",
            "go",
            "GOROOT=$GOROOT TC=$GOTOOLCHAIN",
            ["1.21.9", "1.23.4"],
        ),
        (
            "node",
            "node",
            "PATHHEAD=${PATH%%:*}",
            ["18.20.4", "22.11.0"],
        ),
        (
            "ruby",
            "ruby",
            "GEM_HOME=$GEM_HOME GEM_PATH=${GEM_PATH:-unset}",
            ["3.2.4", "3.3.0"],
        ),
        (
            "python",
            "python3",
            "PATHHEAD=${PATH%%:*}",
            ["3.11.9", "3.12.7"],
        ),
        (
            "rust",
            "cargo",
            "RUSTUP_TOOLCHAIN=${RUSTUP_TOOLCHAIN:-unset}",
            ["1.80.0", "1.82.0"],
        ),
        ("java", "java", "JAVA_HOME=$JAVA_HOME", ["17.0.9", "21.0.5"]),
    ] {
        for v in versions {
            sb.install(lang, v, tool, show);
        }
    }
    let a = sb.site("site-a");
    let b = sb.site("site-b");
    std::fs::write(a.join("go.mod"), "module a\ngo 1.21\ntoolchain go1.21.9\n").unwrap();
    std::fs::write(a.join(".nvmrc"), "18\n").unwrap();
    std::fs::write(a.join(".ruby-version"), "3.2.4\n").unwrap();
    std::fs::write(a.join(".python-version"), "3.11\n").unwrap();
    std::fs::write(
        a.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.80.0\"\n",
    )
    .unwrap();
    std::fs::write(a.join(".java-version"), "17\n").unwrap();
    std::fs::write(b.join("go.mod"), "module b\ngo 1.23\ntoolchain go1.23.4\n").unwrap();
    std::fs::write(b.join(".nvmrc"), "22\n").unwrap();
    std::fs::write(b.join(".ruby-version"), "3.3.0\n").unwrap();
    std::fs::write(b.join(".python-version"), "3.12\n").unwrap();
    std::fs::write(
        b.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.82.0\"\n",
    )
    .unwrap();
    std::fs::write(b.join(".java-version"), "21\n").unwrap();
    let o = sb.paddock(&sb.root, &["shims", "sync"]);
    assert!(o.status.success(), "{}", err(&o));
    (a, b)
}

#[test]
fn two_sites_get_different_toolchains_in_the_same_moment() {
    let sb = Sandbox::new("two");
    let (a, b) = two_sites(&sb);
    for (tool, want_a, want_b) in [
        ("go", "go 1.21.9 GOROOT=", "go 1.23.4 GOROOT="),
        ("node", "node 18.20.4", "node 22.11.0"),
        ("ruby", "ruby 3.2.4", "ruby 3.3.0"),
        ("python3", "python 3.11.9", "python 3.12.7"),
        ("cargo", "rust 1.80.0", "rust 1.82.0"),
        ("java", "java 17.0.9", "java 21.0.5"),
    ] {
        // Start both before waiting for either: they overlap.
        let ca = sb
            .shim_cmd(tool, &a)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let cb = sb
            .shim_cmd(tool, &b)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (oa, ob) = (
            ca.wait_with_output().unwrap(),
            cb.wait_with_output().unwrap(),
        );
        let (sa, sbb) = (out(&oa), out(&ob));
        assert!(
            sa.starts_with(want_a),
            "{tool} in site-a: {sa} / {}",
            err(&oa)
        );
        assert!(
            sbb.starts_with(want_b),
            "{tool} in site-b: {sbb} / {}",
            err(&ob)
        );
    }
    // The variables follow the version.
    let go_a = out(&sb.shim_cmd("go", &a).output().unwrap());
    assert!(
        go_a.contains("go/1.21.9") && go_a.contains("TC=local"),
        "{go_a}"
    );
    let ruby_b = out(&sb.shim_cmd("ruby", &b).output().unwrap());
    assert!(
        ruby_b.contains("ruby/3.3.0") && ruby_b.contains("GEM_PATH=unset"),
        "{ruby_b}"
    );
    let rust = out(&sb.shim_cmd("cargo", &a).output().unwrap());
    assert!(
        rust.contains("RUSTUP_TOOLCHAIN=unset"),
        "a stale RUSTUP_TOOLCHAIN is dropped: {rust}"
    );
    let java = out(&sb.shim_cmd("java", &b).output().unwrap());
    assert!(java.contains("java/21.0.5"), "{java}");
    let node_a = out(&sb.shim_cmd("node", &a).output().unwrap());
    assert!(
        node_a.contains("node/18.20.4/bin"),
        "its bin leads PATH: {node_a}"
    );
}

#[test]
fn which_reports_each_sites_versions_and_why() {
    let sb = Sandbox::new("which");
    let (a, b) = two_sites(&sb);
    let ja = json(&sb.paddock(
        &sb.root,
        &["--json", "runtime", "which", "--site", "site-a"],
    ));
    let jb = json(&sb.paddock(
        &sb.root,
        &["--json", "runtime", "which", "--site", "site-b"],
    ));
    assert_eq!(ja["site"], "site-a");
    let pick = |j: &serde_json::Value, lang: &str| {
        j["langs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["lang"] == lang)
            .unwrap()
            .clone()
    };
    for (lang, va, vb, file) in [
        ("go", "1.21.9", "1.23.4", "go.mod"),
        ("node", "18.20.4", "22.11.0", ".nvmrc"),
        ("python", "3.11.9", "3.12.7", ".python-version"),
        ("ruby", "3.2.4", "3.3.0", ".ruby-version"),
        ("java", "17.0.9", "21.0.5", ".java-version"),
        ("rust", "1.80.0", "1.82.0", "rust-toolchain.toml"),
    ] {
        let (ra, rb) = (pick(&ja, lang), pick(&jb, lang));
        assert_eq!(
            (
                ra["version"].as_str(),
                ra["why"].as_str(),
                ra["file"].as_str()
            ),
            (Some(va), Some("pin"), Some(file)),
            "{lang} a"
        );
        assert_eq!(rb["version"].as_str(), Some(vb), "{lang} b");
        assert_eq!(ra["installed"].as_array().unwrap().len(), 2);
    }
    // Languages the site does not use are not listed.
    assert!(ja["langs"]
        .as_array()
        .unwrap()
        .iter()
        .all(|l| l["lang"] != "deno" && l["lang"] != "bun"));
    // By path, and in text.
    let t = sb.paddock(&a, &["runtime", "which", "go"]);
    assert!(
        out(&t).contains("Go 1.21.9") && out(&t).contains("go.mod says 1.21.9"),
        "{}",
        out(&t)
    );
    let t = sb.paddock(&b, &["runtime", "which", "go"]);
    assert!(out(&t).contains("Go 1.23.4"), "{}", out(&t));
}

#[test]
fn use_default_remove_and_list_round_trip() {
    let sb = Sandbox::new("verbs");
    let (a, _b) = two_sites(&sb);
    // `use` pins an installed version for the site, in the language's own file.
    let o = sb.paddock(
        &sb.root,
        &[
            "--json", "runtime", "use", "python", "3.12", "--site", "site-a",
        ],
    );
    let j = json(&o);
    assert_eq!(j["version"], "3.12.7");
    assert_eq!(
        std::fs::read_to_string(a.join(".python-version"))
            .unwrap()
            .trim(),
        "3.12.7"
    );
    let o = sb.shim_cmd("python3", &a).output().unwrap();
    assert!(out(&o).starts_with("python 3.12.7"), "{}", out(&o));
    // An uninstalled version, and hostile ones, are refused and change nothing.
    let o = sb.paddock(
        &sb.root,
        &["runtime", "use", "python", "3.9", "--site", "site-a"],
    );
    assert!(
        !o.status.success() && err(&o).contains("not installed"),
        "{}",
        err(&o)
    );
    for bad in ["../../etc", "3.12/../x", "3.12;rm", "$(x)"] {
        let o = sb.paddock(
            &sb.root,
            &["runtime", "use", "python", bad, "--site", "site-a"],
        );
        assert!(!o.status.success(), "{bad}");
    }
    assert_eq!(
        std::fs::read_to_string(a.join(".python-version"))
            .unwrap()
            .trim(),
        "3.12.7"
    );
    let o = sb.paddock(
        &sb.root,
        &["runtime", "use", "python", "3.12", "--site", "no-such-site"],
    );
    assert!(err(&o).contains("no site named"), "{}", err(&o));
    // default / remove
    let o = sb.paddock(&sb.root, &["--json", "runtime", "default", "node", "22"]);
    assert_eq!(json(&o)["default"], "22.11.0");
    let l = json(&sb.paddock(&sb.root, &["--json", "runtime", "list", "node"]));
    let node = &l[0];
    assert_eq!(node["default"], "22.11.0");
    assert_eq!(node["installed"][0]["default"], true);
    assert!(sb
        .paddock(&sb.root, &["runtime", "remove", "node", "22.11.0"])
        .status
        .success());
    let l = json(&sb.paddock(&sb.root, &["--json", "runtime", "list", "node"]));
    assert_eq!(l[0]["installed"].as_array().unwrap().len(), 1);
    assert_eq!(
        l[0]["default"], "18.20.4",
        "the default falls to what is left"
    );
    let o = sb.paddock(&sb.root, &["runtime", "default", "node", "--clear"]);
    assert!(out(&o).contains("(none)"), "{}", out(&o));
    // Unknown languages never reach the network.
    let o = sb.paddock(&sb.root, &["runtime", "install", "elixir", "1.17"]);
    assert!(
        !o.status.success() && err(&o).contains("not a managed runtime"),
        "{}",
        err(&o)
    );
    let o = sb.paddock(&sb.root, &["runtime", "install", "python", "../../x"]);
    assert!(
        !o.status.success() && err(&o).contains("not a version"),
        "{}",
        err(&o)
    );
}

#[test]
fn the_old_site_runtime_form_still_parses() {
    let sb = Sandbox::new("old");
    // No daemon is running, so this fails, but as a daemon error, not a usage error.
    let o = sb.paddock(&sb.root, &["runtime", "beacon", "fpm"]);
    let e = err(&o);
    assert!(!o.status.success());
    assert!(
        !e.contains("unrecognized") && !e.contains("Usage:") && !e.contains("usage:"),
        "{e}"
    );
    let o = sb.paddock(&sb.root, &["runtime", "beacon"]);
    assert!(!o.status.success());
    // The verbs work with no daemon at all.
    let o = sb.paddock(&sb.root, &["runtime", "list"]);
    assert!(o.status.success(), "{}", err(&o));
    assert!(
        out(&o).contains("Python") && out(&o).contains("Java") && out(&o).contains("Deno"),
        "{}",
        out(&o)
    );
}
