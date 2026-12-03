//! Cached "ask a binary its version" probes.
//!
//! Spawning `php`, `node`, `go` or `rustc` just to read a version costs
//! 50-400 ms each, and the CLI/daemon do it dozens of times per screen. The
//! answer only changes when the binary does, so cache it on disk keyed on the
//! resolved path, its mtime and size, and the arguments.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

fn cache_file() -> Option<PathBuf> {
    crate::paths::state_dir(None)
        .ok()
        .map(|d| d.join("probe-cache.json"))
}

fn stamp(bin: &Path, args: &[&str]) -> Option<String> {
    let real = std::fs::canonicalize(bin).ok()?;
    let meta = std::fs::metadata(&real).ok()?;
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(format!(
        "{}|{mtime}|{}|{}",
        real.display(),
        meta.len(),
        args.join(" ")
    ))
}

/// Stdout of `bin args…` when it exits 0, from the cache when the binary is
/// unchanged. Failures are never cached.
pub fn output(bin: &Path, args: &[&str]) -> Option<String> {
    let key = stamp(bin, args);
    let file = cache_file();
    let mut cache: BTreeMap<String, String> = file
        .as_ref()
        .and_then(|f| std::fs::read(f).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    if let Some(hit) = key.as_ref().and_then(|k| cache.get(k)) {
        return Some(hit.clone());
    }
    let out = Command::new(bin)
        .args(args)
        .env_remove("PHP_INI_SCAN_DIR")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if let (Some(k), Some(f)) = (key, file) {
        cache.insert(k, text.clone());
        // Best effort, via a temp file so a concurrent reader never sees half.
        if let Some(dir) = f.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = f.with_extension(format!("tmp{}", std::process::id()));
        if std::fs::write(&tmp, serde_json::to_vec(&cache).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, &f);
        }
    }
    Some(text)
}
