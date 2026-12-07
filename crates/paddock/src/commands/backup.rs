//! `paddock snapshot | template | export | import-setup` — backups and portability.
//!
//! Snapshots and templates work from files on disk (SQLite needs no daemon);
//! Postgres/MySQL dumps and restores go through the daemon's `Db` verbs
//! (`backup`, `restore-swap`). `--json` is available on every verb for the GUI.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{anyhow, bail, Context, Result};
use paddock_core::config::{LocalConfig, ServicesConfig};
use paddock_core::ipc::{Request, Response};
use paddock_core::setup::{self, Action, ExportEnv, LocalState};
use paddock_core::snapshot::{self, DbOps, DbTarget, Settings};

use crate::cli::{SnapshotCmd, TemplateCmd};
use crate::daemon;

fn human(bytes: u64) -> String {
    if bytes >= 1 << 20 {
        format!("{:.1} MB", bytes as f64 / (1u64 << 20) as f64)
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

fn print_json(v: serde_json::Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(&v)?);
    Ok(())
}

// ----------------------------------------------------------------- sites

pub(crate) struct Target {
    pub name: String,
    pub path: PathBuf,
    pub db: Option<DbTarget>,
}

pub(crate) fn target(home: Option<&str>, name: Option<&str>) -> Result<Target> {
    let config = LocalConfig::load(&paddock_core::paths::local_config(home)?)?;
    let sites = paddock_core::sites::resolve(&config);
    let site = match name {
        Some(n) => sites
            .into_iter()
            .find(|s| s.name == n.to_lowercase())
            .with_context(|| format!("no site named `{n}` (see `paddock sites`)"))?,
        None => {
            let cwd = std::env::current_dir()?;
            sites
                .into_iter()
                .filter(|s| cwd.starts_with(&s.path))
                .max_by_key(|s| s.path.components().count())
                .context("not inside a site; pass the site name")?
        }
    };
    let link = config.links.get(&site.name);
    let db = snapshot::detect_db(
        &site.path,
        link.and_then(|l| l.database.as_deref()),
        link.and_then(|l| l.db_port),
    );
    Ok(Target {
        name: site.name,
        path: site.path,
        db,
    })
}

/// Database dump/restore over the daemon's IPC.
struct CliOps<'a> {
    home: Option<&'a str>,
}

impl CliOps<'_> {
    fn call(&self, action: &str, t: &DbTarget, file: &std::path::Path) -> Result<String, String> {
        let req = Request::Db {
            action: action.into(),
            engine: t.engine.clone(),
            name: Some(t.name.clone()),
            port: t.port,
            file: Some(file.to_string_lossy().into_owned()),
        };
        match daemon::call(req, self.home).map_err(|e| format!("{e:#}"))? {
            Response::Message { text } => Ok(text),
            Response::Error { message } if message.contains("unknown db action") => Err(format!(
                "{message} — the running daemon predates this feature; restart it (`paddock daemon restart`)"
            )),
            Response::Error { message } => Err(message),
            other => Err(format!("unexpected daemon response: {other:?}")),
        }
    }
}

impl DbOps for CliOps<'_> {
    fn dump(&self, t: &DbTarget, out: &std::path::Path) -> snapshot::Res<()> {
        self.call("backup", t, out).map(|_| ())
    }
    fn restore(&self, t: &DbTarget, dump: &std::path::Path) -> snapshot::Res<String> {
        self.call("restore-swap", t, dump)
    }
}

/// A labelled snapshot of `site` taken before something replaces its database
/// (`paddock db import`). Returns the snapshot id.
pub(crate) fn pre_import_snapshot(home: Option<&str>, site: &str) -> Result<String> {
    let root = paddock_core::paths::snapshots_dir(home)?;
    let t = target(home, Some(site))?;
    let m = snapshot::create(
        &root,
        &snapshot::Site {
            name: &t.name,
            project: &t.path,
            db: t.db.clone(),
        },
        &snapshot::CreateOpts {
            label: Some("pre-import"),
            include_storage: false,
            include_env: true,
            include_files: false,
            max_bytes: Settings::load(&root).max_dump_mb * 1024 * 1024,
            now_unix: snapshot::now_unix(),
        },
        &CliOps { home },
    )
    .map_err(|e| anyhow!(e))?;
    Ok(m.id)
}

fn manifest_json(m: &snapshot::Manifest) -> serde_json::Value {
    serde_json::json!({
        "id": m.id, "site": m.site, "label": m.label, "created": m.created,
        "size": m.total_size(), "compression": m.compression,
        "branch": m.branch, "head": m.head,
        "entries": m.entries.iter().map(|e| serde_json::json!({
            "kind": e.kind, "file": e.file, "size": e.size, "raw_size": e.raw_size,
            "sha256": e.sha256, "engine": e.engine, "db": e.db,
        })).collect::<Vec<_>>(),
        "notes": m.notes,
    })
}

// -------------------------------------------------------------- snapshot

pub fn snapshot(home: Option<&str>, cmd: SnapshotCmd, json: bool) -> Result<()> {
    let root = paddock_core::paths::snapshots_dir(home)?;
    let ops = CliOps { home };
    match cmd {
        SnapshotCmd::Create {
            site,
            label,
            storage,
            files,
            max_mb,
        } => {
            let t = target(home, site.as_deref())?;
            let m = snapshot::create(
                &root,
                &snapshot::Site {
                    name: &t.name,
                    project: &t.path,
                    db: t.db.clone(),
                },
                &snapshot::CreateOpts {
                    label: label.as_deref(),
                    include_storage: storage,
                    include_env: true,
                    include_files: files,
                    max_bytes: max_mb.unwrap_or(Settings::load(&root).max_dump_mb) * 1024 * 1024,
                    now_unix: snapshot::now_unix(),
                },
                &ops,
            )
            .map_err(|e| anyhow!(e))?;
            if json {
                return print_json(manifest_json(&m));
            }
            println!(
                "Snapshot {} of `{}` ({}, {} item(s)).",
                m.id,
                m.site,
                human(m.total_size()),
                m.entries.len()
            );
            for n in &m.notes {
                println!("  note: {n}");
            }
            Ok(())
        }
        SnapshotCmd::List { site } => {
            let sites = match site {
                Some(s) => vec![s],
                None => snapshot::sites_with_snapshots(&root),
            };
            let all: Vec<snapshot::Manifest> = sites
                .iter()
                .flat_map(|s| snapshot::list_site(&root, s))
                .collect();
            if json {
                return print_json(
                    serde_json::json!({ "snapshots": all.iter().map(manifest_json).collect::<Vec<_>>() }),
                );
            }
            if all.is_empty() {
                println!("No snapshots. Take one with `paddock snapshot create [site]`.");
            }
            for m in all {
                println!(
                    "{:<20} {:<44} {:>9}  {}",
                    m.site,
                    m.id,
                    human(m.total_size()),
                    m.entries
                        .iter()
                        .map(|e| format!("{:?}", e.kind).to_lowercase())
                        .collect::<Vec<_>>()
                        .join("+")
                );
            }
            Ok(())
        }
        SnapshotCmd::Restore {
            site,
            id,
            db_only,
            env_only,
            force,
            files,
            yes,
        } => {
            let t = target(home, Some(&site))?;
            let id = snapshot::resolve_id(&root, &t.name, id.as_deref().unwrap_or("latest"))
                .map_err(|e| anyhow!(e))?;
            confirm(
                &format!(
                    "Restore snapshot {id} into `{}`? This replaces its current {}. A `pre-restore` snapshot is taken first.",
                    t.name,
                    match (db_only, env_only, files) {
                        (_, true, _) => ".env",
                        (true, _, true) => "database and uncommitted files",
                        (true, _, _) => "database",
                        (_, _, true) => "database, .env and uncommitted files",
                        _ => "database and .env",
                    }
                ),
                yes,
            )?;
            let r = snapshot::restore(
                &root,
                &snapshot::Site {
                    name: &t.name,
                    project: &t.path,
                    db: t.db.clone(),
                },
                &id,
                &snapshot::RestoreOpts {
                    restore_db: !env_only,
                    restore_env: !db_only,
                    restore_files: files,
                    force,
                    now_unix: snapshot::now_unix(),
                },
                &ops,
            )
            .map_err(|e| anyhow!(e))?;
            if json {
                return print_json(
                    serde_json::json!({ "restored": id, "pre_restore": r.pre_restore, "messages": r.messages }),
                );
            }
            println!("Restored snapshot {id} of `{}`.", t.name);
            if let Some(p) = &r.pre_restore {
                println!("  previous state saved as {p}");
            }
            for m in &r.messages {
                println!("  {m}");
            }
            Ok(())
        }
        SnapshotCmd::Clone { site, id, name } => {
            let t = target(home, Some(&site))?;
            let id = snapshot::resolve_id(&root, &t.name, id.as_deref().unwrap_or("latest"))
                .map_err(|e| anyhow!(e))?;
            let msgs = clone_snapshot(home, &root, &t, &id, &name, &ops)?;
            if json {
                return print_json(serde_json::json!({ "cloned": name, "messages": msgs }));
            }
            for m in msgs {
                println!("{m}");
            }
            Ok(())
        }
        SnapshotCmd::Delete { site, id } => {
            let id = snapshot::resolve_id(&root, &site, &id).map_err(|e| anyhow!(e))?;
            snapshot::delete(&root, &site, &id).map_err(|e| anyhow!(e))?;
            if json {
                return print_json(serde_json::json!({ "deleted": id }));
            }
            println!("Deleted {id}.");
            Ok(())
        }
        SnapshotCmd::Prune { site, keep, max_mb } => {
            let s = Settings::load(&root);
            let keep = keep.unwrap_or(s.keep);
            let cap = match max_mb {
                Some(0) => None,
                Some(mb) => Some(mb * 1024 * 1024),
                None => s.max_total_bytes(),
            };
            let sites = match site {
                Some(x) => vec![x],
                None => snapshot::sites_with_snapshots(&root),
            };
            let mut gone = Vec::new();
            for st in sites {
                for id in
                    snapshot::prune_site(&root, &st, keep, cap, &[]).map_err(|e| anyhow!(e))?
                {
                    gone.push(format!("{st}/{id}"));
                }
            }
            if json {
                return print_json(serde_json::json!({ "deleted": gone }));
            }
            println!("Pruned {} snapshot(s).", gone.len());
            Ok(())
        }
        SnapshotCmd::Auto { mode, site } => {
            let on = match mode.as_str() {
                "on" => true,
                "off" => false,
                _ => bail!("usage: paddock snapshot auto on|off [site]"),
            };
            let mut s = Settings::load(&root);
            match &site {
                Some(name) => {
                    s.auto_sites.insert(name.to_lowercase(), on);
                }
                None => s.auto = on,
            }
            s.save(&root).map_err(|e| anyhow!(e))?;
            println!(
                "Auto-snapshot {} {}. Hook points: `paddock worktree remove --drop-db` snapshots the worktree database before dropping it.",
                if on { "on" } else { "off" },
                site.map_or("for all sites".to_string(), |s| format!("for `{s}`"))
            );
            Ok(())
        }
        SnapshotCmd::Schedule { mode } => {
            let mut s = Settings::load(&root);
            match mode.as_str() {
                "daily" => s.schedule = Some("daily".into()),
                "off" => s.schedule = None,
                _ => bail!("usage: paddock snapshot schedule daily|off"),
            }
            s.save(&root).map_err(|e| anyhow!(e))?;
            println!(
                "Scheduled snapshots: {} (keep {}, cap {} MB per site, skip dumps over {} MB). The daemon runs the job.",
                s.schedule.as_deref().unwrap_or("off"),
                s.keep,
                s.max_total_mb,
                s.max_dump_mb
            );
            Ok(())
        }
    }
}

/// Ask y/N on a terminal; without one, `--yes` is required (never proceeds silently).
fn confirm(question: &str, yes: bool) -> Result<()> {
    use std::io::{BufRead, IsTerminal, Write};
    if yes {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        bail!("{question} - pass --yes to confirm");
    }
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    if !matches!(line.trim().to_lowercase().as_str(), "y" | "yes") {
        bail!("cancelled, nothing was changed");
    }
    Ok(())
}

/// `snapshot clone`: a new checkout at the snapshot's commit, linked as `name`,
/// then files, database (under a new name) and `.env` from the snapshot.
fn clone_snapshot(
    home: Option<&str>,
    root: &std::path::Path,
    t: &Target,
    id: &str,
    name: &str,
    ops: &CliOps,
) -> Result<Vec<String>> {
    use paddock_core::worktree::{self, EnvEdit};
    let name = name.to_lowercase();
    if !paddock_core::paths::safe_component(&name)
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        bail!("site name `{name}` must be letters, digits and dashes");
    }
    let m = snapshot::load(root, &t.name, id).map_err(|e| anyhow!(e))?;
    let head = m.head.clone().context(
        "this snapshot has no commit recorded (the site wasn't a repository), so it can't be cloned into a new checkout",
    )?;
    let (sites, http_port, tld) = super::worktree::fetch_sites(home)?;
    if sites.iter().any(|s| s.name == name) {
        bail!("a site named `{name}` already exists");
    }
    let parent = sites.iter().find(|s| s.name == t.name);
    let db_entry = m
        .entries
        .iter()
        .find(|e| e.kind == snapshot::EntryKind::Database && e.engine.as_deref() != Some("sqlite"));
    let new_db = match db_entry {
        Some(e) => {
            let n = format!(
                "{}_{}",
                e.db.as_deref().unwrap_or("db"),
                name.replace('-', "_")
            );
            if n.len() > 63 || !n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                bail!("database name `{n}` is unusable; pick a shorter --as name");
            }
            // restore-swap would replace a database that already exists: refuse.
            let req = Request::Db {
                action: "list".into(),
                engine: e.engine.clone().unwrap_or_default(),
                name: Some(n.clone()),
                port: e.port,
                file: None,
            };
            match daemon::call(req, home)? {
                Response::Lines { lines } if lines.iter().any(|l| l.trim() == n) => {
                    bail!("database `{n}` already exists; pick another --as name")
                }
                Response::Lines { .. } => {}
                Response::Error { message } => bail!("{message}"),
                other => bail!("unexpected daemon response: {other:?}"),
            }
            Some(n)
        }
        None => None,
    };
    let dest = paddock_core::paths::paddock_dir(home)?
        .join("clones")
        .join(&name);
    if dest.exists() {
        bail!("{} already exists", dest.display());
    }
    std::fs::create_dir_all(dest.parent().unwrap())?;
    let dest_s = dest.to_string_lossy().into_owned();
    super::worktree::git(&t.path, &["worktree", "add", "--detach", &dest_s, &head])?;
    let secure = parent.is_some_and(|p| p.secure);
    let host = format!("{name}.{tld}");
    let mut edits = vec![EnvEdit {
        key: "APP_URL",
        value: worktree::app_url(&host, secure, http_port),
        append: true,
    }];
    if let Some(n) = &new_db {
        edits.push(EnvEdit {
            key: "DB_DATABASE",
            value: n.clone(),
            append: false,
        });
    }
    let done = snapshot::clone_into(
        root,
        &t.name,
        id,
        &snapshot::CloneOpts {
            dest_project: &dest,
            new_db: new_db.as_deref(),
            env_edits: &edits,
        },
        ops,
    );
    let mut msgs = match done {
        Ok(m) => m,
        Err(e) => {
            // Leave no half-made checkout behind (a copied database, if any, is kept).
            let _ = super::worktree::git(&t.path, &["worktree", "remove", "--force", &dest_s]);
            bail!("clone failed: {e}");
        }
    };
    daemon::call(
        Request::Link {
            name: Some(name.clone()),
            path: dest_s,
        },
        home,
    )?;
    if let Some(v) = parent.and_then(|p| p.php.clone()) {
        daemon::call(
            Request::UsePhp {
                version: v,
                site: Some(name.clone()),
            },
            home,
        )?;
    }
    if secure {
        daemon::call(
            Request::Secure {
                name: name.clone(),
                secure: true,
            },
            home,
        )?;
    }
    msgs.push(format!(
        "Cloned `{}` ({id}) as `{name}` at {}",
        t.name,
        dest.display()
    ));
    msgs.push(format!(
        "Serving {}",
        worktree::app_url(&host, secure, http_port)
    ));
    Ok(msgs)
}

/// Hook for `paddock worktree remove --drop-db`: when auto-snapshot is on,
/// dump the worktree's database into the parent site's snapshots first. An error
/// means "do not drop".
pub fn auto_snapshot_before_drop(
    home: Option<&str>,
    site: &str,
    engine: &str,
    port: Option<u16>,
    database: &str,
) -> Result<()> {
    let root = paddock_core::paths::snapshots_dir(home)?;
    if !Settings::load(&root).auto_for(site) {
        return Ok(());
    }
    let ops = CliOps { home };
    let scratch = std::env::temp_dir(); // placeholder only: include_env is false, so nothing under it is read
    let m = snapshot::create(
        &root,
        &snapshot::Site {
            name: site,
            project: &scratch.join("paddock-no-project"),
            db: Some(DbTarget {
                engine: engine.into(),
                name: database.into(),
                port,
            }),
        },
        &snapshot::CreateOpts {
            label: Some(&format!("pre-drop-{database}")),
            include_storage: false,
            include_env: false,
            include_files: false,
            max_bytes: 0,
            now_unix: snapshot::now_unix(),
        },
        &ops,
    )
    .map_err(|e| anyhow!("auto-snapshot failed, not dropping `{database}`: {e}"))?;
    println!("Snapshot {} saved before dropping `{database}`.", m.id);
    Ok(())
}

// -------------------------------------------------------------- template

pub fn template(home: Option<&str>, cmd: TemplateCmd, json: bool) -> Result<()> {
    let root = paddock_core::paths::templates_dir(home)?;
    match cmd {
        TemplateCmd::Save { site, name, force } => {
            let t = target(home, Some(&site))?;
            let m = paddock_core::template::save(&root, &name, &t.name, &t.path, force)
                .map_err(|e| anyhow!(e))?;
            if json {
                return print_json(serde_json::to_value(&m)?);
            }
            println!(
                "Saved template `{}` from `{}`: {} files, {}.",
                m.name,
                m.source_site,
                m.files,
                human(m.bytes)
            );
            if m.env_excluded {
                println!("  .env was left out; keep a .env.example in the project for new copies.");
            }
            Ok(())
        }
        TemplateCmd::List => {
            let all = paddock_core::template::list(&root);
            if json {
                return print_json(serde_json::json!({ "templates": all }));
            }
            if all.is_empty() {
                println!("No templates. Save one with `paddock template save <site> <name>`.");
            }
            for m in all {
                println!(
                    "{:<24} {:<14} {:>6} files {:>9}  from {}",
                    m.name,
                    m.framework.as_deref().unwrap_or("-"),
                    m.files,
                    human(m.bytes),
                    m.source_site
                );
            }
            Ok(())
        }
        TemplateCmd::Delete { name } => {
            paddock_core::template::delete(&root, &name).map_err(|e| anyhow!(e))?;
            println!("Deleted template `{name}`.");
            Ok(())
        }
    }
}

// ------------------------------------------------------- export / import

fn tool_version(name: &str) -> Option<String> {
    let bin = paddock_core::tools::which(name)?;
    let out = std::process::Command::new(bin)
        .arg(if name == "go" { "version" } else { "--version" })
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    let text =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    let line = text.lines().next()?.trim().to_string();
    Some(if line.is_empty() {
        "installed".into()
    } else {
        line
    })
}

const TOOLS: &[&str] = &[
    "php", "composer", "node", "npm", "pnpm", "yarn", "bun", "git", "brew", "go", "cargo",
];

fn is_json_name(path: &str) -> bool {
    path.to_lowercase().ends_with(".json")
}

pub fn export(
    home: Option<&str>,
    out: Option<String>,
    include_commands: bool,
    json: bool,
) -> Result<()> {
    let config = LocalConfig::load(&paddock_core::paths::local_config(home)?)?;
    let services = ServicesConfig::load(&paddock_core::paths::services_config(home)?)?;
    let tools: BTreeMap<String, String> = TOOLS
        .iter()
        .filter_map(|t| tool_version(t).map(|v| (t.to_string(), v)))
        .collect();
    let env = ExportEnv {
        home: paddock_core::paths::home(home)?,
        php_versions: paddock_core::php::detect()
            .into_iter()
            .map(|p| p.version)
            .collect(),
        tools,
        exported_at: snapshot::rfc3339(snapshot::now_unix()),
        include_commands,
    };
    let doc = setup::build(&config, &services, &env);
    let as_json = json || out.as_deref().is_some_and(is_json_name);
    let body = if as_json {
        serde_json::to_string_pretty(&doc)? + "\n"
    } else {
        setup::to_toml(&doc).map_err(|e| anyhow!(e))?
    };
    for w in &doc.warnings {
        eprintln!("warning: {w}");
    }
    match out {
        Some(path) => {
            paddock_core::config::atomic_write(std::path::Path::new(&path), body.as_bytes())?;
            eprintln!("Wrote {path} (no secrets, no .env contents).");
        }
        None => print!("{body}"),
    }
    Ok(())
}

pub fn import_setup(home: Option<&str>, file: &str, apply: bool, json: bool) -> Result<()> {
    let text = std::fs::read_to_string(file).with_context(|| format!("reading {file}"))?;
    let doc = setup::from_str(&text, is_json_name(file)).map_err(|e| anyhow!(e))?;
    let here_home = paddock_core::paths::home(home)?;
    let tools_present: BTreeMap<String, bool> = doc
        .tools
        .keys()
        .map(|t| (t.clone(), paddock_core::tools::which(t).is_some()))
        .collect();
    let state = LocalState {
        home: here_home,
        config: LocalConfig::load(&paddock_core::paths::local_config(home)?)?,
        services: ServicesConfig::load(&paddock_core::paths::services_config(home)?)?,
        php_installed: paddock_core::php::detect()
            .into_iter()
            .map(|p| p.version)
            .collect(),
        tools_present,
    };
    let plan = setup::plan(&doc, &state);

    let mut results: Vec<(String, Result<String, String>)> = Vec::new();
    if apply {
        for a in &plan.actions {
            let (label, req) = to_request(a, &doc);
            let r = match daemon::call(req, home) {
                Ok(Response::Error { message }) => Err(message),
                Ok(Response::Message { text }) => Ok(text),
                Ok(_) => Ok("ok".into()),
                Err(e) => Err(format!("{e:#}")),
            };
            results.push((label, r));
        }
    }

    if json {
        return print_json(serde_json::json!({
            "applied": apply,
            "actions": plan.actions,
            "results": results.iter().map(|(l, r)| serde_json::json!({
                "action": l, "ok": r.is_ok(),
                "detail": match r { Ok(t) | Err(t) => t },
            })).collect::<Vec<_>>(),
            "missing": plan.missing,
            "notes": plan.notes,
        }));
    }

    println!(
        "{}",
        if apply {
            "Applying setup:"
        } else {
            "Dry run — would do (add --apply to do it):"
        }
    );
    if plan.actions.is_empty() {
        println!("  (nothing to change)");
    }
    for (i, a) in plan.actions.iter().enumerate() {
        let (label, _) = to_request(a, &doc);
        match results.get(i) {
            Some((_, Ok(_))) => println!("  ok      {label}"),
            Some((_, Err(e))) => println!("  FAILED  {label}: {e}"),
            None => println!("  {label}"),
        }
    }
    if !plan.missing.is_empty() {
        println!("\nStill needed on this machine:");
        for m in &plan.missing {
            println!("  - {m}");
        }
    }
    for n in &plan.notes {
        println!("note: {n}");
    }
    Ok(())
}

fn to_request(a: &Action, doc: &setup::SetupDoc) -> (String, Request) {
    match a {
        Action::AddTld { name } => (
            format!("add TLD .{name}"),
            Request::Tld {
                action: "add".into(),
                name: Some(name.clone()),
            },
        ),
        Action::SetDefaultPhp { version } => (
            format!("default PHP {version}"),
            Request::UsePhp {
                version: version.clone(),
                site: None,
            },
        ),
        Action::Park { path } => (format!("park {path}"), Request::Park { path: path.clone() }),
        Action::Link { name, path } => (
            format!("link {name} -> {path}"),
            Request::Link {
                name: Some(name.clone()),
                path: path.clone(),
            },
        ),
        Action::ApplySpec { name, path } => {
            let mut spec = doc
                .sites
                .iter()
                .find(|s| &s.name == name)
                .map(|s| s.spec.clone())
                .unwrap_or_default();
            spec.name = Some(name.clone());
            (
                format!("apply settings to {name}"),
                Request::ApplySpec {
                    path: path.clone(),
                    spec,
                },
            )
        }
        Action::SetTags { site, tags } => (
            format!("tag {site}: {}", tags.join(", ")),
            Request::SetTags {
                site: site.clone(),
                tags: tags.clone(),
            },
        ),
        Action::SetOrg { kind, site, name } => (
            format!("{kind} {site}: {name}"),
            Request::SetOrg {
                kind: kind.clone(),
                site: site.clone(),
                name: Some(name.clone()),
            },
        ),
        Action::SetLinks { site, links } => (
            format!("links for {site}"),
            Request::SetLinks {
                site: site.clone(),
                links: links.clone(),
            },
        ),
        Action::AddProxy { name, target } => {
            let p = doc.proxies.iter().find(|p| &p.name == name);
            (
                format!("proxy {name} -> {target}"),
                Request::Proxy {
                    action: "set".into(),
                    name: name.clone(),
                    target: Some(target.clone()),
                    secure: p.is_some_and(|p| p.secure),
                    command: None,
                    cwd: None,
                },
            )
        }
        Action::CreateService {
            name,
            engine,
            version,
            port,
        } => (
            format!("service {name} ({engine} {version}, :{port})"),
            Request::Service {
                action: "create".into(),
                name: Some(name.clone()),
                engine: Some(engine.clone()),
                version: Some(version.clone()),
                port: Some(*port),
            },
        ),
    }
}
