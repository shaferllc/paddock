//! Run history: `~/.paddock/tinker/history.jsonl`, capped and rotated.
//!
//! Code is stored verbatim (it is the user's own, on their own disk) but each
//! entry is size-capped, and the file rotates to `history.jsonl.1` once it grows
//! past [`MAX_BYTES`], so history can never grow without bound.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{CoreError, Result};

pub const MAX_BYTES: u64 = 2 * 1024 * 1024;
pub const MAX_CODE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// RFC 3339 timestamp.
    pub ts: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conn: Option<String>,
    #[serde(default)]
    pub driver: String,
    /// Omitted for PHP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    pub code: String,
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub ms: f64,
    /// First line of the error message, when the run failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Who started the run: `cli` (default, omitted), `ui` or `mcp`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

fn io(path: &Path, source: std::io::Error) -> CoreError {
    CoreError::Io {
        path: path.to_path_buf(),
        source,
    }
}

pub fn path(home: Option<&str>) -> Result<PathBuf> {
    Ok(super::dir(home)?.join("history.jsonl"))
}

fn rotated(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".1");
    PathBuf::from(s)
}

/// Cut `code` to [`MAX_CODE_BYTES`] on a char boundary.
pub fn cap_code(code: &str) -> String {
    if code.len() <= MAX_CODE_BYTES {
        return code.to_string();
    }
    let mut end = MAX_CODE_BYTES;
    while !code.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n// … truncated by Paddock history", &code[..end])
}

pub fn append(home: Option<&str>, entry: &Entry) -> Result<()> {
    append_at(&path(home)?, entry, MAX_BYTES)
}

pub fn append_at(file: &Path, entry: &Entry, max_bytes: u64) -> Result<()> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).map_err(|e| io(dir, e))?;
    }
    if fs::metadata(file).map(|m| m.len()).unwrap_or(0) >= max_bytes {
        // One generation back is plenty: it is a convenience, not an audit log.
        let _ = fs::rename(file, rotated(file));
    }
    let mut e = entry.clone();
    e.code = cap_code(&e.code);
    let mut line = serde_json::to_string(&e)?;
    line.push('\n');
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .map_err(|e| io(file, e))?;
    f.write_all(line.as_bytes()).map_err(|e| io(file, e))
}

/// Newest first. `site` filters by site name; unparseable lines are skipped.
pub fn list(home: Option<&str>, site: Option<&str>, limit: usize) -> Result<Vec<Entry>> {
    list_at(&path(home)?, site, limit)
}

pub fn list_at(file: &Path, site: Option<&str>, limit: usize) -> Result<Vec<Entry>> {
    let mut out = Vec::new();
    for p in [file.to_path_buf(), rotated(file)] {
        let Ok(text) = fs::read_to_string(&p) else {
            continue;
        };
        for l in text.lines().rev() {
            let Ok(e) = serde_json::from_str::<Entry>(l) else {
                continue;
            };
            if site.is_some_and(|s| e.site.as_deref() != Some(s)) {
                continue;
            }
            out.push(e);
            if out.len() >= limit {
                return Ok(out);
            }
        }
    }
    Ok(out)
}

pub fn clear(home: Option<&str>) -> Result<()> {
    let p = path(home)?;
    for f in [rotated(&p), p] {
        match fs::remove_file(&f) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io(&f, e)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(code: &str, site: Option<&str>) -> Entry {
        Entry {
            ts: "2026-12-03T10:00:00Z".into(),
            site: site.map(String::from),
            conn: None,
            driver: "laravel".into(),
            language: None,
            code: code.into(),
            ok: true,
            ms: 1.0,
            error: None,
            source: None,
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("paddock-tinker-hist-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d.join("history.jsonl")
    }

    #[test]
    fn append_list_newest_first_with_site_filter() {
        let f = tmp("list");
        for (c, s) in [("a", "x"), ("b", "y"), ("c", "x")] {
            append_at(&f, &entry(c, Some(s)), MAX_BYTES).unwrap();
        }
        let all = list_at(&f, None, 10).unwrap();
        assert_eq!(
            all.iter().map(|e| e.code.as_str()).collect::<Vec<_>>(),
            ["c", "b", "a"]
        );
        let x = list_at(&f, Some("x"), 10).unwrap();
        assert_eq!(x.len(), 2);
        assert_eq!(list_at(&f, None, 1).unwrap().len(), 1);
    }

    #[test]
    fn rotates_past_the_cap_and_keeps_one_generation() {
        let f = tmp("rotate");
        for i in 0..20 {
            append_at(&f, &entry(&format!("code {i}"), None), 300).unwrap();
        }
        assert!(rotated(&f).exists());
        let all = list_at(&f, None, 100).unwrap();
        assert_eq!(all[0].code, "code 19");
        assert!(fs::metadata(&f).unwrap().len() < 600);
    }

    #[test]
    fn caps_huge_code_on_a_char_boundary() {
        let big = "é".repeat(MAX_CODE_BYTES);
        let capped = cap_code(&big);
        assert!(capped.len() < big.len());
        assert!(capped.contains("truncated"));
    }

    #[test]
    fn skips_garbage_lines() {
        let f = tmp("garbage");
        append_at(&f, &entry("ok", None), MAX_BYTES).unwrap();
        let mut h = OpenOptions::new().append(true).open(&f).unwrap();
        h.write_all(b"not json\n").unwrap();
        assert_eq!(list_at(&f, None, 10).unwrap().len(), 1);
    }
}
