//! Trust store for a project's `paddock-tinker-driver.php`.
//!
//! The file is repository-controlled code, so it is never executed by
//! detection, `auto`, completion or listing. It loads only for an explicit
//! `custom` driver, and only when the user ran `paddock tinker trust` and the
//! file still hashes to what they approved.
//! Store: `~/.paddock/tinker/trusted.json` (canonical project path -> sha256).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::snapshot::sha256_hex;
use crate::{CoreError, Result};

pub const DRIVER_FILE: &str = "paddock-tinker-driver.php";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// No driver file in the project.
    Absent,
    /// File exists, never approved (or approval was removed).
    Untrusted,
    /// File exists but changed since it was approved.
    Changed,
    Trusted,
}

fn store_path(home: Option<&str>) -> Result<PathBuf> {
    Ok(super::dir(home)?.join("trusted.json"))
}

fn key(project: &Path) -> String {
    fs::canonicalize(project)
        .unwrap_or_else(|_| project.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn load(p: &Path) -> BTreeMap<String, String> {
    fs::read_to_string(p)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save(p: &Path, m: &BTreeMap<String, String>) -> Result<()> {
    if let Some(d) = p.parent() {
        fs::create_dir_all(d).map_err(|source| CoreError::Io {
            path: d.to_path_buf(),
            source,
        })?;
    }
    fs::write(p, serde_json::to_string_pretty(m)? + "\n").map_err(|source| CoreError::Io {
        path: p.to_path_buf(),
        source,
    })
}

pub fn file_hash(project: &Path) -> Option<String> {
    fs::read(project.join(DRIVER_FILE))
        .ok()
        .map(|b| sha256_hex(&b))
}

pub fn state(home: Option<&str>, project: &Path) -> State {
    state_in(&store_path(home).unwrap_or_default(), project)
}

pub fn state_in(store: &Path, project: &Path) -> State {
    let Some(hash) = file_hash(project) else {
        return State::Absent;
    };
    match load(store).get(&key(project)) {
        None => State::Untrusted,
        Some(h) if *h == hash => State::Trusted,
        Some(_) => State::Changed,
    }
}

pub fn is_trusted(home: Option<&str>, project: &Path) -> bool {
    state(home, project) == State::Trusted
}

/// Approve the file as it is now. Only the CLI's explicit `trust` command calls this.
pub fn trust(home: Option<&str>, project: &Path) -> Result<()> {
    trust_in(&store_path(home)?, project)
}

pub fn trust_in(store: &Path, project: &Path) -> Result<()> {
    let hash = file_hash(project)
        .ok_or_else(|| CoreError::Message(format!("no {DRIVER_FILE} in {}", project.display())))?;
    let mut m = load(store);
    m.insert(key(project), hash);
    save(store, &m)
}

/// Whether Tinker may run this project's code in languages other than PHP
/// (framework boot, imports, build scripts). Set only by `paddock tinker trust`.
pub fn project_trusted(home: Option<&str>, project: &Path) -> bool {
    store_path(home).is_ok_and(|s| load(&s).contains_key(&project_key(project)))
}

fn project_key(project: &Path) -> String {
    format!("project:{}", key(project))
}

pub fn trust_project(home: Option<&str>, project: &Path) -> Result<()> {
    let store = store_path(home)?;
    let mut m = load(&store);
    m.insert(project_key(project), "trusted".into());
    save(&store, &m)
}

pub fn untrust(home: Option<&str>, project: &Path) -> Result<bool> {
    untrust_in(&store_path(home)?, project)
}

pub fn untrust_in(store: &Path, project: &Path) -> Result<bool> {
    let mut m = load(store);
    let driver = m.remove(&key(project)).is_some();
    let had = m.remove(&project_key(project)).is_some() || driver;
    if had {
        save(store, &m)?;
    }
    Ok(had)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(name: &str) -> (PathBuf, PathBuf) {
        let d = std::env::temp_dir().join(format!("paddock-trust-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        (d.join("trusted.json"), d)
    }

    #[test]
    fn lifecycle_and_revocation_on_edit() {
        let (store, proj) = setup("life");
        assert_eq!(state_in(&store, &proj), State::Absent);
        fs::write(proj.join(DRIVER_FILE), "<?php return [];").unwrap();
        assert_eq!(state_in(&store, &proj), State::Untrusted);
        trust_in(&store, &proj).unwrap();
        assert_eq!(state_in(&store, &proj), State::Trusted);
        fs::write(proj.join(DRIVER_FILE), "<?php return [1];").unwrap();
        assert_eq!(state_in(&store, &proj), State::Changed);
        trust_in(&store, &proj).unwrap();
        assert_eq!(state_in(&store, &proj), State::Trusted);
        assert!(untrust_in(&store, &proj).unwrap());
        assert!(!untrust_in(&store, &proj).unwrap());
        assert_eq!(state_in(&store, &proj), State::Untrusted);
    }

    #[test]
    fn cannot_trust_a_missing_file() {
        let (store, proj) = setup("missing");
        assert!(trust_in(&store, &proj).is_err());
    }

    #[test]
    fn trust_is_per_project() {
        let (store, a) = setup("pa");
        let (_, b) = setup("pb");
        for p in [&a, &b] {
            fs::write(p.join(DRIVER_FILE), "<?php return [];").unwrap();
        }
        trust_in(&store, &a).unwrap();
        assert_eq!(state_in(&store, &b), State::Untrusted);
    }
}
