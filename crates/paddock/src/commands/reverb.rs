//! `paddock reverb` — Laravel Reverb per site.
//!
//! The daemon runs `reverb:start` (lazily, supervised, on the site's pinned PHP),
//! routes the site's `/app` websocket and `/apps` API to it, and keeps the
//! `REVERB_*` settings in `.env`. This is the front for that.

use std::path::Path;

use anyhow::Result;
use paddock_core::ipc::{Request, Response, ReverbInfo, SiteInfo};

use crate::daemon;

fn infos(home: Option<&str>) -> Result<Vec<ReverbInfo>> {
    match daemon::call(Request::ReverbStatus, home)? {
        Response::Reverb { sites } => Ok(sites),
        Response::Error { message } => anyhow::bail!("{message}"),
        _ => anyhow::bail!("unexpected daemon response"),
    }
}

/// The site named, or the one whose project contains the current directory.
pub(crate) fn resolve_site(home: Option<&str>, site: Option<String>) -> Result<String> {
    if let Some(s) = site {
        return Ok(s.to_lowercase());
    }
    let cwd = std::env::current_dir()?;
    let Response::Sites { sites, .. } = daemon::call(Request::ListSites, home)? else {
        anyhow::bail!("unexpected daemon response");
    };
    pick_by_cwd(&sites, &cwd)
        .ok_or_else(|| anyhow::anyhow!("not inside a linked site — pass the site name"))
}

fn pick_by_cwd(sites: &[SiteInfo], cwd: &Path) -> Option<String> {
    sites
        .iter()
        .filter(|s| s.source != "proxy" && !s.path.is_empty() && cwd.starts_with(&s.path))
        .max_by_key(|s| s.path.len())
        .map(|s| s.name.clone())
}

/// `paddock reverb [status] [site]`.
pub fn status(home: Option<&str>, site: Option<String>, json: bool) -> Result<()> {
    let mut all = infos(home)?;
    if let Some(site) = site.map(|s| s.to_lowercase()) {
        all.retain(|i| i.site == site);
        if all.is_empty() {
            anyhow::bail!("`{site}` has no Reverb support or isn't linked (laravel/reverb isn't installed there).");
        }
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "sites": all }))?
        );
        return Ok(());
    }
    if all.is_empty() {
        println!("No site can run Reverb. Install it in a Laravel app with `php artisan install:broadcasting`,");
        println!("then `paddock reverb on <site>`.");
        return Ok(());
    }
    for i in &all {
        let state = match (i.enabled, i.running) {
            (false, _) => "off",
            (true, true) => "running",
            (true, false) => "on (starts on first connection)",
        };
        println!("{:<20} {state}", i.site);
        if i.enabled {
            if let Some(p) = i.port {
                println!("  {}  →  127.0.0.1:{p}", i.url);
            }
            if !i.credentials {
                println!(
                    "  .env is missing REVERB_APP_ID/KEY/SECRET — run `paddock reverb on {}`",
                    i.site
                );
            }
        }
        if let Some(d) = &i.detail {
            println!("  {d}");
        }
    }
    Ok(())
}

fn mutate(home: Option<&str>, request: Request, site: &str, json: bool) -> Result<()> {
    match daemon::call(request, home)? {
        Response::Message { text } => {
            if json {
                let state = infos(home)?.into_iter().find(|i| i.site == site);
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &serde_json::json!({ "ok": true, "message": text, "reverb": state })
                    )?
                );
            } else {
                println!("✓ {text}");
            }
            Ok(())
        }
        Response::Error { message } => anyhow::bail!("{message}"),
        _ => anyhow::bail!("unexpected daemon response"),
    }
}

pub fn on(home: Option<&str>, site: Option<String>, json: bool) -> Result<()> {
    let site = resolve_site(home, site)?;
    mutate(
        home,
        Request::SetReverb {
            site: site.clone(),
            on: true,
        },
        &site,
        json,
    )
}

pub fn off(home: Option<&str>, site: Option<String>, json: bool) -> Result<()> {
    let site = resolve_site(home, site)?;
    mutate(
        home,
        Request::SetReverb {
            site: site.clone(),
            on: false,
        },
        &site,
        json,
    )
}

pub fn restart(home: Option<&str>, site: Option<String>, json: bool) -> Result<()> {
    let site = resolve_site(home, site)?;
    mutate(
        home,
        Request::RestartReverb { site: site.clone() },
        &site,
        json,
    )
}

/// `paddock reverb logs [site]`.
pub fn logs(home: Option<&str>, site: Option<String>, lines: usize, follow: bool) -> Result<()> {
    let site = resolve_site(home, site)?;
    let info = infos(home)?
        .into_iter()
        .find(|i| i.site == site)
        .ok_or_else(|| anyhow::anyhow!("`{site}` has no Reverb. See `paddock reverb`."))?;
    crate::commands::tail_log(
        Path::new(&info.log),
        lines,
        follow,
        &format!("{site}'s Reverb server"),
    )
}
