//! The per-OS operations behind `paddock setup`, `paddock trust`, `paddock daemon` and
//! `paddock doctor`: how the daemon is kept running, how it gets :80/:443, how
//! `.test` resolves, and how the local CA is trusted.
//!
//! One object-safe trait, [`PlatformOps`], with an implementation per OS —
//! [`macos`] (launchd, `/etc/resolver`, the System keychain), [`linux`]
//! (systemd, systemd-resolved, `ca-certificates` + NSS) and [`windows`] (a
//! per-user Scheduled Task, an NRPT rule, the Trusted Root store). [`current`]
//! picks the one for the host.
//!
//! All three implementations compile on every OS (they only use `std`), so a
//! macOS `cargo check` type-checks the Linux and Windows code too. Which one
//! is *used* is the only `cfg(target_os)` decision, in [`current`].
//!
//! Methods marked *privileged* must run as root — they are called from
//! `paddock-helper`, never from `paddock` directly. Everything else runs as the user.
//! Methods return the human-readable success message; callers print it.

use std::path::{Path, PathBuf};

#[allow(dead_code)]
pub mod linux;
#[allow(dead_code)]
pub mod macos;
#[allow(dead_code)]
pub mod windows;

/// The port paddockd's DNS responder listens on, and the one `install_resolver`
/// is told about. macOS/Linux resolvers can name any port; Windows' NRPT cannot
/// (an address only), so there it has to be the real DNS port.
#[cfg(windows)]
pub const DNS_PORT: u16 = 53;
#[cfg(not(windows))]
pub const DNS_PORT: u16 = 5333;

pub type PlatformResult<T> = std::result::Result<T, PlatformError>;

#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    /// The operation exists but this OS has no implementation of it yet.
    #[error("{op} is not yet implemented on {os}")]
    NotImplemented { os: &'static str, op: &'static str },
    /// A rejected argument (bad TLD, root as the daemon user, ...).
    #[error("{0}")]
    Invalid(String),
    /// A command or filesystem step failed; the message is ready for the user.
    #[error("{0}")]
    Failed(String),
}

/// A service definition from before the rename (`dpld`) still on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyArtifact {
    /// What it is, for a person: "LaunchDaemon com.dply.dpld".
    pub what: &'static str,
    pub path: PathBuf,
}

pub trait PlatformOps: Send + Sync {
    /// `"macos"`, `"linux"` or `"windows"`.
    fn os(&self) -> &'static str;
    /// What keeps the daemon alive: `"launchd"`, `"systemd"`.
    fn service_manager(&self) -> &'static str;
    /// Where the CA lives, as shown to a person: `"the system keychain"`.
    fn trust_store(&self) -> &'static str;

    // ---- paths (a `home` is always the *target user's* home) ----
    fn data_dir(&self, home: &Path) -> PathBuf {
        home.join(".paddock")
    }
    fn config_dir(&self, home: &Path) -> PathBuf {
        home.join(".paddock")
    }
    fn log_dir(&self, home: &Path) -> PathBuf {
        home.join(".paddock").join("logs")
    }

    // ---- service manager (runs as the user, `sudo` inside where needed) ----
    fn service_install(&self, paddockd: &Path) -> PlatformResult<String>;
    fn service_uninstall(&self) -> PlatformResult<String>;
    fn service_start(&self) -> PlatformResult<String>;
    fn service_stop(&self) -> PlatformResult<String>;
    fn service_restart(&self) -> PlatformResult<String> {
        let stopped = self.service_stop().ok();
        std::thread::sleep(std::time::Duration::from_millis(400));
        let started = self.service_start()?;
        Ok(match stopped {
            Some(s) => format!("{s}\n{started}"),
            None => started,
        })
    }
    fn service_status(&self) -> PlatformResult<String>;

    // ---- pre-rename (`dpld`) service definitions ----
    /// Old service definitions still installed for `home`'s user. No privilege.
    fn legacy_artifacts(&self, _home: &Path) -> Vec<LegacyArtifact> {
        Vec::new()
    }
    /// Stop and remove the old *per-user* service (agent / user unit). No
    /// privilege. Returns a message, empty if there was nothing to do.
    fn legacy_remove_user(&self, _home: &Path) -> PlatformResult<String> {
        Ok(String::new())
    }
    /// *Privileged.* Stop and remove the old *system* service. Empty message if
    /// there was nothing to do.
    fn legacy_remove_system(&self) -> PlatformResult<String> {
        Ok(String::new())
    }

    // ---- :80/:443 without running the daemon as root ----
    /// Whether this OS has a way to hand :80/:443 to the daemon.
    fn low_ports_supported(&self) -> bool {
        true
    }
    /// Is the system-level job that owns :80/:443 installed? (No privilege.)
    fn low_ports_installed(&self) -> bool;
    /// *Privileged.* Install it, to run `paddockd` as `user`.
    fn low_ports_install(&self, user: &str, home: &str, paddockd: &str) -> PlatformResult<String>;
    /// *Privileged.* Remove it.
    fn low_ports_remove(&self) -> PlatformResult<String>;
    /// *Privileged.* Remove what an older paddock used instead (a pf redirect).
    fn low_ports_remove_legacy(&self) -> PlatformResult<String> {
        Ok("Port redirect removed.".into())
    }

    // ---- DNS for a TLD (`.test`) ----
    /// *Privileged.* Route `*.tld` to the DNS responder on 127.0.0.1:`port`.
    fn resolver_install(&self, tld: &str, port: u16) -> PlatformResult<String>;
    /// *Privileged.*
    fn resolver_remove(&self, tld: &str) -> PlatformResult<String>;
    /// The file whose existence means the resolver is wired, for `doctor`.
    /// `None` where there is no such thing to check.
    fn resolver_location(&self, tld: &str) -> Option<PathBuf>;

    // ---- CA trust ----
    /// *Privileged.* Add the CA to the system store.
    fn ca_trust_install(&self, pem: &Path) -> PlatformResult<String>;
    /// *Privileged.*
    fn ca_trust_remove(&self, pem: &Path) -> PlatformResult<String>;
    /// Per-user trust stores that must not be touched as root (browser NSS
    /// databases on Linux). Runs as the user; a no-op elsewhere.
    fn ca_trust_install_user(&self, _pem: &Path, _home: &Path) -> PlatformResult<String> {
        Ok(String::new())
    }
    fn ca_trust_remove_user(&self, _pem: &Path, _home: &Path) -> PlatformResult<String> {
        Ok(String::new())
    }
    /// Is the CA in the system store? `None` where that can't be told.
    fn ca_trusted(&self, pem: &Path) -> Option<bool>;
}

/// The implementation for the host OS.
pub fn current() -> &'static dyn PlatformOps {
    #[cfg(target_os = "macos")]
    {
        &macos::MacOs
    }
    #[cfg(target_os = "linux")]
    {
        &linux::Linux
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        &windows::Windows
    }
}

// ---- shared validation and process helpers ----

/// A suffix is one or more plain DNS labels (`test`, `home.arpa`) — no path
/// traversal into `/etc/resolver` or a drop-in file name. It must already be in
/// normal form (lowercase, no surrounding dots).
pub fn valid_tld(tld: &str) -> PlatformResult<()> {
    match crate::domains::normalize_suffix(tld) {
        Ok(n) if n == tld => Ok(()),
        _ => Err(PlatformError::Invalid(format!("invalid tld: {tld}"))),
    }
}

/// Reject `root` and malformed users, and paths a unit/plist could be injected
/// through. The daemon spawns php-fpm and writes under `~/.paddock`; as root it
/// would run every site's PHP as root.
pub fn validate_service_args(user: &str, home: &str, paddockd: &str) -> PlatformResult<()> {
    let bad = |m: String| Err(PlatformError::Invalid(m));
    let user_ok = !user.is_empty()
        && user.len() <= 32
        && user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.');
    if !user_ok {
        return bad(format!("invalid user: {user}"));
    }
    if user == "root" {
        return bad("refusing to run paddockd as root — pass the login user, not root".into());
    }
    let home_path = Path::new(home);
    if !home_path.is_absolute() || !home_path.is_dir() {
        return bad(format!(
            "home must be an absolute existing directory: {home}"
        ));
    }
    let paddockd_path = Path::new(paddockd);
    if !paddockd_path.is_absolute() || !paddockd_path.is_file() {
        return bad(format!(
            "paddockd path must be an absolute existing file: {paddockd}"
        ));
    }
    // The service definition is re-read as root forever; a newline or a stray
    // quote in a path is the difference between a config value and an injected key.
    for (what, s) in [("home", home), ("paddockd path", paddockd)] {
        if s.chars().any(|c| c.is_control()) {
            return bad(format!("{what} contains control characters"));
        }
    }
    Ok(())
}

/// Run a command, capturing output; failure carries stderr.
pub(crate) fn run(program: &str, args: &[&str]) -> PlatformResult<()> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|e| PlatformError::Failed(format!("running {program}: {e}")))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(PlatformError::Failed(format!(
            "{program} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

/// Like [`run`], but leaves stdin/stdout on the terminal. [`run`] captures
/// output, which nulls stdin — `sudo` then has nowhere to prompt for a password.
pub(crate) fn run_interactive(program: &str, args: &[&str]) -> PlatformResult<()> {
    let status = std::process::Command::new(program)
        .args(args)
        .status()
        .map_err(|e| PlatformError::Failed(format!("running {program}: {e}")))?;
    if status.success() {
        Ok(())
    } else {
        Err(PlatformError::Failed(format!(
            "{program} {} failed",
            args.join(" ")
        )))
    }
}

/// Stdout of a command, or `None` if it didn't run or failed.
pub(crate) fn capture(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tld_must_be_plain_dns_labels() {
        assert!(valid_tld("test").is_ok());
        assert!(valid_tld("my-tld1").is_ok());
        assert!(valid_tld("home.arpa").is_ok());
        for bad in ["", "a/b", "../x", "a..b", ".a", "a.", "a b", "A"] {
            assert!(valid_tld(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn refuses_root_as_the_daemon_user() {
        let e = validate_service_args("root", "/tmp", "/bin/sh").unwrap_err();
        assert!(e.to_string().contains("refusing to run paddockd as root"));
    }

    #[test]
    fn windows_refuses_a_relative_paddockd_path() {
        let e = windows::Windows
            .service_install(Path::new("paddockd"))
            .unwrap_err();
        assert!(e.to_string().contains("must be absolute"), "{e}");
    }
}
