//! Provider credentials that Paddock itself stores (Forge and Laravel Cloud
//! tokens, later). The macOS keychain on macOS, a 0600 file elsewhere. A token is
//! only ever read from stdin by the caller and never appears in argv, a log,
//! `--json` output or an error message.
//!
//! dply is the exception: its token lives in the `~/.dply/config.json` that the
//! PHP `dply` CLI shares, and `paddock-dply` reads it from there.

#[cfg(unix)]
use std::io::Write;
use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
const KEYCHAIN_SERVICE: &str = "io.paddock.deploy";

/// Provider ids are file names and keychain accounts: keep them tame.
pub fn valid_provider(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 32
        && p.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// What an API token may look like. Restricting the alphabet also means the
/// keychain command line needs no quoting.
pub fn valid_token(t: &str) -> bool {
    t.len() >= 8
        && t.len() <= 4096
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || "+/=_-.|:".contains(c))
}

fn dir() -> Option<PathBuf> {
    Some(crate::paths::paddock_dir(None).ok()?.join("deploy"))
}

#[cfg(target_os = "macos")]
fn use_keychain() -> bool {
    // A test must never write to the login keychain: the e2e harness sets this.
    !crate::env::var_os("PADDOCKD_ISOLATED").is_some_and(|v| !v.is_empty() && v != "0")
}

#[cfg(target_os = "macos")]
fn security(args: &[&str], stdin: Option<&str>) -> Option<std::process::Output> {
    use std::process::{Command, Stdio};
    let mut child = Command::new("/usr/bin/security")
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    if let (Some(text), Some(mut si)) = (stdin, child.stdin.take()) {
        let _ = si.write_all(text.as_bytes());
    }
    child.wait_with_output().ok()
}

/// Write `token` to `<dir>/<provider>.token`, mode 0600 in a 0700 directory.
pub fn write_file(dir: &Path, provider: &str, token: &str) -> Result<(), String> {
    if !valid_provider(provider) {
        return Err("bad provider name".into());
    }
    let path = dir.join(format!("{provider}.token"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|e| format!("can't create {}: {e}", dir.display()))?;
        // Replace rather than overwrite, so a looser older mode never survives.
        let _ = std::fs::remove_file(&path);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| format!("can't write {}: {e}", path.display()))?;
        f.write_all(token.as_bytes()).map_err(|e| e.to_string())?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        std::fs::write(&path, token).map_err(|e| format!("can't write {}: {e}", path.display()))?;
    }
    Ok(())
}

pub fn read_file(dir: &Path, provider: &str) -> Option<String> {
    if !valid_provider(provider) {
        return None;
    }
    let t = std::fs::read_to_string(dir.join(format!("{provider}.token"))).ok()?;
    let t = t.trim().to_string();
    (!t.is_empty()).then_some(t)
}

/// Store a provider's token. Errors never contain the token.
pub fn set(provider: &str, token: &str) -> Result<(), String> {
    let token = token.trim();
    if !valid_provider(provider) {
        return Err("bad provider name".into());
    }
    if !valid_token(token) {
        return Err("that doesn't look like an API token".into());
    }
    #[cfg(target_os = "macos")]
    if use_keychain() {
        // `security -i` reads commands from stdin, so the token is not in argv.
        let cmd =
            format!("add-generic-password -U -s {KEYCHAIN_SERVICE} -a {provider} -w {token}\n");
        let out = security(&["-i"], Some(&cmd)).ok_or("couldn't run `security`")?;
        // It exits 0 even when a command inside failed, and its stderr can quote
        // the command line, so that text is never echoed.
        let failed =
            !out.status.success() || String::from_utf8_lossy(&out.stderr).contains("security:");
        return if failed {
            Err("the macOS keychain refused the token".into())
        } else {
            Ok(())
        };
    }
    write_file(&dir().ok_or("no home directory")?, provider, token)
}

pub fn get(provider: &str) -> Option<String> {
    if !valid_provider(provider) {
        return None;
    }
    #[cfg(target_os = "macos")]
    if use_keychain() {
        let out = security(
            &[
                "find-generic-password",
                "-s",
                KEYCHAIN_SERVICE,
                "-a",
                provider,
                "-w",
            ],
            None,
        )?;
        if !out.status.success() {
            return None;
        }
        let t = String::from_utf8_lossy(&out.stdout).trim().to_string();
        return (!t.is_empty()).then_some(t);
    }
    read_file(&dir()?, provider)
}

pub fn clear(provider: &str) {
    if !valid_provider(provider) {
        return;
    }
    #[cfg(target_os = "macos")]
    if use_keychain() {
        let _ = security(
            &[
                "delete-generic-password",
                "-s",
                KEYCHAIN_SERVICE,
                "-a",
                provider,
            ],
            None,
        );
        return;
    }
    if let Some(d) = dir() {
        let _ = std::fs::remove_file(d.join(format!("{provider}.token")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_store_is_private_and_round_trips() {
        let d = std::env::temp_dir().join(format!("paddock-secrets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        write_file(&d, "forge", "abcdefgh12345").unwrap();
        assert_eq!(read_file(&d, "forge").as_deref(), Some("abcdefgh12345"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&d), 0o700);
            assert_eq!(mode(&d.join("forge.token")), 0o600);
        }
        assert!(write_file(&d, "../evil", "abcdefgh12345").is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn tokens_and_provider_names_are_validated() {
        assert!(valid_token("abcd1234|efgh"));
        assert!(!valid_token("short"));
        assert!(!valid_token("has space in it 12345"));
        assert!(!valid_token("quote'inside-the-token"));
        assert!(valid_provider("dply-edge"));
        assert!(!valid_provider("../x"));
        assert!(!valid_provider(""));
    }
}
