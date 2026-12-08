//! Vocabulary for `paddock share`: which provider carries a site's tunnel, the
//! per-site options stored in config, and the Cloudflare connector token store.
//!
//! Two providers sit behind one UX:
//!
//! * **jetty** — a reserved label on the user's own Jetty service; the URL is
//!   permanent. This is the default for every site that predates providers.
//! * **cloudflare** — `cloudflared`. With no hostname it is a *quick tunnel*
//!   (a random `*.trycloudflare.com` URL that changes on every restart). With a
//!   hostname plus a connector token it is a *named tunnel*, whose public
//!   hostname is whatever the user configured in Cloudflare.
//!
//! The token is a credential. It lives in the OS keychain (macOS) or a 0600
//! file, is read only by the daemon when it spawns `cloudflared`, and is handed
//! to the child through the environment — never argv, config, logs or errors.

#[cfg(unix)]
use std::io::Write;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const PROVIDER_JETTY: &str = "jetty";
pub const PROVIDER_CLOUDFLARE: &str = "cloudflare";
pub const PROVIDER_NGROK: &str = "ngrok";
pub const PROVIDER_EXPOSE: &str = "expose";
pub const PROVIDER_PINGGY: &str = "pinggy";

/// The providers that are one agent process announcing its own URL, and that
/// keep their own login (Paddock stores no credential for them).
pub const AGENTS: [&str; 3] = [PROVIDER_NGROK, PROVIDER_EXPOSE, PROVIDER_PINGGY];

/// Keychain service name for the Cloudflare connector token.
pub const KEYCHAIN_SERVICE: &str = "paddock-cloudflared";
#[cfg(target_os = "macos")]
const KEYCHAIN_ACCOUNT: &str = "default";

/// `share` value for a Cloudflare quick tunnel: the "on" switch has no label to
/// hold, and a real hostname always contains a dot, so this can't collide.
pub const QUICK_MARKER: &str = "quick";

/// Per-site sharing options beyond the on-switch (`Link::share`). Flattened into
/// the link, and every field is skipped when unset, so a config that never
/// shared anything round-trips unchanged.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ShareOptions {
    /// `"jetty"` or `"cloudflare"`. `None` = jetty, which is what every site
    /// that was shared before providers existed is using.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_provider: Option<String>,
    /// Public hostname of a Cloudflare *named* tunnel (display + URL only; the
    /// real mapping lives in Cloudflare).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_hostname: Option<String>,
    /// Basic-auth gate enforced by the paddock proxy while the site is shared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_auth: Option<ShareAuth>,
    /// Absolute unix time (seconds) at which sharing switches itself off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_expires_at: Option<i64>,
}

/// A stored basic-auth credential. The password itself is never kept: only a
/// salted PBKDF2-HMAC-SHA256 hash (see `paddockd::shareauth`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShareAuth {
    pub user: String,
    /// Hex, 16 random bytes.
    pub salt: String,
    /// Hex, 32 bytes.
    pub hash: String,
    pub iterations: u32,
}

impl ShareOptions {
    pub fn provider(&self) -> &str {
        self.share_provider.as_deref().unwrap_or(PROVIDER_JETTY)
    }

    /// Whether the auto-off time has been reached.
    pub fn expired(&self, now: i64) -> bool {
        self.share_expires_at.is_some_and(|t| t <= now)
    }
}

/// Parse `90s`, `30m`, `2h`, `1d` (a bare number is minutes) into seconds.
pub fn parse_duration(s: &str) -> Result<u64, String> {
    let s = s.trim().to_lowercase();
    if s.is_empty() {
        return Err("empty duration — try `2h`".into());
    }
    let (num, unit) = match s.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((i, _)) => s.split_at(i),
        None => (s.as_str(), "m"),
    };
    let bad = || format!("`{s}` isn't a duration — try `30m`, `2h` or `1d`");
    let n: u64 = num.parse().map_err(|_| bad())?;
    let mult = match unit {
        "s" => 1,
        "m" | "min" => 60,
        "h" | "hr" => 3600,
        "d" => 86400,
        _ => return Err(bad()),
    };
    let secs = n.saturating_mul(mult);
    if secs == 0 {
        return Err("an expiry of zero would turn sharing off immediately".into());
    }
    if secs > 30 * 86400 {
        return Err("expiry is capped at 30 days".into());
    }
    Ok(secs)
}

/// A public hostname for a named tunnel: dotted labels, no scheme/path/port.
pub fn valid_hostname(h: &str) -> bool {
    let h = h.trim();
    h.len() <= 253
        && h.contains('.')
        && h.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

/// What a connector token looks like: Cloudflare's are base64 of a small JSON
/// blob. Restricting the alphabet also means the keychain command line (see
/// [`set_token`]) needs no quoting.
pub fn valid_token(t: &str) -> bool {
    t.len() >= 20
        && t.len() <= 4096
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || "+/=_-.".contains(c))
}

// ---- token store ---------------------------------------------------------------------

#[cfg(target_os = "macos")]
fn isolated() -> bool {
    crate::env::var_os("PADDOCKD_ISOLATED").is_some_and(|v| !v.is_empty() && v != "0")
}

/// The macOS keychain, except under the e2e harness: a test must never write to
/// the login keychain, so an isolated process uses the file store in its HOME.
#[cfg(target_os = "macos")]
fn use_keychain() -> bool {
    !isolated()
}

fn token_file() -> Option<PathBuf> {
    Some(
        crate::paths::paddock_dir(None)
            .ok()?
            .join("share")
            .join("cloudflared.token"),
    )
}

#[cfg(target_os = "macos")]
fn security(args: &[&str], stdin: Option<&str>) -> Option<std::process::Output> {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new("/usr/bin/security");
    cmd.args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    if let (Some(text), Some(mut si)) = (stdin, child.stdin.take()) {
        let _ = si.write_all(text.as_bytes());
    }
    child.wait_with_output().ok()
}

/// Store the connector token. Errors never contain the token.
pub fn set_token(token: &str) -> Result<(), String> {
    let token = token.trim();
    if !valid_token(token) {
        return Err(
            "that doesn't look like a Cloudflare tunnel token (it is a long \
                    base64 string from the Zero Trust dashboard)"
                .into(),
        );
    }
    #[cfg(target_os = "macos")]
    if use_keychain() {
        // `security -i` reads commands from stdin, so the token is not in argv
        // (where `ps` would show it to every process on the machine).
        let cmd = format!(
            "add-generic-password -U -s {KEYCHAIN_SERVICE} -a {KEYCHAIN_ACCOUNT} -w {token}\n"
        );
        let out = security(&["-i"], Some(&cmd)).ok_or("couldn't run `security`")?;
        // `security -i` exits 0 even when a command inside failed; it says so on
        // stderr. That text can quote the command line, so it is never echoed.
        let failed =
            !out.status.success() || String::from_utf8_lossy(&out.stderr).contains("security:");
        return if failed {
            Err("the macOS keychain refused the token".into())
        } else {
            Ok(())
        };
    }
    let path = token_file().ok_or("no home directory")?;
    let dir = path.parent().ok_or("bad token path")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|e| format!("can't create {}: {e}", dir.display()))?;
        // Replace rather than overwrite, so an older file with looser
        // permissions never keeps its mode.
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

/// The stored token, if any. Only the daemon should call this.
pub fn get_token() -> Option<String> {
    #[cfg(target_os = "macos")]
    if use_keychain() {
        let out = security(
            &[
                "find-generic-password",
                "-s",
                KEYCHAIN_SERVICE,
                "-a",
                KEYCHAIN_ACCOUNT,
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
    let t = std::fs::read_to_string(token_file()?).ok()?;
    let t = t.trim().to_string();
    (!t.is_empty()).then_some(t)
}

/// Whether a token is stored, without reading it (no keychain prompt).
pub fn has_token() -> bool {
    #[cfg(target_os = "macos")]
    if use_keychain() {
        return security(
            &[
                "find-generic-password",
                "-s",
                KEYCHAIN_SERVICE,
                "-a",
                KEYCHAIN_ACCOUNT,
            ],
            None,
        )
        .is_some_and(|o| o.status.success());
    }
    token_file().is_some_and(|p| p.is_file())
}

/// Forget the stored token.
pub fn clear_token() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    if use_keychain() {
        let _ = security(
            &[
                "delete-generic-password",
                "-s",
                KEYCHAIN_SERVICE,
                "-a",
                KEYCHAIN_ACCOUNT,
            ],
            None,
        );
        return Ok(());
    }
    if let Some(p) = token_file() {
        let _ = std::fs::remove_file(p);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_parse_and_are_bounded() {
        assert_eq!(parse_duration("90s"), Ok(90));
        assert_eq!(parse_duration("30m"), Ok(1800));
        assert_eq!(parse_duration("2h"), Ok(7200));
        assert_eq!(parse_duration("1d"), Ok(86400));
        assert_eq!(parse_duration("15"), Ok(900));
        assert!(parse_duration("").is_err());
        assert!(parse_duration("0m").is_err());
        assert!(parse_duration("soon").is_err());
        assert!(parse_duration("2w").is_err());
        assert!(parse_duration("99d").is_err());
    }

    #[test]
    fn hostnames_and_tokens_are_validated() {
        assert!(valid_hostname("demo.example.com"));
        assert!(!valid_hostname("demo"));
        assert!(!valid_hostname("https://demo.example.com"));
        assert!(!valid_hostname("demo.example.com/path"));
        assert!(!valid_hostname("-a.example.com"));
        assert!(valid_token("eyJhIjoiYWJjZGVmIiwidCI6InRva2VuIn0="));
        assert!(!valid_token("short"));
        assert!(!valid_token(
            "has spaces in it which would break the keychain"
        ));
        assert!(!valid_token("quote'inside-the-token-0123456789"));
    }

    #[test]
    fn unset_options_serialize_to_nothing() {
        let json = serde_json::to_string(&ShareOptions::default()).unwrap();
        assert_eq!(json, "{}");
        assert_eq!(ShareOptions::default().provider(), PROVIDER_JETTY);
    }

    #[test]
    fn expiry_is_an_absolute_time() {
        let o = ShareOptions {
            share_expires_at: Some(1_000),
            ..Default::default()
        };
        assert!(!o.expired(999));
        assert!(o.expired(1_000));
        assert!(o.expired(2_000));
        assert!(!ShareOptions::default().expired(i64::MAX));
    }

    #[test]
    fn an_old_link_round_trips_without_gaining_share_keys() {
        let old = r#"{"path":"/p","secure":false,"share":"legacy"}"#;
        let link: crate::config::Link = serde_json::from_str(old).unwrap();
        assert_eq!(link.share.as_deref(), Some("legacy"));
        assert_eq!(link.share_opts.provider(), PROVIDER_JETTY);
        let back = serde_json::to_string(&link).unwrap();
        assert!(back.contains("\"share\":\"legacy\""));
        assert!(!back.contains("share_provider") && !back.contains("share_auth"));
        // And a configured one keeps its keys beside `share`.
        let mut l = link;
        l.share_opts.share_provider = Some("cloudflare".into());
        let back = serde_json::to_string(&l).unwrap();
        let again: crate::config::Link = serde_json::from_str(&back).unwrap();
        assert_eq!(again.share_opts.provider(), PROVIDER_CLOUDFLARE);
    }

    #[test]
    fn a_token_error_never_quotes_the_token() {
        let secret = "not valid because it has spaces and is the secret value";
        let err = set_token(secret).unwrap_err();
        assert!(!err.contains("secret value"));
    }
}
