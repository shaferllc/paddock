//! `paddock podman`: the Podman machine and what is on it. Reads, plus `start`.

use std::time::Duration;

use anyhow::{bail, Context, Result};
use paddock_core::containers::{self, Engine, PodmanStatus};

use crate::checks::{Checks, Status};
use crate::cli::PodmanCmd;

const START: &str = "paddock podman start";

pub fn run(cmd: PodmanCmd, json: bool) -> Result<()> {
    match cmd {
        PodmanCmd::Status => status(json),
        PodmanCmd::Start { machine } => start(machine.as_deref()),
        PodmanCmd::Ps => list(&["ps", "--all"], json),
        PodmanCmd::Images => list(&["images"], json),
        PodmanCmd::Volumes => list(&["volume", "ls"], json),
    }
}

/// One sentence on where Podman stands.
fn summary(s: &PodmanStatus) -> String {
    let version = s.version.as_deref().unwrap_or("?");
    if s.reachable {
        return format!("Podman {version}, running");
    }
    if let Some(m) = s.machines.iter().find(|m| m.starting) {
        return format!("Podman {version}, machine {} is starting", m.name);
    }
    if let Some(e) = &s.error {
        return format!("Podman {version} cannot be reached. {e}");
    }
    match s.machines.first() {
        Some(m) => format!("Podman {version}, machine {} is stopped", m.name),
        None => format!("Podman {version}, no machine yet (create one: podman machine init)"),
    }
}

/// Is there a stopped machine that `paddock podman start` would start?
fn startable(s: &PodmanStatus) -> bool {
    !s.machines.is_empty() && !s.machines.iter().any(|m| m.running || m.starting)
}

fn status(json: bool) -> Result<()> {
    let s = containers::podman_status();
    if json {
        println!("{}", serde_json::to_string_pretty(&s)?);
        return Ok(());
    }
    if !s.installed {
        println!("Podman is not installed.");
        return Ok(());
    }
    println!("{}", summary(&s));
    println!("binary: {}", s.path.as_deref().unwrap_or("?"));
    for m in &s.machines {
        let state = match (m.running, m.starting) {
            (_, true) => "starting",
            (true, _) => "running",
            _ => "stopped",
        };
        println!("machine: {} ({state})", m.name);
    }
    if startable(&s) {
        println!("Start it: {START}");
    }
    Ok(())
}

fn start(machine: Option<&str>) -> Result<()> {
    let s = containers::podman_status();
    if !s.installed {
        bail!("Podman is not installed");
    }
    if !s.needs_machine {
        println!("Podman runs without a machine here; there is nothing to start.");
        return Ok(());
    }
    if s.machines.is_empty() {
        bail!("there is no Podman machine yet; create one with `podman machine init`");
    }
    let running = |name: &str| s.machines.iter().any(|m| m.name == name && m.running);
    if machine.map_or_else(|| s.machines.iter().any(|m| m.running), running) {
        println!("{}", summary(&s));
        return Ok(());
    }
    let bin = containers::find(Engine::Podman).context("Podman is not installed")?;
    let mut cmd = std::process::Command::new(bin);
    cmd.args(["machine", "start"]);
    if let Some(m) = machine {
        cmd.arg("--").arg(m);
    }
    if !cmd.status().context("running podman")?.success() {
        bail!("`podman machine start` failed");
    }
    println!("{}", summary(&containers::podman_status()));
    Ok(())
}

/// Podman's own table, or its own JSON with `--json`.
fn list(args: &[&str], json: bool) -> Result<()> {
    let mut args = args.to_vec();
    if json {
        args.extend(["--format", "json"]);
    }
    let out = containers::podman(&args, Duration::from_secs(30))?;
    if out.status != Some(0) {
        let why = if out.timed_out {
            "podman did not answer within 30 seconds".into()
        } else {
            containers::error_line(&out.stderr)
        };
        bail!("{why}\nCheck it with `paddock podman status`");
    }
    print!("{}", out.stdout);
    Ok(())
}

/// Doctor rows. Podman is optional, so nothing is said when it is not installed.
pub fn doctor_checks(c: &mut Checks) {
    let s = containers::podman_status();
    if !s.installed {
        return;
    }
    let status = if s.reachable {
        Status::Pass
    } else if s.error.is_some() {
        Status::Warn
    } else {
        // A stopped machine is a normal state for an optional engine.
        Status::Info
    };
    c.add("tooling.podman", "Tooling", "Podman", status, summary(&s));
    if startable(&s) {
        c.fix("Start", START);
    }
}
