//! Container engines (Docker or OrbStack, and Podman): finding their binaries
//! and reading Podman's machine state.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use crate::tinker::conn::{run_plan, RunOutput};
use crate::tinker::transport::Spawn;

/// The only two programs a container connection may run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    #[default]
    Docker,
    Podman,
}

impl Engine {
    pub fn as_str(self) -> &'static str {
        match self {
            Engine::Docker => "docker",
            Engine::Podman => "podman",
        }
    }
}

impl std::str::FromStr for Engine {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "docker" => Engine::Docker,
            "podman" => Engine::Podman,
            other => bail!("unknown container engine {other:?} (docker, podman)"),
        })
    }
}

/// Where the engines install themselves outside [`crate::tools`]'s directories:
/// Podman's own installer, OrbStack, Docker Desktop.
fn engine_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![PathBuf::from("/opt/podman/bin")];
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        dirs.push(home.join(".orbstack/bin"));
        dirs.push(home.join(".docker/bin"));
    }
    dirs
}

/// The absolute path of `docker` or `podman`. The app and the daemon run with a
/// short PATH, so this looks further than PATH.
pub fn find(engine: Engine) -> Option<PathBuf> {
    let name = engine.as_str();
    crate::tools::which(name).or_else(|| {
        engine_dirs()
            .into_iter()
            .map(|d| d.join(name))
            .find(|p| p.is_file())
    })
}

/// `PATH` for an engine process: the caller's, then the usual install
/// directories, where `compose` finds its provider and helpers.
fn engine_path() -> Option<OsString> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    dirs.extend(engine_dirs());
    std::env::join_paths(dirs).ok()
}

/// A [`std::process::Command`] for a planned `argv[0]`: a bare `docker` or
/// `podman` becomes its full path (plus a usable `PATH`). Every other program is
/// left alone.
pub(crate) fn command(prog: &str) -> std::process::Command {
    let Ok(engine) = prog.parse::<Engine>() else {
        return std::process::Command::new(prog);
    };
    let mut cmd = std::process::Command::new(find(engine).unwrap_or_else(|| prog.into()));
    if let Some(path) = engine_path() {
        cmd.env("PATH", path);
    }
    cmd
}

// ------------------------------------------------------------------ podman

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    #[serde(rename(deserialize = "Name"))]
    pub name: String,
    #[serde(rename(deserialize = "Running"), default)]
    pub running: bool,
    #[serde(rename(deserialize = "Starting"), default)]
    pub starting: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PodmanStatus {
    pub installed: bool,
    pub path: Option<String>,
    pub version: Option<String>,
    /// False on Linux, where containers run without a virtual machine.
    pub needs_machine: bool,
    pub machines: Vec<Machine>,
    /// The engine answered: containers can be listed and run.
    pub reachable: bool,
    /// Podman's own words when it should have answered and did not.
    pub error: Option<String>,
}

/// Run `podman <args>` with a time limit.
pub fn podman(args: &[&str], timeout: Duration) -> Result<RunOutput> {
    let plan = Spawn {
        argv: std::iter::once("podman")
            .chain(args.iter().copied())
            .map(String::from)
            .collect(),
        env: vec![],
        cwd: None,
        stdin_script: false,
    };
    run_plan(&plan, &[], timeout)
}

/// Podman's error, without the generic "Cannot connect" advice above it.
pub fn error_line(stderr: &str) -> String {
    let lines = || stderr.lines().map(str::trim).filter(|l| !l.is_empty());
    lines()
        .find(|l| l.starts_with("Error:"))
        .or_else(|| lines().next_back())
        .unwrap_or("podman did not answer")
        .to_string()
}

fn parse_machines(json: &str) -> Vec<Machine> {
    serde_json::from_str(json).unwrap_or_default()
}

/// Cheap and read-only: never starts or changes anything.
pub fn podman_status() -> PodmanStatus {
    let Some(path) = find(Engine::Podman) else {
        return PodmanStatus::default();
    };
    let limit = Duration::from_secs(5);
    let ok = |args: &[&str]| {
        podman(args, limit)
            .ok()
            .filter(|o| o.status == Some(0))
            .map(|o| o.stdout)
    };
    let mut s = PodmanStatus {
        installed: true,
        path: Some(path.display().to_string()),
        version: ok(&["--version"]).and_then(|v| v.split_whitespace().last().map(String::from)),
        needs_machine: !cfg!(target_os = "linux"),
        ..Default::default()
    };
    if s.needs_machine {
        let list = ok(&["machine", "list", "--format", "json"]).unwrap_or_default();
        s.machines = parse_machines(&list);
        if !s.machines.iter().any(|m| m.running) {
            return s;
        }
    }
    match podman(&["ps", "--quiet"], limit) {
        Ok(o) if o.status == Some(0) => s.reachable = true,
        Ok(o) if o.timed_out => s.error = Some("podman did not answer within 5 seconds".into()),
        Ok(o) => s.error = Some(error_line(&o.stderr)),
        Err(e) => s.error = Some(format!("{e:#}")),
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_docker_and_podman_are_engines() {
        for bad in [
            "docker2",
            "podman-remote",
            "nerdctl",
            "podman; id",
            "/bin/sh",
            "",
        ] {
            assert!(bad.parse::<Engine>().is_err(), "{bad:?}");
        }
        assert_eq!(command("sh").get_program(), "sh");
        assert!(command("sh").get_envs().next().is_none());
    }

    #[test]
    fn reads_machines_and_the_real_error() {
        let m = parse_machines(r#"[{"Name":"m","Running":true,"Starting":false,"CPUs":5}]"#);
        assert!(m.len() == 1 && m[0].running && m[0].name == "m");
        assert!(parse_machines("not json").is_empty());
        assert_eq!(
            error_line("Cannot connect to Podman.\nError: knownhosts: bad\n"),
            "Error: knownhosts: bad"
        );
    }
}
