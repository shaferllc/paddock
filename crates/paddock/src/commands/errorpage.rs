//! `paddock errorpage` — opt a site out of (or back into) the proxy's error page.
//!
//! The file (`~/.paddock/errorpage-off.json`) is the interface: the daemon re-reads it when it
//! changes. The global switch is `PADDOCK_ERRORPAGE=0` in the daemon's environment.

use anyhow::{bail, Result};
use paddock_core::errorpage;

use crate::cli::ErrorpageCmd;

pub fn run(home: Option<&str>, cmd: ErrorpageCmd, json: bool) -> Result<()> {
    let path = errorpage::path(home)?;
    let mut off = errorpage::load(&path);
    let (site, disable) = match cmd {
        ErrorpageCmd::Status => {
            if json {
                println!("{}", serde_json::to_string_pretty(&off)?);
            } else if off.is_empty() {
                println!("the error page is on for every site (`paddock errorpage off <site>` to opt one out)");
            } else {
                println!("error page off for:");
                for s in &off {
                    println!("{s}");
                }
            }
            return Ok(());
        }
        ErrorpageCmd::Off { site } => (site, true),
        ErrorpageCmd::On { site } => (site, false),
    };
    let site = super::reverb::resolve_site(home, site)?;
    if errorpage::set(&mut off, &site, disable).map_err(anyhow::Error::msg)? {
        errorpage::save(&off, &path)?;
    } else if !disable {
        bail!("{site}: the error page was not off");
    }
    if disable {
        println!("✓ {site}: error page off (global switch: PADDOCK_ERRORPAGE=0 in the daemon's environment)");
    } else {
        println!("✓ {site}: error page on");
    }
    Ok(())
}
