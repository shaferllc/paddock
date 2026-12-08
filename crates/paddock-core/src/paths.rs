//! Where the toolchain keeps its files. Local-dev state lives under
//! `~/.paddock` (on Windows `%LOCALAPPDATA%\paddock`; formerly `~/.dpl`, see
//! [`crate::migrate`]); the runtime socket prefers `$XDG_RUNTIME_DIR` and falls back
//! to `~/.paddock/run`. The dply auth store deliberately points at
//! `~/.dply/config.json` so we share a login with the existing `dply` CLI.

use std::path::PathBuf;

use crate::error::{CoreError, Result};

/// Resolve the user's home directory, honouring an explicit override
/// (the `--config-dir` escape hatch) before `$HOME`.
pub fn home(override_home: Option<&str>) -> Result<PathBuf> {
    if let Some(h) = override_home {
        if !h.is_empty() {
            return Ok(PathBuf::from(h));
        }
    }
    match std::env::var_os("HOME") {
        Some(h) if !h.is_empty() => Ok(PathBuf::from(h)),
        _ => directories::BaseDirs::new()
            .map(|d| d.home_dir().to_path_buf())
            .ok_or(CoreError::NoHome),
    }
}

/// `~/.paddock` — root of all local-dev state. On Windows, `%LOCALAPPDATA%\paddock`
/// (machine-local, not roamed) unless an explicit home override pins it.
pub fn paddock_dir(override_home: Option<&str>) -> Result<PathBuf> {
    #[cfg(windows)]
    if override_home.map_or(true, str::is_empty) {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(local).join("paddock"));
        }
    }
    Ok(home(override_home)?.join(".paddock"))
}

/// The pre-rename data directory: `~/.dpl` (on Windows `%LOCALAPPDATA%\dpl`).
/// Only the migration and `doctor` look here; see [`crate::migrate`].
pub fn legacy_dir(override_home: Option<&str>) -> Result<PathBuf> {
    #[cfg(windows)]
    if override_home.map_or(true, str::is_empty) {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(local).join("dpl"));
        }
    }
    Ok(home(override_home)?.join(".dpl"))
}

/// Where a pre-rename `dpld` kept its control socket (as reachable *after* the
/// data directory moved): used to ask a still-running old daemon to shut down.
#[cfg(not(windows))]
pub fn legacy_daemon_sockets(override_home: Option<&str>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        out.push(PathBuf::from(xdg).join("dpl").join("dpld.sock"));
    }
    if let Ok(d) = paddock_dir(override_home) {
        out.push(d.join("run").join("dpld.sock"));
    }
    out
}

/// `~/.paddock/config.toml` — parked dirs, linked sites, per-site settings.
pub fn local_config(override_home: Option<&str>) -> Result<PathBuf> {
    Ok(paddock_dir(override_home)?.join("config.toml"))
}

/// `~/.dply/config.json` — shared dply auth store (same file the PHP
/// `dply` CLI uses, so a login in either tool works in both).
pub fn dply_config(override_home: Option<&str>) -> Result<PathBuf> {
    Ok(home(override_home)?.join(".dply").join("config.json"))
}

/// Directory for the CLI↔daemon unix socket. Prefers the per-user runtime
/// dir on Linux; everywhere else uses `~/.paddock/run`.
pub fn runtime_dir(override_home: Option<&str>) -> Result<PathBuf> {
    // XDG belongs to the login user: another home must not share its socket.
    let own = override_home
        .is_none_or(|h| h.is_empty() || std::env::var_os("HOME").is_some_and(|e| e == h));
    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR") {
        if own && !xdg.is_empty() {
            return Ok(PathBuf::from(xdg).join("paddock"));
        }
    }
    Ok(paddock_dir(override_home)?.join("run"))
}

/// Path to the daemon control socket. On Windows there are no unix sockets, so
/// this is a named pipe, `\\.\pipe\paddockd-<hash of the paddock dir>` — per user (the
/// dir is under the profile) and stable for a given home override.
#[cfg(not(windows))]
pub fn daemon_socket(override_home: Option<&str>) -> Result<PathBuf> {
    Ok(runtime_dir(override_home)?.join("paddockd.sock"))
}

#[cfg(windows)]
pub fn daemon_socket(override_home: Option<&str>) -> Result<PathBuf> {
    Ok(PathBuf::from(format!(
        r"\\.\pipe\paddockd-{:016x}",
        pipe_hash(&paddock_dir(override_home)?)
    )))
}

/// FNV-1a over the lowercased path (Windows paths are case-insensitive).
#[cfg(any(windows, test))]
fn pipe_hash(path: &std::path::Path) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in path
        .to_string_lossy()
        .to_lowercase()
        .replace('/', "\\")
        .bytes()
    {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// `~/.paddock/certs` — local CA + per-site leaf certificates (Phase 4).
pub fn certs_dir(override_home: Option<&str>) -> Result<PathBuf> {
    Ok(paddock_dir(override_home)?.join("certs"))
}

/// `~/.paddock/backups[/<kind>]`, created readable by this user only: it holds
/// whole databases. Every backup path goes through here.
pub fn private_backup_dir(override_home: Option<&str>, kind: &str) -> Result<PathBuf> {
    let root = paddock_dir(override_home)?.join("backups");
    let dir = if kind.is_empty() {
        root.clone()
    } else {
        root.join(kind)
    };
    std::fs::create_dir_all(&dir).map_err(|e| crate::error::CoreError::io(&dir, e))?;
    #[cfg(unix)]
    for d in [&root, &dir] {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| crate::error::CoreError::io(d, e))?;
    }
    Ok(dir)
}

/// Open `path` for writing as a 0600 file, restrictive from the first byte.
pub fn create_private(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let f = o.open(path)?;
    // `mode` only applies to a new file; tighten one that was already there.
    #[cfg(unix)]
    if f.metadata()?.is_file() {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(f)
}

/// `~/.paddock/logs` — daemon and per-service logs.
pub fn logs_dir(override_home: Option<&str>) -> Result<PathBuf> {
    Ok(paddock_dir(override_home)?.join("logs"))
}

/// `~/.paddock/state` — small daemon-owned JSON state (worker and scheduler
/// settings, last-run records) that must survive a daemon restart.
pub fn state_dir(override_home: Option<&str>) -> Result<PathBuf> {
    Ok(paddock_dir(override_home)?.join("state"))
}

/// `~/.paddock/mail` — captured emails (one `.eml` per message).
pub fn mail_dir(override_home: Option<&str>) -> Result<PathBuf> {
    Ok(paddock_dir(override_home)?.join("mail"))
}

/// `~/.paddock/sms` — captured text messages (one `.json` per message).
pub fn sms_dir(override_home: Option<&str>) -> Result<PathBuf> {
    Ok(paddock_dir(override_home)?.join("sms"))
}

/// `~/.paddock/services` — per-instance data directories.
pub fn services_dir(override_home: Option<&str>) -> Result<PathBuf> {
    Ok(paddock_dir(override_home)?.join("services"))
}

/// `~/.paddock/engines` — engine binaries `paddock service install` downloads, laid
/// out as `<engine>/<version>/bin/<server>`.
pub fn engines_dir(override_home: Option<&str>) -> Result<PathBuf> {
    Ok(paddock_dir(override_home)?.join("engines"))
}

/// `~/.paddock/services.toml` — the service-instance registry.
pub fn services_config(override_home: Option<&str>) -> Result<PathBuf> {
    Ok(paddock_dir(override_home)?.join("services.toml"))
}

/// A filesystem-safe key for a PHP binary path, used to name the directory
/// holding the config we generate for it.
pub fn php_key(php_bin: &std::path::Path) -> String {
    php_bin
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

/// `~/.paddock/php/<key>` — generated php-fpm and ini config for one PHP binary.
pub fn php_dir(override_home: Option<&str>, php_bin: &std::path::Path) -> Result<PathBuf> {
    Ok(paddock_dir(override_home)?
        .join("php")
        .join(php_key(php_bin)))
}

/// `~/.paddock/php/<key>/conf.d` — paddock's *own* ini scan directory for a PHP binary.
///
/// The daemon points its php-fpm masters at this via `PHP_INI_SCAN_DIR` so we
/// can load Xdebug without ever writing to the system's `conf.d`.
pub fn php_conf_dir(override_home: Option<&str>, php_bin: &std::path::Path) -> Result<PathBuf> {
    Ok(php_dir(override_home, php_bin)?.join("conf.d"))
}

/// `~/.paddock/xdebug` — where Xdebug writes profiler and trace output.
pub fn xdebug_dir(override_home: Option<&str>) -> Result<PathBuf> {
    Ok(paddock_dir(override_home)?.join("xdebug"))
}

/// `~/.paddock/php/<key>/spx-conf.d` — paddock's SPX-only ini scan dir for a PHP binary.
///
/// Separate from `php_conf_dir` (which holds the Xdebug loader) so a profiler
/// master can load SPX without an Xdebug-only master picking up SPX's directives.
pub fn spx_conf_dir(override_home: Option<&str>, php_bin: &std::path::Path) -> Result<PathBuf> {
    Ok(php_dir(override_home, php_bin)?.join("spx-conf.d"))
}

/// `~/.paddock/php/<key>/spx-reports` — where SPX writes profiles for this PHP line.
pub fn spx_data_dir(override_home: Option<&str>, php_bin: &std::path::Path) -> Result<PathBuf> {
    Ok(php_dir(override_home, php_bin)?.join("spx-reports"))
}

/// `~/.paddock/snapshots` — per-site backups (`paddock snapshot`).
pub fn snapshots_dir(override_home: Option<&str>) -> Result<PathBuf> {
    Ok(paddock_dir(override_home)?.join("snapshots"))
}

/// `~/.paddock/instance-backups` — whole-instance backups (`paddock service backup`),
/// kept apart from per-site snapshots so neither's pruning touches the other.
pub fn instance_backups_dir(override_home: Option<&str>) -> Result<PathBuf> {
    Ok(paddock_dir(override_home)?.join("instance-backups"))
}

/// `~/.paddock/templates` — starter templates (`paddock template`).
pub fn templates_dir(override_home: Option<&str>) -> Result<PathBuf> {
    Ok(paddock_dir(override_home)?.join("templates"))
}

/// A name that is safe to use as a single directory component: non-empty, no
/// separators, no `..`/leading dot, no control characters.
pub fn safe_component(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0'])
        && !name.chars().any(|c| c.is_control())
}

/// `~/.paddock/templates/<name>` — one starter template's files (plus `.paddock-template.json`).
///
/// This is the integration point for a New Project wizard: `paddock new
/// --template NAME` copies this directory (see `paddock_core::template`). Errors
/// on a name that isn't a single safe path component.
pub fn template_dir(override_home: Option<&str>, name: &str) -> Result<PathBuf> {
    if !safe_component(name) {
        return Err(CoreError::Message(format!(
            "`{name}` is not a valid template name (no slashes, no leading dot)"
        )));
    }
    Ok(templates_dir(override_home)?.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_names_are_single_components() {
        assert!(template_dir(Some("/h"), "laravel-starter").is_ok());
        for bad in ["", "..", ".hidden", "a/b", "a\\b", "../x"] {
            assert!(template_dir(Some("/h"), bad).is_err(), "{bad}");
        }
        assert_eq!(
            template_dir(Some("/h"), "x").unwrap(),
            std::path::PathBuf::from("/h/.paddock/templates/x")
        );
    }

    #[test]
    fn pipe_hash_ignores_case_and_slash_style() {
        let a = pipe_hash(std::path::Path::new(r"C:\Users\Tom\AppData\Local\paddock"));
        let b = pipe_hash(std::path::Path::new("c:/users/tom/appdata/local/paddock"));
        assert_eq!(a, b);
        assert_ne!(
            a,
            pipe_hash(std::path::Path::new(r"C:\Users\Ann\AppData\Local\paddock"))
        );
    }
}

#[cfg(all(test, unix))]
mod private_backup_tests {
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn backups_are_readable_by_the_owner_only() {
        let home = std::env::temp_dir().join(format!("pdk-private-{}", std::process::id()));
        let h = home.to_str().unwrap();
        let mode = |p: &std::path::Path| p.metadata().unwrap().permissions().mode() & 0o777;
        // A loose folder and file from an earlier version are tightened.
        let loose = super::paddock_dir(Some(h)).unwrap().join("backups/auto");
        std::fs::create_dir_all(&loose).unwrap();
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(loose.join("old.sql"), "x").unwrap();
        let dir = super::private_backup_dir(Some(h), "auto").unwrap();
        assert_eq!((mode(&dir), mode(dir.parent().unwrap())), (0o700, 0o700));
        for name in ["new.sql", "old.sql"] {
            super::create_private(&dir.join(name)).unwrap();
            assert_eq!(mode(&dir.join(name)), 0o600, "{name}");
        }
        std::fs::remove_dir_all(home).ok();
    }
}
