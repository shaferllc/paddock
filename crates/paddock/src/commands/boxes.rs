//! `paddock box` — a disposable, isolated copy of a site for a coding agent.
//!
//! The isolation lives in `paddock_core::boxes`; this is the part that talks to
//! the daemon (database export, `.test` route), to Paddock's ingest tokens and
//! to the user. See docs/boxes.md.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use paddock_core::boxes::{self, Backend, Db, Meta, Net, Use};
use paddock_core::config::LocalConfig;
use paddock_core::dbshare as d;
use paddock_core::ipc::{Request, Response};
use paddock_core::{ingest, snapshot};
use serde_json::{json, Value};

use crate::cli::{BoxCmd, BoxCreate};
use crate::daemon;

pub fn run(home: Option<&str>, cmd: BoxCmd, as_json: bool, restricted: bool) -> Result<()> {
    if restricted {
        allowed_over_api(home, &cmd)?;
    }
    // Any box command also puts expired agent boxes to sleep.
    boxes::agent::sweep(home);
    match cmd {
        BoxCmd::Create(a) => create(home, a, as_json, restricted.then(|| "api".to_string())),
        BoxCmd::Allow { site, keep } => allow(home, site, keep),
        BoxCmd::Deny { site } => boxes::agent::set_allowed(home, &site, None),
        BoxCmd::Audit { lines } => {
            let text = std::fs::read_to_string(boxes::agent::audit_file(home)?).unwrap_or_default();
            let all: Vec<&str> = text.lines().collect();
            for l in &all[all.len().saturating_sub(lines)..] {
                println!("{}", l.replace(char::is_control, "?"));
            }
            Ok(())
        }
        BoxCmd::List => list(home, as_json),
        BoxCmd::Exec { name, pass, cmd } => {
            check_pass(&pass)?;
            let by = if restricted {
                Use::Api
            } else {
                terminal(&pass, false)
            };
            let m = boxes::claim(home, &name, by)?;
            if !restricted && m.api_touched {
                eprintln!("note: an API or MCP caller has run commands in this box; type no secrets into it.");
            }
            let be = boxes::backend(&m.backend)?;
            exit_with(be.exec_argv(&m, &cmd, &pass, false))
        }
        BoxCmd::Agent {
            name,
            session,
            pass,
            cmd,
        } => agent(home, &name, session, &pass, &cmd),
        BoxCmd::Attach { name, session } => attach(home, &name, session),
        BoxCmd::Logs {
            name,
            gateway,
            lines,
        } => {
            let (m, be) = open(home, &name)?;
            print!("{}", be.logs(&m, gateway, lines)?);
            Ok(())
        }
        BoxCmd::Diff { name, stat } => diff(home, &name, stat, as_json),
        BoxCmd::Keep { name, branch, to } => keep(home, &name, branch, to),
        BoxCmd::Discard { name, yes } => discard(home, &name, yes),
        BoxCmd::Start { name } => {
            let (mut m, be) = open(home, &name)?;
            be.supports(m.net)?;
            m.port = Some(be.start(&m)?);
            if boxes::agent::is_agent(&m) && m.expires.take().is_some() {
                // Yours now: no deadline, and the agent no longer has it.
                m.grants.push("a restart by you".into());
            }
            boxes::save(home, &m)?;
            println!("{}", serve(home, &m));
            Ok(())
        }
        BoxCmd::Stop { name, all } => stop(home, name, all),
        BoxCmd::DbReset { name } => {
            let (m, be) = open(home, &name)?;
            let db = m.db.as_ref().context("this box has no database")?;
            be.db_load(&m, &boxes::dir(home, &m.name)?.join(db.seed_name()))?;
            println!(
                "The database of `{}` is back to how the box started.",
                m.name
            );
            Ok(())
        }
    }
}

/// `paddock mcp --allow-boxes` calling. A short, closed list of verbs; the rules
/// themselves are in `paddock_core::boxes::agent`.
pub fn run_agent(home: Option<&str>, id: &str, cmd: BoxCmd) -> Result<()> {
    use boxes::agent::{self, Action};
    let me = agent::creator(id)?;
    agent::sweep(home);
    let (verb, name, detail) = match &cmd {
        BoxCmd::Create(a) => (
            "create",
            a.task.clone().unwrap_or_else(|| a.site.clone()),
            format!(
                "{} net={} db={}",
                if a.empty { "(empty)" } else { &a.site },
                a.net,
                a.db
            ),
        ),
        BoxCmd::Exec { name, cmd, .. } => ("exec", name.clone(), cmd.join(" ")),
        BoxCmd::List => ("list", String::new(), String::new()),
        BoxCmd::Diff { name, .. } => ("diff", name.clone(), String::new()),
        BoxCmd::Keep { name, .. } => ("keep", name.clone(), String::new()),
        BoxCmd::Discard { name, .. } => ("discard", name.clone(), String::new()),
        BoxCmd::Stop { name, .. } => ("stop", name.clone().unwrap_or_default(), String::new()),
        _ => ("other", String::new(), String::new()),
    };
    let done = (|| -> Result<()> {
        match cmd {
            BoxCmd::Create(a) => {
                if !matches!(a.net.as_str(), "allow" | "off")
                    || !matches!(a.db.as_str(), "copy" | "none")
                    || !a.allow_host.is_empty()
                    || a.model_port.is_some()
                    || !a.pass_env_key.is_empty()
                    || !a.agent.is_empty()
                    || a.serve.is_some()
                    || a.runtime_version.is_some()
                    || a.backend.as_deref() == Some("apple")
                {
                    bail!("an agent's box is off or allow-list, with a redacted or no database, and nothing of yours");
                }
                let a = BoxCreate {
                    // A site name, never a folder.
                    site_only: true,
                    no_capture: true,
                    cpus: agent::CPUS.into(),
                    memory: agent::MEMORY.into(),
                    ..a
                };
                create(home, a, true, Some(me.clone()))
            }
            BoxCmd::Exec { name, pass, cmd } if pass.is_empty() => {
                let m = boxes::claim(home, &name, Use::Agent(id.into()))?;
                let be = boxes::backend(&m.backend)?;
                capped_exec(be.as_ref(), &m, &cmd)
            }
            BoxCmd::List => {
                let own: Vec<Value> = boxes::list(home)
                    .iter()
                    .filter(|m| m.creator.as_deref() == Some(&me))
                    .map(|m| {
                        let running = boxes::backend(&m.backend).is_ok_and(|b| b.running(m));
                        json!({ "name": m.name, "running": running, "net": m.net,
                                "runtime": m.runtime, "empty": m.empty, "expires": m.expires })
                    })
                    .collect();
                let sites: Vec<String> = agent::allowed(home).into_keys().collect();
                println!("{}", json!({ "boxes": own, "allowed_sites": sites }));
                Ok(())
            }
            BoxCmd::Diff { name, stat } => {
                agent::authorize(home, id, &name, Action::Diff)?;
                diff(home, &name, stat, true)
            }
            BoxCmd::Keep {
                name,
                branch: None,
                to: None,
            } => {
                agent::authorize(home, id, &name, Action::Keep)?;
                keep(home, &name, None, None)
            }
            BoxCmd::Stop {
                name: Some(name),
                all: false,
            } => {
                agent::authorize(home, id, &name, Action::Stop)?;
                stop(home, Some(name), false)
            }
            BoxCmd::Discard { name, .. } => {
                agent::authorize(home, id, &name, Action::Discard)?;
                discard(home, &name, true)
            }
            _ => bail!("that is not available to an agent"),
        }
    })();
    agent::audit(home, &me, verb, &name, &detail, done.as_ref().err());
    done
}

const EXEC_SECS: u64 = 300;
const EXEC_OUTPUT: u64 = 25_000;

/// Keep the head of a stream and drain the rest.
fn head(mut r: impl std::io::Read + Send + 'static) -> std::sync::mpsc::Receiver<String> {
    use std::io::Read;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let _ = (&mut r).take(EXEC_OUTPUT).read_to_end(&mut kept);
        let more = std::io::copy(&mut r, &mut std::io::sink()).unwrap_or(0);
        let mut text = String::from_utf8_lossy(&kept).into_owned();
        if more > 0 {
            text.push_str("\n... (truncated)");
        }
        let _ = tx.send(text);
    });
    rx
}

/// An agent's command: a time limit and a cap on what comes back, so a box can
/// neither hang the MCP server nor fill this machine's memory.
fn capped_exec(be: &dyn Backend, m: &Meta, cmd: &[String]) -> Result<()> {
    use std::process::Stdio;
    let mut inner: Vec<String> = ["timeout", "-s", "KILL"].map(String::from).to_vec();
    inner.push(EXEC_SECS.to_string());
    inner.extend_from_slice(cmd);
    let argv = be.exec_argv(m, &inner, &[], false);
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let out = head(child.stdout.take().context("no stdout")?);
    let err = head(child.stderr.take().context("no stderr")?);
    // The box could kill its own `timeout`; this deadline is ours.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(EXEC_SECS + 10);
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s.code().map_or("killed".into(), |c| c.to_string());
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            break "timed out".into();
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let wait = std::time::Duration::from_secs(5);
    println!(
        "exit: {status}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.recv_timeout(wait).unwrap_or_default(),
        err.recv_timeout(wait).unwrap_or_default()
    );
    Ok(())
}

fn allow(home: Option<&str>, site: Option<String>, keep: bool) -> Result<()> {
    let Some(site) = site else {
        let all = boxes::agent::allowed(home);
        if all.is_empty() {
            println!(
                "Agents can make empty boxes only. Open a site with `paddock box allow <site>`."
            );
        }
        for (name, s) in all {
            let keep = if s.keep { "  (may keep)" } else { "" };
            println!("{name:<24} {}{keep}", s.root.display());
        }
        return Ok(());
    };
    let config = LocalConfig::load(&paddock_core::paths::local_config(home)?)?;
    let found = paddock_core::sites::resolve(&config)
        .into_iter()
        .find(|s| s.name == site)
        .with_context(|| format!("no site named `{site}` (see `paddock sites`)"))?;
    let value = boxes::agent::Site {
        root: found.path,
        keep,
    };
    boxes::agent::set_allowed(home, &site, Some(value))?;
    println!("Agents may now make boxes of `{site}`: a copy of its code, and of its database with secret-looking columns redacted. `paddock box deny {site}` withdraws that.");
    Ok(())
}

/// What the daemon (API and MCP) may do. Judged here from the box's own record,
/// so a new route to the CLI can't forget it.
fn allowed_over_api(home: Option<&str>, cmd: &BoxCmd) -> Result<()> {
    match cmd {
        // Reveals no box contents and only ever takes power away.
        BoxCmd::List | BoxCmd::Stop { .. } | BoxCmd::Discard { .. } => Ok(()),
        BoxCmd::Create(a)
            if (a.site_only || a.empty)
                && a.minutes.is_none()
                && a.agent.is_empty()
                && matches!(a.net.as_str(), "allow" | "off")
                && matches!(a.db.as_str(), "copy" | "none")
                && a.allow_host.is_empty()
                && a.model_port.is_none()
                && a.pass_env_key.is_empty()
                && a.serve.is_none() =>
        {
            Ok(())
        }
        BoxCmd::Exec { name, pass, .. } if pass.is_empty() => {
            boxes::check_api_caller(&boxes::load(home, name)?)
        }
        BoxCmd::Diff { name, .. } => boxes::check_api_caller(&boxes::load(home, name)?),
        // A branch only: a folder of the caller's choosing would be a host write.
        BoxCmd::Keep { name, to: None, .. } => {
            let m = boxes::load(home, name)?;
            if m.empty {
                bail!("an empty box is saved to a folder its owner chooses: `paddock box keep {name} --to <folder>` in a terminal");
            }
            boxes::check_api_caller(&m)
        }
        _ => bail!("that is not available over the API or MCP; use `paddock box` in a terminal"),
    }
}

/// What a command from the user's own shell brings into the box.
fn terminal(pass: &[String], interactive: bool) -> Use {
    let what = if !pass.is_empty() {
        format!("your ${}", pass.join(", $"))
    } else if interactive {
        "an interactive terminal (possible sign-in)".into()
    } else {
        "commands from your terminal".into()
    };
    Use::Terminal {
        what,
        secrets: interactive || !pass.is_empty(),
    }
}

fn open(home: Option<&str>, name: &str) -> Result<(Meta, Box<dyn Backend>)> {
    let m = boxes::load(home, name)?;
    let be = boxes::backend(&m.backend)?;
    Ok((m, be))
}

fn exit_with(argv: Vec<String>) -> Result<()> {
    let status = Command::new(&argv[0]).args(&argv[1..]).status()?;
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

/// Host variables the user chose to hand to one process in the box.
fn check_pass(names: &[String]) -> Result<()> {
    for n in names {
        if n.is_empty() || !n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            bail!("--pass takes a variable name, not `NAME=value`");
        }
        let upper = n.to_ascii_uppercase();
        if upper.starts_with("PADDOCK") || upper.starts_with("DOCKER")
            // CONTAINER_HOST, _SSHKEY, _CONNECTION, _PASSPHRASE: Podman's.
            || upper.starts_with("CONTAINER_")
            || upper == "SSH_AUTH_SOCK"
        {
            bail!("`{n}` controls this machine and is never passed into a box");
        }
        if std::env::var_os(n).is_none() {
            bail!("`{n}` is not set in this shell");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------- create

struct Project {
    name: String,
    root: PathBuf,
    php: Option<String>,
}

/// A site by name, or a folder.
fn project(home: Option<&str>, config: &LocalConfig, what: &str) -> Result<Project> {
    let sites = paddock_core::sites::resolve(config);
    if let Some(s) = sites.iter().find(|s| s.name == what.to_lowercase()) {
        return Ok(Project {
            name: s.name.clone(),
            root: s.path.clone(),
            php: s.php.clone(),
        });
    }
    let root = std::fs::canonicalize(what)
        .ok()
        .filter(|p| p.is_dir())
        .with_context(|| format!("no site or folder named `{what}` (see `paddock sites`)"))?;
    let user = std::env::var_os("HOME").map(PathBuf::from);
    if user.is_some_and(|u| u.starts_with(&root))
        || root.starts_with(paddock_core::paths::paddock_dir(home)?)
    {
        bail!("{} is not a project folder", root.display());
    }
    let name = root
        .file_name()
        .context("not a project folder")?
        .to_string_lossy()
        .into_owned();
    Ok(Project {
        name,
        root,
        php: None,
    })
}

/// `(runtime, version, serve command)` from what is in the project.
fn runtime(p: &Project, default_php: Option<&str>) -> (String, String, Option<String>) {
    let has = |f: &str| p.root.join(f).is_file();
    if has("composer.json") || has("index.php") || has("public/index.php") {
        let v = p.php.as_deref().or(default_php).unwrap_or("8.4");
        let serve = if has("artisan") {
            Some("php artisan serve --host=0.0.0.0 --port=8000")
        } else if has("public/index.php") {
            Some("php -S 0.0.0.0:8000 -t public")
        } else {
            Some("php -S 0.0.0.0:8000")
        };
        ("php".into(), v.into(), serve.map(str::to_string))
    } else if has("package.json") {
        ("node".into(), "22".into(), None)
    } else {
        ("base".into(), String::new(), None)
    }
}

/// A throwaway folder for a database copy on its way into the box.
struct Scratch(PathBuf);

impl Scratch {
    fn new(home: Option<&str>) -> Result<Scratch> {
        let dir = boxes::root_dir(home)?.join(format!(".seed-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sqlite(db: &Path, sql: &str) -> Result<String> {
    let out = Command::new("sqlite3")
        .arg("-batch")
        .arg(db)
        .arg(sql)
        .output()
        .context("running sqlite3")?;
    if !out.status.success() {
        bail!("sqlite3: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn unhex(s: &str) -> Option<String> {
    let bytes = (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    String::from_utf8(bytes).ok()
}

/// The same column rules as `paddock db export --redact`, on a SQLite copy.
pub(crate) fn redact_sqlite(db: &Path) -> Result<Vec<String>> {
    let columns = sqlite(
        db,
        "SELECT hex(m.name) || ':' || hex(p.name) FROM sqlite_master m, pragma_table_info(m.name) p \
         WHERE m.type = 'table' AND m.name NOT LIKE 'sqlite_%'",
    )?;
    let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    // secure_delete + VACUUM: the old values must not survive in free pages.
    let mut sql = String::from("PRAGMA secure_delete = ON; BEGIN;");
    let mut done = Vec::new();
    for line in columns.lines() {
        let Some((Some(table), Some(column))) =
            line.split_once(':').map(|(t, c)| (unhex(t), unhex(c)))
        else {
            continue;
        };
        let Some(kind) = d::redact_kind(&column) else {
            continue;
        };
        let value = match kind {
            d::Redact::Hash => "'redacted_' || lower(hex(randomblob(16)))",
            d::Redact::FakeEmail => "'user_' || lower(hex(randomblob(8))) || '@example.test'",
        };
        let (t, c) = (quote(&table), quote(&column));
        sql.push_str(&format!(
            "UPDATE {t} SET {c} = {value} WHERE {c} IS NOT NULL;"
        ));
        done.push(format!("{table}.{column}"));
    }
    sql.push_str("COMMIT; VACUUM;");
    sqlite(db, &sql)?;
    Ok(done)
}

/// `17.4` -> `17`.
fn major(version: &str) -> Option<String> {
    let v: String = version.chars().take_while(char::is_ascii_digit).collect();
    (!v.is_empty()).then_some(v)
}

/// Copy the site's database (never the original) into `stage`.
fn seed(
    home: Option<&str>,
    p: &Project,
    config: &LocalConfig,
    raw: bool,
    stage: &Path,
) -> Result<Option<(Db, PathBuf)>> {
    let link = config.links.get(&p.name);
    let Some(target) = snapshot::detect_db(
        &p.root,
        link.and_then(|l| l.database.as_deref()),
        link.and_then(|l| l.db_port),
    ) else {
        return Ok(None);
    };
    if target.engine == "sqlite" {
        let env = std::fs::read_to_string(p.root.join(".env")).unwrap_or_default();
        let configured = snapshot::parse_env_key(&env, "DB_DATABASE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| "database/database.sqlite".into());
        let source = p.root.join(&configured);
        let Ok(source) = source.canonicalize() else {
            return Ok(None);
        };
        let rel = source
            .strip_prefix(p.root.canonicalize()?)
            .context("the SQLite file is outside the project; use --db none")?
            .to_string_lossy()
            .into_owned();
        let out = stage.join("seed.sqlite");
        sqlite(&source, &format!(".backup \"{}\"", out.display()))?;
        if !raw {
            let done = redact_sqlite(&out).context("redacting the copy (or use --db none)")?;
            println!("Database copy: redacted {} column(s).", done.len());
        }
        let db = Db {
            engine: "sqlite".into(),
            file: Some(rel),
            version: None,
            redacted: !raw,
        };
        return Ok(Some((db, out)));
    }
    // Postgres and MySQL: the same export `paddock db export` does, which redacts
    // a temporary clone and refuses what it cannot scrub.
    let bundle = stage.join(format!("seed.{}", d::BUNDLE_EXT));
    let mut c = Command::new(std::env::current_exe()?);
    if let Some(h) = home {
        c.args(["--config-dir", h]);
    }
    c.args(["db", "export", &p.name, "--file"]).arg(&bundle);
    if !raw {
        c.arg("--redact");
    }
    if !c.status()?.success() {
        bail!("couldn't copy the database; fix that or use --db none");
    }
    let status = Command::new("tar")
        .arg("-xzf")
        .arg(&bundle)
        .arg("-C")
        .arg(stage)
        .arg(d::DUMP_FILE)
        .arg(d::MANIFEST_FILE)
        .status()?;
    if !status.success() {
        bail!("couldn't unpack the database copy");
    }
    let db = Db {
        engine: target.engine.clone(),
        file: None,
        version: std::fs::read_to_string(stage.join(d::MANIFEST_FILE))
            .ok()
            .and_then(|t| serde_json::from_str::<d::BundleManifest>(&t).ok())
            .and_then(|m| major(&m.version)),
        redacted: !raw,
    };
    Ok(Some((db, stage.join(d::DUMP_FILE))))
}

fn create(home: Option<&str>, a: BoxCreate, as_json: bool, creator: Option<String>) -> Result<()> {
    let config = LocalConfig::load(&paddock_core::paths::local_config(home)?)?;
    let by_agent = creator.as_deref().is_some_and(|c| c.starts_with("agent:"));
    let p = if a.empty {
        if !a.pass_env_key.is_empty() {
            bail!("an empty box has no .env to take values from");
        }
        Project {
            name: "empty".into(),
            root: PathBuf::new(),
            php: None,
        }
    } else {
        if a.site_only
            && !paddock_core::sites::resolve(&config)
                .iter()
                .any(|s| s.name == a.site)
        {
            bail!("no site named `{}`", a.site);
        }
        project(home, &config, &a.site)?
    };
    let task = if a.empty {
        &a.site
    } else {
        a.task.as_ref().context("name the task")?
    };
    let name = boxes::box_name(&p.name, task)?;
    if config.proxies.contains_key(&name) || config.links.contains_key(&name) {
        bail!("`{name}` is already a site");
    }
    if boxes::dir(home, &name)?.exists() {
        bail!("box `{name}` already exists");
    }
    // Refused again by `boxes::create`; this is before anything is copied.
    if by_agent && !a.empty && boxes::agent::entry(home, &p.root).is_none() {
        bail!(
            "agents may not use this site; its owner can allow it with `paddock box allow <site>`"
        );
    }
    let net = Net::parse(&a.net)?;
    let be = boxes::backend(
        a.backend
            .as_deref()
            .unwrap_or_else(|| boxes::default_backend(config.boxes.backend.as_deref())),
    )?;
    // Before any copying: a mode that can't be enforced is refused.
    be.supports(net)?;
    let mut allow: Vec<String> = boxes::DEFAULT_ALLOW.iter().map(|s| s.to_string()).collect();
    for h in &a.allow_host {
        let h = h.to_ascii_lowercase();
        if !boxes::valid_host(&h) {
            bail!("`{h}` is not a host name (IP addresses can't be allowed)");
        }
        allow.push(h);
    }
    if net != Net::Allow {
        allow.clear();
    }
    if let Some(port) = a.model_port {
        boxes::check_model_port(port)?;
    }
    let (auto, detected, serve_cmd) = if a.empty {
        ("base".to_string(), String::new(), None)
    } else {
        runtime(&p, config.default_php.as_deref())
    };
    let runtime = a.runtime.clone().unwrap_or_else(|| auto.clone());
    let version = a.runtime_version.clone().unwrap_or_else(|| {
        match (runtime == auto, config.default_php.as_deref()) {
            (true, _) => detected,
            (false, Some(php)) if runtime == "php" => php.to_string(),
            _ => boxes::default_version(&runtime).to_string(),
        }
    });
    // A runtime that isn't the project's has no use for its serve command.
    let serve_cmd = serve_cmd.filter(|_| runtime == auto);
    let capture = (!a.no_capture).then(|| {
        let id = format!("{}{name}", boxes::scope(home).unwrap_or_default());
        format!("box-{}", &snapshot::sha256_hex(id.as_bytes())[..10])
    });

    let scratch = Scratch::new(home)?;
    let copied = match a.db.as_str() {
        _ if a.empty => None,
        "none" => None,
        mode => seed(home, &p, &config, mode == "raw", &scratch.0)?,
    };
    let (db, seed_file) = copied.map_or((None, None), |(d, f)| (Some(d), Some(f)));

    let meta = Meta {
        name: name.clone(),
        scope: boxes::scope(home)?,
        root: p.root.clone(),
        backend: be.name().into(),
        net,
        allow,
        model_port: a.model_port,
        runtime,
        version,
        serve: a.serve.clone().or(serve_cmd),
        db,
        capture: capture.clone(),
        agents: a.agent.clone(),
        cpus: a.cpus.clone(),
        memory: a.memory.clone(),
        created: snapshot::now_unix().max(0) as u64,
        port: None,
        grants: a.pass_env_key.iter().map(|k| format!(".env {k}")).collect(),
        api_touched: false,
        creator,
        // A lifetime in seconds here; `boxes::create` turns it into a time.
        expires: by_agent.then(|| {
            let minutes = a.minutes.unwrap_or(boxes::agent::DEFAULT_MINUTES);
            minutes.clamp(1, boxes::agent::MAX_MINUTES) * 60
        }),
        empty: a.empty,
    };
    let url = format!("http://{name}.{}", config.primary_tld());
    let token = match &capture {
        Some(env) => Some(ingest_token(home, env, &name)?),
        None => None,
    };
    let made = boxes::create(
        home,
        be.as_ref(),
        boxes::Create {
            meta,
            seed: seed_file,
            pass_env: a.pass_env_key.clone(),
            url,
            ingest: token,
        },
    );
    if made.is_err() {
        if let Some(env) = &capture {
            let _ = ingest_off(home, env);
        }
    }
    let made = made?;
    // An agent's box gets no `.test` name: its pages don't belong in your browser unasked.
    let url = if by_agent {
        format!("http://127.0.0.1:{}", made.meta.port.unwrap_or(0))
    } else {
        serve(home, &made.meta)
    };
    if as_json {
        println!("{}", json!({ "name": name, "url": url }));
        return Ok(());
    }
    println!("Box `{name}` is up: {url}");
    println!("Network: {}", describe(&made.meta));
    if !made.withheld_files.is_empty() {
        println!("Not copied (secrets): {}", made.withheld_files.join(", "));
    }
    if !made.blanked_keys.is_empty() {
        println!(
            ".env values left out (--pass-env-key KEY to include one): {}",
            made.blanked_keys.join(", ")
        );
    }
    if made.meta.empty {
        println!("Save its work with: paddock box keep {name} --to <new folder>");
    }
    println!("Next: paddock box agent {name} -- <command>, then paddock box attach {name}");
    Ok(())
}

fn describe(m: &Meta) -> String {
    let mut s = match m.net {
        Net::Off => "off".to_string(),
        Net::Allow => format!("allow-list ({} hosts, HTTP and HTTPS only)", m.allow.len()),
        Net::Open => "open (any public host over HTTP and HTTPS; nothing private)".to_string(),
    };
    if let Some(p) = m.model_port {
        s.push_str(&format!(" + this machine's port {p} for a local model"));
    }
    s
}

fn ingest_token(home: Option<&str>, env: &str, site: &str) -> Result<(String, u16)> {
    let path = ingest::path(home)?;
    let mut cfg = ingest::Config::load(&path);
    let token = cfg.enable(env, Some(site.to_string()))?.token.clone();
    cfg.save(&path)?;
    Ok((token, ingest::port()))
}

fn ingest_off(home: Option<&str>, env: &str) -> Result<()> {
    let path = ingest::path(home)?;
    let mut cfg = ingest::Config::load(&path);
    if cfg.disable(Some(env)) > 0 {
        cfg.save(&path)?;
    }
    Ok(())
}

/// Point `<name>.test` at the box. Without a daemon the box still answers on 127.0.0.1.
fn serve(home: Option<&str>, m: &Meta) -> String {
    let direct = format!("http://127.0.0.1:{}", m.port.unwrap_or(0));
    let routed = daemon::call(
        Request::Proxy {
            action: "set".into(),
            name: m.name.clone(),
            target: Some(format!("127.0.0.1:{}", m.port.unwrap_or(0))),
            secure: false,
            command: None,
            cwd: None,
        },
        home,
    );
    match routed {
        Ok(Response::Error { message }) => {
            eprintln!("note: no .test address ({message}); use {direct}");
            direct
        }
        Err(e) => {
            eprintln!("note: no .test address ({e}); use {direct}");
            direct
        }
        Ok(_) => {
            let tld = paddock_core::paths::local_config(home)
                .ok()
                .and_then(|p| LocalConfig::load(&p).ok())
                .map_or_else(|| "test".into(), |c| c.primary_tld());
            format!("http://{}.{tld}", m.name)
        }
    }
}

fn unserve(home: Option<&str>, name: &str) {
    let _ = daemon::call(
        Request::Proxy {
            action: "remove".into(),
            name: name.into(),
            target: None,
            secure: false,
            command: None,
            cwd: None,
        },
        home,
    );
}

// ------------------------------------------------------------------- the rest

/// Sessions of the agents running in a box.
fn sessions(be: &dyn Backend, m: &Meta) -> Vec<String> {
    let script = "for s in /tmp/tmux-1000/*; do [ -e \"$s\" ] && \
                  tmux -S \"$s\" ls -F '#S' 2>/dev/null; done";
    let argv = be.exec_argv(m, &["sh".into(), "-c".into(), script.into()], &[], false);
    Command::new(&argv[0])
        .args(&argv[1..])
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter(|l| valid_session(l))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn valid_session(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
}

fn agent(
    home: Option<&str>,
    name: &str,
    session: Option<String>,
    pass: &[String],
    cmd: &[String],
) -> Result<()> {
    check_pass(pass)?;
    // An agent can be signed in from its terminal, so it counts as carrying secrets.
    let m = boxes::claim(home, name, terminal(pass, true))?;
    let be = boxes::backend(&m.backend)?;
    let running = sessions(be.as_ref(), &m);
    let session = match session {
        Some(s) => s,
        None => {
            let base: String = cmd[0]
                .rsplit('/')
                .next()
                .unwrap_or("agent")
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .take(20)
                .collect();
            let base = if base.is_empty() {
                "agent".into()
            } else {
                base
            };
            std::iter::once(base.clone())
                .chain((2..).map(|n| format!("{base}-{n}")))
                .find(|s| !running.contains(s))
                .context("no free session name")?
        }
    };
    if !valid_session(&session) || running.contains(&session) {
        bail!("session `{session}` is taken or not a valid name");
    }
    // One tmux server per session, so each gets only the variables passed to it.
    let mut inner: Vec<String> = [
        "tmux",
        "-L",
        &session,
        "new-session",
        "-d",
        "-s",
        &session,
        "--",
        "sh",
        "-c",
        "\"$@\"; echo \"[exited $?]\"; exec sh",
        "sh",
    ]
    .map(String::from)
    .to_vec();
    inner.extend_from_slice(cmd);
    exit_with(be.exec_argv(&m, &inner, pass, false))?;
    println!("Started `{session}`. Attach with: paddock box attach {name} {session}");
    println!("(detach again with Ctrl-b d)");
    Ok(())
}

fn attach(home: Option<&str>, name: &str, session: Option<String>) -> Result<()> {
    let m = boxes::claim(home, name, terminal(&[], true))?;
    let be = boxes::backend(&m.backend)?;
    let session = match session {
        Some(s) => Some(s),
        None => sessions(be.as_ref(), &m).into_iter().next(),
    };
    let cmd: Vec<String> = match &session {
        Some(s) if valid_session(s) => ["tmux", "-L", s, "attach", "-t", s]
            .map(String::from)
            .to_vec(),
        Some(s) => bail!("`{s}` is not a session name"),
        None => vec!["sh".into()],
    };
    let mut argv = be.exec_argv(&m, &cmd, &[], true);
    // tmux needs a UTF-8 locale and a terminal type inside.
    let at = argv.len() - cmd.len() - 1;
    argv.splice(
        at..at,
        ["-e", "TERM=xterm-256color", "-e", "LANG=C.UTF-8"].map(String::from),
    );
    exit_with(argv)
}

fn state(be: &dyn Backend, m: &Meta) -> Value {
    let running = be.running(m);
    let mut v = serde_json::to_value(m).unwrap_or_default();
    v["running"] = json!(running);
    v["sessions"] = json!(if running { sessions(be, m) } else { vec![] });
    v
}

fn list(home: Option<&str>, as_json: bool) -> Result<()> {
    let all = boxes::list(home);
    if as_json {
        let v: Vec<Value> = all
            .iter()
            .filter_map(|m| Some(state(boxes::backend(&m.backend).ok()?.as_ref(), m)))
            .collect();
        println!("{}", json!({ "boxes": v }));
        return Ok(());
    }
    if all.is_empty() {
        println!("No boxes. Make one with `paddock box create <site> <task>`.");
    }
    for m in all {
        let be = boxes::backend(&m.backend)?;
        let running = be.running(&m);
        let agents = if running {
            sessions(be.as_ref(), &m).join(", ")
        } else {
            String::new()
        };
        println!(
            "{:<32} {:<8} net={:<6} by={:<14} {}  {agents}",
            m.name,
            if running { "running" } else { "stopped" },
            m.net.as_str(),
            m.creator.as_deref().unwrap_or("you"),
            m.port
                .filter(|_| running)
                .map(|p| format!("127.0.0.1:{p}"))
                .unwrap_or_default(),
        );
    }
    Ok(())
}

fn diff(home: Option<&str>, name: &str, stat: bool, as_json: bool) -> Result<()> {
    let (m, be) = open(home, name)?;
    let warnings = boxes::collect(home, be.as_ref(), &m)?;
    let repo = boxes::dir(home, &m.name)?.join("repo.git");
    let files = boxes::code::changed_files(&repo)?;
    let review: Vec<String> = files
        .iter()
        .filter(|f| boxes::code::runs_on_host(f))
        .map(|f| {
            f.chars()
                .map(|c| if c.is_control() { '?' } else { c })
                .collect()
        })
        .collect();
    if as_json {
        let mut patch = boxes::code::diff(&repo, &[])?;
        let truncated = patch.len() > 200_000;
        patch.truncate(paddock_core::floor_char_boundary(&patch, 200_000));
        println!(
            "{}",
            json!({ "name": m.name, "files": files, "patch": patch, "truncated": truncated,
                    "warnings": warnings, "review": review })
        );
        return Ok(());
    }
    for w in &warnings {
        eprintln!("warning: {w}");
    }
    let extra: &[&str] = if stat { &["--stat"] } else { &[] };
    // The box wrote this text: no terminal escapes.
    let out: String = boxes::code::diff(&repo, extra)?
        .chars()
        .map(|c| {
            if c.is_control() && c != '\n' && c != '\t' {
                '?'
            } else {
                c
            }
        })
        .collect();
    if out.is_empty() {
        println!("No changes.");
    }
    print!("{out}");
    if !review.is_empty() {
        eprintln!(
            "Read these before running anything from the branch: {}",
            review.join(", ")
        );
    }
    Ok(())
}

fn keep(home: Option<&str>, name: &str, branch: Option<String>, to: Option<PathBuf>) -> Result<()> {
    let (m, be) = open(home, name)?;
    // Decided first: an empty box has no repository of yours to touch.
    let to = match (m.empty, to) {
        (true, Some(to)) if branch.is_none() => Some(destination(home, &to)?),
        (true, _) => {
            bail!("an empty box has no repository: `paddock box keep {name} --to <new folder>`")
        }
        (false, Some(_)) => bail!("--to is for empty boxes; this one is kept as a branch"),
        (false, None) => None,
    };
    for w in boxes::collect(home, be.as_ref(), &m)? {
        eprintln!("warning: {w}");
    }
    let repo = boxes::dir(home, &m.name)?.join("repo.git");
    if boxes::code::diff(&repo, &["--name-only"])?.is_empty() {
        bail!("the box changed nothing; there is nothing to keep");
    }
    if let Some(to) = to {
        boxes::code::export(&repo, &to)?;
        println!("Saved to {}. The box is still there.", to.display());
        println!("Something you don't trust wrote it: read it before you run it.");
        return Ok(());
    }
    let branch = branch.unwrap_or_else(|| format!("box/{}", m.name));
    boxes::code::keep(&repo, &m.root, &branch)?;
    println!(
        "Saved as branch `{branch}` in {}. Nothing was merged or pushed.",
        m.root.display()
    );
    println!("Its first commit holds the uncommitted changes you had when the box was made.");
    println!("The box is still there; `paddock box discard {name}` removes it.");
    Ok(())
}

/// Where `keep --to` writes: absolute, and never inside Paddock's own folder.
fn destination(home: Option<&str>, to: &Path) -> Result<PathBuf> {
    let to = match to.strip_prefix("~") {
        Ok(rest) => PathBuf::from(std::env::var_os("HOME").context("no HOME")?).join(rest),
        Err(_) => std::env::current_dir()?.join(to),
    };
    let name = to.file_name().context("name a new folder")?;
    let parent = to
        .parent()
        .context("name a new folder")?
        .canonicalize()
        .context("the folder to put it in doesn't exist")?;
    if parent.starts_with(paddock_core::paths::paddock_dir(home)?.canonicalize()?) {
        bail!("not inside Paddock's own folder");
    }
    Ok(parent.join(name))
}

fn discard(home: Option<&str>, name: &str, yes: bool) -> Result<()> {
    let (m, be) = open(home, name)?;
    if !yes {
        use std::io::{BufRead, IsTerminal, Write};
        if !std::io::stdin().is_terminal() {
            bail!("this deletes the box and its work; run it in a terminal or pass --yes");
        }
        print!("Type `{name}` to delete the box, its database and any work not kept: ");
        std::io::stdout().flush()?;
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        if line.trim() != name {
            bail!("not confirmed; nothing changed");
        }
    }
    boxes::discard(home, be.as_ref(), &m)?;
    unserve(home, &m.name);
    if let Some(env) = &m.capture {
        ingest_off(home, env)?;
    }
    println!("Discarded `{name}`.");
    Ok(())
}

fn stop(home: Option<&str>, name: Option<String>, all: bool) -> Result<()> {
    let targets = match (name, all) {
        (Some(n), false) => vec![boxes::load(home, &n)?],
        (None, true) => boxes::list(home),
        _ => bail!("name one box, or pass --all"),
    };
    let mut failed = Vec::new();
    for m in targets {
        match boxes::backend(&m.backend).and_then(|be| be.stop(&m)) {
            Ok(()) => println!("Stopped `{}`.", m.name),
            Err(e) => failed.push(format!("{}: {e}", m.name)),
        }
    }
    if !failed.is_empty() {
        bail!("{}", failed.join("; "));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_control_variables_are_never_passed() {
        for n in [
            "PADDOCK_API_TOKEN",
            "DOCKER_HOST",
            "CONTAINER_HOST",
            "CONTAINER_SSHKEY",
            "CONTAINER_CONNECTION",
            "CONTAINER_PASSPHRASE",
            "SSH_AUTH_SOCK",
            "A=b",
            "",
        ] {
            assert!(check_pass(&[n.into()]).is_err(), "{n}");
        }
        assert!(check_pass(&["PATH".into()]).is_ok());
    }

    #[test]
    fn the_api_cannot_use_a_box_its_owner_gave_more_to() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_str().unwrap();
        let m: Meta = serde_json::from_value(json!({
            "name": "shop--fix", "scope": "t", "root": "/x", "backend": "docker", "net": "allow",
            "allow": [], "model_port": null, "runtime": "php", "version": "8.4", "serve": null,
            "db": null, "capture": null, "agents": [], "cpus": "1", "memory": "1g",
            "created": 0, "port": null
        }))
        .unwrap();
        boxes::save(Some(home), &m).unwrap();
        let name = || "shop--fix".to_string();
        let ops = || {
            [
                BoxCmd::Exec {
                    name: name(),
                    pass: vec![],
                    cmd: vec!["env".into()],
                },
                BoxCmd::Diff {
                    name: name(),
                    stat: false,
                },
                BoxCmd::Keep {
                    name: name(),
                    branch: None,
                    to: None,
                },
            ]
        };
        for op in ops() {
            assert!(allowed_over_api(Some(home), &op).is_ok());
        }
        let pass = ["ANTHROPIC_API_KEY".to_string()];
        boxes::claim(Some(home), "shop--fix", terminal(&pass, false)).unwrap();
        for op in ops() {
            let e = allowed_over_api(Some(home), &op).unwrap_err().to_string();
            assert!(e.contains("ANTHROPIC_API_KEY"), "{e}");
        }
        assert!(allowed_over_api(
            Some(home),
            &BoxCmd::Stop {
                name: Some(name()),
                all: false
            }
        )
        .is_ok());
        let attach = BoxCmd::Attach {
            name: name(),
            session: None,
        };
        assert!(allowed_over_api(Some(home), &attach).is_err());
    }

    #[test]
    fn sqlite_copy_is_redacted_for_real() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("a.sqlite");
        sqlite(
            &db,
            "CREATE TABLE users (id integer, email text, password text, name text); \
                     INSERT INTO users VALUES (1, 'real@person.com', 'hunter2hunter2', 'Ann');",
        )
        .unwrap();
        assert_eq!(
            redact_sqlite(&db).unwrap(),
            ["users.email", "users.password"]
        );
        let bytes = std::fs::read(&db).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("real@person.com") && !text.contains("hunter2hunter2"));
        assert!(text.contains("Ann"));
    }

    fn parse(args: &str) -> BoxCmd {
        use clap::Parser;
        let line = ["paddock", "box"].into_iter().chain(args.split(' '));
        match crate::cli::Cli::try_parse_from(line).unwrap().command {
            crate::cli::Command::Box { command, .. } => command,
            _ => unreachable!(),
        }
    }

    // All refused before any engine is touched.
    #[test]
    fn an_agent_has_a_closed_list_of_verbs() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_str().unwrap();
        for args in [
            "stop --all",
            "allow shop --keep",
            "deny shop",
            "audit",
            "start empty--a",
            "logs empty--a",
            "attach empty--a",
            "agent empty--a -- sh",
            "db-reset empty--a",
            "exec empty--a --pass HOME -- env",
            "keep empty--a --to /tmp/x",
            "keep empty--a --branch main",
            "create --empty a --net open",
            "create --empty a --db raw",
            "create --empty a --allow-host evil.example",
            "create --empty a --model-port 11434",
            "create --empty a --pass-env-key KEY",
            "create --empty a --agent claude",
            "create --empty a --serve true",
            "create --empty a --runtime-version 1",
            "create --empty a --backend apple",
        ] {
            let e = run_agent(Some(home), "a1", parse(args)).unwrap_err();
            let e = e.to_string();
            assert!(e.contains("agent"), "{args}: {e}");
        }
    }

    #[test]
    fn the_api_cannot_open_sites_or_write_folders() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_str().unwrap();
        let m: Meta = serde_json::from_value(json!({
            "name": "empty--a", "scope": "t", "root": "", "backend": "docker", "net": "allow",
            "allow": [], "model_port": null, "runtime": "base", "version": "", "serve": null,
            "db": null, "capture": null, "agents": [], "cpus": "1", "memory": "1g",
            "created": 0, "port": null, "empty": true
        }))
        .unwrap();
        boxes::save(Some(home), &m).unwrap();
        for args in [
            "allow shop",
            "deny shop",
            "audit",
            "keep empty--a",
            "keep empty--a --to /tmp/x",
            "create --empty b --net open",
            "create --empty b --agent claude",
        ] {
            assert!(
                allowed_over_api(Some(home), &parse(args)).is_err(),
                "{args}"
            );
        }
        assert!(allowed_over_api(Some(home), &parse("create --empty b")).is_ok());
    }
}
