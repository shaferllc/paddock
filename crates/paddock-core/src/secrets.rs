//! Generated per-instance credentials, in `~/.paddock/services/<name>/secret`
//! (mode 0600, next to the data dir, never in `services.toml`). Four of them,
//! referenced as `{secret}`, `{secret2}`, `{secret3}` and `{secret4}`.

use std::path::{Path, PathBuf};

use crate::error::{CoreError, Result};

pub type Secrets = [String; 4];

const TOKENS: [&str; 4] = ["{secret}", "{secret2}", "{secret3}", "{secret4}"];

/// Replace the secret tokens in `s`. An instance without secrets (adopted, or
/// never started) gets empty strings.
pub fn fill(s: &str, secrets: &Secrets) -> String {
    TOKENS
        .iter()
        .zip(secrets)
        .fold(s.to_string(), |s, (t, v)| s.replace(t, v))
}

fn file(instance_dir: &Path) -> PathBuf {
    instance_dir.join("secret")
}

fn read(instance_dir: &Path) -> Option<Secrets> {
    let text = std::fs::read_to_string(file(instance_dir)).ok()?;
    let lines: Vec<String> = text.lines().map(str::to_string).collect();
    lines.try_into().ok()
}

/// The secrets of instance `name`, or empty strings when it has none.
pub fn of(home: Option<&str>, name: &str) -> Secrets {
    crate::paths::services_dir(home)
        .ok()
        .and_then(|d| read(&d.join(name)))
        .unwrap_or_default()
}

/// Read the instance's secrets, generating them the first time. They are never
/// regenerated: engines bake them into their data on first start.
pub fn ensure(instance_dir: &Path) -> Result<Secrets> {
    use ring::rand::SecureRandom;
    if let Some(s) = read(instance_dir) {
        return Ok(s);
    }
    let rng = ring::rand::SystemRandom::new();
    let mut out = Secrets::default();
    for s in &mut out {
        let mut b = [0u8; 16];
        rng.fill(&mut b)
            .map_err(|_| CoreError::Message("no system randomness".into()))?;
        *s = b.iter().map(|x| format!("{x:02x}")).collect();
    }
    std::fs::create_dir_all(instance_dir).map_err(|e| CoreError::io(instance_dir, e))?;
    write_private(&file(instance_dir), &format!("{}\n", out.join("\n")))
        .map_err(|e| CoreError::io(file(instance_dir), e))?;
    Ok(out)
}

/// Write a file only its owner can read.
pub fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)?.write_all(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_random_stable_and_private() {
        let root = std::env::temp_dir().join(format!("paddock-secrets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let a = ensure(&root.join("a")).unwrap();
        let b = ensure(&root.join("b")).unwrap();
        assert_ne!(a[0], b[0]);
        assert_ne!(a[0], a[1]);
        assert!(a.iter().all(|s| s.len() == 32));
        assert_eq!(ensure(&root.join("a")).unwrap(), a);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = std::fs::metadata(root.join("a/secret")).unwrap();
            assert_eq!(m.permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(fill("{secret}|{secret2}", &a), format!("{}|{}", a[0], a[1]));
        let _ = std::fs::remove_dir_all(&root);
    }
}
