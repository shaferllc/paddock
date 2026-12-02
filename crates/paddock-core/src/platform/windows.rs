//! Windows: a per-user Scheduled Task, an NRPT rule for `.test`, and the
//! Trusted Root certificate store. Everything is driven through `powershell`
//! and `certutil`, which ship with every supported Windows, so there is no
//! extra dependency and nothing here needs a Windows-only crate (which is also
//! why this file compiles — and its pure helpers are unit-tested — on any OS).
//!
//! # Why a per-user Scheduled Task and not a Windows service
//!
//! * A service must speak the Service Control Manager protocol (a `ServiceMain`
//!   entry point, status reports) — a Windows-only dependency and a second
//!   execution mode for `paddockd`. A task just runs the same `paddockd.exe`.
//! * paddockd is a *per-user* daemon: it owns `%LOCALAPPDATA%\paddock`, spawns the
//!   user's PHP, Node and database engines, and reads the user's PATH. A service
//!   runs in session 0 as SYSTEM or a service account, with none of that.
//! * A logon-triggered task for the current user needs no elevation to register,
//!   restarts on failure, and is visible/stoppable in Task Scheduler.
//! * If a locked-down machine refuses the task, install falls back to an
//!   `HKCU\...\Run` entry, which needs no privilege at all.
//!
//! # :80/:443
//!
//! Windows has no privileged-port concept: an ordinary user process can bind
//! `127.0.0.1:80`. So there is no socket-activation helper like launchd/systemd
//! — `paddockd` binds directly. The only thing that gets in the way is something
//! else holding the port (IIS / the `W3SVC` service via HTTP.sys, Docker, an
//! old Apache), which [`Windows::low_ports_install`] reports. `netsh http
//! urlacl` is for HTTP.sys applications and does not apply: paddockd uses its own
//! TCP listener. No firewall rule is needed either — it listens on loopback only.
//!
//! # `.test`
//!
//! The Name Resolution Policy Table (`Add-DnsClientNrptRule`) routes `*.test`
//! to a DNS server. Unlike macOS's `/etc/resolver`, an NRPT rule can only name
//! an *address*, never a port, so on Windows paddockd's DNS responder must listen on
//! port 53 ([`super::DNS_PORT`]).
//!
//! # CA trust
//!
//! `certutil -addstore Root` into the machine store when elevated (every
//! account trusts it), else `certutil -user -addstore Root` (this user only; the
//! shell shows a confirmation dialog).
//!
//! None of this has been run on a real Windows machine.

use std::path::{Path, PathBuf};

use super::{valid_tld, PlatformError, PlatformOps, PlatformResult};

pub struct Windows;

/// Scheduled Task name (in the root folder, so `schtasks /query /tn paddockd` works).
const TASK: &str = "paddockd";
/// `HKCU` autostart fallback value name.
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
/// Comment stamped on the NRPT rule so we only ever remove our own.
const NRPT_COMMENT: &str = "paddock local DNS";
/// Pre-rename names, removed on install/uninstall.
const LEGACY_TASK: &str = "dpld";
const LEGACY_RUN_VALUE: &str = "dpld";
const LEGACY_NRPT_COMMENT: &str = "dpl local DNS";
/// `CREATE_NO_WINDOW`.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW`.
#[cfg(windows)]
const DETACHED: u32 = 0x0000_0008 | 0x0000_0200 | CREATE_NO_WINDOW;

// ---- pure helpers (unit-tested everywhere) ----

/// Quote for a PowerShell single-quoted string literal.
pub(crate) fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Standard base64, enough for `powershell -EncodedCommand` (UTF-16LE input).
fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// A script as `-EncodedCommand` text, which sidesteps every layer of command
/// line quoting (paths with spaces and quotes are the whole problem on Windows).
pub fn encode_command(script: &str) -> String {
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64(&utf16)
}

fn reject_control(what: &str, s: &str) -> PlatformResult<()> {
    if s.is_empty() || s.chars().any(char::is_control) {
        return Err(PlatformError::Invalid(format!(
            "{what} is empty or has control characters"
        )));
    }
    Ok(())
}

/// The script that registers the logon task for `user` (empty = whoever runs it).
pub(crate) fn task_script(paddockd: &str, user: &str) -> String {
    let who = if user.is_empty() {
        "[System.Security.Principal.WindowsIdentity]::GetCurrent().Name".to_string()
    } else {
        ps_quote(user)
    };
    format!(
        "$ErrorActionPreference = 'Stop'\n\
         $who = {who}\n\
         $action = New-ScheduledTaskAction -Execute {paddockd} -Argument '--service'\n\
         $trigger = New-ScheduledTaskTrigger -AtLogOn -User $who\n\
         $principal = New-ScheduledTaskPrincipal -UserId $who -LogonType Interactive -RunLevel Limited\n\
         $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries \
         -StartWhenAvailable -MultipleInstances IgnoreNew -ExecutionTimeLimit ([TimeSpan]::Zero) \
         -RestartCount 5 -RestartInterval (New-TimeSpan -Minutes 1)\n\
         Register-ScheduledTask -TaskName {task} -Action $action -Trigger $trigger \
         -Principal $principal -Settings $settings \
         -Description 'paddock local development daemon' -Force | Out-Null\n",
        paddockd = ps_quote(paddockd),
        task = ps_quote(TASK),
    )
}

pub(crate) fn nrpt_install_script(tld: &str) -> String {
    let ns = ps_quote(&format!(".{tld}"));
    let c = ps_quote(NRPT_COMMENT);
    let old = ps_quote(LEGACY_NRPT_COMMENT);
    format!(
        "$ErrorActionPreference = 'Stop'\n\
         Get-DnsClientNrptRule | Where-Object {{ ($_.Comment -eq {c} -or $_.Comment -eq {old}) -and $_.Namespace -contains {ns} }} \
         | Remove-DnsClientNrptRule -Force\n\
         Add-DnsClientNrptRule -Namespace {ns} -NameServers '127.0.0.1' -Comment {c}\n\
         Clear-DnsClientCache\n"
    )
}

pub(crate) fn nrpt_remove_script(tld: &str) -> String {
    let ns = ps_quote(&format!(".{tld}"));
    let c = ps_quote(NRPT_COMMENT);
    let old = ps_quote(LEGACY_NRPT_COMMENT);
    format!(
        "$ErrorActionPreference = 'Stop'\n\
         Get-DnsClientNrptRule | Where-Object {{ ($_.Comment -eq {c} -or $_.Comment -eq {old}) -and $_.Namespace -contains {ns} }} \
         | Remove-DnsClientNrptRule -Force\n\
         Clear-DnsClientCache\n"
    )
}

/// Pull the hex digest out of `certutil -hashfile <f> SHA1` output: a header
/// line, the digest (spaced on old Windows), then a trailer line.
pub(crate) fn parse_certutil_hash(out: &str) -> Option<String> {
    out.lines()
        .map(|l| l.split_whitespace().collect::<String>())
        .find(|l| l.len() == 40 && l.chars().all(|c| c.is_ascii_hexdigit()))
        .map(|l| l.to_ascii_lowercase())
}

/// Listeners on :80/:443 that are not ours, from `Get-NetTCPConnection` rows of
/// `port pid name`. PID 4 is the kernel (HTTP.sys: IIS/W3SVC).
pub(crate) fn describe_port_owners(rows: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in rows.lines() {
        let mut f = line.split_whitespace();
        let (Some(port), Some(pid)) = (f.next(), f.next()) else {
            continue;
        };
        let name = f.next().unwrap_or("?");
        if name.eq_ignore_ascii_case("paddockd") {
            continue;
        }
        out.push(if pid == "4" {
            format!(
                ":{port} is held by the Windows HTTP service (IIS / World Wide Web Publishing). \
                 Stop it with `net stop w3svc` (elevated) or `iisreset /stop`."
            )
        } else {
            format!(":{port} is held by {name} (pid {pid}); stop it so paddockd can bind.")
        });
    }
    out
}

// ---- process helpers ----

fn command(program: &str) -> std::process::Command {
    #[allow(unused_mut)]
    let mut c = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

/// Run a PowerShell script, returning stdout; failure carries stderr.
fn ps(script: &str) -> PlatformResult<String> {
    let out = command("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-EncodedCommand",
        ])
        .arg(encode_command(script))
        .output()
        .map_err(|e| PlatformError::Failed(format!("running powershell: {e}")))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = err.trim();
        Err(PlatformError::Failed(if msg.is_empty() {
            format!("powershell exited with {}", out.status)
        } else {
            msg.to_string()
        }))
    }
}

fn certutil(args: &[&str]) -> Option<String> {
    let out = command("certutil.exe").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Whether this process holds an elevated token. `net session` needs admin and
/// has no side effects.
pub fn is_elevated() -> bool {
    command("net.exe")
        .arg("session")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn task_exists() -> bool {
    command("schtasks.exe")
        .args(["/query", "/tn", TASK])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn paddockd_running() -> bool {
    command("tasklist.exe")
        .args(["/fi", "imagename eq paddockd.exe", "/nh"])
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .to_ascii_lowercase()
                .contains("paddockd.exe")
        })
        .unwrap_or(false)
}

/// The `paddockd.exe` next to the running binary (`paddock.exe`, `paddock-helper.exe`).
fn sibling_paddockd() -> Option<PathBuf> {
    let p = std::env::current_exe().ok()?.with_file_name("paddockd.exe");
    p.is_file().then_some(p)
}

/// Spawn `paddockd --service` detached from this console.
fn spawn_detached(paddockd: &Path) -> PlatformResult<()> {
    let mut c = std::process::Command::new(paddockd);
    c.arg("--service")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(DETACHED);
    }
    c.spawn()
        .map(|_| ())
        .map_err(|e| PlatformError::Failed(format!("starting {}: {e}", paddockd.display())))
}

fn listener_rows() -> Option<String> {
    ps(
        "Get-NetTCPConnection -State Listen -LocalPort 80,443 -ErrorAction SilentlyContinue | \
        ForEach-Object { $p = Get-Process -Id $_.OwningProcess -ErrorAction SilentlyContinue; \
        \"$($_.LocalPort) $($_.OwningProcess) $($p.ProcessName)\" }",
    )
    .ok()
}

impl PlatformOps for Windows {
    fn os(&self) -> &'static str {
        "windows"
    }
    fn service_manager(&self) -> &'static str {
        "Task Scheduler"
    }
    fn trust_store(&self) -> &'static str {
        "the Windows certificate store"
    }

    // `%LOCALAPPDATA%\paddock` — `home` is the target user's profile directory.
    fn data_dir(&self, home: &Path) -> PathBuf {
        home.join("AppData").join("Local").join("paddock")
    }
    fn config_dir(&self, home: &Path) -> PathBuf {
        self.data_dir(home)
    }
    fn log_dir(&self, home: &Path) -> PathBuf {
        self.data_dir(home).join("logs")
    }

    // ---- service manager ----

    fn service_install(&self, paddockd: &Path) -> PlatformResult<String> {
        let paddockd_s = paddockd.to_string_lossy();
        reject_control("paddockd path", &paddockd_s)?;
        if !paddockd.is_absolute() {
            return Err(PlatformError::Invalid(format!(
                "paddockd path must be absolute: {paddockd_s}"
            )));
        }
        let _ = self.legacy_remove_user(Path::new(""));
        match ps(&task_script(&paddockd_s, "")) {
            Ok(_) => {
                // A leftover Run entry from an earlier fallback would start a second copy.
                let _ = command("reg.exe")
                    .args(["delete", RUN_KEY, "/v", "paddockd", "/f"])
                    .output();
                Ok(format!("Scheduled Task '{TASK}' registered: paddockd starts at logon and restarts on failure."))
            }
            Err(task_err) => {
                // Group policy or a locked-down account can refuse the task; a
                // per-user Run key needs no privilege.
                let data = format!("\"{paddockd_s}\" --service");
                let out = command("reg.exe")
                    .args([
                        "add", RUN_KEY, "/v", "paddockd", "/t", "REG_SZ", "/d", &data, "/f",
                    ])
                    .output()
                    .map_err(|e| PlatformError::Failed(format!("running reg: {e}")))?;
                if out.status.success() {
                    Ok(format!(
                        "Could not register a Scheduled Task ({task_err}); \
                         added a Run-at-logon entry instead (no automatic restart)."
                    ))
                } else {
                    Err(PlatformError::Failed(format!(
                        "registering the paddockd task: {task_err}"
                    )))
                }
            }
        }
    }

    fn legacy_remove_user(&self, _home: &Path) -> PlatformResult<String> {
        // The old per-user task / Run entry would start a second daemon at logon.
        let _ = ps(&format!(
            "Unregister-ScheduledTask -TaskName {} -Confirm:$false -ErrorAction SilentlyContinue",
            ps_quote(LEGACY_TASK)
        ));
        let _ = command("reg.exe")
            .args(["delete", RUN_KEY, "/v", LEGACY_RUN_VALUE, "/f"])
            .output();
        let _ = command("taskkill.exe")
            .args(["/im", "dpld.exe", "/f", "/t"])
            .output();
        Ok(String::new())
    }

    fn service_uninstall(&self) -> PlatformResult<String> {
        let _ = self.legacy_remove_user(Path::new(""));
        let _ = self.service_stop();
        let _ = ps(&format!(
            "Unregister-ScheduledTask -TaskName {} -Confirm:$false -ErrorAction SilentlyContinue",
            ps_quote(TASK)
        ));
        let _ = command("reg.exe")
            .args(["delete", RUN_KEY, "/v", "paddockd", "/f"])
            .output();
        Ok("paddockd autostart removed.".into())
    }

    fn service_start(&self) -> PlatformResult<String> {
        if paddockd_running() {
            return Ok("paddockd is already running.".into());
        }
        if task_exists() {
            ps(&format!("Start-ScheduledTask -TaskName {}", ps_quote(TASK)))?;
            return Ok(format!("Started Scheduled Task '{TASK}'."));
        }
        let paddockd = sibling_paddockd().ok_or_else(|| {
            PlatformError::Failed(
                "paddockd.exe not found next to paddock.exe; run `paddock setup` or start it by hand".into(),
            )
        })?;
        spawn_detached(&paddockd)?;
        Ok(format!("Started {}.", paddockd.display()))
    }

    fn service_stop(&self) -> PlatformResult<String> {
        // The task's process, or a hand-started one: either way it is paddockd.exe,
        // and its children go with it (paddockd puts itself in a kill-on-close job).
        if task_exists() {
            let _ = ps(&format!(
                "Stop-ScheduledTask -TaskName {} -ErrorAction SilentlyContinue",
                ps_quote(TASK)
            ));
        }
        let _ = command("taskkill.exe")
            .args(["/im", "paddockd.exe", "/f", "/t"])
            .output();
        Ok("Stopped paddockd.".into())
    }

    fn service_status(&self) -> PlatformResult<String> {
        let running = paddockd_running();
        let installed = task_exists();
        Ok(format!(
            "paddockd {} ({})",
            if running {
                "is running"
            } else {
                "is not running"
            },
            if installed {
                "Scheduled Task registered"
            } else {
                "no Scheduled Task"
            }
        ))
    }

    // ---- :80/:443 ----

    fn low_ports_supported(&self) -> bool {
        true
    }
    fn low_ports_installed(&self) -> bool {
        // Nothing owns the ports on Windows; "installed" means paddockd comes back
        // at logon, which is what makes :80/:443 reliably serve.
        task_exists()
    }
    fn low_ports_install(&self, user: &str, _home: &str, paddockd: &str) -> PlatformResult<String> {
        reject_control("paddockd path", paddockd)?;
        if !Path::new(paddockd).is_absolute() {
            return Err(PlatformError::Invalid(format!(
                "paddockd path must be absolute: {paddockd}"
            )));
        }
        if user.chars().any(char::is_control) {
            return Err(PlatformError::Invalid("user has control characters".into()));
        }
        // Possibly elevated as a *different* account (UAC over-the-shoulder), so
        // register the task for the human, not for whoever the helper runs as.
        ps(&task_script(paddockd, user))?;
        let mut msg = format!(
            "Scheduled Task '{TASK}' registered. paddockd binds :80/:443 directly (no privilege needed on Windows)."
        );
        if let Some(rows) = listener_rows() {
            for w in describe_port_owners(&rows) {
                msg.push_str("\n  ! ");
                msg.push_str(&w);
            }
        }
        Ok(msg)
    }
    fn low_ports_remove(&self) -> PlatformResult<String> {
        self.service_uninstall()
    }

    // ---- DNS ----

    fn resolver_install(&self, tld: &str, port: u16) -> PlatformResult<String> {
        valid_tld(tld)?;
        if port != super::DNS_PORT {
            return Err(PlatformError::Invalid(format!(
                "Windows' NRPT can only point at port {}, not {port}; run paddockd with PADDOCK_DNS_PORT={}",
                super::DNS_PORT,
                super::DNS_PORT
            )));
        }
        ps(&nrpt_install_script(tld))?;
        Ok(format!(
            "NRPT rule added: *.{tld} -> 127.0.0.1 (paddockd's DNS responder)."
        ))
    }
    fn resolver_remove(&self, tld: &str) -> PlatformResult<String> {
        valid_tld(tld)?;
        ps(&nrpt_remove_script(tld))?;
        Ok(format!("NRPT rule for .{tld} removed."))
    }
    fn resolver_location(&self, _tld: &str) -> Option<PathBuf> {
        // The NRPT lives in the registry/policy store, not a file `doctor` can stat.
        None
    }

    // ---- CA trust ----

    fn ca_trust_install(&self, pem: &Path) -> PlatformResult<String> {
        let pem_s = pem.to_string_lossy();
        reject_control("CA path", &pem_s)?;
        let elevated = is_elevated();
        let mut args = vec!["-f"];
        if !elevated {
            args.insert(0, "-user");
        }
        args.extend(["-addstore", "Root", &pem_s]);
        let out = command("certutil.exe")
            .args(&args)
            .output()
            .map_err(|e| PlatformError::Failed(format!("running certutil: {e}")))?;
        if out.status.success() {
            Ok(if elevated {
                "CA added to the machine Trusted Root store.".into()
            } else {
                "CA added to your Trusted Root store (this user only).".into()
            })
        } else {
            Err(PlatformError::Failed(format!(
                "certutil -addstore failed: {}",
                String::from_utf8_lossy(&out.stdout).trim()
            )))
        }
    }

    fn ca_trust_remove(&self, pem: &Path) -> PlatformResult<String> {
        let hash = cert_hash(pem)
            .ok_or_else(|| PlatformError::Failed(format!("could not hash {}", pem.display())))?;
        // Both stores: it may have been added by either flavour of `paddock trust`.
        let machine = is_elevated() && certutil(&["-delstore", "Root", &hash]).is_some();
        let user = certutil(&["-user", "-delstore", "Root", &hash]).is_some();
        if machine || user {
            Ok("CA removed from the Trusted Root store.".into())
        } else {
            Ok("CA was not in the Trusted Root store.".into())
        }
    }

    fn ca_trusted(&self, pem: &Path) -> Option<bool> {
        let hash = cert_hash(pem)?;
        Some(
            certutil(&["-user", "-store", "Root", &hash]).is_some()
                || certutil(&["-store", "Root", &hash]).is_some(),
        )
    }
}

fn cert_hash(pem: &Path) -> Option<String> {
    let out = certutil(&["-hashfile", &pem.to_string_lossy(), "SHA1"])?;
    parse_certutil_hash(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn encoded_command_is_utf16le() {
        // "hi" as UTF-16LE is 68 00 69 00.
        assert_eq!(encode_command("hi"), base64(&[0x68, 0, 0x69, 0]));
    }

    #[test]
    fn single_quotes_are_doubled() {
        assert_eq!(
            ps_quote(r"C:\Users\o'neil\paddockd.exe"),
            r"'C:\Users\o''neil\paddockd.exe'"
        );
    }

    #[test]
    fn task_script_quotes_the_path_and_runs_in_service_mode() {
        let s = task_script(r"C:\Program Files\paddock\paddockd.exe", "");
        assert!(
            s.contains(r"-Execute 'C:\Program Files\paddock\paddockd.exe' -Argument '--service'"),
            "{s}"
        );
        assert!(s.contains("-RunLevel Limited"));
        assert!(s.contains("-AtLogOn"));
        let s = task_script(r"C:\x\paddockd.exe", "tom");
        assert!(s.contains("$who = 'tom'"));
    }

    #[test]
    fn nrpt_scripts_only_touch_our_rule() {
        let s = nrpt_install_script("test");
        assert!(s.contains("Add-DnsClientNrptRule -Namespace '.test' -NameServers '127.0.0.1'"));
        assert!(s.contains("$_.Comment -eq 'paddock local DNS'"));
        assert!(nrpt_remove_script("test").contains("Remove-DnsClientNrptRule"));
    }

    #[test]
    fn resolver_refuses_a_non_53_port_and_bad_tlds() {
        assert!(Windows.resolver_install("test", 5333).is_err());
        assert!(Windows.resolver_install("a/b", 53).is_err());
    }

    #[test]
    fn certutil_hash_is_found_among_the_noise() {
        let out = "SHA1 hash of file C:\\ca.pem:\r\nab cd ef 01 23 45 67 89 ab cd ef 01 23 45 67 89 ab cd ef 01\r\nCertUtil: -hashfile command completed successfully.\r\n";
        assert_eq!(
            parse_certutil_hash(out).as_deref(),
            Some("abcdef0123456789abcdef0123456789abcdef01")
        );
        assert_eq!(parse_certutil_hash("nothing here"), None);
    }

    #[test]
    fn port_owner_report_names_http_sys() {
        let w = describe_port_owners("80 4 System\n443 1234 paddockd\n\n");
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("W3SVC") || w[0].contains("w3svc"));
    }

    #[test]
    fn paths_live_under_localappdata() {
        let h = Path::new(r"C:\Users\tom");
        assert!(
            Windows.log_dir(h).ends_with("paddock/logs")
                || Windows.log_dir(h).ends_with(r"paddock\logs")
        );
    }
}
