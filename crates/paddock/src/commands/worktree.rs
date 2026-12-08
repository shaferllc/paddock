//! `paddock worktree` — serve each git worktree of a linked site as its own site.
//!
//! `paddock worktree add feat/login` creates a git worktree for the branch, links it
//! as `feat-login.<site>` (so it answers on `feat-login.<site>.test`), copies the
//! parent's `.env` with `APP_URL` pointed at the new host, and inherits the
//! parent's PHP version and HTTPS setting. `--db` decides what it does about the
//! database: share the parent's, clone it, or start empty.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use paddock_core::ipc::{Request, Response, SiteInfo};
use paddock_core::worktree::{self, EnvEdit};

use crate::daemon;

/// How a new worktree's database relates to its parent's.
#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum DbMode {
    /// Use the parent's database as-is (the default; `.env` is untouched).
    Shared,
    /// A new database cloned from the parent's current data.
    Copy,
    /// A new, empty database (run your migrations).
    Fresh,
}

/// Everything about the site a worktree hangs off.
struct Parent {
    site: SiteInfo,
    root: PathBuf,
    tld: String,
    http_port: u16,
}

pub(crate) fn fetch_sites(home: Option<&str>) -> Result<(Vec<SiteInfo>, u16, String)> {
    match daemon::call(Request::ListSites, home)? {
        Response::Sites {
            sites,
            http_port,
            tld,
        } => Ok((sites, http_port, tld)),
        Response::Error { message } => bail!("daemon error: {message}"),
        other => bail!("unexpected daemon response: {other:?}"),
    }
}

pub(crate) fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .context("running git (is it installed?)")?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// The main worktree's root for whatever checkout `dir` is in (a linked worktree
/// resolves to the repository it was added from).
fn main_root(dir: &Path) -> Result<PathBuf> {
    let common = git(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let common = PathBuf::from(common);
    if common.file_name().and_then(|n| n.to_str()) != Some(".git") {
        bail!(
            "{} isn't in a regular (non-bare) git repository",
            dir.display()
        );
    }
    Ok(common.parent().map(Path::to_path_buf).unwrap_or(common))
}

fn same_dir(a: &Path, b: &str) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

fn parent_of(home: Option<&str>, site: Option<String>) -> Result<Parent> {
    let (sites, http_port, tld) = fetch_sites(home)?;
    let found = match site {
        Some(name) => {
            let name = name.to_lowercase();
            sites
                .into_iter()
                .find(|s| s.name == name && s.source != "proxy")
                .with_context(|| format!("no local site named `{name}` (see `paddock sites`)"))?
        }
        None => {
            let cwd = std::env::current_dir().context("resolving current directory")?;
            let root = main_root(&cwd)?;
            sites
                .into_iter()
                .find(|s| s.source != "proxy" && same_dir(&root, &s.path))
                .with_context(|| {
                    format!(
                        "{} isn't a paddock site — `paddock link {}` first, or pass --site",
                        root.display(),
                        root.display()
                    )
                })?
        }
    };
    let root = main_root(Path::new(&found.path))?;
    Ok(Parent {
        site: found,
        root,
        tld,
        http_port,
    })
}

fn say(resp: Response) -> Result<()> {
    match resp {
        Response::Message { text } => {
            println!("{text}");
            Ok(())
        }
        Response::Ok => Ok(()),
        Response::Error { message } => bail!("daemon error: {message}"),
        other => bail!("unexpected daemon response: {other:?}"),
    }
}

// ----------------------------------------------------------------------- add

pub fn add(
    home: Option<&str>,
    branch: String,
    site: Option<String>,
    base: Option<String>,
    path: Option<String>,
    db: DbMode,
    open: bool,
) -> Result<()> {
    let p = parent_of(home, site)?;
    let parent_name = p.site.name.clone();
    let name = worktree::site_name(&branch, &parent_name);
    let host = format!("{name}.{}", p.tld);

    // Refuse to reuse a name that already points somewhere else — `feat/x` and
    // `feat-x` share a slug.
    let (sites, _, _) = fetch_sites(home)?;
    if let Some(existing) = sites.iter().find(|s| s.name == name) {
        bail!(
            "site `{name}` already exists ({}). Another branch with the same slug, or this worktree is already added.",
            existing.path
        );
    }

    let dest = match path {
        Some(p) => PathBuf::from(p),
        None => worktree::default_path(
            &paddock_core::paths::paddock_dir(home)?,
            &parent_name,
            &branch,
        ),
    };
    if dest.exists() {
        bail!("{} already exists — pass --path elsewhere", dest.display());
    }

    // Resolve the database plan before touching git so a bad .env fails early.
    let plan = if db == DbMode::Shared {
        None
    } else {
        Some(db_plan(&p, &branch)?)
    };

    // 1. The git worktree itself.
    if let Some(parent_dir) = dest.parent() {
        std::fs::create_dir_all(parent_dir)
            .with_context(|| format!("creating {}", parent_dir.display()))?;
    }
    let dest_s = dest.to_string_lossy().into_owned();
    let exists = Command::new("git")
        .arg("-C")
        .arg(&p.root)
        .args([
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if exists {
        if base.is_some() {
            eprintln!("note: branch `{branch}` already exists, so --base is ignored.");
        }
        git(&p.root, &["worktree", "add", &dest_s, &branch])?;
    } else {
        let mut args = vec!["worktree", "add", "-b", &branch, &dest_s];
        if let Some(b) = base.as_deref() {
            args.push(b);
        }
        git(&p.root, &args)?;
    }
    println!("Created worktree for `{branch}` at {}", dest.display());

    // 2. The database.
    let mut edits = vec![EnvEdit {
        key: "APP_URL",
        value: worktree::app_url(&host, p.site.secure, p.http_port),
        append: true,
    }];
    if let Some(plan) = &plan {
        provision_db(home, plan, db)?;
        edits.push(EnvEdit {
            key: "DB_DATABASE",
            value: plan.new_name.clone(),
            append: false,
        });
    }

    // 3. The .env.
    write_env(&p.root, &dest, &edits)?;

    // 4. The site.
    say(daemon::call(
        Request::Link {
            name: Some(name.clone()),
            path: dest_s,
        },
        home,
    )?)?;
    if let Some(v) = &p.site.php {
        say(daemon::call(
            Request::UsePhp {
                version: v.clone(),
                site: Some(name.clone()),
            },
            home,
        )?)?;
    }
    if p.site.secure {
        say(daemon::call(
            Request::Secure {
                name: name.clone(),
                secure: true,
            },
            home,
        )?)?;
    }

    let url = if p.site.secure {
        format!("https://{host}")
    } else {
        worktree::app_url(&host, false, p.http_port)
    };
    println!("Serving {url}");
    if open {
        super::local::open_in_browser(&url)?;
    }
    Ok(())
}

/// Copy the parent's `.env` into the worktree with `edits` applied. Never
/// overwrites a `.env` the worktree already has.
fn write_env(root: &Path, dest: &Path, edits: &[EnvEdit]) -> Result<()> {
    let target = dest.join(".env");
    if target.exists() {
        println!("Left the worktree's existing .env alone — set APP_URL yourself.");
        return Ok(());
    }
    let Some(source) = [".env", ".env.example"]
        .iter()
        .map(|f| root.join(f))
        .find(|f| f.is_file())
    else {
        println!("No .env in {} to copy.", root.display());
        return Ok(());
    };
    let text = std::fs::read_to_string(&source)
        .with_context(|| format!("reading {}", source.display()))?;
    // create_new: never follow a pre-planted file/symlink; start 0600, then match the source's mode.
    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let mut f = opts
            .open(&target)
            .with_context(|| format!("creating {}", target.display()))?;
        if let Ok(m) = std::fs::metadata(&source) {
            let _ = f.set_permissions(m.permissions());
        }
        f.write_all(worktree::rewrite_env(&text, edits).as_bytes())
            .with_context(|| format!("writing {}", target.display()))?;
    }
    println!(
        "Wrote {} (from {})",
        target.display(),
        source
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(".env")
    );
    Ok(())
}

// ------------------------------------------------------------------ database

struct DbPlan {
    engine: &'static str,
    port: Option<u16>,
    base: String,
    new_name: String,
}

fn env_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let l = l.trim();
        let rest = l.strip_prefix(key)?.trim_start().strip_prefix('=')?;
        let v = rest.trim().trim_matches(|c| c == '"' || c == '\'');
        (!v.is_empty()).then(|| v.to_string())
    })
}

fn db_plan(p: &Parent, branch: &str) -> Result<DbPlan> {
    let env = std::fs::read_to_string(p.root.join(".env")).with_context(|| {
        format!(
            "--db copy/fresh needs {}/.env (with DB_DATABASE)",
            p.root.display()
        )
    })?;
    let base = paddock_core::branchdb::env_database(&p.root)
        .context("no DB_DATABASE in the project's .env — nothing to copy from; use --db shared")?;
    let engine = match env_value(&env, "DB_CONNECTION").as_deref() {
        Some("pgsql" | "postgres" | "postgresql") => "postgres",
        Some("mysql" | "mariadb") => "mysql",
        other => bail!(
            "--db copy/fresh supports Postgres and MySQL, not DB_CONNECTION={}",
            other.unwrap_or("(unset)")
        ),
    };
    if !base.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        bail!("DB_DATABASE `{base}` has characters paddock's database verbs reject (letters, digits, `_` only)");
    }
    let new_name = worktree::worktree_db_name(&base, branch);
    if new_name == base {
        bail!("the worktree's database name would equal the parent's (`{base}`)");
    }
    let port = env_value(&env, "DB_PORT").and_then(|v| v.parse().ok());
    Ok(DbPlan {
        engine,
        port,
        base,
        new_name,
    })
}

fn db_req(
    home: Option<&str>,
    action: &str,
    plan: &DbPlan,
    name: &str,
    file: Option<String>,
) -> Result<Response> {
    daemon::call(
        Request::Db {
            action: action.into(),
            engine: plan.engine.into(),
            name: Some(name.into()),
            port: plan.port,
            file,
        },
        home,
    )
}

fn db_exists(home: Option<&str>, plan: &DbPlan, name: &str) -> Result<bool> {
    match db_req(home, "list", plan, name, None)? {
        Response::Lines { lines } => Ok(lines.iter().any(|l| l.trim() == name)),
        Response::Error { message } => bail!("{message}"),
        other => bail!("unexpected daemon response: {other:?}"),
    }
}

fn provision_db(home: Option<&str>, plan: &DbPlan, mode: DbMode) -> Result<()> {
    if db_exists(home, plan, &plan.new_name)? {
        println!(
            "Database `{}` already exists — pointing the worktree at it.",
            plan.new_name
        );
        return Ok(());
    }
    match mode {
        DbMode::Shared => Ok(()),
        DbMode::Fresh => say(db_req(home, "create", plan, &plan.new_name, None)?),
        DbMode::Copy => {
            // Private 0700 dir under ~/.paddock, not the world-writable system temp dir.
            let tmp_dir = paddock_core::paths::paddock_dir(None)?.join("tmp");
            std::fs::create_dir_all(&tmp_dir)?;
            #[cfg(unix)]
            std::fs::set_permissions(
                &tmp_dir,
                std::os::unix::fs::PermissionsExt::from_mode(0o700),
            )?;
            let dump = tmp_dir.join(format!(
                "worktree-{}-{}.sql",
                std::process::id(),
                plan.new_name
            ));
            let dump_s = dump.to_string_lossy().into_owned();
            let result = (|| {
                say(db_req(
                    home,
                    "backup",
                    plan,
                    &plan.base,
                    Some(dump_s.clone()),
                )?)?;
                say(db_req(
                    home,
                    "restore",
                    plan,
                    &plan.new_name,
                    Some(dump_s.clone()),
                )?)
            })();
            let _ = std::fs::remove_file(&dump);
            result.with_context(|| format!("copying `{}` to `{}`", plan.base, plan.new_name))
        }
    }
}

// ---------------------------------------------------------------------- list

fn list_of(root: &Path) -> Result<Vec<worktree::Worktree>> {
    Ok(worktree::parse_porcelain(&git(
        root,
        &["worktree", "list", "--porcelain"],
    )?))
}

pub fn list(home: Option<&str>, site: Option<String>, json: bool) -> Result<()> {
    let p = parent_of(home, site)?;
    let (sites, http_port, _) = fetch_sites(home)?;
    let trees = list_of(&p.root)?;

    let rows: Vec<serde_json::Value> = trees
        .iter()
        .map(|w| {
            let main = w.path == p.root;
            let (name, url) = match (&w.branch, main) {
                (_, true) => (p.site.name.clone(), Some(p.site.url.clone())),
                (Some(b), false) => {
                    let n = worktree::site_name(b, &p.site.name);
                    let u = sites.iter().find(|s| s.name == n).map(|s| super::local::browser_url(s, http_port));
                    (n, u)
                }
                (None, false) => (String::new(), None),
            };
            serde_json::json!({
                "branch": w.branch, "path": w.path, "main": main,
                "site": (!name.is_empty() && url.is_some()).then_some(name), "url": url, "locked": w.locked,
            })
        })
        .collect();

    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }
    println!("{:<28} {:<42} PATH", "BRANCH", "URL");
    for r in &rows {
        let branch = r["branch"].as_str().unwrap_or("(detached)");
        let tag = if r["main"] == true { " *" } else { "" };
        println!(
            "{:<28} {:<42} {}",
            format!("{branch}{tag}"),
            r["url"].as_str().unwrap_or("— not linked"),
            r["path"].as_str().unwrap_or("")
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------- open

pub fn open(home: Option<&str>, branch: String, site: Option<String>) -> Result<()> {
    let p = parent_of(home, site)?;
    let name = worktree::site_name(&branch, &p.site.name);
    let (sites, http_port, _) = fetch_sites(home)?;
    let s = sites
        .iter()
        .find(|s| s.name == name)
        .with_context(|| format!("no worktree site `{name}` (see `paddock worktree list`)"))?;
    let url = super::local::browser_url(s, http_port);
    println!("Opening {url}");
    super::local::open_in_browser(&url)
}

// -------------------------------------------------------------------- remove

pub fn remove(
    home: Option<&str>,
    branch: String,
    site: Option<String>,
    force: bool,
    drop_db: bool,
) -> Result<()> {
    let p = parent_of(home, site)?;
    let name = worktree::site_name(&branch, &p.site.name);
    let tree = list_of(&p.root)?
        .into_iter()
        .find(|w| w.branch.as_deref() == Some(branch.as_str()) && w.path != p.root)
        .with_context(|| {
            format!("`{branch}` has no linked worktree (see `paddock worktree list`)")
        })?;

    // Read the worktree's database before its directory goes away.
    let wt_db = std::fs::read_to_string(tree.path.join(".env"))
        .ok()
        .and_then(|_| paddock_core::branchdb::env_database(&tree.path));
    let parent_db = paddock_core::branchdb::env_database(&p.root);

    let path_s = tree.path.to_string_lossy().into_owned();
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&path_s);
    git(&p.root, &args).context("(use --force for a worktree with uncommitted changes)")?;
    println!("Removed worktree {}", tree.path.display());

    let (sites, _, _) = fetch_sites(home)?;
    if sites.iter().any(|s| s.name == name) {
        say(daemon::call(Request::Unlink { name }, home)?)?;
    }

    match (wt_db, parent_db) {
        (Some(db), Some(parent)) if db != parent => {
            if drop_db {
                // Only ever drop a database this command would have created.
                if db != worktree::worktree_db_name(&parent, &branch) {
                    println!("Kept `{db}` — it isn't a database `paddock worktree add` made.");
                } else {
                    let plan = db_plan(&p, &branch)
                        .map_err(|e| anyhow::anyhow!("not dropping `{db}`: {e}"))?;
                    // Auto-snapshot hook (`paddock snapshot auto on`): data is about to be lost.
                    super::backup::auto_snapshot_before_drop(
                        home,
                        &p.site.name,
                        plan.engine,
                        plan.port,
                        &db,
                    )?;
                    say(db_req(home, "drop", &plan, &db, None)?)?;
                }
            } else {
                println!("Its database `{db}` was kept — `paddock worktree remove --drop-db` or `paddock db drop` removes it.");
            }
        }
        _ => {}
    }
    Ok(())
}

/// `paddock worktree auto on|off`.
pub fn auto(home: Option<&str>, site: Option<String>, on: bool) -> Result<()> {
    let site = super::queue::site_or_cwd(site)?;
    say(daemon::call(Request::SetWorktreeAuto { site, on }, home)?)
}
