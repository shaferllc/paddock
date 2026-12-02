//! `paddock schedule` — the per-site Laravel scheduler run by the daemon.

use std::time::{Duration, Instant};

use anyhow::Result;
use paddock_core::ipc::{Request, Response};
use paddock_core::workers::ScheduleInfo;

use crate::cli::ScheduleCmd;
use crate::commands::queue::site_or_cwd;
use crate::daemon;

pub fn run(home: Option<&str>, json: bool, cmd: Option<ScheduleCmd>) -> Result<()> {
    match cmd {
        None | Some(ScheduleCmd::Status { site: None }) => all(home, json),
        Some(ScheduleCmd::Status { site }) => one(home, json, &site_or_cwd(site)?),
        Some(ScheduleCmd::On { site }) => ctl(home, site, "on"),
        Some(ScheduleCmd::Off { site }) => ctl(home, site, "off"),
        Some(ScheduleCmd::RunNow { site }) => run_now(home, json, site),
    }
}

fn ctl(home: Option<&str>, site: Option<String>, action: &str) -> Result<()> {
    let site = site_or_cwd(site)?;
    match daemon::call(
        Request::ScheduleCtl {
            site,
            action: action.into(),
        },
        home,
    )? {
        Response::Message { text } => {
            println!("✓ {text}");
            Ok(())
        }
        Response::Error { message } => anyhow::bail!("{message}"),
        other => crate::commands::unexpected(other),
    }
}

fn ago(unix: i64) -> String {
    let d = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
        - unix)
        .max(0);
    match d {
        0..=59 => format!("{d}s ago"),
        60..=3599 => format!("{}m ago", d / 60),
        3600..=86399 => format!("{}h ago", d / 3600),
        _ => format!("{}d ago", d / 86400),
    }
}

fn last_line(i: &ScheduleInfo) -> String {
    match &i.last {
        None => "never run".into(),
        Some(r) => format!(
            "{} {} (exit {}, {}ms)",
            r.status,
            ago(r.at),
            r.exit.map(|e| e.to_string()).unwrap_or_else(|| "-".into()),
            r.duration_ms
        ),
    }
}

fn all(home: Option<&str>, json: bool) -> Result<()> {
    let schedules = match daemon::call(Request::WorkersStatus, home)? {
        Response::Workers { schedules, .. } => schedules,
        other => return crate::commands::unexpected(other),
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "schedules": schedules }))?
        );
        return Ok(());
    }
    if schedules.is_empty() {
        println!("No Laravel sites. Link one with `paddock link`.");
        return Ok(());
    }
    let w = schedules
        .iter()
        .map(|s| s.site.len())
        .max()
        .unwrap_or(4)
        .max(4);
    println!("{:<w$}  {:<5}  LAST RUN", "SITE", "STATE");
    for s in &schedules {
        let state = if s.running {
            "run"
        } else if s.enabled {
            "on"
        } else {
            "off"
        };
        println!("{:<w$}  {:<5}  {}", s.site, state, last_line(s));
    }
    println!("\nTurn one on with `paddock schedule on <site>`.");
    Ok(())
}

fn detail(
    home: Option<&str>,
    site: &str,
) -> Result<(
    ScheduleInfo,
    Vec<paddock_core::workers::ScheduleTask>,
    Option<String>,
)> {
    match daemon::call(Request::ScheduleDetail { site: site.into() }, home)? {
        Response::ScheduleDetail {
            info,
            tasks,
            list_error,
        } => Ok((info, tasks, list_error)),
        Response::Error { message } => anyhow::bail!("{message}"),
        other => crate::commands::unexpected(other).map(|_| unreachable!()),
    }
}

fn one(home: Option<&str>, json: bool, site: &str) -> Result<()> {
    let (info, tasks, list_error) = detail(home, site)?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "schedule": info, "tasks": tasks, "list_error": list_error
            }))?
        );
        return Ok(());
    }
    print_info(&info);
    match (&list_error, tasks.is_empty()) {
        (Some(e), _) => println!("\nschedule:list failed: {e}"),
        (None, true) => println!("\nNo scheduled tasks defined."),
        (None, false) => {
            println!("\nTasks:");
            for t in &tasks {
                println!(
                    "  {:<16}  {}  (next: {})",
                    t.expression,
                    t.command,
                    t.next_due.as_deref().unwrap_or("?")
                );
            }
        }
    }
    Ok(())
}

fn print_info(i: &ScheduleInfo) {
    println!(
        "{}: {}{}",
        i.site,
        if i.enabled { "on" } else { "off" },
        if i.running { " (running now)" } else { "" }
    );
    println!("  last run: {}", last_line(i));
    println!(
        "  runs: {}  skipped (overlap): {}  timeout: {}s",
        i.runs, i.skipped, i.timeout_secs
    );
    if let Some(d) = &i.detail {
        println!("  note: {d}");
    }
    if let Some(r) = &i.last {
        if !r.tail.is_empty() {
            println!("  output:");
            for l in &r.tail {
                println!("    {l}");
            }
        }
    }
}

fn run_now(home: Option<&str>, json: bool, site: Option<String>) -> Result<()> {
    let site = site_or_cwd(site)?;
    let before = detail(home, &site)?.0.last.map(|r| r.at);
    ctl_quiet(home, &site, "run-now")?;
    // The daemon runs it in the background; poll until the record moves.
    let deadline = Instant::now() + Duration::from_secs(600);
    loop {
        std::thread::sleep(Duration::from_millis(400));
        let (info, ..) = detail(home, &site)?;
        if !info.running && info.last.as_ref().map(|r| r.at) != before {
            if json {
                println!("{}", serde_json::to_string_pretty(&info)?);
            } else {
                print_info(&info);
            }
            return match info.last.as_ref().map(|r| r.status.as_str()) {
                Some("ok") => Ok(()),
                _ => anyhow::bail!("schedule:run did not succeed"),
            };
        }
        if Instant::now() > deadline {
            anyhow::bail!("still running after 10 minutes; see `paddock schedule status {site}`");
        }
    }
}

fn ctl_quiet(home: Option<&str>, site: &str, action: &str) -> Result<()> {
    match daemon::call(
        Request::ScheduleCtl {
            site: site.into(),
            action: action.into(),
        },
        home,
    )? {
        Response::Message { .. } => Ok(()),
        Response::Error { message } => anyhow::bail!("{message}"),
        other => crate::commands::unexpected(other),
    }
}
