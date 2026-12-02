//! `paddock adapters`, `paddock adapter`, and the language helpers `paddock rust`, `paddock go`,
//! `paddock goravel` and `paddock laravel`: site types that run a process of their own
//! (Laravel Go/Rust, Goravel, Ruskit, Renox, Python, Ruby, Bun, or whatever
//! `[adapters.*]` in `~/.paddock/config.toml` defines) and the toolchains behind
//! them. Detection only ever *suggests* a type; enabling one is
//! `paddock adapter set`, because an adapter runs the repo's own commands.

use anyhow::{bail, Context, Result};
use paddock_core::adapter;
use paddock_core::ipc::Request;

use crate::daemon;

fn user_adapters(
    home: Option<&str>,
) -> Result<std::collections::BTreeMap<String, adapter::Adapter>> {
    let path = paddock_core::paths::local_config(home)?;
    Ok(paddock_core::config::LocalConfig::load(&path)?.adapters)
}

/// `paddock adapters` — every site type, with where it came from.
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
                    "install": a.install,
                    "detect": a.detect,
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
    println!("\nLinking a matching project suggests a type; choose it with `paddock adapter set <site> <type>`.");
    Ok(())
}

/// `paddock adapter set <site> <type>` / `paddock adapter clear <site>`.
pub fn set(home: Option<&str>, site: String, adapter: Option<String>) -> Result<()> {
    match daemon::call(Request::SetAdapter { site, adapter }, home)? {
        paddock_core::ipc::Response::Message { text } => {
            println!("{text}");
            Ok(())
        }
        paddock_core::ipc::Response::Ok => Ok(()),
        other => crate::commands::unexpected(other),
    }
}

fn home_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
}

/// PATH with the places toolchains install to, `~/.laravel/bin` first so the
/// official CLI beats Herd's or Composer's `laravel`.
fn toolchain_path() -> String {
    let mut parts: Vec<std::path::PathBuf> = Vec::new();
    if let Some(h) = home_dir() {
        for rel in [".laravel/bin", ".cargo/bin", "go/bin", ".local/bin"] {
            parts.push(h.join(rel));
        }
    }
    parts.extend(["/opt/homebrew/bin".into(), "/usr/local/bin".into()]);
    if let Some(p) = std::env::var_os("PATH") {
        parts.extend(std::env::split_paths(&p));
    }
    std::env::join_paths(parts)
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn on_path(program: &str) -> bool {
    std::process::Command::new("/bin/sh")
        .args(["-c", &format!("command -v {program}")])
        .env("PATH", toolchain_path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn run(step: &adapter::Step) -> Result<()> {
    println!("• {}", step.label);
    let status = std::process::Command::new(&step.program)
        .args(&step.args)
        .env("PATH", toolchain_path())
        .status()
        .with_context(|| format!("running {}", step.program))?;
    if !status.success() {
        bail!("`{}` failed ({status})", step.program);
    }
    Ok(())
}

/// The first line of `<program> <args>`, if it runs.
fn version_of(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program)
        .args(args)
        .env("PATH", toolchain_path())
        .output()
        .ok()?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_string()
    })
}

fn tool_line(label: &str, found: Option<String>, need: Option<(u32, u32)>) {
    match found {
        None => println!("{label:<8} missing"),
        Some(v) => {
            let note = match (need, adapter::parse_version(&v)) {
                (Some(n), Some(have)) if have < n => {
                    format!("   (too old: Laravel needs {}.{}+)", n.0, n.1)
                }
                _ => String::new(),
            };
            println!("{label:<8} {v}{note}");
        }
    }
}

// ---- Rust ----

/// `paddock rust install` — rustup, a toolchain, and optionally a community
/// framework's CLI (`--with ruskit|renox`). The official `laravel` CLI has its
/// own installer: `paddock laravel install`.
pub fn rust_install(toolchain: &str, with: Option<&str>) -> Result<()> {
    let krate = match with {
        None => None,
        Some(name) => Some(
            adapter::RUST_CLI_CRATES
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, c)| *c)
                .with_context(|| {
                    let have: Vec<&str> =
                        adapter::RUST_CLI_CRATES.iter().map(|(n, _)| *n).collect();
                    format!("unknown framework `{name}` (have: {})", have.join(", "))
                })?,
        ),
    };
    for step in adapter::rust_install_steps(on_path("rustup"), toolchain, krate) {
        run(&step)?;
    }
    println!("\n✓ Rust is ready. For Laravel Rust, run `paddock laravel install` if the `laravel` CLI is missing.");
    Ok(())
}

/// `paddock rust status`.
pub fn rust_status() -> Result<()> {
    tool_line("rustup", version_of("rustup", &["--version"]), None);
    tool_line("rustc", version_of("rustc", &["--version"]), Some((1, 99)));
    tool_line("cargo", version_of("cargo", &["--version"]), None);
    for (label, program) in [("cargo-kit", "cargo-kit"), ("rnx", "rnx")] {
        println!(
            "{:<9} {}",
            label,
            if on_path(program) {
                "found"
            } else {
                "missing (community framework CLI)"
            }
        );
    }
    laravel_status()?;
    if !on_path("rustup") {
        println!("\nRun `paddock rust install`.");
    }
    Ok(())
}

// ---- Go ----

/// `paddock go install` — checks the Go toolchain (it is not installed for you:
/// pick your own from go.dev or Homebrew) and installs `air` for hot reload.
pub fn go_install(no_air: bool) -> Result<()> {
    let Some(v) = version_of("go", &["version"]) else {
        bail!("Go is not installed. Install it with `brew install go` or from https://go.dev/dl/, then run `paddock go install` again (Laravel Go needs Go 1.27+).");
    };
    println!("✓ {v}");
    if let Some((maj, min)) = adapter::parse_version(&v) {
        if (maj, min) < (1, 27) {
            println!("  note: Laravel Go needs Go 1.27+; Goravel and plain Go projects are fine.");
        }
    }
    if on_path("air") {
        println!("✓ air is installed");
    } else {
        for step in adapter::go_install_steps(!no_air) {
            run(&step)?;
        }
        if !no_air {
            println!("  air lands in $(go env GOPATH)/bin; paddock adds ~/go/bin to the PATH of site processes.");
        }
    }
    Ok(())
}

/// `paddock go status`.
pub fn go_status() -> Result<()> {
    tool_line("go", version_of("go", &["version"]), Some((1, 27)));
    println!(
        "{:<8} {}",
        "air",
        if on_path("air") {
            "found"
        } else {
            "missing (optional, `paddock go install`)"
        }
    );
    laravel_status()
}

// ---- Laravel (official Go/Rust CLI) ----

fn laravel_cli() -> Option<std::path::PathBuf> {
    let p = adapter::laravel_cli_path(&home_dir()?);
    p.is_file().then_some(p)
}

/// `paddock laravel status` — where `laravel` resolves, and whether another
/// installer's binary (Herd, Composer) shadows the official one.
pub fn laravel_status() -> Result<()> {
    match laravel_cli() {
        Some(p) => println!("{:<8} {} (official CLI)", "laravel", p.display()),
        None => println!("{:<8} missing: run `paddock laravel install`", "laravel"),
    }
    let all = std::process::Command::new("/bin/sh")
        .args(["-c", "which -a laravel 2>/dev/null"])
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    let first = all.lines().next().unwrap_or("");
    if let (Some(official), false) = (laravel_cli(), first.is_empty()) {
        if std::path::Path::new(first) != official {
            println!("         your shell runs {first} first (Herd or Composer?). paddock always uses ~/.laravel/bin/laravel; to fix your shell, move the installer's PATH line below theirs.");
        }
    }
    Ok(())
}

fn confirm(question: &str) -> bool {
    use std::io::Write;
    print!("{question} [y/N] ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).is_ok() && matches!(line.trim(), "y" | "Y" | "yes")
}

/// `paddock laravel install` — shows the official installer command and runs it
/// only after you say yes (or pass `--yes`). Never silent: it is a remote
/// script piped into `sh`.
pub fn laravel_install(yes: bool) -> Result<()> {
    if cfg!(windows) {
        bail!("On Windows run: powershell -ExecutionPolicy Bypass -c \"irm https://laravel.com/install.ps1 | iex\"");
    }
    println!(
        "This runs the official installer from laravel.com:\n\n  {}\n",
        adapter::LARAVEL_INSTALL_SH
    );
    if !yes && !confirm("Run it now?") {
        println!("Not run. Copy the command above when you are ready.");
        return Ok(());
    }
    let status = std::process::Command::new("/bin/sh")
        .args(["-c", adapter::LARAVEL_INSTALL_SH])
        .status()
        .context("running the installer")?;
    if !status.success() {
        bail!("the Laravel installer failed ({status})");
    }
    println!("\n✓ The CLI is in ~/.laravel/bin (open a new terminal to get it on your PATH; paddock already looks there).");
    Ok(())
}

/// `paddock laravel new <name> --go|--rust` — shells out to the real `laravel new`.
pub fn laravel_new(name: &str, go: bool, rust: bool, extra: &[String]) -> Result<()> {
    if go == rust {
        bail!("choose one: `--go` or `--rust`");
    }
    let Some(cli) = laravel_cli() else {
        bail!("the Laravel CLI is not installed; run `paddock laravel install` first");
    };
    let step = adapter::Step {
        label: format!("laravel new {name}"),
        program: cli.to_string_lossy().into_owned(),
        args: [
            "new".to_string(),
            name.to_string(),
            if go { "--go" } else { "--rust" }.to_string(),
        ]
        .into_iter()
        .chain(extra.iter().cloned())
        .collect(),
    };
    run(&step)?;
    println!("\nNext: cd {name} && paddock link   (then `paddock adapter set {name} {}` to run it on first visit)", if go { "laravel-go" } else { "laravel-rust" });
    Ok(())
}

// ---- framework consoles ----

/// Resolve the project directory: a linked site's, or the current directory.
fn project_dir(home: Option<&str>, site: Option<&str>) -> Result<std::path::PathBuf> {
    let Some(site) = site else {
        return std::env::current_dir().context("resolving current directory");
    };
    match daemon::call(Request::ListSites, home)? {
        paddock_core::ipc::Response::Sites { sites, .. } => sites
            .into_iter()
            .find(|s| s.name == site.to_lowercase() && s.source != "proxy")
            .map(|s| std::path::PathBuf::from(s.path))
            .with_context(|| format!("no linked site named `{site}`")),
        other => {
            crate::commands::unexpected(other)?;
            unreachable!()
        }
    }
}

/// Run a framework console command in `dir`. In a terminal the output streams
/// straight through; when piped (the desktop app) stdout and stderr are merged
/// and a failure carries the output as its message.
fn run_console(step: &adapter::Step, dir: &std::path::Path) -> Result<()> {
    use std::io::IsTerminal;
    let mut cmd = std::process::Command::new(&step.program);
    cmd.args(&step.args)
        .current_dir(dir)
        .env("PATH", toolchain_path());
    if std::io::stdout().is_terminal() {
        let status = cmd
            .status()
            .with_context(|| format!("running {}", step.program))?;
        if !status.success() {
            bail!("`{}` failed ({status})", step.label);
        }
        return Ok(());
    }
    let out = cmd
        .output()
        .with_context(|| format!("running {}", step.program))?;
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    if !out.status.success() {
        bail!("{}", text.trim());
    }
    println!("{}", text.trim_end());
    Ok(())
}

/// `paddock laravel console <args>` (Laravel Go/Rust): the app's own console
/// through the official CLI, or `go run .` / `cargo run --` without it.
/// `paddock goravel artisan`, `paddock rust kit` and `paddock rust rnx` share the path.
pub fn console(
    home: Option<&str>,
    framework: Option<&str>,
    site: Option<&str>,
    args: Vec<String>,
) -> Result<()> {
    let dir = project_dir(home, site)?;
    let name = match framework {
        Some(f) => f.to_string(),
        None => {
            let all = adapter::all(&user_adapters(home)?);
            let hit = adapter::detect(&dir, &all).map(|(n, _)| n.to_string());
            match hit.as_deref() {
                Some(n @ ("laravel-go" | "laravel-rust")) => n.to_string(),
                _ => bail!("{} is not a Laravel Go/Rust project", dir.display()),
            }
        }
    };
    let cli = laravel_cli();
    let step = adapter::console_step(&name, cli.as_deref(), &args)
        .with_context(|| format!("`{name}` has no console"))?;
    run_console(&step, &dir)
}
