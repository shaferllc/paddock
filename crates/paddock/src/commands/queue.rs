//! `paddock queue` — Laravel queue workers and Horizon, supervised by the daemon.

use anyhow::{Context, Result};
use paddock_core::ipc::{Request, Response};
use paddock_core::workers::QueueInfo;

use crate::cli::QueueCmd;
use crate::daemon;

/// The given site, or the current directory's name.
pub fn site_or_cwd(arg: Option<String>) -> Result<String> {
    match arg {
        Some(n) => Ok(n.to_lowercase()),
        None => std::env::current_dir()
            .context("resolving current directory")?
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| s.to_lowercase())
            .context("could not derive a site name from the current directory"),
    }
}

pub fn run(home: Option<&str>, json: bool, cmd: Option<QueueCmd>) -> Result<()> {
    match cmd {
        None | Some(QueueCmd::Status { site: None }) => status(home, json, None),
        Some(QueueCmd::Status { site }) => status(home, json, site),
        Some(QueueCmd::On { site }) => ctl(home, site, "on", vec![]),
        Some(QueueCmd::Off { site }) => ctl(home, site, "off", vec![]),
        Some(QueueCmd::Restart { site }) => ctl(home, site, "restart", vec![]),
        Some(QueueCmd::Failed { site }) => failed(home, json, site),
        Some(QueueCmd::Retry { site, ids, queue }) => {
            let mut args = ids;
            args.extend(queue.map(|q| format!("--queue={q}")));
            ctl(home, site, "retry", args)
        }
        Some(QueueCmd::Flush { site, queue, hours }) => {
            let mut args = Vec::new();
            args.extend(queue.map(|q| format!("--queue={q}")));
            args.extend(hours.map(|h| format!("--hours={h}")));
            ctl(home, site, "flush", args)
        }
        Some(QueueCmd::Logs {
            site,
            lines,
            follow,
        }) => {
            let site = site_or_cwd(site)?;
            let info = list(home)?
                .into_iter()
                .find(|q| q.site == site)
                .with_context(|| format!("`{site}` has no queue worker. See `paddock queue`."))?;
            crate::commands::tail_log(
                std::path::Path::new(&info.log),
                lines,
                follow,
                &format!("{site}'s queue worker"),
            )
        }
    }
}

fn list(home: Option<&str>) -> Result<Vec<QueueInfo>> {
    match daemon::call(Request::WorkersStatus, home)? {
        Response::Workers { queues, .. } => Ok(queues),
        other => crate::commands::unexpected(other).map(|_| Vec::new()),
    }
}

fn state_word(q: &QueueInfo) -> String {
    if q.kind == "laravel dev" {
        "managed".into()
    } else if q.running {
        "running".into()
    } else if q.gave_up {
        "gave up".into()
    } else if q.idle {
        "idle (lazy)".into()
    } else if q.enabled {
        "starting".into()
    } else {
        "off".into()
    }
}

fn status(home: Option<&str>, json: bool, site: Option<String>) -> Result<()> {
    let mut queues = list(home)?;
    if let Some(site) = site {
        let site = site.to_lowercase();
        queues.retain(|q| q.site == site);
        if queues.is_empty() {
            anyhow::bail!("`{site}` has no queue worker support (no artisan, or not a site).");
        }
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "queues": queues }))?
        );
        return Ok(());
    }
    if queues.is_empty() {
        println!("No Laravel sites. Link one with `paddock link`.");
        return Ok(());
    }
    let w = queues
        .iter()
        .map(|q| q.site.len())
        .max()
        .unwrap_or(4)
        .max(4);
    println!(
        "{:<w$}  {:<12}  {:<11}  {:<6}  DETAIL",
        "SITE", "KIND", "STATE", "MODE"
    );
    for q in &queues {
        let detail = q
            .managed_by
            .clone()
            .or_else(|| q.detail.clone())
            .or_else(|| q.pid.map(|p| format!("pid {p}")))
            .unwrap_or_default();
        println!(
            "{:<w$}  {:<12}  {:<11}  {:<6}  {}",
            q.site,
            q.kind,
            state_word(q),
            q.mode,
            detail
        );
    }
    println!(
        "\nTurn one on with `paddock queue on <site>`; failed jobs: `paddock queue failed <site>`."
    );
    Ok(())
}

fn ctl(home: Option<&str>, site: Option<String>, action: &str, args: Vec<String>) -> Result<()> {
    let site = site_or_cwd(site)?;
    match daemon::call(
        Request::QueueCtl {
            site,
            action: action.into(),
            args,
        },
        home,
    )? {
        Response::Message { text } => {
            println!("✓ {text}");
            Ok(())
        }
        Response::Ok => Ok(()),
        Response::Error { message } => anyhow::bail!("{message}"),
        other => crate::commands::unexpected(other),
    }
}

fn failed(home: Option<&str>, json: bool, site: Option<String>) -> Result<()> {
    let site = site_or_cwd(site)?;
    match daemon::call(Request::QueueFailed { site: site.clone() }, home)? {
        Response::FailedJobs { jobs } => {
            if json {
                println!("{}", serde_json::to_string_pretty(&jobs)?);
                return Ok(());
            }
            if jobs.is_empty() {
                println!("No failed jobs for `{site}`.");
                return Ok(());
            }
            println!(
                "{:<36}  {:<10}  {:<10}  {:<19}  CLASS",
                "ID", "CONNECTION", "QUEUE", "FAILED AT"
            );
            for j in &jobs {
                println!(
                    "{:<36}  {:<10}  {:<10}  {:<19}  {}",
                    j.id, j.connection, j.queue, j.failed_at, j.class
                );
            }
            println!(
                "\n{} failed job(s). `paddock queue retry {site}` / `paddock queue flush {site}`.",
                jobs.len()
            );
            Ok(())
        }
        Response::Error { message } => anyhow::bail!("{message}"),
        other => crate::commands::unexpected(other),
    }
}
