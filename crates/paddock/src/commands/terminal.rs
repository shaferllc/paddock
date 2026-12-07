//! Terminal integration: the `php`/`node`/... shims, `paddock shell-init` and
//! `paddock which`. The resolution rules live in [`paddock_core::shims`]; this
//! file wires them to the process, the filesystem and the user's rc file.
//!
//! Nothing here talks to the daemon. The shim path (`exec_shim`) reads
//! `config.toml` and the project's files directly so it stays fast.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use paddock_core::config::LocalConfig;
use paddock_core::shellinit::{self, Change, Shell};
use paddock_core::shims::{self, Family, Plan, Source};
use paddock_core::{node, paths, php, probe, runtimes, tools};

/// Nested shim launches beyond this are a loop, not a build script.
const MAX_DEPTH: u32 = 64;

fn load_config(home: Option<&str>) -> LocalConfig {
    let Ok(path) = paths::local_config(home) else {
        return LocalConfig::default();
    };
    match LocalConfig::load(&path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("paddock: ignoring unreadable config: {e}");
            LocalConfig::default()
        }
    }
}

/// Resolve what `tool` would run in the current directory.
fn make_plan(home: Option<&str>, tool: &str, user_args: &[String]) -> Result<Plan> {
    let config = load_config(home);
    let cwd = std::env::current_dir().context("cannot read the current directory")?;
    let (manager, nvm_script) = if shims::family(tool) == Some(Family::Node) {
        (node::detect_manager(), node::nvm_script())
    } else {
        (None, None)
    };
    let installed = php::detect;
    let find = |name: &str| tools::which(name);
    let managed = |lang| runtimes::installed(home, lang);
    let defaults = |lang| runtimes::default_of(home, lang);
    let env = shims::Env {
        config: &config,
        installed: &installed,
        keg: &php::keg_binary,
        find: &find,
        node_manager: manager,
        nvm_script,
        managed: &managed,
        defaults: &defaults,
        user_args,
    };
    Ok(shims::plan(tool, &cwd, &env)?)
}

/// The PHP binary `php` resolves to in the current directory (the site's pin,
/// else the default): what a shim would exec.
pub(crate) fn php_for(home: Option<&str>) -> Option<PathBuf> {
    make_plan(home, "php", &[]).ok().map(|p| p.program)
}

/// Entry point of a shim: pick the binary for this directory and exec it.
pub fn exec_shim(tool: &str, args: Vec<OsString>) -> ! {
    let depth: u32 = std::env::var("PADDOCK_SHIM_DEPTH")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if depth >= MAX_DEPTH {
        eprintln!("paddock: the `{tool}` shim is calling itself; check ~/.paddock/bin and PATH");
        std::process::exit(126);
    }
    let lossy: Vec<String> = args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let plan = match make_plan(None, tool, &lossy) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(127);
        }
    };
    if std::env::var_os("PADDOCK_SHIM_QUIET").is_none() {
        for w in &plan.warnings {
            eprintln!("paddock: {w}");
        }
    }
    let mut cmd = Command::new(&plan.program);
    cmd.args(&plan.prefix);
    if !plan.args_embedded {
        cmd.args(&args);
    }
    cmd.envs(plan.env.iter().map(|(k, v)| (k, v)));
    for k in &plan.env_remove {
        cmd.env_remove(k);
    }
    cmd.env("PADDOCK_SHIM_DEPTH", (depth + 1).to_string());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        eprintln!("paddock: could not run {}: {err}", plan.program.display());
        std::process::exit(127);
    }
    #[cfg(not(unix))]
    {
        match cmd.status() {
            Ok(s) => std::process::exit(s.code().unwrap_or(1)),
            Err(e) => {
                eprintln!("paddock: could not run {}: {e}", plan.program.display());
                std::process::exit(127);
            }
        }
    }
}

/// The `paddock` binary the shims should call.
fn paddock_exe() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("cannot locate the paddock binary")?;
    Ok(exe.canonicalize().unwrap_or(exe))
}

fn do_sync(home: Option<&str>) -> Result<(PathBuf, Vec<shims::SyncEntry>)> {
    let dir = shims::shims_dir(home)?;
    let entries = shims::sync(&dir, &paddock_exe()?)?;
    Ok((dir, entries))
}

pub fn shims_sync(home: Option<&str>, json: bool) -> Result<()> {
    let (dir, entries) = do_sync(home)?;
    if json {
        println!("{}", serde_json::json!({ "dir": dir, "shims": entries }));
        return Ok(());
    }
    let changed = entries.iter().filter(|e| e.action != "unchanged").count();
    println!(
        "{} shims in {} ({changed} written)",
        entries.len(),
        dir.display()
    );
    println!("Put it on PATH with: paddock shell-init --install");
    Ok(())
}

pub fn shims_list(home: Option<&str>, json: bool) -> Result<()> {
    let dir = shims::shims_dir(home)?;
    let exe = paddock_exe()?;
    let rows: Vec<(String, bool)> = shims::all_tools()
        .map(|t| {
            let path = dir.join(shims::shim_file_name(t));
            let want = if cfg!(windows) {
                shims::cmd_shim(t, &exe)
            } else {
                shims::unix_shim(t, &exe)
            };
            (
                t.to_string(),
                std::fs::read_to_string(&path).ok().as_deref() == Some(&want),
            )
        })
        .collect();
    let on_path = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d == dir))
        .unwrap_or(false);
    if json {
        let shims: Vec<_> = rows
            .iter()
            .map(|(t, ok)| serde_json::json!({"tool": t, "current": ok}))
            .collect();
        println!(
            "{}",
            serde_json::json!({"dir": dir, "on_path": on_path, "shims": shims})
        );
        return Ok(());
    }
    println!("Shims directory: {}", dir.display());
    println!(
        "On PATH in this shell: {}",
        if on_path { "yes" } else { "no" }
    );
    for (t, ok) in &rows {
        println!("  {t:<11} {}", if *ok { "ok" } else { "missing or stale" });
    }
    if rows.iter().any(|(_, ok)| !ok) {
        println!("Fix with: paddock shims sync");
    }
    if !on_path {
        println!("Add to PATH with: paddock shell-init --install");
    }
    Ok(())
}

fn rc_for(shell: Shell, home: &Path, home_overridden: bool) -> PathBuf {
    // An explicit --config-dir means a sandbox: never let an inherited
    // $ZDOTDIR / $XDG_CONFIG_HOME point the edit back at the real home.
    let env_dir = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty() && !home_overridden)
            .map(PathBuf::from)
    };
    shellinit::rc_file(
        shell,
        home,
        env_dir("ZDOTDIR").as_deref(),
        env_dir("XDG_CONFIG_HOME").as_deref(),
        cfg!(target_os = "macos"),
    )
}

pub fn shell_init(
    home: Option<&str>,
    shell: Option<String>,
    install: bool,
    uninstall: bool,
    dry_run: bool,
) -> Result<()> {
    let shell = match shell {
        Some(s) => Shell::parse(&s).with_context(|| {
            format!(
                "unknown shell `{s}` (try: {})",
                Shell::ALL.map(Shell::name).join(", ")
            )
        })?,
        None => Shell::detect(std::env::var("SHELL").ok().as_deref()),
    };
    let dir = shims::shims_dir(home)?;
    let block = shellinit::block(shell, &dir);

    if !install && !uninstall {
        if dry_run {
            bail!("--dry-run goes with --install or --uninstall");
        }
        // Make sure the directory being added to PATH exists and is current.
        // This only ever writes inside Paddock's own data directory.
        let _ = do_sync(home);
        print!("{block}");
        return Ok(());
    }

    let home_dir = paths::home(home)?;
    let rc = rc_for(shell, &home_dir, home.is_some_and(|h| !h.is_empty()));
    let existing = match std::fs::read_to_string(&rc) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => bail!("cannot read {}: {e}", rc.display()),
    };
    let (updated, change) = if uninstall {
        shellinit::remove(&existing)
    } else {
        shellinit::apply(&existing, &block)
    }
    .map_err(|e| anyhow::anyhow!("{}: {e}", rc.display()))?;

    println!("Shell:     {}", shell.name());
    println!("RC file:   {}", rc.display());
    if install {
        println!("Shims dir: {} (created or refreshed)", dir.display());
    }
    match change {
        Change::Added | Change::Updated => {
            let verb = if change == Change::Added {
                "append to"
            } else {
                "replace the Paddock block in"
            };
            println!("\nThis will {verb} {}:\n", rc.display());
            for line in block.lines() {
                println!("  + {line}");
            }
        }
        Change::Removed => {
            println!(
                "\nThis will remove the Paddock block from {}.",
                rc.display()
            );
        }
        Change::Unchanged => println!("\nAlready installed; the rc file needs no change."),
        Change::Absent => println!("\nNo Paddock block in {}; nothing to remove.", rc.display()),
    }

    if dry_run {
        println!("\nDry run: nothing was written.");
        return Ok(());
    }
    if matches!(change, Change::Added | Change::Updated | Change::Removed) {
        if let Some(parent) = rc.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        std::fs::write(&rc, updated).with_context(|| format!("cannot write {}", rc.display()))?;
    }
    if install {
        do_sync(home)?;
        println!(
            "\nDone. Open a new terminal, or run: source {}",
            rc.display()
        );
        println!("Check with: paddock which php");
    } else if change == Change::Removed {
        println!("\nDone. The shims in {} were left in place.", dir.display());
    }
    Ok(())
}

pub fn which(home: Option<&str>, tool: &str, json: bool) -> Result<()> {
    let mut plan = make_plan(home, tool, &[])?;
    // Unpinned: ask the binary what it is (cached by path + mtime).
    if plan.version.is_none() {
        if let Some(bin) = &plan.binary {
            plan.version = match shims::family(tool) {
                Some(Family::Php) if tool == "php" => php::version_of(bin),
                Some(Family::Node) if tool == "node" => probe::output(bin, &["--version"])
                    .map(|v| v.trim().trim_start_matches('v').to_string()),
                Some(Family::Go) if tool == "go" => {
                    probe::output(bin, &["version"]).and_then(|v| {
                        v.split_whitespace()
                            .nth(2)
                            .map(|s| s.trim_start_matches("go").to_string())
                    })
                }
                Some(Family::Rust) if tool != "rustup" => probe::output(bin, &["--version"])
                    .and_then(|v| v.split_whitespace().nth(1).map(str::to_string)),
                Some(Family::Ruby) if tool == "ruby" => probe::output(bin, &["--version"])
                    .and_then(|v| v.split_whitespace().nth(1).map(str::to_string)),
                _ => None,
            };
        }
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&plan)?);
        return Ok(());
    }
    let version = plan.version.as_deref().unwrap_or("?");
    let shown = match &plan.binary {
        Some(b) => b.display().to_string(),
        None => {
            let mut parts = vec![plan.program.display().to_string()];
            parts.extend(plan.prefix.iter().cloned());
            parts.join(" ")
        }
    };
    println!("{tool} {version} -> {shown}");
    println!("  why:     {}", plan.reason);
    if let Some(s) = &plan.site {
        println!("  site:    {s}");
    }
    if let Some(p) = &plan.project {
        println!("  project: {}", p.display());
    }
    println!(
        "  source:  {}",
        match plan.source {
            Source::SitePin => "site pin",
            Source::PhpVersionFile => ".php-version",
            Source::ComposerConstraint => "composer.json",
            Source::Default => "default",
            Source::Path => "PATH",
            Source::NodePin => "node pin",
            Source::RuntimePin => "runtime pin",
            Source::Venv => "project .venv",
        }
    );
    for w in &plan.warnings {
        println!("  warning: {w}");
    }
    Ok(())
}
