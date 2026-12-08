//! Make text safe to paste into a bug report. Fails closed: a line that even
//! mentions a credential is dropped whole, and anything that looks like one
//! (known value, URL login, query string, long random string, email) is masked.
//!
//! [`SECRET_STORES`] and [`MIXED_STORES`] are the one list of where credentials
//! live. A new file that holds one belongs there.

use std::path::{Path, PathBuf};

/// Under `~/.paddock`: files and folders that hold nothing but credentials.
/// Every value in them is masked. Also covered by [`secret_words`]:
/// `services/*/secret`, the tinker token and `~/.dply/config.json`.
pub const SECRET_STORES: [&str; 6] = [
    "api-token",
    "secrets",
    "share",
    "ai-keys.json",
    "mail-smtp.toml",
    "state/ingest.json",
];

/// Under `~/.paddock`: configuration and state that can carry a credential
/// among ordinary words (webhook and ping URLs, remote connections, tunnels).
pub const MIXED_STORES: [&str; 12] = [
    "config.toml",
    "services.toml",
    "db-shares.json",
    "flags.json",
    "cron.json",
    "debugbar.json",
    "state",
    "tinker",
    "deploy",
    "boxes",
    "mocks",
    "profiles",
];

fn files(path: &Path, depth: u8, out: &mut Vec<PathBuf>) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    // ponytail: files over 4 MB and deeper than 4 folders are not read (build
    // caches live there); the pattern rules still apply to the report.
    if meta.is_file() && meta.len() <= 4 * 1024 * 1024 {
        out.push(path.to_path_buf());
    } else if meta.is_dir() && depth < 4 {
        for e in std::fs::read_dir(path).into_iter().flatten().flatten() {
            if e.file_name() != "build" {
                files(&e.path(), depth + 1, out);
            }
        }
    }
}

/// The words of `text` worth masking. `all` for a file that is only secrets;
/// otherwise plain lowercase words and addresses are left readable.
fn words(text: &str, all: bool, out: &mut Vec<String>) {
    let ordinary = |w: &str| {
        w.bytes().all(|b| b.is_ascii_lowercase())
            || w.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    };
    // Split with and without `/`, which is both a URL separator and base64.
    for delimiters in ["\"'`=:,;{}[]()<>@?&#", "\"'`=:,;{}[]()<>@?&#/"] {
        out.extend(
            text.split(|c: char| c.is_whitespace() || delimiters.contains(c))
                .filter(|w| w.len() >= 6 && (all || !ordinary(w)))
                .map(str::to_string),
        );
    }
}

/// Every value from Paddock's own stores, and from each site's `.env*` files and
/// git remotes, that must not appear in anything the user shares.
pub fn secret_words(home: Option<&str>, sites: &[PathBuf]) -> Vec<String> {
    let mut secret = Vec::new();
    let mut mixed = Vec::new();
    if let Ok(dir) = crate::paths::paddock_dir(home) {
        for s in SECRET_STORES {
            files(&dir.join(s), 0, &mut secret);
        }
        for s in MIXED_STORES {
            files(&dir.join(s), 0, &mut mixed);
        }
        for e in std::fs::read_dir(dir.join("services"))
            .into_iter()
            .flatten()
            .flatten()
        {
            secret.push(e.path().join("secret"));
        }
    }
    secret.extend(crate::paths::runtime_dir(home).map(|d| d.join("tinker-token")));
    secret.extend(crate::paths::dply_config(home));
    for site in sites {
        for e in std::fs::read_dir(site).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().starts_with(".env") {
                secret.push(e.path());
            }
        }
        mixed.push(site.join(".git/config"));
        mixed.push(site.join("paddock.toml"));
    }
    let mut out = Vec::new();
    for (list, all) in [(secret, true), (mixed, false)] {
        for f in list {
            let bytes = std::fs::read(f).unwrap_or_default();
            words(&String::from_utf8_lossy(&bytes), all, &mut out);
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Prefixes of well-known key formats, masked whatever their length.
const KEY_PREFIXES: [&str; 8] = [
    "sk_",
    "pk_",
    "rk_",
    "ghp_",
    "github_pat_",
    "xox",
    "AKIA",
    "eyJ",
];

const CREDENTIAL_WORDS: [&str; 15] = [
    "passphrase",
    "private key",
    "signature",
    "api-key",
    "password",
    "passwd",
    "pwd",
    "secret",
    "token",
    "authorization",
    "bearer",
    "cookie",
    "credential",
    "api_key",
    "apikey",
];

const MASK: &str = "[redacted]";

/// `known` are exact values that must never appear (from `.env` files, token
/// files); `home` is shown as `~`.
pub fn scrub(text: &str, known: &[String], home: &str) -> String {
    let mut known: Vec<&str> = known
        .iter()
        .map(String::as_str)
        .filter(|k| k.len() >= 4)
        .collect();
    // Longest first, so a value containing another is masked whole.
    known.sort_by_key(|k| std::cmp::Reverse(k.len()));
    let mut text = text.to_string();
    for k in known {
        text = text.replace(k, MASK);
    }
    if home.len() > 1 {
        text = text.replace(home, "~");
    }
    text.lines()
        .map(|line| {
            let lower = line.to_ascii_lowercase();
            if CREDENTIAL_WORDS.iter().any(|w| lower.contains(w)) {
                return "[line removed: it mentions a credential]".to_string();
            }
            line.split(' ').map(word).collect::<Vec<_>>().join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn word(w: &str) -> String {
    if KEY_PREFIXES.iter().any(|p| w.contains(p)) {
        return MASK.to_string();
    }
    // A URL keeps its scheme, host and path only.
    if let Some((scheme, rest)) = w.split_once("://") {
        // Host only: webhook and ping URLs carry their token in the path.
        let authority = rest.split(['?', '#']).next().unwrap_or_default();
        let (host, path) = match authority.split_once('/') {
            Some((h, p)) => (h, if p.is_empty() { "/" } else { "/..." }),
            None => (authority, ""),
        };
        let host = match host.rsplit_once('@') {
            Some((_, h)) => format!("{MASK}@{h}"),
            None => host.to_string(),
        };
        return format!("{scheme}://{}{path}", mask_runs(&host));
    }
    if let Some((path, _)) = w.split_once('?').filter(|(p, _)| p.contains('/')) {
        return format!("{}?{MASK}", mask_runs(path));
    }
    if w.split_once('@')
        .is_some_and(|(u, d)| !u.is_empty() && d.contains('.'))
    {
        return MASK.to_string();
    }
    mask_runs(w)
}

/// Mask runs of 16+ token characters that mix letters and digits.
fn mask_runs(s: &str) -> String {
    let token = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '=' | '_' | '-');
    let mut out = String::new();
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        let random = run.len() >= 16
            && run.chars().any(|c| c.is_ascii_digit())
            && run.chars().any(|c| c.is_ascii_alphabetic());
        out.push_str(if random { MASK } else { run });
        run.clear();
    };
    for c in s.chars() {
        if token(c) {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::scrub;

    #[test]
    fn nothing_secret_survives() {
        let known = vec!["canary-env-value".to_string()];
        let text = "\
connecting with canary-env-value now
DB_PASSWORD=hunter2
Authorization: Bearer abc
url postgres://admin:pw9@db.local:5432/x?sslkey=zz
GET /hook?sig=abc123
key sk_live_51H8abcdEFGH1234
from person@example.com
/Users/someone/Projects/shop started on port 8080";
        let out = scrub(text, &known, "/Users/someone");
        for leak in [
            "canary",
            "hunter2",
            "Bearer abc",
            "admin",
            "pw9",
            "sslkey",
            "sig=",
            "sk_live",
            "person@",
            "someone",
        ] {
            assert!(!out.contains(leak), "{leak} leaked:\n{out}");
        }
        assert!(
            out.contains("~/Projects/shop started on port 8080"),
            "{out}"
        );
    }

    #[test]
    fn urls_keep_only_their_host_and_known_key_formats_go() {
        let out = scrub(
            "ping https://hooks.example.com/services/T0/B0/abcdefgh key=eyJhbGci.x ghp_abc AKIAABC",
            &[],
            "/h/x",
        );
        assert_eq!(
            out,
            "ping https://hooks.example.com/... [redacted] [redacted] [redacted]"
        );
    }
}
