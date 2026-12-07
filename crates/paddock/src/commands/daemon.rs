//! Managing the background daemon as a login service so it starts on boot and
//! stays up. The per-OS mechanism (a launchd LaunchAgent/LaunchDaemon on macOS,
//! systemd units on Linux) lives behind `paddock_core::platform`.

use anyhow::{bail, Context, Result};
use paddock_core::ipc::Request;

/// The system service (launchd/systemd) is one per login user, whatever
/// `--config-dir` says. Another home must never reach it.
pub fn is_other_home(home: Option<&str>) -> bool {
    let same = |a: &std::path::Path, b: &std::path::Path| {
        a.canonicalize().unwrap_or_else(|_| a.into())
            == b.canonicalize().unwrap_or_else(|_| b.into())
    };
    let env = paddock_core::paths::home(None).ok();
    if let Some(h) = home.filter(|h| !h.is_empty()) {
        if !env
            .as_deref()
            .is_some_and(|e| same(e, std::path::Path::new(h)))
        {
            return true;
        }
    }
    // A redirected `$HOME` is a sandbox too. Not as root: `sudo` and the app's
    // admin prompt legitimately run with someone else's `$HOME`.
    match (account(), env) {
        (Some((uid, real)), Some(env)) => uid != 0 && !same(&env, &real),
        _ => false,
    }
}

/// This process's uid and home according to the account database.
#[cfg(unix)]
fn account() -> Option<(u32, std::path::PathBuf)> {
    let out = |cmd: &str, args: &[&str]| {
        let o = std::process::Command::new(cmd).args(args).output().ok()?;
        o.status
            .success()
            .then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    let uid: u32 = out("id", &["-u"])?.parse().ok()?;
    let user = out("id", &["-un"])?;
    let home = if cfg!(target_os = "macos") {
        let key = format!("/Users/{user}");
        let text = out("dscl", &[".", "-read", &key, "NFSHomeDirectory"])?;
        text.split_once(':')?.1.trim().to_string()
    } else {
        out("getent", &["passwd", &user])?
            .split(':')
            .nth(5)?
            .to_string()
    };
    Some((uid, home.into()))
}

#[cfg(not(unix))]
fn account() -> Option<(u32, std::path::PathBuf)> {
    None
}

pub fn manage(home: Option<&str>, action: String) -> Result<()> {
    let system = |action: &str| -> Result<String> {
        let plat = paddock_core::platform::current();
        Ok(match action {
            "install" => plat.service_install(&paddockd_path()?),
            "uninstall" => plat.service_uninstall(),
            "start" => plat.service_start(),
            "stop" => plat.service_stop(),
            "restart" => plat.service_restart(),
            _ => plat.service_status(),
        }?)
    };
    let message = manage_with(home, is_other_home(home), &action, &system)?;
    if !message.is_empty() {
        println!("{message}");
    }
    Ok(())
}

/// `system` is the only route to launchd/systemd.
fn manage_with(
    home: Option<&str>,
    other_home: bool,
    action: &str,
    system: &dyn Fn(&str) -> Result<String>,
) -> Result<String> {
    if !["install", "uninstall", "start", "stop", "restart", "status"].contains(&action) {
        bail!("unknown daemon action: {action} (install|uninstall|start|stop|restart|status)");
    }
    if !other_home {
        return system(action);
    }
    // Only the daemon listening on this home's own socket.
    match action {
        "stop" => match crate::daemon::call(Request::Shutdown, home) {
            Ok(_) => Ok("Stopped the paddockd for this config dir.".into()),
            Err(e) => bail!("no paddockd to stop for this config dir: {e}"),
        },
        "status" => Ok(match crate::daemon::call(Request::Ping, home) {
            Ok(_) => "paddockd for this config dir: running".into(),
            Err(_) => "paddockd for this config dir: not running".into(),
        }),
        _ => bail!(
            "`{action}` manages the system service, which belongs to your default home, \
             not this config dir. For this one, stop it with `paddock stop` and run `paddockd` yourself."
        ),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn another_config_dir_never_reaches_the_service_manager() {
        // Short path: unix socket names are limited to ~100 bytes.
        let dir = std::path::PathBuf::from(format!("/tmp/pdk-iso-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let home = dir.to_str().unwrap();
        assert!(is_other_home(Some(home)));

        let calls = RefCell::new(Vec::new());
        let launchctl = |a: &str| {
            calls.borrow_mut().push(a.to_string());
            Ok(String::new())
        };
        for action in ["install", "uninstall", "start", "stop", "restart", "status"] {
            let _ = manage_with(Some(home), true, action, &launchctl);
        }
        assert!(calls.borrow().is_empty(), "{:?}", calls.borrow());

        manage_with(None, false, "stop", &launchctl).unwrap();
        assert_eq!(*calls.borrow(), ["stop"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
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
