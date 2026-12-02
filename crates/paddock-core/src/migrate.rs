//! One-time move of the pre-rename data directory (`~/.dpl`, on Windows
//! `%LOCALAPPDATA%\dpl`) to its new home (`~/.paddock`).
//!
//! The rules, all of which exist to make it impossible to lose user data:
//!
//! * The move is a single `rename(2)` of the directory — atomic, same parent,
//!   same filesystem. Any failure (including `EXDEV`) is reported; there is
//!   never a copy-then-delete fallback.
//! * Nothing is ever deleted. An *empty* pre-created new directory is simply
//!   replaced by the rename (renaming a directory over a non-empty one fails).
//! * If both directories hold data, nothing is touched and the state is
//!   reported as a conflict for a person to resolve.
//! * After the move a relative symlink `~/.dpl -> .paddock` is left behind, so
//!   absolute paths recorded in old config files and generated php-fpm configs
//!   (and a still-running old daemon) keep resolving.
//! * If `~/.dpl` was already a symlink (say, onto an external disk), the new
//!   path becomes a symlink to the same place and the old one is left alone.
//!
//! Every function takes explicit paths so tests can use temp dirs; the only
//! entry points that look at `$HOME` are [`migrate_home`] and [`inspect_home`].
//! Callers must run it before anything creates the new directory.

use std::path::{Path, PathBuf};

use crate::error::Result;

/// What the pair of directories looks like right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataState {
    /// Neither exists: a fresh install.
    Fresh,
    /// The new directory is in place; the old path is gone or a symlink.
    Current { legacy_link: bool },
    /// The old directory exists and the new one doesn't (or is empty).
    NeedsMigration,
    /// The old path is a symlink and the new one doesn't exist yet.
    NeedsLink(PathBuf),
    /// Both hold data. Never resolved automatically.
    Conflict(String),
}

/// Whether the old path was replaced by a compatibility symlink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkResult {
    Created,
    Skipped(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing to migrate (fresh install).
    Nothing,
    /// Already on the new layout.
    AlreadyMigrated,
    Migrated {
        from: PathBuf,
        to: PathBuf,
        link: LinkResult,
    },
    /// The old path was a symlink; the new path now points at the same target.
    Linked {
        to: PathBuf,
        target: PathBuf,
    },
    Conflict(String),
}

impl Outcome {
    /// A line for a person, or `None` when there is nothing worth saying.
    pub fn message(&self) -> Option<String> {
        match self {
            Outcome::Nothing | Outcome::AlreadyMigrated => None,
            Outcome::Migrated { from, to, link } => Some(match link {
                LinkResult::Created => format!(
                    "Moved {} to {} (left a symlink at the old path).",
                    from.display(),
                    to.display()
                ),
                LinkResult::Skipped(why) => format!(
                    "Moved {} to {} (no compatibility symlink: {why}).",
                    from.display(),
                    to.display()
                ),
            }),
            Outcome::Linked { to, target } => Some(format!(
                "Pointed {} at {} (the old directory was already a symlink).",
                to.display(),
                target.display()
            )),
            Outcome::Conflict(why) => Some(format!("Not migrating: {why}")),
        }
    }
}

fn meta(p: &Path) -> Option<std::fs::Metadata> {
    std::fs::symlink_metadata(p).ok()
}

fn is_empty_dir(p: &Path) -> bool {
    std::fs::read_dir(p).is_ok_and(|mut d| d.next().is_none())
}

/// Classify the pair. Pure reads; never changes anything.
pub fn inspect(legacy: &Path, new: &Path) -> DataState {
    match (meta(legacy), meta(new)) {
        (None, None) => DataState::Fresh,
        (None, Some(_)) => DataState::Current { legacy_link: false },
        (Some(l), None) => {
            if l.file_type().is_symlink() {
                match std::fs::read_link(legacy) {
                    Ok(t) => DataState::NeedsLink(t),
                    Err(_) => DataState::Fresh,
                }
            } else if l.is_dir() {
                DataState::NeedsMigration
            } else {
                DataState::Fresh
            }
        }
        (Some(l), Some(n)) => {
            if l.file_type().is_symlink() {
                DataState::Current { legacy_link: true }
            } else if l.is_dir() {
                if n.is_dir() && !n.file_type().is_symlink() && is_empty_dir(new) {
                    DataState::NeedsMigration
                } else {
                    DataState::Conflict(format!(
                        "both {} and {} exist and hold data; merge them by hand (nothing was changed)",
                        legacy.display(),
                        new.display()
                    ))
                }
            } else {
                DataState::Current { legacy_link: false }
            }
        }
    }
}

/// Make the move. See the module docs for the guarantees.
pub fn migrate_dir(legacy: &Path, new: &Path) -> Result<Outcome> {
    match inspect(legacy, new) {
        DataState::Fresh => Ok(Outcome::Nothing),
        DataState::Current { .. } => Ok(Outcome::AlreadyMigrated),
        DataState::Conflict(why) => Ok(Outcome::Conflict(why)),
        DataState::NeedsLink(target) => link_to_existing(legacy, new, &target),
        DataState::NeedsMigration => move_dir(legacy, new),
    }
}

fn io_err(path: &Path, e: std::io::Error) -> crate::error::CoreError {
    crate::error::CoreError::Io {
        path: path.to_path_buf(),
        source: e,
    }
}

fn link_to_existing(legacy: &Path, new: &Path, target: &Path) -> Result<Outcome> {
    let target = if target.is_relative() {
        legacy.parent().unwrap_or(Path::new("/")).join(target)
    } else {
        target.to_path_buf()
    };
    match make_symlink(&target, new) {
        Ok(()) => Ok(Outcome::Linked {
            to: new.to_path_buf(),
            target,
        }),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(Outcome::AlreadyMigrated),
        Err(e) => Err(io_err(new, e)),
    }
}

fn move_dir(legacy: &Path, new: &Path) -> Result<Outcome> {
    // Windows will not rename over an existing directory, so clear an *empty*
    // pre-created one first (`remove_dir` fails on anything with content).
    #[cfg(windows)]
    if meta(new).is_some() {
        let _ = std::fs::remove_dir(new);
    }
    match std::fs::rename(legacy, new) {
        Ok(()) => {}
        // Lost a race with another `paddock`/`paddockd` doing the same move.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && meta(legacy).is_none() => {
            return Ok(Outcome::AlreadyMigrated)
        }
        Err(e) => {
            // The new directory gained content between inspect and rename.
            if meta(new).is_some() && !is_empty_dir(new) {
                return Ok(Outcome::Conflict(format!(
                    "{} appeared with data while migrating; nothing was changed",
                    new.display()
                )));
            }
            // Not copied, not deleted: the data is exactly where it was.
            return Err(io_err(legacy, e));
        }
    }
    let link_target = if legacy.parent() == new.parent() {
        new.file_name().map(PathBuf::from)
    } else {
        None
    }
    .unwrap_or_else(|| new.to_path_buf());
    let link = match make_symlink(&link_target, legacy) {
        Ok(()) => {
            chown_like(legacy, new);
            LinkResult::Created
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => LinkResult::Skipped(format!(
            "{} was recreated by something else during the move",
            legacy.display()
        )),
        Err(e) => LinkResult::Skipped(e.to_string()),
    };
    Ok(Outcome::Migrated {
        from: legacy.to_path_buf(),
        to: new.to_path_buf(),
        link,
    })
}

#[cfg(unix)]
fn make_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn make_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_dir(target, link)
}

/// Give the link the owner of the directory it points at (matters when a
/// root-run `setup --as-user` did the move).
#[cfg(unix)]
fn chown_like(link: &Path, like: &Path) {
    use std::os::unix::fs::MetadataExt;
    if let Ok(m) = std::fs::metadata(like) {
        let _ = std::os::unix::fs::lchown(link, Some(m.uid()), Some(m.gid()));
    }
}

#[cfg(not(unix))]
fn chown_like(_link: &Path, _like: &Path) {}

/// [`inspect`] for the real data directories under `override_home`/`$HOME`.
pub fn inspect_home(override_home: Option<&str>) -> Result<DataState> {
    Ok(inspect(
        &crate::paths::legacy_dir(override_home)?,
        &crate::paths::paddock_dir(override_home)?,
    ))
}

/// [`migrate_dir`] for the real data directories under `override_home`/`$HOME`.
pub fn migrate_home(override_home: Option<&str>) -> Result<Outcome> {
    migrate_dir(
        &crate::paths::legacy_dir(override_home)?,
        &crate::paths::paddock_dir(override_home)?,
    )
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "paddock-migrate-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
        fn p(&self, rel: &str) -> PathBuf {
            self.0.join(rel)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn seed(dir: &Path) {
        std::fs::create_dir_all(dir.join("certs")).unwrap();
        std::fs::write(dir.join("config.toml"), "tld = \"test\"\n").unwrap();
        std::fs::write(dir.join("certs/ca.pem"), "PEM").unwrap();
    }

    #[test]
    fn fresh_install_does_nothing() {
        let t = Tmp::new("fresh");
        let out = migrate_dir(&t.p(".dpl"), &t.p(".paddock")).unwrap();
        assert_eq!(out, Outcome::Nothing);
        assert!(!t.p(".paddock").exists());
        assert!(!t.p(".dpl").exists());
    }

    #[test]
    fn moves_the_directory_and_leaves_a_relative_symlink() {
        let t = Tmp::new("move");
        seed(&t.p(".dpl"));
        let out = migrate_dir(&t.p(".dpl"), &t.p(".paddock")).unwrap();
        assert!(matches!(
            out,
            Outcome::Migrated {
                link: LinkResult::Created,
                ..
            }
        ));
        assert_eq!(
            std::fs::read_to_string(t.p(".paddock/certs/ca.pem")).unwrap(),
            "PEM"
        );
        assert!(std::fs::symlink_metadata(t.p(".dpl"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            std::fs::read_link(t.p(".dpl")).unwrap(),
            PathBuf::from(".paddock")
        );
        // Old absolute-style paths still resolve through the link.
        assert_eq!(
            std::fs::read_to_string(t.p(".dpl/config.toml")).unwrap(),
            "tld = \"test\"\n"
        );
    }

    #[test]
    fn is_idempotent() {
        let t = Tmp::new("idem");
        seed(&t.p(".dpl"));
        migrate_dir(&t.p(".dpl"), &t.p(".paddock")).unwrap();
        assert_eq!(
            migrate_dir(&t.p(".dpl"), &t.p(".paddock")).unwrap(),
            Outcome::AlreadyMigrated
        );
        assert_eq!(
            inspect(&t.p(".dpl"), &t.p(".paddock")),
            DataState::Current { legacy_link: true }
        );
    }

    #[test]
    fn replaces_an_empty_precreated_new_dir() {
        let t = Tmp::new("empty");
        seed(&t.p(".dpl"));
        std::fs::create_dir_all(t.p(".paddock")).unwrap();
        let out = migrate_dir(&t.p(".dpl"), &t.p(".paddock")).unwrap();
        assert!(matches!(out, Outcome::Migrated { .. }), "{out:?}");
        assert!(t.p(".paddock/config.toml").exists());
    }

    #[test]
    fn both_with_data_is_a_conflict_and_touches_nothing() {
        let t = Tmp::new("conflict");
        seed(&t.p(".dpl"));
        std::fs::create_dir_all(t.p(".paddock/logs")).unwrap();
        std::fs::write(t.p(".paddock/logs/x"), "new").unwrap();
        let out = migrate_dir(&t.p(".dpl"), &t.p(".paddock")).unwrap();
        assert!(matches!(out, Outcome::Conflict(_)), "{out:?}");
        assert!(t.p(".dpl/config.toml").exists());
        assert_eq!(
            std::fs::read_to_string(t.p(".paddock/logs/x")).unwrap(),
            "new"
        );
        assert!(!std::fs::symlink_metadata(t.p(".dpl"))
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn a_legacy_symlink_is_replicated_not_moved() {
        let t = Tmp::new("symlink");
        let disk = t.p("external/dpl-data");
        seed(&disk);
        std::os::unix::fs::symlink(&disk, t.p(".dpl")).unwrap();
        let out = migrate_dir(&t.p(".dpl"), &t.p(".paddock")).unwrap();
        assert_eq!(
            out,
            Outcome::Linked {
                to: t.p(".paddock"),
                target: disk.clone()
            }
        );
        assert_eq!(std::fs::read_link(t.p(".paddock")).unwrap(), disk);
        assert_eq!(std::fs::read_link(t.p(".dpl")).unwrap(), disk);
        assert!(disk.join("config.toml").exists());
    }

    #[test]
    fn a_dangling_or_file_legacy_path_is_left_alone() {
        let t = Tmp::new("file");
        std::fs::write(t.p(".dpl"), "not a dir").unwrap();
        assert_eq!(
            migrate_dir(&t.p(".dpl"), &t.p(".paddock")).unwrap(),
            Outcome::Nothing
        );
        assert_eq!(std::fs::read_to_string(t.p(".dpl")).unwrap(), "not a dir");
    }

    #[test]
    fn a_failed_rename_is_an_error_never_a_copy() {
        let t = Tmp::new("fail");
        seed(&t.p(".dpl"));
        // The destination's parent doesn't exist, so rename(2) fails.
        let new = t.p("missing-parent/.paddock");
        assert!(migrate_dir(&t.p(".dpl"), &new).is_err());
        assert!(t.p(".dpl/config.toml").exists());
        assert!(!new.exists());
    }

    #[test]
    fn a_recreated_legacy_dir_after_the_move_is_reported_not_merged() {
        // The old daemon recreating ~/.dpl after the move: both exist, so it is
        // a conflict for a person to look at; nothing is merged or deleted.
        let t = Tmp::new("race");
        seed(&t.p(".dpl"));
        std::fs::rename(t.p(".dpl"), t.p(".paddock")).unwrap();
        std::fs::create_dir_all(t.p(".dpl")).unwrap();
        assert!(matches!(
            inspect(&t.p(".dpl"), &t.p(".paddock")),
            DataState::Conflict(_)
        ));
    }

    #[test]
    fn symlink_is_owned_like_the_directory() {
        // lchown to our own uid/gid must not fail the migration.
        let t = Tmp::new("own");
        seed(&t.p(".dpl"));
        let out = migrate_dir(&t.p(".dpl"), &t.p(".paddock")).unwrap();
        assert!(matches!(out, Outcome::Migrated { .. }));
    }
}
