//! `paddock workflow` — Durable Workflow (`durable-workflow/workflow`) sites.
//!
//! Detection and planning live in `paddock_core::workflow` (pure, tested); this
//! file adds the live facts (daemon site list, running Redis, worker processes,
//! `php artisan migrate:status`) and renders them. Every read is read-only.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use paddock_core::ipc::{Request, Response, SiteInfo};
use paddock_core::workflow::{self as wf, WorkflowInfo};
use serde_json::json;

use crate::checks::{Check, Checks, Report, Status};
use crate::daemon;

pub const CATEGORY: &str = "Workflows";

/// A resolved target: a linked site, or just the current directory when the
/// daemon is not reachable.
struct Target {
    name: String,
    path: PathBuf,
    url: Option<String>,
    php: Option<String>,
}

fn target(home: Option<&str>, site: Option<String>) -> Result<Target> {
    let cwd = std::env::current_dir().context("resolving current directory")?;
    let name = match &site {
        Some(n) => n.to_lowercase(),
        None => cwd
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_lowercase)
            .context("could not derive a site name from the current directory")?,
    };
    match daemon::call(Request::ListSites, home) {
        Ok(Response::Sites {
            sites, http_port, ..
        }) => {
            // Without a name, prefer the site whose path is the cwd.
            let found = sites
                .iter()
                .find(|s| s.name == name)
                .or_else(|| {
                    site.is_none()
                        .then(|| sites.iter().find(|s| Path::new(&s.path) == cwd))
                        .flatten()
                })
                .cloned();
            match found {
                Some(s) => Ok(Target {
                    url: Some(crate::commands::local::browser_url(&s, http_port)),
                    name: s.name,
                    path: PathBuf::from(s.path),
                    php: s.php,
                }),
                None if site.is_some() => {
                    anyhow::bail!("no local site named `{name}` (try `paddock link .`)")
                }
                None => Ok(Target {
                    name,
                    path: cwd,
                    url: None,
                    php: None,
                }),
            }
        }
        _ if site.is_some() => anyhow::bail!("the daemon is not running, so `{name}` can't be located (run from the project directory instead)"),
        _ => Ok(Target {
            name,
            path: cwd,
            url: None,
            php: None,
        }),
    }
}

/// Is a local Redis (or Valkey, which speaks the same protocol) running?
fn redis_running(home: Option<&str>) -> bool {
    let req = Request::Service {
        action: "list".into(),
        name: None,
        engine: None,
        version: None,
        port: None,
    };
    match daemon::call(req, home) {
        Ok(Response::ServiceList { services }) => services
            .iter()
            .any(|s| s.running && matches!(s.engine.as_str(), "redis" | "valkey" | "keydb")),
        _ => false,
    }
}

/// Pids of `queue:work` / Horizon processes whose cwd is `project`.
fn workers_running(project: &Path) -> Vec<u32> {
    let Ok(ps) = Command::new("ps").args(["-axo", "pid=,command="]).output() else {
        return Vec::new();
    };
    let pids = wf::worker_pids(&String::from_utf8_lossy(&ps.stdout));
    if pids.is_empty() {
        return pids;
    }
    let list = pids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let Ok(out) = Command::new("lsof")
        .args(["-a", "-d", "cwd", "-Fpn", "-p", &list])
        .output()
    else {
        return Vec::new();
    };
    let canon = project.canonicalize().unwrap_or(project.to_path_buf());
    cwd_matches(&String::from_utf8_lossy(&out.stdout), &canon)
}

/// Parse `lsof -Fpn` (`p<pid>` then `n<path>`) into the pids whose cwd is `project`.
fn cwd_matches(lsof: &str, project: &Path) -> Vec<u32> {
    let mut pid = None;
    let mut hits = Vec::new();
    for l in lsof.lines() {
        if let Some(p) = l.strip_prefix('p') {
            pid = p.parse::<u32>().ok();
        } else if let Some(n) = l.strip_prefix('n') {
            let n = Path::new(n);
            let n = n.canonicalize().unwrap_or(n.to_path_buf());
            if n == project {
                hits.extend(pid);
            }
        }
    }
    hits
}

fn php_binary(php: Option<&str>) -> Option<String> {
    let want = php?;
    paddock_core::php::detect()
        .into_iter()
        .find(|v| v.version == want)
        .map(|v| v.binary.to_string_lossy().into_owned())
}

fn php_or_default(php: Option<&str>) -> String {
    php_binary(php).unwrap_or_else(|| "php".into())
}

/// Pending workflow migrations, via the read-only `migrate:status --json`.
/// `None` = could not tell (no vendor/, no .env, PHP missing, DB down, timeout).
fn pending_migrations(dir: &Path, php: &str) -> Option<Vec<String>> {
    if !dir.join("vendor/autoload.php").is_file() || !dir.join(".env").is_file() {
        return None;
    }
    let mut child = Command::new(php)
        .args(["artisan", "migrate:status", "--json", "--no-interaction"])
        .current_dir(dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        match child.try_wait().ok()? {
            Some(status) if status.success() => break,
            Some(_) => return None,
            None if std::time::Instant::now() > deadline => {
                let _ = child.kill();
                return None;
            }
            None => std::thread::sleep(std::time::Duration::from_millis(100)),
        }
    }
    let mut out = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut out).ok()?;
    wf::pending_workflow_migrations(&out)
}

/// Facts the checks need beyond the project files.
pub struct Facts {
    pub redis_running: bool,
    pub workers: Vec<u32>,
    /// `Some(list)` when migrate:status answered.
    pub pending: Option<Vec<String>>,
}

/// The doctor/status rows for one site. Pure over `info` + `facts`.
pub fn checks_for(site: &str, info: &WorkflowInfo, facts: &Facts) -> Vec<Check> {
    let mut c = Checks::default();
    let cat = CATEGORY;
    let id = |s: &str| format!("workflow.{site}.{s}");
    let title = |s: &str| format!("{site}: {s}");

    if !info.installed {
        return Vec::new();
    }

    c.add(
        &id("package"),
        cat,
        &title("Durable Workflow"),
        Status::Pass,
        match &info.version {
            Some(v) => format!("{} {v}", info.package.as_deref().unwrap_or(wf::PACKAGE)),
            None => info.package.clone().unwrap_or_else(|| wf::PACKAGE.into()),
        },
    );

    let conn = info.effective_connection();
    if info.is_sync() {
        c.add(
            &id("queue_sync"),
            cat,
            &title("Queue connection"),
            Status::Warn,
            "sync — jobs run inline in the request, so workflows will not run durably",
        );
        c.fix(
            "Plan a durable queue connection",
            &format!("paddock workflow env {site}"),
        );
    } else {
        c.add(
            &id("queue"),
            cat,
            &title("Queue connection"),
            Status::Pass,
            format!("{conn}, queue `{}`", info.effective_queue()),
        );
        if conn == "redis" && !facts.redis_running {
            c.add(
                &id("redis_down"),
                cat,
                &title("Redis"),
                Status::Warn,
                "QUEUE_CONNECTION is redis but no local Redis is running",
            );
            c.fix("Start Redis", "paddock service start redis");
        }
    }

    if !info.is_sync() {
        if facts.workers.is_empty() {
            c.add(
                &id("worker"),
                cat,
                &title("Queue worker"),
                Status::Warn,
                "no queue:work or Horizon process is running for this project; \
                 workflows and activities will sit queued",
            );
            c.fix(
                "Run a worker in the foreground",
                &format!("paddock workflow up {site} --run"),
            );
        } else {
            c.add(
                &id("worker"),
                cat,
                &title("Queue worker"),
                Status::Pass,
                format!("running (pid {})", join_pids(&facts.workers)),
            );
        }
    }

    match &facts.pending {
        Some(p) if !p.is_empty() => {
            c.add(
                &id("migrations"),
                cat,
                &title("Workflow tables"),
                Status::Warn,
                format!("{} workflow migration(s) not run", p.len()),
            );
            c.fix("Run migrations", "php artisan migrate");
        }
        Some(_) => c.add(
            &id("migrations"),
            cat,
            &title("Workflow tables"),
            Status::Pass,
            "all workflow migrations have run",
        ),
        None if !info.migrations_available => {
            c.add(
                &id("migrations"),
                cat,
                &title("Workflow tables"),
                Status::Info,
                "package migrations not found (run `composer install`?) — not checked",
            );
        }
        None => {
            c.add(
                &id("migrations"),
                cat,
                &title("Workflow tables"),
                Status::Info,
                "could not query `migrate:status` (needs vendor/, .env and a reachable database)",
            );
        }
    }

    if info.waterline_installed {
        c.add(
            &id("waterline"),
            cat,
            &title("Waterline"),
            Status::Pass,
            format!("installed — open {}", wf::WATERLINE_PATH),
        );
        if !info.waterline_published {
            c.hint("config/waterline.php not found: run `php artisan waterline:install`.");
        }
    } else {
        c.add(
            &id("waterline"),
            cat,
            &title("Waterline"),
            Status::Info,
            "not installed (optional monitoring UI at /waterline)",
        );
        c.fix(
            "Install Waterline",
            &format!("paddock workflow open {site}"),
        );
    }
    c.0
}

fn join_pids(p: &[u32]) -> String {
    p.iter().map(u32::to_string).collect::<Vec<_>>().join(", ")
}

/// Doctor integration: one row group per Durable Workflow site. Cheap only:
/// no `migrate:status` (that boots the app) — `paddock workflow status` does.
pub fn doctor_checks(c: &mut Checks, home: Option<&str>, sites: &[SiteInfo]) {
    let mut redis: Option<bool> = None;
    for s in sites {
        let info = wf::detect(Path::new(&s.path));
        if !info.installed {
            continue;
        }
        let redis_running = *redis.get_or_insert_with(|| redis_running(home));
        let facts = Facts {
            redis_running,
            workers: workers_running(Path::new(&s.path)),
            pending: None,
        };
        c.0.extend(checks_for(&s.name, &info, &facts));
    }
}

fn gather(home: Option<&str>, t: &Target, probe: bool) -> (WorkflowInfo, Facts) {
    let info = wf::detect(&t.path);
    let pending = (probe && info.installed)
        .then(|| pending_migrations(&t.path, &php_or_default(t.php.as_deref())))
        .flatten();
    let facts = Facts {
        redis_running: redis_running(home),
        workers: workers_running(&t.path),
        pending,
    };
    (info, facts)
}

fn not_installed(t: &Target) -> anyhow::Error {
    anyhow::anyhow!(
        "`{}` does not require durable-workflow/workflow. Install it with `composer require durable-workflow/workflow`, then `php artisan migrate`.",
        t.name
    )
}

fn env_plan(t: &Target, facts: &Facts) -> wf::EnvPlan {
    let text = std::fs::read_to_string(t.path.join(".env")).unwrap_or_default();
    wf::plan_env(&text, facts.redis_running)
}

/// `paddock workflow status [site] [--json] [--no-probe]`
pub fn status(home: Option<&str>, site: Option<String>, json: bool, probe: bool) -> Result<()> {
    let t = target(home, site)?;
    let (info, facts) = gather(home, &t, probe);
    let plan = wf::worker_plan(&info);
    let waterline = t.url.as_deref().and_then(|u| info.waterline_url(u));
    let env = env_plan(&t, &facts);
    let report = Report::new(
        &format!("paddock workflow status — {}", t.name),
        None,
        &[CATEGORY],
        checks_for(&t.name, &info, &facts),
    );

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "site": t.name,
                "path": t.path,
                "url": t.url,
                "workflow": info,
                "waterline_url": waterline,
                "waterline_install_steps": wf::WATERLINE_INSTALL_STEPS,
                "worker": {
                    "running": !facts.workers.is_empty(),
                    "pids": facts.workers,
                    "plan": plan,
                },
                "redis_running": facts.redis_running,
                "pending_migrations": facts.pending,
                "env_plan": { "changes": env.changes, "diff": env.diff, "notes": env.notes },
                "report": report,
            }))?
        );
        return Ok(());
    }

    if !info.installed {
        return Err(not_installed(&t));
    }
    report.render();
    println!();
    println!("Worker command: {}", plan.argv.join(" "));
    if let Some(u) = waterline {
        println!("Waterline:      {u}");
    }
    if !env.changes.is_empty() {
        println!(
            "\nSuggested .env change (`paddock workflow env {}`):",
            t.name
        );
        println!("{}", env.diff);
    }
    Ok(())
}

/// `paddock workflow up [site] [--run] [--apply-env] [--json]`
///
/// `paddock queue` does not exist on this branch, so `up` is the planner plus
/// an optional foreground runner. When `paddock queue on` lands, replace the
/// `--run` branch with a call to it, keeping the plan as its argument source.
pub fn up(
    home: Option<&str>,
    site: Option<String>,
    run: bool,
    apply_env: bool,
    json: bool,
) -> Result<()> {
    let t = target(home, site)?;
    let info = wf::detect(&t.path);
    if !info.installed {
        return Err(not_installed(&t));
    }
    let facts = Facts {
        redis_running: redis_running(home),
        workers: workers_running(&t.path),
        pending: None,
    };
    let mut env = env_plan(&t, &facts);
    let mut wrote = false;
    if apply_env && !env.changes.is_empty() {
        std::fs::write(t.path.join(".env"), &env.new_text).context("writing .env")?;
        wrote = true;
    }
    // Re-plan from the (possibly rewritten) env so the worker uses the new connection.
    let info = if wrote { wf::detect(&t.path) } else { info };
    let mut plan = wf::worker_plan(&info);
    if wrote {
        env = env_plan(&t, &facts);
    }
    let bin = php_or_default(t.php.as_deref());
    plan.argv[0] = bin.clone();

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "site": t.name, "cwd": t.path, "plan": plan,
                "worker_running": !facts.workers.is_empty(),
                "env_written": wrote,
                "env_plan": { "changes": env.changes, "diff": env.diff, "notes": env.notes },
            }))?
        );
        if !run {
            return Ok(());
        }
    } else {
        println!("Site:    {} ({})", t.name, t.path.display());
        println!("Run:     {}", plan.argv.join(" "));
        println!("From:    {}", t.path.display());
        for n in &plan.notes {
            println!("  - {n}");
        }
        if !facts.workers.is_empty() {
            println!(
                "A worker is already running for this project (pid {}).",
                join_pids(&facts.workers)
            );
        }
        if !env.changes.is_empty() {
            println!(
                "\n.env change {}:",
                if wrote { "applied" } else { "suggested" }
            );
            println!("{}", env.diff);
            for n in &env.notes {
                println!("  - {n}");
            }
            if !wrote {
                println!("Apply with `paddock workflow up {} --apply-env`.", t.name);
            }
        }
        if !run {
            println!(
                "\nStart it now with `paddock workflow up {} --run` (foreground, Ctrl-C to stop).",
                t.name
            );
            return Ok(());
        }
    }

    if info.is_sync() {
        anyhow::bail!(
            "QUEUE_CONNECTION is sync; not starting a worker (see `paddock workflow env`)."
        );
    }
    let status = Command::new(&plan.argv[0])
        .args(&plan.argv[1..])
        .envs(plan.env.iter().cloned())
        .current_dir(&t.path)
        .status()
        .with_context(|| format!("launching {}", plan.argv[0]))?;
    if !status.success() {
        anyhow::bail!("worker exited with {status}");
    }
    Ok(())
}

/// `paddock workflow env [site] [--write]` — the `.env` plan and its diff.
pub fn env(home: Option<&str>, site: Option<String>, write: bool, json: bool) -> Result<()> {
    let t = target(home, site)?;
    let facts = Facts {
        redis_running: redis_running(home),
        workers: Vec::new(),
        pending: None,
    };
    let plan = env_plan(&t, &facts);
    if write && !plan.changes.is_empty() {
        std::fs::write(t.path.join(".env"), &plan.new_text).context("writing .env")?;
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "site": t.name,
                "redis_running": facts.redis_running,
                "changes": plan.changes, "diff": plan.diff, "notes": plan.notes,
                "written": write && !plan.changes.is_empty(),
            }))?
        );
        return Ok(());
    }
    if plan.changes.is_empty() {
        println!(
            "{}: .env already fine for workflows; nothing to change.",
            t.name
        );
    } else {
        println!("{}", plan.diff);
        for c in &plan.changes {
            println!("  {} — {}", c.key, c.reason);
        }
        if write {
            println!("Written to {}.", t.path.join(".env").display());
        } else {
            println!("\nApply with `paddock workflow env {} --write`.", t.name);
        }
    }
    for n in &plan.notes {
        println!("  - {n}");
    }
    Ok(())
}

/// `paddock workflow open [site]` — Waterline, or how to install it.
pub fn open(home: Option<&str>, site: Option<String>, json: bool) -> Result<()> {
    let t = target(home, site)?;
    let info = wf::detect(&t.path);
    if !info.installed {
        return Err(not_installed(&t));
    }
    let url = t.url.as_deref().and_then(|u| info.waterline_url(u));
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "site": t.name,
                "waterline_installed": info.waterline_installed,
                "waterline_url": url,
                "install_steps": (!info.waterline_installed).then_some(wf::WATERLINE_INSTALL_STEPS),
                "note": "Waterline is only reachable in the `local` APP_ENV unless the viewWaterline gate allows you.",
            }))?
        );
        return Ok(());
    }
    match url {
        Some(u) => {
            println!("Opening {u}");
            crate::commands::local::open_in_browser(&u)
        }
        None if info.waterline_installed => {
            println!(
                "Waterline is installed but `{}` has no known URL (is the site linked?).",
                t.name
            );
            Ok(())
        }
        None => {
            println!(
                "Waterline (the Durable Workflow dashboard) is not installed in {}.",
                t.name
            );
            println!("Install it from the project directory:\n");
            println!("  cd {}", t.path.display());
            for s in wf::WATERLINE_INSTALL_STEPS {
                println!("  {s}");
            }
            println!("\nThen `paddock workflow open {}` opens /waterline (local APP_ENV only by default).", t.name);
            Ok(())
        }
    }
}

/// `paddock workflow server-url [--port N] [--name host]` — the standalone
/// server is Docker-only, so this wires a `.test` host to it.
pub fn server_url(name: &str, port: u16, json: bool) -> Result<()> {
    let host = name.trim_end_matches(".test");
    let steps = wf::server_steps(port, paddock_core::boxes::default_backend(None));
    let proxy = format!("paddock proxy {host} {port}");
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "docker_only": true,
                "local_url": format!("http://localhost:{port}"),
                "proxy_command": proxy,
                "proxy_url": format!("http://{host}.test"),
                "health_url": format!("http://localhost:{port}/api/health"),
                "auth_env": "DW_AUTH_TOKEN",
                "start_steps": steps,
            }))?
        );
        return Ok(());
    }
    println!(
        "The Durable Workflow standalone server ships as Docker images only (no native binary)."
    );
    println!("Start it:\n");
    for s in &steps {
        println!("  {s}");
    }
    println!("\nThen give it a .test host:\n\n  {proxy}\n");
    println!("Reachable at http://{host}.test (health: /api/health, auth: Authorization: Bearer $DW_AUTH_TOKEN).");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> WorkflowInfo {
        WorkflowInfo {
            installed: true,
            package: Some(wf::PACKAGE.into()),
            queue_connection: Some("redis".into()),
            ..Default::default()
        }
    }
    fn facts(redis: bool, workers: Vec<u32>, pending: Option<Vec<String>>) -> Facts {
        Facts {
            redis_running: redis,
            workers,
            pending,
        }
    }
    fn status_of(cs: &[Check], suffix: &str) -> Status {
        cs.iter()
            .find(|c| c.id.ends_with(suffix))
            .unwrap_or_else(|| panic!("no {suffix}"))
            .status
    }

    #[test]
    fn healthy_site_has_no_warnings() {
        let mut i = info();
        i.waterline_installed = true;
        let cs = checks_for("a", &i, &facts(true, vec![9], Some(vec![])));
        assert!(cs
            .iter()
            .all(|c| c.status != Status::Warn && c.status != Status::Fail));
    }

    #[test]
    fn missing_worker_and_redis_warn() {
        let cs = checks_for("a", &info(), &facts(false, vec![], None));
        assert_eq!(status_of(&cs, ".worker"), Status::Warn);
        assert_eq!(status_of(&cs, ".redis_down"), Status::Warn);
        assert_eq!(status_of(&cs, ".waterline"), Status::Info);
    }

    #[test]
    fn sync_warns_and_skips_worker_row() {
        let mut i = info();
        i.queue_connection = Some("sync".into());
        let cs = checks_for("a", &i, &facts(true, vec![], None));
        assert_eq!(status_of(&cs, ".queue_sync"), Status::Warn);
        assert!(!cs.iter().any(|c| c.id.ends_with(".worker")));
    }

    #[test]
    fn pending_migrations_warn() {
        let cs = checks_for("a", &info(), &facts(true, vec![1], Some(vec!["x".into()])));
        assert_eq!(status_of(&cs, ".migrations"), Status::Warn);
    }

    #[test]
    fn non_workflow_site_has_no_rows() {
        assert!(checks_for("a", &WorkflowInfo::default(), &facts(true, vec![], None)).is_empty());
    }

    #[test]
    fn lsof_cwd_match() {
        let d = std::env::temp_dir();
        let out = format!("p10\nn{}\np11\nn/definitely/elsewhere\n", d.display());
        assert_eq!(cwd_matches(&out, &d.canonicalize().unwrap()), vec![10]);
    }
}
