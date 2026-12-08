//! `paddock worker`: custom supervised processes per site, and the Stripe
//! webhook listener. The daemon runs them; a `[workers]` command from
//! `paddock.toml` is first approved here, through `paddock repo`'s own gate.

use anyhow::{anyhow, bail, Result};
use paddock_core::ipc::{Request, Response};
use paddock_core::workers::{
    custom_log_name, CustomWorkerInfo, WorkerSource, STRIPE, STRIPE_EVENTS, STRIPE_PATH,
};
use serde_json::json;

use crate::cli::WorkerCmd;
use crate::daemon;

pub fn run(home: Option<&str>, json: bool, cmd: WorkerCmd) -> Result<()> {
    let result = dispatch(home, json, cmd);
    // The app streams this like `paddock repo`.
    if let (true, Err(e)) = (json, &result) {
        println!(
            "{}",
            json!({"event":"fail","message":format!("{e:#}"),"completed":[]})
        );
        std::process::exit(1);
    }
    result
}

/// `paddock pause` / `unpause`.
pub fn pause(home: Option<&str>, site: Option<String>, on: bool) -> Result<()> {
    let site = super::queue::site_or_cwd(site)?;
    match daemon::call(Request::SetPaused { site, on }, home)? {
        Response::Message { text } => println!("{text}"),
        Response::Error { message } => bail!(message),
        _ => bail!("unexpected response from the daemon"),
    }
    Ok(())
}

fn ctl(
    home: Option<&str>,
    site: &str,
    action: &str,
    name: &str,
    source: Option<WorkerSource>,
) -> Result<Response> {
    let req = Request::WorkerCtl {
        site: site.to_lowercase(),
        action: action.into(),
        name: name.into(),
        source,
    };
    match daemon::call(req, home)? {
        Response::Error { message } => bail!(message),
        r => Ok(r),
    }
}

fn say(
    home: Option<&str>,
    json: bool,
    site: &str,
    action: &str,
    name: &str,
    source: Option<WorkerSource>,
) -> Result<()> {
    let Response::Message { text } = ctl(home, site, action, name, source)? else {
        bail!("unexpected response from the daemon");
    };
    if json {
        println!("{}", json!({"event":"finished","message":text}));
    } else {
        println!("{text}");
    }
    Ok(())
}

fn list(home: Option<&str>, site: &str) -> Result<Vec<CustomWorkerInfo>> {
    match ctl(home, site, "list", "", None)? {
        Response::SiteWorkers { workers } => Ok(workers),
        _ => bail!("unexpected response from the daemon"),
    }
}

/// `on`/`restart`: a `paddock.toml` command is shown and approved first.
fn start(
    home: Option<&str>,
    json: bool,
    site: &str,
    action: &str,
    name: &str,
    approve: Option<&str>,
) -> Result<()> {
    let workers = list(home, site)?;
    let w = workers
        .iter()
        .find(|w| w.name == name)
        .ok_or_else(|| anyhow!("`{site}` has no worker `{name}`"))?;
    if w.source == "paddock.toml" {
        super::repo::approve_worker(home, json, site, action, name, approve)?;
    }
    say(home, json, site, action, name, None)
}

pub fn dispatch(home: Option<&str>, json: bool, cmd: WorkerCmd) -> Result<()> {
    match cmd {
        WorkerCmd::List { site } => {
            let site = super::queue::site_or_cwd(site)?;
            let workers = list(home, &site)?;
            if json {
                println!("{}", json!({ "workers": workers }));
            } else if workers.is_empty() {
                println!("No workers. Add one with `paddock worker add {site} <name> -- <command>`, or under [workers] in paddock.toml.");
            } else {
                for w in workers {
                    let state = match (w.running, w.on, w.needs_approval) {
                        (true, ..) => "running",
                        (_, _, true) => "needs approval",
                        (_, true, _) => "not running",
                        _ => "off",
                    };
                    println!(
                        "{:<16} {:<15} {:<13} {}",
                        w.name, state, w.source, w.command
                    );
                    if let Some(d) = w.detail {
                        println!("{:<16} {d}", "");
                    }
                }
            }
            Ok(())
        }
        WorkerCmd::Add {
            site,
            name,
            command,
        } => {
            // One argument is a shell line; several are words to quote.
            let command = match command.as_slice() {
                [one] => one.clone(),
                many => many
                    .iter()
                    .map(|a| format!("'{}'", a.replace('\'', "'\\''")))
                    .collect::<Vec<_>>()
                    .join(" "),
            };
            let source = WorkerSource::User { command };
            say(home, json, &site, "add", &name, Some(source))
        }
        WorkerCmd::Stripe { site, path, events } => {
            let source = WorkerSource::Stripe {
                path: path.unwrap_or_else(|| STRIPE_PATH.into()),
                events: events.unwrap_or_else(|| STRIPE_EVENTS.into()),
            };
            say(home, json, &site, "stripe", STRIPE, Some(source))
        }
        WorkerCmd::On {
            site,
            name,
            approve,
        } => start(home, json, &site, "on", &name, approve.as_deref()),
        WorkerCmd::Restart {
            site,
            name,
            approve,
        } => start(home, json, &site, "restart", &name, approve.as_deref()),
        WorkerCmd::Off { site, name } => say(home, json, &site, "off", &name, None),
        WorkerCmd::Remove { site, name } => say(home, json, &site, "remove", &name, None),
        WorkerCmd::Logs { site, name, lines } => {
            if !paddock_core::workers::valid_worker_name(&name)
                || !paddock_core::debugbar::valid_site(&site)
            {
                bail!("no such worker");
            }
            let path = paddock_core::paths::logs_dir(home)?.join(custom_log_name(&site, &name));
            let text =
                String::from_utf8_lossy(&std::fs::read(&path).unwrap_or_default()).into_owned();
            let all: Vec<&str> = text.lines().collect();
            for l in &all[all.len().saturating_sub(lines)..] {
                println!("{l}");
            }
            Ok(())
        }
    }
}
