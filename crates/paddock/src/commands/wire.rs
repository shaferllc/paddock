//! `paddock wire` — point a site's `.env` at the local services and mail catcher.
//!
//! Default is a dry run: print what would change (secrets masked) and touch
//! nothing. `--apply` backs `.env` up to `.env.paddock.bak` (0600) and merges
//! the keys in place. WordPress has no `.env`, so it is report-only.

use std::path::Path;

use anyhow::{bail, Context, Result};
use paddock_core::ipc::{Request, Response};
use paddock_core::wire::{self, EnvFile, Framework, Status, Svc};

use crate::daemon;

pub fn run(home: Option<&str>, site: &str, target: &str, apply: bool, json: bool) -> Result<()> {
    let cfg_path = paddock_core::paths::local_config(home)?;
    let cfg = paddock_core::config::LocalConfig::load(&cfg_path)?;
    let custom = &cfg.services.custom;
    let targets = wire::parse_target(target, custom).map_err(|e| anyhow::anyhow!(e))?;

    let name = site
        .trim_end_matches(&format!(".{}", cfg.primary_tld()))
        .to_lowercase();
    let resolved = paddock_core::sites::resolve_one(&cfg, &name)
        .with_context(|| format!("no site named `{name}` (see `paddock sites`)"))?;
    let dir = resolved.path.clone();
    let env_path = dir.join(".env");

    let fw = wire::detect_framework(&dir);
    if apply && fw == Framework::WordPress {
        bail!("WordPress keeps settings in wp-config.php, which paddock never edits; run without --apply for the constants to add");
    }

    let text = match std::fs::read_to_string(&env_path) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("reading {}", env_path.display())),
    };
    let mut env = EnvFile::parse(text.as_deref().unwrap_or(""));

    // Services come from the daemon; if it is down we can still plan mail.
    let mut extra_notes = Vec::new();
    let services = match services_from_daemon(home) {
        Ok(s) => s,
        Err(e) => {
            extra_notes.push(format!(
                "daemon not reachable ({e}); services were not consulted"
            ));
            Vec::new()
        }
    };

    let mut plan = wire::build_plan(
        &name,
        fw,
        &targets,
        &services,
        crate::commands::mail::smtp_port(),
        &env,
        custom,
    );
    plan.notes.extend(extra_notes);
    let changes = wire::diff(&env, &plan.keys);
    let pending = changes
        .iter()
        .filter(|c| c.status != Status::Unchanged)
        .count();

    let mut applied = false;
    let mut backup = None;
    if apply && pending > 0 {
        if text.is_some() {
            let bak = dir.join(".env.paddock.bak");
            backup_private(&env_path, &bak)?;
            backup = Some(bak);
        }
        wire::apply(&mut env, &changes);
        write_preserving_mode(&env_path, env.render().as_bytes())?;
        applied = true;
    }

    if json {
        let v = serde_json::json!({
            "site": name,
            "framework": fw,
            "env_file": env_path,
            "env_exists": text.is_some(),
            "dry_run": !apply,
            "applied": applied,
            "backup": backup,
            "changes": changes,
            "notes": plan.notes,
            "wp_constants": plan.wp_constants.iter().map(|(k, v)| serde_json::json!({"name": k, "value": wire::mask(k, v)})).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }

    println!("{} ({}) -> {}", name, fw.label(), env_path.display());
    if text.is_none() {
        println!("(no .env yet; --apply would create it)");
    }
    for c in &changes {
        let line = match (&c.status, &c.old) {
            (Status::Add, _) => format!("+ {}={}", c.key, c.new),
            (Status::Update, old) => format!(
                "~ {}={}   (was {})",
                c.key,
                c.new,
                old.as_deref().unwrap_or("")
            ),
            (Status::Unchanged, _) => format!("= {}={}", c.key, c.new),
        };
        println!("  {line}");
    }
    if !plan.wp_constants.is_empty() {
        println!("Add to wp-config.php (not edited by paddock):");
        for (k, v) in &plan.wp_constants {
            if k.starts_with('(') {
                println!("  {v}");
            } else {
                println!("  define( '{k}', '{}' );", wire::mask(k, v));
            }
        }
    }
    for n in &plan.notes {
        println!("note: {n}");
    }
    if targets.contains(&wire::Target::Sms)
        && matches!(fw, Framework::LaravelPhp | Framework::Other)
    {
        println!(
            "\nLaravel: point the SDKs at the catcher:\n{}\n",
            wire::LARAVEL_SMS_SNIPPET
        );
    }
    if changes.is_empty() && plan.wp_constants.is_empty() {
        println!("Nothing to wire.");
    } else if applied {
        println!(
            "Applied {pending} change(s). Backup: {}",
            backup.map(|b| b.display().to_string()).unwrap_or_default()
        );
    } else if pending == 0 {
        println!("Already wired: nothing to change.");
    } else if !apply {
        println!("Dry run: {pending} change(s) pending. Re-run with --apply to write them (a backup is kept in .env.paddock.bak).");
    }
    Ok(())
}

fn services_from_daemon(home: Option<&str>) -> Result<Vec<Svc>> {
    let req = Request::Service {
        action: "list".into(),
        name: None,
        engine: None,
        version: None,
        port: None,
    };
    match daemon::call(req, home)? {
        Response::ServiceList { services } => Ok(services
            .into_iter()
            .map(|s| Svc {
                name: s.name,
                engine: s.engine,
                port: s.port,
                running: s.running,
            })
            .collect()),
        _ => bail!("unexpected daemon response"),
    }
}

/// Copy `src` to `dst` with mode 0600 (the file holds secrets), replacing an
/// earlier backup.
pub(crate) fn backup_private(src: &Path, dst: &Path) -> Result<()> {
    let bytes = std::fs::read(src).with_context(|| format!("reading {}", src.display()))?;
    let _ = std::fs::remove_file(dst);
    write_new_private(dst, &bytes)
}

#[cfg(unix)]
fn write_new_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    f.write_all(bytes)?;
    Ok(())
}

#[cfg(not(unix))]
fn write_new_private(path: &Path, bytes: &[u8]) -> Result<()> {
    std::fs::write(path, bytes).with_context(|| format!("writing {}", path.display()))
}

/// Replace `path` atomically, keeping the old file's permissions (a new file
/// is created 0600, since `.env` holds secrets).
pub(crate) fn write_preserving_mode(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_file_name(".env.paddock.tmp");
    let _ = std::fs::remove_file(&tmp);
    write_new_private(&tmp, bytes)?;
    if let Ok(meta) = std::fs::metadata(path) {
        std::fs::set_permissions(&tmp, meta.permissions())?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}
