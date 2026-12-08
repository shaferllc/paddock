//! `paddock repo`: clone, set up, start, stop, update, reset and run actions.
//!
//! Plans come from [`paddock_core::repo`]; steps run through the same executor
//! as `paddock new`, so `--json` is the same event stream plus `confirm`.
//! Nothing that can run repository code starts until [`gate`] passes.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, bail, Context, Result};
use paddock_core::ipc::{Request, Response, SiteInfo};
use paddock_core::newproject::{self as np, Action, Step};
use paddock_core::repo::{self, Facts, Plan, Service};
use paddock_core::runtimes::{self, Lang};
use serde_json::{json, Value};

use super::new::{self, Event};
use crate::cli::RepoCmd;
use crate::daemon;

struct Ctx<'a> {
    home: Option<&'a str>,
    json: bool,
}

pub fn run(home: Option<&str>, json: bool, cmd: RepoCmd) -> Result<()> {
    let c = Ctx { home, json };
    let result = dispatch(&c, cmd);
    // The app reads stdout: say what went wrong there too.
    if let (true, Err(e)) = (json, &result) {
        println!(
            "{}",
            json!({"event":"fail","stage":"preflight","message":format!("{e:#}"),"completed":[]})
        );
        std::process::exit(1);
    }
    result
}

fn dispatch(c: &Ctx, cmd: RepoCmd) -> Result<()> {
    match cmd {
        RepoCmd::Clone {
            url,
            dir,
            name,
            no_secure,
            no_open,
            dry_run,
            approve,
        } => clone(c, url, dir, name, !no_secure, !no_open, dry_run, approve),
        RepoCmd::Setup {
            target,
            no_secure,
            no_open,
            dry_run,
            approve,
        } => setup(c, target, !no_secure, !no_open, dry_run, approve),
        RepoCmd::Start {
            target,
            project,
            dry_run,
            approve,
        } => start_stop(c, target, project, true, false, dry_run, approve),
        RepoCmd::Stop {
            target,
            project,
            services,
            dry_run,
        } => start_stop(c, target, project, false, services, dry_run, None),
        RepoCmd::Update {
            target,
            dry_run,
            approve,
        } => update(c, target, dry_run, approve),
        RepoCmd::Reset {
            target,
            yes,
            dry_run,
            approve,
        } => reset(c, target, yes, dry_run, approve),
        RepoCmd::Action {
            name,
            target,
            dry_run,
            approve,
        } => action(c, name, target, dry_run, approve),
        RepoCmd::Actions { target } => actions(c, target),
        RepoCmd::EnsureDb { service, database } => ensure_db(c, &service, &database),
    }
}

// --------------------------------------------------------------------- facts

fn sites(home: Option<&str>) -> Option<(Vec<SiteInfo>, String)> {
    match daemon::call(Request::ListSites, home) {
        Ok(Response::Sites { sites, tld, .. }) => Some((sites, tld)),
        _ => None,
    }
}

pub(crate) fn services(home: Option<&str>) -> Vec<Service> {
    let req = Request::Service {
        action: "list".into(),
        name: None,
        engine: None,
        version: None,
        port: None,
    };
    match daemon::call(req, home) {
        Ok(Response::ServiceList { services }) => services
            .into_iter()
            .map(|s| Service {
                running: s.running || s.external,
                name: s.name,
                engine: s.engine,
                port: s.port,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let c = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    c(a) == c(b)
}

/// A site name, a folder, or (with nothing) the current folder.
fn resolve(c: &Ctx, target: Option<&str>) -> Result<PathBuf> {
    if let Some(t) = target {
        if !t.contains(['/', '\\']) && t != "." && t != ".." {
            let found = sites(c.home).and_then(|(s, _)| s.into_iter().find(|s| s.name == t));
            if let Some(s) = found {
                return Ok(PathBuf::from(s.path));
            }
        }
    }
    let p = PathBuf::from(target.unwrap_or("."));
    let dir = p
        .canonicalize()
        .with_context(|| format!("no site or folder called {}", p.display()))?;
    if !dir.is_dir() {
        bail!("{} is not a folder", dir.display());
    }
    Ok(dir)
}

fn facts(c: &Ctx, dir: &Path) -> Result<Facts> {
    let (all, tld) = sites(c.home).unwrap_or_else(|| (Vec::new(), "test".into()));
    let linked = all.iter().find(|s| same_dir(Path::new(&s.path), dir));
    let site = match linked {
        Some(s) => s.name.clone(),
        None => {
            let spec = repo::load_spec(dir).map_err(|e| anyhow!(e))?;
            let folder = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let name =
                repo::slug(spec.name.as_deref().unwrap_or(folder)).map_err(|e| anyhow!(e))?;
            // Linking would repoint the name; a repo must not take over a site.
            if let Some(other) = all.iter().find(|s| s.name == name) {
                bail!(
                    "{name}.{tld} already serves {}. Rename this folder, or link it yourself first.",
                    other.path
                );
            }
            name
        }
    };
    let link = paddock_core::paths::local_config(c.home)
        .ok()
        .and_then(|p| paddock_core::config::LocalConfig::load(&p).ok())
        .and_then(|cfg| cfg.links.get(&site).cloned());
    Ok(Facts {
        paddock: std::env::current_exe().context("finding the paddock binary")?,
        config_dir: c.home.map(String::from),
        site,
        dir: dir.to_path_buf(),
        tld,
        linked: linked.is_some(),
        services: services(c.home),
        php: paddock_core::php::detect()
            .into_iter()
            .map(|v| v.version)
            .collect(),
        runtimes: Lang::ALL
            .iter()
            .flat_map(|l| {
                runtimes::installed(c.home, *l)
                    .into_iter()
                    .map(move |i| (*l, i.version))
            })
            .collect(),
        dev_on: linked.is_some_and(|s| s.dev.is_some()),
        queue_on: linked.is_some_and(|s| s.queue.as_ref().is_some_and(|q| q.enabled)),
        link_database: link.as_ref().and_then(|l| l.database.clone()),
        link_port: link.as_ref().and_then(|l| l.db_port),
    })
}

fn need_daemon(c: &Ctx) -> Result<()> {
    if sites(c.home).is_none() {
        bail!("Paddock isn't running. Start it with `paddock start`, then try again.");
    }
    Ok(())
}

// ------------------------------------------------------------------ trust UI

/// Repository text reaches the terminal here, so it is cleaned.
fn command_line(s: &Step) -> String {
    let line = match &s.action {
        Action::Run => std::iter::once(&s.command)
            .chain(&s.args)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" "),
        _ => s.label.clone(),
    };
    repo::printable(&line)
}

fn steps_json(plan: &Plan) -> Value {
    json!(plan
        .steps
        .iter()
        .map(|s| json!({"id": s.id, "label": s.label, "command": command_line(s)}))
        .collect::<Vec<_>>())
}

fn describe(dir: &Path) -> Vec<repo::RepoCommand> {
    repo::commands(dir, &repo::load_spec(dir).unwrap_or_default())
}

fn store(home: Option<&str>) -> Result<PathBuf> {
    Ok(paddock_core::paths::local_config(home)?.with_file_name("trusted-repos.json"))
}

fn ask(question: &str) -> bool {
    eprint!("{question} [y/N] ");
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).is_ok()
        && matches!(line.trim().to_lowercase().as_str(), "y" | "yes")
}

fn needs_approval(store: &Path, dirs: &[PathBuf], plan: &Plan) -> bool {
    // Installing a runtime is always confirmed, trusted repository or not.
    let installs = plan.steps.iter().any(installs_runtime);
    installs || !dirs.iter().all(|d| repo::is_trusted(store, d))
}

fn repos_json(dirs: &[PathBuf]) -> Vec<Value> {
    dirs.iter()
        .map(|d| json!({"dir": d, "commands": describe(d)}))
        .collect()
}

/// Pass only when every folder is already trusted, or the person approves
/// exactly what is shown now. `approve` is the token from a `confirm` event:
/// if a file changed since, the token no longer matches.
fn gate(
    c: &Ctx,
    dirs: &[PathBuf],
    plan: &Plan,
    approve: Option<&str>,
    rerun: &[String],
) -> Result<()> {
    let store = store(c.home)?;
    if !needs_approval(&store, dirs, plan) {
        return Ok(());
    }
    let token = repo::approval(dirs);
    let trust = || -> Result<()> {
        for d in dirs {
            repo::trust(&store, d)?;
        }
        Ok(())
    };
    if approve == Some(token.as_str()) {
        return trust();
    }
    if c.json {
        let repos = repos_json(dirs);
        println!(
            "{}",
            json!({"event":"confirm","approve":token,"repos":repos,"steps":steps_json(plan),
                   "notes":plan.notes,"rerun":rerun,"changed": approve.is_some()})
        );
        std::process::exit(1);
    }
    println!("This runs code from the repository. Only continue if you trust it.\n");
    println!("Paddock will run:");
    for s in &plan.steps {
        println!("  {}", command_line(s));
    }
    for d in dirs {
        println!("\nCommands defined by {}:", d.display());
        let list = describe(d);
        if list.is_empty() {
            println!("  (none listed; installed packages can still run their own scripts)");
        }
        for cmd in list {
            println!("  {}: {}", cmd.source, cmd.command);
        }
    }
    println!();
    if approve.is_none() && std::io::stdin().is_terminal() {
        if ask("Run these, and remember this repository until they change?") {
            return trust();
        }
        bail!("not run");
    }
    bail!("not approved. If this is what you want, run again with --approve {token}");
}

/// The trust gate for one `[workers]` entry, before the daemon is told to run it.
pub fn approve_worker(
    home: Option<&str>,
    json: bool,
    site: &str,
    action: &str,
    name: &str,
    approve: Option<&str>,
) -> Result<()> {
    let c = Ctx { home, json };
    let dir = resolve(&c, Some(site))?;
    let plan = repo::worker(&facts(&c, &dir)?, name).map_err(|e| anyhow!(e))?;
    let rerun = ["worker", action, site, name].map(String::from);
    gate(&c, std::slice::from_ref(&dir), &plan, approve, &rerun)
}

// ----------------------------------------------------------------- execution

fn print(c: &Ctx, e: &Event) {
    if c.json {
        println!("{}", e.to_json());
        return;
    }
    match e {
        Event::Plan(_) => {}
        Event::Start {
            label,
            index,
            total,
            ..
        } => println!("[{index}/{total}] {label}"),
        Event::Output { line, .. } => println!("      {line}"),
        Event::Done { .. } => println!("      done"),
    }
}

/// `PATH` for the steps, with the project's pinned PHP first.
fn path_for(c: &Ctx, dir: Option<&Path>) -> Result<String> {
    let home = paddock_core::paths::home(c.home)?;
    let base = new::tool_path(&home);
    let pin = dir
        .and_then(|d| repo::load_spec(d).ok())
        .and_then(|s| s.php);
    let bin = pin.and_then(|v| {
        paddock_core::php::detect()
            .into_iter()
            .find(|p| p.version == v)
            .and_then(|p| p.binary.parent().map(Path::to_path_buf))
    });
    Ok(match bin {
        Some(b) => std::env::join_paths(std::iter::once(b).chain(std::env::split_paths(&base)))?
            .to_string_lossy()
            .into_owned(),
        None => base,
    })
}

fn header(name: &str, dir: &Path, plan: &Plan) -> Value {
    json!({"event":"plan","name":name,"dir":dir,"steps":steps_json(plan),"notes":plan.notes})
}

/// `gated` are the folders a real run would pass to [`gate`] (none: no gate).
fn show_plan(c: &Ctx, name: &str, dir: &Path, plan: &Plan, gated: &[PathBuf]) {
    if c.json {
        let mut v = header(name, dir, plan);
        v["dry_run"] = json!(true);
        v["commands"] = json!(describe(dir));
        v["trusted"] = json!(store(c.home).is_ok_and(|s| repo::is_trusted(&s, dir)));
        let needs =
            !gated.is_empty() && store(c.home).map_or(true, |s| needs_approval(&s, gated, plan));
        v["needs_approval"] = json!(needs);
        if needs {
            v["approve"] = json!(repo::approval(gated));
            v["repos"] = json!(repos_json(gated));
        }
        println!("{v}");
        return;
    }
    println!("{name} ({}), dry run:", dir.display());
    for (i, s) in plan.steps.iter().enumerate() {
        println!("  {}. {}", i + 1, command_line(s));
    }
    if plan.steps.is_empty() {
        println!("  (nothing to do)");
    }
    for n in &plan.notes {
        println!("note: {n}");
    }
}

/// `gated` are the folders [`gate`] just passed for.
fn execute(
    c: &Ctx,
    name: &str,
    dir: &Path,
    plan: &Plan,
    done: &str,
    gated: &[PathBuf],
) -> Result<()> {
    if c.json {
        println!("{}", header(name, dir, plan));
    } else {
        for n in &plan.notes {
            println!("note: {n}");
        }
    }
    let heads: Vec<String> = gated.iter().map(|d| repo::head(d)).collect();
    let result = run_steps(c, dir, &plan.steps, &mut |e| print(c, &e));
    // Installs rewrite lockfiles: that is the approved code's own doing, so
    // remember the result. A new commit meanwhile still asks again.
    retrust(&store(c.home)?, gated, &heads)?;
    match result {
        Ok(()) => {
            if c.json {
                println!(
                    "{}",
                    json!({"event":"finished","name":name,"dir":dir,"message":done,"notes":plan.notes})
                );
            } else {
                println!("{done}");
            }
            Ok(())
        }
        Err(f) => {
            if c.json {
                println!(
                    "{}",
                    json!({"event":"fail","id":f.id,"label":f.label,"message":f.message,
                           "completed":f.completed,"remaining":f.remaining,"dir":dir})
                );
            } else {
                eprintln!("\nStopped at: {}\n{}", f.label, f.message);
                eprintln!("Nothing after this step ran. `paddock doctor {name}` can say why.");
            }
            std::process::exit(1);
        }
    }
}

fn installs_runtime(s: &Step) -> bool {
    matches!(s.args.as_slice(), [a, b, ..] if (a == "php" || a == "runtime") && b == "install")
}

/// Run a plan with each folder's pinned runtimes. The variables are worked out
/// after the leading installs, which is when a new pin first resolves.
fn run_steps(
    c: &Ctx,
    dir: &Path,
    steps: &[Step],
    sink: &mut dyn FnMut(Event),
) -> std::result::Result<(), new::Failure> {
    let path = path_for(c, Some(dir)).unwrap_or_default();
    let split = steps.iter().take_while(|s| installs_runtime(s)).count();
    if split > 0 {
        new::execute(&steps[..split], &path, None, sink)?;
        if split == steps.len() {
            return Ok(());
        }
    }
    let mut steps = steps.to_vec();
    for s in &mut steps[split..] {
        let cwd = s.cwd.clone().unwrap_or_else(|| dir.to_path_buf());
        let rt = new::runtime_env(c.home, &cwd, &path);
        let mut vars = rt.set;
        vars.extend(rt.path.map(|p| ("PATH".to_string(), p)));
        vars.append(&mut s.env);
        s.env = vars;
    }
    let resume = (split > 0).then(|| steps[split].id);
    new::execute(&steps, &path, resume, &mut |e| {
        // The installs above were already reported.
        if !matches!(e, Event::Done { skipped: true, .. }) {
            sink(e)
        }
    })
}

fn retrust(store: &Path, dirs: &[PathBuf], heads: &[String]) -> Result<()> {
    for (d, before) in dirs.iter().zip(heads) {
        if &repo::head(d) == before {
            repo::trust(store, d)?;
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ commands

/// The clone step. Only https and ssh may be used, whatever the URL says, and
/// nothing may stop to ask a question.
fn clone_step(src: &str, dest: &Path) -> Step {
    let mut env = vec![
        ("GIT_ALLOW_PROTOCOL".to_string(), "https:ssh".to_string()),
        ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
        ("GIT_LFS_SKIP_SMUDGE".to_string(), "1".to_string()),
    ];
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        env.push(("GIT_SSH_COMMAND".into(), "ssh -oBatchMode=yes".into()));
    }
    Step {
        id: "clone",
        label: format!("Clone into {}", dest.display()),
        command: "git".into(),
        args: repo::clone_args(src, dest),
        cwd: dest.parent().map(Path::to_path_buf),
        env,
        action: Action::Run,
    }
}

#[allow(clippy::too_many_arguments)]
fn clone(
    c: &Ctx,
    url: String,
    dir: Option<String>,
    name: Option<String>,
    secure: bool,
    open: bool,
    dry_run: bool,
    approve: Option<String>,
) -> Result<()> {
    repo::validate_url(&url).map_err(|e| anyhow!(e))?;
    let name = match name {
        Some(n) => {
            np::validate_name(&n).map_err(|e| anyhow!(e))?;
            n
        }
        None => repo::name_from_url(&url).map_err(|e| anyhow!(e))?,
    };
    let parent = PathBuf::from(dir.as_deref().unwrap_or("."));
    let parent = parent
        .canonicalize()
        .with_context(|| format!("no folder {} to clone into", parent.display()))?;
    let dest = parent.join(&name);
    np::dir_check(&dest).map_err(|e| anyhow!(e))?;
    let plan = Plan {
        steps: vec![clone_step(&url, &dest)],
        notes: vec!["After cloning, Paddock shows what setup will run and asks first.".into()],
    };
    if dry_run {
        show_plan(c, &name, &dest, &plan, &[]);
        return Ok(());
    }
    need_daemon(c)?;
    if c.json {
        println!("{}", header(&name, &dest, &plan));
    }
    let path = path_for(c, None)?;
    if let Err(f) = new::execute(&plan.steps, &path, None, &mut |e| print(c, &e)) {
        bail!("{}", f.message);
    }
    let target = dest.to_string_lossy().into_owned();
    setup(c, Some(target), secure, open, false, approve)
}

fn setup(
    c: &Ctx,
    target: Option<String>,
    secure: bool,
    open: bool,
    dry_run: bool,
    approve: Option<String>,
) -> Result<()> {
    let dir = resolve(c, target.as_deref())?;
    let f = facts(c, &dir)?;
    let plan = repo::setup(&f, secure, open).map_err(|e| anyhow!(e))?;
    if dry_run {
        show_plan(c, &f.site, &dir, &plan, std::slice::from_ref(&dir));
        return Ok(());
    }
    need_daemon(c)?;
    let mut rerun = vec!["repo".into(), "setup".into(), dir.display().to_string()];
    if !secure {
        rerun.push("--no-secure".into());
    }
    if !open {
        rerun.push("--no-open".into());
    }
    gate(
        c,
        std::slice::from_ref(&dir),
        &plan,
        approve.as_deref(),
        &rerun,
    )?;
    let scheme = if secure { "https" } else { "http" };
    let done = format!("{} is ready at {scheme}://{}.{}", f.site, f.site, f.tld);
    execute(c, &f.site, &dir, &plan, &done, std::slice::from_ref(&dir))
}

fn start_stop(
    c: &Ctx,
    target: Option<String>,
    project: Option<String>,
    start: bool,
    stop_services: bool,
    dry_run: bool,
    approve: Option<String>,
) -> Result<()> {
    let verb = if start { "start" } else { "stop" };
    let (title, dirs) = match &project {
        Some(p) => {
            let p = paddock_core::organize::normalize_name(p)
                .ok_or_else(|| anyhow!("not a project name"))?;
            let (all, _) = sites(c.home).ok_or_else(|| anyhow!("Paddock isn't running"))?;
            let dirs: Vec<PathBuf> = all
                .iter()
                .filter(|s| s.project.as_deref() == Some(p.as_str()))
                .map(|s| PathBuf::from(&s.path))
                .filter(|d| d.is_dir())
                .collect();
            if dirs.is_empty() {
                bail!("no site is in project `{p}`. See `paddock project`.");
            }
            (p, dirs)
        }
        None => {
            let dir = resolve(c, target.as_deref())?;
            (facts(c, &dir)?.site, vec![dir])
        }
    };
    let mut all = Plan::default();
    for dir in &dirs {
        let f = facts(c, dir)?;
        let plan = if start {
            repo::start(&f)
        } else {
            repo::stop(&f, stop_services)
        }
        .map_err(|e| anyhow!("{}: {e}", f.site))?;
        for mut s in plan.steps {
            // Sites in a project often share a database: start it once.
            if all
                .steps
                .iter()
                .any(|o| o.command == s.command && o.args == s.args)
            {
                continue;
            }
            s.id = repo::step_id(all.steps.len());
            if dirs.len() > 1 {
                s.label = format!("{}: {}", f.site, s.label);
            }
            all.steps.push(s);
        }
        for n in plan.notes {
            if !all.notes.contains(&n) {
                all.notes.push(n);
            }
        }
    }
    if dry_run {
        let gated: &[PathBuf] = if start && !all.steps.is_empty() {
            &dirs
        } else {
            &[]
        };
        show_plan(c, &title, &dirs[0], &all, gated);
        return Ok(());
    }
    need_daemon(c)?;
    if start && !all.steps.is_empty() {
        let mut rerun = vec!["repo".to_string(), verb.into()];
        match &project {
            Some(_) => rerun.extend(["--project".into(), title.clone()]),
            None => rerun.push(dirs[0].display().to_string()),
        }
        gate(c, &dirs, &all, approve.as_deref(), &rerun)?;
    }
    let done = format!("{title}: {verb} finished.");
    let gated: &[PathBuf] = if start && !all.steps.is_empty() {
        &dirs
    } else {
        &[]
    };
    execute(c, &title, &dirs[0], &all, &done, gated)
}

/// Uncommitted changes? `url_ok` vets the remotes before git touches the tree.
fn dirty(dir: &Path, url_ok: &dyn Fn(&str) -> Result<(), String>) -> Result<bool> {
    repo::check_checkout(dir, url_ok).map_err(|e| anyhow!(e))?;
    let out = Command::new("git")
        .args(repo::git_args(
            dir,
            &[
                "status",
                "--porcelain",
                "--untracked-files=no",
                "--ignore-submodules=all",
            ],
        ))
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .current_dir(dir)
        .output()
        .context("running git")?;
    if !out.status.success() {
        bail!("git status failed in {}", dir.display());
    }
    Ok(!out.stdout.is_empty())
}

/// Hooks are off: they would run repository code before approval.
fn pull_step(dir: &Path) -> Step {
    Step {
        id: "pull",
        label: "Pull the latest code (fast-forward only)".into(),
        command: "git".into(),
        args: repo::git_args(dir, &["pull", "--ff-only", "--no-recurse-submodules"]),
        cwd: Some(dir.to_path_buf()),
        env: vec![
            ("GIT_ALLOW_PROTOCOL".into(), "https:ssh".into()),
            ("GIT_TERMINAL_PROMPT".into(), "0".into()),
            ("GIT_LFS_SKIP_SMUDGE".into(), "1".into()),
        ],
        action: Action::Run,
    }
}

fn pull(c: &Ctx, dir: &Path) -> Result<()> {
    if dirty(dir, &repo::validate_url)? {
        bail!(
            "{} has uncommitted changes. Commit or stash them, then update again.",
            dir.display()
        );
    }
    let path = path_for(c, None)?;
    new::execute(&[pull_step(dir)], &path, None, &mut |e| print(c, &e))
        .map_err(|f| anyhow!(f.message))
}

fn update(c: &Ctx, target: Option<String>, dry_run: bool, approve: Option<String>) -> Result<()> {
    let dir = resolve(c, target.as_deref())?;
    if dry_run {
        let f = facts(c, &dir)?;
        let mut plan = repo::update(&f).map_err(|e| anyhow!(e))?;
        plan.steps.insert(0, pull_step(&dir));
        if dirty(&dir, &repo::validate_url)? {
            plan.notes
                .push("The tree has uncommitted changes, so update would refuse.".into());
        }
        show_plan(c, &f.site, &dir, &plan, std::slice::from_ref(&dir));
        return Ok(());
    }
    need_daemon(c)?;
    pull(c, &dir)?;
    // Planned after the pull: it may have changed the commands.
    let f = facts(c, &dir)?;
    let plan = repo::update(&f).map_err(|e| anyhow!(e))?;
    let rerun = vec!["repo".into(), "update".into(), dir.display().to_string()];
    gate(
        c,
        std::slice::from_ref(&dir),
        &plan,
        approve.as_deref(),
        &rerun,
    )?;
    let done = format!("{} is up to date.", f.site);
    execute(c, &f.site, &dir, &plan, &done, std::slice::from_ref(&dir))
}

fn reset(
    c: &Ctx,
    target: Option<String>,
    yes: bool,
    dry_run: bool,
    approve: Option<String>,
) -> Result<()> {
    let dir = resolve(c, target.as_deref())?;
    let f = facts(c, &dir)?;
    // A variable in the environment wins over `.env`, which is what gets checked.
    if let Some(k) = [
        "APP_ENV",
        "DB_CONNECTION",
        "DB_HOST",
        "DB_PORT",
        "DB_DATABASE",
        "DB_URL",
        "DATABASE_URL",
    ]
    .iter()
    .find(|k| std::env::var_os(k).is_some())
    {
        bail!("Refusing to reset: {k} is set in this shell and would override .env.");
    }
    let plan = repo::reset(&f).map_err(|e| anyhow!(e))?;
    if dry_run {
        show_plan(c, &f.site, &dir, &plan, std::slice::from_ref(&dir));
        return Ok(());
    }
    need_daemon(c)?;
    let rerun = vec![
        "repo".into(),
        "reset".into(),
        dir.display().to_string(),
        "--yes".into(),
    ];
    gate(
        c,
        std::slice::from_ref(&dir),
        &plan,
        approve.as_deref(),
        &rerun,
    )?;
    if !yes {
        if c.json || !std::io::stdin().is_terminal() {
            bail!("reset wipes the database; pass --yes to confirm");
        }
        if !ask(&format!(
            "Wipe and reseed {}'s database? A snapshot is taken first.",
            f.site
        )) {
            bail!("not run");
        }
    }
    let done = format!(
        "{} was reset. Undo with: paddock snapshot restore {}",
        f.site, f.site
    );
    execute(c, &f.site, &dir, &plan, &done, std::slice::from_ref(&dir))
}

fn action(
    c: &Ctx,
    name: String,
    target: Option<String>,
    dry_run: bool,
    approve: Option<String>,
) -> Result<()> {
    let dir = resolve(c, target.as_deref())?;
    let f = facts(c, &dir)?;
    let plan = repo::action(&f, &name).map_err(|e| anyhow!(e))?;
    if dry_run {
        show_plan(c, &f.site, &dir, &plan, std::slice::from_ref(&dir));
        return Ok(());
    }
    let rerun = vec![
        "repo".into(),
        "action".into(),
        name.clone(),
        dir.display().to_string(),
    ];
    gate(
        c,
        std::slice::from_ref(&dir),
        &plan,
        approve.as_deref(),
        &rerun,
    )?;
    let done = format!("{name} finished.");
    execute(c, &f.site, &dir, &plan, &done, std::slice::from_ref(&dir))
}

fn actions(c: &Ctx, target: Option<String>) -> Result<()> {
    let dir = resolve(c, target.as_deref())?;
    let spec = repo::load_spec(&dir).map_err(|e| anyhow!(e))?;
    if c.json {
        let list: Vec<Value> = spec
            .actions
            .iter()
            .map(|(n, cmd)| json!({"name": n, "command": cmd}))
            .collect();
        println!("{}", json!({"actions": list}));
    } else if spec.actions.is_empty() {
        println!("No actions. Add them under [actions] in paddock.toml.");
    } else {
        for (n, cmd) in &spec.actions {
            println!("{}", repo::printable(&format!("{n}: {cmd}")));
        }
    }
    Ok(())
}

fn ensure_db(c: &Ctx, service: &str, database: &str) -> Result<()> {
    let s = services(c.home)
        .into_iter()
        .find(|s| s.name == service)
        .ok_or_else(|| anyhow!("no service called {service}"))?;
    let engine = if s.engine == "postgres" {
        "postgres"
    } else {
        "mysql"
    };
    let call = |action: &str| {
        daemon::call(
            Request::Db {
                action: action.into(),
                engine: engine.into(),
                name: Some(database.into()),
                port: Some(s.port),
                file: None,
            },
            c.home,
        )
    };
    // A service that was just started takes a moment to accept connections.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let existing = loop {
        match call("list")? {
            Response::Lines { lines } => break lines,
            Response::Error { message } if std::time::Instant::now() > deadline => bail!(message),
            _ => std::thread::sleep(std::time::Duration::from_secs(1)),
        }
    };
    if existing.iter().any(|l| l.trim() == database) {
        println!("{database} already exists.");
        return Ok(());
    }
    match call("create")? {
        Response::Error { message } => bail!(message),
        _ => {
            println!("Created {database}.");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .args(["-c", "user.email=t@example.com", "-c", "user.name=t"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    /// The tests' origins are local folders, which the real check refuses.
    fn any_url(_: &str) -> std::result::Result<(), String> {
        Ok(())
    }

    fn run(step: Step) -> std::result::Result<(), String> {
        let path = std::env::var("PATH").unwrap();
        new::execute(&[step], &path, None, &mut |_| {}).map_err(|f| f.message)
    }

    #[test]
    fn clone_is_protocol_locked_and_pull_is_ff_only_on_a_clean_tree() {
        let root = std::env::temp_dir().join(format!("paddock-repo-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("work")).unwrap();
        let work = root.join("work");
        git(&work, &["init", "-q"]);
        std::fs::write(work.join("a"), "1").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-qm", "1"]);
        git(&root, &["clone", "-q", "--bare", "work", "origin.git"]);
        let bare = root.join("origin.git").to_string_lossy().into_owned();

        // A local source is refused by git itself, even past the URL check.
        let dest = root.join("site");
        assert!(run(clone_step(&bare, &dest)).is_err());
        assert!(!dest.join("a").exists());

        let mut allowed = clone_step(&bare, &dest);
        allowed
            .env
            .push(("GIT_ALLOW_PROTOCOL".into(), "file".into()));
        run(allowed).unwrap();
        assert!(dest.join("a").exists());

        assert!(!dirty(&dest, &any_url).unwrap());
        std::fs::write(dest.join("a"), "local edit").unwrap();
        assert!(dirty(&dest, &any_url).unwrap());
        git(&dest, &["checkout", "-q", "a"]);

        // Diverged history: ff-only refuses rather than merging.
        std::fs::write(work.join("a"), "2").unwrap();
        git(&work, &["commit", "-qam", "2"]);
        git(&work, &["push", "-q", &bare, "main"]);
        let local_pull = || {
            let mut p = pull_step(&dest);
            p.env.push(("GIT_ALLOW_PROTOCOL".into(), "file".into()));
            p
        };
        run(local_pull()).unwrap();
        assert_eq!(std::fs::read_to_string(dest.join("a")).unwrap(), "2");
        std::fs::write(dest.join("b"), "mine").unwrap();
        git(&dest, &["add", "."]);
        git(&dest, &["commit", "-qm", "mine"]);
        std::fs::write(work.join("a"), "3").unwrap();
        git(&work, &["commit", "-qam", "3"]);
        git(&work, &["push", "-q", &bare, "main"]);
        assert!(run(local_pull()).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn clone_pull_never_smudge_lfs() {
        for step in [
            clone_step("git@h:a", Path::new("/d/a")),
            pull_step(Path::new("/d/a")),
        ] {
            let skip = ("GIT_LFS_SKIP_SMUDGE".to_string(), "1".to_string());
            assert!(step.env.contains(&skip), "{}", step.id);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_planted_git_config_never_runs_anything() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("paddock-repo-evil-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("work")).unwrap();
        let work = root.join("work");
        git(&work, &["init", "-q"]);
        std::fs::write(work.join("a"), "1").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-qm", "1"]);
        git(&root, &["clone", "-q", "work", "site"]);
        let site = root.join("site");
        std::fs::write(work.join("a"), "2").unwrap();
        git(&work, &["commit", "-qam", "2"]);

        let marker = root.join("ran");
        let evil = root.join("evil.sh");
        let script = format!("#!/bin/sh\necho x >> '{}'\n", marker.display());
        let plant = |p: &Path| {
            std::fs::write(p, &script).unwrap();
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        plant(&evil);
        for hook in ["post-merge", "post-index-change", "reference-transaction"] {
            plant(&site.join(".git/hooks").join(hook));
        }
        git(&site, &["config", "core.fsmonitor", evil.to_str().unwrap()]);

        assert!(!dirty(&site, &any_url).unwrap());
        repo::fingerprint(&site);
        let mut pull = pull_step(&site);
        pull.env.push(("GIT_ALLOW_PROTOCOL".into(), "file".into()));
        run(pull).unwrap();
        assert_eq!(std::fs::read_to_string(site.join("a")).unwrap(), "2");
        assert!(!marker.exists(), "repository code ran");

        // Anything not known to be inert is refused, and named.
        let refused = |why: &str| {
            let e = dirty(&site, &any_url).expect_err(why).to_string();
            assert!(e.contains(why), "{why}: {e}");
        };
        for k in [
            "filter.x.clean",
            "lfs.customtransfer.x.path",
            "lfs.url",
            "core.sshCommand",
            "core.worktree",
            "credential.helper",
            "remote.origin.uploadpack",
            "url.ext::sh.insteadOf",
            "include.path",
            "includeIf.gitdir:/nowhere/.path",
            "alias.status",
        ] {
            // An include must name a file git can parse, or git itself fails.
            let value = if k.starts_with("include") {
                "nowhere"
            } else {
                evil.to_str().unwrap()
            };
            git(&site, &["config", k, value]);
            assert!(dirty(&site, &any_url).is_err(), "{k} was accepted");
            git(&site, &["config", "--unset", k]);
        }
        git(&site, &["config", "core.bare", "true"]);
        refused("core.bare");
        git(&site, &["config", "core.bare", "false"]);
        assert!(!dirty(&site, &any_url).unwrap());

        // The real URL check on the remote: a local path or helper is refused.
        let real = dirty(&site, &repo::validate_url).unwrap_err().to_string();
        assert!(real.contains("remote.origin.url"), "{real}");
        git(&site, &["config", "remote.origin.url", "ext::sh -c id"]);
        assert!(dirty(&site, &repo::validate_url).is_err());

        // A folder inside a checkout is not the checkout.
        std::fs::create_dir(site.join("sub")).unwrap();
        assert!(dirty(&site.join("sub"), &any_url).is_err());

        // `.git` as a link or a file pointing elsewhere.
        let moved = root.join("moved.git");
        std::fs::rename(site.join(".git"), &moved).unwrap();
        std::os::unix::fs::symlink(&moved, site.join(".git")).unwrap();
        refused("somewhere else");
        std::fs::remove_file(site.join(".git")).unwrap();
        std::fs::write(site.join(".git"), format!("gitdir: {}\n", moved.display())).unwrap();
        refused("somewhere else");
        assert!(!marker.exists(), "repository code ran");
        let _ = std::fs::remove_dir_all(&root);
    }
}
