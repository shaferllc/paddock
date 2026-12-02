//! `paddock env` — named per-site environment profiles.
//!
//! `paddock env use <profile> [site]` plans the verbs needed (pure, in
//! `paddock_core::envprofile`) and runs them through the same handlers as
//! `paddock use`, `paddock xdebug`, `paddock profile` and `paddock preload`.
//! Planning reads `config.toml` directly, so `--dry-run` works without a daemon.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use paddock_core::config::LocalConfig;
use paddock_core::envprofile::{self, EnvProfile, Plan, SiteState, Step};
use paddock_core::ipc::{Request, Response};

use crate::daemon;

fn load(home: Option<&str>) -> Result<LocalConfig> {
    let path = paddock_core::paths::local_config(home)?;
    Ok(LocalConfig::load(&path)?)
}

/// The project's existing preload script, preferring the current name.
fn existing_script(dir: &Path) -> Option<String> {
    ["paddock-preload.php", "dpl-preload.php"]
        .into_iter()
        .find(|n| dir.join(n).is_file())
        .map(str::to_string)
}

fn state_of(cfg: &LocalConfig, name: &str) -> Option<(SiteState, Option<String>)> {
    let site = paddock_core::sites::resolve_one(cfg, name)?;
    let preload = cfg
        .links
        .get(name)
        .and_then(|l| l.preload.as_ref())
        .map(|p| p.to_string_lossy().into_owned());
    Some((
        SiteState {
            xdebug: site.xdebug.as_str().to_string(),
            profile: site.profile,
            preload,
            php: site.php,
        },
        existing_script(&site.path),
    ))
}

/// `site -> (profile, still_matches)` for `paddock sites --json`.
pub fn site_profiles(home: Option<&str>) -> BTreeMap<String, (String, bool)> {
    let Ok(cfg) = load(home) else {
        return BTreeMap::new();
    };
    let profiles = envprofile::all(&cfg.env_profiles);
    cfg.site_env_profile
        .iter()
        .filter_map(|(site, name)| {
            let prof = profiles.get(name)?;
            let (state, script) = state_of(&cfg, site)?;
            let matches = envprofile::plan(prof, &state, script.as_deref())
                .steps
                .is_empty();
            Some((site.clone(), (name.clone(), matches)))
        })
        .collect()
}

pub fn list(home: Option<&str>, json: bool) -> Result<()> {
    let cfg = load(home)?;
    let profiles = envprofile::all(&cfg.env_profiles);
    let builtins = envprofile::builtin();
    let current = site_profiles(home);

    if json {
        let rows: Vec<_> = profiles
            .iter()
            .map(|(name, p)| {
                let mut v = serde_json::to_value(p).unwrap_or_default();
                v["name"] = name.clone().into();
                v["builtin"] = (builtins.get(name) == Some(p)).into();
                v
            })
            .collect();
        let sites: Vec<_> = current
            .iter()
            .map(|(s, (p, ok))| serde_json::json!({"site": s, "profile": p, "matches": ok}))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({"profiles": rows, "sites": sites}))?
        );
        return Ok(());
    }

    let describe = |p: &EnvProfile| {
        let mut parts = Vec::new();
        if let Some(v) = &p.php {
            parts.push(format!("php {v}"));
        }
        if let Some(v) = &p.xdebug {
            parts.push(format!("xdebug {v}"));
        }
        if let Some(v) = p.profile {
            parts.push(format!("profiler {}", if v { "on" } else { "off" }));
        }
        if let Some(v) = p.preload {
            parts.push(format!("preload {}", if v { "on" } else { "off" }));
        }
        parts.join(", ")
    };
    for (name, p) in &profiles {
        println!("{name:<10} {}", describe(p));
    }
    if !current.is_empty() {
        println!();
        for (site, (name, ok)) in &current {
            println!(
                "{site:<20} {name}{}",
                if *ok { "" } else { "  (changed since)" }
            );
        }
    }
    println!("\nApply one with `paddock env use <profile> [site]`. Define your own under [env_profiles.<name>] in config.toml.");
    Ok(())
}

/// Plan (and unless `dry_run`, apply) a profile to a site.
pub fn use_profile(
    home: Option<&str>,
    profile: String,
    site: Option<String>,
    dry_run: bool,
    json: bool,
) -> Result<()> {
    let cfg = load(home)?;
    let name = profile.to_lowercase();
    let profiles = envprofile::all(&cfg.env_profiles);
    let prof = profiles.get(&name).with_context(|| {
        format!(
            "no environment profile named {name}. Available: {}",
            profiles.keys().cloned().collect::<Vec<_>>().join(", ")
        )
    })?;

    let site = match site {
        Some(s) => s.to_lowercase(),
        None => std::env::current_dir()?
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_lowercase)
            .context("could not derive a site name from the current directory")?,
    };
    let (state, script) = state_of(&cfg, &site)
        .with_context(|| format!("no local site named {site}. See `paddock sites`."))?;
    if !cfg.links.contains_key(&site) {
        anyhow::bail!(
            "{site} is a parked site. Profiles apply to linked sites only — `paddock link` it first."
        );
    }

    let Plan { steps, warnings } = envprofile::plan(prof, &state, script.as_deref());

    if json {
        let steps_json: Vec<_> = steps
            .iter()
            .map(|s| {
                let mut v = serde_json::to_value(s).unwrap_or_default();
                v["argv"] = s.argv(&site).into();
                v
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "site": site, "profile": name, "dry_run": dry_run,
                "steps": steps_json, "warnings": warnings,
            }))?
        );
    } else {
        for w in &warnings {
            println!("note: {w}");
        }
        if dry_run {
            if steps.is_empty() {
                println!("{site} already matches `{name}`.");
            }
            for s in &steps {
                println!("would run: {}", s.argv(&site).join(" "));
            }
        }
    }
    if dry_run {
        return Ok(());
    }

    for step in &steps {
        if !json {
            println!("$ {}", step.argv(&site).join(" "));
        }
        match step {
            Step::UsePhp { version } => {
                crate::commands::local::use_php(home, version.clone(), Some(site.clone()), false)?
            }
            Step::Xdebug { mode } => {
                crate::commands::xdebug::set_mode(home, mode, Some(site.clone()))?
            }
            Step::Profile { on } => crate::commands::profile::set(home, site.clone(), *on)?,
            Step::Preload { script } => {
                crate::commands::preload::set(home, site.clone(), script.clone())?
            }
        }
    }

    // Bookkeeping last, so a failed step doesn't leave a profile recorded that
    // was never reached. An older daemon that doesn't know the verb only loses
    // the label, not the settings.
    let recorded = daemon::call(
        Request::SetEnvProfile {
            site: site.clone(),
            profile: Some(name.clone()),
        },
        home,
    );
    let problem = match recorded {
        Ok(Response::Error { message }) => Some(message),
        Err(e) => Some(e.to_string()),
        Ok(_) => None,
    };
    if let Some(m) = problem {
        eprintln!(
            "note: applied, but couldn't record the profile ({m}). \
             Restart the daemon to pick up this version."
        );
    }
    if !json {
        println!("{site} is now on `{name}`.");
    }
    Ok(())
}
