//! `paddock wire` — point a site's `.env` at the local services and mail catcher.
//!
//! Default is a dry run: print what would change (secrets masked) and touch
//! nothing. `--apply` backs `.env` up to `.env.paddock.bak` (0600) and merges
//! the keys in place. Classic WordPress has no `.env`: `--apply` edits a managed
//! block of `define()`s into `wp-config.php` (backup under `~/.paddock/state`,
//! never next to it: the docroot is served) and installs a mu-plugin for mail.

use std::path::Path;

use anyhow::{bail, Context, Result};
use paddock_core::ipc::{Request, Response};
use paddock_core::wire::{self, EnvFile, Framework, Status, Svc};

use crate::daemon;

pub fn run(
    home: Option<&str>,
    site: &str,
    target: &str,
    apply: bool,
    remove: bool,
    json: bool,
) -> Result<()> {
    let cfg_path = paddock_core::paths::local_config(home)?;
    let mut cfg = paddock_core::config::LocalConfig::load(&cfg_path)?;
    paddock_core::plugin::Store::new(&paddock_core::paths::paddock_dir(home)?)
        .add_services(&mut cfg.services.custom);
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
    let layout = paddock_core::wordpress::detect(&dir);
    if remove {
        let Some(layout) = layout else {
            bail!("`{name}` is not a WordPress site")
        };
        return wp_remove(home, &name, fw, &layout, json);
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
    if let (true, Some(l)) = (targets.contains(&wire::Target::Wordpress), &layout) {
        // A WordPress dev site is served over https (mixed-content free): its URLs say so,
        // and an apply makes the site secure to match.
        wire::wordpress_plan(&mut plan, fw, l, &format!("https://{}", resolved.host()));
    }
    let changes = wire::diff(&env, &plan.keys);
    let pending = changes
        .iter()
        .filter(|c| c.status != Status::Unchanged)
        .count();

    let mut applied = false;
    let mut backup = None;
    let wp = match (&layout, fw) {
        (Some(l), Framework::WordPress) => wp_config_step(home, &name, l, &plan, apply)?,
        _ => None,
    };
    let mail_plugin = match (&layout, plan.wp_mail_port) {
        (Some(l), Some(port)) => Some(wp_mail_step(l, &name, port, apply)?),
        _ => None,
    };
    if let (true, Some(l)) = (apply && plan.wp_cron, &layout) {
        let notes = wp_daemon_steps(home, &name, l, resolved.secure);
        plan.notes.extend(notes);
    }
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
        let mut v = serde_json::json!({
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
        // WordPress extras; absent for every other site so its output keeps its shape.
        if let Some(w) = &wp {
            v["wp_config"] =
                serde_json::json!({"file": w.file, "written": w.written, "backup": w.backup});
        }
        if let Some(m) = &mail_plugin {
            v["mu_plugin"] = serde_json::json!(m);
        }
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }

    println!("{} ({}) -> {}", name, fw.label(), env_path.display());
    if text.is_none() && fw != Framework::WordPress {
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
    if let Some(w) = &wp {
        println!(
            "{} {}:",
            if w.written {
                "Wrote to"
            } else {
                "Would write to"
            },
            w.file.display()
        );
        for (k, v) in &plan.wp_constants {
            let shown = if wire::is_secret_key(k) {
                wire::mask(k, v)
            } else {
                v.clone()
            };
            println!(
                "  define( '{k}', {} );",
                paddock_core::wordpress::php_literal(k, &shown)
            );
        }
        if let Some(b) = &w.backup {
            println!("  (original kept at {})", b.display());
        }
    }
    if let Some(m) = &mail_plugin {
        println!("{m}");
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
    if changes.is_empty() && plan.wp_constants.is_empty() && mail_plugin.is_none() {
        println!("Nothing to wire.");
    } else if wp.is_some() || mail_plugin.is_some() {
        println!(
            "{}",
            if apply {
                "Done."
            } else {
                "Dry run: re-run with --apply to write wp-config.php and the mu-plugin."
            }
        );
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
                secrets: paddock_core::secrets::of(None, &s.name),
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

/// What the wp-config step did (or would do).
struct WpConfigStep {
    file: std::path::PathBuf,
    written: bool,
    backup: Option<std::path::PathBuf>,
}

/// Put the plan's constants into `wp-config.php` as the managed block.
fn wp_config_step(
    home: Option<&str>,
    site: &str,
    layout: &paddock_core::wordpress::Layout,
    plan: &wire::Plan,
    apply: bool,
) -> Result<Option<WpConfigStep>> {
    if plan.wp_constants.is_empty() {
        return Ok(None);
    }
    let file = layout.config.clone();
    let text = std::fs::read_to_string(&file).with_context(|| {
        format!(
            "reading {} (no wp-config.php yet? run `wp config create`, or `paddock new wordpress`)",
            file.display()
        )
    })?;
    let updated = paddock_core::wordpress::apply_block(&text, &plan.wp_constants)
        .map_err(|e| anyhow::anyhow!(e))?;
    if !apply {
        return Ok(Some(WpConfigStep {
            file,
            written: false,
            backup: None,
        }));
    }
    let mut backup = None;
    if updated != text {
        // Not next to wp-config.php: for a classic site that is the docroot, and a
        // `.bak` there would be served (and shared) as plain text, secrets and all.
        let dir = paddock_core::paths::state_dir(home)?.join("wire-backups");
        std::fs::create_dir_all(&dir)?;
        let bak = dir.join(format!("{site}-wp-config.php.bak"));
        backup_private(&file, &bak)?;
        backup = Some(bak);
        write_preserving_mode(&file, updated.as_bytes())?;
    }
    Ok(Some(WpConfigStep {
        file,
        written: true,
        backup,
    }))
}

fn wp_mail_step(
    layout: &paddock_core::wordpress::Layout,
    site: &str,
    port: u16,
    apply: bool,
) -> Result<String> {
    let path = layout.mu_plugin();
    if !apply {
        return Ok(format!(
            "Would install {} (wp_mail -> the catcher on 127.0.0.1:{port})",
            path.display()
        ));
    }
    paddock_core::wordpress::install_mu_plugin(layout, site, port)
        .map_err(|e| anyhow::anyhow!(e))?;
    Ok(format!(
        "Installed {} (wp_mail -> the catcher on 127.0.0.1:{port})",
        path.display()
    ))
}

/// What a WordPress apply asks of the daemon: the scheduler (WP's own cron is now
/// off, so without it nothing scheduled ever runs) and, for subdomain networks,
/// wildcard domains. Failures come back as notes, loudly, not as errors: the
/// files are already written.
fn wp_daemon_steps(
    home: Option<&str>,
    site: &str,
    layout: &paddock_core::wordpress::Layout,
    secure: bool,
) -> Vec<String> {
    let mut notes = Vec::new();
    let mut ask = |req: Request, what: &str, fail: &str| match daemon::call(req, home) {
        Ok(Response::Error { message }) => notes.push(format!("{fail}: {message}")),
        Ok(_) => notes.push(what.to_string()),
        Err(e) => notes.push(format!("{fail}: daemon not reachable ({e})")),
    };
    if !secure {
        ask(
            Request::Secure {
                name: site.into(),
                secure: true,
            },
            "site secured: https://<site>.test now serves WordPress without mixed content",
            "WARNING: WP_HOME says https but the site is not secured (`paddock secure <site>`)",
        );
    }
    ask(
        Request::ScheduleCtl { site: site.into(), action: "on".into() },
        "scheduler on: Paddock runs WordPress cron events every minute (see the Cron monitor)",
        "WARNING: DISABLE_WP_CRON is set but the scheduler is NOT on, so scheduled posts and plugin jobs will not run. Run `paddock schedule on` for this site",
    );
    if layout.multisite == paddock_core::wordpress::Multisite::Subdomain {
        ask(
            Request::Domains { action: "wildcard".into(), site: Some(site.into()), name: Some("on".into()) },
            "wildcard domains on: *.<site> reaches this site",
            "WARNING: could not turn on wildcard domains for the subdomain network (`paddock domains wildcard <site> on`)",
        );
    }
    notes
}

/// `--remove`: take the block and the mu-plugin back out.
fn wp_remove(
    home: Option<&str>,
    site: &str,
    fw: Framework,
    layout: &paddock_core::wordpress::Layout,
    json: bool,
) -> Result<()> {
    let mut did = Vec::new();
    if fw == Framework::WordPress {
        if let Ok(text) = std::fs::read_to_string(&layout.config) {
            if paddock_core::wordpress::has_block(&text) || text.contains("// [paddock] ") {
                let dir = paddock_core::paths::state_dir(home)?.join("wire-backups");
                std::fs::create_dir_all(&dir)?;
                backup_private(
                    &layout.config,
                    &dir.join(format!("{site}-wp-config.php.bak")),
                )?;
                write_preserving_mode(
                    &layout.config,
                    paddock_core::wordpress::remove_block(&text).as_bytes(),
                )?;
                did.push(format!(
                    "removed Paddock's block from {}",
                    layout.config.display()
                ));
            }
        }
    } else {
        did.push("Bedrock keeps its settings in .env: remove the keys `paddock wire` added there yourself".into());
    }
    if paddock_core::wordpress::remove_mu_plugin(layout) {
        did.push(format!("deleted {}", layout.mu_plugin().display()));
    }
    if did.is_empty() {
        did.push("nothing of Paddock's was installed".into());
    }
    if json {
        println!("{}", serde_json::json!({"site": site, "removed": did}));
    } else {
        for d in &did {
            println!("{d}");
        }
    }
    Ok(())
}
