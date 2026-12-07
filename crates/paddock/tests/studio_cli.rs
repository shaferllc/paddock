//! End-to-end `paddock studio` and the DATABASE_URL-only paths of `paddock db share|unshare`
//! against a scratch home. No daemon: studio and share only read config and `.env` files.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("pdk-studio-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join(".paddock")).unwrap();
    d
}

fn paddock_with(home: &Path, path_prefix: Option<&Path>, args: &[&str]) -> (String, String, bool) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_paddock"));
    cmd.args(["--config-dir", home.to_str().unwrap()])
        .args(args)
        .env("HOME", home)
        .env("PADDOCK_NO_UPDATE_CHECK", "1");
    if let Some(p) = path_prefix {
        cmd.env(
            "PATH",
            format!(
                "{}:{}",
                p.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        );
    }
    let out = cmd.output().unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.success(),
    )
}

fn paddock(home: &Path, args: &[&str]) -> (String, String, bool) {
    paddock_with(home, None, args)
}

fn site(home: &Path, name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = home.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    for (f, text) in files {
        let p = dir.join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    let cfg = home.join(".paddock/config.toml");
    let mut t = std::fs::read_to_string(&cfg).unwrap_or_default();
    t.push_str(&format!("[links.{name}]\npath = \"{}\"\n", dir.display()));
    std::fs::write(cfg, t).unwrap();
    dir
}

#[test]
fn studio_prints_the_prisma_command_with_the_site_database() {
    let home = scratch("print");
    site(
        &home,
        "demo-prisma",
        &[
            ("prisma/schema.prisma", "datasource db { provider = \"postgresql\" }"),
            (".env", "DATABASE_URL=\"postgresql://postgres:p%40ss@127.0.0.1:5433/demo_prisma?schema=public\"\n"),
        ],
    );
    let (out, err, ok) = paddock(&home, &["studio", "demo-prisma"]);
    assert!(ok, "{out}{err}");
    assert!(out.contains("# Prisma"), "{out}");
    assert!(
        out.contains("DATABASE_URL=postgresql://postgres:p%40ss@127.0.0.1:5433/demo_prisma npx prisma studio"),
        "{out}"
    );
    assert!(out.contains("--tool prisma --run"), "{out}");

    let (out, _, ok) = paddock(&home, &["--json", "studio", "demo-prisma"]);
    assert!(ok);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v[0]["tool"], "prisma");
    assert_eq!(v[0]["runnable"], true);
    assert_eq!(
        v[0]["commands"][0],
        serde_json::json!(["npx", "prisma", "studio"])
    );
}

#[test]
fn studio_run_starts_the_allow_listed_tool_with_argv_env_and_cwd() {
    let home = scratch("run");
    let dir = site(
        &home,
        "demo-drizzle",
        &[
            ("drizzle.config.ts", ""),
            (
                ".env",
                "DB_CONNECTION=pgsql\nDB_DATABASE=demo_drizzle\nDB_PORT=5434\nDB_USERNAME=app\n",
            ),
        ],
    );
    // A fake `npx` that records how it was started.
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = home.join("npx.log");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$PWD\" \"$DATABASE_URL\" \"$#\" \"$@\" > '{}'\n",
        log.display()
    );
    std::fs::write(bin.join("npx"), script).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(bin.join("npx"), std::fs::Permissions::from_mode(0o755)).unwrap();

    let (out, err, ok) = paddock_with(&home, Some(&bin), &["studio", "demo-drizzle", "--run"]);
    assert!(ok, "{out}{err}");
    let lines: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(
        std::fs::canonicalize(&lines[0]).unwrap(),
        std::fs::canonicalize(&dir).unwrap()
    );
    assert_eq!(lines[1], "postgresql://app@127.0.0.1:5434/demo_drizzle");
    assert_eq!(&lines[2..], ["2", "drizzle-kit", "studio"]);
}

#[test]
fn studio_refuses_to_run_migrations_or_guess_between_tools() {
    let home = scratch("refuse");
    site(
        &home,
        "demo-rust",
        &[
            ("Cargo.toml", "[dependencies]\nsqlx = \"0.8\"\n"),
            (".env", "DATABASE_URL=postgres://u@127.0.0.1:5432/rs\n"),
        ],
    );
    let (out, _, ok) = paddock(&home, &["studio", "demo-rust"]);
    assert!(ok);
    assert!(
        out.contains("DATABASE_URL=postgresql://u@127.0.0.1:5432/rs sqlx migrate run"),
        "{out}"
    );
    assert!(out.contains("print only"), "{out}");
    let (_, err, ok) = paddock(&home, &["studio", "demo-rust", "--run"]);
    assert!(!ok);
    assert!(err.contains("print-only"), "{err}");

    site(
        &home,
        "demo-two",
        &[
            ("prisma/schema.prisma", ""),
            ("artisan", ""),
            (".env", "DB_CONNECTION=mysql\nDB_DATABASE=two\n"),
        ],
    );
    let (_, err, ok) = paddock(&home, &["studio", "demo-two", "--run"]);
    assert!(!ok);
    assert!(err.contains("--tool"), "{err}");
    let (_, err, ok) = paddock(&home, &["studio", "demo-two", "--tool", "rails"]);
    assert!(!ok);
    assert!(err.contains("not detected"), "{err}");
    let (out, _, ok) = paddock(&home, &["studio", "demo-two", "--tool", "laravel"]);
    assert!(ok);
    assert!(
        out.contains("DB_CONNECTION=mysql") && out.contains("php artisan db"),
        "{out}"
    );
}

#[test]
fn studio_explains_missing_database_and_unknown_projects() {
    let home = scratch("none");
    site(&home, "demo-nodb", &[("manage.py", "")]);
    let (_, err, ok) = paddock(&home, &["studio", "demo-nodb"]);
    assert!(!ok);
    assert!(err.contains("no database"), "{err}");
    site(
        &home,
        "demo-plain",
        &[(".env", "DATABASE_URL=mysql://root@127.0.0.1/x\n")],
    );
    let (_, err, ok) = paddock(&home, &["studio", "demo-plain"]);
    assert!(!ok);
    assert!(err.contains("no known ORM"), "{err}");
}

#[test]
fn share_and_unshare_round_trip_a_database_url_only_sharer() {
    let home = scratch("share");
    site(
        &home,
        "demo-owner",
        &[(
            ".env",
            "APP=1\nDATABASE_URL=postgres://owner:p%40ss%3A@127.0.0.1:5433/ownerdb?sslmode=disable\n",
        )],
    );
    let sharer_env =
        "# mine\nAPP=2\nDATABASE_URL=\"postgres://me@localhost:5432/mine\"\nOTHER='a b'\n";
    let dir = site(&home, "demo-sharer", &[(".env", sharer_env)]);

    let (out, err, ok) = paddock(
        &home,
        &["db", "share", "demo-owner", "--with", "demo-sharer"],
    );
    assert!(ok, "{out}{err}");
    let now = std::fs::read_to_string(dir.join(".env")).unwrap();
    assert!(
        now.contains("postgres://owner:p%40ss%3A@127.0.0.1:5433/ownerdb?sslmode=disable"),
        "{now}"
    );
    assert!(
        now.starts_with("# mine\nAPP=2\n") && now.ends_with("OTHER='a b'\n"),
        "{now}"
    );
    assert!(!now.contains("DB_HOST"), "no DB_* keys are invented: {now}");
    assert!(!out.contains("p%40ss"), "password is masked: {out}");

    let (out, err, ok) = paddock(&home, &["db", "unshare", "demo-sharer"]);
    assert!(ok, "{out}{err}");
    assert_eq!(
        std::fs::read_to_string(dir.join(".env")).unwrap(),
        sharer_env
    );
}
