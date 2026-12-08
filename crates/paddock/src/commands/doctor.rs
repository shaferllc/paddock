//! `paddock doctor` — a structured health report for the local environment.
//!
//! Every probe produces a [`Check`] with a stable `id`, a severity, a
//! human-readable detail, and (where we know one) the exact command that fixes
//! it. The CLI renders the checks as marked lines; the GUI consumes the same
//! report as JSON (`paddock doctor --json`) and renders each check as a row with a
//! working "fix" button — so the two never drift.

use std::net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::path::Path;
use std::time::Duration;

use anyhow::Result;

use crate::checks::{Checks, Report, Status};
use crate::commands::local::{port_server, which};
use crate::daemon;
use paddock_core::ipc::{Request, Response, SiteInfo};

/// Categories in the order they're rendered.
const CATEGORIES: [&str; 10] = [
    "System",
    "Daemon",
    "Networking",
    "TLS",
    "PHP",
    "Sites",
    "Dependencies",
    "Services",
    "Workflows",
    "Tooling",
];

/// Run every probe and print the report (JSON with `--json`).
pub fn run(home: Option<&str>, json: bool) -> Result<()> {
    let report = build(home);
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    report.render();
    Ok(())
}

/// The only commands `--fix` runs unattended: both are harmless to repeat,
/// install nothing, remove nothing and change no project file.
fn safe_fix(command: &str) -> Option<Vec<String>> {
    let argv: Vec<String> = command.split_whitespace().map(str::to_string).collect();
    let words: Vec<&str> = argv.iter().map(String::as_str).collect();
    let safe = match words[..] {
        ["paddock", "reload"] => true,
        ["paddock", "service", "start", name] => {
            name.starts_with(|c: char| c.is_ascii_alphanumeric())
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        }
        _ => false,
    };
    safe.then_some(argv)
}

/// `paddock doctor [site] --fix`: apply the safe fixes, list the rest.
pub fn fix(home: Option<&str>, name: Option<&str>, json: bool) -> Result<()> {
    let name = name.map(str::to_lowercase);
    let health = crate::commands::health::collect(home, name.as_deref())?;
    // (command, safe to run)
    let mut commands: Vec<String> = match &name {
        Some(_) => Vec::new(),
        None => build(home)
            .checks
            .iter()
            .filter(|c| matches!(c.status, Status::Warn | Status::Fail))
            .filter_map(|c| c.fix.as_ref().map(|f| f.command.clone()))
            .collect(),
    };
    commands.extend(
        health
            .iter()
            .flat_map(|h| &h.findings)
            .filter_map(|f| f.fix.as_ref().map(|x| x.display())),
    );
    commands.sort();
    commands.dedup();
    let (mut applied, mut left, mut failed) = (Vec::new(), Vec::new(), Vec::new());
    for command in commands.into_iter().filter(|c| !c.is_empty()) {
        match safe_fix(&command) {
            Some(argv) => match crate::commands::health::run_fix(&argv, home)? {
                (true, _) => applied.push(command),
                (false, why) => failed.push(format!("{command}: {why}")),
            },
            None => left.push(command),
        }
    }
    if json {
        println!(
            "{}",
            serde_json::json!({"applied": applied, "failed": failed, "manual": left})
        );
        return Ok(());
    }
    for c in &applied {
        println!("fixed   {c}");
    }
    for c in &failed {
        println!("failed  {c}");
    }
    if applied.is_empty() && failed.is_empty() {
        println!("Nothing that is safe to fix automatically.");
    }
    if !left.is_empty() {
        println!("\nLeft for you to run:");
        for c in &left {
            println!("  {c}");
        }
    }
    Ok(())
}

/// `paddock doctor <site>`: why that site won't start, with offered fixes.
pub fn site(home: Option<&str>, name: &str, json: bool) -> Result<()> {
    let name = name.to_lowercase();
    let health = crate::commands::health::collect(home, Some(&name))?;
    let dir = health
        .first()
        .map(|h| std::path::PathBuf::from(&h.path))
        .unwrap_or_default();
    let cat = "Sites";
    let mut c = Checks::default();
    let running = matches!(daemon::call(Request::Ping, home), Ok(Response::Pong));
    if !running {
        c.add("site.daemon", cat, "Paddock", Status::Fail, "not running");
        // `start` is the system service: only offered for the default home.
        if home.is_none() {
            c.fix("Start", "paddock start");
        }
    }
    if !dir.is_dir() {
        let detail = format!("{} does not exist", dir.display());
        c.add("site.folder", cat, "Project folder", Status::Fail, detail);
        c.fix("Remove", &format!("paddock unlink {name}"));
    }
    match paddock_core::repo::load_spec(&dir) {
        Err(e) => c.add("site.config", cat, "paddock.toml", Status::Fail, e),
        Ok(spec) => {
            let req = Request::Service {
                action: "list".into(),
                name: None,
                engine: None,
                version: None,
                port: None,
            };
            if let Ok(Response::ServiceList { services }) = daemon::call(req, home) {
                for wanted in &spec.services {
                    // `paddock.toml` is the repository's text: only a catalog name
                    // may reach the command a "fix" button runs.
                    let Some(def) = paddock_core::catalog::find(wanted) else {
                        let shown: String = wanted
                            .chars()
                            .filter(|c| !c.is_control())
                            .take(40)
                            .collect();
                        let why = "paddock.toml names a service Paddock doesn't know";
                        c.add("site.service.unknown", cat, &shown, Status::Fail, why);
                        continue;
                    };
                    let engine = def.name;
                    let found = services.iter().find(|s| s.engine == engine);
                    if found.is_some_and(|s| s.running || s.external) {
                        continue;
                    }
                    let id = format!("site.service.{engine}");
                    c.add(&id, cat, engine, Status::Fail, "needed and not running");
                    match found {
                        Some(s) => c.fix("Start", &format!("paddock service start {}", s.name)),
                        None => c.fix(
                            "Create",
                            &format!("paddock service create {engine} --engine {engine}"),
                        ),
                    };
                }
            }
        }
    }
    for f in health.iter().flat_map(|h| &h.findings) {
        let status = match f.severity {
            paddock_core::health::Severity::Error => Status::Fail,
            paddock_core::health::Severity::Warning => Status::Warn,
            paddock_core::health::Severity::Info => Status::Info,
        };
        c.add(&f.id, cat, &name, status, f.message.clone());
        if let Some(fx) = &f.fix {
            c.fix("Fix", &fx.display());
        }
    }
    if c.0.is_empty() {
        let ok = "nothing found that would stop it starting";
        c.add("site.ok", cat, &name, Status::Pass, ok);
    }
    let report = Report::new(&format!("paddock doctor {name}"), None, &["Sites"], c.0);
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        report.render();
    }
    Ok(())
}

/// Collect the full report.
pub fn build(home: Option<&str>) -> Report {
    let mut c = Checks::default();

    // The daemon snapshot is the input to several categories, so take it once.
    let sites = match daemon::call(Request::ListSites, home) {
        Ok(Response::Sites {
            sites,
            http_port,
            tld,
        }) => Some((sites, http_port, tld)),
        _ => None,
    };

    // `PADDOCK_DOCTOR_TIMING=1` prints how long each group of checks took.
    let timing = std::env::var_os("PADDOCK_DOCTOR_TIMING").is_some();
    macro_rules! step {
        ($name:expr, $e:expr) => {{
            let t = std::time::Instant::now();
            $e;
            if timing {
                eprintln!("{:>6} ms  {}", t.elapsed().as_millis(), $name);
            }
        }};
    }
    step!("system", check_system(&mut c, home));
    step!(
        "legacy",
        crate::commands::migrate::check_legacy(&mut c, home)
    );
    step!("daemon", check_daemon(&mut c, home, sites.is_some()));
    step!(
        "networking",
        check_networking(&mut c, home, sites.as_ref().map(|(_, p, _)| *p))
    );
    step!("tls", check_tls(&mut c, home));
    step!("php", check_php(&mut c, home));
    step!(
        "sites",
        check_sites(&mut c, home, sites.as_ref().map(|(s, _, _)| s.as_slice()))
    );
    step!("dependencies", check_dependencies(&mut c, home));
    step!("services", check_services(&mut c, home));
    if let Some((sites, _, _)) = sites.as_ref() {
        step!(
            "workflow",
            crate::commands::workflow::doctor_checks(&mut c, home, sites)
        );
    }
    step!("tooling", check_tooling(&mut c));
    step!("podman", crate::commands::podman::doctor_checks(&mut c));

    Report::new("paddock doctor", None, &CATEGORIES, c.0)
}

// ---- Dependencies -----------------------------------------------------------

/// Each site's project-declared dependencies vs the real environment — the same
/// findings as `paddock health`, one check per finding.
fn check_dependencies(c: &mut Checks, home: Option<&str>) {
    use paddock_core::health::Severity;
    let cat = "Dependencies";
    let Ok(sites) = crate::commands::health::collect(home, None) else {
        return;
    };
    let mut clean = 0;
    for s in &sites {
        if s.findings.is_empty() {
            clean += 1;
        }
        for f in &s.findings {
            let status = match f.severity {
                // A project's own problems are warnings here: `doctor`'s `ok`
                // means the paddock install works, which these don't touch.
                Severity::Error | Severity::Warning => Status::Warn,
                Severity::Info => Status::Info,
            };
            c.add(
                &format!("health.{}.{}", s.name, f.id),
                cat,
                &s.name,
                status,
                f.message.clone(),
            );
            if let Some(fx) = &f.fix {
                c.fix("Fix", &fx.display());
            }
        }
    }
    if !sites.is_empty() && clean == sites.len() {
        c.add(
            "health.all",
            cat,
            "Project dependencies",
            Status::Pass,
            format!("{clean} site(s) match what their projects declare"),
        );
    }
}

// ---- System -----------------------------------------------------------------

fn check_system(c: &mut Checks, home: Option<&str>) {
    let cat = "System";

    c.add(
        "system.platform",
        cat,
        "Platform",
        Status::Info,
        format!("{} ({})", std::env::consts::OS, std::env::consts::ARCH),
    );

    c.add(
        "system.cli_version",
        cat,
        "paddock version",
        Status::Info,
        env!("CARGO_PKG_VERSION"),
    );

    // Load average: a saturated CPU starves php-fpm of workers, which reads to
    // the user as "paddock is hanging". Worth calling out explicitly.
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    // Load is transient and has no fix action, so a saturated CPU is a warning,
    // never a failure — otherwise every `cargo build` reports a broken install.
    match load_average() {
        Some(load) => {
            let ratio = load / cores as f64;
            let status = if ratio >= 0.9 {
                Status::Warn
            } else {
                Status::Pass
            };
            let state = if ratio >= 1.5 { "saturated" } else { "busy" };
            let detail = format!("{load:.2} across {cores} cores");
            let detail = if status == Status::Pass {
                detail
            } else {
                format!("{detail} — {state}")
            };
            c.add("system.load", cat, "System load", status, detail);
            if status != Status::Pass {
                c.hint(
                    "The CPU is oversubscribed, so php-fpm can't spawn workers fast enough and \
                     sites may hang. This isn't paddock — reduce background load (idle queue workers, \
                     builds, containers).",
                );
            }
        }
        None => c.add(
            "system.load",
            cat,
            "System load",
            Status::Info,
            format!("{cores} cores"),
        ),
    }

    // Free space where certs, logs, and database volumes live.
    if let Ok(dir) = paddock_core::paths::paddock_dir(home) {
        if let Some(gb) = disk_free_gb(&dir) {
            let status = if gb < 1.0 {
                Status::Fail
            } else if gb < 5.0 {
                Status::Warn
            } else {
                Status::Pass
            };
            c.add(
                "system.disk",
                cat,
                "Disk space",
                status,
                format!("{gb:.1} GB free on {}", dir.display()),
            );
            if status != Status::Pass {
                c.hint("Databases and logs write here; MySQL/Postgres refuse to start when the volume fills.");
            }
        }
    }

    // Config file: a parse error silently strands every site.
    match paddock_core::paths::local_config(home) {
        Ok(path) if !path.exists() => {
            c.add(
                "system.config",
                cat,
                "Config file",
                Status::Info,
                format!("not created yet ({})", path.display()),
            );
        }
        Ok(path) => {
            match paddock_core::config::LocalConfig::load(&path) {
                Ok(cfg) => {
                    c.add(
                        "system.config",
                        cat,
                        "Config file",
                        Status::Pass,
                        format!(
                            "{} — {} link(s), {} parked, {} proxy(s), TLD(s): {}",
                            path.display(),
                            cfg.links.len(),
                            cfg.parked.len(),
                            cfg.proxies.len(),
                            cfg.tlds().join(", ")
                        ),
                    );
                }
                Err(e) => {
                    c.add(
                        "system.config",
                        cat,
                        "Config file",
                        Status::Fail,
                        format!("{} is unreadable: {e}", path.display()),
                    );
                    c.hint("The daemon can't load your sites until this parses. Fix or delete the file.");
                }
            }
        }
        Err(e) => c.add(
            "system.config",
            cat,
            "Config file",
            Status::Fail,
            e.to_string(),
        ),
    }

    // The privileged helper backs setup/trust/resolution.
    match which("paddock-helper").or_else(helper_next_to_exe) {
        Some(p) => c.add("system.helper", cat, "Privileged helper", Status::Pass, p),
        None => {
            c.add(
                "system.helper",
                cat,
                "Privileged helper",
                Status::Warn,
                "paddock-helper not found",
            );
            c.hint("Needed for `paddock setup`, CA trust, and the :80/:443 redirect. Build it (`cargo build`) or install it beside `paddock`.");
        }
    }

    // Log growth is invisible until a disk fills.
    if let Ok(logs) = paddock_core::paths::logs_dir(home) {
        if logs.exists() {
            let mb = dir_size_bytes(&logs) as f64 / 1_048_576.0;
            let status = if mb > 512.0 {
                Status::Warn
            } else {
                Status::Info
            };
            c.add(
                "system.logs",
                cat,
                "Logs",
                status,
                format!("{mb:.0} MB in {}", logs.display()),
            );
            if status == Status::Warn {
                c.hint("Request logs have grown large. Delete old files in the logs directory.");
            }
        }
    }
}

// ---- Daemon -----------------------------------------------------------------

fn check_daemon(c: &mut Checks, home: Option<&str>, reachable: bool) {
    let cat = "Daemon";

    if !reachable {
        c.add(
            "daemon.running",
            cat,
            "Daemon",
            Status::Fail,
            "not running — nothing is serving .test sites",
        );
        c.fix("Start the daemon", "paddock start");
        return;
    }
    c.add("daemon.running", cat, "Daemon", Status::Pass, "running");

    // A stale paddockd against a new paddock is a classic source of "unknown op" errors.
    if let Ok(Response::Version { version }) = daemon::call(Request::Version, home) {
        let cli = env!("CARGO_PKG_VERSION");
        if version == cli {
            c.add(
                "daemon.version",
                cat,
                "Version",
                Status::Pass,
                format!("paddock and paddockd both {version}"),
            );
        } else {
            c.add(
                "daemon.version",
                cat,
                "Version",
                Status::Warn,
                format!("paddock {cli}, paddockd {version}"),
            );
            c.hint("The running daemon is a different build than this CLI. Restart it to pick up the new binary.");
            c.fix("Restart the daemon", "paddock restart");
        }
    }

    if let Ok(Response::Status { status }) = daemon::call(Request::Status, home) {
        c.add(
            "daemon.uptime",
            cat,
            "Uptime",
            Status::Info,
            humanize_secs(status.uptime_secs),
        );
    }

    if let Ok(socket) = paddock_core::paths::daemon_socket(home) {
        c.add(
            "daemon.socket",
            cat,
            "Control socket",
            Status::Info,
            socket.display().to_string(),
        );
    }

    // Autostart: without it, a reboot leaves every site dead.
    match autostart_installed() {
        true => c.add(
            "daemon.autostart",
            cat,
            "Start on login",
            Status::Pass,
            "LaunchAgent installed",
        ),
        false => {
            c.add(
                "daemon.autostart",
                cat,
                "Start on login",
                Status::Warn,
                "not installed",
            );
            c.hint("The daemon won't come back after a reboot until you start it by hand.");
            c.fix("Install autostart", "paddock daemon install");
        }
    }
}

// ---- Networking -------------------------------------------------------------

fn check_networking(c: &mut Checks, home: Option<&str>, http_port: Option<u16>) {
    let cat = "Networking";
    let plat = paddock_core::platform::current();

    let Some(http_port) = http_port else {
        c.add(
            "net.proxy",
            cat,
            "HTTP proxy",
            Status::Fail,
            "not listening (daemon is down)",
        );
        c.fix("Start the daemon", "paddock start");
        return;
    };
    c.add(
        "net.proxy",
        cat,
        "HTTP proxy",
        Status::Pass,
        format!("listening on port {http_port}"),
    );

    // Ports 80/443: another web server here means the browser never reaches paddock.
    if http_port != 80 {
        let foreign = |s: &str| {
            let l = s.to_lowercase();
            l.contains("apache")
                || l.contains("nginx")
                || l.contains("valet")
                || l.contains("caddy")
        };
        match port_server(80) {
            Some(server) if foreign(&server) => {
                c.add(
                    "net.port_80",
                    cat,
                    "Port 80",
                    Status::Fail,
                    format!("held by {server}"),
                );
                c.hint(
                    "The browser hits that server instead of paddock (e.g. Apache's “It works!” page).",
                );
                c.fix("Take over ports 80/443", "paddock takeover");
                if port_server(443).is_some() {
                    c.add(
                        "net.port_443",
                        cat,
                        "Port 443",
                        Status::Warn,
                        format!("also held by {server}"),
                    );
                    c.fix("Take over ports 80/443", "paddock takeover");
                }
            }
            Some(_) => c.add(
                "net.port_80",
                cat,
                "Port 80/443",
                Status::Pass,
                "served by paddock",
            ),
            // On macOS the "Privileged ports" check below owns this story; saying
            // it twice just makes the report look like two problems.
            None if paddock_core::platform::current().low_ports_supported() => {}
            None => {
                c.add(
                    "net.port_80",
                    cat,
                    "Port 80",
                    Status::Warn,
                    "nothing is listening",
                );
                c.hint(format!("Sites work at http://<name>.test:{http_port}, but not on the clean port-less URL.").as_str());
                c.fix("Run privileged setup", "sudo paddock setup");
            }
        }
    }

    // Who owns :80/:443. When the LaunchDaemon is installed, launchd binds them and
    // hands the descriptors to paddockd — so `http_port == 80` is itself the proof it
    // worked, and a daemon on 8080 means the plist is there but didn't take.
    if plat.low_ports_supported() {
        let installed = plat.low_ports_installed();
        let manager = plat.service_manager();
        let (job, stray) = if plat.os() == "macos" {
            ("LaunchDaemon", "LaunchAgent")
        } else {
            ("systemd socket units", "per-user systemd unit")
        };
        match (installed, http_port == 80) {
            (true, true) => {
                c.add(
                    "net.privports",
                    cat,
                    "Privileged ports",
                    Status::Pass,
                    format!(":80/:443 handed over by {manager}"),
                );
            }
            (true, false) => {
                c.add(
                    "net.privports",
                    cat,
                    "Privileged ports",
                    Status::Warn,
                    format!("{job} installed, but paddockd is on :{http_port}"),
                );
                c.hint(format!("The daemon didn't get the {manager} sockets — a stray {stray} copy of paddockd may have started first.").as_str());
                c.fix("Reinstall the port daemon", "sudo paddock setup");
            }
            (false, false) => {
                c.add(
                    "net.privports",
                    cat,
                    "Privileged ports",
                    Status::Warn,
                    "not installed",
                );
                c.hint(format!("Sites work at http://<name>.test:{http_port}, but not on the clean port-less URL.").as_str());
                c.fix("Run privileged setup", "sudo paddock setup");
            }
            (false, true) => {
                c.add(
                    "net.privports",
                    cat,
                    "Privileged ports",
                    Status::Pass,
                    "paddockd is serving :80 directly",
                );
            }
        }

        // An anchor left over from the pf era is dead weight, and misleads anyone
        // debugging why :80 behaves oddly.
        if Path::new("/etc/pf.anchors/dpl").exists() {
            c.add(
                "net.pf_legacy",
                cat,
                "Legacy pf redirect",
                Status::Warn,
                "/etc/pf.anchors/dpl is still present",
            );
            c.hint("paddock no longer uses pf. The anchor does nothing now, but a stale rdr rule can still capture :80.");
            c.fix("Clean it up", "sudo paddock setup");
        }
    }

    // How .test names resolve, and whether that mode's plumbing is actually in place.
    let cfg = paddock_core::paths::local_config(home)
        .ok()
        .and_then(|p| paddock_core::config::LocalConfig::load(&p).ok())
        .unwrap_or_default();
    let tlds = cfg.tlds();

    if cfg.uses_hosts() {
        c.add(
            "net.resolution",
            cat,
            "Resolution mode",
            Status::Info,
            "hosts-file (iCloud Private Relay keeps working)",
        );
        let hosts = std::fs::read_to_string("/etc/hosts").unwrap_or_default();
        if hosts.contains("# >>> paddock managed") || hosts.contains("# >>> dpl managed") {
            c.add(
                "net.hosts",
                cat,
                "/etc/hosts entries",
                Status::Pass,
                "paddock-managed block present",
            );
        } else {
            c.add(
                "net.hosts",
                cat,
                "/etc/hosts entries",
                Status::Warn,
                "no paddock-managed block",
            );
            c.hint("Sites won't resolve until the daemon writes its block. Reload the daemon.");
            c.fix("Reload the daemon", "paddock reload");
        }
        if Path::new("/etc/sudoers.d/paddock").exists() {
            c.add(
                "net.sudoers",
                cat,
                "Sudoers rule",
                Status::Pass,
                "/etc/sudoers.d/paddock installed",
            );
        } else {
            c.add(
                "net.sudoers",
                cat,
                "Sudoers rule",
                Status::Warn,
                "not installed",
            );
            c.hint("Without it the daemon can't keep /etc/hosts in sync as you add sites.");
            c.fix("Re-apply hosts mode", "paddock resolution hosts");
        }
    } else {
        c.add(
            "net.resolution",
            cat,
            "Resolution mode",
            Status::Info,
            "wildcard DNS resolver",
        );
        c.hint("A local DNS resolver disables iCloud Private Relay. Switch to hosts mode to keep it on.");
        for tld in &tlds {
            // .localhost is resolved to loopback by the OS — no /etc/resolver needed.
            if paddock_core::config::is_native_tld(tld) {
                c.add(
                    &format!("net.resolver.{tld}"),
                    cat,
                    &format!("Resolver .{tld}"),
                    Status::Pass,
                    "native — resolves to loopback, no resolver needed",
                );
                continue;
            }
            let Some(path) = plat.resolver_location(tld) else {
                c.add(
                    &format!("net.resolver.{tld}"),
                    cat,
                    &format!("Resolver .{tld}"),
                    Status::Info,
                    format!("not checked on {}", plat.os()),
                );
                continue;
            };
            let path = path.display().to_string();
            if Path::new(&path).exists() {
                c.add(
                    &format!("net.resolver.{tld}"),
                    cat,
                    &format!("Resolver .{tld}"),
                    Status::Pass,
                    path,
                );
            } else {
                c.add(
                    &format!("net.resolver.{tld}"),
                    cat,
                    &format!("Resolver .{tld}"),
                    Status::Fail,
                    format!("{path} missing"),
                );
                c.hint("Nothing routes this TLD to paddock, so the browser can't find your sites.");
                c.fix("Run privileged setup", "sudo paddock setup");
            }
        }
    }

    // Ask paddock's own DNS responder to resolve a name — the end-to-end proof that
    // the resolver, not just its config file, works.
    let probe = format!("paddock-doctor.{}", cfg.primary_tld());
    match dns_probe(paddock_core::platform::DNS_PORT, &probe) {
        Some(ip) if ip == Ipv4Addr::LOCALHOST => c.add(
            "net.dns",
            cat,
            "DNS responder",
            Status::Pass,
            format!(
                "*.{} → 127.0.0.1 (:{})",
                cfg.primary_tld(),
                paddock_core::platform::DNS_PORT
            ),
        ),
        Some(ip) => c.add(
            "net.dns",
            cat,
            "DNS responder",
            Status::Warn,
            format!("answered {ip}, expected 127.0.0.1"),
        ),
        None => {
            c.add(
                "net.dns",
                cat,
                "DNS responder",
                Status::Warn,
                format!("no answer on :{}", paddock_core::platform::DNS_PORT),
            );
            if !cfg.uses_hosts() {
                c.hint("In resolver mode, .test lookups go here — sites won't resolve while it's silent.");
                c.fix("Restart the daemon", "paddock restart");
            }
        }
    }

    // The sinks sites talk to.
    let sink = |c: &mut Checks, id: &str, title: &str, port: u16, what: &str| {
        if tcp_listening(port) {
            c.add(
                id,
                cat,
                title,
                Status::Pass,
                format!("listening on :{port}"),
            );
        } else {
            c.add(
                id,
                cat,
                title,
                Status::Warn,
                format!("not listening on :{port}"),
            );
            c.hint(what);
        }
    };
    sink(
        c,
        "net.mail",
        "Mail sink",
        1025,
        "Mail sent from sites won't be captured. Restart the daemon.",
    );
    sink(
        c,
        "net.dumps",
        "Debug bridge",
        9912,
        "`dump()` output won't reach the Dumps panel. Restart the daemon.",
    );
    // These two are silently skipped by the daemon when another program has the
    // port, and then that program receives the events.
    let daemon = port_owner(9912).map(|(pid, _)| pid);
    for (id, title, port, lost) in [
        ("net.traces", "Trace receiver", 4318, "Traces and errors"),
        ("net.webhooks", "Webhook capture", 9913, "Webhooks"),
    ] {
        match port_owner(port) {
            Some((pid, name)) if daemon.is_some_and(|d| d != pid) => {
                c.add(
                    id,
                    cat,
                    title,
                    Status::Warn,
                    format!(":{port} is held by {name} (pid {pid})"),
                );
                c.hint(&format!(
                    "{lost} are going to that program. Quit it, then restart the daemon."
                ));
            }
            _ => sink(
                c,
                id,
                title,
                port,
                "Nothing receives these. Restart the daemon.",
            ),
        }
    }
}

/// Pid and name of whatever listens on a loopback port (`None` without `lsof`).
fn port_owner(port: u16) -> Option<(u32, String)> {
    let at = format!("-iTCP@127.0.0.1:{port}");
    parse_owner(&cmd("lsof", &["-nP", &at, "-sTCP:LISTEN", "-Fpc"])?)
}

/// `lsof -Fpc`: a `p<pid>` line followed by `c<name>`.
fn parse_owner(out: &str) -> Option<(u32, String)> {
    let pid = out
        .lines()
        .find_map(|l| l.strip_prefix('p'))?
        .parse()
        .ok()?;
    let name = out.lines().find_map(|l| l.strip_prefix('c'))?;
    Some((pid, name.to_string()))
}

// ---- TLS --------------------------------------------------------------------

fn check_tls(c: &mut Checks, home: Option<&str>) {
    let cat = "TLS";
    let Ok(certs) = paddock_core::paths::certs_dir(home) else {
        return;
    };
    let ca = certs.join("ca.pem");

    if !ca.exists() {
        c.add(
            "tls.ca",
            cat,
            "Local CA",
            Status::Fail,
            format!("missing at {}", ca.display()),
        );
        c.hint("The daemon generates it on first start; HTTPS sites can't be issued certificates without it.");
        c.fix("Start the daemon", "paddock start");
        return;
    }
    c.add(
        "tls.ca",
        cat,
        "Local CA",
        Status::Pass,
        ca.display().to_string(),
    );

    let plat = paddock_core::platform::current();
    match plat.ca_trusted(&ca) {
        Some(true) => c.add(
            "tls.trust",
            cat,
            "CA trusted",
            Status::Pass,
            format!("trusted in {}", plat.trust_store()),
        ),
        Some(false) => {
            c.add(
                "tls.trust",
                cat,
                "CA trusted",
                Status::Warn,
                format!("not in {}", plat.trust_store()),
            );
            c.hint("HTTPS sites will show a certificate warning until the CA is trusted.");
            c.fix("Trust the CA", "sudo paddock trust");
        }
        None => c.add(
            "tls.trust",
            cat,
            "CA trusted",
            Status::Info,
            "trust state not checked on this platform",
        ),
    }

    // Issued site certificates, and the soonest one to expire.
    let issued: Vec<_> = std::fs::read_dir(&certs)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "crt" || e == "pem"))
        .filter(|p| p.file_name().is_some_and(|n| n != "ca.pem"))
        .collect();
    c.add(
        "tls.certs",
        cat,
        "Site certificates",
        Status::Info,
        format!("{} issued", issued.len()),
    );

    if let Some((name, days)) = soonest_expiry(&issued) {
        let status = if days < 0 {
            Status::Fail
        } else if days < 14 {
            Status::Warn
        } else {
            Status::Pass
        };
        let detail = if days < 0 {
            format!("{name} expired {} day(s) ago", -days)
        } else {
            format!("{name} expires in {days} day(s)")
        };
        c.add("tls.expiry", cat, "Certificate expiry", status, detail);
        if status != Status::Pass {
            c.hint("Re-secure the site to reissue its certificate.");
        }
    }
}

// ---- PHP --------------------------------------------------------------------

fn check_php(c: &mut Checks, home: Option<&str>) {
    let cat = "PHP";
    let versions = paddock_core::php::detect();

    if versions.is_empty() {
        c.add("php.versions", cat, "PHP", Status::Fail, "no PHP found");
        c.hint("Sites can't be served without a PHP binary.");
        c.fix("Install PHP", "brew install php");
        return;
    }
    let list: Vec<String> = versions.iter().map(|v| v.version.clone()).collect();
    c.add(
        "php.versions",
        cat,
        "Installed versions",
        Status::Pass,
        list.join(", "),
    );

    let cfg = paddock_core::paths::local_config(home)
        .ok()
        .and_then(|p| paddock_core::config::LocalConfig::load(&p).ok())
        .unwrap_or_default();
    match cfg
        .default_php
        .clone()
        .or_else(paddock_core::php::default_version)
    {
        Some(v) => c.add("php.default", cat, "Default version", Status::Pass, v),
        None => c.add(
            "php.default",
            cat,
            "Default version",
            Status::Warn,
            "none set — using whatever `php` is on PATH",
        ),
    }

    // A version that can't load its own extensions starts, but fatals at runtime
    // in ways that look like application bugs.
    // Each probe is a PHP process spawn (~0.3 s). Run them side by side, and
    // warm the `php --ini` cache the legacy-loader check below reads.
    let all_errors: Vec<Vec<String>> = std::thread::scope(|sc| {
        let handles: Vec<_> = versions
            .iter()
            .map(|v| {
                sc.spawn(move || {
                    let _ = paddock_core::xdebug::system_conf_dir(&v.binary);
                    paddock_core::php::startup_load_errors(&v.binary)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_default())
            .collect()
    });
    for (v, errors) in versions.iter().zip(all_errors) {
        if errors.is_empty() {
            continue;
        }
        let libs: Vec<String> = errors
            .iter()
            .map(|p| {
                Path::new(p)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| p.clone())
            })
            .collect();
        c.add(
            &format!("php.load_errors.{}", v.version),
            cat,
            &format!("PHP {} extensions", v.version),
            Status::Warn,
            format!(
                "{} extension(s) fail to load: {}",
                libs.len(),
                libs.join(", ")
            ),
        );
        c.hint(
            "Usually a Homebrew upgrade moved the shared libraries these extensions link against.",
        );
        c.fix(
            "Repair this version",
            &format!("paddock php repair {}", v.version),
        );
    }

    // Old GUI wrote zz-dpl-xdebug.ini into Homebrew's system conf.d. Site
    // debugging is FPM-only now; that leftover neither loads Xdebug for CLI nor
    // reflects the menu-bar toggle.
    let legacy: Vec<String> = versions
        .iter()
        .filter(|v| paddock_core::xdebug::legacy_system_loader_path(&v.binary).is_some())
        .map(|v| v.version.clone())
        .collect();
    if legacy.is_empty() {
        c.add(
            "php.xdebug_system_leftover",
            cat,
            "System Xdebug leftover",
            Status::Pass,
            "no pre-per-site zz-dpl-xdebug.ini in Homebrew conf.d",
        );
    } else {
        c.add(
            "php.xdebug_system_leftover",
            cat,
            "System Xdebug leftover",
            Status::Warn,
            format!(
                "legacy zz-dpl-xdebug.ini still in system conf.d for PHP {}",
                legacy.join(", ")
            ),
        );
        c.hint(
            "Menu-bar debugging loads Xdebug into php-fpm only. The old GUI file in \
             Homebrew's conf.d does not enable CLI Xdebug for Pest/artisan.",
        );
        c.fix(
            "Scrub leftovers",
            &format!("paddock php repair {}", legacy[0]),
        );
    }

    // Pest `--tia` / `--coverage` need a coverage driver on the *CLI* binary.
    // Per-site Xdebug (menu bar) never loads into `php` on PATH by design.
    let default_bin = cfg
        .default_php
        .as_deref()
        .and_then(paddock_core::php::resolve)
        .or_else(|| versions.first().map(|v| v.binary.clone()));
    if let Some(bin) = default_bin {
        let version = paddock_core::php::version_of(&bin).unwrap_or_else(|| "?".into());
        let coverage = cli_coverage_driver(&bin);
        match coverage {
            Some("pcov") => c.add(
                "php.cli_coverage",
                cat,
                "CLI coverage (Pest TIA)",
                Status::Pass,
                format!("pcov loaded on PHP {version}"),
            ),
            Some("xdebug") => {
                c.add(
                    "php.cli_coverage",
                    cat,
                    "CLI coverage (Pest TIA)",
                    Status::Pass,
                    format!("Xdebug loaded on PHP {version} CLI"),
                );
                let hint = format!(
                    "pcov is faster for Pest `--tia` / `--coverage`. Prefer \
                     `paddock php ext-install {version} pcov` and keep Xdebug FPM-only."
                );
                c.hint(&hint);
            }
            _ => {
                c.add(
                    "php.cli_coverage",
                    cat,
                    "CLI coverage (Pest TIA)",
                    Status::Warn,
                    format!("neither pcov nor Xdebug loaded on PHP {version} CLI"),
                );
                c.hint(
                    "Menu-bar Start Debugging only affects php-fpm for that site. Pest \
                     `--parallel --tia` needs pcov (preferred) or Xdebug on the CLI binary.",
                );
                c.fix(
                    "Install pcov for CLI",
                    &format!("paddock php ext-install {version} pcov"),
                );
            }
        }
    }
}

/// Which coverage driver the CLI `php` binary has loaded, if any.
fn cli_coverage_driver(php_bin: &Path) -> Option<&'static str> {
    let out = std::process::Command::new(php_bin)
        .args([
            "-d",
            "display_errors=stderr",
            "-r",
            "echo extension_loaded('pcov') ? 'pcov' : (extension_loaded('xdebug') ? 'xdebug' : '');",
        ])
        .env_remove("PHP_INI_SCAN_DIR")
        .output()
        .ok()?;
    match String::from_utf8_lossy(&out.stdout).trim() {
        "pcov" => Some("pcov"),
        "xdebug" => Some("xdebug"),
        _ => None,
    }
}

// ---- Sites ------------------------------------------------------------------

/// Laravel Reverb sites: can it run, do the `.env` credentials exist, and does
/// the `.env` still point where paddock routes (a later `paddock secure` changes
/// the scheme and port browsers must use).
fn check_reverb(c: &mut Checks, sites: &[SiteInfo]) {
    let cat = "Sites";
    for s in sites.iter().filter(|s| s.reverb.enabled) {
        let id = format!("sites.reverb.{}", s.name);
        let title = format!("Reverb ({})", s.name);
        let project = Path::new(&s.path);
        if let Err(e) = paddock_core::reverb::detect(project, s.site_type.as_deref()) {
            c.add(&id, cat, &title, Status::Fail, e);
            continue;
        }
        let fix = format!("paddock reverb on {}", s.name);
        let get = |k: &str| paddock_core::adapter::dotenv_get(project, k);
        if !paddock_core::reverb::has_credentials(project) {
            c.add(
                &id,
                cat,
                &title,
                Status::Warn,
                ".env is missing REVERB_APP_ID / REVERB_APP_KEY / REVERB_APP_SECRET",
            );
            c.fix("Write Reverb settings", &fix);
            continue;
        }
        let want_scheme = if s.secure { "https" } else { "http" };
        if get("REVERB_HOST").as_deref() != Some(s.host.as_str())
            || get("REVERB_SCHEME").as_deref() != Some(want_scheme)
        {
            c.add(
                &id,
                cat,
                &title,
                Status::Warn,
                format!(
                    ".env REVERB_HOST/REVERB_SCHEME don't match {want_scheme}://{}",
                    s.host
                ),
            );
            c.fix("Rewrite Reverb settings", &fix);
            continue;
        }
        if get("BROADCAST_CONNECTION").as_deref() != Some("reverb") {
            c.add(
                &id,
                cat,
                &title,
                Status::Warn,
                "BROADCAST_CONNECTION is not `reverb` in .env, so events won't reach it",
            );
            c.hint("Set BROADCAST_CONNECTION=reverb (paddock leaves that line to you).");
            continue;
        }
        let state = if s.reverb.running {
            "running"
        } else {
            "starts on the first websocket connection"
        };
        c.add(&id, cat, &title, Status::Pass, state);
    }
}

fn check_sites(c: &mut Checks, home: Option<&str>, sites: Option<&[SiteInfo]>) {
    let cat = "Sites";
    let Some(sites) = sites else {
        c.add(
            "sites.registry",
            cat,
            "Sites",
            Status::Fail,
            "unavailable (daemon is down)",
        );
        return;
    };

    let serving = sites.iter().filter(|s| s.serving).count();
    let secure = sites.iter().filter(|s| s.secure).count();
    c.add(
        "sites.registry",
        cat,
        "Registered",
        Status::Pass,
        format!(
            "{} site(s), {serving} serving, {secure} on HTTPS",
            sites.len()
        ),
    );

    // A link whose folder was moved or deleted 404s with no explanation.
    let missing: Vec<&str> = sites
        .iter()
        .filter(|s| s.source != "proxy" && !s.path.is_empty() && !Path::new(&s.path).is_dir())
        .map(|s| s.name.as_str())
        .collect();
    if missing.is_empty() {
        c.add(
            "sites.paths",
            cat,
            "Project folders",
            Status::Pass,
            "all present",
        );
    } else {
        c.add(
            "sites.paths",
            cat,
            "Project folders",
            Status::Fail,
            format!("missing: {}", missing.join(", ")),
        );
        c.hint("These sites point at folders that no longer exist. Unlink them, or restore the folder.");
        // One command rather than an unlink per site: the fix runner executes a
        // single program with no shell, so a chain of `&&` would never run — and
        // a button that clears one of three names isn't a fix.
        c.fix("Unlink missing sites", "paddock unlink --missing");
    }

    // A missing docroot means the framework's front controller isn't where we look.
    let bad_docroot: Vec<&str> = sites
        .iter()
        .filter(|s| {
            s.source != "proxy"
                && !s.docroot.is_empty()
                && Path::new(&s.path).is_dir()
                && !Path::new(&s.docroot).is_dir()
        })
        .map(|s| s.name.as_str())
        .collect();
    if !bad_docroot.is_empty() {
        c.add(
            "sites.docroots",
            cat,
            "Document roots",
            Status::Warn,
            format!("missing: {}", bad_docroot.join(", ")),
        );
        c.hint(
            "The site serves from a folder that doesn't exist yet (e.g. `public/` before install).",
        );
    }

    // Serving a project on a PHP older than its composer.json demands produces
    // syntax errors that look like corrupt vendor code.
    let cfg = paddock_core::paths::local_config(home)
        .ok()
        .and_then(|p| paddock_core::config::LocalConfig::load(&p).ok())
        .unwrap_or_default();
    let default_php = cfg
        .default_php
        .clone()
        .or_else(paddock_core::php::default_version);
    let mut mismatched = Vec::new();
    for s in sites {
        let (Some(req), Some(effective)) = (
            s.requires_php.as_deref().and_then(parse_version),
            s.php
                .clone()
                .or_else(|| default_php.clone())
                .as_deref()
                .and_then(parse_version),
        ) else {
            continue;
        };
        if effective < req {
            mismatched.push(format!(
                "{} needs {}.{}, runs {}.{}",
                s.name, req.0, req.1, effective.0, effective.1
            ));
        }
    }
    if !mismatched.is_empty() {
        c.add(
            "sites.php_requirement",
            cat,
            "PHP requirements",
            Status::Warn,
            mismatched.join("; "),
        );
        c.hint("Pin a newer PHP for these sites (right-click a site → Switch PHP Version).");
    }

    check_reverb(c, sites);

    // Parked folders that vanished silently drop every site beneath them.
    let gone: Vec<String> = cfg
        .parked
        .iter()
        .filter(|p| !p.is_dir())
        .map(|p| p.display().to_string())
        .collect();
    if !gone.is_empty() {
        c.add(
            "sites.parked",
            cat,
            "Parked folders",
            Status::Warn,
            format!("missing: {}", gone.join(", ")),
        );
        c.hint("Every site under a parked folder disappears with it. Unpark it (`paddock unpark <path>`) or restore the folder.");
    }

    // A proxy whose upstream is down is the other half of "my site is blank".
    for (name, target) in &cfg.proxies {
        let Some((host, port)) = local_target(target) else {
            continue;
        };
        if tcp_listening(port) {
            c.add(
                &format!("sites.proxy.{name}"),
                cat,
                &format!("Proxy {name}"),
                Status::Pass,
                format!("upstream {target} is up"),
            );
        } else {
            c.add(
                &format!("sites.proxy.{name}"),
                cat,
                &format!("Proxy {name}"),
                Status::Warn,
                format!("nothing listening on {host}:{port}"),
            );
            c.hint("Start the dev server this proxy forwards to (e.g. `npm run dev`).");
        }
    }

    for f in worker_findings(sites, unix_now()) {
        c.add(&f.id, cat, &f.title, f.status, f.message);
        c.hint(&f.hint);
        c.fix(&f.fix_label, &f.fix_cmd);
    }
}

struct WorkerFinding {
    id: String,
    title: String,
    status: Status,
    message: String,
    hint: String,
    fix_label: String,
    fix_cmd: String,
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// A scheduler that should tick every minute and hasn't for this long is stuck
/// (the daemon was down, or the machine slept — worth a nudge either way).
const SCHEDULE_STALE_SECS: i64 = 150;

/// Problems with supervised queue workers and schedulers: only sites that opted
/// in are judged, so a fleet that doesn't use them stays quiet.
fn worker_findings(sites: &[SiteInfo], now: i64) -> Vec<WorkerFinding> {
    let mut out = Vec::new();
    for s in sites {
        if let Some(q) = s.queue.as_ref().filter(|q| q.enabled) {
            if q.gave_up {
                out.push(WorkerFinding {
                    id: format!("queue.{}", s.name),
                    title: format!("Queue worker {}", s.name),
                    status: Status::Fail,
                    message: q.detail.clone().unwrap_or_else(|| "gave up after repeated crashes".into()),
                    hint: format!("The worker crashed {} times in a row. Read `paddock queue logs {}`, fix the boot error, then restart it.", q.failures, s.name),
                    fix_label: "Restart the worker".into(),
                    fix_cmd: format!("paddock queue restart {}", s.name),
                });
            } else if !q.running && !q.idle && q.failures >= 2 {
                out.push(WorkerFinding {
                    id: format!("queue.{}", s.name),
                    title: format!("Queue worker {}", s.name),
                    status: Status::Warn,
                    message: format!(
                        "crashing ({} recent exits) — {}",
                        q.failures,
                        q.detail.clone().unwrap_or_default()
                    ),
                    hint: format!("See `paddock queue logs {}`.", s.name),
                    fix_label: "Restart the worker".into(),
                    fix_cmd: format!("paddock queue restart {}", s.name),
                });
            }
        }
        if let Some(sc) = s.schedule.as_ref().filter(|x| x.enabled) {
            if let Some(last) = &sc.last {
                if last.status != "ok" && !sc.running {
                    out.push(WorkerFinding {
                        id: format!("schedule.{}", s.name),
                        title: format!("Scheduler {}", s.name),
                        status: Status::Warn,
                        message: format!(
                            "last schedule:run {} (exit {})",
                            last.status,
                            last.exit
                                .map(|e| e.to_string())
                                .unwrap_or_else(|| "-".into())
                        ),
                        hint: "A scheduled command is failing; the output tail shows which.".into(),
                        fix_label: "Show the last run".into(),
                        fix_cmd: format!("paddock schedule status {}", s.name),
                    });
                } else if !sc.running
                    && now - last.at > SCHEDULE_STALE_SECS + last.duration_ms as i64 / 1000
                {
                    out.push(WorkerFinding {
                        id: format!("schedule.{}", s.name),
                        title: format!("Scheduler {}", s.name),
                        status: Status::Warn,
                        message: format!("hasn't run for {}s (expected every minute)", now - last.at),
                        hint: "The daemon may have been stopped or the machine asleep; it resumes on the next minute.".into(),
                        fix_label: "Run it now".into(),
                        fix_cmd: format!("paddock schedule run-now {}", s.name),
                    });
                }
            }
        }
    }
    out
}

// ---- Services ---------------------------------------------------------------

fn check_services(c: &mut Checks, home: Option<&str>) {
    let cat = "Services";

    if Path::new("/Applications/DBngin.app").exists() {
        c.add(
            "services.dbngin",
            cat,
            "DBngin",
            Status::Info,
            "detected — paddock uses its running engines",
        );
    }

    let req = Request::Service {
        action: "list".into(),
        name: None,
        engine: None,
        version: None,
        port: None,
    };
    let Ok(Response::ServiceList { services }) = daemon::call(req, home) else {
        return;
    };

    if services.is_empty() {
        c.add(
            "services.none",
            cat,
            "Databases & caches",
            Status::Info,
            "no services configured",
        );
        return;
    }
    for s in &services {
        let (status, state) = if s.external {
            (
                Status::Pass,
                "running (external, e.g. DBngin/Postgres.app)".to_string(),
            )
        } else if s.running {
            (Status::Pass, "running (managed by paddock)".to_string())
        } else if s.installed {
            (Status::Warn, "installed, stopped".to_string())
        } else {
            (Status::Warn, "not installed".to_string())
        };
        c.add(
            &format!("services.{}", s.name),
            cat,
            &s.name,
            status,
            format!("{state} on port {}", s.port),
        );
        if !s.running && s.installed && !s.external {
            c.fix("Start it", &format!("paddock service start {}", s.name));
        }
    }
}

// ---- Tooling ----------------------------------------------------------------

fn check_tooling(c: &mut Checks) {
    let cat = "Tooling";
    let optional =
        |c: &mut Checks, id: &str, bin: &str, title: &str, why: &str, install: &str| match which(
            bin,
        ) {
            Some(p) => c.add(id, cat, title, Status::Pass, p),
            None => {
                c.add(id, cat, title, Status::Warn, "not installed");
                c.hint(why);
                c.fix("Install it", install);
            }
        };

    optional(
        c,
        "tool.brew",
        "brew",
        "Homebrew",
        "paddock installs and repairs PHP versions through Homebrew.",
        "",
    );
    optional(
        c,
        "tool.composer",
        "composer",
        "Composer",
        "Needed to set up Laravel Octane for a site.",
        "brew install composer",
    );
    // Two ways to expose a site, and they are alternatives rather than a stack:
    // `paddock share quick` runs a throwaway Cloudflare tunnel in the foreground,
    // `paddock share on` keeps a Jetty tunnel on a reserved name. Neither is
    // required, so a missing one is only worth mentioning against the command
    // that needs it.
    optional(
        c,
        "tool.cloudflared",
        "cloudflared",
        "cloudflared",
        "Needed by `paddock share quick` for a one-off public URL. Not needed for `paddock share`, which uses Jetty.",
        "brew install cloudflared",
    );
    check_cpx(c, cat);
    check_jetty(c, cat);
    check_laravel_cli(c, cat);

    // Valet isn't a dependency — it's a conflict worth naming when present.
    if let Some(p) = which("valet") {
        c.add(
            "tool.valet",
            cat,
            "Laravel Valet",
            Status::Info,
            format!("installed at {p}"),
        );
        c.hint("Valet and paddock both want ports 80/443. `paddock takeover` hands them to paddock; `paddock untakeover` gives them back.");
    }
}

/// The official Laravel CLI (Laravel Go/Rust). Herd and the old Composer
/// installer also provide a `laravel`; paddock runs `~/.laravel/bin/laravel`
/// explicitly, but a shadowed shell is worth a row since `laravel dev` in a
/// terminal would run the wrong one.
fn check_laravel_cli(c: &mut Checks, cat: &str) {
    let Ok(home) = std::env::var("HOME") else {
        return;
    };
    let official = paddock_core::adapter::laravel_cli_path(Path::new(&home));
    if !official.is_file() {
        c.add(
            "tool.laravel",
            cat,
            "Laravel CLI (Go/Rust)",
            Status::Info,
            "not installed (only needed for Laravel Go/Rust sites)",
        );
        c.hint("`paddock laravel install` shows the official installer command and asks before running it.");
        return;
    }
    let first = which("laravel");
    match first {
        Some(p) if Path::new(&p) != official => {
            c.add(
                "tool.laravel",
                cat,
                "Laravel CLI (Go/Rust)",
                Status::Warn,
                format!(
                    "{} is installed, but your shell finds {p} first",
                    official.display()
                ),
            );
            c.hint("Herd or Composer's `laravel` shadows the official one. paddock always uses ~/.laravel/bin; for your terminal, move the installer's PATH line below theirs.");
        }
        _ => c.add(
            "tool.laravel",
            cat,
            "Laravel CLI (Go/Rust)",
            Status::Pass,
            official.display().to_string(),
        ),
    }
}

/// Where cpx is, if it's installed. Searched by path as well as `PATH`, because
/// it installs Composer-globally and the daemon can't see that.
fn cpx_path() -> Option<String> {
    if let Some(p) = which("cpx") {
        return Some(p);
    }
    let home = std::env::var("HOME").ok()?;
    [
        format!("{home}/.composer/vendor/bin/cpx"),
        format!("{home}/.config/composer/vendor/bin/cpx"),
    ]
    .into_iter()
    .find(|p| Path::new(p).is_file())
}

/// cpx — `npx` for Composer packages, used to run PHP tooling without
/// installing it globally.
///
/// Worth its own row because it turns a whole class of problem into a
/// non-problem: with cpx present, a missing PHP tool needs no install step, and
/// there is no global copy to drift out of date behind your back.
fn check_cpx(c: &mut Checks, cat: &str) {
    match cpx_path() {
        Some(p) => c.add("tool.cpx", cat, "cpx", Status::Pass, p),
        None => {
            c.add("tool.cpx", cat, "cpx", Status::Info, "not installed");
            c.hint(
                "cpx runs Composer packages on demand (cpx.dev), so PHP tooling needs no global \
                 install and can't go stale. paddock uses it to run the Jetty CLI when one isn't installed.",
            );
            c.fix("Install it", "composer global require cpx/cpx");
        }
    }
}

/// The Jetty CLI, which the daemon drives for permanent public URLs.
///
/// Reported in more detail than a plain `which`, because two things about a
/// Jetty install fail in ways that don't look like an install problem:
///
/// * **The daemon can't see a Composer-global install.** paddockd runs under
///   launchd's minimal PATH, so a `jetty` that works in your shell can be
///   invisible to the process that actually needs it.
/// * **Several copies drift apart.** A stale build alongside a current one
///   presents as a tunnel that connects and then dies in a loop — here a
///   v0.1.60 crashed resuming a tunnel while a v0.1.61 sat beside it.
fn check_jetty(c: &mut Checks, cat: &str) {
    // The same places the daemon looks, in the same order.
    let home = std::env::var("HOME").unwrap_or_default();
    let candidates: Vec<String> = [
        format!("{home}/.local/bin/jetty"),
        format!("{home}/.composer/vendor/bin/jetty"),
        format!("{home}/.config/composer/vendor/bin/jetty"),
        "/opt/homebrew/bin/jetty".to_string(),
        "/usr/local/bin/jetty".to_string(),
    ]
    .into_iter()
    .filter(|p| Path::new(p).is_file())
    .collect();

    if candidates.is_empty() && which("jetty").is_none() {
        // cpx runs a Composer package on demand, so with it present there is
        // nothing to install — and nothing to drift out of date later, which is
        // the failure mode a global install keeps producing here.
        if cpx_path().is_some() {
            c.add(
                "tool.jetty",
                cat,
                "Jetty CLI",
                Status::Pass,
                "not installed — will run via cpx",
            );
            c.hint("cpx fetches and caches `jetty/client` on demand, so there is no global copy to go stale.");
        } else {
            c.add(
                "tool.jetty",
                cat,
                "Jetty CLI",
                Status::Warn,
                "not installed",
            );
            c.hint("Needed by `paddock share` to give a site a permanent public URL.");
            c.fix("Install it", "composer global require jetty/client");
        }
        return;
    }

    let primary = candidates
        .first()
        .cloned()
        .or_else(|| which("jetty"))
        .unwrap_or_default();
    if candidates.len() > 1 {
        c.add(
            "tool.jetty",
            cat,
            "Jetty CLI",
            Status::Warn,
            format!("{} installs: {}", candidates.len(), candidates.join(", ")),
        );
        c.hint(
            "Several copies can drift to different versions, and a stale one fails in a way that \
             looks like a broken tunnel rather than a broken install. paddock uses the first.",
        );
        c.fix("Clean them up", "jetty doctor");
    } else {
        c.add("tool.jetty", cat, "Jetty CLI", Status::Pass, primary);
    }
}

// ---- Probes -----------------------------------------------------------------

/// Is something accepting TCP connections on this local port?
fn tcp_listening(port: u16) -> bool {
    TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(250),
    )
    .is_ok()
}

/// Ask a DNS server on `port` to resolve `name`, returning the A record it
/// answers with. A hand-rolled query keeps `doctor` dependency-free.
fn dns_probe(port: u16, name: &str) -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind(("127.0.0.1", 0)).ok()?;
    sock.set_read_timeout(Some(Duration::from_millis(500)))
        .ok()?;

    // Header: id, RD flag, one question.
    let mut query: Vec<u8> = vec![0x7a, 0x1c, 0x01, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0];
    for label in name.split('.') {
        query.push(u8::try_from(label.len()).ok()?);
        query.extend_from_slice(label.as_bytes());
    }
    query.push(0);
    query.extend_from_slice(&[0, 1, 0, 1]); // QTYPE=A, QCLASS=IN

    sock.send_to(&query, ("127.0.0.1", port)).ok()?;
    let mut buf = [0u8; 512];
    let (n, _) = sock.recv_from(&mut buf).ok()?;
    let resp = &buf[..n];
    if n < 12 || u16::from_be_bytes([resp[6], resp[7]]) == 0 {
        return None; // no answers
    }

    // Skip the echoed question, then read the first answer's rdata.
    let mut i = 12;
    while i < n && resp[i] != 0 {
        i += 1 + resp[i] as usize;
    }
    i += 1 + 4;
    if i >= n {
        return None;
    }
    if resp[i] & 0xc0 == 0xc0 {
        i += 2; // compressed name pointer
    } else {
        while i < n && resp[i] != 0 {
            i += 1 + resp[i] as usize;
        }
        i += 1;
    }
    if i + 10 > n {
        return None;
    }
    let rtype = u16::from_be_bytes([resp[i], resp[i + 1]]);
    let rdlen = u16::from_be_bytes([resp[i + 8], resp[i + 9]]) as usize;
    i += 10;
    if rtype != 1 || rdlen != 4 || i + 4 > n {
        return None;
    }
    Some(Ipv4Addr::new(
        resp[i],
        resp[i + 1],
        resp[i + 2],
        resp[i + 3],
    ))
}

/// The one-minute load average.
#[cfg(target_os = "linux")]
fn load_average() -> Option<f64> {
    let text = std::fs::read_to_string("/proc/loadavg").ok()?;
    text.split_whitespace().next()?.parse().ok()
}

#[cfg(not(target_os = "linux"))]
fn load_average() -> Option<f64> {
    // `vm.loadavg` prints `{ 1.79 2.02 2.11 }`.
    let out = cmd("sysctl", &["-n", "vm.loadavg"])?;
    out.split_whitespace().nth(1)?.parse().ok()
}

/// Free space (GB) on the volume holding `path`.
fn disk_free_gb(path: &Path) -> Option<f64> {
    let out = cmd("df", &["-k", &path.to_string_lossy()])?;
    let avail_kb: f64 = out
        .lines()
        .nth(1)?
        .split_whitespace()
        .nth(3)?
        .parse()
        .ok()?;
    Some(avail_kb / 1_048_576.0)
}

/// Total bytes under `dir` (one level of recursion is enough for our layouts).
fn dir_size_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_size_bytes(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// The certificate expiring soonest: its file name and days remaining.
fn soonest_expiry(certs: &[std::path::PathBuf]) -> Option<(String, i64)> {
    certs
        .iter()
        .take(50)
        .filter_map(|p| {
            let out = cmd(
                "openssl",
                &["x509", "-in", &p.to_string_lossy(), "-noout", "-enddate"],
            )?;
            let end = out.split('=').nth(1)?.trim().to_string();
            // `date -j -f` (macOS) / `date -d` (GNU) → epoch seconds.
            let epoch = cmd("date", &["-j", "-f", "%b %e %H:%M:%S %Y %Z", &end, "+%s"])
                .or_else(|| cmd("date", &["-d", &end, "+%s"]))?;
            let epoch: i64 = epoch.trim().parse().ok()?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_secs() as i64;
            let name = p.file_name()?.to_string_lossy().into_owned();
            Some((name, (epoch - now) / 86_400))
        })
        .min_by_key(|(_, days)| *days)
}

/// `host:port` when a proxy target points at this machine (the only case we can
/// probe), else `None`.
fn local_target(target: &str) -> Option<(String, u16)> {
    let rest = target.split("://").nth(1).unwrap_or(target);
    let authority = rest.split('/').next()?;
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse().ok()?),
        None => (
            authority.to_string(),
            if target.starts_with("https") { 443 } else { 80 },
        ),
    };
    (host == "localhost" || host == "127.0.0.1").then_some((host, port))
}

/// Is the login autostart service installed?
#[cfg(target_os = "macos")]
fn autostart_installed() -> bool {
    dirs_home()
        .map(|h| {
            h.join("Library/LaunchAgents/dev.paddock.paddockd.agent.plist")
                .exists()
        })
        .unwrap_or(false)
}

#[cfg(not(target_os = "macos"))]
fn autostart_installed() -> bool {
    dirs_home()
        .map(|h| h.join(".config/systemd/user/paddockd.service").exists())
        .unwrap_or(false)
}

fn dirs_home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME").map(std::path::PathBuf::from)
}

/// `paddock-helper` sitting next to the running `paddock`.
fn helper_next_to_exe() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let helper = exe.parent()?.join("paddock-helper");
    helper.is_file().then(|| helper.display().to_string())
}

/// Run a command and return its trimmed stdout, or `None` if it failed.
fn cmd(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// First `major.minor` in a version or constraint string (`"^8.3"` → `(8, 3)`).
fn parse_version(text: &str) -> Option<(u32, u32)> {
    let bytes: Vec<char> = text.chars().collect();
    for (i, ch) in bytes.iter().enumerate() {
        if !ch.is_ascii_digit() {
            continue;
        }
        let rest: String = bytes[i..]
            .iter()
            .take_while(|c| c.is_ascii_digit() || **c == '.')
            .collect();
        let mut parts = rest.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        return Some((major, minor));
    }
    None
}

fn humanize_secs(secs: u64) -> String {
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h {}m", s / 3600, (s % 3600) / 60),
        s => format!("{}d {}h", s / 86_400, (s % 86_400) / 3600),
    }
}

#[cfg(test)]
mod tests {
    fn site_with(
        q: Option<paddock_core::workers::QueueInfo>,
        sc: Option<paddock_core::workers::ScheduleInfo>,
    ) -> SiteInfo {
        let mut v: SiteInfo = serde_json::from_value(serde_json::json!({
            "name": "app", "host": "app.test", "url": "http://app.test", "path": "/p",
            "docroot": "/p", "source": "link"
        }))
        .unwrap();
        v.queue = q;
        v.schedule = sc;
        v
    }

    #[test]
    fn doctor_flags_stuck_workers_and_stale_schedulers() {
        use paddock_core::workers::{QueueInfo, RunRecord, ScheduleInfo};
        let q = QueueInfo {
            site: "app".into(),
            enabled: true,
            gave_up: true,
            failures: 5,
            ..Default::default()
        };
        let f = worker_findings(&[site_with(Some(q), None)], 1000);
        assert_eq!(f.len(), 1);
        assert!(matches!(f[0].status, Status::Fail));
        assert_eq!(f[0].fix_cmd, "paddock queue restart app");

        // Off / healthy / idle workers are quiet.
        let quiet = QueueInfo {
            site: "app".into(),
            enabled: false,
            gave_up: true,
            ..Default::default()
        };
        assert!(worker_findings(&[site_with(Some(quiet), None)], 1000).is_empty());

        let run = |at: i64, status: &str, exit: i32| RunRecord {
            at,
            exit: Some(exit),
            duration_ms: 500,
            status: status.into(),
            tail: vec![],
        };
        let sc = |last| ScheduleInfo {
            site: "app".into(),
            enabled: true,
            last,
            ..Default::default()
        };
        // Fresh + ok: quiet. Never run: quiet.
        assert!(
            worker_findings(&[site_with(None, Some(sc(Some(run(990, "ok", 0)))))], 1000).is_empty()
        );
        assert!(worker_findings(&[site_with(None, Some(sc(None)))], 1000).is_empty());
        // Failed.
        let f = worker_findings(
            &[site_with(None, Some(sc(Some(run(990, "failed", 1)))))],
            1000,
        );
        assert!(f[0].message.contains("failed (exit 1)"));
        // Stale (> ~2 minutes).
        let f = worker_findings(&[site_with(None, Some(sc(Some(run(500, "ok", 0)))))], 1000);
        assert!(f[0].message.contains("hasn't run for 500s"));
    }

    use super::*;

    #[test]
    fn parses_versions_and_constraints() {
        assert_eq!(parse_version("8.3"), Some((8, 3)));
        assert_eq!(parse_version("^8.2"), Some((8, 2)));
        assert_eq!(parse_version(">=7.4.0"), Some((7, 4)));
        assert_eq!(parse_version("8"), Some((8, 0)));
        assert_eq!(parse_version("none"), None);
    }

    #[test]
    fn only_local_proxy_targets_are_probeable() {
        assert_eq!(
            local_target("http://localhost:3000"),
            Some(("localhost".into(), 3000))
        );
        assert_eq!(
            local_target("http://127.0.0.1:8000/app"),
            Some(("127.0.0.1".into(), 8000))
        );
        assert_eq!(local_target("https://example.com"), None);
    }

    #[test]
    fn humanizes_uptime() {
        assert_eq!(humanize_secs(42), "42s");
        assert_eq!(humanize_secs(3 * 3600 + 120), "3h 2m");
        assert_eq!(humanize_secs(50 * 3600), "2d 2h");
    }
}

#[cfg(test)]
mod safe_fix_tests {
    #[test]
    fn only_reload_and_service_start_run_unattended() {
        use super::safe_fix;
        assert!(safe_fix("paddock reload").is_some());
        assert!(safe_fix("paddock service start pg-17").is_some());
        for no in [
            "sudo paddock setup",
            "brew install php",
            "paddock restart",
            "paddock unlink --missing",
            "paddock php repair 8.3",
            "paddock php ext-install 8.3 redis",
            "paddock service purge pg",
            "paddock service start --all",
            "paddock service start pg; rm -rf /",
        ] {
            assert!(safe_fix(no).is_none(), "{no}");
        }
    }

    #[test]
    fn reads_the_owner_of_a_port() {
        assert_eq!(
            super::parse_owner("p43062\ncpaddockd\nf9\n"),
            Some((43062, "paddockd".into()))
        );
        assert_eq!(super::parse_owner(""), None);
    }
}
