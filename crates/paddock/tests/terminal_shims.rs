//! End-to-end terminal shims against a scratch HOME and fake `php`/`node`
//! binaries. No daemon is involved; nothing here can reach the real
//! `~/.paddock` or the user's rc files (HOME, ZDOTDIR and XDG dirs are all
//! pointed into the sandbox).
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Sandbox {
    root: PathBuf,
    home: PathBuf,
    fakebin: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Sandbox {
        let root = std::env::temp_dir()
            .join(format!("pdk-shims-e2e-{name}-{}", std::process::id()))
            .canonicalize()
            .unwrap_or_else(|_| std::env::temp_dir().join(format!("pdk-shims-e2e-{name}")));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        let fakebin = root.join("fakebin");
        std::fs::create_dir_all(home.join(".paddock")).unwrap();
        std::fs::create_dir_all(&fakebin).unwrap();
        let root = root.canonicalize().unwrap();
        Sandbox {
            home: root.join("home"),
            fakebin: root.join("fakebin"),
            root,
        }
    }

    /// A fake php that reports `version` as its PHP_MAJOR.MINOR and otherwise
    /// echoes who it is plus its arguments.
    fn fake_php(&self, file: &str, version: &str) {
        self.script(
            file,
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"-n\" ]; then printf %s {version}; exit 0; fi\necho \"fake-php {version} $*\"\n"
            ),
        );
    }

    fn script(&self, file: &str, body: &str) {
        let p = self.fakebin.join(file);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn config(&self, toml: &str) {
        std::fs::write(self.home.join(".paddock/config.toml"), toml).unwrap();
    }

    fn shims(&self) -> PathBuf {
        self.home.join(".paddock/bin")
    }

    fn base(&self, program: impl AsRef<std::ffi::OsStr>, cwd: &Path) -> Command {
        let mut c = Command::new(program);
        c.current_dir(cwd)
            .env_clear()
            .env("HOME", &self.home)
            .env("TMPDIR", &self.root)
            .env("SHELL", "/bin/zsh")
            .env("PADDOCK_NO_UPDATE_CHECK", "1")
            // Shims first (as after `shell-init`), then the fake tools, then the system.
            .env(
                "PATH",
                std::env::join_paths([
                    self.shims().as_path(),
                    self.fakebin.as_path(),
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

    /// Run a shim by its on-PATH name, from `cwd`.
    fn shim(&self, tool: &str, cwd: &Path, args: &[&str]) -> Output {
        self.base(self.shims().join(tool), cwd)
            .args(args)
            .output()
            .unwrap()
    }

    fn sync(&self) {
        let o = self.paddock(&self.root, &["shims", "sync"]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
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

/// Versions 9.x cannot collide with a PHP installed on the machine running this.
fn standard(sb: &Sandbox) -> PathBuf {
    sb.fake_php("php", "9.9");
    sb.fake_php("php8.4", "9.1");
    sb.fake_php("php8.3", "9.2");
    let proj = sb.root.join("projects/demo");
    std::fs::create_dir_all(proj.join("app/Http")).unwrap();
    sb.config(&format!(
        "[links.demo]\npath = {:?}\nphp = \"9.1\"\n",
        proj.to_str().unwrap()
    ));
    sb.sync();
    proj
}

#[test]
fn the_shim_runs_the_php_pinned_for_the_directory() {
    let sb = Sandbox::new("pinned");
    let proj = standard(&sb);

    // In the site (and below it): the pinned 9.1.
    let o = sb.shim("php", &proj, &["-v", "x y"]);
    assert_eq!(out(&o), "fake-php 9.1 -v x y", "{}", err(&o));
    let o = sb.shim("php", &proj.join("app/Http"), &["artisan"]);
    assert_eq!(out(&o), "fake-php 9.1 artisan");

    // Elsewhere: the default php on PATH, and never the shim itself.
    let o = sb.shim("php", &sb.root, &["-v"]);
    assert_eq!(out(&o), "fake-php 9.9 -v", "{}", err(&o));
}

#[test]
fn php_version_file_applies_outside_a_registered_site_and_site_pin_wins_inside() {
    let sb = Sandbox::new("file");
    let proj = standard(&sb);
    let other = sb.root.join("other/deep");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(sb.root.join("other/.php-version"), "9.2\n").unwrap();
    let o = sb.shim("php", &other, &["-v"]);
    assert_eq!(out(&o), "fake-php 9.2 -v", "{}", err(&o));

    // A .php-version inside the pinned site loses to the site's pin.
    std::fs::write(proj.join(".php-version"), "9.2\n").unwrap();
    assert_eq!(out(&sb.shim("php", &proj, &[])), "fake-php 9.1");
}

#[test]
fn an_uninstalled_pin_warns_and_falls_back() {
    let sb = Sandbox::new("missing");
    let proj = sb.root.join("p");
    std::fs::create_dir_all(&proj).unwrap();
    sb.fake_php("php", "9.9");
    sb.config(&format!(
        "[links.p]\npath = {:?}\nphp = \"9.5\"\n",
        proj.to_str().unwrap()
    ));
    sb.sync();
    let o = sb.shim("php", &proj, &["-v"]);
    assert_eq!(out(&o), "fake-php 9.9 -v");
    assert!(
        err(&o).contains("9.5") && err(&o).contains("not installed"),
        "{}",
        err(&o)
    );
}

#[test]
fn hostile_paths_and_site_names_work() {
    let sb = Sandbox::new("hostile");
    sb.fake_php("php", "9.9");
    sb.fake_php("php8.4", "9.1");
    let proj = sb.root.join("it's a \"site\" $(touch pwned) `x`");
    std::fs::create_dir_all(&proj).unwrap();
    sb.config(&format!(
        "[links.\"it's $(x)\"]\npath = {:?}\nphp = \"9.1\"\n",
        proj.to_str().unwrap()
    ));
    sb.sync();
    let o = sb.shim("php", &proj, &["a b", "$(touch pwned)", "it's"]);
    assert_eq!(
        out(&o),
        "fake-php 9.1 a b $(touch pwned) it's",
        "{}",
        err(&o)
    );
    assert!(!proj.join("pwned").exists());
}

#[test]
fn which_explains_the_choice() {
    let sb = Sandbox::new("which");
    let proj = standard(&sb);
    let o = sb.paddock(&proj, &["which", "php", "--json"]);
    assert!(o.status.success(), "{}", err(&o));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["version"], "9.1");
    assert_eq!(v["source"], "site-pin");
    assert_eq!(v["site"], "demo");
    assert!(v["binary"].as_str().unwrap().ends_with("php8.4"));

    let o = sb.paddock(&sb.root, &["which", "php"]);
    let text = out(&o);
    assert!(text.contains("9.9") && text.contains("PATH"), "{text}");
    assert!(
        !text.contains(".paddock/bin"),
        "which must never answer with a shim: {text}"
    );

    let o = sb.paddock(&sb.root, &["which", "python3"]);
    assert!(!o.status.success());
}

#[test]
fn composer_runs_through_the_pinned_php() {
    let sb = Sandbox::new("composer");
    let proj = standard(&sb);
    sb.script("composer", "#!/usr/bin/env php\n<?php echo 'x';\n");
    let o = sb.shim("composer", &proj, &["install"]);
    // The fake php receives the composer script path, then the arguments.
    assert!(
        out(&o).starts_with("fake-php 9.1 ") && out(&o).ends_with("/composer install"),
        "{} / {}",
        out(&o),
        err(&o)
    );
}

#[test]
fn node_without_a_manager_runs_the_path_node() {
    let sb = Sandbox::new("node");
    sb.script("node", "#!/bin/sh\necho \"fake-node $*\"\n");
    sb.sync();
    std::fs::write(sb.root.join(".nvmrc"), "20\n").unwrap();
    let o = sb.shim("node", &sb.root, &["-e", "1"]);
    assert_eq!(out(&o), "fake-node -e 1", "{}", err(&o));
}

#[test]
fn a_shim_with_nothing_behind_it_fails_cleanly_instead_of_looping() {
    let sb = Sandbox::new("loop");
    sb.sync();
    // PATH = shims only: the only `php` anyone could find is the shim.
    let o = sb
        .base(sb.shims().join("php"), &sb.root)
        .env("PATH", sb.shims())
        .output()
        .unwrap();
    assert!(!err(&o).contains("calling itself"), "{}", err(&o));
}

#[test]
fn shell_init_prints_a_snippet_and_install_is_previewed_idempotent_and_sandboxed() {
    let sb = Sandbox::new("install");
    let rc = sb.home.join(".zshrc");
    std::fs::write(&rc, "export KEEP=1\n").unwrap();

    let o = sb.paddock(&sb.root, &["shell-init", "zsh"]);
    assert!(
        out(&o).contains(&format!("'{}'", sb.shims().display())),
        "{}",
        out(&o)
    );
    assert_eq!(
        std::fs::read_to_string(&rc).unwrap(),
        "export KEEP=1\n",
        "printing never edits"
    );

    let o = sb.paddock(&sb.root, &["shell-init", "zsh", "--install", "--dry-run"]);
    assert!(
        out(&o).contains("+ # >>> paddock shell-init >>>"),
        "{}",
        out(&o)
    );
    assert_eq!(std::fs::read_to_string(&rc).unwrap(), "export KEEP=1\n");

    let o = sb.paddock(&sb.root, &["shell-init", "zsh", "--install"]);
    assert!(o.status.success(), "{}", err(&o));
    let once = std::fs::read_to_string(&rc).unwrap();
    assert!(once.starts_with("export KEEP=1\n") && once.contains("paddock shell-init"));
    sb.paddock(&sb.root, &["shell-init", "zsh", "--install"]);
    assert_eq!(
        std::fs::read_to_string(&rc).unwrap(),
        once,
        "second install changes nothing"
    );
    assert!(sb.shims().join("php").exists());

    let o = sb.paddock(&sb.root, &["shell-init", "zsh", "--uninstall"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(std::fs::read_to_string(&rc).unwrap(), "export KEEP=1\n");
}
