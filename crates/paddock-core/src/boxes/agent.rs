//! Boxes an agent makes for itself (`paddock mcp --allow-boxes`).
//!
//! The rules live here, not in the tool list: [`super::create`] and
//! [`authorize`] enforce them whatever route a call took. What only the user
//! may change (which sites are open to agents) is a file no box can reach.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::{backend, check_api_caller, list, load, root_dir, Meta};

/// Unexpired agent boxes at once, across every agent.
pub const MAX_RUNNING: usize = 3;
/// Agent boxes on disk, expired ones included.
pub const MAX_BOXES: usize = 10;
pub const CPUS: &str = "2";
pub const MEMORY: &str = "2g";
pub const DEFAULT_MINUTES: u64 = 60;
pub const MAX_MINUTES: u64 = 240;

const PREFIX: &str = "agent:";

/// The `creator` recorded on a box made by the agent session `id`.
pub fn creator(id: &str) -> Result<String> {
    if id.is_empty() || id.len() > 32 || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        bail!("not an agent id");
    }
    Ok(format!("{PREFIX}{id}"))
}

pub fn is_agent(m: &Meta) -> bool {
    m.creator.as_deref().is_some_and(|c| c.starts_with(PREFIX))
}

fn now() -> u64 {
    crate::snapshot::now_unix().max(0) as u64
}

pub fn expired(m: &Meta) -> bool {
    m.expires.is_some_and(|t| t <= now())
}

// ------------------------------------------------------------- the user's opt-in

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Site {
    /// The folder as it was when the user allowed it: re-pointing the site name
    /// elsewhere doesn't carry the permission along.
    pub root: PathBuf,
    /// The agent may also save its box's work as a branch here.
    #[serde(default)]
    pub keep: bool,
}

fn allowed_file(home: Option<&str>) -> Result<PathBuf> {
    Ok(root_dir(home)?.join("allowed.json"))
}

pub fn allowed(home: Option<&str>) -> BTreeMap<String, Site> {
    allowed_file(home)
        .ok()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Allow (`Some`) or withdraw (`None`) a site. The user's own action only.
pub fn set_allowed(home: Option<&str>, site: &str, value: Option<Site>) -> Result<()> {
    let _lock = super::lock(&root_dir(home)?.join(".allowed.lock"))?;
    let mut all = allowed(home);
    let action = match value {
        Some(mut s) => {
            s.root = s.root.canonicalize().context("the site's folder is gone")?;
            all.insert(site.into(), s);
            "allow"
        }
        None => {
            if all.remove(site).is_none() {
                bail!("agents were not allowed to use `{site}`");
            }
            "deny"
        }
    };
    std::fs::write(allowed_file(home)?, serde_json::to_vec_pretty(&all)?)?;
    audit(home, "you", action, site, "", None);
    Ok(())
}

/// The user's opt-in covering this folder, if any.
pub fn entry(home: Option<&str>, root: &Path) -> Option<Site> {
    let root = root.canonicalize().ok()?;
    allowed(home).into_values().find(|s| s.root == root)
}

// ------------------------------------------------------------------ enforcement

/// Everything an agent's new box must satisfy. Called by [`super::create`] with
/// the boxes folder locked, so two creates can't both take the last slot.
pub(super) fn check_create(home: Option<&str>, m: &Meta, pass_env: &[String]) -> Result<()> {
    let more = m.beyond_api();
    if !more.is_empty() {
        bail!("an agent's box can't have {}", more.join(", "));
    }
    if !pass_env.is_empty() {
        bail!("an agent's box gets no .env values of yours");
    }
    if m.capture.is_some() {
        bail!("an agent's box sends nothing to Paddock");
    }
    if !m.agents.is_empty() {
        bail!("an agent's box installs no agents");
    }
    if m.cpus != CPUS || m.memory != MEMORY {
        bail!("an agent's box gets {CPUS} CPUs and {MEMORY} of memory");
    }
    if m.expires.is_none_or(|t| t > now() + MAX_MINUTES * 60) {
        bail!("an agent's box lives at most {MAX_MINUTES} minutes");
    }
    if m.empty {
        if m.db.is_some() || !m.root.as_os_str().is_empty() {
            bail!("an empty box has no site and no database");
        }
    } else if entry(home, &m.root).is_none() {
        bail!(
            "agents may not use this site; its owner can allow it with `paddock box allow <site>`"
        );
    }
    let theirs: Vec<Meta> = list(home).into_iter().filter(is_agent).collect();
    if theirs.len() >= MAX_BOXES {
        bail!("there are already {MAX_BOXES} agent boxes; ask the user to discard some (`paddock box list`)");
    }
    let live = theirs.iter().filter(|b| b.expires.is_some() && !expired(b));
    if live.count() >= MAX_RUNNING {
        bail!("{MAX_RUNNING} agent boxes are already live; discard one first");
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Exec,
    Diff,
    Stop,
    Discard,
    Keep,
}

/// May the agent session `id` do this to the box `name`?
pub fn authorize(home: Option<&str>, id: &str, name: &str, action: Action) -> Result<Meta> {
    let me = creator(id)?;
    // One message for "no such box" and "not yours": nothing to enumerate.
    let m = load(home, name)
        .ok()
        .filter(|m| m.creator.as_deref() == Some(&me))
        .with_context(|| format!("you have no box named `{}`", crate::repo::printable(name)))?;
    // Stopping and deleting only ever take power away.
    if matches!(action, Action::Stop | Action::Discard) {
        return Ok(m);
    }
    check_api_caller(&m)?;
    if action == Action::Exec && expired(&m) {
        bail!("box `{name}` has expired; discard it and make a new one");
    }
    if action == Action::Keep && (m.empty || !entry(home, &m.root).is_some_and(|s| s.keep)) {
        bail!("keeping work is the user's decision: ask them to run `paddock box keep {name}`");
    }
    Ok(m)
}

/// The session is over and nothing can use its boxes again: they expire now,
/// which frees their slots, and stop. They stay on disk for the user.
pub fn end_session(home: Option<&str>, id: &str) {
    let Ok(me) = creator(id) else { return };
    for mut m in list(home) {
        if m.creator.as_deref() != Some(&me) || m.expires.is_none() {
            continue;
        }
        m.expires = Some(now());
        let saved = super::save(home, &m);
        audit(home, &me, "session-end", &m.name, "", saved.as_ref().err());
    }
    sweep(home);
}

/// Stop every agent box whose time is up. Returns the names stopped.
pub fn sweep(home: Option<&str>) -> Vec<String> {
    list(home)
        .into_iter()
        .filter(|m| is_agent(m) && expired(m))
        .filter_map(|m| {
            let be = backend(&m.backend).ok()?;
            if !be.running(&m) {
                return None;
            }
            let r = be.stop(&m);
            audit(home, "paddock", "expire", &m.name, "", r.as_ref().err());
            r.ok().map(|()| m.name)
        })
        .collect()
}

// ------------------------------------------------------------------------ audit

pub fn audit_file(home: Option<&str>) -> Result<PathBuf> {
    Ok(root_dir(home)?.join("audit.log"))
}

/// One JSON line per event, refusals included. Best effort.
pub fn audit(
    home: Option<&str>,
    actor: &str,
    action: &str,
    name: &str,
    detail: &str,
    error: Option<&anyhow::Error>,
) {
    let cut = |s: &str| s.chars().take(500).collect::<String>();
    let line = serde_json::json!({
        "time": now(), "actor": actor, "action": action, "box": cut(name),
        "detail": cut(detail), "error": error.map(|e| cut(&format!("{e:#}"))),
    });
    let _ = (|| -> Result<()> {
        std::fs::create_dir_all(root_dir(home)?)?;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(audit_file(home)?)?;
        writeln!(f, "{line}")?;
        Ok(())
    })();
}
