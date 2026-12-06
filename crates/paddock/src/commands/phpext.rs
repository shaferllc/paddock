//! `paddock php ext ...`: list, install, enable, disable and diagnose PHP
//! extensions, globally per PHP version or for one site. The mechanism and its
//! safety rules live in `paddock_core::phpext`; this file is argv plumbing.

use anyhow::{Context, Result};
use paddock_core::ipc::{Request, Response};
use paddock_core::phpext::{self as ext, SystemRunner};

use crate::cli::PhpExtCmd;
use crate::daemon;

pub fn run(home: Option<&str>, cmd: PhpExtCmd, json: bool) -> Result<()> {
    match cmd {
        PhpExtCmd::List { php, site } => list(home, php, site, json),
        PhpExtCmd::Install {
            name,
            php,
            yes,
            dry_run,
        } => install(home, &name, php, yes, dry_run),
        PhpExtCmd::Enable { name, php, site } => switch(home, &name, php, site, Some(true)),
        PhpExtCmd::Disable { name, php, site } => switch(home, &name, php, site, Some(false)),
        PhpExtCmd::Reset { name, php, site } => switch(home, &name, php, Some(site), None),
        PhpExtCmd::Doctor { php } => doctor(home, php, json),
    }
}

/// A site as the daemon reports it: pinned version and extension overrides.
struct SiteView {
    php: Option<String>,
    on: Vec<String>,
    off: Vec<String>,
}

fn site_view(home: Option<&str>, site: &str) -> Result<SiteView> {
    let Response::Sites { sites, .. } = daemon::call(Request::ListSites, home)? else {
        anyhow::bail!("unexpected daemon response");
    };
    let site = site.to_lowercase();
    let s = sites
        .into_iter()
        .find(|s| s.name == site)
        .with_context(|| format!("no site named `{site}`. See `paddock sites`."))?;
    Ok(SiteView {
        php: s.php,
        on: s.php_ext_on,
        off: s.php_ext_off,
    })
}

/// The `major.minor` to act on: `--php`, else the site's pin, else the default.
fn pick_version(php: Option<String>, site: Option<&SiteView>) -> Result<String> {
    let v = match php {
        Some(v) => v.trim().trim_start_matches("php@").to_string(),
        None => site
            .and_then(|s| s.php.clone())
            .or_else(paddock_core::php::default_version)
            .context("no PHP found; install one with `paddock php install 8.4`")?,
    };
    let v = v.split('.').take(2).collect::<Vec<_>>().join(".");
    if !ext::valid_version(&v) {
        anyhow::bail!("expected a PHP version like 8.3 (got `{v}`)");
    }
    Ok(v)
}

fn bin_for(version: &str) -> Result<std::path::PathBuf> {
    paddock_core::php::resolve(version).with_context(|| {
        format!("PHP {version} is not installed (`paddock php install {version}`)")
    })
}

#[derive(serde::Serialize)]
struct Row {
    #[serde(flatten)]
    info: ext::ExtInfo,
    /// This site's own override: `on`, `off` or empty.
    site: String,
}

fn list(home: Option<&str>, php: Option<String>, site: Option<String>, json: bool) -> Result<()> {
    let view = site.as_deref().map(|s| site_view(home, s)).transpose()?;
    let v = pick_version(php, view.as_ref())?;
    let bin = bin_for(&v)?;
    let rows: Vec<Row> = ext::list(&SystemRunner, home, &bin, &v)
        .into_iter()
        .map(|info| {
            let site = view
                .as_ref()
                .map(|s| {
                    if s.on.contains(&info.name) {
                        "on"
                    } else if s.off.contains(&info.name) {
                        "off"
                    } else {
                        ""
                    }
                })
                .unwrap_or("")
                .to_string();
            Row { info, site }
        })
        .collect();
    if json {
        let doc = serde_json::json!({ "php": v, "site": site, "extensions": rows });
        println!("{}", serde_json::to_string_pretty(&doc)?);
        return Ok(());
    }
    println!(
        "PHP {v}{}",
        site.map(|s| format!(" · site {s}")).unwrap_or_default()
    );
    println!(
        "{:<14} {:<12} {:<8} {:<6} NOTE",
        "EXTENSION", "STATUS", "GLOBAL", "SITE"
    );
    for r in rows.iter().filter(|r| {
        r.info.status != "loaded"
            || r.info.installable
            || !r.site.is_empty()
            || !r.info.global.is_empty()
    }) {
        println!(
            "{:<14} {:<12} {:<8} {:<6} {}",
            r.info.name, r.info.status, r.info.global, r.site, r.info.note
        );
    }
    let n = rows.iter().filter(|r| r.info.status == "loaded").count();
    println!("\n{n} loaded in all (run `paddock php ext list --json` for the full list).");
    Ok(())
}

fn confirm() -> bool {
    use std::io::{BufRead, IsTerminal, Write};
    if !std::io::stdin().is_terminal() {
        return false;
    }
    print!("Proceed? [y/N] ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).is_ok() && matches!(line.trim(), "y" | "Y" | "yes")
}

fn install(
    home: Option<&str>,
    name: &str,
    php: Option<String>,
    yes: bool,
    dry_run: bool,
) -> Result<()> {
    let v = pick_version(php, None)?;
    let name = name.trim().to_ascii_lowercase();
    let plan = ext::install_plan(&v, &name).map_err(anyhow::Error::msg)?;
    println!("To install {name} for PHP {v}, Paddock will run:");
    for argv in &plan {
        println!("  {}", argv.join(" "));
    }
    if let Some(false) = ext::tap_has(&v, &name) {
        anyhow::bail!("the {} tap has no {name} formula for PHP {v}.", ext::TAP);
    }
    if let Some(al) = ext::allowed(&name) {
        if !al.note.is_empty() {
            println!("note: {}", al.note);
        }
    }
    if dry_run {
        return Ok(());
    }
    if which_brew().is_none() {
        anyhow::bail!("Homebrew not found. Install it from https://brew.sh, then re-run.");
    }
    if !yes && !confirm() {
        anyhow::bail!("not confirmed; re-run with --yes to install without a prompt.");
    }
    for argv in &plan {
        let status = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .status()
            .with_context(|| format!("running {}", argv.join(" ")))?;
        if !status.success() {
            anyhow::bail!(
                "`{}` failed. Try `paddock php ext doctor --php {v}`.",
                argv.join(" ")
            );
        }
    }
    // Check, with the same machinery a pool uses, that PHP still starts and the
    // extension is there.
    let bin = bin_for(&v)?;
    let scratch = ext::private_scratch(home)?;
    let checked = ext::verify(&SystemRunner, &bin, &v, &[], &name, Some(true), &scratch);
    std::fs::remove_dir_all(&scratch).ok();
    if let Err(e) = checked {
        // Not loaded by default is fine (the formula may leave it disabled), as
        // long as PHP itself starts and the shared object exists.
        if ext::locate(&SystemRunner, &bin, &v, &name).is_none()
            || e.contains("fails to start")
            || e.contains("php-fpm rejects")
        {
            anyhow::bail!(
                "{e}\nUndo with: brew uninstall {}/{}@{v}",
                ext::TAP,
                ext::allowed(&name).map(|a| a.formula).unwrap_or(&name)
            );
        }
        println!("Installed. It is not loaded yet: `paddock php ext enable {name} --php {v}`.");
    } else {
        println!("Installed; {name} loads for PHP {v}.");
    }
    reconcile(home);
    Ok(())
}

fn which_brew() -> Option<std::path::PathBuf> {
    paddock_core::tools::which("brew")
}

/// Ask the daemon to rebuild pools whose extension set changed. A missing
/// daemon is fine: the next start reads the same state.
fn reconcile(home: Option<&str>) {
    match daemon::call(Request::ReconcileBackends, home) {
        Ok(_) => println!("Pools updated."),
        Err(_) => println!("(paddockd isn't running; pools pick this up when it starts.)"),
    }
}

/// enable (Some(true)) / disable (Some(false)) / reset (None).
fn switch(
    home: Option<&str>,
    name: &str,
    php: Option<String>,
    site: Option<String>,
    want: Option<bool>,
) -> Result<()> {
    let name = name.trim().to_ascii_lowercase();
    if !ext::valid_name(&name) {
        anyhow::bail!("`{name}` is not a valid extension name");
    }
    if name == "xdebug" || name == "spx" {
        anyhow::bail!(
            "{name} is switched per site with `paddock {}`.",
            if name == "xdebug" {
                "xdebug mode"
            } else {
                "profile"
            }
        );
    }
    let view = site.as_deref().map(|s| site_view(home, s)).transpose()?;
    let v = pick_version(php, view.as_ref())?;
    let bin = bin_for(&v)?;
    let before = ext::load_state(home, &bin);
    let sys_loaded = ext::list(&SystemRunner, home, &bin, &v)
        .into_iter()
        .any(|e| e.name == name && e.status == "loaded" && e.system);
    if want == Some(true) && !sys_loaded && ext::locate(&SystemRunner, &bin, &v, &name).is_none() {
        anyhow::bail!(
            "{name} is not installed for PHP {v}: `paddock php ext install {name} --php {v}`"
        );
    }

    // The state after this change.
    let mut global = before.clone();
    let (mut on, mut off) = view
        .as_ref()
        .map(|s| (s.on.clone(), s.off.clone()))
        .unwrap_or_default();
    if site.is_some() {
        on.retain(|n| n != &name);
        off.retain(|n| n != &name);
        match want {
            Some(true) => on.push(name.clone()),
            Some(false) => off.push(name.clone()),
            None => {}
        }
    } else {
        global.enabled.remove(&name);
        global.disabled.remove(&name);
        match want {
            Some(true) if !sys_loaded => {
                global.enabled.insert(name.clone());
            }
            Some(false) if sys_loaded => {
                global.disabled.insert(name.clone());
            }
            _ => {}
        }
    }
    if site.is_none() && global == before {
        println!(
            "{name} is already {} for PHP {v}; nothing to change.",
            if sys_loaded { "loaded" } else { "not loaded" }
        );
        return Ok(());
    }
    let tokens = ext::effective_tokens(&global, &on, &off);
    // What must hold afterwards: the effective setting for this scope.
    let expect = want.or(Some(sys_loaded));
    let scratch = ext::private_scratch(home)?;
    let checked = ext::verify(&SystemRunner, &bin, &v, &tokens, &name, expect, &scratch);
    std::fs::remove_dir_all(&scratch).ok();
    if let Err(e) = checked {
        // Nothing was written yet, so there is nothing to roll back.
        anyhow::bail!("not changed: {e}");
    }

    match &site {
        Some(s) => {
            let state = match want {
                Some(true) => "on",
                Some(false) => "off",
                None => "inherit",
            };
            let r = daemon::call(
                Request::SetSitePhpExt {
                    site: s.clone(),
                    name: name.clone(),
                    state: state.into(),
                },
                home,
            )?;
            match r {
                Response::Message { text } => {
                    println!("{text} (PHP {v}; verified with php -m and php-fpm -t)")
                }
                Response::Error { message } => anyhow::bail!(message),
                other => return crate::commands::unexpected(other),
            }
        }
        None => {
            if global != before {
                ext::save_state(home, &bin, &global)?;
            }
            println!(
                "{name} {} globally for PHP {v} (verified with php -m and php-fpm -t).",
                match want {
                    Some(true) => "enabled",
                    Some(false) => "disabled",
                    None => "reset",
                }
            );
            if sys_loaded && want == Some(true) {
                println!("It was already loaded by your PHP's own ini; nothing to change.");
            }
            reconcile(home);
        }
    }
    Ok(())
}

fn doctor(home: Option<&str>, php: Option<String>, json: bool) -> Result<()> {
    let v = pick_version(php, None)?;
    let bin = bin_for(&v)?;
    let found = ext::doctor(&SystemRunner, home, &bin, &v);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "php": v, "findings": found }))?
        );
        return Ok(());
    }
    if found.is_empty() {
        println!("PHP {v}: no extension problems found.");
    }
    for f in &found {
        println!(
            "{}{}\n    fix: {}",
            if f.ext.is_empty() {
                String::new()
            } else {
                format!("[{}] ", f.ext)
            },
            f.problem,
            f.fix
        );
    }
    Ok(())
}
