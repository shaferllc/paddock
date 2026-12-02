//! Managing the background daemon as a login service so it starts on boot and
//! stays up. The per-OS mechanism (a launchd LaunchAgent/LaunchDaemon on macOS,
//! systemd units on Linux) lives behind `paddock_core::platform`.

use anyhow::{bail, Context, Result};

pub fn manage(_home: Option<&str>, action: String) -> Result<()> {
    let plat = paddock_core::platform::current();
    let message = match action.as_str() {
        "install" => plat.service_install(&paddockd_path()?),
        "uninstall" => plat.service_uninstall(),
        "start" => plat.service_start(),
        "stop" => plat.service_stop(),
        "restart" => plat.service_restart(),
        "status" => plat.service_status(),
        other => {
            bail!("unknown daemon action: {other} (install|uninstall|start|stop|restart|status)")
        }
    }?;
    if !message.is_empty() {
        println!("{message}");
    }
    Ok(())
}

/// Absolute path to the `paddockd` binary next to this `paddock`.
fn paddockd_path() -> Result<std::path::PathBuf> {
    let exe = std::env::current_exe().context("locating paddock")?;
    let dir = exe.parent().context("paddock has no parent dir")?;
    let paddockd = dir.join("paddockd");
    if paddockd.is_file() {
        Ok(paddockd)
    } else if let Some(p) = which("paddockd") {
        Ok(p.into())
    } else {
        bail!("paddockd not found next to `paddock` or on PATH")
    }
}

fn which(name: &str) -> Option<String> {
    paddock_core::tools::which(name).map(|p| p.to_string_lossy().into_owned())
}
