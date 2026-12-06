//! Sites that opted out of the proxy's error page (`paddock errorpage off <site>`).
//!
//! Same storage as the debug bar's list (a JSON array of names in `~/.paddock/errorpage-off.json`),
//! with the opposite meaning: a listed site is NOT given the page.

use std::path::PathBuf;

use crate::error::Result;

pub use crate::debugbar::{load, save, set, valid_site};

pub fn path(override_home: Option<&str>) -> Result<PathBuf> {
    Ok(crate::paths::paddock_dir(override_home)?.join("errorpage-off.json"))
}
