//! `paddock debugbar` — the proxy-injected toolbar, per site.
//!
//! The file (`~/.paddock/debugbar.json`) is the interface: the daemon re-reads it when it
//! changes, so no IPC is needed and the next page load shows (or drops) the bar.

use anyhow::{bail, Result};
use paddock_core::debugbar;

use crate::cli::DebugbarCmd;

pub fn run(home: Option<&str>, cmd: DebugbarCmd, json: bool) -> Result<()> {
    let path = debugbar::path(home)?;
    let mut sites = debugbar::load(&path);
    let (site, on) = match cmd {
        DebugbarCmd::Status => {
            if json {
                println!("{}", serde_json::to_string_pretty(&sites)?);
            } else if sites.is_empty() {
                println!("debug bar is off for every site (`paddock debugbar on <site>`)");
            } else {
                for s in &sites {
                    println!("{s}");
                }
            }
            return Ok(());
        }
        DebugbarCmd::Off { all: true, .. } => {
            debugbar::save(&Default::default(), &path)?;
            println!("✓ debug bar off for every site");
            return Ok(());
        }
        DebugbarCmd::On { site } => (site, true),
        DebugbarCmd::Off { site, .. } => (site, false),
    };
    let site = super::reverb::resolve_site(home, site)?;
    if debugbar::set(&mut sites, &site, on).map_err(anyhow::Error::msg)? {
        debugbar::save(&sites, &path)?;
    } else if !on {
        bail!("{site}: the debug bar was not on");
    }
    if on {
        println!("✓ {site}: debug bar on (HTML pages only, live on the next page load; kill-switch: `paddock debugbar off --all`)");
    } else {
        println!("✓ {site}: debug bar off");
    }
    Ok(())
}
