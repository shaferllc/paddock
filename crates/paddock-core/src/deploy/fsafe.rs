//! The one way the deploy flow reads a file from a project.
//!
//! A project is untrusted: a cloned repo can make `dply.yaml` or `.env` a symlink
//! to `~/.ssh/id_rsa`, and a reader that follows it would then upload that file
//! (the Edge lint) or parse it (the env comparison). So:
//!
//! 1. a symlink is refused outright, naming the file;
//! 2. the canonical path must stay inside the canonical project directory
//!    (this catches a symlinked parent directory);
//! 3. the file is opened with `O_NOFOLLOW` (Windows: reparse points refused), and
//!    "regular file" and the size cap are checked on the open handle, not the
//!    path, so it can't be swapped between the check and the read;
//! 4. at most [`MAX_BYTES`] are ever read.

use std::io::Read;
use std::path::Path;

pub const MAX_BYTES: u64 = 256 * 1024;

/// `Ok(None)` when the file doesn't exist. `Err` is a message fit to show.
pub fn read_project_file(project: &Path, name: &str) -> Result<Option<String>, String> {
    let path = project.join(name);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(format!("can't read {name}")),
    };
    let refuse = |why: &str| Err(format!("refusing to read {name}: {why}"));
    if meta.file_type().is_symlink() {
        return refuse("it is a symlink");
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return refuse("it is a reparse point");
        }
    }
    let (Ok(root), Ok(real)) = (project.canonicalize(), path.canonicalize()) else {
        return Err(format!("can't resolve {name}"));
    };
    if !real.starts_with(&root) {
        return refuse("it resolves outside the project");
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = match opts.open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return refuse("it can't be opened without following a link"),
    };
    let m = file.metadata().map_err(|_| format!("can't read {name}"))?;
    if !m.is_file() {
        return refuse("it is not a regular file");
    }
    if m.len() > MAX_BYTES {
        return refuse("it is larger than 256 KiB");
    }
    let mut buf = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|_| format!("can't read {name}"))?;
    if buf.len() as u64 > MAX_BYTES {
        return refuse("it is larger than 256 KiB");
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| format!("refusing to read {name}: it isn't text"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("paddock-fsafe-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn reads_plain_files_and_refuses_the_rest() {
        let root = tmp("a");
        let proj = root.join("proj");
        std::fs::create_dir_all(proj.join("sub")).unwrap();
        std::fs::write(proj.join("ok.txt"), "hello").unwrap();
        std::fs::write(root.join("secret"), "TOP SECRET").unwrap();
        symlink(root.join("secret"), proj.join("dply.yaml")).unwrap();
        symlink(&root, proj.join("linkdir")).unwrap();

        assert_eq!(
            read_project_file(&proj, "ok.txt").unwrap().as_deref(),
            Some("hello")
        );
        assert_eq!(read_project_file(&proj, "missing").unwrap(), None);
        let e = read_project_file(&proj, "dply.yaml").unwrap_err();
        assert!(e.contains("dply.yaml") && e.contains("symlink"), "{e}");
        assert!(!e.contains("TOP SECRET"));
        // A symlinked directory component.
        assert!(read_project_file(&proj, "linkdir/secret").is_err());
        // Oversize.
        std::fs::write(proj.join("big"), vec![b'a'; MAX_BYTES as usize + 1]).unwrap();
        assert!(read_project_file(&proj, "big")
            .unwrap_err()
            .contains("larger"));
        // A directory is not a file.
        assert!(read_project_file(&proj, "sub").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_link_swapped_in_after_the_check_is_not_followed() {
        // What the O_NOFOLLOW open guarantees, exercised directly.
        use std::os::unix::fs::OpenOptionsExt;
        let root = tmp("b");
        std::fs::write(root.join("secret"), "TOP SECRET").unwrap();
        symlink(root.join("secret"), root.join("swapped")).unwrap();
        let r = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(root.join("swapped"));
        assert!(r.is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
