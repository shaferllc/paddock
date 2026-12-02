//! Managing the background daemon as a login service so it starts on boot and
//! stays up. The per-OS mechanism (a launchd LaunchAgent/LaunchDaemon on macOS,
//! systemd units on Linux) lives behind `dpl_core::platform`.

use anyhow::{bail, Context, Result};

pub fn manage(_home: Option<&str>, action: String) -> Result<()> {
    let plat = dpl_core::platform::current();
    let message = match action.as_str() {
        "install" => plat.service_install(&dpld_path()?),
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

/// Absolute path to the `dpld` binary next to this `dpl`.
fn dpld_path() -> Result<std::path::PathBuf> {
    let exe = std::env::current_exe().context("locating dpl")?;
    let dir = exe.parent().context("dpl has no parent dir")?;
    let dpld = dir.join("dpld");
    if dpld.is_file() {
        Ok(dpld)
    } else if let Some(p) = which("dpld") {
        Ok(p.into())
    } else {
        bail!("dpld not found next to `dpl` or on PATH")
    }
}

fn which(name: &str) -> Option<String> {
    dpl_core::tools::which(name).map(|p| p.to_string_lossy().into_owned())
}
