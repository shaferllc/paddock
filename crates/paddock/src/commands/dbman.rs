//! `paddock service connection|open|autostart|port|clone|import|purge|dump|load|backup|backups|restore`
//! — the per-instance operations behind the Databases screen.
//!
//! The daemon owns anything that changes an instance or runs its tools
//! (`Request::ServiceOp`). Reading connection details, sizing a data folder,
//! listing backups and launching a GUI client are done here, in the CLI, so
//! they work with no daemon round-trip beyond `list`.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use paddock_core::catalog::{self, ServiceDef};
use paddock_core::dbtools;
use paddock_core::ipc::{Request, Response, ServiceInfo};
use paddock_core::openin::{self, App, Category, Db, Target};
use paddock_core::snapshot;

use crate::daemon;

/// Actions this module handles (the rest stay in `local::service`).
pub fn handles(action: &str) -> bool {
    matches!(
        action,
        "catalog"
            | "connection"
            | "open"
            | "autostart"
            | "port"
            | "clone"
            | "import"
            | "purge"
            | "dump"
            | "load"
            | "backup"
            | "backups"
            | "restore"
            | "upgrade"
            | "rollback"
            | "models"
            | "pull"
    )
}

pub struct Args {
    pub action: String,
    pub name: Option<String>,
    /// Second positional: on|off, a port, a new name, a label or a backup id.
    pub arg: Option<String>,
    pub db: Option<String>,
    pub file: Option<String>,
    pub with: Option<String>,
    pub json: bool,
    pub yes: bool,
}

/// Every version the catalog knows how to install, for the "Add version" picker.
pub fn catalog_versions(engine: Option<&str>) -> Vec<serde_json::Value> {
    use paddock_core::catalog::Source;
    catalog::CATALOG
        .iter()
        .filter(|d| engine.is_none_or(|e| catalog::find(e).is_some_and(|x| x.name == d.name)))
        .flat_map(|d| {
            let source = match d.sources.first() {
                Some(Source::Download { .. } | Source::Pinned { .. }) => "download",
                _ => "homebrew",
            };
            d.versions.iter().map(
                move |v| serde_json::json!({ "engine": d.name, "version": v, "source": source }),
            )
        })
        .collect()
}

pub fn run(home: Option<&str>, a: Args) -> Result<()> {
    if a.action == "catalog" {
        let v = catalog_versions(a.name.as_deref());
        if a.json {
            println!("{}", serde_json::to_string_pretty(&v)?);
        } else {
            for x in &v {
                println!(
                    "{:<12} {:<6} {}",
                    x["engine"].as_str().unwrap_or(""),
                    x["version"].as_str().unwrap_or(""),
                    x["source"].as_str().unwrap_or("")
                );
            }
        }
        return Ok(());
    }
    let name = a
        .name
        .clone()
        .with_context(|| format!("usage: paddock service {} <name>", a.action))?;
    match a.action.as_str() {
        "connection" => connection(home, &name, a.db.as_deref(), a.json),
        "open" => open(home, &name, a.with.as_deref(), a.db.as_deref()),
        "backups" => backups(home, &name, a.json),
        "models" => models(home, &name, a.json),
        "pull" => pull(home, &name, a.arg.as_deref(), a.yes),
        _ => op(home, &a, &name),
    }
}

/// The `ollama` client pointed at instance `name`.
fn ollama(home: Option<&str>, name: &str) -> Result<std::process::Command> {
    let s = find(&list(home)?, name)?;
    if def_of(&s)?.conn != catalog::Conn::Ollama {
        bail!("`{name}` is not an Ollama service");
    }
    if !s.running {
        bail!("`{name}` is not running (paddock service start {name})");
    }
    // The app's PATH may not include Homebrew.
    let bin = ["/opt/homebrew/bin/ollama", "/usr/local/bin/ollama"]
        .into_iter()
        .find(|p| Path::new(p).is_file())
        .unwrap_or("ollama");
    let mut c = std::process::Command::new(bin);
    c.env("OLLAMA_HOST", format!("127.0.0.1:{}", s.port));
    Ok(c)
}

/// A model reference such as `llama3.2:1b` or `hf.co/org/model:Q4`; never a flag.
fn valid_model(m: &str) -> bool {
    m.len() <= 200
        && m.starts_with(|c: char| c.is_ascii_alphanumeric())
        && m.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-:/".contains(&b))
}

/// The names in `ollama list` output (first column, header skipped).
fn model_names(out: &str) -> Vec<String> {
    out.lines()
        .skip(1)
        .filter_map(|l| l.split_whitespace().next())
        .map(str::to_string)
        .collect()
}

fn models(home: Option<&str>, name: &str, json: bool) -> Result<()> {
    let out = ollama(home, name)?
        .arg("list")
        .output()
        .context("running ollama")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    if json {
        println!("{}", serde_json::to_string(&model_names(&text))?);
    } else {
        print!("{text}");
    }
    Ok(())
}

fn pull(home: Option<&str>, name: &str, model: Option<&str>, yes: bool) -> Result<()> {
    let model = model.context("usage: paddock service pull <name> <model>")?;
    if !valid_model(model) {
        bail!("not a model name: {model}");
    }
    let mut cmd = ollama(home, name)?;
    if !yes {
        eprint!("Download `{model}`? Models are often several GB. [y/N] ");
        let mut a = String::new();
        std::io::stdin().read_line(&mut a)?;
        if !matches!(a.trim(), "y" | "Y" | "yes") {
            bail!("not downloaded");
        }
    }
    if !cmd.args(["pull", model]).status()?.success() {
        bail!("`ollama pull {model}` failed");
    }
    Ok(())
}

#[cfg(test)]
mod ollama_tests {
    #[test]
    fn model_names_are_checked_and_parsed() {
        for ok in ["llama3.2", "llama3.2:1b", "hf.co/org/model:Q4_K_M"] {
            assert!(super::valid_model(ok), "{ok}");
        }
        for bad in ["", "-h", "--insecure", "a b", "a;rm", "$(x)"] {
            assert!(!super::valid_model(bad), "{bad}");
        }
        let out = "NAME            ID      SIZE\nllama3.2:1b     abc     1.3 GB\n";
        assert_eq!(super::model_names(out), ["llama3.2:1b"]);
    }
}

fn list(home: Option<&str>) -> Result<Vec<ServiceInfo>> {
    let req = Request::Service {
        action: "list".into(),
        name: None,
        engine: None,
        version: None,
        port: None,
    };
    match daemon::call(req, home)? {
        Response::ServiceList { services } => Ok(services),
        other => bail!("unexpected daemon response: {other:?}"),
    }
}

fn find(services: &[ServiceInfo], name: &str) -> Result<ServiceInfo> {
    services
        .iter()
        .find(|s| s.name == name)
        .cloned()
        .with_context(|| format!("no service named `{name}` (see `paddock services`)"))
}

fn def_of(s: &ServiceInfo) -> Result<&'static ServiceDef> {
    catalog::find(&s.engine).with_context(|| format!("unknown engine `{}`", s.engine))
}

/// Daemon operations that change or run an instance.
fn op(home: Option<&str>, a: &Args, name: &str) -> Result<()> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let user_home = paddock_core::paths::home(None).unwrap_or_default();
    // The daemon runs under launchd with another working directory, so every
    // path is made absolute here.
    let abs = |f: &str| {
        dbtools::absolutize(f, &user_home, &cwd)
            .to_string_lossy()
            .into_owned()
    };
    let (action, arg, file, db) =
        match a.action.as_str() {
            "autostart" => (
                "autostart",
                Some(
                    a.arg
                        .clone()
                        .context("usage: paddock service autostart <name> on|off")?,
                ),
                None,
                None,
            ),
            "port" => (
                "port",
                Some(
                    a.arg
                        .clone()
                        .context("usage: paddock service port <name> <port>")?,
                ),
                None,
                None,
            ),
            "clone" => {
                let services = list(home)?;
                let new = a.arg.clone().unwrap_or_else(|| {
                    dbtools::clone_name(name, |n| services.iter().any(|s| s.name == n))
                });
                ("clone", Some(new), None, None)
            }
            "import" => ("import", a.arg.clone(), None, None),
            "purge" => ("purge", None, None, None),
            "dump" => {
                let db = a.db.clone().context(
                    "usage: paddock service dump <name> --db <database> [--file out.sql]",
                )?;
                let file = match &a.file {
                    Some(f) => abs(f),
                    None => {
                        let dir = paddock_core::paths::private_backup_dir(home, "")?;
                        dir.join(format!("{name}-{db}.sql"))
                            .to_string_lossy()
                            .into_owned()
                    }
                };
                ("dump", None, Some(file), Some(db))
            }
            "load" => {
                let db = a.db.clone().context(
                    "usage: paddock service load <name> --db <database> --file dump.sql",
                )?;
                let file = a.file.as_deref().context("--file <dump> is required")?;
                let file = abs(file);
                if !Path::new(&file).is_file() {
                    bail!("no such file: {file}");
                }
                ("load", None, Some(file), Some(db))
            }
            "backup" => ("backup", a.arg.clone(), None, None),
            "restore" => ("restore", a.arg.clone(), None, None),
            "upgrade" => (
                "upgrade",
                Some(
                    a.arg
                        .clone()
                        .context("usage: paddock service upgrade <name> <version>")?,
                ),
                None,
                None,
            ),
            "rollback" => ("rollback", None, None, None),
            other => bail!("unknown service action: {other}"),
        };
    let req = Request::ServiceOp {
        action: action.into(),
        name: name.into(),
        arg,
        file,
        db,
    };
    match daemon::call(req, home)? {
        Response::Message { text } => {
            println!("{text}");
            Ok(())
        }
        Response::Ok => Ok(()),
        other => crate::commands::unexpected(other),
    }
}

// ----------------------------------------------------------- connection

/// What the Databases screen shows and copies for one instance.
pub fn connection_json(
    s: &ServiceInfo,
    def: &ServiceDef,
    database: Option<&str>,
    data: Option<(&Path, u64)>,
    roots: &[PathBuf],
) -> serde_json::Value {
    // The daemon always uses the default home for instance folders.
    let c = dbtools::connection(def, s.port, database)
        .with_secrets(&paddock_core::secrets::of(None, &s.name));
    let engine = client_engine(def).unwrap_or("");
    let clients: Vec<_> = openin::APPS
        .iter()
        .filter(|a| a.takes(engine))
        .map(|a| {
            serde_json::json!({
                "id": a.id, "label": a.label, "connects": a.connects(),
                "installed": openin::installed(a, roots).is_some(),
            })
        })
        .collect();
    serde_json::json!({
        "name": s.name, "engine": s.engine, "version": s.version,
        "running": s.running, "external": s.external, "adopted": s.adopted,
        "autostart": s.autostart,
        "host": c.host, "port": c.port, "username": c.username, "password": c.password,
        "database": c.database, "url": c.url, "cli": c.cli,
        "env": c.env, "env_text": dbtools::env_snippet(&c.env),
        "can_dump": def.sql.is_some(),
        "browse": paddock_core::catalog::browse_level(def).id(),
        "ui": c.ui,
        "data_dir": data.map(|(p, _)| p.to_string_lossy().into_owned()),
        "size_bytes": data.map(|(_, n)| n),
        "clients": clients,
    })
}

fn data_of(home: Option<&str>, s: &ServiceInfo) -> Option<(PathBuf, u64)> {
    if s.external {
        return None; // not ours; we don't guess another app's layout
    }
    let dir = paddock_core::paths::services_dir(home)
        .ok()?
        .join(&s.name)
        .join("data");
    let size = dbtools::dir_size(&dir);
    Some((dir, size))
}

fn connection(home: Option<&str>, name: &str, db: Option<&str>, json: bool) -> Result<()> {
    let s = find(&list(home)?, name)?;
    let def = def_of(&s)?;
    let user_home = paddock_core::paths::home(None).unwrap_or_default();
    let data = data_of(home, &s);
    let v = connection_json(
        &s,
        def,
        db,
        data.as_ref().map(|(p, n)| (p.as_path(), *n)),
        &openin::app_roots(&user_home),
    );
    if json {
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    let g = |k: &str| v[k].as_str().unwrap_or("").to_string();
    println!("{}  ({} {})", s.name, s.engine, s.version);
    println!("  host      {}", g("host"));
    println!("  port      {}", s.port);
    println!(
        "  user      {}",
        if g("username").is_empty() {
            "-".into()
        } else {
            g("username")
        }
    );
    println!("  password  (none)");
    println!("  url       {}", g("url"));
    println!("  connect   {}", g("cli"));
    println!("\n{}", g("env_text"));
    Ok(())
}

// ----------------------------------------------------------------- open

/// The engine name database apps know this service by.
fn client_engine(def: &ServiceDef) -> Option<&'static str> {
    use paddock_core::catalog::Conn;
    match def.conn {
        Conn::Pgsql => Some("postgres"),
        Conn::Mysql(_) => Some("mysql"),
        Conn::Redis => Some("redis"),
        Conn::Mongo => Some("mongodb"),
        _ => None,
    }
}

/// Which app to open and with what argv, or why it can't be done.
pub fn open_plan(
    s: &ServiceInfo,
    def: &ServiceDef,
    with: Option<&str>,
    database: Option<&str>,
    defaults: &openin::Defaults,
    roots: &[PathBuf],
) -> Result<(&'static App, Vec<String>)> {
    let none = || format!("no database app that opens {} is installed", def.name);
    let engine = client_engine(def).with_context(none)?;
    let app = match with {
        Some(w) => openin::find(w)
            .filter(|a| a.category == Category::Database)
            .with_context(|| format!("unknown database app `{w}` (see `paddock open --list`)"))?,
        None => {
            openin::pick(Category::Database, Some(engine), defaults, roots).with_context(none)?
        }
    };
    let bundle =
        openin::installed(app, roots).with_context(|| format!("{} isn't installed", app.label))?;
    let c = dbtools::connection(def, s.port, database)
        .with_secrets(&paddock_core::secrets::of(None, &s.name));
    let target = Target::Db(Db {
        engine: engine.into(),
        host: c.host,
        port: c.port,
        user: c.username,
        password: Some(c.password),
        database: c.database,
    });
    let argv = openin::plan(app, &bundle, &target).map_err(anyhow::Error::msg)?;
    Ok((app, argv))
}

fn open(home: Option<&str>, name: &str, with: Option<&str>, db: Option<&str>) -> Result<()> {
    let s = find(&list(home)?, name)?;
    if !s.running {
        bail!("`{name}` isn't running - start it first");
    }
    let def = def_of(&s)?;
    let user_home = paddock_core::paths::home(None).unwrap_or_default();
    let (app, argv) = open_plan(
        &s,
        def,
        with,
        db,
        &openin::load_defaults(home),
        &openin::app_roots(&user_home),
    )?;
    crate::commands::openin::launch(app, &argv)?;
    println!("Opened {name} in {}.", app.label);
    Ok(())
}

// -------------------------------------------------------------- backups

fn backups(home: Option<&str>, name: &str, json: bool) -> Result<()> {
    let root = paddock_core::paths::instance_backups_dir(home)?;
    let all = snapshot::list_site(&root, name);
    if json {
        let arr: Vec<_> = all
            .iter()
            .rev()
            .map(|m| {
                serde_json::json!({
                    "id": m.id, "label": m.label, "created": m.created,
                    "created_unix": m.created_unix, "size": m.total_size(),
                    "databases": m.entries.iter().filter_map(|e| e.db.clone()).collect::<Vec<_>>(),
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&arr)?);
        return Ok(());
    }
    if all.is_empty() {
        println!("No backups of `{name}`. Make one with `paddock service backup {name}`.");
    }
    for m in all.iter().rev() {
        println!(
            "{}  {} KB  {}",
            m.id,
            m.total_size() / 1024,
            m.entries
                .iter()
                .filter_map(|e| e.db.as_deref())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(engine: &str, port: u16) -> ServiceInfo {
        ServiceInfo {
            name: "x".into(),
            engine: engine.into(),
            port,
            installed: true,
            running: true,
            external: false,
            version: "17".into(),
            autostart: true,
            adopted: false,
        }
    }

    fn apps(names: &[&str]) -> (Vec<PathBuf>, PathBuf) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let d = std::env::temp_dir().join(format!(
            "paddock-dbman-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        for n in names {
            std::fs::create_dir_all(d.join(format!("{n}.app"))).unwrap();
        }
        std::fs::create_dir_all(&d).unwrap();
        (vec![d.clone()], d)
    }

    #[test]
    fn handles_only_the_new_actions() {
        for a in [
            "catalog",
            "connection",
            "open",
            "autostart",
            "port",
            "clone",
            "import",
            "purge",
            "dump",
            "load",
            "backup",
            "backups",
            "restore",
        ] {
            assert!(handles(a), "{a}");
        }
        for a in [
            "list", "versions", "install", "create", "start", "stop", "restart", "delete", "info",
        ] {
            assert!(!handles(a), "{a} must keep its existing path");
        }
    }

    #[test]
    fn catalog_lists_installable_versions_newest_first() {
        let pg = catalog_versions(Some("postgres"));
        assert_eq!(pg[0]["version"], "18");
        assert!(pg.iter().all(|v| v["engine"] == "postgres"));
        assert!(
            catalog_versions(Some("pg")).len() == pg.len(),
            "aliases resolve"
        );
        assert!(catalog_versions(None).len() > pg.len());
        assert!(catalog_versions(Some("nope")).is_empty());
    }

    #[test]
    fn connection_json_carries_what_the_screen_copies() {
        let (roots, d) = apps(&["Postico", "TablePlus"]);
        let s = info("postgres", 5433);
        let def = catalog::find("postgres").unwrap();
        let v = connection_json(&s, def, None, Some((Path::new("/d"), 42)), &roots);
        assert_eq!(v["port"], 5433);
        assert_eq!(v["username"], "postgres");
        assert_eq!(v["env"]["DB_HOST"], "127.0.0.1");
        assert!(v["env_text"].as_str().unwrap().contains("DB_PORT=5433"));
        assert_eq!(v["size_bytes"], 42);
        assert_eq!(v["can_dump"], true);
        // Postgres: TablePlus, DBeaver and Postico (not Sequel Ace); only two are installed.
        let ids: Vec<_> = v["clients"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            ["tableplus", "postico", "dbeaver", "datagrip", "dbngin"]
        );
        let installed: Vec<_> = v["clients"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["installed"] == true)
            .map(|c| c["id"].as_str().unwrap())
            .collect();
        assert_eq!(installed, ["tableplus", "postico"]);
        std::fs::remove_dir_all(d).ok();
    }

    #[test]
    fn adopted_instance_has_no_data_size() {
        let mut s = info("postgres", 5432);
        s.external = true;
        s.adopted = true;
        let def = catalog::find("postgres").unwrap();
        let v = connection_json(&s, def, None, None, &[]);
        assert!(v["size_bytes"].is_null() && v["data_dir"].is_null());
        assert!(data_of(None, &s).is_none());
    }

    #[test]
    fn open_picks_an_installed_supported_app() {
        let (roots, d) = apps(&["Sequel Ace", "Postico 2"]);
        let def = catalog::find("mysql").unwrap();
        let s = info("mysql", 3307);
        let none = openin::Defaults::new();
        let (app, argv) = open_plan(&s, def, None, Some("shop"), &none, &roots).unwrap();
        assert_eq!(app.id, "sequel-ace");
        assert_eq!(argv[3], "mysql://root@127.0.0.1:3307/shop");
        // Explicit choice that doesn't fit the engine, or isn't installed.
        assert!(open_plan(&s, def, Some("postico"), None, &none, &roots)
            .unwrap_err()
            .to_string()
            .contains("can't open"));
        assert!(open_plan(&s, def, Some("dbeaver"), None, &none, &roots)
            .unwrap_err()
            .to_string()
            .contains("isn't installed"));
        assert!(open_plan(&s, def, Some("nope"), None, &none, &roots)
            .unwrap_err()
            .to_string()
            .contains("unknown database app"));
        let pg = catalog::find("postgres").unwrap();
        let s = info("postgres", 5432);
        let (_, argv) = open_plan(&s, pg, Some("postico"), None, &none, &roots).unwrap();
        assert!(argv[2].ends_with("Postico 2.app"), "{argv:?}");
        std::fs::remove_dir_all(d).ok();
    }

    #[test]
    fn open_without_any_app_says_so() {
        let def = catalog::find("valkey").unwrap();
        let err = open_plan(
            &info("valkey", 6379),
            def,
            None,
            None,
            &Default::default(),
            &[],
        )
        .unwrap_err();
        assert!(err.to_string().contains("no database app"), "{err}");
    }
}
