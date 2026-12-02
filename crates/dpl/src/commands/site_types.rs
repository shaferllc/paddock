//! `dpl adapters`, `dpl adapter`, and `dpl rust`: site types that run a process
//! of their own (Rust, Go, Python, Ruby, Bun, or whatever `[adapters.*]` in
//! `~/.dpl/config.toml` defines) and the Rust toolchain behind the first.

use anyhow::{bail, Context, Result};
use dpl_core::adapter;
use dpl_core::ipc::Request;

use crate::daemon;

fn user_adapters(
    home: Option<&str>,
) -> Result<std::collections::BTreeMap<String, adapter::Adapter>> {
    let path = dpl_core::paths::local_config(home)?;
    Ok(dpl_core::config::LocalConfig::load(&path)?.adapters)
}

/// `dpl adapters` — every site type, with where it came from.
pub fn list(home: Option<&str>, json: bool) -> Result<()> {
    let user = user_adapters(home)?;
    let all = adapter::all(&user);
    if json {
        let arr: Vec<_> = all
            .iter()
            .map(|(name, a)| {
                serde_json::json!({
                    "name": name,
                    "label": a.label,
                    "command": a.command,
                    "idle_timeout": a.idle_timeout,
                    "ready": a.ready,
                    "db": a.db,
                    "custom": user.contains_key(name),
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&arr)?);
        return Ok(());
    }
    let w = all.keys().map(|k| k.len()).max().unwrap_or(4);
    for (name, a) in &all {
        let origin = if user.contains_key(name) {
            "custom"
        } else {
            "built-in"
        };
        println!(
            "{:<w$}  {:<9} {}  ({})",
            name,
            origin,
            a.command,
            if a.label.is_empty() { name } else { &a.label },
            w = w
        );
    }
    println!("\nLinking a matching project suggests a type; choose it with `dpl adapter set <site> <type>`.");
    Ok(())
}

/// `dpl adapter set <site> <type>` / `dpl adapter clear <site>`.
pub fn set(home: Option<&str>, site: String, adapter: Option<String>) -> Result<()> {
    match daemon::call(Request::SetAdapter { site, adapter }, home)? {
        dpl_core::ipc::Response::Message { text } => {
            println!("{text}");
            Ok(())
        }
        dpl_core::ipc::Response::Ok => Ok(()),
        other => crate::commands::unexpected(other),
    }
}

fn on_path(program: &str) -> bool {
    let cargo_bin = std::env::var_os("HOME")
        .map(|h| std::path::PathBuf::from(h).join(".cargo/bin").join(program));
    if cargo_bin.map(|p| p.is_file()).unwrap_or(false) {
        return true;
    }
    std::process::Command::new("/bin/sh")
        .args(["-c", &format!("command -v {program}")])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn run(step: &adapter::Step) -> Result<()> {
    println!("• {}", step.label);
    // Put ~/.cargo/bin on PATH so the freshly installed rustup is found by the
    // steps after it.
    let mut cmd = std::process::Command::new(&step.program);
    cmd.args(&step.args);
    if let Some(home) = std::env::var_os("HOME") {
        let bin = std::path::PathBuf::from(home).join(".cargo/bin");
        let path = std::env::var("PATH").unwrap_or_default();
        cmd.env("PATH", format!("{}:{path}", bin.display()));
    }
    let status = cmd
        .status()
        .with_context(|| format!("running {}", step.program))?;
    if !status.success() {
        bail!("`{}` failed ({status})", step.program);
    }
    Ok(())
}

/// `dpl rust install` — rustup, a toolchain, and the Laravel CLI.
pub fn rust_install(toolchain: &str, laravel_crate: &str, skip_cli: bool) -> Result<()> {
    let mut steps = adapter::rust_install_steps(on_path("rustup"), toolchain, laravel_crate);
    if skip_cli {
        steps.pop();
    }
    for step in &steps {
        run(step)?;
    }
    println!("\n✓ Rust is ready. Link a Laravel-for-Rust project and visit it; dpl starts `laravel dev` on the first request.");
    Ok(())
}

/// `dpl rust status`.
pub fn rust_status() -> Result<()> {
    for (label, program) in [
        ("rustup", "rustup"),
        ("cargo", "cargo"),
        ("laravel", "laravel"),
    ] {
        println!(
            "{:<8} {}",
            label,
            if on_path(program) { "found" } else { "missing" }
        );
    }
    if !on_path("rustup") {
        println!("\nRun `dpl rust install`.");
    }
    Ok(())
}
