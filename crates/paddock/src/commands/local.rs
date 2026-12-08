//! Local `.test` site management: `sites`, `park`, `link`, `secure`, `open`,
//! and friends. These talk to the `paddockd` daemon over the control socket; the
//! daemon owns the registry and the running PHP backends.

use anyhow::{Context, Result};
use paddock_core::ipc::{Request, Response, SiteInfo};

use crate::daemon;

/// Directory argument default: the given path, or the current directory.
fn resolve_path(arg: Option<String>) -> Result<String> {
    match arg {
        Some(p) => Ok(p),
        None => Ok(std::env::current_dir()
            .context("resolving current directory")?
            .to_string_lossy()
            .into_owned()),
    }
}

/// Site-name default: the given name, or the current directory's base name.
pub(crate) fn resolve_name(arg: Option<String>) -> Result<String> {
    match arg {
        Some(n) => Ok(n.to_lowercase()),
        None => std::env::current_dir()
            .context("resolving current directory")?
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| s.to_lowercase())
            .context("could not derive a site name from the current directory"),
    }
}

/// When each site last served a request: the mtime of its access log, which the
/// daemon appends to on every one. Absent for a site that never has.
fn last_used(home: Option<&str>, name: &str) -> Option<u64> {
    let log = paddock_core::paths::logs_dir(home)
        .ok()?
        .join(format!("{name}.log"));
    let at = std::fs::metadata(log).and_then(|m| m.modified()).ok()?;
    Some(at.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs())
}

pub fn sites(home: Option<&str>, json: bool, no_health: bool) -> Result<()> {
    match daemon::call(Request::ListSites, home)? {
        Response::Sites {
            sites,
            http_port,
            tld,
        } => {
            if json {
                // The array shape is unchanged; each site gains `health`
                // (computed here, not in the daemon, so site polls stay cheap)
                // unless `--no-health` asks for the quick list.
                let health = if no_health {
                    Default::default()
                } else {
                    crate::commands::health::summaries(home)
                };
                let profiles = crate::commands::env::site_profiles(home);
                let mut rows = serde_json::to_value(&sites)?;
                for row in rows.as_array_mut().into_iter().flatten() {
                    let name = row["name"].as_str().unwrap_or_default().to_string();
                    if let Some(h) = health.get(&name) {
                        row["health"] = serde_json::to_value(h)?;
                    }
                    row["last_used"] = last_used(home, &name).into();
                    row["env_profile"] = match profiles.get(&name) {
                        Some((p, _)) => p.clone().into(),
                        None => serde_json::Value::Null,
                    };
                    row["env_profile_modified"] =
                        profiles.get(&name).is_some_and(|(_, ok)| !ok).into();
                }
                println!("{}", serde_json::to_string_pretty(&rows)?);
                return Ok(());
            }
            render_sites(&sites, http_port, &tld);
            Ok(())
        }
        other => crate::commands::unexpected(other),
    }
}

pub fn proxy_set(
    home: Option<&str>,
    name: String,
    target: String,
    secure: bool,
    command: Option<String>,
) -> Result<()> {
    // The command runs where the user typed it, not wherever the daemon lives.
    let cwd = command
        .as_ref()
        .and_then(|_| std::env::current_dir().ok())
        .map(|p| p.to_string_lossy().into_owned());
    send_message(
        home,
        Request::Proxy {
            action: "set".into(),
            name,
            target: Some(target),
            secure,
            command,
            cwd,
        },
    )
}

pub fn proxy_remove(home: Option<&str>, name: String) -> Result<()> {
    send_message(
        home,
        Request::Proxy {
            action: "remove".into(),
            name,
            target: None,
            secure: false,
            command: None,
            cwd: None,
        },
    )
}

/// List reverse proxies (the `proxy`-source entries from the site list).
pub fn proxies(home: Option<&str>, json: bool) -> Result<()> {
    match daemon::call(Request::ListSites, home)? {
        Response::Sites { sites, .. } => {
            let proxies: Vec<&SiteInfo> = sites.iter().filter(|s| s.source == "proxy").collect();
            if json {
                let arr: Vec<_> = proxies.iter().map(|s| serde_json::json!({ "host": s.host, "target": s.path, "secure": s.secure, "command": s.command })).collect();
                println!("{}", serde_json::to_string_pretty(&arr)?);
                return Ok(());
            }
            if proxies.is_empty() {
                println!("No proxies. Add one: `paddock proxy blog http://localhost:3000`.");
                return Ok(());
            }
            let w = proxies.iter().map(|s| s.host.len()).max().unwrap_or(4);
            for s in proxies {
                let scheme = if s.secure { "https" } else { "http " };
                let cmd = s
                    .command
                    .as_deref()
                    .map(|c| format!("  [on demand: {c}]"))
                    .unwrap_or_default();
                println!("{scheme} {:<w$}  →  {}{cmd}", s.host, s.path, w = w);
            }
            Ok(())
        }
        other => crate::commands::unexpected(other),
    }
}

pub fn park(home: Option<&str>, path: Option<String>) -> Result<()> {
    send_message(
        home,
        Request::Park {
            path: resolve_path(path)?,
        },
    )
}

pub fn unpark(home: Option<&str>, path: Option<String>) -> Result<()> {
    send_message(
        home,
        Request::Unpark {
            path: resolve_path(path)?,
        },
    )
}

pub fn link(home: Option<&str>, path: Option<String>, name: Option<String>) -> Result<()> {
    send_message(
        home,
        Request::Link {
            name,
            path: resolve_path(path)?,
        },
    )
}

pub fn unlink(home: Option<&str>, name: Option<String>) -> Result<()> {
    send_message(
        home,
        Request::Unlink {
            name: resolve_name(name)?,
        },
    )
}

/// `paddock unlink --missing` — drop every linked site whose folder is gone.
///
/// A link outliving its directory is the worst kind of broken: the site still
/// resolves, still routes, and answers a bare 404 that looks like an app fault
/// rather than a missing project. `paddock doctor` reports these, and this is the
/// button it offers.
///
/// Only *linked* sites, and only ones whose path is genuinely absent — a parked
/// directory that vanished takes its sites with it automatically, and a site on
/// an unmounted volume would be destroyed rather than repaired by unlinking it.
pub fn unlink_missing(home: Option<&str>) -> Result<()> {
    let Response::Sites { sites, .. } = daemon::call(Request::ListSites, home)? else {
        anyhow::bail!("unexpected daemon response");
    };
    let gone: Vec<String> = sites
        .iter()
        .filter(|s| s.source == "linked" && !s.path.is_empty())
        .filter(|s| !std::path::Path::new(&s.path).is_dir())
        .map(|s| s.name.clone())
        .collect();

    if gone.is_empty() {
        println!("No linked sites are missing their folder.");
        return Ok(());
    }

    println!(
        "Unlinking {}: {}",
        plural(gone.len(), "site"),
        gone.join(", ")
    );
    send_message(
        home,
        Request::RemoveSites {
            parked: Vec::new(),
            links: gone,
        },
    )
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("{n} {word}")
    } else {
        format!("{n} {word}s")
    }
}

pub fn relink(home: Option<&str>, name: String, path: Option<String>) -> Result<()> {
    send_message(
        home,
        Request::Relink {
            name: name.to_lowercase(),
            path: resolve_path(path)?,
        },
    )
}

pub fn secure(home: Option<&str>, name: Option<String>, secure: bool) -> Result<()> {
    send_message(
        home,
        Request::Secure {
            name: resolve_name(name)?,
            secure,
        },
    )
}

/// Open a site in the default browser, resolving its URL from the daemon so the
/// port is correct even when the proxy fell back to :8080.
pub fn open(home: Option<&str>, name: Option<String>) -> Result<()> {
    let url = site_url(home, name)?;
    println!("Opening {url}");
    open_in_browser(&url)
}

/// A site's browser URL as the daemon serves it.
pub(crate) fn site_url(home: Option<&str>, name: Option<String>) -> Result<String> {
    let name = resolve_name(name)?;
    let Response::Sites {
        sites, http_port, ..
    } = daemon::call(Request::ListSites, home)?
    else {
        anyhow::bail!("unexpected daemon response");
    };
    let site = sites
        .iter()
        .find(|s| s.name == name)
        .with_context(|| format!("no local site named `{name}` (try `paddock link .`)"))?;
    Ok(browser_url(site, http_port))
}

pub fn php_list_home(home: Option<&str>, json: bool) -> Result<()> {
    let versions = paddock_core::php::detect();
    let default_version = current_default_php(home, &versions);
    let is_default = |v: &str| Some(v) == default_version.as_deref();

    if json {
        let arr: Vec<_> = versions
            .iter()
            .map(|v| {
                serde_json::json!({
                    "version": v.version, "binary": v.binary, "source": v.source,
                    "default": is_default(&v.version),
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&arr)?);
        return Ok(());
    }
    if versions.is_empty() {
        println!("No PHP found. Install one (e.g. `brew install php`).");
        return Ok(());
    }
    println!(
        "{:<8}  {:<10}  {:<8}  BINARY",
        "VERSION", "SOURCE", "DEFAULT"
    );
    for v in &versions {
        println!(
            "{:<8}  {:<10}  {:<8}  {}",
            v.version,
            v.source,
            if is_default(&v.version) { "✓" } else { "" },
            v.binary.display()
        );
    }
    Ok(())
}

/// Identify a foreign web server holding a local port, or `None` if the port is
/// free. For :80 (plaintext) we read the HTTP `Server:` header (e.g. `Apache`,
/// `nginx`); for others we just report that something is listening.
pub(crate) fn port_server(port: u16) -> Option<String> {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(300)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(600)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(600)));

    if port == 80 {
        let _ = stream
            .write_all(b"HEAD / HTTP/1.0\r\nHost: paddock.probe\r\nConnection: close\r\n\r\n");
        let mut buf = [0u8; 1024];
        let n = stream.read(&mut buf).unwrap_or(0);
        let text = String::from_utf8_lossy(&buf[..n]);
        for line in text.lines() {
            if let Some(rest) = line.to_ascii_lowercase().strip_prefix("server:") {
                let name = rest.trim();
                let short = name.split(['/', ' ']).next().unwrap_or(name);
                return Some(if short.is_empty() {
                    "another server".into()
                } else {
                    short.to_string()
                });
            }
        }
        return Some("another web server".into());
    }
    // Something accepted the connection (e.g. nginx/Valet on TLS :443).
    Some("another server".into())
}

/// The default PHP version: config's `default_php`, else the version of the
/// `php` binary on PATH.
pub(crate) fn current_default_php(
    home: Option<&str>,
    versions: &[paddock_core::php::PhpVersion],
) -> Option<String> {
    let path = paddock_core::paths::local_config(home).ok()?;
    if let Ok(cfg) = paddock_core::config::LocalConfig::load(&path) {
        if let Some(v) = cfg.default_php {
            return Some(v);
        }
    }
    let _ = versions;
    paddock_core::php::default_version()
}

/// Pin a PHP version for a site, or the global default with `--default`.
pub fn use_php(
    home: Option<&str>,
    version: String,
    name: Option<String>,
    default: bool,
) -> Result<()> {
    let site = if default {
        None
    } else {
        Some(resolve_name(name)?)
    };
    // Extensions are per PHP version: say so when a per-site override will not
    // carry over to the version being switched to.
    let warn = site
        .as_deref()
        .map(|s| ext_carry_over(home, s, &version))
        .unwrap_or_default();
    send_message(home, Request::UsePhp { version, site })?;
    for w in warn {
        println!("warning: {w}");
    }
    Ok(())
}

/// Per-site extension overrides that PHP `version` cannot honour.
fn ext_carry_over(home: Option<&str>, site: &str, version: &str) -> Vec<String> {
    let Ok(Response::Sites { sites, .. }) = daemon::call(Request::ListSites, home) else {
        return Vec::new();
    };
    let Some(s) = sites.into_iter().find(|s| s.name == site) else {
        return Vec::new();
    };
    let Some(bin) = paddock_core::php::resolve(version) else {
        return Vec::new();
    };
    s.php_ext_on
        .iter()
        .filter(|n| {
            paddock_core::phpext::locate(&paddock_core::phpext::SystemRunner, &bin, version, n)
                .is_none()
        })
        .map(|n| {
            format!(
                "{site} enables {n} for itself, but it is not installed for PHP {version}: \
                 `paddock php ext install {n} --php {version}`"
            )
        })
        .collect()
}

/// List every installable PHP version and its status — backs the GUI version
/// manager. No daemon or network needed; reads Homebrew's on-disk layout.
pub fn php_available(json: bool) -> Result<()> {
    let catalog = paddock_core::php::catalog();
    if json {
        println!("{}", serde_json::to_string_pretty(&catalog)?);
        return Ok(());
    }
    println!("{:<8}  {:<10}  STATUS", "VERSION", "FORMULA");
    for e in &catalog {
        let status = if e.active {
            "active"
        } else if e.broken {
            "broken"
        } else if e.installed {
            "installed"
        } else {
            "not installed"
        };
        println!("{:<8}  {:<10}  {}", e.version, e.formula, status);
    }
    Ok(())
}

/// Normalize `8.3`, `php@8.3`, or `8.3.2` down to a `major.minor` line.
fn normalize_php_version(input: &str) -> Result<String> {
    let s = input
        .trim()
        .trim_start_matches("php@")
        .trim_start_matches("php");
    let parts: Vec<&str> = s.split('.').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        anyhow::bail!("expected a PHP version like 8.3 (got `{input}`)");
    }
    Ok(format!("{}.{}", parts[0], parts[1]))
}

/// Run `brew <args>` inheriting stdio so output streams live to the GUI pipe.
fn brew(args: &[&str]) -> Result<bool> {
    let status = std::process::Command::new("brew")
        .args(args)
        .status()
        .context("running brew")?;
    Ok(status.success())
}

fn ensure_brew() -> Result<()> {
    if which("brew").is_none() {
        anyhow::bail!("Homebrew not found. Install it from https://brew.sh, then re-run.");
    }
    Ok(())
}

/// Install a PHP line via Homebrew. Older lines that aren't in homebrew-core
/// live in the `shivammathur/php` tap, which we tap and retry against on demand.
pub fn php_install(version: &str) -> Result<()> {
    ensure_brew()?;
    let v = normalize_php_version(version)?;
    let formula = format!("php@{v}");
    println!("Installing {formula} via Homebrew — this may take several minutes…\n");
    if !brew(&["install", &formula])? {
        println!("\n{formula} isn't in homebrew-core; tapping shivammathur/php and retrying…\n");
        let _ = brew(&["tap", "shivammathur/php"])?;
        let tapped = format!("shivammathur/php/php@{v}");
        if !brew(&["install", &tapped])? {
            anyhow::bail!("`brew install {formula}` failed.");
        }
    }
    println!("\n✓ PHP {v} installed. Activate it with `paddock use {v} --default`.");
    Ok(())
}

/// Upgrade a PHP line to its newest patch release via Homebrew.
pub fn php_upgrade(version: &str) -> Result<()> {
    ensure_brew()?;
    let v = normalize_php_version(version)?;
    let formula = format!("php@{v}");
    println!("Upgrading {formula} via Homebrew…\n");
    if !brew(&["upgrade", &formula])? {
        anyhow::bail!("`brew upgrade {formula}` failed (it may already be up to date).");
    }
    println!("\n✓ PHP {v} upgraded.");
    Ok(())
}

/// Uninstall a PHP line via Homebrew.
pub fn php_uninstall(version: &str) -> Result<()> {
    ensure_brew()?;
    let v = normalize_php_version(version)?;
    let formula = format!("php@{v}");
    println!("Uninstalling {formula} via Homebrew…\n");
    if !brew(&["uninstall", "--ignore-dependencies", &formula])? {
        anyhow::bail!("`brew uninstall {formula}` failed.");
    }
    println!("\n✓ PHP {v} uninstalled.");
    Ok(())
}

/// Repair a broken PHP install. A structurally-missing keg (no binary) is
/// reinstalled; then any conf.d extension that points at a missing `.so` is
/// commented out so the version starts cleanly.
pub fn php_repair(version: &str) -> Result<()> {
    let v = normalize_php_version(version)?;
    let formula = format!("php@{v}");

    // Structural: no runnable binary at all → reinstall the keg.
    if paddock_core::php::resolve(&v).is_none() {
        ensure_brew()?;
        println!("Reinstalling {formula} — this may take several minutes…\n");
        if !brew(&["reinstall", &formula])? {
            anyhow::bail!("`brew reinstall {formula}` failed.");
        }
    }

    // Extension-level: disable conf.d entries that load a missing library.
    println!("Checking extensions for PHP {v}…");
    let disabled = php_fix_extensions(&v)?;
    if disabled.is_empty() {
        println!("  No broken extensions found.");
    } else {
        println!("  Disabled {} broken extension(s):", disabled.len());
        for d in &disabled {
            println!("    • {d}");
        }
        println!(
            "  Reinstall an extension formula to restore it, e.g. `brew reinstall php@{v}-imap`."
        );
    }

    // Pre-per-site GUI leftover in Homebrew's system conf.d (not paddock's scan dir).
    if let Some(bin) = paddock_core::php::resolve(&v) {
        if paddock_core::xdebug::cleanup_legacy_system_loader(&bin) {
            println!("  Removed legacy system zz-dpl-xdebug.ini (menu-bar debugging is FPM-only).");
        }
    }

    println!("\n✓ PHP {v} repaired.");
    Ok(())
}

/// Comment out any `extension=`/`zend_extension=` directive in a PHP line's
/// conf.d whose target `.so` is missing — the cause of "Unable to load dynamic
/// library" startup warnings. Returns `file → directive` for each one disabled.
fn php_fix_extensions(version: &str) -> Result<Vec<String>> {
    let bin = paddock_core::php::resolve(version)
        .with_context(|| format!("PHP {version} isn't installed"))?;

    // The additional-.ini scan directory. Keep the ini loaded (so the scan path
    // is reported) but route any broken-extension warning to stderr, leaving
    // stdout clean to parse.
    let ini_out = std::process::Command::new(&bin)
        .arg("-d")
        .arg("display_errors=stderr")
        .arg("--ini")
        .output()
        .context("running php --ini")?;
    let ini_text = String::from_utf8_lossy(&ini_out.stdout);
    let Some(scan_dir) = ini_text
        .lines()
        .find(|l| l.contains("Scan for additional"))
        .and_then(|l| l.split_once(": "))
        .map(|(_, p)| p.trim().to_string())
        .filter(|p| !p.is_empty())
    else {
        return Ok(Vec::new());
    };

    // extension_dir (configured), for resolving bare extension names to a `.so`.
    let ext_dir = std::process::Command::new(&bin)
        .arg("-d")
        .arg("display_errors=stderr")
        .arg("-r")
        .arg("echo ini_get('extension_dir');")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());

    let mut disabled = Vec::new();
    let Ok(entries) = std::fs::read_dir(&scan_dir) else {
        return Ok(disabled);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("ini") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let mut changed = false;
        let rebuilt: Vec<String> = content
            .lines()
            .map(|line| {
                let t = line.trim_start();
                if t.starts_with(';') || t.starts_with('#') {
                    return line.to_string();
                }
                let directive = t
                    .strip_prefix("zend_extension=")
                    .or_else(|| t.strip_prefix("extension="));
                let Some(rest) = directive else {
                    return line.to_string();
                };
                let val = rest
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .trim_matches('"');
                if val.is_empty() {
                    return line.to_string();
                }
                let so = if val.contains('/') {
                    std::path::PathBuf::from(val)
                } else {
                    let name = if val.ends_with(".so") {
                        val.to_string()
                    } else {
                        format!("{val}.so")
                    };
                    match &ext_dir {
                        Some(d) => std::path::PathBuf::from(d).join(name),
                        None => std::path::PathBuf::from(name),
                    }
                };
                if so.exists() {
                    return line.to_string();
                }
                changed = true;
                let file = path
                    .file_name()
                    .map(|f| f.to_string_lossy().into_owned())
                    .unwrap_or_default();
                disabled.push(format!("{file} → {val}"));
                format!("; disabled by paddock (missing {}): {line}", so.display())
            })
            .collect();
        if changed {
            let mut out = rebuilt.join("\n");
            if content.ends_with('\n') {
                out.push('\n');
            }
            std::fs::write(&path, out).with_context(|| format!("writing {}", path.display()))?;
        }
    }
    Ok(disabled)
}

/// The conf.d scan directory for a PHP version.
fn php_conf_dir(version: &str) -> Option<std::path::PathBuf> {
    let bin = paddock_core::php::resolve(version)?;
    let out = std::process::Command::new(&bin)
        .arg("-d")
        .arg("display_errors=stderr")
        .arg("--ini")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .find(|l| l.contains("Scan for additional"))
        .and_then(|l| l.split_once(": "))
        .map(|(_, p)| std::path::PathBuf::from(p.trim().trim_matches('"')))
}

/// Extension names already present in a version's conf.d (enabled or disabled).
fn installed_ext_names(version: &str) -> std::collections::BTreeSet<String> {
    let mut set = std::collections::BTreeSet::new();
    let Some(dir) = php_conf_dir(version) else {
        return set;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return set;
    };
    for e in entries.flatten() {
        let f = e.file_name().to_string_lossy().into_owned();
        if !f.starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        let base = f.trim_end_matches(".disabled").trim_end_matches(".ini");
        let name = match base.split_once('-') {
            Some((num, rest)) if num.chars().all(|c| c.is_ascii_digit()) => rest,
            _ => base,
        };
        set.insert(name.to_lowercase());
    }
    set
}

/// Every extension the `shivammathur/extensions` tap offers for a PHP version.
fn brew_ext_catalog(version: &str) -> Vec<String> {
    let Ok(out) = std::process::Command::new("brew")
        .arg("search")
        .arg("shivammathur/extensions/")
        .output()
    else {
        return vec![];
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let suffix = format!("@{version}");
    let mut names: Vec<String> = text
        .lines()
        .filter_map(|l| {
            l.trim()
                .strip_prefix("shivammathur/extensions/")
                .map(str::to_string)
        })
        .filter_map(|s| s.strip_suffix(&suffix).map(str::to_string))
        .collect();
    names.sort();
    names.dedup();
    names
}

/// List extensions installable for a version that aren't already present.
pub fn php_ext_available(version: &str, json: bool) -> Result<()> {
    let v = normalize_php_version(version)?;
    let installed = installed_ext_names(&v);
    let catalog = brew_ext_catalog(&v);
    let available: Vec<&String> = catalog
        .iter()
        .filter(|n| !installed.contains(&n.to_lowercase()))
        .collect();

    if json {
        let arr: Vec<_> = available
            .iter()
            .map(|n| serde_json::json!({ "name": n }))
            .collect();
        println!("{}", serde_json::to_string_pretty(&arr)?);
        return Ok(());
    }
    if catalog.is_empty() {
        println!("No extension catalog found. Tap it with: brew tap shivammathur/extensions");
        return Ok(());
    }
    println!("{} extension(s) installable for PHP {v}:", available.len());
    for n in &available {
        println!("  {n}");
    }
    Ok(())
}

/// Install a PECL/Homebrew extension for a version via the shivammathur tap.
pub fn php_ext_install(version: &str, name: &str) -> Result<()> {
    ensure_brew()?;
    let v = normalize_php_version(version)?;
    // Allow-listed names only (see `paddock php ext`); the formula name differs
    // from the extension name for some (redis is `phpredis`).
    let Some(al) = paddock_core::phpext::allowed(name) else {
        anyhow::bail!("`{name}` is not on Paddock's install list; see `paddock php ext list`.");
    };
    let formula = format!("shivammathur/extensions/{}@{v}", al.formula);
    println!("Installing {formula} via Homebrew — this may take a minute…\n");
    let _ = brew(&["tap", "shivammathur/extensions"])?;
    if !brew(&["install", &formula])? {
        anyhow::bail!("`brew install {formula}` failed.");
    }
    println!("\n✓ {name} installed for PHP {v}. Restart php-fpm (paddock restart) to load it.");
    Ok(())
}

/// Uninstall an extension for a version (brew uninstall the tap formula).
pub fn php_ext_uninstall(version: &str, name: &str) -> Result<()> {
    ensure_brew()?;
    let v = normalize_php_version(version)?;
    // Allow-listed names only (see `paddock php ext`); the formula name differs
    // from the extension name for some (redis is `phpredis`).
    let Some(al) = paddock_core::phpext::allowed(name) else {
        anyhow::bail!("`{name}` is not on Paddock's install list; see `paddock php ext list`.");
    };
    let formula = format!("shivammathur/extensions/{}@{v}", al.formula);
    println!("Uninstalling {formula} via Homebrew…\n");
    if !brew(&["uninstall", "--ignore-dependencies", &formula])? {
        anyhow::bail!("`brew uninstall {formula}` failed.");
    }
    println!("\n✓ {name} uninstalled for PHP {v}.");
    Ok(())
}

/// Fix broken extensions for a PHP line without a full reinstall.
pub fn php_fix(version: &str) -> Result<()> {
    let v = normalize_php_version(version)?;
    let disabled = php_fix_extensions(&v)?;
    if disabled.is_empty() {
        println!("No broken extensions found for PHP {v}.");
    } else {
        println!(
            "Disabled {} broken extension(s) for PHP {v}:",
            disabled.len()
        );
        for d in &disabled {
            println!("  • {d}");
        }
        println!(
            "\nReinstall an extension formula to restore it, e.g. `brew reinstall php@{v}-imap`."
        );
    }
    Ok(())
}

/// Open Web Tinker in the browser with the daemon's access token in the URL
/// fragment (never sent to the server).
pub fn tinker_web(home: Option<&str>) -> Result<()> {
    let file = paddock_core::paths::runtime_dir(home)?.join("tinker-token");
    let token = std::fs::read_to_string(&file).with_context(|| {
        format!(
            "no Web Tinker token at {} — is the daemon running?",
            file.display()
        )
    })?;
    let port = std::env::var("PADDOCK_DUMPS_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(9912u16);
    let url = format!("http://127.0.0.1:{port}/tinker#{}", token.trim());
    std::process::Command::new("open")
        .arg(&url)
        .status()
        .context("opening the browser")?;
    println!("Opened Web Tinker.");
    Ok(())
}

/// Open a Laravel Tinker REPL for a site, on the site's pinned PHP.
///
/// Interactive by design: it inherits this process's stdio and `exec`s into
/// `php artisan tinker`, so running it in a terminal drops you straight into the
/// REPL. The GUI launches it in Terminal.
pub fn tinker(home: Option<&str>, name: Option<String>) -> Result<()> {
    let cfg_path = paddock_core::paths::local_config(home)?;
    let cfg = paddock_core::config::LocalConfig::load(&cfg_path)?;

    // Resolve the project directory and its effective PHP version.
    let (dir, version) = match name {
        Some(name) => {
            let name = name.to_lowercase();
            let site = paddock_core::sites::resolve(&cfg)
                .into_iter()
                .find(|s| s.name == name)
                .with_context(|| format!("no local site named {name}. See `paddock sites`."))?;
            (site.path, site.php)
        }
        None => (
            std::env::current_dir().context("resolving the current directory")?,
            cfg.default_php.clone(),
        ),
    };

    let artisan = dir.join("artisan");
    if !artisan.is_file() {
        anyhow::bail!(
            "no `artisan` in {} — Tinker needs a Laravel project.",
            dir.display()
        );
    }

    let php = version
        .as_deref()
        .and_then(paddock_core::php::resolve)
        .unwrap_or_else(paddock_core::php::default_binary);

    println!("Tinker · {} · {}\n", dir.display(), php.display());
    let status = std::process::Command::new(&php)
        .arg("artisan")
        .arg("tinker")
        .current_dir(&dir)
        .status()
        .with_context(|| format!("running {} artisan tinker", php.display()))?;
    std::process::exit(status.code().unwrap_or(0));
}

/// Show (and optionally follow) a local site's request log.
pub fn logs(home: Option<&str>, name: Option<String>, lines: usize, follow: bool) -> Result<()> {
    let name = resolve_name(name)?;
    let path = paddock_core::paths::logs_dir(home)?.join(format!("{name}.log"));
    if !path.exists() {
        anyhow::bail!("no log for `{name}` yet (is the site being served? run `paddock sites`).");
    }
    crate::commands::tail_log(&path, lines, follow, &format!("{name}.log"))
}

/// Publicly share a local site via a Cloudflare quick tunnel (`cloudflared`).
pub fn share(home: Option<&str>, name: Option<String>) -> Result<()> {
    let name = resolve_name(name)?;
    let Response::Sites {
        sites, http_port, ..
    } = daemon::call(Request::ListSites, home)?
    else {
        anyhow::bail!("unexpected daemon response");
    };
    let site = sites
        .iter()
        .find(|s| s.name == name)
        .with_context(|| format!("no local site named `{name}`"))?;

    if which("cloudflared").is_none() {
        anyhow::bail!(
            "cloudflared is not installed. Install it with `brew install cloudflared`, then retry."
        );
    }
    if !site.serving {
        anyhow::bail!("`{name}` is not being served, so there's nothing to share.");
    }

    println!("Starting a public Cloudflare tunnel for {}.test …", name);
    println!("(Ctrl-C to stop sharing.)\n");
    // cloudflared forwards to our proxy; --http-host-header makes the proxy
    // route the request to the right site.
    let status = std::process::Command::new("cloudflared")
        .arg("tunnel")
        .arg("--url")
        .arg(format!("http://127.0.0.1:{http_port}"))
        .arg("--http-host-header")
        .arg(format!("{name}.{}", "test"))
        .status()
        .context("running cloudflared")?;
    if !status.success() {
        anyhow::bail!("cloudflared exited with an error.");
    }
    Ok(())
}

/// Reload the daemon's config from disk and restart backends.
pub fn restart(home: Option<&str>) -> Result<()> {
    send_message(home, Request::Reload)
}

/// Hard-reset all backends (stop + reap php-fpm/Octane, then rebuild).
pub fn repair_backends(home: Option<&str>) -> Result<()> {
    send_message(home, Request::RepairBackends)
}

/// Show where the tool keeps its files.
pub fn paths(home: Option<&str>) -> Result<()> {
    let p = |label: &str, path: std::path::PathBuf| println!("{label:<14}{}", path.display());
    p("config", paddock_core::paths::local_config(home)?);
    p("dply auth", paddock_core::paths::dply_config(home)?);
    p("socket", paddock_core::paths::daemon_socket(home)?);
    p("certs", paddock_core::paths::certs_dir(home)?);
    p("logs", paddock_core::paths::logs_dir(home)?);
    Ok(())
}

/// List/add/remove the TLDs sites answer on.
pub fn tld(home: Option<&str>, action: String, name: Option<String>, json: bool) -> Result<()> {
    match daemon::call(
        Request::Tld {
            action: action.clone(),
            name,
        },
        home,
    )? {
        Response::Lines { lines } => {
            if json {
                println!("{}", serde_json::to_string_pretty(&lines)?);
            } else {
                for (i, t) in lines.iter().enumerate() {
                    println!(".{t}{}", if i == 0 { "  (primary)" } else { "" });
                }
            }
            Ok(())
        }
        Response::Message { text } => {
            println!("{text}");
            Ok(())
        }
        other => crate::commands::unexpected(other),
    }
}

/// List database/cache services and instances.
pub fn services(home: Option<&str>, json: bool) -> Result<()> {
    let req = Request::Service {
        action: "list".into(),
        name: None,
        engine: None,
        version: None,
        port: None,
    };
    match daemon::call(req, home)? {
        Response::ServiceList { services } => {
            if json {
                let arr: Vec<_> = services.iter().map(|s| serde_json::json!({
                    "name": s.name, "engine": s.engine, "port": s.port, "version": s.version,
                    "installed": s.installed, "running": s.running, "external": s.external,
                    "autostart": s.autostart, "adopted": s.adopted,
                    // Laravel-style .env variables to reach this instance.
                    "env": paddock_core::catalog::find(&s.engine)
                        .map(|d| {
                            let secrets = paddock_core::secrets::of(None, &s.name);
                            let mut env = paddock_core::catalog::env_vars(d, s.port, None);
                            env.values_mut()
                                .for_each(|v| *v = paddock_core::secrets::fill(v, &secrets));
                            env
                        })
                        .unwrap_or_default(),
                })).collect();
                println!("{}", serde_json::to_string_pretty(&arr)?);
                return Ok(());
            }
            if services.is_empty() {
                println!(
                    "No services. Create one: `paddock service create mypg --engine postgres`."
                );
                return Ok(());
            }
            println!(
                "{:<14}  {:<9}  {:<8}  {:<6}  STATE",
                "NAME", "ENGINE", "VERSION", "PORT"
            );
            for s in &services {
                let state = if s.external {
                    "running (external)"
                } else if s.running {
                    "running"
                } else {
                    "stopped"
                };
                println!(
                    "{:<14}  {:<9}  {:<8}  {:<6}  {}",
                    s.name,
                    s.engine,
                    if s.version.is_empty() {
                        "-"
                    } else {
                        &s.version
                    },
                    s.port,
                    state
                );
            }
            Ok(())
        }
        other => crate::commands::unexpected(other),
    }
}

/// Manage services + multi-version instances.
pub fn service(
    home: Option<&str>,
    action: String,
    name: Option<String>,
    engine: Option<String>,
    version: Option<String>,
    port: Option<u16>,
    json: bool,
) -> Result<()> {
    if action == "list" {
        return services(home, json);
    }
    if action == "info" {
        let target = name.clone().context("usage: paddock service info <name>")?;
        return service_info(home, &target);
    }
    if action == "install" {
        let spec = name
            .clone()
            .or(engine.clone())
            .context("usage: paddock service install <engine>[@version], e.g. postgresql@17")?;
        return service_install(&spec);
    }
    let req = Request::Service {
        action: action.clone(),
        name: name.or_else(|| {
            if action == "versions" {
                engine.clone()
            } else {
                None
            }
        }),
        engine,
        version,
        port,
    };
    match daemon::call(req, home)? {
        Response::Versions { versions } => {
            if json {
                let arr: Vec<_> = versions
                    .iter()
                    .map(|v| {
                        serde_json::json!({
                    "engine": v.engine, "version": v.version, "source": v.source })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&arr)?);
                return Ok(());
            }
            if versions.is_empty() {
                println!("No engine versions found (install via DBngin or Homebrew).");
                return Ok(());
            }
            println!("{:<10}  {:<8}  SOURCE", "ENGINE", "VERSION");
            for v in &versions {
                println!("{:<10}  {:<8}  {}", v.engine, v.version, v.source);
            }
            Ok(())
        }
        Response::Message { text } => {
            println!("{text}");
            Ok(())
        }
        Response::Ok => Ok(()),
        other => crate::commands::unexpected(other),
    }
}

/// `paddock services create-db <service> <name>`: create a database on a
/// PostgreSQL/MySQL/MariaDB instance, found by its instance name.
/// `paddock services custom`: the user-defined services, with validation.
pub fn services_custom(home: Option<&str>, json: bool) -> Result<()> {
    use paddock_core::custom;
    let path = paddock_core::paths::local_config(home)?;
    let mut cfg = paddock_core::config::LocalConfig::load(&path)?;
    paddock_core::plugin::Store::new(&paddock_core::paths::paddock_dir(home)?)
        .add_services(&mut cfg.services.custom);
    let list = &cfg.services.custom;
    let errors = custom::validate_all(list);
    if json {
        let arr: Vec<_> = list
            .iter()
            .map(|c| {
                serde_json::json!({
                    "name": c.name, "versions": c.versions, "port": c.port,
                    "start": c.start, "health": c.health.as_deref().unwrap_or("tcp"),
                    "env": c.env_vars(c.port), "errors": c.validate(),
                })
            })
            .collect();
        let out = serde_json::json!({ "custom": arr, "errors": errors, "supervised": false });
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else if list.is_empty() {
        println!(
            "No custom services. Add a [[services.custom]] table to {} (see docs/site-types.md).",
            path.display()
        );
    } else {
        for c in list {
            println!(
                "{:<14} port {:<6} versions {}  health {}",
                c.name,
                c.port,
                c.versions.join(","),
                c.health.as_deref().unwrap_or("tcp")
            );
            println!("  start: {}", c.start.join(" "));
            for (k, v) in c.env_vars(c.port) {
                println!("  {k}={v}");
            }
        }
        println!("note: the daemon does not supervise custom services yet; start them yourself. `paddock wire <site> <name>` writes their env keys.");
    }
    if !errors.is_empty() {
        for e in &errors {
            eprintln!("invalid: {e}");
        }
        anyhow::bail!("{} problem(s) in [[services.custom]]", errors.len());
    }
    Ok(())
}

pub fn services_create_db(home: Option<&str>, service: &str, name: &str) -> Result<()> {
    let req = Request::Service {
        action: "list".into(),
        name: None,
        engine: None,
        version: None,
        port: None,
    };
    let Response::ServiceList { services } = daemon::call(req, home)? else {
        anyhow::bail!("unexpected daemon response");
    };
    let s = services
        .iter()
        .find(|s| s.name == service)
        .with_context(|| format!("no service named `{service}` (see `paddock services`)"))?;
    let def = paddock_core::catalog::find(&s.engine);
    if def.and_then(|d| d.sql).is_none() {
        anyhow::bail!(
            "`{}` is a {} service; create-db works on postgres, mysql and mariadb",
            s.name,
            s.engine
        );
    }
    if !s.running {
        anyhow::bail!(
            "`{service}` is not running - start it with `paddock service start {service}`"
        );
    }
    let req = Request::Db {
        action: "create".into(),
        engine: s.engine.clone(),
        name: Some(name.to_string()),
        port: Some(s.port),
        file: None,
    };
    match daemon::call(req, home)? {
        Response::Message { text } => {
            println!("{text}");
            Ok(())
        }
        other => crate::commands::unexpected(other),
    }
}

/// Install an engine version: Homebrew or a direct download, per the catalog.
/// `spec` is `engine[@version]`. Downloads land in `~/.paddock/engines/<engine>/<version>`
/// so several versions of one engine sit side by side.
fn service_install(spec: &str) -> Result<()> {
    use paddock_core::catalog::{self, ServiceDef, Source};
    let (engine, version) = match spec.split_once('@') {
        Some((e, v)) => (e.to_string(), Some(v.to_string())),
        None => (spec.to_string(), None),
    };
    let names = || {
        catalog::CATALOG
            .iter()
            .map(|d| d.name)
            .collect::<Vec<_>>()
            .join("|")
    };
    let def = catalog::find(&engine)
        .with_context(|| format!("unknown service `{engine}` ({})", names()))?;
    // The version lands in a Homebrew formula name or a download URL: only a version the
    // catalog lists, or a plain dotted one, gets that far.
    if let Some(v) = &version {
        anyhow::ensure!(
            valid_install_version(def, v),
            "unknown version `{v}` for {} (known: {})",
            def.name,
            def.versions.join(", ")
        );
    }
    let has_brew = which("brew").is_some();
    let source = def
        .sources
        .iter()
        .find(|s| match s {
            Source::Brew { .. } | Source::BrewCask { .. } => has_brew,
            Source::Download { .. } | Source::Pinned { .. } => true,
        })
        .context("Homebrew not found. Install it from https://brew.sh, then re-run.")?;

    match *source {
        Source::Brew { formula, tap } => {
            // Versioned formulae default to the newest catalog version.
            let pick = version.as_deref().or(def.versions.first().copied());
            let formula = ServiceDef::brew_formula(formula, pick);
            if let Some(t) = tap {
                println!("Tapping {t}...");
                let _ = std::process::Command::new("brew").args(["tap", t]).status();
            }
            println!("Installing {formula} via Homebrew - this may take a minute...\n");
            let status = std::process::Command::new("brew")
                .arg("install")
                .arg(&formula)
                .status()
                .context("running brew")?;
            if !status.success() {
                anyhow::bail!("`brew install {formula}` failed.");
            }
            println!("\nInstalled {formula}.");
        }
        Source::BrewCask { cask } => {
            println!("Installing {cask} (cask) via Homebrew - this may take a minute...\n");
            let status = std::process::Command::new("brew")
                .args(["install", "--cask", cask])
                .status()
                .context("running brew")?;
            if !status.success() {
                anyhow::bail!("`brew install --cask {cask}` failed.");
            }
            println!("\nInstalled {cask}.");
        }
        Source::Pinned {
            url,
            archive,
            arm,
            x86,
        } => {
            let ver = def.versions[0];
            anyhow::ensure!(
                version.as_deref().is_none_or(|v| v == ver),
                "only {} {ver} can be installed (it is the one Paddock ships a checksum for)",
                def.name
            );
            let (arch, sha) = if cfg!(target_arch = "aarch64") {
                arm
            } else {
                x86
            };
            let url = url.replace("{arch}", arch);
            let dir = paddock_core::paths::engines_dir(None)?
                .join(def.name)
                .join(ver);
            println!("Downloading {} {ver} from {url}...", def.name);
            let fetcher = super::runtime::HttpFetcher::new()?;
            install_pinned(&url, sha, archive, &dir, def.server_bins[0], &fetcher)?;
            println!("\nInstalled {} {ver} to {}.", def.name, dir.display());
            if def.name == "keycloak" {
                println!("  Keycloak needs Java 21: brew install openjdk@21");
            }
        }
        Source::Download {
            url,
            archive,
            arm,
            x86,
        } => {
            let ver = version
                .clone()
                .or(def.versions.first().map(|v| v.to_string()))
                .unwrap_or_else(|| "latest".into());
            let url = ServiceDef::download_url(url, &ver, arm, x86, cfg!(target_arch = "aarch64"));
            let bin_dir = paddock_core::paths::engines_dir(None)?
                .join(def.name)
                .join(&ver)
                .join("bin");
            println!("Downloading {} {ver} from {url}...", def.name);
            download_engine(&url, archive, &bin_dir, def.server_bins[0])?;
            println!("\nInstalled {} {ver} to {}.", def.name, bin_dir.display());
        }
    }
    println!(
        "  Create an instance: paddock service create my{0} --engine {0}",
        def.name
    );
    Ok(())
}

/// A version we are willing to substitute into a formula name or URL: one the catalog lists, or
/// digits and dots only (`17`, `1.15.0`). Never a flag, a path or a second formula.
fn valid_install_version(def: &paddock_core::catalog::ServiceDef, v: &str) -> bool {
    def.versions.contains(&v)
        || (!v.is_empty()
            && v.len() <= 16
            && v.starts_with(|c: char| c.is_ascii_digit())
            && v.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
}

/// Download, check the sha256 and only then unpack into `dir` (the version
/// folder). Nothing appears there unless the whole thing succeeded.
fn install_pinned(
    url: &str,
    sha256: &str,
    archive: paddock_core::catalog::Archive,
    dir: &std::path::Path,
    bin: &str,
    fetcher: &dyn paddock_core::runtimes::Fetcher,
) -> Result<()> {
    use paddock_core::catalog::{pinned_url_ok, Archive};
    anyhow::ensure!(pinned_url_ok(url), "refusing to download {url}");
    if dir.join("bin").join(bin).is_file() {
        println!("Already installed.");
        return Ok(());
    }
    let stage = dir
        .parent()
        .context("no parent folder")?
        .join(format!(".staging-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&stage);
    let out = stage.join("out");
    std::fs::create_dir_all(out.join("bin"))?;
    let run = || -> Result<()> {
        let fetched = stage.join("payload.tar.gz");
        fetcher.file(url, &fetched)?;
        let got = paddock_core::snapshot::sha256_file(&fetched).map_err(anyhow::Error::msg)?;
        anyhow::ensure!(
            got == sha256,
            "checksum mismatch: expected {sha256}, got {got}. Nothing was installed."
        );
        let mut tar = std::process::Command::new("tar");
        tar.arg("-xzf").arg(&fetched).arg("-C");
        match archive {
            Archive::Tree => tar.arg(&out).args(["--strip-components", "1"]),
            Archive::TarGz => tar.arg(out.join("bin")).arg(bin),
            Archive::Raw | Archive::Zip => anyhow::bail!("unsupported pinned archive"),
        };
        anyhow::ensure!(tar.status()?.success(), "could not extract the download");
        anyhow::ensure!(
            out.join("bin").join(bin).is_file(),
            "`{bin}` not found in the download"
        );
        let _ = std::fs::remove_dir_all(dir);
        std::fs::rename(&out, dir)?;
        Ok(())
    };
    let result = run();
    let _ = std::fs::remove_dir_all(&stage);
    result
}

#[cfg(test)]
mod pinned_tests {
    use super::*;
    use paddock_core::catalog::Archive;

    struct Fake(&'static [u8]);
    impl paddock_core::runtimes::Fetcher for Fake {
        fn text(&self, _: &str) -> paddock_core::error::Result<String> {
            unreachable!()
        }
        fn file(&self, _: &str, dest: &std::path::Path) -> paddock_core::error::Result<()> {
            std::fs::write(dest, self.0).unwrap();
            Ok(())
        }
    }

    #[test]
    fn a_wrong_checksum_or_host_installs_nothing() {
        let root = std::env::temp_dir().join(format!("paddock-pinned-{}", std::process::id()));
        let dir = root.join("1");
        std::fs::create_dir_all(&root).unwrap();
        let go = |url: &str| {
            install_pinned(url, "00", Archive::TarGz, &dir, "qdrant", &Fake(b"evil"))
                .unwrap_err()
                .to_string()
        };
        assert!(
            go("https://github.com/qdrant/qdrant/releases/download/v1/q")
                .contains("checksum mismatch")
        );
        assert!(go("https://example.com/q").contains("refusing"));
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// Fetch `url` and leave an executable named `bin` in `bin_dir`, using the
/// system `curl`, `tar` and `unzip` (all present on macOS).
fn download_engine(
    url: &str,
    archive: paddock_core::catalog::Archive,
    bin_dir: &std::path::Path,
    bin: &str,
) -> Result<()> {
    use paddock_core::catalog::Archive;
    use std::process::Command;
    std::fs::create_dir_all(bin_dir).with_context(|| format!("creating {}", bin_dir.display()))?;
    let target = bin_dir.join(bin);
    let tmp = bin_dir.join(".download");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    let fetched = tmp.join("payload");
    let ok = Command::new("curl")
        .args(["-fL", "--progress-bar", "-o"])
        .arg(&fetched)
        .arg(url)
        .status()
        .context("running curl")?
        .success();
    if !ok {
        let _ = std::fs::remove_dir_all(&tmp);
        anyhow::bail!("download failed: {url}");
    }
    match archive {
        Archive::Tree => anyhow::bail!("whole-tree archives must be pinned"),
        Archive::Raw => std::fs::rename(&fetched, &target)?,
        Archive::TarGz | Archive::Zip => {
            let ex = tmp.join("x");
            std::fs::create_dir_all(&ex)?;
            let ok = if matches!(archive, Archive::TarGz) {
                Command::new("tar")
                    .arg("-xzf")
                    .arg(&fetched)
                    .arg("-C")
                    .arg(&ex)
                    .status()
            } else {
                Command::new("unzip")
                    .arg("-q")
                    .arg(&fetched)
                    .arg("-d")
                    .arg(&ex)
                    .status()
            }
            .context("extracting archive")?
            .success();
            if !ok {
                let _ = std::fs::remove_dir_all(&tmp);
                anyhow::bail!("could not extract the download");
            }
            match find_file(&ex, bin, 3) {
                Some(found) => std::fs::rename(found, &target)?,
                None => {
                    let _ = std::fs::remove_dir_all(&tmp);
                    anyhow::bail!("`{bin}` not found in the download");
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(&tmp);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))?;
    }
    // Gatekeeper quarantine would block an unsigned binary spawned by the daemon.
    #[cfg(target_os = "macos")]
    let _ = Command::new("xattr")
        .args(["-d", "com.apple.quarantine"])
        .arg(&target)
        .status();
    Ok(())
}

fn find_file(dir: &std::path::Path, name: &str, depth: u8) -> Option<std::path::PathBuf> {
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.is_file() && p.file_name().is_some_and(|f| f == name) {
            return Some(p);
        }
        if depth > 0 && p.is_dir() {
            if let Some(f) = find_file(&p, name, depth - 1) {
                return Some(f);
            }
        }
    }
    None
}

/// Print connection details for a service/instance (host/port/user + a URL and
/// a client command to copy).
fn service_info(home: Option<&str>, target: &str) -> Result<()> {
    let req = Request::Service {
        action: "list".into(),
        name: None,
        engine: None,
        version: None,
        port: None,
    };
    let Response::ServiceList { services } = daemon::call(req, home)? else {
        anyhow::bail!("unexpected daemon response");
    };
    let s = services
        .iter()
        .find(|s| s.name == target)
        .with_context(|| format!("no service named `{target}`"))?;
    let conn = paddock_core::catalog::find(&s.engine).map(|d| {
        paddock_core::dbtools::connection(d, s.port, None)
            .with_secrets(&paddock_core::secrets::of(None, &s.name))
    });
    let (url, cmd) = conn
        .as_ref()
        .map(|c| (c.url.clone(), c.cli.clone()))
        .unwrap_or_else(|| (format!("127.0.0.1:{}", s.port), String::new()));
    let user = conn
        .as_ref()
        .map(|c| c.username.clone())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| "-".into());
    println!(
        "{}  ({}{})",
        s.name,
        s.engine,
        if s.version.is_empty() {
            String::new()
        } else {
            format!(" {}", s.version)
        }
    );
    println!("  host      127.0.0.1");
    println!("  port      {}", s.port);
    println!("  user      {user}");
    match conn.as_ref().map(|c| c.password.as_str()) {
        Some(p) if !p.is_empty() => println!("  password  {p}"),
        _ => println!("  password  (none)"),
    }
    println!("  url       {url}");
    println!("  connect   {cmd}");
    if let Some(ui) = conn.as_ref().and_then(|c| c.ui.as_deref()) {
        println!("  web ui    {ui}");
    }
    Ok(())
}

/// `paddock up`: apply the project's `paddock.toml`, or capture one with `--save`.
pub fn up(home: Option<&str>, path: Option<String>, save: bool) -> Result<()> {
    let dir = match path {
        Some(p) => std::fs::canonicalize(&p).with_context(|| format!("no such directory: {p}"))?,
        None => std::env::current_dir().context("resolving current directory")?,
    };
    let file = dir.join(paddock_core::spec::FILE_NAME);

    if save {
        let request = Request::ExportSpec {
            path: dir.to_string_lossy().into_owned(),
        };
        return match daemon::call(request, home)? {
            Response::Message { text } => {
                // The daemon doesn't know `[queue]`/`[schedule]` (they tune
                // supervisors, not the site), so carry the file's own through.
                let text = match paddock_core::spec::SiteSpec::from_toml(&text) {
                    Ok(mut spec) => {
                        if let Ok((q, s)) = paddock_core::workers::load_specs(&dir) {
                            spec.queue = q;
                            spec.schedule = s;
                        }
                        // Deploy targets are the project's, not the machine's.
                        if let Ok(d) = paddock_core::deploy::targets::load(&dir) {
                            spec.deploy = (!d.is_empty()).then_some(d);
                        }
                        // So are `[run]` and `[actions]`.
                        if let Ok(own) = paddock_core::repo::load_spec(&dir) {
                            spec.run = own.run;
                            spec.actions = own.actions;
                        }
                        spec.to_toml()
                    }
                    Err(_) => text,
                };
                std::fs::write(&file, &text)
                    .with_context(|| format!("writing {}", file.display()))?;
                if dir.join(paddock_core::spec::LEGACY_FILE_NAME).is_file() {
                    eprintln!(
                        "note: {} still exists next to it; {} takes precedence — delete the old file.",
                        paddock_core::spec::LEGACY_FILE_NAME,
                        paddock_core::spec::FILE_NAME
                    );
                }
                println!(
                    "Wrote {} — commit it; a teammate runs `paddock up` to match.",
                    file.display()
                );
                Ok(())
            }
            other => crate::commands::unexpected(other),
        };
    }

    let (file, legacy) = paddock_core::spec::locate(&dir).with_context(|| {
        format!(
            "no {} in {} — create one with `paddock up --save`",
            paddock_core::spec::FILE_NAME,
            dir.display()
        )
    })?;
    if legacy {
        eprintln!(
            "note: {} is deprecated; rename it to {} (`git mv {} {}`).",
            paddock_core::spec::LEGACY_FILE_NAME,
            paddock_core::spec::FILE_NAME,
            paddock_core::spec::LEGACY_FILE_NAME,
            paddock_core::spec::FILE_NAME
        );
    }
    let text =
        std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
    let mut spec = paddock_core::spec::SiteSpec::from_toml(&text)
        .map_err(|e| anyhow::anyhow!("{}: {e}", file.display()))?;
    // The daemon never needs (or sees) the repository's commands.
    spec.run = None;
    spec.actions.clear();
    let request = Request::ApplySpec {
        path: dir.to_string_lossy().into_owned(),
        spec,
    };
    match daemon::call(request, home)? {
        Response::Message { text } => {
            println!("{text}");
            Ok(())
        }
        other => crate::commands::unexpected(other),
    }
}

/// `paddock db shell [database]`: the engine's own client, on this terminal.
/// The daemon only says which install (it knows the instance's version); the
/// path is checked here and the arguments are ours.
fn db_shell(
    home: Option<&str>,
    engine: String,
    database: Option<String>,
    port: Option<u16>,
) -> Result<()> {
    use paddock_core::dbtools;
    let def = paddock_core::catalog::find(&engine)
        .with_context(|| format!("unknown database engine `{engine}`"))?;
    let port = port.unwrap_or(def.default_port);
    if let Some(d) = &database {
        if d.is_empty() || !d.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            anyhow::bail!("database name must be alphanumeric/underscore: {d}");
        }
    }
    let req = Request::Db {
        action: "client".into(),
        engine,
        name: None,
        port: Some(port),
        file: None,
    };
    let reply = match daemon::call(req, home)? {
        Response::Message { text } => text,
        other => return crate::commands::unexpected(other),
    };
    let program = std::path::PathBuf::from(&reply);
    if !dbtools::trusted_client(&program, def, &paddock_core::paths::engines_dir(home)?) {
        anyhow::bail!(
            "refusing to run `{}`: not a database client from a known install",
            reply.escape_debug()
        );
    }
    let status = std::process::Command::new(&program)
        .args(dbtools::shell_args(def, port, database.as_deref()))
        .status()
        .with_context(|| format!("running {}", program.display()))?;
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

/// Run a `paddock db` operation (optionally against a specific instance port).
/// The branch-aware actions (attach/detach/switch/branches/drop-branch) take a
/// *site* where the classic ones take a database, and speak their own request.
#[allow(clippy::too_many_arguments)]
pub fn db(
    home: Option<&str>,
    action: String,
    engine: String,
    name: Option<String>,
    branch: Option<String>,
    port: Option<u16>,
    file: Option<String>,
    database: Option<String>,
) -> Result<()> {
    const BRANCH_ACTIONS: [&str; 6] = [
        "attach",
        "detach",
        "switch",
        "branches",
        "drop-branch",
        "prune",
    ];
    let request = if BRANCH_ACTIONS.contains(&action.as_str()) {
        let site = name.context(
            "usage: paddock db <attach|detach|switch|branches|drop-branch|prune> <site> [branch]",
        )?;
        Request::BranchDb {
            action: action.clone(),
            site,
            branch,
            database,
            port,
        }
    } else if action == "shell" {
        return db_shell(home, engine, name, port);
    } else {
        Request::Db {
            action: action.clone(),
            engine,
            name,
            port,
            file,
        }
    };
    match daemon::call(request, home)? {
        Response::Lines { lines } => {
            if lines.is_empty() {
                println!("(no databases)");
            } else {
                for l in lines {
                    println!("{l}");
                }
            }
            if action == "list" {
                for l in crate::commands::dbshare::share_footer(home) {
                    println!("{l}");
                }
            }
            Ok(())
        }
        Response::Message { text } => {
            println!("{text}");
            Ok(())
        }
        other => crate::commands::unexpected(other),
    }
}

fn refuse_other_home(home: Option<&str>, what: &str) -> Result<()> {
    if crate::commands::daemon::is_other_home(home) {
        anyhow::bail!(
            "`paddock {what}` changes the system service and can't be limited to a config dir."
        );
    }
    Ok(())
}

/// One-time privileged setup: route `.test`, trust the CA, and (optionally) hand
/// :80/:443 to the daemon so sites are reachable at clean `http://<name>.test`.
pub fn setup(home: Option<&str>, ports: bool, as_user: Option<&str>) -> Result<()> {
    // :80/:443 means installing the one system service.
    if ports {
        refuse_other_home(home, "setup (without --no-ports)")?;
    }

    // Guard before anything resolves a path: `--as-user root` would point the CA,
    // the resolver list and the daemon at /var/root. Every code path here is about
    // configuring a *human's* environment.
    if as_user == Some("root") {
        anyhow::bail!(
            "`--as-user root` is not a thing — pass the login user paddock should serve."
        );
    }

    // Run as root on someone's behalf (the GUI's authorization prompt), `$HOME` is
    // /var/root — so the CA, the TLD list and the control socket would all resolve
    // to the wrong place. Pin every path to the target user's home instead.
    #[cfg(unix)]
    let resolved_home: Option<String> = if home.is_none() {
        as_user.map(home_of).transpose()?
    } else {
        None
    };
    #[cfg(not(unix))]
    let resolved_home: Option<String> = None;
    let home = home.or(resolved_home.as_deref());

    // Pin the move to the *target* user's home (as root, `$HOME` is /var/root).
    crate::commands::migrate::ensure(home);

    let helper = helper_path()?;
    let ca = paddock_core::paths::certs_dir(home)?.join("ca.pem");
    if !ca.exists() {
        anyhow::bail!("CA not found at {}. Start the daemon once (`paddockd`) so it can generate the CA, then re-run.", ca.display());
    }
    let tlds = configured_tlds(home)?;
    println!("This runs the privileged helper via sudo — you may be prompted for your password.\n");

    for tld in &tlds {
        // .localhost resolves to loopback on its own — no resolver, no sudo.
        if paddock_core::config::is_native_tld(tld) {
            println!("  .{tld} resolves to loopback natively — skipping the resolver.");
            continue;
        }
        sudo(&helper, &["install-resolver", tld, &dns_port()])?;
    }
    sudo(&helper, &["trust-ca", &ca.to_string_lossy()])?;
    trust_in_user_stores(home, &ca, true);
    if ports {
        install_privileged_ports(&helper, as_user)?;
        println!(
            "\n✓ Setup complete. {} owns :80/:443 and hands them to paddockd.",
            paddock_core::platform::current().service_manager()
        );
        println!("  Browse to http://<name>.test (and https://<name>.test) — no port needed.");
    } else {
        println!("\n✓ Setup complete (no privileged ports). Sites are at http://<name>.test:8080 and https://<name>.test:8443.");
    }
    Ok(())
}

/// Hand :80/:443 to the daemon.
///
/// On macOS a LaunchDaemon owns the sockets and passes them to `paddockd` running as
/// the user, so the per-user LaunchAgent has to go first — two daemons would race
/// for the same control socket and php-fpm pools.
#[cfg(target_os = "macos")]
fn install_privileged_ports(helper: &std::path::Path, as_user: Option<&str>) -> Result<()> {
    let (user, uid) = target_user(as_user)?;
    let home = home_of(&user)?;
    let paddockd = paddockd_path()?;

    // Order matters. Any daemon already installed goes first: it has KeepAlive, so
    // the moment we stop the agent launchd would start it into the gap — and if an
    // earlier run wrote `UserName=root`, that copy scatters root-owned files through
    // ~/.paddock before we ever get to rewrite the plist.
    let _ = sudo(helper, &["remove-socketd"]);

    // Then the agent. Deleting its plist isn't enough — the running process keeps
    // going until it's booted out of *the user's* GUI domain, and both daemons would
    // otherwise fight over the control socket and the php-fpm pools.
    stop_launch_agent(&user, uid);

    sudo(
        helper,
        &["install-socketd", &user, &home, &paddockd.to_string_lossy()],
    )?;
    Ok(())
}

/// The human this daemon serves, even when `paddock setup` was run under `sudo`.
///
/// `USER`/`HOME` describe root in that case, and baking `UserName=root` into the
/// plist would run paddockd — and every php-fpm pool — as root, salting `~/.paddock` with
/// root-owned files.
#[cfg(unix)]
fn target_user(as_user: Option<&str>) -> Result<(String, u32)> {
    // `--as-user` first: the GUI's authorization prompt runs us as root outright,
    // so neither USER nor SUDO_USER names a human there.
    let user = match as_user {
        Some(u) => u.to_string(),
        None => std::env::var("SUDO_USER")
            .or_else(|_| std::env::var("USER"))
            .context("neither SUDO_USER nor USER is set")?,
    };
    if user == "root" {
        anyhow::bail!(
            "refusing to install the daemon as root. Run `paddock setup` as your own user \
             (it asks for a password when it needs one), or pass `--as-user <name>`."
        );
    }
    let uid = uid_of(&user)
        .or_else(|| std::env::var("SUDO_UID").ok().and_then(|s| s.parse().ok()))
        .context("could not determine the target user's uid")?;
    Ok((user, uid))
}

/// Whether this process is already root (via `sudo`, or the GUI's authorization
/// prompt, which grants root without setting any `SUDO_*` variables).
#[cfg(unix)]
fn running_as_root() -> bool {
    std::process::Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
        .unwrap_or(false)
}

#[cfg(unix)]
fn uid_of(user: &str) -> Option<u32> {
    let out = std::process::Command::new("id")
        .args(["-u", user])
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// The user's real home, not whatever `HOME` says after `sudo`.
#[cfg(target_os = "linux")]
fn home_of(user: &str) -> Result<String> {
    let out = std::process::Command::new("getent")
        .args(["passwd", user])
        .output()
        .context("reading the user's home directory")?;
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .split(':')
        .nth(5)
        .filter(|h| h.starts_with('/'))
        .map(str::to_string)
        .context("could not resolve the user's home directory")
}

/// The user's real home, not whatever `HOME` says after `sudo`.
#[cfg(target_os = "macos")]
fn home_of(user: &str) -> Result<String> {
    let out = std::process::Command::new("dscl")
        .args([".", "-read", &format!("/Users/{user}"), "NFSHomeDirectory"])
        .output()
        .context("reading the user's home directory")?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.split_whitespace()
        .last()
        .filter(|h| h.starts_with('/'))
        .map(str::to_string)
        .context("could not resolve the user's home directory")
}

/// Boot the per-user agent out of its GUI domain, remove its plist, and make sure
/// the process is really gone.
///
/// `bootout` only reaches jobs launchd still knows about. A paddockd started by hand,
/// or one whose plist was already deleted, keeps holding the control socket — and
/// the incoming LaunchDaemon would refuse to start forever. So we finish the job
/// over the control socket, which works no matter how the process was born.
#[cfg(target_os = "macos")]
fn stop_launch_agent(user: &str, uid: u32) {
    // Both the current agent and the pre-rename one (`com.tomshafer.dpld`): either
    // would hold the control socket and the php-fpm pools.
    for label in [
        "dev.paddock.paddockd.agent",
        paddock_core::platform::macos::LEGACY_AGENT_LABEL,
    ] {
        let target = format!("gui/{uid}/{label}");
        // As root we must re-enter the user's domain; as the user, `launchctl` is enough.
        // Ask the kernel rather than inferring from SUDO_USER — the GUI's authorization
        // prompt makes us root without ever setting it.
        let booted_out = if running_as_root() {
            std::process::Command::new("sudo")
                .args(["-u", user, "launchctl", "bootout", &target])
                .status()
        } else {
            std::process::Command::new("launchctl")
                .args(["bootout", &target])
                .status()
        };
        if matches!(booted_out, Ok(s) if s.success()) {
            println!(
                "  Stopped the per-user LaunchAgent {label} — the LaunchDaemon supersedes it."
            );
        }
    }
    if let Some(agent) = launch_agent_path(user) {
        let _ = std::fs::remove_file(&agent);
    }
    if let Ok(home) = home_of(user) {
        let _ = std::fs::remove_file(paddock_core::platform::macos::legacy_agent_plist(
            std::path::Path::new(&home),
        ));
    }
    shutdown_running_daemon(user);
}

/// If a daemon is still answering on the user's control socket, ask it to stop.
#[cfg(unix)]
fn shutdown_running_daemon(user: &str) {
    // Still answering? Ask it to shut down. The socket lives under the *user's*
    // home — as root, `None` here would probe /var/root and find nothing.
    let home = home_of(user).ok();
    if crate::daemon::call(paddock_core::ipc::Request::Ping, home.as_deref()).is_ok() {
        let _ = crate::daemon::call(paddock_core::ipc::Request::Shutdown, home.as_deref());
        println!("  Asked the running paddockd to shut down.");
        std::thread::sleep(std::time::Duration::from_millis(700));
    }
    // A pre-rename `dpld` listens on its own socket name.
    if crate::daemon::shutdown_legacy_daemon(home.as_deref()) {
        println!("  Asked the running (pre-rename) dpld to shut down.");
        std::thread::sleep(std::time::Duration::from_millis(700));
    }
}

/// Hand :80/:443 to the daemon: system socket units bind them as root and pass
/// them to `paddockd.service`, which runs as the user. The per-user systemd unit has
/// to go first — two daemons would race for the control socket and the pools.
#[cfg(target_os = "linux")]
fn install_privileged_ports(helper: &std::path::Path, as_user: Option<&str>) -> Result<()> {
    let (user, uid) = target_user(as_user)?;
    let home = home_of(&user)?;
    let paddockd = paddockd_path()?;

    let _ = sudo(helper, &["remove-socketd"]);
    stop_user_unit(&user, uid);
    sudo(
        helper,
        &["install-socketd", &user, &home, &paddockd.to_string_lossy()],
    )?;
    Ok(())
}

/// Disable the per-user `paddockd.service` and make sure the process is gone.
#[cfg(target_os = "linux")]
fn stop_user_unit(user: &str, uid: u32) {
    let args = [
        "--user",
        "disable",
        "--now",
        "paddockd.service",
        "dpld.service",
    ];
    // As root we must reach the *user's* manager; as the user, `systemctl` is enough.
    let disabled = if running_as_root() {
        std::process::Command::new("sudo")
            .args([
                "-u",
                user,
                "env",
                &format!("XDG_RUNTIME_DIR=/run/user/{uid}"),
                "systemctl",
            ])
            .args(args)
            .status()
    } else {
        std::process::Command::new("systemctl").args(args).status()
    };
    if matches!(disabled, Ok(s) if s.success()) {
        println!("  Stopped the per-user systemd unit — the system service supersedes it.");
    }
    shutdown_running_daemon(user);
}

/// Windows has no privileged ports: paddockd binds :80/:443 itself. What the
/// elevated helper installs is the logon task that keeps it running (and a
/// report of anything else squatting on the ports).
#[cfg(windows)]
fn install_privileged_ports(helper: &std::path::Path, as_user: Option<&str>) -> Result<()> {
    let user = as_user
        .map(str::to_string)
        .or_else(|| std::env::var("USERNAME").ok())
        .unwrap_or_default();
    let home = paddock_core::paths::home(None)?
        .to_string_lossy()
        .into_owned();
    let paddockd = paddockd_path()?;
    sudo(
        helper,
        &["install-socketd", &user, &home, &paddockd.to_string_lossy()],
    )
}

/// No :80/:443 mechanism on this OS — surface the platform's own error.
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn install_privileged_ports(_helper: &std::path::Path, _as_user: Option<&str>) -> Result<()> {
    paddock_core::platform::current().low_ports_install("", "", "")?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn launch_agent_path(user: &str) -> Option<std::path::PathBuf> {
    home_of(user)
        .ok()
        .map(std::path::PathBuf::from)
        .map(|h| h.join("Library/LaunchAgents/dev.paddock.paddockd.agent.plist"))
}

/// The `paddockd` sitting next to this `paddock`, which is what the LaunchDaemon runs.
#[cfg(any(unix, windows))]
fn paddockd_path() -> Result<std::path::PathBuf> {
    let exe = std::env::current_exe().context("locating the paddock binary")?;
    let paddockd = exe.with_file_name(format!("paddockd{}", std::env::consts::EXE_SUFFIX));
    if !paddockd.is_file() {
        anyhow::bail!(
            "paddockd not found next to paddock at {}",
            paddockd.display()
        );
    }
    paddockd
        .canonicalize()
        .context("resolving the paddockd path")
}

/// Take over local `.test` serving from Valet/Apache: stop them so paddock can own
/// ports 80/443, install paddock's resolver + trusted HTTPS + port redirect, and
/// restart the daemon. Interactive (uses sudo) — run in a Terminal.
pub fn takeover(home: Option<&str>) -> Result<()> {
    refuse_other_home(home, "takeover")?;
    use std::process::Command as Cmd;
    let step = |desc: &str, cmd: &str, args: &[&str]| {
        println!("• {desc}");
        let _ = Cmd::new(cmd).args(args).status();
    };

    println!("Take over ports 80/443 from Valet/Apache\n");
    println!("Valet's nginx and Apache are holding :80/:443, so the browser hits them");
    println!("instead of paddock. This stops and DISABLES them so paddock serves your sites.");
    println!("You'll be prompted for your password (sudo).\n");

    // 1) Valet's own stop (handles its nginx/dnsmasq/php-fpm cleanly).
    if which("valet").is_some() {
        step("Stopping Valet…", "valet", &["stop"]);
    }

    // 2) Disable the root-level brew services the Valet/Apache stack uses so
    //    they don't respawn on boot (this is what `valet stop` alone misses).
    if which("brew").is_some() {
        for svc in ["nginx", "httpd", "dnsmasq"] {
            step(
                &format!("Disabling brew service {svc}…"),
                "sudo",
                &["brew", "services", "stop", svc],
            );
        }
    }

    // 3) macOS built-in Apache (the "It works!" server), stopped + kept down.
    step("Stopping Apache…", "sudo", &["apachectl", "stop"]);
    step(
        "Disabling Apache autostart…",
        "sudo",
        &[
            "launchctl",
            "unload",
            "-w",
            "/System/Library/LaunchDaemons/org.apache.httpd.plist",
        ],
    );

    // 4) Force-kill any stragglers still bound to the ports.
    step(
        "Clearing leftover nginx…",
        "sudo",
        &["pkill", "-x", "nginx"],
    );
    step(
        "Clearing leftover httpd…",
        "sudo",
        &["pkill", "-x", "httpd"],
    );

    // 5) Install paddock's resolver, trust the CA, redirect :80/:443.
    println!("\n• Configuring paddock (resolver, trusted HTTPS, :80/:443 redirect)…");
    setup(home, true, None)?;

    // 6) Restart the daemon so it rebinds cleanly.
    println!("\n• Restarting the paddock daemon…");
    let _ = crate::commands::daemon::manage(home, "restart".to_string());

    // 7) Verify the ports are actually free now.
    std::thread::sleep(std::time::Duration::from_millis(800));
    println!();
    let foreign = |s: &str| {
        let l = s.to_lowercase();
        l.contains("nginx") || l.contains("apache") || l.contains("valet")
    };
    match port_server(80) {
        Some(s) if foreign(&s) => {
            println!("⚠ Port 80 is STILL held by {s}.");
            println!("  Something is respawning it. Find it with:");
            println!("      sudo lsof -nP -iTCP:80 -sTCP:LISTEN");
            println!("  then stop that service (e.g. `sudo brew services stop <name>`).");
        }
        _ => {
            println!("✓ Ports are clear — paddock now serves http://<name>.test (and https://).");
            println!("  Reload a site in your browser.");
        }
    }
    Ok(())
}

/// Set a linked site's runtime (assumes the server is already installed).
pub fn set_runtime(home: Option<&str>, site: String, runtime: String) -> Result<()> {
    send_message(home, Request::SetRuntime { site, runtime })
}

/// Install Laravel Octane in a site's project and switch it to that server.
/// Runs `composer require laravel/octane` + `php artisan octane:install` in the
/// project (this modifies the app), installing Swoole/FrankenPHP/RoadRunner as
/// needed, then flips the site's runtime.
pub fn octane_setup(home: Option<&str>, site: &str, server: &str) -> Result<()> {
    use std::process::Command as Cmd;
    let server = server.to_lowercase();
    if !["swoole", "roadrunner", "frankenphp"].contains(&server.as_str()) {
        anyhow::bail!("unknown server `{server}` (swoole | roadrunner | frankenphp)");
    }

    // Locate the site's project + PHP version from the config.
    let cfg_path = paddock_core::paths::local_config(home)?;
    let cfg = paddock_core::config::LocalConfig::load(&cfg_path)?;
    let link = cfg.links.get(&site.to_lowercase()).with_context(|| {
        format!("no linked site named `{site}` (Octane applies to linked Laravel apps)")
    })?;
    let project = link.path.clone();
    if !project.join("artisan").is_file() {
        anyhow::bail!(
            "`{site}` isn't a Laravel app (no artisan at {}).",
            project.display()
        );
    }
    let version = link
        .php
        .clone()
        .or(cfg.default_php.clone())
        .or_else(paddock_core::php::default_version);
    let php = link
        .php
        .as_deref()
        .and_then(paddock_core::php::resolve)
        .unwrap_or_else(paddock_core::php::default_binary);

    println!(
        "Setting up Laravel Octane ({server}) for `{site}` in {}…\n",
        project.display()
    );

    // Swoole needs its PHP extension; FrankenPHP/RoadRunner binaries are
    // fetched by octane:install.
    if server == "swoole" {
        if let Some(v) = &version {
            println!("• Installing the swoole extension for PHP {v}…");
            let _ = php_ext_install(v, "swoole");
        }
    }

    // composer require laravel/octane (in the project).
    println!("\n• composer require laravel/octane …");
    if which("composer").is_none() {
        anyhow::bail!("Composer not found — install it (brew install composer) and re-run.");
    }
    let ok = Cmd::new("composer")
        .arg("require")
        .arg("laravel/octane")
        .arg("--no-interaction")
        .current_dir(&project)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        anyhow::bail!("`composer require laravel/octane` failed.");
    }

    // php artisan octane:install --server=<server>.
    println!("\n• php artisan octane:install --server={server} …");
    let ok = Cmd::new(&php)
        .arg("artisan")
        .arg("octane:install")
        .arg(format!("--server={server}"))
        .arg("--no-interaction")
        .current_dir(&project)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        anyhow::bail!("`artisan octane:install` failed.");
    }

    // Flip the runtime (daemon starts the server + proxies to it).
    println!("\n• Switching `{site}` to octane-{server}…");
    send_message(
        home,
        Request::SetRuntime {
            site: site.to_string(),
            runtime: format!("octane-{server}"),
        },
    )?;
    println!("\n✓ `{site}` now runs on Laravel Octane ({server}). Reload it in your browser.");
    Ok(())
}

/// Switch how `.test` resolves: `hosts` (per-site /etc/hosts entries — keeps
/// iCloud Private Relay working) or `resolver` (wildcard DNS). Installs/removes
/// the NOPASSWD sudoers rule that lets the daemon keep /etc/hosts in sync.
pub fn resolution(home: Option<&str>, mode: Option<String>) -> Result<()> {
    let mode = mode.unwrap_or_else(|| "status".into());
    let helper = helper_path()?;
    let helper_str = helper.to_string_lossy().into_owned();
    let user = std::env::var("USER").unwrap_or_default();
    let tlds = configured_tlds(home)?;

    match mode.as_str() {
        "hosts" => {
            println!("Switching .test resolution to /etc/hosts (keeps iCloud Private Relay on).");
            println!(
                "Installs a sudoers rule so paddock can update /etc/hosts without a password.\n"
            );
            // Let the daemon update /etc/hosts silently from now on.
            sudo(&helper, &["install-sudoers", &user, &helper_str])?;
            // Drop the DNS resolver files (the Private Relay trigger).
            for tld in &tlds {
                let _ = sudo(&helper, &["remove-resolver", tld]);
            }
            // Daemon writes the current sites into /etc/hosts.
            match daemon::call(
                Request::SetResolution {
                    mode: "hosts".into(),
                },
                home,
            )? {
                Response::Message { text } => println!("\n✓ {text}"),
                other => return crate::commands::unexpected(other),
            }
            println!("  Private Relay should re-enable within a minute.");
        }
        "resolver" => {
            // Clear /etc/hosts first (while the sudoers rule still permits it).
            let _ = daemon::call(
                Request::SetResolution {
                    mode: "resolver".into(),
                },
                home,
            )?;
            let _ = sudo(&helper, &["remove-sudoers"]);
            for tld in &tlds {
                if paddock_core::config::is_native_tld(tld) {
                    continue;
                }
                sudo(&helper, &["install-resolver", tld, &dns_port()])?;
            }
            println!("✓ Back to wildcard DNS resolution for .test.");
        }
        _ => {
            let current = current_resolution(home);
            println!("Resolution mode: {current}");
            println!(
                "  paddock resolution hosts     — per-site /etc/hosts (Private Relay stays on)"
            );
            println!("  paddock resolution resolver  — wildcard DNS (default)");
        }
    }
    Ok(())
}

/// Read the configured resolution mode from the local config.
fn current_resolution(home: Option<&str>) -> String {
    paddock_core::paths::local_config(home)
        .ok()
        .and_then(|p| paddock_core::config::LocalConfig::load(&p).ok())
        .and_then(|c| c.resolution)
        .unwrap_or_else(|| "resolver".into())
}

/// Reverse [`takeover`]: give ports 80/443 back to Valet. Removes paddock's port
/// redirect + resolver, re-enables Valet's nginx/dnsmasq daemons, and starts
/// Valet. paddock keeps working on :8080/:8443. Interactive (sudo).
pub fn untakeover(home: Option<&str>) -> Result<()> {
    refuse_other_home(home, "untakeover")?;
    use std::process::Command as Cmd;
    let step = |desc: &str, cmd: &str, args: &[&str]| {
        println!("• {desc}");
        let _ = Cmd::new(cmd).args(args).status();
    };

    println!("Restore Valet — hand ports 80/443 back\n");
    println!("Removes paddock's port redirect and re-enables Valet's nginx/dnsmasq.");
    println!("paddock stays available on :8080/:8443. You'll be prompted for your password.\n");

    // 1) Remove paddock's :80/:443 redirect + resolver + CA trust.
    println!("• Removing paddock's port redirect and resolver…");
    let _ = unsetup(home);

    // 2) Re-enable Valet's root daemons.
    if which("brew").is_some() {
        for svc in ["nginx", "dnsmasq"] {
            step(
                &format!("Re-enabling brew service {svc}…"),
                "sudo",
                &["brew", "services", "start", svc],
            );
        }
    }

    // 3) Let Valet reconfigure itself (resolver, nginx config, php).
    if which("valet").is_some() {
        step("Starting Valet…", "valet", &["start"]);
    }

    println!(
        "\n✓ Valet restored. paddock sites remain at http://<name>.test:8080 (and :8443 for HTTPS)."
    );
    Ok(())
}

/// Undo `paddock setup`.
pub fn unsetup(home: Option<&str>) -> Result<()> {
    refuse_other_home(home, "unsetup")?;
    // The CA to untrust lives in the new data dir; make sure an un-migrated
    // install is moved first so it is found. (`remove-portmap` below removes
    // both the new and the pre-rename LaunchDaemon / systemd units.)
    crate::commands::migrate::ensure(home);
    let helper = helper_path()?;
    let ca = paddock_core::paths::certs_dir(home)?.join("ca.pem");
    sudo(&helper, &["remove-portmap"])?;
    for tld in configured_tlds(home)? {
        sudo(&helper, &["remove-resolver", &tld])?;
    }
    if ca.exists() {
        sudo(&helper, &["untrust-ca", &ca.to_string_lossy()])?;
        trust_in_user_stores(home, &ca, false);
    }
    println!("\n✓ Reverted setup.");
    Ok(())
}

/// The configured TLDs, read straight from the local config file.
fn configured_tlds(home: Option<&str>) -> Result<Vec<String>> {
    let path = paddock_core::paths::local_config(home)?;
    Ok(paddock_core::config::LocalConfig::load(&path)?.tlds())
}

/// Trust (or untrust) the local CA in the system keychain.
pub fn trust(home: Option<&str>, add: bool) -> Result<()> {
    let helper = helper_path()?;
    let ca = paddock_core::paths::certs_dir(home)?.join("ca.pem");
    if !ca.exists() {
        anyhow::bail!(
            "CA not found at {}. Start the daemon once (`paddockd`) to generate it.",
            ca.display()
        );
    }
    let op = if add { "trust-ca" } else { "untrust-ca" };
    sudo(&helper, &[op, &ca.to_string_lossy()])?;
    trust_in_user_stores(home, &ca, add);
    Ok(())
}

/// Trust stores that belong to the user rather than the system — the browsers'
/// NSS databases on Linux. These must be written as the user (root-owned files
/// in `~/.pki` break Chrome), so when we're already root we only say so.
fn trust_in_user_stores(home: Option<&str>, ca: &std::path::Path, add: bool) {
    let plat = paddock_core::platform::current();
    #[cfg(unix)]
    if running_as_root() {
        if plat.os() == "linux" {
            println!(
                "  Run `paddock trust` as your own user to also trust the CA in Chrome and Firefox."
            );
        }
        return;
    }
    let Ok(home) = paddock_core::paths::home(home) else {
        return;
    };
    let result = if add {
        plat.ca_trust_install_user(ca, &home)
    } else {
        plat.ca_trust_remove_user(ca, &home)
    };
    match result {
        Ok(msg) if !msg.is_empty() => println!("  {msg}"),
        Ok(_) => {}
        Err(e) => println!("  ! browser trust stores: {e}"),
    }
}

/// The DNS port handed to the resolver installer (53 on Windows, whose NRPT
/// cannot name a port; 5333 elsewhere).
fn dns_port() -> String {
    paddock_core::platform::DNS_PORT.to_string()
}

/// Run the helper elevated. Windows has no `sudo`: when this process is already
/// elevated the helper runs inline, otherwise it is relaunched through
/// `Start-Process -Verb RunAs` (a UAC prompt) and its exit code is awaited.
/// The elevated window is separate, so its output is not shown here.
#[cfg(windows)]
fn sudo(helper: &std::path::Path, args: &[&str]) -> Result<()> {
    let step = args.first().copied().unwrap_or("?");
    let ok = if paddock_core::platform::windows::is_elevated() {
        std::process::Command::new(helper)
            .args(args)
            .status()
            .context("running paddock-helper")?
            .success()
    } else {
        let quote = |s: &str| format!("'{}'", s.replace('\'', "''"));
        let arg_list = args
            .iter()
            .map(|a| format!("\"{}\"", a.replace('"', "")))
            .collect::<Vec<_>>()
            .join(" ");
        let script = format!(
            "$p = Start-Process -FilePath {} -ArgumentList {} -Verb RunAs -Wait -PassThru -WindowStyle Hidden; exit $p.ExitCode",
            quote(&helper.to_string_lossy()),
            quote(&arg_list),
        );
        println!("  (approve the Windows UAC prompt for `{step}`)");
        std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-EncodedCommand"])
            .arg(paddock_core::platform::windows::encode_command(&script))
            .status()
            .context("running powershell")?
            .success()
    };
    if !ok {
        anyhow::bail!("privileged step `{step}` failed (or the UAC prompt was declined).");
    }
    Ok(())
}

/// Run the helper under sudo, inheriting the terminal for the password prompt.
#[cfg(not(windows))]
fn sudo(helper: &std::path::Path, args: &[&str]) -> Result<()> {
    let status = std::process::Command::new("sudo")
        .arg(helper)
        .args(args)
        .status()
        .context("running sudo (is it installed?)")?;
    if !status.success() {
        anyhow::bail!(
            "privileged step `{}` failed.",
            args.first().copied().unwrap_or("?")
        );
    }
    Ok(())
}

/// Find the `paddock-helper` binary: next to this executable, else on `$PATH`.
fn helper_path() -> Result<std::path::PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let h = dir.join(format!("paddock-helper{}", std::env::consts::EXE_SUFFIX));
            if h.is_file() {
                return Ok(h);
            }
        }
    }
    if let Some(p) = which("paddock-helper") {
        return Ok(std::path::PathBuf::from(p));
    }
    anyhow::bail!("paddock-helper not found next to `paddock` or on your PATH.")
}

/// `which <name>` → path, or None. Falls back to the standard prefixes when
/// `PATH` is launchd's bare one — see `paddock_core::tools`.
pub(crate) fn which(name: &str) -> Option<String> {
    paddock_core::tools::which(name).map(|p| p.to_string_lossy().into_owned())
}

fn send_message(home: Option<&str>, request: Request) -> Result<()> {
    match daemon::call(request, home)? {
        Response::Message { text } => {
            println!("{text}");
            Ok(())
        }
        Response::Ok => Ok(()),
        other => crate::commands::unexpected(other),
    }
}

/// A site's URL including the proxy port when it isn't the default 80/443.
pub(crate) fn browser_url(site: &SiteInfo, http_port: u16) -> String {
    if site.secure || http_port == 80 {
        site.url.clone()
    } else {
        format!("{}:{http_port}", site.url)
    }
}

fn render_sites(sites: &[SiteInfo], http_port: u16, tld: &str) {
    if sites.is_empty() {
        println!("No local sites yet. Park a folder (`paddock park ~/Sites`) or link a project (`paddock link .`).");
        return;
    }
    let port_note = if http_port == 80 {
        String::new()
    } else {
        format!(":{http_port}")
    };
    println!("Serving .{tld} sites on port {http_port}\n");

    let name_w = sites.iter().map(|s| s.name.len()).max().unwrap_or(4).max(4);
    let url_w = sites
        .iter()
        .map(|s| s.host.len() + port_note.len())
        .max()
        .unwrap_or(3)
        .max(3);
    println!(
        "{:<width_n$}  {:<width_u$}  {:<7}  {:<6}  PATH",
        "NAME",
        "URL",
        "SOURCE",
        "SERVING",
        width_n = name_w,
        width_u = url_w,
    );
    for s in sites {
        let url = format!("{}{}", s.host, port_note);
        println!(
            "{:<width_n$}  {:<width_u$}  {:<7}  {:<6}  {}",
            s.name,
            url,
            s.source,
            if s.serving { "yes" } else { "no" },
            s.path,
            width_n = name_w,
            width_u = url_w,
        );
    }
}

/// Open a URL in the default browser (macOS `open`, Linux `xdg-open`).
pub(crate) fn open_in_browser(url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(not(target_os = "macos"))]
    let program = "xdg-open";
    std::process::Command::new(program)
        .arg(url)
        .spawn()
        .with_context(|| format!("launching {program}"))?;
    Ok(())
}

#[cfg(test)]
mod install_tests {
    #[test]
    fn install_versions_are_plain() {
        let pg = paddock_core::catalog::find("postgres").unwrap();
        for ok in ["17", "16", "9.4", "1.15.0"] {
            assert!(super::valid_install_version(pg, ok), "{ok}");
        }
        for bad in [
            "",
            "--cask",
            "17 --force",
            "../x",
            "17;rm",
            "latest/../x",
            "-1",
            "1e5",
            "9999999999999999999",
        ] {
            assert!(!super::valid_install_version(pg, bad), "{bad}");
        }
        let ch = paddock_core::catalog::find("clickhouse").unwrap();
        assert!(super::valid_install_version(ch, "latest"));
        assert!(!super::valid_install_version(ch, "latest/../x"));
    }
}
