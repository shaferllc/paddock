//! Sites with the proxy-injected debug bar turned on (`paddock debugbar on <site>`).
//!
//! One small file, `~/.paddock/debugbar.json` (a JSON array of site names). The CLI writes it
//! and the daemon re-reads it when its mtime changes, so no IPC and no restart.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::error::Result;

const MAX_SITES: usize = 500;

pub fn path(override_home: Option<&str>) -> Result<PathBuf> {
    Ok(crate::paths::paddock_dir(override_home)?.join("debugbar.json"))
}

/// The same kind of file for `paddock browser-logs`.
pub fn browser_logs_path(override_home: Option<&str>) -> Result<PathBuf> {
    Ok(crate::paths::paddock_dir(override_home)?.join("browser-logs.json"))
}

pub fn load(p: &Path) -> BTreeSet<String> {
    std::fs::read(p)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save(set: &BTreeSet<String>, p: &Path) -> Result<()> {
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    crate::config::atomic_write(
        p,
        serde_json::to_string_pretty(set)
            .unwrap_or_default()
            .as_bytes(),
    )
}

/// Site names are lowercase DNS-ish labels; anything else is refused.
pub fn valid_site(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && s.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        })
}

/// Turn a site on or off; returns whether anything changed.
pub fn set(
    sites: &mut BTreeSet<String>,
    site: &str,
    on: bool,
) -> std::result::Result<bool, String> {
    let site = site.to_lowercase();
    if !valid_site(&site) {
        return Err(format!("invalid site name `{site}`"));
    }
    if on && !sites.contains(&site) && sites.len() >= MAX_SITES {
        return Err(format!("too many sites (max {MAX_SITES})"));
    }
    Ok(if on {
        sites.insert(site)
    } else {
        sites.remove(&site)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_validates_and_reports_changes() {
        let mut s = BTreeSet::new();
        assert_eq!(set(&mut s, "Shop", true), Ok(true));
        assert_eq!(set(&mut s, "shop", true), Ok(false));
        assert!(set(&mut s, "a/b", true).is_err());
        assert!(set(&mut s, "", true).is_err());
        assert_eq!(set(&mut s, "shop", false), Ok(true));
        assert_eq!(set(&mut s, "shop", false), Ok(false));
    }

    #[test]
    fn round_trips_and_junk_loads_empty() {
        let p = std::env::temp_dir().join(format!("paddock-debugbar-{}.json", std::process::id()));
        let s: BTreeSet<String> = ["a".to_string(), "b".to_string()].into();
        save(&s, &p).unwrap();
        assert_eq!(load(&p), s);
        std::fs::write(&p, "{not json").unwrap();
        assert!(load(&p).is_empty());
        let _ = std::fs::remove_file(&p);
        assert!(load(&p).is_empty());
    }
}
