//! Environment tags and the opt-in remote-ingest tokens.
//!
//! Every captured event carries an `environment` (`local` by default). Remote
//! ingest lets a staging or production app post events to this machine through a
//! tunnel the user runs themselves; it is off until `paddock ingest enable`, each
//! environment has its own bearer token, and the token (not the payload) decides
//! the environment an event is filed under. Tokens live in
//! `~/.paddock/state/ingest.json` (mode 0600) and are never logged.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const LOCAL: &str = "local";
/// Loopback port of the remote-ingest listener. 9912 dumps, 9913 webhooks, 9914 outbound, 4318 traces.
pub const DEFAULT_PORT: u16 = 9915;

pub fn port() -> u16 {
    crate::env::var("PADDOCK_INGEST_PORT")
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_PORT)
}

/// Normalise a user-supplied environment name: `prod` -> `production`,
/// `stage` -> `staging`, `dev`/`development`/`testing`/empty -> `local`; anything
/// else stays lowercase if it is a short `[a-z0-9._-]` name, otherwise `local`.
pub fn normalize_env(raw: &str) -> String {
    let s = raw.trim().to_lowercase();
    match s.as_str() {
        "" | "dev" | "development" | "testing" | "test" | "local" => LOCAL.into(),
        "prod" | "production" => "production".into(),
        "stage" | "staging" => "staging".into(),
        _ if s.len() <= 32
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) =>
        {
            s
        }
        _ => LOCAL.into(),
    }
}

/// An environment name a token may be issued for (already normalised, not `local`).
pub fn valid_remote_env(env: &str) -> bool {
    env != LOCAL && normalize_env(env) == env
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Token {
    pub env: String,
    pub token: String,
    /// Optional fixed site label for events arriving with this token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    pub created: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub tokens: Vec<Token>,
}

pub fn path(home: Option<&str>) -> anyhow::Result<PathBuf> {
    Ok(crate::paths::state_dir(home)?.join("ingest.json"))
}

fn fresh() -> String {
    let mut b = [0u8; 24];
    getrandom::getrandom(&mut b).expect("os randomness");
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("pdk_{hex}")
}

impl Config {
    pub fn load(p: &Path) -> Config {
        std::fs::read_to_string(p)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, p: &Path) -> anyhow::Result<()> {
        use std::io::Write;
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
            #[cfg(unix)]
            std::fs::set_permissions(d, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        }
        let tmp = p.with_extension("tmp");
        let _ = std::fs::remove_file(&tmp);
        // Born 0600: the token is never on disk with wider permissions, not even briefly.
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let mut f = o.open(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(self)?)?;
        f.sync_all()?;
        std::fs::rename(&tmp, p)?;
        Ok(())
    }

    pub fn enabled(&self) -> bool {
        !self.tokens.is_empty()
    }

    /// Issue (or, when one exists, keep) the token for `env`.
    pub fn enable(&mut self, env: &str, site: Option<String>) -> anyhow::Result<&Token> {
        let env = normalize_env(env);
        anyhow::ensure!(
            valid_remote_env(&env),
            "pick a non-local environment such as production or staging"
        );
        if let Some(site) = &site {
            anyhow::ensure!(
                crate::debugbar::valid_site(site),
                "`{site}` is not a valid site label"
            );
        }
        if !self.tokens.iter().any(|t| t.env == env) {
            self.tokens.push(Token {
                env: env.clone(),
                token: fresh(),
                site: None,
                created: now(),
            });
        }
        let t = self.tokens.iter_mut().find(|t| t.env == env).unwrap();
        if site.is_some() {
            t.site = site;
        }
        Ok(t)
    }

    /// Replace the token for `env`; the old one stops working at once.
    pub fn rotate(&mut self, env: &str) -> anyhow::Result<&Token> {
        let env = normalize_env(env);
        let t = self
            .tokens
            .iter_mut()
            .find(|t| t.env == env)
            .ok_or_else(|| anyhow::anyhow!("remote ingest is not enabled for `{env}`"))?;
        t.token = fresh();
        t.created = now();
        Ok(t)
    }

    /// Drop one environment's token, or every token when `env` is `None`.
    pub fn disable(&mut self, env: Option<&str>) -> usize {
        let before = self.tokens.len();
        match env.map(normalize_env) {
            Some(e) => self.tokens.retain(|t| t.env != e),
            None => self.tokens.clear(),
        }
        before - self.tokens.len()
    }

    /// The token record matching `presented`, compared in constant time against every
    /// stored token (no early exit, so timing reveals neither which nor how much matched).
    pub fn find(&self, presented: &str) -> Option<&Token> {
        let mut hit = None;
        for t in &self.tokens {
            if bool::from(subtle::ConstantTimeEq::ct_eq(
                t.token.as_bytes(),
                presented.as_bytes(),
            )) {
                hit = Some(t);
            }
        }
        hit
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The bearer token a request presents: `Authorization: Bearer`, `X-Paddock-Token`,
/// or the `sentry_key` of an `X-Sentry-Auth` header (a Sentry SDK pointed at a DSN).
pub fn presented_token(
    authorization: Option<&str>,
    x_token: Option<&str>,
    sentry_auth: Option<&str>,
) -> Option<String> {
    if let Some(t) = authorization.and_then(|a| {
        a.strip_prefix("Bearer ")
            .or_else(|| a.strip_prefix("bearer "))
    }) {
        return Some(t.trim().to_string());
    }
    if let Some(t) = x_token {
        return Some(t.trim().to_string());
    }
    sentry_auth.and_then(|a| {
        a.split([',', ' '])
            .find_map(|p| p.trim().strip_prefix("sentry_key="))
            .map(str::to_string)
    })
}

/// What a user pastes into their staging/production app. `base` is the public URL of
/// their tunnel, e.g. `https://paddock.example.com`.
pub fn dsn(token: &str, base: &str) -> String {
    let (scheme, host) = base
        .trim_end_matches('/')
        .split_once("://")
        .unwrap_or(("https", base));
    format!("{scheme}://{token}@{host}/1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_normalise() {
        for (a, b) in [
            ("", "local"),
            (" Prod ", "production"),
            ("STAGE", "staging"),
            ("dev", "local"),
            ("qa-2", "qa-2"),
            ("bad name!", "local"),
        ] {
            assert_eq!(normalize_env(a), b, "{a:?}");
        }
        assert!(
            valid_remote_env("staging") && !valid_remote_env("local") && !valid_remote_env("Prod")
        );
    }

    #[test]
    fn tokens_are_per_env_rotate_and_match_exactly() {
        let mut c = Config::default();
        let prod = c.enable("prod", None).unwrap().token.clone();
        let stg = c
            .enable("staging", Some("shop".into()))
            .unwrap()
            .token
            .clone();
        assert_ne!(prod, stg);
        assert_eq!(
            c.enable("production", None).unwrap().token,
            prod,
            "enable is idempotent"
        );
        assert_eq!(c.find(&stg).unwrap().env, "staging");
        assert!(
            c.find("").is_none()
                && c.find(&prod[..prod.len() - 1]).is_none()
                && c.find("pdk_nope").is_none()
        );
        let new = c.rotate("production").unwrap().token.clone();
        assert!(c.find(&prod).is_none() && c.find(&new).is_some());
        assert_eq!(c.disable(Some("staging")), 1);
        assert!(c.find(&stg).is_none() && c.enabled());
        assert_eq!(c.disable(None), 1);
        assert!(!c.enabled() && c.enable("local", None).is_err());
    }

    #[test]
    fn token_sources() {
        assert_eq!(
            presented_token(Some("Bearer abc"), None, None).as_deref(),
            Some("abc")
        );
        assert_eq!(presented_token(None, Some("x"), None).as_deref(), Some("x"));
        assert_eq!(
            presented_token(
                None,
                None,
                Some("Sentry sentry_version=7, sentry_key=k1, sentry_client=a")
            )
            .as_deref(),
            Some("k1")
        );
        assert_eq!(presented_token(None, None, None), None);
    }

    #[cfg(unix)]
    #[test]
    fn file_roundtrip_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("pdk-ing-{}", std::process::id()));
        let p = d.join("ingest.json");
        let mut c = Config::default();
        c.enable("production", None).unwrap();
        c.save(&p).unwrap();
        assert_eq!(Config::load(&p), c);
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = std::fs::remove_dir_all(d);
    }
}
