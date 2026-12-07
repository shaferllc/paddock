//! Saved snippets: one JSON file per snippet under `~/.paddock/tinker/snippets/`.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{CoreError, Result};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snippet {
    pub name: String,
    pub code: String,
    /// A [`super::lang::LANGUAGES`] id; `None` means PHP (older snippets).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Restrict the snippet to one site; `None` shows it everywhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    /// RFC 3339 timestamp of the last save.
    #[serde(default)]
    pub updated: String,
}

fn io(path: &Path, source: std::io::Error) -> CoreError {
    CoreError::Io {
        path: path.to_path_buf(),
        source,
    }
}

pub fn dir(home: Option<&str>) -> Result<PathBuf> {
    Ok(super::dir(home)?.join("snippets"))
}

/// File-name stem for a snippet name: lowercase alphanumerics, `-` and `_`;
/// everything else collapses to `-`. Never empty, never starts with a dot.
pub fn slug(name: &str) -> String {
    let mut s = String::new();
    for c in name.trim().chars() {
        if c.is_alphanumeric() || c == '_' {
            s.extend(c.to_lowercase());
        } else if !s.ends_with('-') {
            s.push('-');
        }
    }
    let s = s.trim_matches('-').to_string();
    let s: String = s.chars().take(80).collect();
    if s.is_empty() {
        "snippet".into()
    } else {
        s
    }
}

fn file(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{}.json", slug(name)))
}

pub fn save(home: Option<&str>, s: &Snippet) -> Result<()> {
    save_in(&dir(home)?, s)
}

pub fn save_in(dir: &Path, s: &Snippet) -> Result<()> {
    if s.name.trim().is_empty() {
        return Err(CoreError::Message("a snippet needs a name".into()));
    }
    fs::create_dir_all(dir).map_err(|e| io(dir, e))?;
    let mut s = s.clone();
    if s.updated.is_empty() {
        s.updated = chrono::Utc::now().to_rfc3339();
    }
    let p = file(dir, &s.name);
    fs::write(&p, serde_json::to_string_pretty(&s)? + "\n").map_err(|e| io(&p, e))
}

pub fn list(home: Option<&str>, site: Option<&str>) -> Result<Vec<Snippet>> {
    list_in(&dir(home)?, site)
}

/// Sorted by name. With `site`, snippets pinned to other sites are hidden.
pub fn list_in(dir: &Path, site: Option<&str>) -> Result<Vec<Snippet>> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else {
        return Ok(out);
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&p) else {
            continue;
        };
        let Ok(s) = serde_json::from_str::<Snippet>(&text) else {
            continue;
        };
        if let (Some(want), Some(have)) = (site, s.site.as_deref()) {
            if want != have {
                continue;
            }
        }
        out.push(s);
    }
    out.sort_by_key(|s| s.name.to_lowercase());
    Ok(out)
}

pub fn get(home: Option<&str>, name: &str) -> Result<Option<Snippet>> {
    get_in(&dir(home)?, name)
}

pub fn get_in(dir: &Path, name: &str) -> Result<Option<Snippet>> {
    let p = file(dir, name);
    match fs::read_to_string(&p) {
        Ok(t) => Ok(serde_json::from_str(&t).ok()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io(&p, e)),
    }
}

/// Returns whether a snippet was removed.
pub fn delete(home: Option<&str>, name: &str) -> Result<bool> {
    delete_in(&dir(home)?, name)
}

pub fn delete_in(dir: &Path, name: &str) -> Result<bool> {
    let p = file(dir, name);
    match fs::remove_file(&p) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io(&p, e)),
    }
}

/// Parse an import: a JSON array of snippets, a single snippet object, or an
/// `{"snippets":[…]}` wrapper (what [`export_json`] writes).
pub fn parse_import(text: &str) -> Result<Vec<Snippet>> {
    let v: serde_json::Value = serde_json::from_str(text)?;
    let v = match v {
        serde_json::Value::Object(mut o) if o.contains_key("snippets") => {
            o.remove("snippets").unwrap_or_default()
        }
        other => other,
    };
    let list = match v {
        serde_json::Value::Array(a) => a,
        obj @ serde_json::Value::Object(_) => vec![obj],
        _ => {
            return Err(CoreError::Message(
                "expected a snippet object or an array of them".into(),
            ))
        }
    };
    let mut out = Vec::new();
    for item in list {
        out.push(serde_json::from_value::<Snippet>(item)?);
    }
    Ok(out)
}

pub fn export_json(snippets: &[Snippet]) -> Result<String> {
    Ok(
        serde_json::to_string_pretty(&serde_json::json!({ "version": 1, "snippets": snippets }))?
            + "\n",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("paddock-tinker-snip-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn snip(name: &str, site: Option<&str>) -> Snippet {
        Snippet {
            name: name.into(),
            code: "User::count()".into(),
            language: None,
            tags: vec!["db".into()],
            site: site.map(String::from),
            updated: String::new(),
        }
    }

    #[test]
    fn slugs_are_safe_file_names() {
        assert_eq!(slug("Count Users!"), "count-users");
        assert_eq!(slug("../../etc/passwd"), "etc-passwd");
        assert_eq!(slug("   "), "snippet");
        assert_eq!(slug("Ünï"), "ünï");
    }

    #[test]
    fn save_get_list_delete() {
        let d = tmp("crud");
        save_in(&d, &snip("Count users", None)).unwrap();
        save_in(&d, &snip("Alpha", Some("shop"))).unwrap();
        let all = list_in(&d, None).unwrap();
        assert_eq!(
            all.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["Alpha", "Count users"]
        );
        assert!(!all[0].updated.is_empty());
        // A snippet pinned to another site is hidden, an unpinned one is not.
        let other = list_in(&d, Some("blog")).unwrap();
        assert_eq!(other.len(), 1);
        assert_eq!(
            get_in(&d, "count users").unwrap().unwrap().code,
            "User::count()"
        );
        assert!(delete_in(&d, "Alpha").unwrap());
        assert!(!delete_in(&d, "Alpha").unwrap());
    }

    #[test]
    fn saving_twice_overwrites() {
        let d = tmp("overwrite");
        save_in(&d, &snip("x", None)).unwrap();
        let mut s = snip("x", None);
        s.code = "2".into();
        save_in(&d, &s).unwrap();
        assert_eq!(list_in(&d, None).unwrap().len(), 1);
        assert_eq!(get_in(&d, "x").unwrap().unwrap().code, "2");
    }

    #[test]
    fn export_import_roundtrip_and_shapes() {
        let all = vec![snip("a", None), snip("b", Some("s"))];
        let text = export_json(&all).unwrap();
        assert_eq!(parse_import(&text).unwrap().len(), 2);
        assert_eq!(
            parse_import(&serde_json::to_string(&all).unwrap())
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            parse_import(&serde_json::to_string(&all[0]).unwrap())
                .unwrap()
                .len(),
            1
        );
        assert!(parse_import("42").is_err());
    }

    #[test]
    fn language_round_trips_and_old_files_load() {
        let mut s = snip("py", None);
        s.language = Some("python".into());
        let back = parse_import(&export_json(&[s]).unwrap()).unwrap();
        assert_eq!(back[0].language.as_deref(), Some("python"));
        let old = parse_import(r#"{"name":"a","code":"1"}"#).unwrap();
        assert_eq!(old[0].language, None);
    }

    #[test]
    fn rejects_nameless_snippets() {
        assert!(save_in(&tmp("nameless"), &snip("  ", None)).is_err());
    }
}
