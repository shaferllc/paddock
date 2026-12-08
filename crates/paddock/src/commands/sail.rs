//! `paddock import sail`: bring a Laravel Sail / docker compose project over.
//!
//! The source is only read. `docker compose config` resolves the file; the
//! database's volume is mounted read-only and copied into a throwaway volume,
//! and the throwaway copy is what a temporary database server opens and dumps.
//! The project's `.env` changes only with `--write-env`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{anyhow, bail, Context, Result};
use paddock_core::ipc::{Request, Response};
use serde::Serialize;
use serde_json::Value;

use crate::daemon;

const LABEL: &str = "dev.paddock.import=1";

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Db {
    pub compose_service: String,
    /// `postgres`, `mysql` or `mariadb`.
    pub engine: String,
    pub image: String,
    /// Volume name, or a host folder for a bind mount.
    pub source: String,
    pub bind: bool,
    pub target: String,
    pub database: String,
    /// Superuser for `pg_dump`; unused for MySQL.
    pub user: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Plan {
    pub project: String,
    pub dir: String,
    pub site: String,
    pub php: Option<String>,
    pub databases: Vec<Db>,
    /// `.env` keys to point at Paddock instead of the containers.
    pub env: Vec<(String, String)>,
    pub notes: Vec<String>,
}

fn engine_of(image: &str) -> Option<&'static str> {
    let name = image.rsplit('/').next().unwrap_or(image);
    let name = name.split(':').next().unwrap_or(name);
    if ["postgres", "pgvector", "postgis", "timescale"]
        .iter()
        .any(|p| name.starts_with(p))
    {
        Some("postgres")
    } else if name.starts_with("mariadb") {
        Some("mariadb")
    } else if name.starts_with("mysql") {
        Some("mysql")
    } else {
        None
    }
}

fn plain_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Read the JSON of `docker compose config`.
pub fn parse(config: &Value, dir: &Path, site: &str) -> Plan {
    let mut p = Plan {
        project: config["name"].as_str().unwrap_or_default().into(),
        dir: dir.display().to_string(),
        site: site.into(),
        ..Plan::default()
    };
    for (name, svc) in config["services"].as_object().into_iter().flatten() {
        let image = svc["image"].as_str().unwrap_or_default();
        // Sail's app image: `sail-8.4/app`, built from `.../runtimes/8.4`.
        let context = svc["build"]["context"].as_str().unwrap_or_default();
        let sail = image
            .strip_prefix("sail-")
            .and_then(|r| r.split('/').next())
            .or_else(|| context.split("/runtimes/").nth(1));
        if let Some(v) = sail.and_then(super::import::normalize_php) {
            p.php = Some(v);
            continue;
        }
        let env = |k: &str| {
            svc["environment"][k]
                .as_str()
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        };
        if let Some(engine) = engine_of(image) {
            let pg = engine == "postgres";
            let mount = svc["volumes"].as_array().into_iter().flatten().find(|v| {
                v["target"].as_str().is_some_and(|t| {
                    t.starts_with(if pg {
                        "/var/lib/postgresql"
                    } else {
                        "/var/lib/mysql"
                    })
                })
            });
            let database = if pg {
                env("POSTGRES_DB").or_else(|| env("POSTGRES_USER"))
            } else {
                env("MYSQL_DATABASE").or_else(|| env("MARIADB_DATABASE"))
            };
            let user = env("POSTGRES_USER").unwrap_or_else(|| "postgres".into());
            let Some((mount, database)) = mount.zip(database) else {
                p.notes.push(format!(
                    "{name}: no data volume or database name, so no data to import."
                ));
                continue;
            };
            let bind = mount["type"] == "bind";
            let key = mount["source"].as_str().unwrap_or_default();
            let source = if bind {
                key.to_string()
            } else {
                config["volumes"][key]["name"]
                    .as_str()
                    .unwrap_or(key)
                    .to_string()
            };
            // These end up in `docker run -v` and in argv.
            if !plain_name(&database)
                || !plain_name(&user)
                || source.is_empty()
                || source.contains(':')
            {
                p.notes.push(format!(
                    "{name}: unusual database, user or volume name; skipped."
                ));
                continue;
            }
            p.databases.push(Db {
                compose_service: name.clone(),
                engine: engine.into(),
                image: image.into(),
                source,
                bind,
                target: mount["target"].as_str().unwrap_or_default().into(),
                database,
                user,
            });
            continue;
        }
        let short = image.rsplit('/').next().unwrap_or(image);
        let mut set = |k: &str, v: &str| p.env.push((k.into(), v.into()));
        if short.starts_with("redis") || short.starts_with("valkey") {
            set("REDIS_HOST", "127.0.0.1");
            set("REDIS_PORT", "6379");
            p.notes.push(format!(
                "{name}: use a Paddock Redis (`paddock service create redis --engine redis`)."
            ));
        } else if short.starts_with("mailpit") || short.starts_with("mailhog") {
            set("MAIL_HOST", "127.0.0.1");
            set("MAIL_PORT", "1025");
        } else if short.starts_with("meilisearch") {
            set("MEILISEARCH_HOST", "http://127.0.0.1:7700");
            p.notes.push(format!(
                "{name}: use a Paddock Meilisearch; its index is not copied."
            ));
        } else {
            p.notes.push(format!("{name} ({image}): not imported."));
        }
    }
    p
}

fn docker(args: &[&str]) -> Result<String> {
    let out = Command::new("docker")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("running docker (is it installed and running?)")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!(
            "docker {} failed: {}",
            args.first().unwrap_or(&""),
            err.trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn discover(dir: &Path, site: &str) -> Result<Plan> {
    let file = [
        "compose.yaml",
        "compose.yml",
        "docker-compose.yaml",
        "docker-compose.yml",
    ]
    .iter()
    .map(|f| dir.join(f))
    .find(|f| f.is_file())
    .ok_or_else(|| anyhow!("no compose file in {}", dir.display()))?;
    let (dir_s, file_s) = (dir.to_string_lossy(), file.to_string_lossy());
    let out = docker(&[
        "compose",
        "--project-directory",
        &dir_s,
        "-f",
        &file_s,
        "config",
        "--format",
        "json",
    ])?;
    Ok(parse(&serde_json::from_str(&out)?, dir, site))
}

/// Removes the temporary container and volume, however we leave.
struct Temp {
    container: String,
    volume: String,
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = docker(&["rm", "-f", "-v", &self.container]);
        let _ = docker(&["volume", "rm", "-f", &self.volume]);
    }
}

/// Dump one database from a copy of its data into `out`.
fn dump(project: &str, db: &Db, out: &Path) -> Result<()> {
    let running = docker(&[
        "ps",
        "-q",
        "--filter",
        &format!("label=com.docker.compose.project={project}"),
        "--filter",
        &format!("label=com.docker.compose.service={}", db.compose_service),
    ])?;
    let using = if db.bind {
        String::new()
    } else {
        // `-v name:...` would create a missing volume, so look first.
        docker(&["volume", "inspect", &db.source])
            .with_context(|| format!("volume {} does not exist", db.source))?;
        docker(&["ps", "-q", "--filter", &format!("volume={}", db.source)])?
    };
    if !running.is_empty() || !using.is_empty() {
        bail!(
            "the `{}` container is running; copying a live database can corrupt the copy. Stop it first (`sail stop` or `docker compose stop`).",
            db.compose_service
        );
    }
    if db.bind && !Path::new(&db.source).is_dir() {
        bail!("{} is not a folder", db.source);
    }
    let id = format!(
        "paddock-import-{}-{}",
        std::process::id(),
        db.compose_service
    );
    let temp = Temp {
        container: id.clone(),
        volume: id,
    };
    docker(&["volume", "create", "--label", LABEL, &temp.volume])?;
    docker(&[
        "run",
        "--rm",
        "--network",
        "none",
        "--label",
        LABEL,
        "-v",
        &format!("{}:/from:ro", db.source),
        "-v",
        &format!("{}:/to", temp.volume),
        "--entrypoint",
        "sh",
        &db.image,
        "-c",
        "cp -a /from/. /to/",
    ])?;
    let mount = format!("{}:{}", temp.volume, db.target);
    let mut run = vec![
        "run",
        "-d",
        "--name",
        &temp.container,
        "--network",
        "none",
        "--label",
        LABEL,
        "-v",
        &mount,
    ];
    let pg = db.engine == "postgres";
    let data = format!("PGDATA={}", db.target);
    // The image's own PGDATA is right unless the volume is mounted below it.
    if pg && db.target.ends_with("/pgdata") {
        run.extend(["-e", &data]);
    }
    run.push(&db.image);
    if !pg {
        // No network, a throwaway copy: no need for the project's password.
        run.push("--skip-grant-tables");
    }
    docker(&run)?;

    let ready = if pg {
        format!("pg_isready -h /var/run/postgresql -U {}", db.user)
    } else {
        "$(command -v mariadb-admin || command -v mysqladmin) ping".into()
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
    while docker(&["exec", &temp.container, "sh", "-c", &ready]).is_err() {
        if std::time::Instant::now() > deadline {
            bail!("the temporary database did not start; its data may need a different image");
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }

    let command = if pg {
        format!(
            "pg_dump -U {} --no-owner --no-privileges {}",
            db.user, db.database
        )
    } else {
        format!(
            "$(command -v mariadb-dump || command -v mysqldump) -uroot --single-transaction --routines --triggers {}",
            db.database
        )
    };
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let file = opts.open(out)?;
    let status = Command::new("docker")
        .args(["exec", &temp.container, "sh", "-c", &command])
        .stdin(Stdio::null())
        .stdout(file)
        .status()?;
    if !status.success() {
        bail!("dumping `{}` failed", db.database);
    }
    Ok(())
}

fn call(home: Option<&str>, req: Request) -> Result<Response> {
    match daemon::call(req, home)? {
        Response::Error { message } => bail!(message),
        r => Ok(r),
    }
}

/// The Paddock service a dump goes into: `--into`, else the one running engine match.
fn target(home: Option<&str>, db: &Db, into: Option<&str>) -> Result<(String, u16)> {
    let family = |e: &str| if e == "postgres" { "postgres" } else { "mysql" };
    let services = super::repo::services(home);
    let s = match into {
        Some(name) => services
            .iter()
            .find(|s| s.name == name)
            .ok_or_else(|| anyhow!("no service called {name}"))?,
        None => services
            .iter()
            .filter(|s| s.running)
            .find(|s| s.engine == db.engine)
            .ok_or_else(|| {
                anyhow!(
                    "no running {0} service. `paddock service create {0} --engine {0}`, start it, or pass --into <service>.",
                    db.engine
                )
            })?,
    };
    let engine = match s.engine.as_str() {
        "mariadb" => "mysql",
        e => e,
    };
    if engine != family(&db.engine) || !s.running {
        bail!(
            "`{}` is not a running {} service",
            s.name,
            family(&db.engine)
        );
    }
    Ok((s.name.clone(), s.port))
}

fn import_db(home: Option<&str>, project: &str, db: &Db, into: Option<&str>) -> Result<()> {
    let (service, port) = target(home, db, into)?;
    let engine = if db.engine == "postgres" {
        "postgres"
    } else {
        "mysql"
    };
    let req = |action: &str, file: Option<&Path>| Request::Db {
        action: action.into(),
        engine: engine.into(),
        name: Some(db.database.clone()),
        port: Some(port),
        file: file.map(|f| f.to_string_lossy().into_owned()),
    };
    // Never load over a database that is already there.
    match call(home, req("list", None))? {
        Response::Lines { lines } if lines.iter().any(|l| l.trim() == db.database) => bail!(
            "`{service}` already has a database called `{}`; drop or rename it first",
            db.database
        ),
        _ => {}
    }
    let out = paddock_core::paths::paddock_dir(home)?.join(format!(
        "import-{}-{}.sql",
        std::process::id(),
        db.compose_service
    ));
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d)?;
    }
    println!("Copying `{}` out of {} ...", db.database, db.source);
    let result = dump(project, db, &out).and_then(|()| {
        println!("Loading it into {service} ...");
        call(home, req("restore", Some(&out))).map(|_| ())
    });
    let _ = std::fs::remove_file(&out);
    result?;
    println!("Imported `{}` into {service} (port {port}).", db.database);
    Ok(())
}

fn db_env(db: &Db, port: u16) -> Vec<(String, String)> {
    let pg = db.engine == "postgres";
    [
        ("DB_HOST", "127.0.0.1".to_string()),
        ("DB_PORT", port.to_string()),
        ("DB_DATABASE", db.database.clone()),
        ("DB_USERNAME", if pg { "postgres" } else { "root" }.into()),
        ("DB_PASSWORD", String::new()),
    ]
    .map(|(k, v)| (k.to_string(), v))
    .to_vec()
}

fn write_env(dir: &Path, vars: &[(String, String)]) -> Result<PathBuf> {
    let path = dir.join(".env");
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        bail!("{} is not a regular file", path.display());
    }
    let text = std::fs::read_to_string(&path)?;
    let backup = dir.join(".env.sail-backup");
    // Never replaces an earlier backup.
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    std::io::Write::write_all(
        &mut opts
            .open(&backup)
            .with_context(|| format!("creating {}", backup.display()))?,
        text.as_bytes(),
    )?;
    std::fs::write(&path, paddock_core::newproject::merge_env(&text, vars))?;
    Ok(backup)
}

pub struct Opts<'a> {
    pub apply: bool,
    pub path: Option<&'a str>,
    pub into: Option<&'a str>,
    pub write_env: bool,
    pub json: bool,
}

pub fn run(home: Option<&str>, o: Opts) -> Result<()> {
    let dir = match o.path {
        Some(p) => PathBuf::from(p),
        None => std::env::current_dir()?,
    };
    let dir = dir
        .canonicalize()
        .with_context(|| format!("{} not found", dir.display()))?;
    let site = paddock_core::sites::name_for(&dir).context("no site name for that folder")?;
    let mut plan = discover(&dir, &site)?;
    // The database `.env` entries need the port Paddock will actually use.
    for db in &plan.databases {
        if let Ok((_, port)) = target(home, db, o.into) {
            plan.env.extend(db_env(db, port));
            break;
        }
    }
    if o.json && !o.apply {
        println!("{}", serde_json::to_string_pretty(&plan)?);
        return Ok(());
    }
    println!("Compose project `{}` in {}", plan.project, plan.dir);
    println!("  link as {site}.test");
    if let Some(v) = &plan.php {
        println!("  PHP {v}");
    }
    for d in &plan.databases {
        println!(
            "  {} database `{}` from {} (read-only)",
            d.engine, d.database, d.source
        );
    }
    for (k, v) in &plan.env {
        println!("  .env {k}={v}");
    }
    for n in &plan.notes {
        println!("  note: {}", paddock_core::repo::printable(n));
    }
    if !o.apply {
        println!("\nNothing changed. Run again with --apply (add --write-env to update .env).");
        return Ok(());
    }

    call(
        home,
        Request::Link {
            name: Some(site.clone()),
            path: dir.to_string_lossy().into_owned(),
        },
    )?;
    if let Some(v) = &plan.php {
        let req = Request::UsePhp {
            version: v.clone(),
            site: Some(site.clone()),
        };
        if let Err(e) = call(home, req) {
            println!("Kept the default PHP: {e}");
        }
    }
    let mut failed = false;
    for db in &plan.databases {
        if let Err(e) = import_db(home, &plan.project, db, o.into) {
            println!("Could not import `{}`: {e:#}", db.database);
            failed = true;
        }
    }
    if failed {
        bail!("some data was not imported; .env was left alone");
    }
    if o.write_env && !plan.env.is_empty() {
        let backup = write_env(&dir, &plan.env)?;
        println!(".env updated; the old one is {}", backup.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sail_config_is_read() {
        let config = serde_json::json!({
            "name": "shop",
            "volumes": {"sail-mysql": {"name": "shop_sail-mysql"}},
            "services": {
                "laravel.test": {"image": "sail-8.4/app", "build": {"context": "/x/vendor/laravel/sail/runtimes/8.4"}},
                "mysql": {"image": "mysql/mysql-server:8.0",
                          "environment": {"MYSQL_DATABASE": "shop", "MYSQL_PASSWORD": "secret"},
                          "volumes": [{"type": "volume", "source": "sail-mysql", "target": "/var/lib/mysql"}]},
                "bad": {"image": "postgres:17", "environment": {"POSTGRES_DB": "x; rm -rf /"},
                        "volumes": [{"type": "volume", "source": "v", "target": "/var/lib/postgresql/data"}]},
                "redis": {"image": "redis:alpine"},
                "selenium": {"image": "selenium/standalone-chromium"},
            }
        });
        let p = parse(&config, Path::new("/x"), "shop");
        assert_eq!(p.php.as_deref(), Some("8.4"));
        assert_eq!(p.databases.len(), 1);
        assert_eq!(p.databases[0].source, "shop_sail-mysql");
        assert_eq!(p.databases[0].engine, "mysql");
        assert!(p.env.contains(&("REDIS_HOST".into(), "127.0.0.1".into())));
        assert!(p.notes.iter().any(|n| n.contains("selenium")));
        assert!(!serde_json::to_string(&p).unwrap().contains("secret"));
    }
}
