//! Compiled languages keep build output under `~/.paddock/tinker/build/<key>`
//! so dependencies compile once. This keeps that from growing forever: entries
//! unused for [`MAX_AGE`] go, then the least recently used until the total fits
//! [`MAX_BYTES`].

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const MAX_BYTES: u64 = 5 << 30;
const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 3600);
/// Entries touched this recently may belong to a run in progress.
const IN_USE: Duration = Duration::from_secs(3600);
/// Measuring target directories is slow, so prune at most this often.
const EVERY: Duration = Duration::from_secs(6 * 3600);

const USED: &str = ".paddock-used";
const PRUNED: &str = ".paddock-pruned";

fn age(path: &Path, now: SystemTime) -> Option<Duration> {
    let at = fs::metadata(path).ok()?.modified().ok()?;
    Some(now.duration_since(at).unwrap_or_default())
}

/// The build directory for `key`, marked as used; prunes the others when due.
pub(super) fn dir(home: Option<&str>, key: &str) -> anyhow::Result<PathBuf> {
    let root = super::dir(home)?.join("build");
    let dir = root.join(key);
    fs::create_dir_all(&dir)?;
    let _ = fs::write(dir.join(USED), "");
    let now = SystemTime::now();
    if age(&root.join(PRUNED), now).is_none_or(|a| a >= EVERY) {
        let _ = fs::write(root.join(PRUNED), "");
        prune(&root, key, now, MAX_BYTES);
    }
    Ok(dir)
}

fn size(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.metadata() {
            // `DirEntry::metadata` does not follow links.
            Ok(m) if m.is_dir() => size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

fn prune(root: &Path, keep: &str, now: SystemTime, max_bytes: u64) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut kept: Vec<(Duration, u64, PathBuf)> = Vec::new();
    let mut total = 0;
    for e in entries.flatten() {
        let path = e.path();
        if !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let idle = age(&path.join(USED), now)
            .or_else(|| age(&path, now))
            .unwrap_or_default();
        let current = e.file_name() == keep || idle < IN_USE;
        if !current && idle > MAX_AGE {
            let _ = fs::remove_dir_all(&path);
            continue;
        }
        let bytes = size(&path);
        total += bytes;
        if !current {
            kept.push((idle, bytes, path));
        }
    }
    kept.sort_by_key(|k| std::cmp::Reverse(k.0));
    for (_, bytes, path) in kept {
        if total <= max_bytes {
            break;
        }
        if fs::remove_dir_all(&path).is_ok() {
            total -= bytes;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_then_largest_total_goes_and_the_current_one_stays() {
        let root = std::env::temp_dir().join(format!("pd-build-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now = SystemTime::now();
        let hours = |h: u64| now - Duration::from_secs(h * 3600);
        for (name, idle) in [
            ("current", 2000),
            ("stale", 2000),
            ("older", 48),
            ("newer", 2),
        ] {
            let d = root.join(name);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("blob"), [0u8; 100]).unwrap();
            let used = fs::File::create(d.join(USED)).unwrap();
            used.set_modified(hours(idle)).unwrap();
        }
        prune(&root, "current", now, 250);
        let there = |n: &str| root.join(n).exists();
        assert!(there("current") && there("newer"));
        assert!(!there("stale") && !there("older"));
        fs::remove_dir_all(&root).unwrap();
    }
}
