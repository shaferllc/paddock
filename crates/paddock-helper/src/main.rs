//! Privileged one-shot helper — the security boundary between rootless daily
//! use and the one-time privileged setup. It is invoked as root (via `sudo`)
//! by `paddock setup` / `paddock trust`, performs exactly one strictly-validated
//! operation, and exits.
//!
//! Operations:
//!   trust-ca <ca.pem>              add the local CA to the system trust store
//!   untrust-ca <ca.pem>           remove it
//!   install-resolver <tld> <port> route *.tld to the local DNS responder
//!   remove-resolver <tld>         undo it
//!   install-socketd <user> <home> <paddockd>  service owning :80/:443
//!                                 (LaunchDaemon on macOS, systemd sockets on Linux)
//!   remove-socketd                undo it
//!   install-portmap <http> <https> retired; fails with a pointer to `paddock setup`
//!   remove-portmap                undo it (also tears down a legacy pf anchor)
//!
//! The per-OS work is in `paddock_core::platform`.

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let op = args.first().map(String::as_str);

    let result = match op {
        Some("--version") => {
            println!("paddock-helper {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Some("trust-ca") => arg(&args, 1).and_then(trust_ca),
        Some("untrust-ca") => arg(&args, 1).and_then(untrust_ca),
        Some("install-resolver") => match (arg(&args, 1), arg(&args, 2)) {
            (Ok(tld), Ok(port)) => install_resolver(&tld, &port),
            _ => Err("usage: install-resolver <tld> <port>".into()),
        },
        Some("remove-resolver") => arg(&args, 1).and_then(|t| remove_resolver(&t)),
        Some("install-portmap") => match (arg(&args, 1), arg(&args, 2)) {
            (Ok(http), Ok(https)) => install_portmap(&http, &https),
            _ => Err("usage: install-portmap <http_port> <https_port>".into()),
        },
        Some("remove-portmap") => remove_portmap(),
        Some("install-socketd") => match (arg(&args, 1), arg(&args, 2), arg(&args, 3)) {
            (Ok(user), Ok(home), Ok(paddockd)) => install_socketd(&user, &home, &paddockd),
            _ => Err("usage: install-socketd <user> <home> <paddockd-path>".into()),
        },
        Some("remove-socketd") => remove_socketd(),
        Some("sync-hosts") => sync_hosts(&args[1..]),
        Some("clear-hosts") => sync_hosts(&[]),
        Some("install-sudoers") => match (arg(&args, 1), arg(&args, 2)) {
            (Ok(user), Ok(helper)) => install_sudoers(&user, &helper),
            _ => Err("usage: install-sudoers <user> <helper-path>".into()),
        },
        Some("remove-sudoers") => remove_sudoers(),
        Some(other) => Err(format!("unknown operation: {other}")),
        None => Err("expected an operation (this helper is invoked by `paddock`)".into()),
    };

    match result {
        Ok(msg) => {
            println!("{msg}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("paddock-helper: {e}");
            ExitCode::FAILURE
        }
    }
}

fn arg(args: &[String], i: usize) -> Result<String, String> {
    args.get(i)
        .cloned()
        .ok_or_else(|| format!("missing argument {i}"))
}

/// Validate a TLD is a simple label (no path traversal into /etc/resolver).
fn valid_tld(tld: &str) -> Result<(), String> {
    paddock_core::platform::valid_tld(tld).map_err(|e| e.to_string())
}

fn valid_port(p: &str) -> Result<u16, String> {
    p.parse::<u16>().map_err(|_| format!("invalid port: {p}"))
}

// ---- platform-specific operations: CA trust, resolver, :80/:443 ----
//
// The per-OS work lives behind `paddock_core::platform`; this binary only
// validates arguments and is the privilege boundary.

fn plat() -> &'static dyn paddock_core::platform::PlatformOps {
    paddock_core::platform::current()
}

fn trust_ca(pem: String) -> Result<String, String> {
    plat()
        .ca_trust_install(std::path::Path::new(&pem))
        .map_err(|e| e.to_string())
}

fn untrust_ca(pem: String) -> Result<String, String> {
    plat()
        .ca_trust_remove(std::path::Path::new(&pem))
        .map_err(|e| e.to_string())
}

fn install_resolver(tld: &str, port: &str) -> Result<String, String> {
    valid_tld(tld)?;
    let port = valid_port(port)?;
    plat()
        .resolver_install(tld, port)
        .map_err(|e| e.to_string())
}

fn remove_resolver(tld: &str) -> Result<String, String> {
    valid_tld(tld)?;
    plat().resolver_remove(tld).map_err(|e| e.to_string())
}

/// Install the system job that owns :80 and :443 and runs `paddockd` as `user`
/// (a LaunchDaemon on macOS, systemd socket units on Linux).
fn install_socketd(user: &str, home: &str, paddockd: &str) -> Result<String, String> {
    plat()
        .low_ports_install(user, home, paddockd)
        .map_err(|e| e.to_string())
}

fn remove_socketd() -> Result<String, String> {
    plat().low_ports_remove().map_err(|e| e.to_string())
}

/// Kept so an older `paddock` invoking this helper fails loudly instead of
/// silently doing nothing: :80/:443 come from the service manager now.
fn install_portmap(_http: &str, _https: &str) -> Result<String, String> {
    Err(format!(
        "this paddock binds :80/:443 via {}; run `sudo paddock setup` instead",
        plat().service_manager()
    ))
}

fn remove_portmap() -> Result<String, String> {
    remove_legacy_sudoers();
    remove_socketd()?;
    plat().low_ports_remove_legacy().map_err(|e| e.to_string())
}

// ---- /etc/hosts management (Private-Relay-safe alternative to a resolver) ----

const HOSTS_BEGIN: &str = "# >>> paddock managed (do not edit) >>>";
const HOSTS_END: &str = "# <<< paddock managed <<<";
/// Pre-rename markers. A block written by an old `dpl` is dropped on the next
/// sync, so entries are never duplicated across the rename.
const LEGACY_HOSTS_BEGIN: &str = "# >>> dpl managed (do not edit) >>>";
const LEGACY_HOSTS_END: &str = "# <<< dpl managed <<<";
const HOSTS_PATH: &str = "/etc/hosts";

/// A hostname safe to write into /etc/hosts (letters/digits/dot/hyphen only).
fn valid_hostname(h: &str) -> Result<(), String> {
    let ok = !h.is_empty()
        && h.len() <= 253
        && !h.starts_with(['.', '-'])
        && h.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    if ok {
        Ok(())
    } else {
        Err(format!("invalid hostname: {h}"))
    }
}

/// `current` with every managed block (new or pre-rename markers) removed and
/// everything else kept verbatim.
fn strip_managed_blocks(current: &str) -> String {
    let mut out = String::new();
    let mut in_block = false;
    for line in current.lines() {
        match line.trim() {
            HOSTS_BEGIN | LEGACY_HOSTS_BEGIN => in_block = true,
            HOSTS_END | LEGACY_HOSTS_END => in_block = false,
            _ if !in_block => {
                out.push_str(line);
                out.push('\n');
            }
            _ => {}
        }
    }
    out
}

/// Rewrite the paddock-managed block of /etc/hosts to map exactly `hosts` →
/// 127.0.0.1 (IPv4 only, so the browser reaches paddockd's IPv4 listener). An empty
/// list clears the block. Everything outside the markers is preserved verbatim.
fn sync_hosts(hosts: &[String]) -> Result<String, String> {
    for h in hosts {
        valid_hostname(h)?;
    }
    let current =
        std::fs::read_to_string(HOSTS_PATH).map_err(|e| format!("reading {HOSTS_PATH}: {e}"))?;

    // Drop any existing managed block, keep the rest.
    let out = strip_managed_blocks(&current);
    let mut out = out.trim_end().to_string();
    out.push('\n');
    if !hosts.is_empty() {
        out.push_str(HOSTS_BEGIN);
        out.push('\n');
        for h in hosts {
            out.push_str("127.0.0.1\t");
            out.push_str(h);
            out.push('\n');
        }
        out.push_str(HOSTS_END);
        out.push('\n');
    }

    // Write via a temp file + rename so /etc/hosts is never half-written.
    let tmp = "/etc/hosts.paddock.tmp";
    std::fs::write(tmp, &out).map_err(|e| format!("writing {tmp}: {e}"))?;
    std::fs::rename(tmp, HOSTS_PATH).map_err(|e| format!("replacing {HOSTS_PATH}: {e}"))?;
    Ok(format!(
        "Synced {} host entr{} to {HOSTS_PATH}.",
        hosts.len(),
        if hosts.len() == 1 { "y" } else { "ies" }
    ))
}

// ---- sudoers (let paddock update /etc/hosts without a password prompt) ----

fn valid_user(u: &str) -> Result<(), String> {
    let ok = !u.is_empty()
        && u.len() <= 32
        && u.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.');
    if ok {
        Ok(())
    } else {
        Err(format!("invalid user: {u}"))
    }
}

fn install_sudoers(user: &str, helper: &str) -> Result<String, String> {
    valid_user(user)?;
    let path = std::path::Path::new(helper);
    if !path.is_absolute() || !path.is_file() {
        return Err(format!(
            "helper path must be an absolute existing file: {helper}"
        ));
    }
    if helper.contains([',', '\n', ' ', '"', '\\']) {
        return Err("helper path contains disallowed characters".into());
    }
    // Only the hosts-sync operations, nothing else.
    let content = format!(
        "# Installed by paddock — lets paddock keep /etc/hosts in sync without a password.\n\
         {user} ALL=(root) NOPASSWD: {helper} sync-hosts *, {helper} clear-hosts\n"
    );
    let dst = "/etc/sudoers.d/paddock";
    let tmp = "/etc/sudoers.d/.paddock.tmp";
    std::fs::write(tmp, &content).map_err(|e| format!("writing {tmp}: {e}"))?;
    let _ = run("chmod", &["0440", tmp]);
    // Validate before activating — a malformed sudoers file could lock out sudo.
    match std::process::Command::new("visudo")
        .args(["-cf", tmp])
        .output()
    {
        Ok(o) if o.status.success() => {}
        _ => {
            let _ = std::fs::remove_file(tmp);
            return Err("sudoers validation failed — not installed".into());
        }
    }
    std::fs::rename(tmp, dst).map_err(|e| format!("installing {dst}: {e}"))?;
    remove_legacy_sudoers();
    Ok(format!(
        "Installed {dst} — paddock can update /etc/hosts without a password."
    ))
}

/// The pre-rename sudoers entry names the old helper path. It would be a stale
/// NOPASSWD grant for a binary that may no longer exist (or be replaced), so it
/// goes whenever sudoers are installed or removed, and on `unsetup`.
fn remove_legacy_sudoers() {
    let _ = std::fs::remove_file("/etc/sudoers.d/dpl");
}

fn remove_sudoers() -> Result<String, String> {
    remove_legacy_sudoers();
    let _ = std::fs::remove_file("/etc/sudoers.d/paddock");
    Ok("Removed /etc/sudoers.d/paddock.".into())
}

// ---- helper ----

fn run(program: &str, args: &[&str]) -> Result<(), String> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("running {program}: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{program} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_both_new_and_legacy_managed_blocks() {
        let hosts = format!(
            "127.0.0.1 localhost\n{LEGACY_HOSTS_BEGIN}\n127.0.0.1\told.test\n{LEGACY_HOSTS_END}\n\
             10.0.0.1 keep.me\n{HOSTS_BEGIN}\n127.0.0.1\tnew.test\n{HOSTS_END}\n"
        );
        let out = strip_managed_blocks(&hosts);
        assert_eq!(out, "127.0.0.1 localhost\n10.0.0.1 keep.me\n");
    }
}
