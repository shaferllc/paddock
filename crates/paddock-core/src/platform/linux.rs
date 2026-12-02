//! Linux: systemd, systemd-resolved, and the distro CA store + browser NSS
//! databases.
//!
//! - **Service**: a `systemd --user` unit (`~/.config/systemd/user/paddockd.service`),
//!   paddockd on the fallback ports :8080/:8443.
//! - **:80/:443**: a user manager can't bind them (`ip_unprivileged_port_start`
//!   is 1024 and a user unit can't be granted `CAP_NET_BIND_SERVICE`), so — like
//!   the macOS LaunchDaemon — `paddock setup` installs *system* socket units
//!   (`paddockd-http.socket`, `paddockd-https.socket`) that systemd binds as root and
//!   hands to `paddockd.service`, which runs as the login user. paddockd adopts them
//!   through `LISTEN_FDS` (see [`parse_listen_fds`]).
//! - **`.test`**: a `systemd-resolved` drop-in routing `~test` to paddock's DNS.
//! - **CA**: the distro anchor directory + its update command, plus every NSS
//!   database a browser reads (run as the user, never as root).
//!
//! The renderers and parsers are pure so they are unit-tested on any OS; only
//! the `systemctl`/`certutil` shell-outs need a Linux box.

use std::path::{Path, PathBuf};

use super::{
    run, run_interactive, valid_tld, validate_service_args, PlatformError, PlatformOps,
    PlatformResult,
};

pub struct Linux;

const UNIT: &str = "paddockd.service";
const HTTP_SOCKET: &str = "paddockd-http.socket";
const HTTPS_SOCKET: &str = "paddockd-https.socket";
const SYSTEM_UNIT_DIR: &str = "/etc/systemd/system";
const RESOLVED_DROPIN_DIR: &str = "/etc/systemd/resolved.conf.d";
const NSS_NICKNAME: &str = "paddock local CA";

// Pre-rename names, removed on install/uninstall so the old and new units never race.
const LEGACY_UNIT: &str = "dpld.service";
const LEGACY_HTTP_SOCKET: &str = "dpld-http.socket";
const LEGACY_HTTPS_SOCKET: &str = "dpld-https.socket";
const LEGACY_NSS_NICKNAME: &str = "dpl local CA";

/// The pre-rename CA anchor file name for a layout (`dpl-ca.crt` / `dpl-ca.pem`).
fn legacy_ca_file(layout: &CaLayout) -> String {
    layout.file.replacen("paddock-ca", "dpl-ca", 1)
}

/// Pre-rename units that exist under the given roots (testable on any OS).
pub fn legacy_artifacts_in(home: &Path, system_dir: &Path) -> Vec<super::LegacyArtifact> {
    let mut out = Vec::new();
    let user = home.join(".config/systemd/user").join(LEGACY_UNIT);
    if user.exists() {
        out.push(super::LegacyArtifact {
            what: "systemd user unit dpld.service",
            path: user,
        });
    }
    for name in [LEGACY_HTTP_SOCKET, LEGACY_HTTPS_SOCKET, LEGACY_UNIT] {
        let p = system_dir.join(name);
        if p.exists() {
            out.push(super::LegacyArtifact {
                what: "systemd system unit (dpld)",
                path: p,
            });
        }
    }
    out
}

fn user_unit_path() -> PlatformResult<PathBuf> {
    let home = crate::paths::home(None).map_err(|e| PlatformError::Failed(e.to_string()))?;
    Ok(home.join(".config/systemd/user").join(UNIT))
}

fn system_unit(name: &str) -> PathBuf {
    Path::new(SYSTEM_UNIT_DIR).join(name)
}

fn system_installed() -> bool {
    system_unit(HTTP_SOCKET).exists()
}

// ---- pure renderers / parsers ----

/// Escape a value for a quoted systemd word: backslash, quote, and the two
/// substitution characters (`%` specifiers, `$` env expansion).
fn unit_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$")
}

/// The per-user unit: paddockd on the fallback ports.
pub fn render_user_unit(paddockd: &str) -> String {
    format!(
        "[Unit]\nDescription=paddock local dev daemon\n\n[Service]\nExecStart=\"{paddockd}\"\n\
         Environment=PADDOCK_HTTP_PORT=8080\nEnvironment=PADDOCK_HTTPS_PORT=8443\nRestart=always\n\n\
         [Install]\nWantedBy=default.target\n",
        paddockd = unit_escape(paddockd),
    )
}

/// A system socket unit binding `127.0.0.1:<port>` and naming the descriptor
/// `name`, handed to `paddockd.service`.
pub fn render_socket_unit(name: &str, port: u16) -> String {
    format!(
        "[Unit]\nDescription=paddock local dev daemon — :{port}\n\n\
         [Socket]\nListenStream=127.0.0.1:{port}\nFileDescriptorName={name}\nService={UNIT}\n\n\
         [Install]\nWantedBy=sockets.target\n"
    )
}

/// The system service that runs paddockd as `user` on the sockets systemd holds.
pub fn render_system_service(user: &str, home: &str, paddockd: &str) -> String {
    format!(
        "[Unit]\nDescription=paddock local dev daemon\nRequires={HTTP_SOCKET} {HTTPS_SOCKET}\n\
         After=network.target {HTTP_SOCKET} {HTTPS_SOCKET}\n\n\
         [Service]\nUser={user}\nExecStart=\"{paddockd}\"\n\
         Environment=\"HOME={home}\"\n\
         Environment=PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin\n\
         Restart=always\n\n\
         [Install]\nWantedBy=multi-user.target\n",
        paddockd = unit_escape(paddockd),
        home = unit_escape(home),
    )
}

/// systemd-resolved drop-in routing `~tld` to paddock's DNS responder.
pub fn render_resolved_dropin(tld: &str, port: u16) -> String {
    format!(
        "# Installed by paddock — routes *.{tld} to paddock's DNS responder.\n\
         [Resolve]\nDNS=127.0.0.1:{port}\nDomains=~{tld}\n"
    )
}

/// Where a distro keeps trust anchors and how it rebuilds the bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaLayout {
    pub dir: &'static str,
    pub file: &'static str,
    pub update: &'static str,
    pub update_args: &'static [&'static str],
    pub remove_args: &'static [&'static str],
}

const CA_LAYOUTS: [CaLayout; 3] = [
    // Debian, Ubuntu
    CaLayout {
        dir: "/usr/local/share/ca-certificates",
        file: "paddock-ca.crt",
        update: "update-ca-certificates",
        update_args: &[],
        remove_args: &["--fresh"],
    },
    // Fedora, RHEL
    CaLayout {
        dir: "/etc/pki/ca-trust/source/anchors",
        file: "paddock-ca.pem",
        update: "update-ca-trust",
        update_args: &["extract"],
        remove_args: &["extract"],
    },
    // Arch
    CaLayout {
        dir: "/etc/ca-certificates/trust-source/anchors",
        file: "paddock-ca.crt",
        update: "update-ca-trust",
        update_args: &["extract"],
        remove_args: &["extract"],
    },
];

/// The first layout whose anchor directory exists, per `exists`.
pub fn pick_ca_layout(exists: impl Fn(&str) -> bool) -> Option<CaLayout> {
    CA_LAYOUTS.into_iter().find(|l| exists(l.dir))
}

fn ca_layout() -> PlatformResult<CaLayout> {
    pick_ca_layout(|d| Path::new(d).is_dir()).ok_or_else(|| {
        PlatformError::Failed(
            "no system CA directory found (looked for /usr/local/share/ca-certificates, \
             /etc/pki/ca-trust/source/anchors, /etc/ca-certificates/trust-source/anchors) — \
             install ca-certificates, or trust the CA in your browser by hand"
                .into(),
        )
    })
}

/// Descriptors systemd passed us, per `sd_listen_fds(3)`: `(name, fd)` pairs.
///
/// Takes the environment values and our pid as arguments so it is testable. A
/// `LISTEN_PID` that isn't ours means the variables were inherited from a
/// parent and aren't for this process. Unnamed descriptors get systemd's
/// default name, `unknown`.
pub fn parse_listen_fds(
    listen_pid: Option<&str>,
    listen_fds: Option<&str>,
    listen_fdnames: Option<&str>,
    our_pid: u32,
) -> Vec<(String, i32)> {
    const FIRST_FD: i32 = 3;
    if listen_pid.and_then(|p| p.trim().parse::<u32>().ok()) != Some(our_pid) {
        return Vec::new();
    }
    let count: i32 = listen_fds.and_then(|n| n.trim().parse().ok()).unwrap_or(0);
    let names: Vec<&str> = listen_fdnames
        .map(|n| n.split(':').collect())
        .unwrap_or_default();
    (0..count.max(0))
        .map(|i| {
            (
                names
                    .get(i as usize)
                    .copied()
                    .unwrap_or("unknown")
                    .to_string(),
                FIRST_FD + i,
            )
        })
        .collect()
}

// ---- NSS (browser) trust stores ----

/// NSS database directories (`sql:` format) that exist under `home`: Chromium's
/// shared one and every Firefox profile, including snap and flatpak installs.
fn nss_dirs(home: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for shared in [".pki/nssdb", "snap/chromium/current/.pki/nssdb"] {
        let d = home.join(shared);
        if d.join("cert9.db").exists() {
            dirs.push(d);
        }
    }
    for root in [
        ".mozilla/firefox",
        "snap/firefox/common/.mozilla/firefox",
        ".var/app/org.mozilla.firefox/.mozilla/firefox",
    ] {
        let Ok(entries) = std::fs::read_dir(home.join(root)) else {
            continue;
        };
        for e in entries.flatten() {
            if e.path().join("cert9.db").exists() {
                dirs.push(e.path());
            }
        }
    }
    dirs
}

fn certutil_available() -> bool {
    // Spawning at all means it's on PATH; its exit status for -H varies by build.
    std::process::Command::new("certutil")
        .arg("-H")
        .output()
        .is_ok()
}

const NO_CERTUTIL: &str = "Skipped the browser trust stores: `certutil` not found. Install it \
(libnss3-tools on Debian/Ubuntu, nss-tools on Fedora/Arch) and re-run `paddock trust` so Chrome and \
Firefox accept https://*.test.";

impl PlatformOps for Linux {
    fn os(&self) -> &'static str {
        "linux"
    }
    fn service_manager(&self) -> &'static str {
        "systemd"
    }
    fn trust_store(&self) -> &'static str {
        "the system trust store"
    }

    // ---- service manager ----

    fn service_install(&self, paddockd: &Path) -> PlatformResult<String> {
        if let Ok(home) = crate::paths::home(None) {
            let _ = self.legacy_remove_user(&home);
        }
        let path = user_unit_path()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).ok();
        }
        std::fs::write(&path, render_user_unit(&paddockd.to_string_lossy()))
            .map_err(|e| PlatformError::Failed(format!("writing {}: {e}", path.display())))?;
        run("systemctl", &["--user", "daemon-reload"])?;
        run("systemctl", &["--user", "enable", "--now", UNIT])?;
        Ok("✓ Installed and started the paddockd systemd user unit.".into())
    }

    fn service_uninstall(&self) -> PlatformResult<String> {
        let _ = run("systemctl", &["--user", "disable", "--now", UNIT]);
        let _ = std::fs::remove_file(user_unit_path()?);
        let _ = run("systemctl", &["--user", "daemon-reload"]);
        if let Ok(home) = crate::paths::home(None) {
            let _ = self.legacy_remove_user(&home);
        }
        Ok("✓ Removed the paddockd systemd user unit.".into())
    }

    fn service_start(&self) -> PlatformResult<String> {
        if system_installed() {
            run_interactive(
                "sudo",
                &["systemctl", "start", HTTP_SOCKET, HTTPS_SOCKET, UNIT],
            )?;
            return Ok("✓ Started paddockd (system service, owns :80/:443).".into());
        }
        run("systemctl", &["--user", "start", UNIT])?;
        Ok("✓ Started paddockd.".into())
    }

    fn service_stop(&self) -> PlatformResult<String> {
        if system_installed() {
            // Stop the sockets too, or the next connection would just start it again.
            run_interactive(
                "sudo",
                &["systemctl", "stop", HTTP_SOCKET, HTTPS_SOCKET, UNIT],
            )?;
            return Ok("✓ Stopped paddockd (system service).".into());
        }
        run("systemctl", &["--user", "stop", UNIT])?;
        Ok("✓ Stopped paddockd.".into())
    }

    fn service_status(&self) -> PlatformResult<String> {
        if system_installed() {
            return Ok("paddockd system service: installed (owns :80/:443)\n  Run `paddock status` to see whether it's up.".into());
        }
        let out = std::process::Command::new("systemctl")
            .args(["--user", "status", UNIT])
            .output()
            .map_err(|e| PlatformError::Failed(format!("running systemctl: {e}")))?;
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    }

    // ---- :80/:443 ----

    fn low_ports_installed(&self) -> bool {
        system_installed()
    }

    fn low_ports_install(&self, user: &str, home: &str, paddockd: &str) -> PlatformResult<String> {
        validate_service_args(user, home, paddockd)?;
        // The old sockets hold :80/:443; release them before the new ones bind.
        let _ = self.legacy_remove_system();
        let write = |name: &str, body: String| -> PlatformResult<()> {
            let p = system_unit(name);
            std::fs::write(&p, body)
                .map_err(|e| PlatformError::Failed(format!("writing {}: {e}", p.display())))
        };
        write(HTTP_SOCKET, render_socket_unit("http", 80))?;
        write(HTTPS_SOCKET, render_socket_unit("https", 443))?;
        write(UNIT, render_system_service(user, home, paddockd))?;

        // Replace any running copy, then start it.
        let _ = run("systemctl", &["stop", HTTP_SOCKET, HTTPS_SOCKET, UNIT]);
        run("systemctl", &["daemon-reload"])?;
        run(
            "systemctl",
            &["enable", "--now", HTTP_SOCKET, HTTPS_SOCKET, UNIT],
        )?;
        Ok(format!(
            ":80 and :443 are now bound by systemd and handed to paddockd as {user}. \
             Sites are reachable at http://<name>.test with no port."
        ))
    }

    fn low_ports_remove(&self) -> PlatformResult<String> {
        let _ = run(
            "systemctl",
            &["disable", "--now", HTTP_SOCKET, HTTPS_SOCKET, UNIT],
        );
        for name in [HTTP_SOCKET, HTTPS_SOCKET, UNIT] {
            let _ = std::fs::remove_file(system_unit(name));
        }
        let _ = run("systemctl", &["daemon-reload"]);
        let _ = self.legacy_remove_system();
        Ok("Removed the :80/:443 systemd units. Sites fall back to :8080/:8443.".into())
    }

    fn legacy_artifacts(&self, home: &Path) -> Vec<super::LegacyArtifact> {
        legacy_artifacts_in(home, Path::new(SYSTEM_UNIT_DIR))
    }

    fn legacy_remove_user(&self, home: &Path) -> PlatformResult<String> {
        let unit = home.join(".config/systemd/user").join(LEGACY_UNIT);
        if !unit.exists() {
            return Ok(String::new());
        }
        let _ = run("systemctl", &["--user", "disable", "--now", LEGACY_UNIT]);
        let _ = std::fs::remove_file(&unit);
        let _ = run("systemctl", &["--user", "daemon-reload"]);
        Ok("Removed the old dpld systemd user unit.".into())
    }

    fn legacy_remove_system(&self) -> PlatformResult<String> {
        let names = [LEGACY_HTTP_SOCKET, LEGACY_HTTPS_SOCKET, LEGACY_UNIT];
        if !names.iter().any(|n| system_unit(n).exists()) {
            return Ok(String::new());
        }
        let _ = run(
            "systemctl",
            &[
                "disable",
                "--now",
                LEGACY_HTTP_SOCKET,
                LEGACY_HTTPS_SOCKET,
                LEGACY_UNIT,
            ],
        );
        for name in names {
            let _ = std::fs::remove_file(system_unit(name));
        }
        let _ = run("systemctl", &["daemon-reload"]);
        Ok("Replaced the old dpld systemd units.".into())
    }

    // ---- resolver ----

    fn resolver_install(&self, tld: &str, port: u16) -> PlatformResult<String> {
        valid_tld(tld)?;
        if run("systemctl", &["is-active", "--quiet", "systemd-resolved"]).is_err() {
            return Err(PlatformError::Failed(format!(
                "systemd-resolved isn't running, so *.{tld} can't be routed to paddock. \
                 Start it, or use per-site hosts entries instead: `paddock resolution hosts`."
            )));
        }
        let path = self
            .resolver_location(tld)
            .expect("linux always has a drop-in path");
        std::fs::create_dir_all(RESOLVED_DROPIN_DIR)
            .map_err(|e| PlatformError::Failed(format!("mkdir {RESOLVED_DROPIN_DIR}: {e}")))?;
        let _ =
            std::fs::remove_file(Path::new(RESOLVED_DROPIN_DIR).join(format!("dpl-{tld}.conf")));
        std::fs::write(&path, render_resolved_dropin(tld, port))
            .map_err(|e| PlatformError::Failed(format!("writing {}: {e}", path.display())))?;
        run("systemctl", &["restart", "systemd-resolved"])?;
        Ok(format!(
            "Installed {} — *.{tld} now resolves to 127.0.0.1.",
            path.display()
        ))
    }

    fn resolver_remove(&self, tld: &str) -> PlatformResult<String> {
        valid_tld(tld)?;
        let path = self
            .resolver_location(tld)
            .expect("linux always has a drop-in path");
        let existed = std::fs::remove_file(&path).is_ok()
            | std::fs::remove_file(Path::new(RESOLVED_DROPIN_DIR).join(format!("dpl-{tld}.conf")))
                .is_ok();
        if existed {
            let _ = run("systemctl", &["restart", "systemd-resolved"]);
        }
        Ok(format!("Removed {}.", path.display()))
    }

    fn resolver_location(&self, tld: &str) -> Option<PathBuf> {
        Some(Path::new(RESOLVED_DROPIN_DIR).join(format!("paddock-{tld}.conf")))
    }

    // ---- CA trust ----

    fn ca_trust_install(&self, pem: &Path) -> PlatformResult<String> {
        let layout = ca_layout()?;
        let dst = Path::new(layout.dir).join(layout.file);
        // The same CA may already be anchored under its pre-rename file name.
        let _ = std::fs::remove_file(Path::new(layout.dir).join(legacy_ca_file(&layout)));
        std::fs::copy(pem, &dst)
            .map_err(|e| PlatformError::Failed(format!("copying CA to {}: {e}", dst.display())))?;
        run(layout.update, layout.update_args)?;
        Ok("Local CA installed into the system trust store.".into())
    }

    fn ca_trust_remove(&self, _pem: &Path) -> PlatformResult<String> {
        let layout = ca_layout()?;
        let _ = std::fs::remove_file(Path::new(layout.dir).join(layout.file));
        let _ = std::fs::remove_file(Path::new(layout.dir).join(legacy_ca_file(&layout)));
        run(layout.update, layout.remove_args)?;
        Ok("Local CA removed from the system trust store.".into())
    }

    fn ca_trust_install_user(&self, pem: &Path, home: &Path) -> PlatformResult<String> {
        if !certutil_available() {
            return Ok(NO_CERTUTIL.into());
        }
        // Chromium reads ~/.pki/nssdb and won't create it for us; make an empty one.
        let shared = home.join(".pki/nssdb");
        if !shared.join("cert9.db").exists() && std::fs::create_dir_all(&shared).is_ok() {
            let _ = run(
                "certutil",
                &[
                    "-N",
                    "-d",
                    &format!("sql:{}", shared.display()),
                    "--empty-password",
                ],
            );
        }
        let dbs = nss_dirs(home);
        let mut added = 0;
        for db in &dbs {
            let dir = format!("sql:{}", db.display());
            // Replace rather than stack duplicates when the CA was regenerated.
            let _ = run("certutil", &["-D", "-n", NSS_NICKNAME, "-d", &dir]);
            let _ = run("certutil", &["-D", "-n", LEGACY_NSS_NICKNAME, "-d", &dir]);
            if run(
                "certutil",
                &[
                    "-A",
                    "-n",
                    NSS_NICKNAME,
                    "-t",
                    "C,,",
                    "-i",
                    &pem.to_string_lossy(),
                    "-d",
                    &dir,
                ],
            )
            .is_ok()
            {
                added += 1;
            }
        }
        Ok(format!(
            "Local CA added to {added} browser trust store(s) (restart the browser to pick it up)."
        ))
    }

    fn ca_trust_remove_user(&self, _pem: &Path, home: &Path) -> PlatformResult<String> {
        if !certutil_available() {
            return Ok(String::new());
        }
        for db in nss_dirs(home) {
            for nick in [NSS_NICKNAME, LEGACY_NSS_NICKNAME] {
                let _ = run(
                    "certutil",
                    &["-D", "-n", nick, "-d", &format!("sql:{}", db.display())],
                );
            }
        }
        Ok("Local CA removed from the browser trust stores.".into())
    }

    fn ca_trusted(&self, pem: &Path) -> Option<bool> {
        let layout = pick_ca_layout(|d| Path::new(d).is_dir())?;
        let ours = std::fs::read(pem).ok()?;
        let installed = std::fs::read(Path::new(layout.dir).join(layout.file)).ok();
        Some(installed.is_some_and(|b| b == ours))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_artifacts_are_found_by_the_old_names_only() {
        let root =
            std::env::temp_dir().join(format!("paddock-linux-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (home, sys) = (root.join("home"), root.join("system"));
        std::fs::create_dir_all(home.join(".config/systemd/user")).unwrap();
        std::fs::create_dir_all(&sys).unwrap();
        assert!(legacy_artifacts_in(&home, &sys).is_empty());
        std::fs::write(sys.join("paddockd.service"), "x").unwrap();
        assert!(legacy_artifacts_in(&home, &sys).is_empty());
        std::fs::write(sys.join("dpld-http.socket"), "x").unwrap();
        std::fs::write(home.join(".config/systemd/user/dpld.service"), "x").unwrap();
        assert_eq!(legacy_artifacts_in(&home, &sys).len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_ca_file_name_mirrors_the_layout() {
        for l in CA_LAYOUTS {
            let old = legacy_ca_file(&l);
            assert!(old.starts_with("dpl-ca."), "{old}");
            assert_eq!(old.rsplit('.').next(), l.file.rsplit('.').next());
        }
    }

    #[test]
    fn listen_fds_names_the_descriptors() {
        let got = parse_listen_fds(Some("42"), Some("2"), Some("http:https"), 42);
        assert_eq!(got, vec![("http".to_string(), 3), ("https".to_string(), 4)]);
    }

    #[test]
    fn listen_fds_ignores_variables_meant_for_another_pid() {
        assert!(parse_listen_fds(Some("41"), Some("2"), Some("http:https"), 42).is_empty());
        assert!(parse_listen_fds(None, Some("2"), None, 42).is_empty());
        assert!(parse_listen_fds(Some("42"), Some("junk"), None, 42).is_empty());
    }

    #[test]
    fn listen_fds_default_name_when_unnamed() {
        assert_eq!(
            parse_listen_fds(Some("7"), Some("1"), None, 7),
            vec![("unknown".to_string(), 3)]
        );
    }

    #[test]
    fn units_carry_what_the_loader_needs() {
        let sock = render_socket_unit("https", 443);
        assert!(sock.contains("ListenStream=127.0.0.1:443"));
        assert!(sock.contains("FileDescriptorName=https"));
        let svc = render_system_service("tom", "/home/tom", "/usr/local/bin/paddockd");
        assert!(svc.contains("User=tom"));
        assert!(svc.contains("ExecStart=\"/usr/local/bin/paddockd\""));
        assert!(svc.contains("Requires=paddockd-http.socket paddockd-https.socket"));
    }

    #[test]
    fn unit_paths_cannot_inject_directives() {
        let svc = render_system_service("tom", "/home/a\"b%h", "/bin/d$x");
        assert!(svc.contains(r#"Environment="HOME=/home/a\"b%%h""#), "{svc}");
        assert!(svc.contains("ExecStart=\"/bin/d$$x\""), "{svc}");
    }

    #[test]
    fn resolved_dropin_routes_only_the_tld() {
        let d = render_resolved_dropin("test", 5333);
        assert!(d.contains("DNS=127.0.0.1:5333"));
        assert!(d.contains("Domains=~test"));
    }

    #[test]
    fn ca_layout_follows_the_distro() {
        let debian = pick_ca_layout(|d| d == "/usr/local/share/ca-certificates").unwrap();
        assert_eq!(debian.update, "update-ca-certificates");
        let fedora = pick_ca_layout(|d| d == "/etc/pki/ca-trust/source/anchors").unwrap();
        assert_eq!(
            (fedora.update, fedora.file),
            ("update-ca-trust", "paddock-ca.pem")
        );
        assert!(pick_ca_layout(|_| false).is_none());
    }
}
