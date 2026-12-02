//! Laravel Reverb support: detecting it in a project, the command that runs it,
//! which request paths belong to it, and the `.env` it needs.
//!
//! Facts below come from the official docs (laravel.com/docs/reverb and the
//! Laravel Go/Rust WebSockets pages):
//! * `php artisan reverb:start --host=… --port=…` (Go/Rust: `laravel reverb:start`
//!   with the same flags);
//! * Reverb serves WebSockets at `/app` and its HTTP API at `/apps`;
//! * `REVERB_SERVER_HOST/PORT` are where the server *binds*, `REVERB_HOST/PORT/
//!   SCHEME` are where the app and browsers *connect* — different things.

use std::path::Path;

/// What kind of project runs Reverb, which decides the command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Laravel (PHP) with `laravel/reverb`: `php artisan reverb:start`.
    Php,
    /// Official Laravel for Go / Rust: `laravel reverb:start`.
    Laravel,
}

/// Whether `path` is a Reverb route. `/app` (the WebSocket endpoint) only counts
/// as Reverb's when the request is an Upgrade, because a Laravel app may well
/// have a plain `/app/...` page of its own; `/apps` (the API) never collides in
/// practice and is always Reverb's.
pub fn owns_path(path: &str, upgrade: bool) -> bool {
    let under = |prefix: &str| path == prefix || path.starts_with(&format!("{prefix}/"));
    (upgrade && under("/app")) || under("/apps")
}

/// Decide whether `project` can run Reverb. `adapter` is the site-type name
/// (`laravel-go`, `laravel-rust`) when the site has one.
pub fn detect(project: &Path, adapter: Option<&str>) -> Result<Kind, String> {
    match adapter {
        Some("laravel-go") => return Ok(Kind::Laravel),
        Some("laravel-rust") => {
            let cargo = std::fs::read_to_string(project.join("Cargo.toml")).unwrap_or_default();
            if cargo.contains("reverb") {
                return Ok(Kind::Laravel);
            }
            return Err(
                "Laravel Rust runs Reverb only with the `reverb` Cargo feature — add \
                        it to the laravel-rust dependency in Cargo.toml."
                    .into(),
            );
        }
        Some(other) => return Err(format!("`{other}` sites have no Reverb support.")),
        None => {}
    }
    if has_package(project) {
        Ok(Kind::Php)
    } else if project.join("artisan").is_file() {
        Err(
            "laravel/reverb isn't installed — run `php artisan install:broadcasting` \
             (or `composer require laravel/reverb`)."
                .into(),
        )
    } else {
        Err("not a Laravel project (no `artisan`).".into())
    }
}

/// `laravel/reverb` in composer.json (require or require-dev) or in `vendor/`.
pub fn has_package(project: &Path) -> bool {
    if project.join("vendor/laravel/reverb").is_dir() {
        return true;
    }
    let Ok(raw) = std::fs::read_to_string(project.join("composer.json")) else {
        return false;
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    ["require", "require-dev"]
        .iter()
        .any(|k| json.get(k).and_then(|r| r.get("laravel/reverb")).is_some())
}

/// Whether the project has published `config/reverb.php`.
pub fn has_config(project: &Path) -> bool {
    project.join("config/reverb.php").is_file()
}

/// Arguments to `reverb:start` for a loopback server on `port`.
pub fn start_args(port: u16) -> Vec<String> {
    vec![
        "reverb:start".into(),
        "--host=127.0.0.1".into(),
        format!("--port={port}"),
    ]
}

/// Whether the project's `.env` already has the three credentials Reverb needs.
pub fn has_credentials(project: &Path) -> bool {
    ["REVERB_APP_ID", "REVERB_APP_KEY", "REVERB_APP_SECRET"]
        .iter()
        .all(|k| {
            crate::adapter::dotenv_get(project, k)
                .map(|v| !v.is_empty())
                .unwrap_or(false)
        })
}

/// Insert or replace `KEY=value` lines, leaving every other line (comments,
/// ordering, other keys) exactly as it was. A key already present is replaced in
/// place (its last assignment, which is the one that wins); a new key is appended.
pub fn upsert_env(text: &str, pairs: &[(String, String)]) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    for (key, value) in pairs {
        let new = format!("{key}={value}");
        let found = lines.iter().rposition(|l| {
            let l = l.trim_start();
            if l.starts_with('#') {
                return false;
            }
            let l = l.strip_prefix("export ").unwrap_or(l);
            l.split_once('=').map(|(k, _)| k.trim() == key) == Some(true)
        });
        match found {
            Some(i) => lines[i] = new,
            None => lines.push(new),
        }
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// A random lowercase-hex string of `len` chars from the OS entropy source.
pub fn random_hex(len: usize) -> String {
    use std::io::Read;
    let mut bytes = vec![0u8; len.div_ceil(2)];
    let ok = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_ok();
    if !ok {
        // No /dev/urandom (Windows): time + pid are not a secret worth guarding
        // for a local dev credential, but are still distinct per project.
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
            ^ ((std::process::id() as u128) << 64);
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = (seed.rotate_left((i as u32 * 7) % 128) >> (i % 8)) as u8;
        }
    }
    let mut s: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    s.truncate(len);
    s
}

/// What `merge_env` did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct EnvChange {
    /// Keys written or changed.
    pub written: Vec<String>,
    /// Credentials that were generated because they were absent.
    pub generated: Vec<String>,
}

/// Write the Reverb settings a site needs into `<project>/.env`.
///
/// * `REVERB_APP_ID/KEY/SECRET`: kept if present and non-empty, else generated.
/// * `REVERB_HOST/PORT/SCHEME`: where browsers and the app *connect* — the
///   site's own host on the https (or http) listener, because paddock routes
///   `/app` and `/apps` there. Always set.
/// * `VITE_REVERB_*`: mirrors of the above for Echo, as `${REVERB_*}`
///   references like Laravel's own installer writes.
///
/// Nothing else in the file is touched.
pub fn merge_env(
    project: &Path,
    host: &str,
    secure: bool,
    public_port: u16,
) -> std::io::Result<EnvChange> {
    let path = project.join(".env");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let mut change = EnvChange::default();
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut cred = |key: &str, generated: String, pairs: &mut Vec<(String, String)>| {
        let have = crate::adapter::dotenv_get(project, key).filter(|v| !v.is_empty());
        if have.is_none() {
            pairs.push((key.to_string(), generated));
            change.generated.push(key.to_string());
        }
    };
    let id: String = random_hex(8)
        .chars()
        .map(|c| char::from(b'0' + (c.to_digit(16).unwrap_or(0) % 10) as u8))
        .collect();
    cred("REVERB_APP_ID", id, &mut pairs);
    cred("REVERB_APP_KEY", random_hex(20), &mut pairs);
    cred("REVERB_APP_SECRET", random_hex(20), &mut pairs);
    for (k, v) in [
        ("REVERB_HOST", host.to_string()),
        ("REVERB_PORT", public_port.to_string()),
        (
            "REVERB_SCHEME",
            if secure { "https" } else { "http" }.to_string(),
        ),
        ("VITE_REVERB_APP_KEY", "\"${REVERB_APP_KEY}\"".to_string()),
        ("VITE_REVERB_HOST", "\"${REVERB_HOST}\"".to_string()),
        ("VITE_REVERB_PORT", "\"${REVERB_PORT}\"".to_string()),
        ("VITE_REVERB_SCHEME", "\"${REVERB_SCHEME}\"".to_string()),
    ] {
        pairs.push((k.to_string(), v));
    }
    // Only rewrite what actually differs, so a re-run is a no-op.
    let current = |k: &str| crate::adapter::dotenv_get(project, k);
    pairs.retain(|(k, v)| {
        let same = current(k).as_deref() == Some(v.trim_matches('"'));
        !same || !text.contains(&format!("{k}="))
    });
    if pairs.is_empty() {
        return Ok(change);
    }
    change.written = pairs.iter().map(|(k, _)| k.clone()).collect();
    std::fs::write(&path, upsert_env(&text, &pairs))?;
    Ok(change)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("paddock-reverb-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn paths() {
        assert!(owns_path("/app/key", true));
        assert!(owns_path("/app", true));
        assert!(!owns_path("/app/dashboard", false), "plain app page");
        assert!(owns_path("/apps/1/events", false));
        assert!(!owns_path("/application", true));
        assert!(!owns_path("/apps-list", false));
    }

    #[test]
    fn detection() {
        let d = tmp("detect");
        assert!(detect(&d, None).unwrap_err().contains("not a Laravel"));
        std::fs::write(d.join("artisan"), "").unwrap();
        assert!(detect(&d, None).unwrap_err().contains("isn't installed"));
        std::fs::write(
            d.join("composer.json"),
            r#"{"require":{"laravel/reverb":"^1.0"}}"#,
        )
        .unwrap();
        assert_eq!(detect(&d, None), Ok(Kind::Php));
        assert_eq!(detect(&d, Some("laravel-go")), Ok(Kind::Laravel));
        assert!(detect(&d, Some("laravel-rust")).is_err());
        assert!(detect(&d, Some("goravel")).is_err());
        let v = tmp("vendor");
        std::fs::create_dir_all(v.join("vendor/laravel/reverb")).unwrap();
        assert_eq!(detect(&v, None), Ok(Kind::Php));
    }

    #[test]
    fn env_merge_keeps_other_keys_and_existing_credentials() {
        let d = tmp("env");
        std::fs::write(
            d.join(".env"),
            "APP_NAME=x\n# REVERB_HOST=old\nREVERB_APP_KEY=mykey\nBROADCAST_CONNECTION=log\nREVERB_PORT=8080\n",
        )
        .unwrap();
        let ch = merge_env(&d, "shop.test", true, 443).unwrap();
        let out = std::fs::read_to_string(d.join(".env")).unwrap();
        assert!(out.contains("APP_NAME=x\n"));
        assert!(out.contains("# REVERB_HOST=old\n"), "comment untouched");
        assert!(out.contains("BROADCAST_CONNECTION=log\n"));
        assert!(out.contains("REVERB_APP_KEY=mykey\n"), "kept");
        assert!(out.contains("REVERB_HOST=shop.test\n"));
        assert!(out.contains("REVERB_PORT=443\n"), "replaced in place");
        assert!(!out.contains("REVERB_PORT=8080"));
        assert!(out.contains("REVERB_SCHEME=https\n"));
        assert!(out.contains("VITE_REVERB_HOST=\"${REVERB_HOST}\"\n"));
        assert_eq!(
            ch.generated,
            vec!["REVERB_APP_ID".to_string(), "REVERB_APP_SECRET".to_string()]
        );
        assert!(has_credentials(&d));
        let first = std::fs::read_to_string(d.join(".env")).unwrap();
        let again = merge_env(&d, "shop.test", true, 443).unwrap();
        assert_eq!(again, EnvChange::default(), "second run is a no-op");
        assert_eq!(first, std::fs::read_to_string(d.join(".env")).unwrap());
    }

    #[test]
    fn env_is_created_when_missing_and_http_uses_port_80() {
        let d = tmp("noenv");
        merge_env(&d, "a.test", false, 80).unwrap();
        let out = std::fs::read_to_string(d.join(".env")).unwrap();
        assert!(out.contains("REVERB_SCHEME=http\n") && out.contains("REVERB_PORT=80\n"));
        assert_eq!(random_hex(20).len(), 20);
        assert_ne!(random_hex(20), random_hex(20));
    }
}
