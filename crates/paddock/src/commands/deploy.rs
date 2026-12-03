//! `paddock deploy` — deploy a site to dply or dply Edge, safely.
//!
//! Rules this file exists to keep:
//!
//! * `run` is a dry run. It prints the plan and exits 0. It deploys only with
//!   `--confirm`, and on a terminal it then also asks for the target's name to
//!   be typed. Nothing else in Paddock (the daemon, a file watcher, a hook, an
//!   MCP tool) calls `run`; the app's confirm dialog is its own human gate.
//! * A failed preflight check blocks a deploy even with `--confirm`.
//! * Tokens are never read here. The provider reads them from its own store; no
//!   argument, output, history line or error from this file can contain one.
//! * Everything a remote server said was cleaned and scrubbed by the provider.
//! * Every network call is one the person asked for with this command.

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use paddock_core::deploy::history::{self, Record};
use paddock_core::deploy::preflight::{self, GitState, Inputs, Status};
use paddock_core::deploy::provider::{DeployRequest, Provider};
use paddock_core::deploy::{clean_text, provider_label, targets, Plan, Target, PROVIDERS};
use paddock_dply::deploy as dply;
use serde_json::{json, Value};

use crate::cli::DeployCmd;

struct Site {
    name: String,
    path: PathBuf,
}

/// The linked site by name, else the one whose folder is the current directory.
fn resolve_site(home: Option<&str>, site: Option<&str>) -> Result<Site> {
    let cfg = paddock_core::config::LocalConfig::load(&paddock_core::paths::local_config(home)?)?;
    let cwd = std::env::current_dir()?;
    let found = match site {
        Some(n) => cfg.links.get_key_value(&n.to_lowercase()),
        None => cfg.links.iter().find(|(_, l)| l.path == cwd),
    };
    match found {
        Some((name, link)) => Ok(Site {
            name: name.clone(),
            path: link.path.clone(),
        }),
        None => match site {
            Some(n) => bail!("`{n}` isn't a linked site (see `paddock sites`)"),
            None => bail!(
                "{} isn't a linked site: pass --site <name>, e.g. `paddock deploy targets --site shop`",
                cwd.display()
            ),
        },
    }
}

fn pick<'a>(spec: &'a paddock_core::deploy::DeploySpec, to: Option<&str>) -> Result<&'a Target> {
    match (to, spec.targets.as_slice()) {
        (_, []) => bail!("this site has no deploy targets. Add one: `paddock deploy add <name> --provider dply-edge --remote <site-id>`"),
        (Some(n), ts) => ts.iter().find(|t| t.name == n).ok_or_else(|| {
            anyhow!(
                "no target named `{n}` (have: {})",
                ts.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(", ")
            )
        }),
        (None, [only]) => Ok(only),
        (None, ts) => bail!(
            "this site has several targets ({}); choose one with --to <name>",
            ts.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(", ")
        ),
    }
}

fn open(t: &Target, host: Option<&str>, home: Option<&str>) -> Result<dply::DplyProvider> {
    dply::open(t, host, home.map(str::to_string)).map_err(|e| anyhow!("{e}"))
}

fn view(t: &Target, host: Option<&str>, home: Option<&str>) -> Value {
    let signed_in = open(t, host, home)
        .map(|p| p.authenticated())
        .unwrap_or(false);
    let mut v = serde_json::to_value(t).unwrap_or(Value::Null);
    v["provider_label"] = json!(provider_label(&t.provider));
    v["signed_in"] = json!(signed_in);
    v
}

fn print_json(v: &Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

pub fn run(cmd: DeployCmd, host: Option<&str>, home: Option<&str>, json: bool) -> Result<()> {
    match cmd {
        DeployCmd::Targets { site } => {
            let s = resolve_site(home, site.as_deref())?;
            let spec = targets::load(&s.path)?;
            let rows: Vec<Value> = spec.targets.iter().map(|t| view(t, host, home)).collect();
            if json {
                return print_json(&json!({
                    "site": s.name,
                    "path": s.path,
                    "pre": spec.pre,
                    "providers": PROVIDERS.iter().map(|(id, label)| json!({"id": id, "label": label})).collect::<Vec<_>>(),
                    "targets": rows,
                }));
            }
            if rows.is_empty() {
                println!("{} has no deploy targets.", s.name);
                println!("Add one:  paddock deploy add production --provider dply-edge --remote <site-id> --site {}", s.name);
                return Ok(());
            }
            println!(
                "{:<16} {:<10} {:<24} {:<10} SIGNED IN",
                "TARGET", "PROVIDER", "REMOTE", "BRANCH"
            );
            for t in &spec.targets {
                let signed = open(t, host, home)
                    .map(|p| p.authenticated())
                    .unwrap_or(false);
                println!(
                    "{:<16} {:<10} {:<24} {:<10} {}",
                    t.name,
                    t.provider,
                    t.remote,
                    t.branch.as_deref().unwrap_or("-"),
                    if signed {
                        "yes"
                    } else {
                        "no (paddock dply login)"
                    }
                );
            }
            Ok(())
        }

        DeployCmd::Add {
            name,
            site,
            provider,
            remote,
            branch,
            target_host,
        } => {
            let s = resolve_site(home, site.as_deref())?;
            let t = Target {
                name,
                provider,
                remote,
                branch,
                host: target_host,
            };
            targets::add(&s.path, &t)?;
            if json {
                return print_json(&json!({"site": s.name, "target": view(&t, host, home)}));
            }
            println!(
                "Added target `{}` ({}) to {}.",
                t.name,
                provider_label(&t.provider),
                paddock_core::spec::FILE_NAME
            );
            println!("It holds no credentials; commit it. Check it with: paddock deploy preflight --site {} --to {}", s.name, t.name);
            Ok(())
        }

        DeployCmd::Remove { name, site } => {
            let s = resolve_site(home, site.as_deref())?;
            if !targets::remove(&s.path, &name)? {
                bail!("no target named `{name}` on {}", s.name);
            }
            if json {
                return print_json(&json!({"site": s.name, "removed": name}));
            }
            println!("Removed target `{name}`.");
            Ok(())
        }

        DeployCmd::Show { name, site } => {
            let s = resolve_site(home, site.as_deref())?;
            let spec = targets::load(&s.path)?;
            let t = pick(&spec, name.as_deref())?;
            let caps = open(t, host, home)?.capabilities();
            let git = GitState::read(&s.path);
            if json {
                return print_json(&json!({
                    "site": s.name,
                    "path": s.path,
                    "target": view(t, host, home),
                    "capabilities": caps,
                    "git": git,
                    "pre": spec.pre,
                }));
            }
            println!("{} -> {} ({})", s.name, t.name, provider_label(&t.provider));
            println!("  remote  {}", t.remote);
            println!(
                "  branch  {}",
                t.branch.as_deref().unwrap_or("(the platform's)")
            );
            println!("  host    {}", t.host.as_deref().unwrap_or("(default)"));
            if let Some(p) = &spec.pre {
                println!("  pre     {p}   (only run by `preflight --run-pre`)");
            }
            Ok(())
        }

        DeployCmd::Preflight { site, to, run_pre } => {
            let (s, spec, t, git, report) =
                gather(home, host, site.as_deref(), to.as_deref(), run_pre)?;
            let _ = (&spec, &git);
            // The report says `ok: false`; a UI reading it needs exit 0 to get it.
            if json {
                return print_json(&json!({
                    "site": s.name,
                    "target": view(&t, host, home),
                    "git": git,
                    "report": report,
                }));
            }
            print_report(&report);
            if !report.ok {
                bail!("preflight failed: a deploy would be blocked");
            }
            Ok(())
        }

        DeployCmd::Run {
            site,
            to,
            confirm,
            wait,
            run_pre,
        } => {
            let (s, _spec, t, git, report) =
                gather(home, host, site.as_deref(), to.as_deref(), run_pre)?;
            let plan = Plan::new(&s.name, &t, &git, report);

            if !confirm {
                if json {
                    return print_json(&json!({
                        "dry_run": true,
                        "confirm_required": true,
                        "plan": plan,
                    }));
                }
                print_plan(&plan);
                println!();
                println!("This was a dry run; nothing was deployed.");
                if plan.blocked {
                    println!("Fix the failed checks first.");
                } else {
                    println!(
                        "To deploy:  paddock deploy run --site {} --to {} --confirm",
                        s.name, t.name
                    );
                }
                return Ok(());
            }

            let base = Record {
                ts: Record::now(),
                site: s.name.clone(),
                target: t.name.clone(),
                provider: t.provider.clone(),
                remote: t.remote.clone(),
                branch: plan.branch.clone(),
                commit: git.commit.clone(),
                user: Record::current_user(),
                ..Default::default()
            };
            let log = |result: &str,
                       msg: Option<String>,
                       id: Option<String>,
                       url: Option<String>,
                       ms: Option<u64>| {
                let _ = history::append(
                    home,
                    Record {
                        result: result.into(),
                        message: msg,
                        deployment_id: id,
                        url,
                        duration_ms: ms,
                        ..base.clone()
                    },
                );
            };

            if plan.blocked {
                let failed: Vec<&str> = plan
                    .preflight
                    .checks
                    .iter()
                    .filter(|c| c.status == Status::Fail)
                    .map(|c| c.id.as_str())
                    .collect();
                log(
                    "aborted",
                    Some(format!("preflight failed: {}", failed.join(", "))),
                    None,
                    None,
                    None,
                );
                bail!(
                    "blocked by preflight ({}). Run `paddock deploy preflight` for details.",
                    failed.join(", ")
                );
            }

            // A person at a terminal types the target's name; a script or the
            // app (whose dialog already asked) passes --confirm alone.
            if std::io::stdin().is_terminal() && std::io::stderr().is_terminal() {
                print_plan_to_stderr(&plan);
                eprint!("Type `{}` to deploy: ", t.name);
                let _ = std::io::stderr().flush();
                let mut line = String::new();
                std::io::stdin().lock().read_line(&mut line)?;
                if line.trim() != t.name {
                    log(
                        "aborted",
                        Some("confirmation not given".into()),
                        None,
                        None,
                        None,
                    );
                    bail!("not confirmed; nothing was deployed");
                }
            }

            let provider = open(&t, host, home)?;
            if !provider.authenticated() {
                log("error", Some("not signed in".into()), None, None, None);
                bail!(
                    "not signed in to {}. Run `paddock dply login`.",
                    provider_label(&t.provider)
                );
            }
            let started = Instant::now();
            let req = DeployRequest {
                commit: git.commit_full.clone(),
                branch: plan.branch.clone(),
            };
            let outcome = match provider.deploy(&t, &req) {
                Ok(o) => o,
                Err(e) => {
                    let ms = started.elapsed().as_millis() as u64;
                    log("error", Some(e.to_string()), None, None, Some(ms));
                    bail!("{e}");
                }
            };
            let mut result = "triggered";
            let mut final_status = outcome.status.clone();
            let mut url = outcome.url.clone();
            let mut tail = None;
            if let (Some(secs), Some(id)) = (wait, outcome.id.as_deref()) {
                let deadline = Instant::now() + Duration::from_secs(secs);
                loop {
                    match provider.status(&t, Some(id)) {
                        Ok(st) => {
                            final_status = st.status.clone();
                            url = st.url.clone().or(url);
                            tail = st.log_tail.clone();
                            if st.finished() {
                                result = if st.succeeded() {
                                    "succeeded"
                                } else {
                                    "failed"
                                };
                                break;
                            }
                        }
                        Err(e) => {
                            final_status = format!("unknown ({e})");
                            break;
                        }
                    }
                    if Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
            let ms = started.elapsed().as_millis() as u64;
            log(
                result,
                Some(format!("status: {final_status}")),
                outcome.id.clone(),
                url.clone(),
                Some(ms),
            );
            let ok = result != "failed";
            if json {
                print_json(&json!({
                    "dry_run": false,
                    "deployed": ok,
                    "result": result,
                    "deployment_id": outcome.id,
                    "status": clean_text(&final_status, 80),
                    "url": url,
                    "duration_ms": ms,
                    "log_tail": tail,
                    "plan": plan,
                }))?;
            } else {
                println!(
                    "{} {} ({})",
                    if result == "failed" {
                        "Deploy failed on"
                    } else {
                        "Deploy started on"
                    },
                    provider_label(&t.provider),
                    clean_text(&final_status, 80)
                );
                if let Some(id) = &outcome.id {
                    println!("  deployment  {id}");
                }
                if let Some(u) = &url {
                    println!("  url         {u}");
                }
                if let Some(l) = &tail {
                    println!("{l}");
                }
                println!(
                    "Check on it:  paddock deploy status --site {} --to {}",
                    s.name, t.name
                );
            }
            if !ok {
                bail!("the platform reports the deployment failed");
            }
            Ok(())
        }

        DeployCmd::History { site, limit } => {
            let site = site.map(|s| s.to_lowercase());
            let rows = history::read(home, site.as_deref(), limit.clamp(1, 200))?;
            if json {
                return print_json(&json!({"deploys": rows}));
            }
            if rows.is_empty() {
                println!("No deploys recorded yet.");
                return Ok(());
            }
            println!(
                "{:<22} {:<14} {:<12} {:<10} {:<9} NOTE",
                "WHEN", "SITE", "TARGET", "RESULT", "COMMIT"
            );
            for r in &rows {
                println!(
                    "{:<22} {:<14} {:<12} {:<10} {:<9} {}",
                    r.ts,
                    r.site,
                    r.target,
                    r.result,
                    r.commit.as_deref().unwrap_or("-"),
                    r.message.as_deref().unwrap_or("")
                );
            }
            Ok(())
        }

        DeployCmd::Status { site, to, id } => {
            let s = resolve_site(home, site.as_deref())?;
            let spec = targets::load(&s.path)?;
            let t = pick(&spec, to.as_deref())?;
            let provider = open(t, host, home)?;
            if !provider.authenticated() {
                bail!(
                    "not signed in to {}. Run `paddock dply login`.",
                    provider_label(&t.provider)
                );
            }
            let st = provider
                .status(t, id.as_deref())
                .map_err(|e| anyhow!("{e}"))?;
            if json {
                return print_json(&json!({"site": s.name, "target": t.name, "status": st}));
            }
            println!("{} -> {}: {}", s.name, t.name, st.status);
            for (k, v) in [
                ("deployment", &st.id),
                ("commit", &st.commit),
                ("branch", &st.branch),
                ("url", &st.url),
                ("started", &st.started_at),
                ("finished", &st.finished_at),
            ] {
                if let Some(v) = v {
                    println!("  {k:<11} {v}");
                }
            }
            if let Some(l) = &st.log_tail {
                println!("{l}");
            }
            Ok(())
        }
    }
}

type Gathered = (
    Site,
    paddock_core::deploy::DeploySpec,
    Target,
    GitState,
    preflight::Report,
);

fn gather(
    home: Option<&str>,
    host: Option<&str>,
    site: Option<&str>,
    to: Option<&str>,
    run_pre: bool,
) -> Result<Gathered> {
    let s = resolve_site(home, site)?;
    let spec = targets::load(&s.path)?;
    let t = pick(&spec, to)?.clone();
    let git = GitState::read(&s.path);
    let provider = open(&t, host, home).with_context(|| format!("target `{}`", t.name))?;
    let signed = provider.authenticated();
    let report = preflight::run(
        &Inputs {
            project: &s.path,
            target: &t,
            pre: spec.pre.as_deref(),
            run_pre,
        },
        &git,
        signed.then_some(&provider as &dyn Provider),
    );
    Ok((s, spec, t, git, report))
}

fn mark(s: Status) -> &'static str {
    match s {
        Status::Ok => "[ok]  ",
        Status::Warn => "[warn]",
        Status::Fail => "[FAIL]",
        Status::Skip => "[skip]",
    }
}

fn print_report(r: &preflight::Report) {
    for c in &r.checks {
        println!("{} {}: {}", mark(c.status), c.label, c.detail);
    }
}

fn print_plan(p: &Plan) {
    println!(
        "Deploy {} to {} ({})",
        p.site, p.target.name, p.provider_label
    );
    for step in &p.steps {
        println!("  - {step}");
    }
    println!();
    print_report(&p.preflight);
}

fn print_plan_to_stderr(p: &Plan) {
    eprintln!(
        "Deploy {} to {} ({})",
        p.site, p.target.name, p.provider_label
    );
    for step in &p.steps {
        eprintln!("  - {step}");
    }
    for c in &p.preflight.checks {
        eprintln!("{} {}: {}", mark(c.status), c.label, c.detail);
    }
}
