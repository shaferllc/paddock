//! Spawning and stopping child process trees, the part of paddockd that differs most
//! between Unix (process groups + `kill`) and Windows (no groups; `taskkill /T`).

#![cfg_attr(windows, allow(dead_code))]

use tokio::process::Command;

/// Whether this daemon runs isolated (`PADDOCKD_ISOLATED` set): the integration
/// tests' scratch daemon. An isolated daemon skips every machine-wide sweep (it
/// only reaps what lives under its own data dir) and never invokes `sudo` or the
/// privileged helper, so it cannot disturb a real daemon on the same machine.
pub fn isolated() -> bool {
    paddock_core::env::var_os("PADDOCKD_ISOLATED").is_some_and(|v| !v.is_empty() && v != "0")
}

/// Give the child its own process group (Unix) so it and everything it spawns
/// can be signalled together. On Windows there are no groups: the tree is
/// walked by `taskkill /T`, and `CREATE_NO_WINDOW` keeps console children from
/// opening a window of their own.
pub fn own_group(cmd: &mut Command) -> &mut Command {
    #[cfg(unix)]
    {
        cmd.process_group(0)
    }
    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000) // CREATE_NO_WINDOW
    }
}

/// Politely stop a whole tree rooted at `pid` — the process group on Unix
/// (`sig` is a `kill` flag such as `-TERM`), the process tree on Windows (which
/// has no polite signal, so it is always forceful).
pub fn signal_group(pid: u32, sig: &str) {
    #[cfg(unix)]
    {
        // `--` is required: without it procps-ng 4.0.4 reads `-12345` as `-1`, which
        // signals every process the user owns.
        let _ = std::process::Command::new("/bin/kill")
            .args([sig, "--"])
            .arg(format!("-{pid}"))
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(windows)]
    {
        let _ = sig;
        taskkill(pid, true);
    }
}

/// Signal one process (not its group).
pub fn signal_pid(pid: u32, sig: &str) {
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("/bin/kill")
            .arg(sig)
            .arg(pid.to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(windows)]
    {
        let _ = sig;
        taskkill(pid, false);
    }
}

#[cfg(windows)]
fn taskkill(pid: u32, tree: bool) {
    use std::os::windows::process::CommandExt;
    let mut c = std::process::Command::new("taskkill.exe");
    c.args(["/pid", &pid.to_string(), "/f"]);
    if tree {
        c.arg("/t");
    }
    let _ = c
        .creation_flags(0x0800_0000)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// The shell invocation for a user-supplied command line: `/bin/sh -lc` (a login
/// shell, so nvm/pyenv/rustup PATH setup applies) or `cmd /C`.
pub fn shell(spec: &str) -> Command {
    #[cfg(unix)]
    {
        let mut c = Command::new("/bin/sh");
        c.arg("-lc").arg(spec);
        c
    }
    #[cfg(windows)]
    {
        let mut c = Command::new("cmd.exe");
        c.arg("/C").arg(spec);
        c
    }
}
