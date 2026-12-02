//! Starter templates: a project directory saved (minus the things that don't
//! belong in a starting point) under `~/.paddock/templates/<name>/`.
//!
//! Integration point for a New Project wizard: [`crate::paths::template_dir`]
//! gives the directory, and [`apply`] copies it into a new project folder. Nothing
//! here needs the daemon.

#[cfg(test)]
use std::path::PathBuf;
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

pub type Res<T> = std::result::Result<T, String>;

/// Written next to the files; never copied into a new project.
pub const META_FILE: &str = ".paddock-template.json";

fn io_err(path: &Path, e: std::io::Error) -> String {
    format!("{}: {e}", path.display())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Meta {
    pub name: String,
    pub source_site: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub framework: Option<String>,
    pub files: u64,
    pub bytes: u64,
    pub created: String,
    /// Symlinks found and left out (templates never follow or copy links).
    pub skipped_symlinks: u64,
    /// True when the source had a `.env` that was deliberately left out.
    pub env_excluded: bool,
}

/// Should this path (relative to the project root) be left out of a template?
pub fn excluded(rel: &Path) -> bool {
    let comps: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    let Some(last) = comps.last() else {
        return true;
    };
    // Directories excluded at any depth.
    if comps
        .iter()
        .any(|c| matches!(c.as_str(), ".git" | "node_modules" | "vendor"))
    {
        return true;
    }
    // Build output, caches, and logs, relative to the root.
    let first = comps[0].as_str();
    if matches!(
        first,
        "target" | "dist" | "build" | ".next" | ".nuxt" | ".output" | ".svelte-kit" | ".turbo"
    ) {
        return true;
    }
    let under = |prefix: &[&str]| {
        comps.len() >= prefix.len() && comps.iter().zip(prefix).all(|(a, b)| a == b)
    };
    if under(&["storage", "logs"])
        || under(&["public", "build"])
        || under(&["public", "hot"])
        || under(&["storage", "framework", "cache"])
        || under(&["storage", "framework", "sessions"])
        || under(&["storage", "framework", "views"])
        || under(&["storage", "framework", "testing"])
    {
        // Keep the `.gitignore` placeholders so the directories still exist.
        return last != ".gitignore";
    }
    if under(&["bootstrap", "cache"]) && last != ".gitignore" {
        return true;
    }
    // Files.
    if last == META_FILE || last == ".DS_Store" || last == ".phpunit.result.cache" {
        return true;
    }
    if last == ".env" {
        return true;
    }
    if let Some(rest) = last.strip_prefix(".env.") {
        let keep = rest == "example"
            || rest.ends_with(".example")
            || rest.ends_with(".sample")
            || rest.ends_with(".dist");
        return !keep;
    }
    let lower = last.to_lowercase();
    lower == "auth.json"
        || lower == ".htpasswd"
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".log")
        || lower.ends_with(".sqlite")
        || lower.ends_with(".sqlite3")
        || lower.starts_with("id_rsa")
}

/// Directories never worth walking.
fn dir_pruned(rel: &Path) -> bool {
    let probe = rel.join("x");
    let comps: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    // Anything under it is excluded and there is no `.gitignore` to keep.
    excluded(&probe) && excluded(&rel.join(".gitignore")) && !comps.is_empty()
}

struct Counts {
    files: u64,
    bytes: u64,
    links: u64,
}

fn copy_tree(root: &Path, dir: &Path, dest: &Path, c: &mut Counts) -> Res<()> {
    let rd = std::fs::read_dir(dir).map_err(|e| io_err(dir, e))?;
    for entry in rd.flatten() {
        let path = entry.path();
        let rel = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
        let ft = entry.file_type().map_err(|e| io_err(&path, e))?;
        if ft.is_symlink() {
            c.links += 1;
            continue;
        }
        if ft.is_dir() {
            // Pruned whole; the placeholder-keeping dirs (storage/logs, ...) are
            // walked and filtered per file instead.
            if dir_pruned(&rel) {
                continue;
            }
            std::fs::create_dir_all(dest.join(&rel)).map_err(|e| io_err(&dest.join(&rel), e))?;
            copy_tree(root, &path, dest, c)?;
        } else if ft.is_file() {
            if excluded(&rel) {
                continue;
            }
            let to = dest.join(&rel);
            if let Some(p) = to.parent() {
                std::fs::create_dir_all(p).map_err(|e| io_err(p, e))?;
            }
            let n = std::fs::copy(&path, &to).map_err(|e| io_err(&to, e))?;
            c.files += 1;
            c.bytes += n;
        }
    }
    Ok(())
}

/// Save `project` as template `name` under `templates_root`. Errors if the
/// template exists and `overwrite` is false.
pub fn save(
    templates_root: &Path,
    name: &str,
    source_site: &str,
    project: &Path,
    overwrite: bool,
) -> Res<Meta> {
    if !crate::paths::safe_component(name) {
        return Err(format!("`{name}` is not a valid template name"));
    }
    if !project.is_dir() {
        return Err(format!("{} is not a directory", project.display()));
    }
    let dest = templates_root.join(name);
    if dest.exists() {
        if !overwrite {
            return Err(format!(
                "template `{name}` already exists (pass --force to replace it)"
            ));
        }
        std::fs::remove_dir_all(&dest).map_err(|e| io_err(&dest, e))?;
    }
    std::fs::create_dir_all(&dest).map_err(|e| io_err(&dest, e))?;
    let mut c = Counts {
        files: 0,
        bytes: 0,
        links: 0,
    };
    if let Err(e) = copy_tree(project, project, &dest, &mut c) {
        let _ = std::fs::remove_dir_all(&dest);
        return Err(e);
    }
    let meta = Meta {
        name: name.to_string(),
        source_site: source_site.to_string(),
        framework: crate::sites::detect_framework(project),
        files: c.files,
        bytes: c.bytes,
        created: chrono::Utc::now().to_rfc3339(),
        skipped_symlinks: c.links,
        env_excluded: project.join(".env").is_file(),
    };
    let body = serde_json::to_vec_pretty(&meta).map_err(|e| e.to_string())?;
    let mp = dest.join(META_FILE);
    std::fs::write(&mp, body).map_err(|e| io_err(&mp, e))?;
    Ok(meta)
}

pub fn list(templates_root: &Path) -> Vec<Meta> {
    let mut v: Vec<Meta> = std::fs::read_dir(templates_root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| std::fs::read(e.path().join(META_FILE)).ok())
        .filter_map(|b| serde_json::from_slice(&b).ok())
        .collect();
    v.sort_by(|a: &Meta, b: &Meta| a.name.cmp(&b.name));
    v
}

pub fn delete(templates_root: &Path, name: &str) -> Res<()> {
    if !crate::paths::safe_component(name) {
        return Err(format!("`{name}` is not a valid template name"));
    }
    let dir = templates_root.join(name);
    if !dir.join(META_FILE).is_file() {
        return Err(format!("no template named `{name}`"));
    }
    std::fs::remove_dir_all(&dir).map_err(|e| io_err(&dir, e))
}

/// Copy template `name` into `dest` (which must not exist or be empty), skipping
/// the metadata file. For `paddock new --template NAME`.
pub fn apply(templates_root: &Path, name: &str, dest: &Path) -> Res<u64> {
    if !crate::paths::safe_component(name) {
        return Err(format!("`{name}` is not a valid template name"));
    }
    let src = templates_root.join(name);
    if !src.join(META_FILE).is_file() {
        return Err(format!("no template named `{name}`"));
    }
    if dest.exists() && std::fs::read_dir(dest).map_or(true, |mut d| d.next().is_some()) {
        return Err(format!(
            "{} already exists and is not empty",
            dest.display()
        ));
    }
    std::fs::create_dir_all(dest).map_err(|e| io_err(dest, e))?;
    let mut n = 0;
    fn walk(root: &Path, dir: &Path, dest: &Path, n: &mut u64) -> Res<()> {
        for e in std::fs::read_dir(dir)
            .map_err(|e| io_err(dir, e))?
            .flatten()
        {
            let p = e.path();
            let rel = p.strip_prefix(root).unwrap_or(&p);
            let to = dest.join(rel);
            let ft = e.file_type().map_err(|e| io_err(&p, e))?;
            if ft.is_dir() {
                std::fs::create_dir_all(&to).map_err(|e| io_err(&to, e))?;
                walk(root, &p, dest, n)?;
            } else if ft.is_file() && rel != Path::new(META_FILE) {
                std::fs::copy(&p, &to).map_err(|e| io_err(&to, e))?;
                *n += 1;
            }
        }
        Ok(())
    }
    walk(&src, &src, dest, &mut n)?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> PathBuf {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let d = std::env::temp_dir().join(format!(
            "paddock-tpl-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn ex(p: &str) -> bool {
        excluded(Path::new(p))
    }

    #[test]
    fn exclusion_rules() {
        // Excluded.
        for p in [
            ".env",
            ".env.production",
            ".env.local",
            "vendor/autoload.php",
            "packages/x/vendor/y.php",
            "node_modules/a/b.js",
            ".git/HEAD",
            "storage/logs/laravel.log",
            "public/build/app.js",
            "public/hot",
            "dist/app.js",
            "storage/framework/views/x.php",
            "bootstrap/cache/packages.php",
            "auth.json",
            "certs/server.key",
            "database/database.sqlite",
            ".DS_Store",
            "debug.log",
        ] {
            assert!(ex(p), "{p} should be excluded");
        }
        // Kept.
        for p in [
            ".env.example",
            ".env.testing.example",
            "app/Models/User.php",
            "composer.json",
            "storage/logs/.gitignore",
            "bootstrap/cache/.gitignore",
            "resources/build/notes.md",
            "public/index.php",
            "src/environment.rs",
        ] {
            assert!(!ex(p), "{p} should be kept");
        }
    }

    #[test]
    fn save_copies_filtered_tree_and_apply_restores_it() {
        let home = tmp();
        let project = home.join("proj");
        let w = |rel: &str, body: &str| {
            let p = project.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        };
        w(
            "composer.json",
            r#"{"require":{"laravel/framework":"^11"}}"#,
        );
        w("app/Foo.php", "<?php");
        w(".env", "APP_KEY=supersecret");
        w(".env.example", "APP_KEY=");
        w("vendor/x/y.php", "<?php");
        w("node_modules/z/i.js", "");
        w(".git/HEAD", "ref");
        w("storage/logs/laravel.log", "log");
        w("storage/logs/.gitignore", "*");
        #[cfg(unix)]
        std::os::unix::fs::symlink(project.join("app"), project.join("link")).unwrap();

        let root = home.join("templates");
        let m = save(&root, "starter", "proj", &project, false).unwrap();
        assert!(m.env_excluded);
        assert_eq!(m.files, 4); // composer.json, Foo.php, .env.example, logs/.gitignore
        let t = root.join("starter");
        assert!(t.join("app/Foo.php").is_file());
        assert!(t.join(".env.example").is_file());
        assert!(t.join("storage/logs/.gitignore").is_file());
        for gone in [
            ".env",
            "vendor",
            "node_modules",
            ".git",
            "storage/logs/laravel.log",
            "link",
        ] {
            assert!(!t.join(gone).exists(), "{gone} leaked into the template");
        }
        // The secret appears nowhere in the template.
        let all = std::fs::read_to_string(t.join(META_FILE)).unwrap();
        assert!(!all.contains("supersecret"));
        assert!(save(&root, "starter", "proj", &project, false).is_err());
        assert!(save(&root, "starter", "proj", &project, true).is_ok());
        assert_eq!(list(&root).len(), 1);

        let dest = home.join("new-app");
        assert_eq!(apply(&root, "starter", &dest).unwrap(), 4);
        assert!(dest.join("app/Foo.php").is_file() && !dest.join(META_FILE).exists());
        assert!(apply(&root, "starter", &dest).is_err(), "non-empty dest");

        assert!(save(&root, "../evil", "proj", &project, true).is_err());
        delete(&root, "starter").unwrap();
        assert!(list(&root).is_empty());
        assert!(delete(&root, "starter").is_err());
        let _ = std::fs::remove_dir_all(&home);
    }
}
