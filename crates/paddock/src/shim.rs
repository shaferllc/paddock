//! Shared body of the tiny alias binaries (`dpl`, `pdk`): hand the whole
//! command line to the real `paddock` binary.
//!
//! `paddock` is looked up next to this executable first (so a bundled or
//! `cargo build`-ed pair stays matched), then on `PATH`. On unix the shim
//! `exec`s, so signals, the tty and the exit status are exactly `paddock`'s.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Command;

/// Where to find `paddock`, given the path of the running shim.
pub fn target(current_exe: Option<PathBuf>) -> PathBuf {
    let name = format!("paddock{}", std::env::consts::EXE_SUFFIX);
    current_exe
        .and_then(|exe| exe.parent().map(|d| d.join(&name)))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

/// Run `paddock` with this process's arguments; never returns on unix.
pub fn run(notice: Option<&str>) -> ! {
    if let Some(n) = notice {
        eprintln!("{n}");
    }
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let mut cmd = Command::new(target(std::env::current_exe().ok()));
    cmd.args(args);

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        eprintln!("error: could not run paddock: {err}");
        std::process::exit(127);
    }
    #[cfg(not(unix))]
    {
        match cmd.status() {
            Ok(s) => std::process::exit(s.code().unwrap_or(1)),
            Err(e) => {
                eprintln!("error: could not run paddock: {e}");
                std::process::exit(127);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_the_sibling_paddock_and_falls_back_to_path() {
        let dir = std::env::temp_dir().join(format!("paddock-shim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let shim = dir.join("dpl");
        let bare = PathBuf::from(format!("paddock{}", std::env::consts::EXE_SUFFIX));
        assert_eq!(target(Some(shim.clone())), bare);
        let sibling = dir.join(&bare);
        std::fs::write(&sibling, "").unwrap();
        assert_eq!(target(Some(shim)), sibling);
        assert_eq!(target(None), bare);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
