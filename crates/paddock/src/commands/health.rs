//! `paddock health` — compare each site's real environment with what its project
//! declares (PHP, extensions, Node, Go, Rust, database, `.env`, vendor).
//!
//! The checks live in `paddock_core::health` and are pure; this module gathers
//! the machine facts, reads the site list from the config file (so it works
//! with the daemon down), renders, and runs the safe auto-fixes.

use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::Result;
use paddock_core::config::{LocalConfig, ServicesConfig};
use paddock_core::health::{self, Facts, Finding, PhpFact, ServiceFact, Severity, SiteCtx};

fn run_out(bin: &Path, args: &[&str]) -> Option<String> {
    paddock_core::probe::output(bin, args)
}

/// Everything that can change what a PHP reports: the binary (an upgrade), its
/// php.ini, and its conf.d scan dir (a file added, removed or edited).
fn php_stamp(bin: &Path, ini: &[String]) -> String {
    let real = std::fs::canonicalize(bin).unwrap_or_else(|_| bin.to_path_buf());
    let mut files = vec![real];
    for path in ini.iter().map(Path::new).filter(|p| p.is_absolute()) {
        files.push(path.to_path_buf());
        // A directory's own mtime does not move when a file inside is edited.
        let mut inside: Vec<_> = std::fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        inside.sort();
        files.extend(inside);
    }
    files
        .iter()
        .map(|f| {
            let at = std::fs::metadata(f)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            format!("{}@{at}", f.display())
        })
        .collect::<Vec<_>>()
        .join("|")
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct PhpProbe {
    stamp: String,
    ini: Vec<String>,
    full: Option<String>,
    extensions: Vec<String>,
}

/// One spawn: version, where its ini files live, then every loaded extension.
const PHP_PROBE: &str = r#"echo PHP_VERSION,"\n",php_ini_loaded_file(),"\n",PHP_CONFIG_FILE_SCAN_DIR,"\n",implode("\n",array_merge(get_loaded_extensions(),get_loaded_extensions(true)));"#;

fn probe_php(bin: &Path) -> PhpProbe {
    let out = Command::new(bin)
        .args(["-d", "display_errors=stderr", "-r", PHP_PROBE])
        .output();
    let Some(out) = out.ok().filter(|o| o.status.success()) else {
        return PhpProbe::default();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.splitn(4, '\n');
    let full = lines.next().map(str::to_string);
    let ini: Vec<String> = lines.by_ref().take(2).map(str::to_string).collect();
    let extensions = health::parse_php_modules(lines.next().unwrap_or_default())
        .into_iter()
        .collect();
    PhpProbe {
        stamp: php_stamp(bin, &ini),
        ini,
        full,
        extensions,
    }
}

/// Full version and loaded extensions per installed PHP. Asking costs hundreds
/// of ms each, so the answers are kept on disk until [`php_stamp`] changes, and
/// the ones that did change are asked in parallel.
fn php_facts(home: Option<&str>) -> BTreeMap<String, PhpFact> {
    let cache_path = paddock_core::paths::state_dir(home)
        .ok()
        .map(|d| d.join("php-facts.json"));
    let mut cache: BTreeMap<String, PhpProbe> = cache_path
        .as_ref()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let installed = paddock_core::php::detect();
    let stale: Vec<_> = installed
        .iter()
        .filter(|v| {
            cache
                .get(&v.binary.display().to_string())
                .is_none_or(|c| c.stamp != php_stamp(&v.binary, &c.ini))
        })
        .collect();
    let probed: Vec<PhpProbe> = std::thread::scope(|scope| {
        let running: Vec<_> = stale
            .iter()
            .map(|v| scope.spawn(|| probe_php(&v.binary)))
            .collect();
        running
            .into_iter()
            .map(|t| t.join().unwrap_or_default())
            .collect()
    });
    let dirty = !stale.is_empty();
    for (v, p) in stale.into_iter().zip(probed) {
        // A PHP that failed to answer has an empty stamp, so it is asked again.
        cache.insert(v.binary.display().to_string(), p);
    }
    if let (true, Some(p)) = (dirty, cache_path) {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(p, serde_json::to_vec(&cache).unwrap_or_default());
    }
    installed
        .into_iter()
        .filter_map(|v| {
            let c = cache.remove(&v.binary.display().to_string())?;
            let fact = PhpFact {
                full: c.full,
                extensions: c.extensions.into_iter().collect(),
            };
            Some((v.version, fact))
        })
        .collect()
}

/// Probe the machine once.
pub fn gather_facts(home: Option<&str>) -> Facts {
    let mut facts = Facts::empty();
    facts.php = php_facts(home);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn php_stamp_follows_ini_files_not_the_clock() {
        let dir = std::env::temp_dir().join(format!("paddock-stamp-{}", std::process::id()));
        let scan = dir.join("conf.d");
        std::fs::create_dir_all(&scan).unwrap();
        let bin = dir.join("php");
        std::fs::write(&bin, "x").unwrap();
        let ini = vec![scan.display().to_string()];
        let before = php_stamp(&bin, &ini);
        assert_eq!(before, php_stamp(&bin, &ini));
        std::fs::write(scan.join("ext-redis.ini"), "extension=redis").unwrap();
        let added = php_stamp(&bin, &ini);
        assert_ne!(before, added);
        let file = std::fs::File::options()
            .write(true)
            .open(scan.join("ext-redis.ini"))
            .unwrap();
        file.set_modified(std::time::UNIX_EPOCH).unwrap();
        assert_ne!(added, php_stamp(&bin, &ini));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
