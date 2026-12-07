//! SQLite files inside linked sites, for the read-only Database browser.
//!
//! Nothing a request says is ever used as a path. A file is named by an id,
//! `sqlite:<site>:<relative path>`, and [`resolve`] turns it into a real path
//! only if the site exists, the relative path stays inside the site's root once
//! symlinks are resolved, the extension is a SQLite one, and the file starts
//! with the SQLite header. Everything is pure filesystem work on explicit
//! roots, so it is unit-testable in a temp dir.

use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// Extensions people give SQLite files.
pub const EXTS: [&str; 4] = ["sqlite", "sqlite3", "db", "db3"];
/// Directories never worth walking (dependencies, build output, VCS).
const SKIP_DIRS: [&str; 9] = [
    "node_modules",
    "vendor",
    ".git",
    "target",
    ".venv",
    "venv",
    "__pycache__",
    "dist",
    "build",
];
const MAX_DEPTH: usize = 4;
const MAX_FILES: usize = 100;
const HEADER: &[u8; 16] = b"SQLite format 3\0";
pub const PREFIX: &str = "sqlite:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub id: String,
    pub site: String,
    pub rel: String,
}

fn has_sqlite_ext(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTS.contains(&e.to_ascii_lowercase().as_str()))
}

fn has_header(p: &Path) -> bool {
    let mut b = [0u8; 16];
    std::fs::File::open(p)
        .and_then(|mut f| f.read_exact(&mut b))
        .is_ok()
        && &b == HEADER
}

/// The id of `rel` inside `site`.
pub fn id_of(site: &str, rel: &str) -> String {
    format!("{PREFIX}{site}:{rel}")
}

/// Every SQLite file under the sites' roots: bounded depth and count, symlinks never followed.
pub fn find(sites: &[(String, PathBuf)]) -> Vec<Found> {
    let mut out = Vec::new();
    for (site, root) in sites {
        let mut stack = vec![(root.clone(), 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut entries: Vec<_> = rd.flatten().collect();
            entries.sort_by_key(|e| e.file_name());
            for e in entries {
                if out.len() >= MAX_FILES {
                    return out;
                }
                let path = e.path();
                // `file_type` does not follow symlinks.
                let Ok(ft) = e.file_type() else { continue };
                if ft.is_dir() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if depth < MAX_DEPTH && !SKIP_DIRS.contains(&name.as_str()) {
                        stack.push((path, depth + 1));
                    }
                } else if ft.is_file() && has_sqlite_ext(&path) && has_header(&path) {
                    if let Ok(rel) = path.strip_prefix(root) {
                        let rel = rel.to_string_lossy().into_owned();
                        out.push(Found {
                            id: id_of(site, &rel),
                            site: site.clone(),
                            rel,
                        });
                    }
                }
            }
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// The real path for `id`, or why not. The only way a request reaches a file.
pub fn resolve(id: &str, sites: &[(String, PathBuf)]) -> Result<PathBuf, String> {
    let rest = id.strip_prefix(PREFIX).ok_or("not a SQLite file id")?;
    let (site, rel) = rest.split_once(':').ok_or("not a SQLite file id")?;
    let root = sites
        .iter()
        .find(|(n, _)| n == site)
        .map(|(_, p)| p)
        .ok_or("no such site")?;
    let rel_path = Path::new(rel);
    if rel.is_empty()
        || rel.contains('\0')
        || !rel_path
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err("invalid file path".into());
    }
    if !has_sqlite_ext(rel_path) {
        return Err("not a SQLite file (.sqlite, .sqlite3, .db, .db3)".into());
    }
    let root = std::fs::canonicalize(root).map_err(|_| "site folder is gone")?;
    let real = std::fs::canonicalize(root.join(rel_path)).map_err(|_| "no such file")?;
    if !real.starts_with(&root) {
        return Err("the file is outside the site".into());
    }
    if !std::fs::metadata(&real).is_ok_and(|m| m.is_file()) || !has_header(&real) {
        return Err("not a SQLite database".into());
    }
    Ok(real)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tmp(label: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "paddock-sqlitefiles-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn sqlite_file(p: &Path) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        let mut b = HEADER.to_vec();
        b.extend([0u8; 100]);
        fs::write(p, b).unwrap();
    }

    #[test]
    fn finds_real_sqlite_files_only_and_skips_dependency_folders() {
        let d = tmp("find");
        let site = d.join("shop");
        sqlite_file(&site.join("database/database.sqlite"));
        sqlite_file(&site.join("data/app.DB"));
        sqlite_file(&site.join("node_modules/x/cache.db"));
        sqlite_file(&site.join("vendor/y.sqlite"));
        fs::write(site.join("notes.db"), "plain text, not sqlite").unwrap();
        fs::write(site.join("a.sqlite-wal"), HEADER).unwrap();
        sqlite_file(&site.join("a/b/c/d/e/too_deep.sqlite"));
        let found = find(&[("shop".into(), site.clone())]);
        let ids: Vec<_> = found.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "sqlite:shop:data/app.DB",
                "sqlite:shop:database/database.sqlite"
            ]
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn symlinks_are_not_followed_when_walking() {
        let d = tmp("walk");
        let (site, outside) = (d.join("site"), d.join("outside"));
        sqlite_file(&outside.join("secret.sqlite"));
        fs::create_dir_all(&site).unwrap();
        std::os::unix::fs::symlink(&outside, site.join("link")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.sqlite"), site.join("direct.sqlite"))
            .unwrap();
        assert!(find(&[("s".into(), site)]).is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn resolve_confines_to_the_site_root() {
        let d = tmp("resolve");
        let site = d.join("shop");
        sqlite_file(&site.join("database/database.sqlite"));
        sqlite_file(&d.join("other.sqlite"));
        fs::write(site.join("fake.sqlite"), "not a database").unwrap();
        std::os::unix::fs::symlink(d.join("other.sqlite"), site.join("escape.sqlite")).unwrap();
        let sites = vec![("shop".to_string(), site.clone())];
        let ok = resolve("sqlite:shop:database/database.sqlite", &sites).unwrap();
        assert!(ok.starts_with(fs::canonicalize(&site).unwrap()) && ok.is_file());
        for bad in [
            "sqlite:shop:../other.sqlite",
            "sqlite:shop:/etc/passwd",
            "sqlite:shop:database/../../other.sqlite",
            "sqlite:shop:./database/database.sqlite",
            "sqlite:shop:escape.sqlite",
            "sqlite:shop:fake.sqlite",
            "sqlite:shop:database",
            "sqlite:shop:missing.sqlite",
            "sqlite:shop:",
            "sqlite:nosuch:database/database.sqlite",
            "sqlite:shop",
            "/etc/passwd",
            "5432",
            "sqlite:shop:database/database.sqlite\0",
        ] {
            assert!(resolve(bad, &sites).is_err(), "{bad:?} must be refused");
        }
        // The extension allow-list applies to what the id names.
        fs::copy(site.join("database/database.sqlite"), site.join("data.txt")).unwrap();
        assert!(resolve("sqlite:shop:data.txt", &sites).is_err());
        let _ = fs::remove_dir_all(&d);
    }
}
