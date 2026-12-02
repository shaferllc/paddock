//! macOS: launchd (a per-user LaunchAgent, or a system LaunchDaemon that owns
//! :80/:443), `/etc/resolver/<tld>`, and the System keychain.

use std::path::{Path, PathBuf};

use super::{
    capture, run, run_interactive, valid_tld, validate_service_args, PlatformError, PlatformOps,
    PlatformResult,
};

pub struct MacOs;

/// The per-user LaunchAgent (no root; paddockd on the fallback ports).
const LABEL: &str = "dev.paddock.paddockd.agent";
/// The system LaunchDaemon `paddock setup` installs; launchd binds :80/:443 for it.
const SOCKETD_LABEL: &str = "dev.paddock.paddockd";
const SOCKETD_PLIST: &str = "/Library/LaunchDaemons/dev.paddock.paddockd.plist";
/// Pre-rename labels: the system LaunchDaemon and the per-user LaunchAgent.
pub const LEGACY_DAEMON_LABEL: &str = "com.dply.dpld";
pub const LEGACY_AGENT_LABEL: &str = "com.tomshafer.dpld";
const LEGACY_DAEMON_PLIST_DIR: &str = "/Library/LaunchDaemons";
const KEYCHAIN: &str = "/Library/Keychains/System.keychain";

fn agent_plist_path() -> PlatformResult<PathBuf> {
    let home = crate::paths::home(None).map_err(|e| PlatformError::Failed(e.to_string()))?;
    Ok(home
        .join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist")))
}

/// The pre-rename agent plist for `home`'s user.
pub fn legacy_agent_plist(home: &Path) -> PathBuf {
    home.join("Library/LaunchAgents")
        .join(format!("{LEGACY_AGENT_LABEL}.plist"))
}

/// The pre-rename LaunchDaemon plist under `daemons_dir`.
pub fn legacy_daemon_plist(daemons_dir: &Path) -> PathBuf {
    daemons_dir.join(format!("{LEGACY_DAEMON_LABEL}.plist"))
}

/// Which pre-rename plists exist. Takes the directories so tests can point at
/// a temp dir instead of the real `/Library`.
pub fn legacy_artifacts_in(home: &Path, daemons_dir: &Path) -> Vec<super::LegacyArtifact> {
    let mut out = Vec::new();
    let daemon = legacy_daemon_plist(daemons_dir);
    if daemon.exists() {
        out.push(super::LegacyArtifact {
            what: "LaunchDaemon com.dply.dpld",
            path: daemon,
        });
    }
    let agent = legacy_agent_plist(home);
    if agent.exists() {
        out.push(super::LegacyArtifact {
            what: "LaunchAgent com.tomshafer.dpld",
            path: agent,
        });
    }
    out
}

fn socketd_installed() -> bool {
    Path::new(SOCKETD_PLIST).exists()
}

/// Escape the five XML metacharacters so a path can't close a tag and inject keys.
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

impl PlatformOps for MacOs {
    fn os(&self) -> &'static str {
        "macos"
    }
    fn service_manager(&self) -> &'static str {
        "launchd"
    }
    fn trust_store(&self) -> &'static str {
        "the system keychain"
    }

    // ---- service manager ----

    fn service_install(&self, paddockd: &Path) -> PlatformResult<String> {
        let logs =
            crate::paths::logs_dir(None).map_err(|e| PlatformError::Failed(e.to_string()))?;
        std::fs::create_dir_all(&logs).ok();
        // Two agents would fight over the control socket and the ports.
        if let Ok(home) = crate::paths::home(None) {
            let _ = self.legacy_remove_user(&home);
        }
        let path = agent_plist_path()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).ok();
        }
        // Redirect :80/:443 requires the pf setup from `paddock setup`; the agent runs
        // paddockd on the fallback ports which that redirect targets.
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>{LABEL}</string>
    <key>ProgramArguments</key>
    <array><string>{paddockd}</string></array>
    <key>EnvironmentVariables</key>
    <dict>
        <key>PADDOCK_HTTP_PORT</key><string>8080</string>
        <key>PADDOCK_HTTPS_PORT</key><string>8443</string>
        <!-- launchd hands us a minimal PATH; add Homebrew so php/php-fpm and
             the database engines are discoverable. -->
        <key>PATH</key><string>/opt/homebrew/bin:/opt/homebrew/sbin:/usr/local/bin:/usr/local/sbin:/usr/bin:/bin:/usr/sbin:/sbin</string>
    </dict>
    <key>RunAtLoad</key><true/>
    <key>KeepAlive</key><true/>
    <key>StandardOutPath</key><string>{out}</string>
    <key>StandardErrorPath</key><string>{err}</string>
</dict>
</plist>
"#,
            paddockd = paddockd.display(),
            out = logs.join("paddockd.out.log").display(),
            err = logs.join("paddockd.err.log").display(),
        );
        std::fs::write(&path, plist)
            .map_err(|e| PlatformError::Failed(format!("writing {}: {e}", path.display())))?;
        // (Re)load the agent.
        let _ = run("launchctl", &["unload", &path.to_string_lossy()]);
        run("launchctl", &["load", &path.to_string_lossy()])?;
        Ok("✓ Installed and started the paddockd LaunchAgent — it now runs on login.\n  Ports: http 8080 / https 8443 (pair with `paddock setup` for clean :80/:443).".into())
    }

    fn service_uninstall(&self) -> PlatformResult<String> {
        let path = agent_plist_path()?;
        let _ = run("launchctl", &["unload", &path.to_string_lossy()]);
        let _ = std::fs::remove_file(&path);
        if let Ok(home) = crate::paths::home(None) {
            let _ = self.legacy_remove_user(&home);
        }
        Ok("✓ Removed the paddockd LaunchAgent.".into())
    }

    fn service_start(&self) -> PlatformResult<String> {
        if socketd_installed() {
            let target = format!("system/{SOCKETD_LABEL}");
            // Already bootstrapped? Then kickstart it instead of erroring.
            if run_interactive("sudo", &["launchctl", "bootstrap", "system", SOCKETD_PLIST])
                .is_err()
            {
                run_interactive("sudo", &["launchctl", "kickstart", &target])?;
            }
            return Ok("✓ Started paddockd (LaunchDaemon, owns :80/:443).".into());
        }
        let path = agent_plist_path()?;
        if !path.exists() {
            let old = crate::paths::home(None)
                .map(|h| !self.legacy_artifacts(&h).is_empty())
                .unwrap_or(false);
            return Err(PlatformError::Failed(if old {
                "paddockd isn't installed, but the old dpld service is — run `sudo paddock setup` (or `paddock daemon install` for :8080 only) to replace it".into()
            } else {
                "paddockd isn't installed — run `sudo paddock setup` (or `paddock daemon install` for :8080 only)".into()
            }));
        }
        // Load the agent (KeepAlive + RunAtLoad start it); if it's already loaded,
        // kick it with `start`.
        if run("launchctl", &["load", &path.to_string_lossy()]).is_err() {
            run("launchctl", &["start", LABEL])?;
        }
        Ok("✓ Started paddockd.".into())
    }

    fn service_stop(&self) -> PlatformResult<String> {
        if socketd_installed() {
            // KeepAlive is on, so `stop` would just respawn it — boot it out of the
            // system domain to actually stop it. It comes back on reboot or `start`.
            run_interactive(
                "sudo",
                &["launchctl", "bootout", &format!("system/{SOCKETD_LABEL}")],
            )?;
            return Ok("✓ Stopped paddockd (LaunchDaemon).".into());
        }
        // The agent sets KeepAlive, so `launchctl stop` just triggers a respawn —
        // unload the agent to actually stop it (it reloads on next login / `start`).
        let path = agent_plist_path()?;
        run("launchctl", &["unload", &path.to_string_lossy()])?;
        Ok("✓ Stopped paddockd.".into())
    }

    fn service_status(&self) -> PlatformResult<String> {
        if socketd_installed() {
            // `launchctl list` only shows the caller's own domain, so a user can't see
            // a system job here. Report what we can check without sudo, and point at
            // the command that actually probes the running daemon.
            return Ok("paddockd LaunchDaemon: installed (owns :80/:443)\n  Run `paddock status` to see whether it's up.".into());
        }
        let text = capture("launchctl", &["list"])
            .ok_or_else(|| PlatformError::Failed("launchctl list failed".into()))?;
        let listed = text.lines().any(|l| l.contains(LABEL));
        Ok(format!(
            "paddockd LaunchAgent: {}",
            if listed { "loaded" } else { "not installed" }
        ))
    }

    // ---- :80/:443 ----

    fn low_ports_installed(&self) -> bool {
        socketd_installed()
    }

    /// launchd binds both sockets as root at boot, then spawns `paddockd` as `user` and
    /// hands over the descriptors. The daemon never runs as root, and there is no
    /// system state left behind that another tool can flush — which is exactly what
    /// went wrong with the pf `rdr` anchor this replaces (any `pfctl -f /etc/pf.conf`
    /// from Docker, a VPN, or a reboot silently dropped the redirect). Any leftover
    /// pf anchor from an older paddock is cleaned up here.
    fn low_ports_install(&self, user: &str, home: &str, paddockd: &str) -> PlatformResult<String> {
        validate_service_args(user, home, paddockd)?;

        // The old daemon holds 127.0.0.1:80/:443 through its own launchd sockets;
        // the new bootstrap would fail while it is loaded. Take it down first.
        let replaced = self.legacy_remove_system().unwrap_or_default();

        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>{label}</string>
    <key>ProgramArguments</key>
    <array><string>{paddockd}</string></array>
    <!-- launchd (root) binds the sockets, then drops to this user to run paddockd. -->
    <key>UserName</key><string>{user}</string>
    <key>Sockets</key>
    <dict>
        <key>http</key>
        <dict>
            <key>SockNodeName</key><string>127.0.0.1</string>
            <key>SockServiceName</key><string>80</string>
            <key>SockType</key><string>stream</string>
            <key>SockFamily</key><string>IPv4</string>
        </dict>
        <key>https</key>
        <dict>
            <key>SockNodeName</key><string>127.0.0.1</string>
            <key>SockServiceName</key><string>443</string>
            <key>SockType</key><string>stream</string>
            <key>SockFamily</key><string>IPv4</string>
        </dict>
    </dict>
    <key>EnvironmentVariables</key>
    <dict>
        <key>HOME</key><string>{home}</string>
        <!-- launchd hands us a minimal PATH; add Homebrew so php/php-fpm and
             the database engines are discoverable. -->
        <key>PATH</key><string>/opt/homebrew/bin:/opt/homebrew/sbin:/usr/local/bin:/usr/local/sbin:/usr/bin:/bin:/usr/sbin:/sbin</string>
    </dict>
    <key>RunAtLoad</key><true/>
    <key>KeepAlive</key><true/>
    <!-- Without this a background job is CPU-throttled; it serves web requests. -->
    <key>ProcessType</key><string>Interactive</string>
    <!-- No StandardOutPath here: launchd would open it as root inside a
         user-writable dir (symlink => root file write). paddockd opens its own log
         as the user when it sees this variable. -->
    <key>EnvironmentVariables</key>
    <dict><key>PADDOCKD_SELF_LOG</key><string>1</string></dict>
</dict>
</plist>
"#,
            label = SOCKETD_LABEL,
            paddockd = xml_escape(paddockd),
            user = xml_escape(user),
            home = xml_escape(home),
        );

        std::fs::write(SOCKETD_PLIST, plist)
            .map_err(|e| PlatformError::Failed(format!("writing {SOCKETD_PLIST}: {e}")))?;
        // launchd refuses a plist that is group- or world-writable.
        let _ = run("chown", &["root:wheel", SOCKETD_PLIST]);
        let _ = run("chmod", &["0644", SOCKETD_PLIST]);

        // Replace any running copy, then start it. `bootstrap` is the modern spelling;
        // fall back to `load -w` on older systems.
        let target = format!("system/{SOCKETD_LABEL}");
        let _ = run("launchctl", &["bootout", &target]);
        run("launchctl", &["bootstrap", "system", SOCKETD_PLIST])
            .or_else(|_| run("launchctl", &["load", "-w", SOCKETD_PLIST]))?;
        let _ = run("launchctl", &["enable", &target]);

        let pf = remove_portmap_files();
        let replaced = if replaced.is_empty() {
            String::new()
        } else {
            format!(" {replaced}")
        };
        Ok(format!(
            ":80 and :443 are now bound by launchd and handed to paddockd as {user}.{pf}{replaced} \
             Sites are reachable at http://<name>.test with no port."
        ))
    }

    fn low_ports_remove(&self) -> PlatformResult<String> {
        let target = format!("system/{SOCKETD_LABEL}");
        let _ = run("launchctl", &["bootout", &target]);
        let _ = run("launchctl", &["unload", "-w", SOCKETD_PLIST]);
        let _ = std::fs::remove_file(SOCKETD_PLIST);
        // `unsetup` removes both generations of the daemon.
        let legacy = self.legacy_remove_system().unwrap_or_default();
        Ok(format!(
            "Removed the :80/:443 LaunchDaemon. Sites fall back to :8080/:8443.{}",
            if legacy.is_empty() {
                String::new()
            } else {
                format!(" {legacy}")
            }
        ))
    }

    fn legacy_artifacts(&self, home: &Path) -> Vec<super::LegacyArtifact> {
        legacy_artifacts_in(home, Path::new(LEGACY_DAEMON_PLIST_DIR))
    }

    fn legacy_remove_user(&self, home: &Path) -> PlatformResult<String> {
        let plist = legacy_agent_plist(home);
        let existed = plist.exists();
        // `bootout` needs the user's gui domain; `unload` covers older launchd.
        if let Some(uid) = capture("id", &["-u"]).map(|u| u.trim().to_string()) {
            let _ = run(
                "launchctl",
                &["bootout", &format!("gui/{uid}/{LEGACY_AGENT_LABEL}")],
            );
        }
        if existed {
            let _ = run("launchctl", &["unload", &plist.to_string_lossy()]);
            let _ = std::fs::remove_file(&plist);
            return Ok(format!("Removed the old {LEGACY_AGENT_LABEL} LaunchAgent."));
        }
        Ok(String::new())
    }

    fn legacy_remove_system(&self) -> PlatformResult<String> {
        let plist = legacy_daemon_plist(Path::new(LEGACY_DAEMON_PLIST_DIR));
        let existed = plist.exists();
        let _ = run(
            "launchctl",
            &["bootout", &format!("system/{LEGACY_DAEMON_LABEL}")],
        );
        if existed {
            let _ = run("launchctl", &["unload", "-w", &plist.to_string_lossy()]);
            let _ = std::fs::remove_file(&plist);
            return Ok(format!(
                "Replaced the old {LEGACY_DAEMON_LABEL} LaunchDaemon."
            ));
        }
        Ok(String::new())
    }

    fn low_ports_remove_legacy(&self) -> PlatformResult<String> {
        remove_portmap_files();
        Ok("Port redirect removed.".into())
    }

    // ---- resolver ----

    fn resolver_install(&self, tld: &str, port: u16) -> PlatformResult<String> {
        valid_tld(tld)?;
        std::fs::create_dir_all("/etc/resolver")
            .map_err(|e| PlatformError::Failed(format!("mkdir /etc/resolver: {e}")))?;
        let path = format!("/etc/resolver/{tld}");
        std::fs::write(&path, format!("nameserver 127.0.0.1\nport {port}\n"))
            .map_err(|e| PlatformError::Failed(format!("writing {path}: {e}")))?;
        Ok(format!(
            "Installed {path} — *.{tld} now resolves to 127.0.0.1."
        ))
    }

    fn resolver_remove(&self, tld: &str) -> PlatformResult<String> {
        valid_tld(tld)?;
        let path = format!("/etc/resolver/{tld}");
        let _ = std::fs::remove_file(&path);
        Ok(format!("Removed {path}."))
    }

    fn resolver_location(&self, tld: &str) -> Option<PathBuf> {
        Some(PathBuf::from(format!("/etc/resolver/{tld}")))
    }

    // ---- CA trust ----

    fn ca_trust_install(&self, pem: &Path) -> PlatformResult<String> {
        // Re-trusting needs an interactive keychain prompt, which the GUI's root
        // authorization sheet can't show — so don't ask when trust is already in place.
        if run("security", &["verify-cert", "-c", &pem.to_string_lossy()]).is_ok() {
            return Ok("Local CA already trusted.".into());
        }
        run(
            "security",
            &[
                "add-trusted-cert",
                "-d",
                "-r",
                "trustRoot",
                "-k",
                KEYCHAIN,
                &pem.to_string_lossy(),
            ],
        )?;
        Ok("Local CA added to the System keychain — browsers now trust https://*.test.".into())
    }

    fn ca_trust_remove(&self, pem: &Path) -> PlatformResult<String> {
        run(
            "security",
            &["remove-trusted-cert", "-d", &pem.to_string_lossy()],
        )?;
        Ok("Local CA removed from the System keychain.".into())
    }

    fn ca_trusted(&self, pem: &Path) -> Option<bool> {
        let printed = capture(
            "openssl",
            &[
                "x509",
                "-in",
                &pem.to_string_lossy(),
                "-noout",
                "-fingerprint",
                "-sha1",
            ],
        )?;
        let fingerprint = printed
            .split('=')
            .nth(1)?
            .trim()
            .replace(':', "")
            .to_uppercase();
        let keychain = capture("security", &["find-certificate", "-a", "-Z", KEYCHAIN])?;
        Some(keychain.to_uppercase().contains(&fingerprint))
    }
}

/// Tear down the pf redirect a pre-launchd paddock may have left behind. Reported so
/// an upgrading user can see the old mechanism go away.
fn remove_portmap_files() -> String {
    let had_anchor = Path::new("/etc/pf.anchors/dpl").exists();
    let _ = std::fs::remove_file("/etc/pf.anchors/dpl");
    let _ = std::fs::remove_file("/etc/pf-dpl.conf");
    let _ = run("pfctl", &["-a", "dpl", "-F", "all"]);
    if had_anchor {
        " The old pf redirect was removed."
    } else {
        ""
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("paddock-macos-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn new_labels_differ_from_the_legacy_ones() {
        assert_eq!(SOCKETD_LABEL, "dev.paddock.paddockd");
        assert_eq!(LABEL, "dev.paddock.paddockd.agent");
        assert_eq!(LEGACY_DAEMON_LABEL, "com.dply.dpld");
        assert_eq!(LEGACY_AGENT_LABEL, "com.tomshafer.dpld");
        // The agent check `launchctl list | contains(LABEL)` must not match the daemon label.
        assert_ne!(LABEL, SOCKETD_LABEL);
    }

    #[test]
    fn finds_legacy_plists_in_the_given_dirs_only() {
        let root = tmp("legacy");
        let home = root.join("home");
        let daemons = root.join("LaunchDaemons");
        std::fs::create_dir_all(home.join("Library/LaunchAgents")).unwrap();
        std::fs::create_dir_all(&daemons).unwrap();
        assert!(legacy_artifacts_in(&home, &daemons).is_empty());

        std::fs::write(legacy_daemon_plist(&daemons), "x").unwrap();
        std::fs::write(legacy_agent_plist(&home), "x").unwrap();
        // The *new* plists are not legacy.
        std::fs::write(daemons.join("dev.paddock.paddockd.plist"), "x").unwrap();
        let found = legacy_artifacts_in(&home, &daemons);
        let whats: Vec<_> = found.iter().map(|a| a.what).collect();
        assert_eq!(
            whats,
            [
                "LaunchDaemon com.dply.dpld",
                "LaunchAgent com.tomshafer.dpld"
            ]
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
