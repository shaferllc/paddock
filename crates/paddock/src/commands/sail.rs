//! `paddock import sail`: bring a Laravel Sail / docker compose project over.
//!
//! The source is only read. `docker compose config` resolves the file; the
//! database's volume is mounted read-only and copied into a throwaway volume,
//! and the throwaway copy is what a temporary database server opens and dumps.
//! The project's `.env` changes only with `--write-env`.
//!
//! The compose file is untrusted: only official database images Paddock picks
//! are run, bind mounts must stay inside the project, volumes must be this
//! project's own, the dump is screened and loaded by a limited user, and
//! nothing runs before the person approves what is shown.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{anyhow, bail, Context, Result};
use paddock_core::ipc::{Request, Response};
use serde::Serialize;
use serde_json::Value;

use crate::daemon;

const LABEL: &str = "dev.paddock.import=1";
const CREATED: &str = "(a limited user made at import)";

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Db {
    pub compose_service: String,
    /// `postgres`, `mysql` or `mariadb`.
    pub engine: String,
    /// The official image Paddock runs, never the one the project names.
    pub image: String,
    /// Volume name, or a host folder for a bind mount.
    pub source: String,
    pub bind: bool,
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

/// Digits and dots at the start of an image tag; nothing else is taken from it.
fn tag_version(image: &str) -> Option<String> {
    let tag = image.rsplit('/').next()?.split_once(':')?.1;
    let v: String = tag
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    version(&v, 2)
}

/// `11.4.2` -> `11.4` (parts = 2). None unless it is plain numbers.
fn version(v: &str, parts: usize) -> Option<String> {
    let got: Vec<&str> = v.split('.').take(parts).collect();
    got.iter()
        .all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()))
        .then(|| got.join("."))
}

fn official(engine: &str, v: Option<&str>) -> String {
    let fallback = match engine {
        "postgres" => "17",
        "mariadb" => "11",
        _ => "8.4",
    };
    let parts = if engine == "postgres" { 1 } else { 2 };
    let v = v.and_then(|v| version(v, parts));
    format!("{engine}:{}", v.as_deref().unwrap_or(fallback))
}

/// The server image the copied data asks for, from its version file.
fn mysql_image(info: &str) -> Option<String> {
    let engine = if info.to_lowercase().contains("mariadb") {
        "mariadb"
    } else {
        "mysql"
    };
    let v: String = info
        .trim()
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    version(&v, 2).map(|v| format!("{engine}:{v}"))
}

/// A bind mount source, resolved, only if it is a folder inside the project.
fn inside(dir: &Path, source: &str) -> Option<PathBuf> {
    let real = Path::new(source).canonicalize().ok()?;
    let root = dir.canonicalize().ok()?;
    (real.is_dir() && real != root && real.starts_with(&root)).then_some(real)
}

fn volume_name(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
}

/// The name compose gives a project from its folder.
fn default_project(dir: &Path) -> String {
    dir.file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || "_-".contains(*c))
        .collect::<String>()
        .trim_start_matches(['_', '-'])
        .to_string()
}

/// A compose file can claim any project name, so a project's volumes are ours
/// only if its containers were created from this folder, or, with no containers
/// left, if the name is the one this folder gets by default.
fn owns(working_dirs: &[&str], project: &str, dir: &Path) -> bool {
    if working_dirs.is_empty() {
        return project == default_project(dir);
    }
    working_dirs
        .iter()
        .all(|w| Path::new(w).canonicalize().is_ok_and(|w| w == dir))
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
            let external = &config["volumes"][key]["external"];
            if !(bind || external.is_null() || external == &Value::Bool(false)) {
                p.notes.push(format!(
                    "{name}: its volume is external (not this project's); not imported."
                ));
                continue;
            }
            let source = if bind {
                match inside(dir, key) {
                    Some(real) => real.to_string_lossy().into_owned(),
                    None => {
                        p.notes.push(format!(
                            "{name}: its data folder is not inside the project; not imported."
                        ));
                        continue;
                    }
                }
            } else {
                config["volumes"][key]["name"]
                    .as_str()
                    .unwrap_or(key)
                    .to_string()
            };
            // These end up in `docker run -v` and in argv.
            if !plain_name(name)
                || !plain_name(&database)
                || database.contains('-')
                || !plain_name(&user)
                || (bind && source.contains(':'))
                || (!bind && !volume_name(&source))
            {
                p.notes.push(format!(
                    "{name}: unusual service, database, user or volume name; skipped."
                ));
                continue;
            }
            p.databases.push(Db {
                compose_service: name.clone(),
                engine: engine.into(),
                image: official(engine, tag_version(image).as_deref()),
                source,
                bind,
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

/// The plan, and the token that approves exactly it and this compose file.
fn discover(dir: &Path, site: &str) -> Result<(Plan, String)> {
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
    let plan = parse(&serde_json::from_str(&out)?, dir, site);
    let shown = serde_json::to_string(&(&plan.dir, &plan.project, &plan.databases, &plan.php))?;
    let token = paddock_core::snapshot::sha256_hex(
        format!("{shown}\n{}", std::fs::read_to_string(&file)?).as_bytes(),
    );
    Ok((plan, token))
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
fn dump(project: &str, dir: &Path, db: &Db, out: &Path) -> Result<()> {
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
        let label = docker(&[
            "volume",
            "inspect",
            "--format",
            "{{index .Labels \"com.docker.compose.project\"}}",
            &db.source,
        ])
        .with_context(|| format!("volume {} does not exist", db.source))?;
        let dirs = docker(&[
            "ps",
            "-a",
            "--filter",
            &format!("label=com.docker.compose.project={project}"),
            "--format",
            "{{.Label \"com.docker.compose.project.working_dir\"}}",
        ])?;
        let dirs: Vec<&str> = dirs.lines().collect();
        if label != project || !owns(&dirs, project, dir) {
            bail!(
                "volume {} does not belong to the compose project in {}; not copied",
                db.source,
                dir.display()
            );
        }
        docker(&["ps", "-q", "--filter", &format!("volume={}", db.source)])?
    };
    if !running.is_empty() || !using.is_empty() {
        bail!(
            "the `{}` container is running; copying a live database can corrupt the copy. Stop it first (`sail stop` or `docker compose stop`).",
            db.compose_service
        );
    }
    if db.bind && inside(dir, &db.source).is_none_or(|p| p != Path::new(&db.source)) {
        bail!("{} is not a folder inside the project", db.source);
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
    let pg = db.engine == "postgres";
    // Which server wrote this data? Mounted at fixed places: a project-chosen
    // target could shadow the image's own programs.
    let probe = if pg {
        "f=$(find /pdk -maxdepth 3 -name PG_VERSION -type f | awk '{ print length, $0 }' | sort -n | head -1 | cut -d' ' -f2-); echo \"$f\"; cat \"$f\""
    } else {
        "cat /pdk/mariadb_upgrade_info /pdk/mysql_upgrade_info 2>/dev/null | head -1; true"
    };
    let found = docker(&[
        "run",
        "--rm",
        "--network",
        "none",
        "--label",
        LABEL,
        "-v",
        &format!("{}:/pdk:ro", temp.volume),
        "--entrypoint",
        "sh",
        &db.image,
        "-c",
        probe,
    ])?;
    let (image, data) = if pg {
        let (file, v) = found.split_once('\n').context("no PostgreSQL data found")?;
        let data = file
            .strip_suffix("/PG_VERSION")
            .filter(|d| {
                !d.contains("..")
                    && d.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "/_.-".contains(c))
            })
            .context("unexpected data layout")?;
        let major = version(v.trim(), 1).context("unreadable PG_VERSION")?;
        (format!("postgres:{major}"), format!("PGDATA={data}"))
    } else {
        (
            mysql_image(&found).unwrap_or_else(|| db.image.clone()),
            String::new(),
        )
    };
    println!("Reading it with {image} (no network) ...");
    let mount = format!(
        "{}:{}",
        temp.volume,
        if pg { "/pdk" } else { "/var/lib/mysql" }
    );
    let mut run = vec![
        "run",
        "-d",
        "--name",
        &temp.container,
        "--network",
        "none",
        "--security-opt",
        "no-new-privileges",
        "--pids-limit",
        "1024",
        "--label",
        LABEL,
        "-v",
        &mount,
    ];
    if pg {
        run.extend(["-e", &data]);
    }
    run.push(&image);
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

fn import_db(
    home: Option<&str>,
    plan: &Plan,
    db: &Db,
    into: Option<&str>,
) -> Result<(String, String)> {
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
    let result = dump(&plan.project, Path::new(&plan.dir), db, &out).and_then(|()| {
        println!("Loading it into {service} ...");
        match call(home, req("restore-limited", Some(&out)))? {
            Response::Message { text } => text
                .split_once(' ')
                .map(|(u, p)| (u.to_string(), p.to_string()))
                .context("no user came back from the import"),
            other => bail!("unexpected reply: {other:?}"),
        }
    });
    let _ = std::fs::remove_file(&out);
    let (user, password) = result?;
    println!("Imported `{}` into {service} (port {port}).", db.database);
    println!("Connect as user {user}, password {password}.");
    println!(
        "Triggers, views and functions in this data run with the rights of whoever uses them: do not use it as postgres/root unless you trust the project."
    );
    Ok((user, password))
}

/// The user and password are filled in by the import: never the superuser,
/// which would run whatever triggers and functions the data carries.
fn db_env(db: &Db, port: u16) -> Vec<(String, String)> {
    [
        ("DB_HOST", "127.0.0.1".to_string()),
        ("DB_PORT", port.to_string()),
        ("DB_DATABASE", db.database.clone()),
        ("DB_USERNAME", CREATED.to_string()),
        ("DB_PASSWORD", CREATED.to_string()),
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
    pub approve: Option<&'a str>,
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
    let (mut plan, token) = discover(&dir, &site)?;
    // The database `.env` entries need the port Paddock will actually use.
    let mut env_db = None;
    for db in &plan.databases {
        if let Ok((_, port)) = target(home, db, o.into) {
            plan.env.extend(db_env(db, port));
            env_db = Some(db.compose_service.clone());
            break;
        }
    }
    if o.json && !o.apply {
        let mut v = serde_json::to_value(&plan)?;
        v["approve"] = token.into();
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    println!("Compose project `{}` in {}", plan.project, plan.dir);
    println!("  link as {site}.test");
    if let Some(v) = &plan.php {
        println!("  PHP {v}");
    }
    for d in &plan.databases {
        println!(
            "  {} database `{}` from {} {} (read-only), opened with the official {} image or the version that wrote the data",
            d.engine,
            d.database,
            if d.bind { "folder" } else { "volume" },
            paddock_core::repo::printable(&d.source),
            d.image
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
    if o.approve != Some(token.as_str()) {
        use std::io::IsTerminal;
        let ask = || {
            eprint!("\nStart containers on this data and load it into Paddock? [y/N] ");
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).is_ok()
                && matches!(line.trim().to_lowercase().as_str(), "y" | "yes")
        };
        if o.approve.is_some() || o.json || !std::io::stdin().is_terminal() {
            bail!("not approved. If the above is what you want, run again with --approve {token}");
        }
        if !ask() {
            bail!("not run");
        }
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
    let mut login = None;
    for db in &plan.databases {
        match import_db(home, &plan, db, o.into) {
            Ok(made) if env_db.as_ref() == Some(&db.compose_service) => login = Some(made),
            Ok(_) => {}
            Err(e) => {
                println!("Could not import `{}`: {e:#}", db.database);
                failed = true;
            }
        }
    }
    if failed {
        bail!("some data was not imported; .env was left alone");
    }
    if let Some((user, password)) = login {
        for (k, v) in &mut plan.env {
            match k.as_str() {
                "DB_USERNAME" => v.clone_from(&user),
                "DB_PASSWORD" => v.clone_from(&password),
                _ => {}
            }
        }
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
        assert_eq!(
            p.databases[0].image, "mysql:8.0",
            "never the project's image"
        );
    }

    #[test]
    fn hostile_compose_files_are_refused() {
        let root = std::env::temp_dir().join(format!("pdk-sail-{}", std::process::id()));
        let dir = root.join("shop");
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::create_dir_all(root.join("other")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("other"), dir.join("link")).unwrap();
        let dir = dir.canonicalize().unwrap();
        let svc = |kind: &str, source: String| {
            serde_json::json!({"image": "evil.example/postgres:17-pwn",
                "environment": {"POSTGRES_DB": "shop"},
                "volumes": [{"type": kind, "source": source, "target": "/var/lib/postgresql/../../usr"}]})
        };
        let at = |p: &str| dir.join(p).to_string_lossy().into_owned();
        let config = serde_json::json!({
            "name": "shop",
            "volumes": {"theirs": {"name": "other_data", "external": true}},
            "services": {
                "ok": svc("bind", at("data")),
                "escape": svc("bind", at("link")),
                "dots": svc("bind", at("data/../../other")),
                "root": svc("bind", "/".into()),
                "external": svc("volume", "theirs".into()),
            }
        });
        let p = parse(&config, &dir, "shop");
        let names: Vec<_> = p
            .databases
            .iter()
            .map(|d| d.compose_service.as_str())
            .collect();
        assert_eq!(names, ["ok"]);
        assert_eq!(p.databases[0].image, "postgres:17");
        // Another project's name, claimed by this folder.
        assert!(owns(&[], "shop", &dir));
        assert!(!owns(&[], "other", &dir));
        assert!(!owns(&[root.join("other").to_str().unwrap()], "shop", &dir));
        assert_eq!(
            mysql_image("11.4.2-MariaDB").as_deref(),
            Some("mariadb:11.4")
        );
        assert_eq!(mysql_image("8.0.39").as_deref(), Some("mysql:8.0"));
        assert_eq!(mysql_image("latest; rm"), None);
        let _ = std::fs::remove_dir_all(root);
    }
}
