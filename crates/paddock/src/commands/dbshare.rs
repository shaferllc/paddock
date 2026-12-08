//! `paddock db test|share|unshare|shares|export|import` — throwaway test
//! databases, sharing one database between sites, and portable bundles.
//!
//! Orchestration only: names, guards, redaction rules, the dump scanner and the
//! share records live in [`paddock_core::dbshare`] (unit-tested there). Every
//! database operation goes through the daemon's existing `Db` / `DbQuery`
//! requests, so the CLI needs no database client of its own. Design:
//! docs/db-sharing-and-testing.md.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use anyhow::{anyhow, bail, Context, Result};
use paddock_core::catalog::{self, Sql};
use paddock_core::config::LocalConfig;
use paddock_core::dbshare::{self as d, BundleManifest, ShareLink, Shares, TableCount};
use paddock_core::ipc::{Request, Response, ServiceInfo};
use paddock_core::snapshot;
use paddock_core::wire::{self, EnvFile};

use crate::commands::{backup, dbbrowse, wire as cliwire};
use crate::daemon;

/// Arguments of the verbs in this module (from `paddock db <action> ...`).
#[derive(Default)]
pub struct Args {
    pub action: String,
    /// Site (test, share, export), owner site (share), sharer (unshare), bundle path (import).
    pub name: Option<String>,
    /// `test`: create | refresh | drop | list | env.
    pub verb: Option<String>,
    pub token: Option<String>,
    pub workers: Option<u32>,
    pub data: bool,
    pub with: Option<String>,
    pub site: Option<String>,
    pub no_data: bool,
    pub redact: bool,
    pub file: Option<String>,
    pub yes: bool,
    pub trust: bool,
}

pub fn handles(action: &str) -> bool {
    matches!(
        action,
        "test" | "share" | "unshare" | "shares" | "export" | "import"
    )
}

pub fn run(home: Option<&str>, a: Args) -> Result<()> {
    match a.action.as_str() {
        "test" => test(home, &a),
        "share" => share(home, &a),
        "unshare" => unshare(home, &a),
        "shares" => {
            let lines = share_footer(home);
            if lines.is_empty() {
                println!("No databases are shared between sites. Share one with `paddock db share <owner> --with <site>`.");
            }
            for l in lines {
                println!("{l}");
            }
            Ok(())
        }
        "export" => export(home, &a),
        "import" => import(home, &a),
        other => bail!("unknown db action `{other}`"),
    }
}

// ---------------------------------------------------------------- plumbing

struct Src {
    site: String,
    path: PathBuf,
    /// The site's database as `snapshot::detect_db` sees it.
    db: String,
    family: &'static str,
    svc: ServiceInfo,
    sql: Sql,
    /// The site's database follows its git branch (`paddock db attach`).
    branch_aware: bool,
}

fn services(home: Option<&str>) -> Result<Vec<ServiceInfo>> {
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

fn sql_of(s: &ServiceInfo) -> Option<Sql> {
    catalog::find(&s.engine).and_then(|d| d.sql)
}

fn resolve(home: Option<&str>, site: &str) -> Result<Src> {
    let t = backup::target(home, Some(site))?;
    let db = t.db.clone().with_context(|| {
        format!(
            "`{}` has no database in its .env (DB_CONNECTION / DB_DATABASE)",
            t.name
        )
    })?;
    let family = match db.engine.as_str() {
        "postgres" => "postgres",
        "mysql" => "mysql",
        "sqlite" => bail!(
            "`{}` uses SQLite, which is just a file: copy it (or `paddock snapshot create`)",
            t.name
        ),
        e => bail!("unsupported database engine `{e}`"),
    };
    let cfg = LocalConfig::load(&paddock_core::paths::local_config(home)?)?;
    let branch_aware = cfg.links.get(&t.name).is_some_and(|l| l.database.is_some());
    let want = db
        .port
        .unwrap_or(if family == "postgres" { 5432 } else { 3306 });
    let svc = services(home)?
        .into_iter()
        .find(|s| s.running && d::engine_family(&s.engine) == Some(family) && s.port == want)
        .with_context(|| {
            format!(
                "no running {family} service on port {want} for `{}` (see `paddock services`)",
                t.name
            )
        })?;
    let sql = sql_of(&svc).context("not a SQL service")?;
    Ok(Src {
        path: t.path,
        site: t.name,
        db: db.name,
        family,
        svc,
        sql,
        branch_aware,
    })
}

fn exec(home: Option<&str>, s: &Src, db: &str, sql: &str, write: bool) -> Result<dbbrowse::Table> {
    dbbrowse::run_sql(home, &s.svc.name, db, sql, write)
}

/// A `Request::Db` verb against the site's service.
fn dbop(
    home: Option<&str>,
    s: &Src,
    action: &str,
    name: Option<&str>,
    file: Option<&Path>,
) -> Result<Vec<String>> {
    let req = Request::Db {
        action: action.into(),
        engine: s.svc.engine.clone(),
        name: name.map(str::to_string),
        port: Some(s.svc.port),
        file: file.map(|f| f.to_string_lossy().into_owned()),
    };
    match daemon::call(req, home)? {
        Response::Lines { lines } => Ok(lines),
        Response::Message { text } => Ok(vec![text]),
        Response::Error { message } if message.contains("unknown db action") => {
            bail!("{message} - the running daemon predates this feature; restart it (`paddock daemon restart`)")
        }
        Response::Error { message } => bail!("{message}"),
        other => bail!("unexpected daemon response: {other:?}"),
    }
}

fn existing_dbs(home: Option<&str>, s: &Src) -> Result<Vec<String>> {
    Ok(dbop(home, s, "list", None, None)?
        .into_iter()
        .map(|l| l.trim().to_string())
        .collect())
}

/// A private scratch directory that is removed on drop.
struct Scratch(PathBuf);
impl Scratch {
    fn new(tag: &str) -> Result<Scratch> {
        let p = std::env::temp_dir().join(format!(
            "paddock-{tag}-{}-{}",
            std::process::id(),
            snapshot::now_unix()
        ));
        std::fs::create_dir_all(&p)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(Scratch(p))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Copy `src` into the new database `dst`. `dst` must be a test database or an
/// export scratch database: nothing else is ever dropped or overwritten here.
/// Postgres with data takes the fast `CREATE DATABASE ... TEMPLATE` path when
/// nothing else is connected to the source; everything else is dump + restore.
fn clone_db(
    home: Option<&str>,
    s: &Src,
    src: &str,
    dst: &str,
    with_data: bool,
) -> Result<&'static str> {
    if !d::is_test_db(dst) && !d::is_export_tmp(dst) {
        bail!("{}", d::require_test_db(dst).unwrap_err());
    }
    if dst == src {
        bail!("refusing to clone `{src}` onto itself");
    }
    dbop(home, s, "drop-scratch", Some(dst), None)?;
    if s.sql == Sql::Postgres && with_data {
        let sql = format!("CREATE DATABASE \"{dst}\" TEMPLATE \"{src}\"");
        if exec(home, s, "postgres", &sql, true).is_ok() {
            return Ok("template copy");
        }
        // Source busy (open connections) or too slow: fall back to a dump.
        let _ = dbop(home, s, "drop-scratch", Some(dst), None);
    }
    let tmp = Scratch::new("clone")?;
    let dump = tmp.0.join("clone.sql");
    dbop(
        home,
        s,
        if with_data { "backup" } else { "backup-schema" },
        Some(src),
        Some(&dump),
    )?;
    dbop(home, s, "create", Some(dst), None)?;
    if let Err(e) = dbop(home, s, "restore-scratch", Some(dst), Some(&dump)) {
        let _ = dbop(home, s, "drop-scratch", Some(dst), None);
        return Err(e);
    }
    Ok(if with_data {
        "dump and restore"
    } else {
        "schema dump and restore"
    })
}

fn print_snippets(s: &Src, db: &str) {
    let Some(def) = catalog::find(&s.svc.engine) else {
        return;
    };
    for (label, text) in d::test_snippets(def, s.svc.port, db) {
        println!("\n# {label}");
        println!("{text}");
    }
    // A site that configures only DATABASE_URL: its own URL pointed at the test database.
    let env = std::fs::read_to_string(s.path.join(".env")).map(|t| EnvFile::parse(&t));
    if let Some((key, u)) = env
        .ok()
        .and_then(|e| paddock_core::dburl::from_env(|k| e.get(k)))
    {
        println!("\n# This site's .env ({key})");
        println!("{key}={}", u.with_database(db).render());
    }
}

// -------------------------------------------------------------------- test

fn test(home: Option<&str>, a: &Args) -> Result<()> {
    let site = a.name.as_deref().context("usage: paddock db test <site> [create|refresh|drop|list|env] [--token N | --workers N] [--data]")?;
    let s = resolve(home, site)?;
    let verb = a.verb.as_deref().unwrap_or("create");
    let token = a
        .token
        .clone()
        .or_else(|| std::env::var("TEST_TOKEN").ok())
        .filter(|t| !t.trim().is_empty());
    let names = match (a.workers, &token) {
        (Some(n), _) => d::worker_names(&s.db, n),
        (None, t) => d::test_db_name(&s.db, t.as_deref()).map(|n| vec![n]),
    }
    .map_err(|e| anyhow!(e))?;
    for n in &names {
        d::require_test_db(n).map_err(|e| anyhow!(e))?;
    }
    let exist = existing_dbs(home, &s)?;
    match verb {
        "create" | "refresh" => {
            let refresh = verb == "refresh";
            for n in &names {
                if !refresh && exist.contains(n) {
                    println!(
                        "`{n}` already exists (use `paddock db test {site} refresh` to reset it)."
                    );
                    continue;
                }
                let t0 = Instant::now();
                let how = clone_db(home, &s, &s.db, n, a.data)?;
                println!(
                    "{} `{n}` from `{}` ({how}, {}, {:.1}s).",
                    if refresh { "Refreshed" } else { "Created" },
                    s.db,
                    if a.data {
                        "schema and data"
                    } else {
                        "schema only"
                    },
                    t0.elapsed().as_secs_f32()
                );
            }
            print_snippets(&s, &names[0]);
            if names.len() > 1 {
                println!("\n# Parallel: worker N uses {}_test_N; most runners hand it to you as TEST_TOKEN.", s.db);
            }
        }
        "drop" => {
            let mut n_dropped = 0;
            for n in names.iter().filter(|n| exist.contains(*n)) {
                d::require_test_db(n).map_err(|e| anyhow!(e))?;
                dbop(home, &s, "drop-scratch", Some(n), None)?;
                println!("Dropped `{n}`.");
                n_dropped += 1;
            }
            if n_dropped == 0 {
                println!("Nothing to drop: {} not found.", names.join(", "));
            }
        }
        "list" => {
            let mine: Vec<_> = exist
                .iter()
                .filter(|e| d::is_test_db(e) && d::test_base(e) == Some(s.db.as_str()))
                .collect();
            if mine.is_empty() {
                println!(
                    "No test databases for `{}`. Create one with `paddock db test {site}`.",
                    s.db
                );
            }
            for n in mine {
                println!("{n}");
            }
        }
        "env" => print_snippets(&s, &names[0]),
        other => bail!("unknown verb `{other}`: use create, refresh, drop, list or env"),
    }
    Ok(())
}

// ------------------------------------------------------------------- share

fn env_of(dir: &Path) -> Result<(PathBuf, EnvFile)> {
    let p = dir.join(".env");
    let text = std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))?;
    Ok((p, EnvFile::parse(&text)))
}

fn write_env(path: &Path, env: &EnvFile) -> Result<()> {
    cliwire::backup_private(path, &path.with_file_name(".env.paddock.bak"))?;
    cliwire::write_preserving_mode(path, env.render().as_bytes())
}

fn share(home: Option<&str>, a: &Args) -> Result<()> {
    let owner = a.name.as_deref().zip(a.with.as_deref());
    let (owner, sharer) =
        owner.context("usage: paddock db share <owner-site> --with <other-site>")?;
    let o = backup::target(home, Some(owner))?;
    let t = backup::target(home, Some(sharer))?;
    let db =
        o.db.clone()
            .with_context(|| format!("`{}` has no database in its .env", o.name))?;
    if db.engine == "sqlite" {
        bail!("`{}` uses SQLite; sites can't share a file safely", o.name);
    }
    if d::is_test_db(&db.name) {
        bail!("`{}` is a test database; share the real one", db.name);
    }
    let (_, owner_env) = env_of(&o.path)?;
    let (sharer_path, mut sharer_env) = env_of(&t.path)?;
    // The keys the sharer will get: the owner's own values, defaults for the rest. A sharer
    // that only has DATABASE_URL gets just that key rewritten.
    let want = d::share_edits(
        |k| owner_env.get(k),
        |k| sharer_env.get(k),
        &db.engine,
        db.port,
    );
    let keys: Vec<&str> = if want
        .iter()
        .all(|(k, _)| d::SHARE_KEYS.contains(&k.as_str()))
    {
        d::SHARE_KEYS.to_vec()
    } else {
        want.iter().map(|(k, _)| k.as_str()).collect()
    };
    let prev = keys
        .iter()
        .map(|k| (k.to_string(), sharer_env.get(k)))
        .collect();
    let mut shares = Shares::load(home);
    let link = ShareLink {
        sharer: t.name.clone(),
        owner: o.name.clone(),
        engine: db.engine.clone(),
        port: db.port,
        database: db.name.clone(),
        prev,
        since: snapshot::rfc3339(snapshot::now_unix()),
    };
    shares.add(link).map_err(|e| anyhow!(e))?;
    println!(
        "{} will use {}'s database `{}` ({}):",
        t.name, o.name, db.name, db.engine
    );
    for (k, v) in &want {
        let old = sharer_env.get(k);
        println!(
            "  {k}={}   (was {})",
            wire::mask(k, v),
            old.map(|x| wire::mask(k, &x))
                .unwrap_or_else(|| "unset".into())
        );
        sharer_env.set(k, v);
    }
    write_env(&sharer_path, &sharer_env)?;
    shares.save(home)?;
    println!("Shared. Nothing was copied: both sites read and write the same tables. Undo with `paddock db unshare {}`.", t.name);
    let cfg = LocalConfig::load(&paddock_core::paths::local_config(home)?)?;
    if cfg.links.get(&o.name).is_some_and(|l| l.database.is_some()) {
        println!("warning: {}", d::BRANCH_WARNING);
    }
    Ok(())
}

fn unshare(home: Option<&str>, a: &Args) -> Result<()> {
    let site = a
        .name
        .as_deref()
        .context("usage: paddock db unshare <site-that-shares>")?;
    let mut shares = Shares::load(home);
    let link = shares.remove(&site.to_lowercase()).with_context(|| {
        format!("`{site}` does not share anyone's database (see `paddock db shares`)")
    })?;
    let t = backup::target(home, Some(site))?;
    let (path, mut env) = env_of(&t.path)?;
    for (k, v) in &link.prev {
        match v {
            Some(v) => env.set(k, v),
            None => env.remove(k),
        }
    }
    write_env(&path, &env)?;
    shares.save(home)?;
    println!(
        "`{}` uses its own database again; `{}`'s database `{}` is untouched.",
        link.sharer, link.owner, link.database
    );
    Ok(())
}

/// Lines `paddock db list` appends: who shares what.
pub fn share_footer(home: Option<&str>) -> Vec<String> {
    let shares = Shares::load(home);
    if shares.links.is_empty() {
        return Vec::new();
    }
    let cfg = paddock_core::paths::local_config(home)
        .ok()
        .and_then(|p| LocalConfig::load(&p).ok());
    let aware = |site: &str| {
        cfg.as_ref()
            .is_some_and(|c| c.links.get(site).is_some_and(|l| l.database.is_some()))
    };
    d::share_lines(&shares, &aware)
}

// ------------------------------------------------------------------ export

fn tables_of(home: Option<&str>, s: &Src, db: &str, with_data: bool) -> Result<Vec<TableCount>> {
    let names: Vec<(String, String)> = exec(home, s, db, &d::tables_sql(s.sql), false)?
        .rows
        .into_iter()
        .filter_map(|r| {
            let mut it = r.into_iter();
            Some((it.next()??, it.next()??))
        })
        .collect();
    let mut out = Vec::new();
    for (schema, table) in names.into_iter().take(500) {
        let n = d::table_label(s.sql, Some(&schema), &table);
        let rows = if with_data {
            let q = d::qualified(s.sql, Some(&schema), &table)
                .with_context(|| format!("invalid table name `{n}`"))?;
            exec(home, s, db, &format!("SELECT COUNT(*) FROM {q}"), false)?
                .rows
                .first()
                .and_then(|r| r.first().cloned().flatten())
                .and_then(|v| v.parse().ok())
                .unwrap_or(0)
        } else {
            0
        };
        out.push(TableCount { name: n, rows });
    }
    Ok(out)
}

/// Redact the secret-looking columns of `db` (a scratch copy). Returns column labels
/// (`schema.table.column` on Postgres, `table.column` on MySQL).
fn redact_db(home: Option<&str>, s: &Src, db: &str) -> Result<Vec<String>> {
    let cols: Vec<d::Col> = exec(home, s, db, &d::text_columns_sql(s.sql), false)?
        .rows
        .into_iter()
        .filter_map(|r| {
            let mut it = r.into_iter();
            Some(d::Col {
                schema: it.next()?,
                table: it.next()??,
                column: it.next()??,
                max_len: it.next().flatten().and_then(|v| v.parse().ok()),
            })
        })
        .collect();
    let mut done = Vec::new();
    for (label, update) in d::redact_plan(s.sql, &cols) {
        exec(home, s, db, &update, true).with_context(|| format!("redacting {label}"))?;
        done.push(label);
    }
    // Refuse to ship a secret-looking column the plan could not scrub (another schema, an
    // unusual type): better a failed export than a silently leaky bundle.
    let all: Vec<(String, String, String)> = exec(home, s, db, &d::all_columns_sql(s.sql), false)?
        .rows
        .into_iter()
        .filter_map(|r| {
            let mut it = r.into_iter();
            Some((it.next()??, it.next()??, it.next()??))
        })
        .collect();
    let missed = d::uncovered_secrets(s.sql, &all, &done);
    if !missed.is_empty() {
        bail!("cannot redact {}: unsupported schema or column type. Export with --no-data, or rename/clear the column first", missed.join(", "));
    }
    Ok(done)
}

fn export(home: Option<&str>, a: &Args) -> Result<()> {
    let site = a
        .name
        .as_deref()
        .context("usage: paddock db export <site> [--no-data] [--redact] [--file out.paddockdb]")?;
    let s = resolve(home, site)?;
    if d::is_test_db(&s.db) {
        bail!("`{}` is a test database; export the real one", s.db);
    }
    let with_data = !a.no_data;
    let stage = Scratch::new("export")?;
    let dump = stage.0.join(d::DUMP_FILE);
    let mut redacted_columns = Vec::new();
    // The database the counts and the dump come from: the live one, or a
    // scratch copy with the secrets scrubbed (the live data is never changed).
    let (from, scratch) = if a.redact && with_data {
        let tmp = format!("{}{}", d::EXPORT_TMP_PREFIX, snapshot::now_unix());
        clone_db(home, &s, &s.db, &tmp, true)?;
        (tmp.clone(), Some(tmp))
    } else {
        (s.db.clone(), None)
    };
    let result = (|| -> Result<Vec<TableCount>> {
        if scratch.is_some() {
            redacted_columns = redact_db(home, &s, &from)?;
        }
        dbop(
            home,
            &s,
            if with_data { "backup" } else { "backup-schema" },
            Some(&from),
            Some(&dump),
        )?;
        tables_of(home, &s, &from, with_data)
    })();
    if let Some(tmp) = &scratch {
        if d::is_export_tmp(tmp) {
            let _ = dbop(home, &s, "drop-scratch", Some(tmp), None);
        }
    }
    let tables = result?;
    if a.redact && !with_data {
        println!("note: --no-data has no rows to redact.");
    }
    let m = BundleManifest {
        format: d::BUNDLE_FORMAT,
        engine: s.family.into(),
        version: s.svc.version.clone(),
        database: s.db.clone(),
        site: Some(s.site.clone()),
        created: snapshot::rfc3339(snapshot::now_unix()),
        data: with_data,
        redacted: scratch.is_some(),
        redacted_columns,
        tables,
        dump_sha256: snapshot::sha256_file(&dump).map_err(|e| anyhow!(e))?,
    };
    std::fs::write(
        stage.0.join(d::MANIFEST_FILE),
        serde_json::to_string_pretty(&m)?,
    )?;
    let out = match &a.file {
        Some(f) => PathBuf::from(f),
        None => {
            let stamp: String = snapshot::rfc3339(snapshot::now_unix())
                .chars()
                .filter(char::is_ascii_digit)
                .take(14)
                .collect();
            std::env::current_dir()?.join(format!("{}-{stamp}.{}", s.db, d::BUNDLE_EXT))
        }
    };
    if out.exists() {
        bail!("{} already exists; pick another --file", out.display());
    }
    tar(&[
        "-czf",
        &out.to_string_lossy(),
        "-C",
        &stage.0.to_string_lossy(),
        d::MANIFEST_FILE,
        d::DUMP_FILE,
    ])?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o600));
    }
    let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
    let rows: u64 = m.tables.iter().map(|t| t.rows).sum();
    println!(
        "Exported `{}` to {} ({} KB, {} table(s){}).",
        s.db,
        out.display(),
        size / 1024,
        m.tables.len(),
        if with_data {
            format!(", {rows} row(s)")
        } else {
            ", schema only".into()
        }
    );
    if m.redacted {
        println!(
            "Redacted {} column(s): {}",
            m.redacted_columns.len(),
            m.redacted_columns.join(", ")
        );
    } else if with_data {
        println!("warning: this bundle holds real data (passwords, emails...). Re-export with --redact before sending it to anyone.");
    }
    println!("Send it any way you like (file share, AirDrop, chat); the recipient runs `paddock db import {} --site <site>`.", out.file_name().unwrap_or_default().to_string_lossy());
    Ok(())
}

fn tar(args: &[&str]) -> Result<String> {
    let out = Command::new("tar")
        .args(args)
        .output()
        .context("running tar")?;
    if !out.status.success() {
        bail!(
            "tar failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

// ------------------------------------------------------------------ import

fn confirm(db: &str) -> Result<()> {
    use std::io::{BufRead, IsTerminal, Write};
    if !std::io::stdin().is_terminal() {
        bail!("this replaces `{db}`; run it in a terminal or pass --yes");
    }
    print!("Type the database name `{db}` to continue: ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    if line.trim() != db {
        bail!("not confirmed; nothing changed");
    }
    Ok(())
}

fn import(home: Option<&str>, a: &Args) -> Result<()> {
    let bundle = a
        .name
        .as_deref()
        .context("usage: paddock db import <bundle.paddockdb> --site <site> [--yes]")?;
    let site = a
        .site
        .as_deref()
        .context("--site <site> is required: the site whose database is replaced")?;
    let bundle = PathBuf::from(bundle);
    if !bundle.is_file() {
        bail!("{} is not a file", bundle.display());
    }
    // Look inside before extracting a byte, then extract into a fresh private dir.
    d::check_tar_listing(&tar(&["-tzf", &bundle.to_string_lossy()])?).map_err(|e| anyhow!(e))?;
    let stage = Scratch::new("import")?;
    tar(&[
        "-xzf",
        &bundle.to_string_lossy(),
        "-C",
        &stage.0.to_string_lossy(),
        "--no-same-owner",
    ])?;
    let (mf, dump) = (stage.0.join(d::MANIFEST_FILE), stage.0.join(d::DUMP_FILE));
    for f in [&mf, &dump] {
        let meta = std::fs::symlink_metadata(f)
            .with_context(|| format!("{} missing from the bundle", f.display()))?;
        if !meta.is_file() {
            bail!(
                "the bundle's {} is not a regular file",
                f.file_name().unwrap_or_default().to_string_lossy()
            );
        }
    }
    if std::fs::metadata(&mf)?.len() > 4 << 20 {
        bail!("manifest is implausibly large");
    }
    let m: BundleManifest =
        serde_json::from_slice(&std::fs::read(&mf)?).context("reading the bundle's manifest")?;
    if m.format > d::BUNDLE_FORMAT {
        bail!(
            "bundle format {} is newer than this paddock understands ({}); update paddock",
            m.format,
            d::BUNDLE_FORMAT
        );
    }
    if snapshot::sha256_file(&dump).map_err(|e| anyhow!(e))? != m.dump_sha256 {
        bail!(
            "the dump does not match the manifest's checksum: the bundle is corrupt or was altered"
        );
    }
    let s = resolve(home, site)?;
    if d::engine_family(&m.engine) != Some(s.family) {
        bail!(
            "the bundle is {} but `{}` uses {}",
            m.engine,
            s.site,
            s.family
        );
    }
    if d::is_test_db(&s.db) {
        bail!(
            "`{}` is a test database; import into the site's real database",
            s.db
        );
    }
    if !a.trust {
        let f = std::fs::File::open(&dump)?;
        d::scan_dump(std::io::BufReader::new(f)).map_err(|e| {
            anyhow!("{e}. This is not plain SQL data; if you trust the sender, re-run with --trust")
        })?;
    }
    println!(
        "Bundle: `{}` from {} ({} {}), {} table(s), {}{}.",
        m.database,
        m.site.as_deref().unwrap_or("?"),
        m.engine,
        m.version,
        m.tables.len(),
        if m.data { "with data" } else { "schema only" },
        if m.redacted { ", redacted" } else { "" }
    );
    println!(
        "This REPLACES everything in `{}` (service {} :{}) used by `{}`.",
        s.db, s.svc.name, s.svc.port, s.site
    );
    if s.branch_aware {
        println!(
            "note: `{}` is branch-aware; only the checked-out branch's database is replaced.",
            s.site
        );
    }
    if !a.yes {
        confirm(&s.db)?;
    }
    let snap = backup::pre_import_snapshot(home, &s.site)
        .context("taking the safety snapshot (nothing was changed)")?;
    println!(
        "Safety snapshot {snap} taken. Restore it with `paddock snapshot restore {} {snap}`.",
        s.site
    );
    let exists = existing_dbs(home, &s)?.contains(&s.db);
    if !exists {
        dbop(home, &s, "create", Some(&s.db), None)?;
    }
    if s.sql == Sql::Postgres {
        dbop(home, &s, "restore-swap", Some(&s.db), Some(&dump))?;
    } else {
        // MySQL has no swap: start from an empty database so no old table survives.
        dbop(home, &s, "drop", Some(&s.db), None)?;
        dbop(home, &s, "create", Some(&s.db), None)?;
        dbop(home, &s, "restore", Some(&s.db), Some(&dump))?;
    }
    println!("Imported into `{}`.", s.db);
    Ok(())
}
