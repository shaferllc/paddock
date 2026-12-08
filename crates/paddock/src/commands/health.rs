//! `paddock health` — compare each site's real environment with what its project
//! declares (PHP, extensions, Node, Go, Rust, database, `.env`, vendor).
//!
//! The checks live in `paddock_core::health` and are pure; this module gathers
//! the machine facts, reads the site list from the config file (so it works
//! with the daemon down), renders, and runs the safe auto-fixes.

use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpStream};
use std::process::Command;
use std::time::Duration;

use anyhow::Result;
use paddock_core::config::{LocalConfig, ServicesConfig};
use paddock_core::health::{self, Facts, Finding, PhpFact, ServiceFact, Severity, SiteCtx};

fn run_out(bin: &std::path::Path, args: &[&str]) -> Option<String> {
    paddock_core::probe::output(bin, args)
}

/// Probe the machine once.
pub fn gather_facts(home: Option<&str>) -> Facts {
    let mut facts = Facts::empty();
    // Two PHP spawns per installed version made every `sites --json` poll take
    // seconds. The answers only change when PHP is upgraded or an extension is
    // (un)installed, so cache them on disk for a few minutes, keyed on the
    // resolved binary and its mtime.
    let cache_path = paddock_core::paths::state_dir(home)
        .ok()
        .map(|d| d.join("php-facts.json"));
    let mut cache: BTreeMap<String, serde_json::Value> = cache_path
        .as_ref()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let bucket = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() / 600)
        .unwrap_or(0);
    let mut dirty = false;
    for v in paddock_core::php::detect() {
        let real = std::fs::canonicalize(&v.binary).unwrap_or_else(|_| v.binary.clone());
        let mtime = std::fs::metadata(&real)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let stamp = format!("{}|{mtime}|{bucket}", real.display());
        let key = v.binary.display().to_string();
        let hit = cache
            .get(&key)
            .filter(|e| e["stamp"] == serde_json::json!(stamp))
            .map(|e| {
                let full = e["full"].as_str().map(str::to_string);
                let extensions = e["extensions"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                PhpFact { full, extensions }
            });
        let fact = hit.unwrap_or_else(|| {
            let full = run_out(&v.binary, &["-n", "-r", "echo PHP_VERSION;"])
                .map(|s| s.trim().to_string());
            // Extensions depend on ini files, not just the binary, so this one
            // is only cached for the 10-minute bucket above.
            let extensions = Command::new(&v.binary)
                .arg("-m")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| health::parse_php_modules(&String::from_utf8_lossy(&o.stdout)))
                .unwrap_or_default();
            cache.insert(
                key,
                serde_json::json!({"stamp": stamp, "full": full, "extensions": extensions}),
            );
            dirty = true;
            PhpFact { full, extensions }
        });
        facts.php.insert(v.version, fact);
    }
    if let (true, Some(p)) = (dirty, cache_path) {
        let _ = std::fs::write(p, serde_json::to_vec(&cache).unwrap_or_default());
    }
    facts.path_php = paddock_core::php::default_version();
    let tool = |name: &str, arg: &str| {
        paddock_core::tools::which(name)
            .and_then(|p| run_out(&p, &[arg]))
            .and_then(|o| health::extract_version(&o))
    };
    facts.node = tool("node", "-v");
    facts.go = tool("go", "version");
    facts.rustc = tool("rustc", "-V");
    if let Some(cfg) = paddock_core::paths::services_config(home)
        .ok()
        .and_then(|p| ServicesConfig::load(&p).ok())
    {
        facts.services = cfg
            .instances
            .into_iter()
            .map(|i| ServiceFact {
                name: i.name,
                engine: i.engine,
                port: i.port,
            })
            .collect();
    }
    facts.port_open = Box::new(|port| {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
    });
    facts
}

/// One site's findings.
pub struct SiteHealth {
    pub name: String,
    pub path: String,
    pub findings: Vec<Finding>,
}

/// Check every resolved (linked + parked) site, or just `only`.
pub fn collect(home: Option<&str>, only: Option<&str>) -> Result<Vec<SiteHealth>> {
    let cfg = paddock_core::paths::local_config(home)
        .ok()
        .map(|p| LocalConfig::load(&p))
        .transpose()?
        .unwrap_or_default();
    let sites: Vec<_> = paddock_core::sites::resolve(&cfg)
        .into_iter()
        .filter(|s| only.is_none_or(|n| s.name == n.to_lowercase()))
        .collect();
    if let Some(n) = only {
        if sites.is_empty() {
            anyhow::bail!("no local site named {n}. See `paddock sites`.");
        }
    }
    let facts = gather_facts(home);
    Ok(sites
        .into_iter()
        .map(|s| SiteHealth {
            findings: health::check(
                &SiteCtx {
                    name: &s.name,
                    path: &s.path,
                    php: s.php.as_deref(),
                },
                &facts,
            ),
            path: s.path.to_string_lossy().into_owned(),
            name: s.name,
        })
        .collect())
}

/// `site name -> {ok, warnings, errors}` for `paddock sites --json`.
pub fn summaries(home: Option<&str>) -> BTreeMap<String, health::Summary> {
    collect(home, None)
        .map(|v| {
            v.into_iter()
                .map(|s| (s.name, health::summarize(&s.findings)))
                .collect()
        })
        .unwrap_or_default()
}

fn mark(s: Severity) -> &'static str {
    match s {
        Severity::Error => "\u{2717}",
        Severity::Warning => "\u{26a0}",
        Severity::Info => "\u{b7}",
    }
}

/// Run a fix as a child `paddock`, forwarding `--config-dir`. The argv is
/// exec'd directly, never through a shell.
pub(crate) fn run_fix(argv: &[String], home: Option<&str>) -> Result<(bool, String)> {
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.args(&argv[1..]);
    if let Some(h) = home {
        cmd.args(["--config-dir", h]);
    }
    let out = cmd.output()?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok((out.status.success(), text.trim().to_string()))
}

pub fn run(home: Option<&str>, site: Option<String>, fix: bool, json: bool) -> Result<()> {
    let mut results = collect(home, site.as_deref())?;

    // Apply only fixes marked auto. A site's PHP switch is attempted first, since
    // an extension is installed for the PHP the site ends up on.
    let mut applied: Vec<serde_json::Value> = Vec::new();
    if fix {
        for s in &results {
            for f in &s.findings {
                let Some(fx) = f.fix.as_ref().filter(|x| x.auto) else {
                    continue;
                };
                let (ok, output) = run_fix(&fx.argv, home)?;
                if !json {
                    println!(
                        "{} {}: {}",
                        if ok { "fixed" } else { "failed" },
                        s.name,
                        fx.display()
                    );
                    if !ok && !output.is_empty() {
                        println!("    {output}");
                    }
                }
                applied.push(serde_json::json!({
                    "site": s.name, "id": f.id, "argv": fx.argv, "ok": ok, "output": output,
                }));
            }
        }
        if !applied.is_empty() {
            // Re-check so the report shows what is still wrong.
            results = collect(home, site.as_deref())?;
        }
    }

    if json {
        let sites: Vec<_> = results
            .iter()
            .map(|s| {
                serde_json::json!({
                    "name": s.name,
                    "path": s.path,
                    "summary": health::summarize(&s.findings),
                    "findings": s.findings,
                })
            })
            .collect();
        let mut doc = serde_json::json!({ "sites": sites });
        if fix {
            doc["applied"] = applied.into();
        }
        println!("{}", serde_json::to_string_pretty(&doc)?);
        return Ok(());
    }

    if results.is_empty() {
        println!("No local sites yet. Link a project with `paddock link .`.");
        return Ok(());
    }
    let mut problems = 0;
    for s in &results {
        if s.findings.is_empty() {
            println!("\u{2713} {}", s.name);
            continue;
        }
        println!("{}", s.name);
        for f in &s.findings {
            if f.severity != Severity::Info {
                problems += 1;
            }
            println!("  {} {}", mark(f.severity), f.message);
            if let Some(fx) = &f.fix {
                let how = if fx.auto {
                    "paddock health --fix runs"
                } else {
                    "run"
                };
                println!("      \u{2192} {how}: {}", fx.display());
            }
        }
    }
    if problems == 0 {
        println!("\nEvery site matches what its project declares.");
    } else if !fix {
        println!("\n{problems} issue(s). `paddock health --fix` applies the safe fixes.");
    }
    Ok(())
}
