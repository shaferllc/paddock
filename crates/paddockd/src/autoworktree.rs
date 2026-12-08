//! `paddock worktree auto on <site>`: a `git worktree add` made by hand (or by
//! an agent) is noticed, linked as `<branch>.<site>`, and given the workers the
//! parent has switched on. Off unless a site opted in, and only worktrees that
//! appear afterwards.
//!
//! git is never run here: `.git/worktrees/*` are read as plain files. A
//! `[workers]` command from the new checkout still waits for approval, since the
//! worktree is a folder nobody has approved.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use paddock_core::workers::{load_json, save_json};
use paddock_core::worktree;
use serde::{Deserialize, Serialize};

use crate::server::DaemonState;

const TICK: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
    parent: String,
    /// The site serving it; empty for one that existed before opting in.
    #[serde(default)]
    site: String,
    /// Paddock linked it, so Paddock unlinks it when the worktree is removed.
    #[serde(default)]
    linked: bool,
    #[serde(default)]
    started: bool,
}

/// Worktree folder -> what was done about it.
type Seen = BTreeMap<PathBuf, Entry>;

/// One writer at a time: the watcher and `worktree auto on`.
static LOCK: Mutex<()> = Mutex::new(());

fn file() -> Option<PathBuf> {
    Some(
        paddock_core::paths::state_dir(None)
            .ok()?
            .join("worktree-auto.json"),
    )
}

fn load() -> Seen {
    file().map(|f| load_json(&f)).unwrap_or_default()
}

fn save(seen: &Seen) {
    if let Some(f) = file() {
        if let Err(e) = save_json(&f, seen) {
            tracing::warn!(error = %e, "could not save worktree state");
        }
    }
}

/// Opting in: what is already there stays as it is.
pub fn remember_existing(parent: &str, root: &Path) {
    let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut seen = load();
    for (path, _) in worktree::linked_on_disk(root) {
        seen.entry(path).or_insert(Entry {
            parent: parent.into(),
            site: String::new(),
            linked: false,
            started: true,
        });
    }
    save(&seen);
}

/// Dependencies installed and configured, so a worker would not just crash.
fn ready(dir: &Path) -> bool {
    let has = |f: &str| dir.join(f).exists();
    (!has("composer.json") || has("vendor/autoload.php")) && (!has("artisan") || has(".env"))
}

pub async fn watch(state: DaemonState) {
    loop {
        tokio::time::sleep(TICK).await;
        tick(&state).await;
    }
}

async fn tick(state: &DaemonState) {
    let (parents, sites) = state.registry.lock().await.worktree_auto_view();
    let before = {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        load()
    };
    if parents.is_empty() && before.is_empty() {
        return;
    }
    let mut seen = before.clone();
    // Paddock's own `worktree add` lives here and links itself.
    let own = paddock_core::paths::paddock_dir(None)
        .ok()
        .map(|d| d.join("worktrees"))
        .and_then(|d| d.canonicalize().ok());

    // Gone: stop what was started and unlink what was linked.
    let gone: Vec<PathBuf> = seen
        .keys()
        .filter(|p| !p.join(".git").exists())
        .cloned()
        .collect();
    for path in gone {
        let Some(e) = seen.remove(&path) else {
            continue;
        };
        if e.linked {
            crate::queue::set_enabled(&e.site, false);
            crate::schedule::set_enabled(&e.site, false);
            crate::siteworkers::forget(&e.site);
            let mut reg = state.registry.lock().await;
            // Only if the name still means this folder.
            if reg.site_root(&e.site).is_some_and(|r| r == path) {
                if let Err(err) = reg.unlink(&e.site) {
                    tracing::warn!(site = %e.site, error = %err, "could not unlink a removed worktree");
                }
            }
        }
    }

    for (parent, root) in &parents {
        for (path, branch) in worktree::linked_on_disk(root) {
            if seen.contains_key(&path) || own.as_deref().is_some_and(|o| path.starts_with(o)) {
                continue;
            }
            let existing = sites
                .iter()
                .find(|(_, p)| p == &path)
                .map(|(n, _)| n.clone());
            let linked = existing.is_none();
            let name = existing.unwrap_or_else(|| worktree::site_name(&branch, parent));
            if linked {
                if sites.iter().any(|(n, _)| n == &name) {
                    continue; // another branch with the same slug has the name
                }
                let mut reg = state.registry.lock().await;
                if let Err(e) = reg.link_worktree(parent, &name, &path) {
                    tracing::warn!(site = %name, error = %e, "could not link a new worktree");
                    continue;
                }
                tracing::info!(site = %name, parent = %parent, "linked a new git worktree");
            }
            seen.insert(
                path,
                Entry {
                    parent: parent.clone(),
                    site: name,
                    linked,
                    started: false,
                },
            );
        }
    }

    for (path, e) in seen.iter_mut() {
        if e.started || !parents.iter().any(|p| p.0 == e.parent) || !ready(path) {
            continue;
        }
        e.started = true;
        if crate::queue::is_enabled(&e.parent) {
            crate::queue::set_enabled(&e.site, true);
        }
        if crate::schedule::is_enabled(&e.parent) {
            crate::schedule::set_enabled(&e.site, true);
        }
        crate::siteworkers::copy(&e.parent, &e.site);
    }

    let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // Keep anything `remember_existing` added while we were working.
    for (path, e) in load() {
        if !before.contains_key(&path) {
            seen.entry(path).or_insert(e);
        }
    }
    save(&seen);
}
