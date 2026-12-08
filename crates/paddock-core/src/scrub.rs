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

pub struct Secrets {
    /// Values that must not appear in anything the user shares.
    pub words: Vec<String>,
    /// A state file was too big, too deep or unreadable, so `words` may be
    /// short: leave free text such as logs out.
    pub incomplete: bool,
}

/// Most that is read from the credential stores before giving up.
const STRICT_BUDGET: u64 = 512 * 1024 * 1024;

struct Walk {
    seen: std::collections::HashSet<PathBuf>,
    read: u64,
    out: Secrets,
}

impl Walk {
    /// Read `path`, following symlinks. `strict` is a credential store: no size
    /// or depth limit, and anything unreadable is an error. Otherwise a skipped
    /// file marks the result incomplete.
    fn visit(&mut self, path: &Path, strict: bool, depth: u8) -> Result<(), String> {
        use std::io::ErrorKind::{NotADirectory, NotFound};
        let done = (|| -> std::io::Result<bool> {
            let meta = std::fs::metadata(path)?;
            if !self.seen.insert(std::fs::canonicalize(path)?) {
                return Ok(true);
            }
            if meta.is_file() {
                self.read += meta.len();
                if (!strict && meta.len() > 4 * 1024 * 1024) || self.read > STRICT_BUDGET {
                    return Ok(false);
                }
                let bytes = std::fs::read(path)?;
                words(
                    &String::from_utf8_lossy(&bytes),
                    strict,
                    &mut self.out.words,
                );
                return Ok(true);
            }
            // Neither a file nor a folder (a pipe, a device): not readable.
            if !meta.is_dir() || (!strict && depth >= 6) {
                return Ok(false);
            }
            for e in std::fs::read_dir(path)? {
                let e = e?;
                // Project code and build output inside a box or tinker cache.
                let code = ["node_modules", "vendor", ".git", "build", "target"];
                if !strict && code.iter().any(|c| e.file_name() == *c) {
                    continue;
                }
                self.visit(&e.path(), strict, depth + 1)
                    .map_err(std::io::Error::other)?;
            }
            Ok(true)
        })();
        match done {
            Ok(true) => Ok(()),
            Err(e) if matches!(e.kind(), NotFound | NotADirectory) => Ok(()),
            _ if !strict => {
                self.out.incomplete = true;
                Ok(())
            }
            Ok(false) => Err(format!("{} can't be read in full", path.display())),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }
}

/// Every value from Paddock's own stores, and from each site's `.env*` files and
/// git remotes. An error means a credential file could not be read, so nothing
/// should be shared.
pub fn secret_words(home: Option<&str>, sites: &[PathBuf]) -> Result<Secrets, String> {
    let dir = crate::paths::paddock_dir(home).map_err(|e| e.to_string())?;
    let mut strict: Vec<PathBuf> = SECRET_STORES.iter().map(|s| dir.join(s)).collect();
    let mut mixed: Vec<PathBuf> = MIXED_STORES.iter().map(|s| dir.join(s)).collect();
    let list = |d: &Path| -> Result<Vec<std::fs::DirEntry>, String> {
        match std::fs::read_dir(d) {
            Ok(r) => r
                .collect::<std::io::Result<_>>()
                .map_err(|e| format!("{}: {e}", d.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(format!("{}: {e}", d.display())),
        }
    };
    for e in list(&dir.join("services"))? {
        strict.push(e.path().join("secret"));
    }
    strict.extend(crate::paths::runtime_dir(home).map(|d| d.join("tinker-token")));
    strict.extend(crate::paths::dply_config(home));
    for site in sites {
        for e in list(site)? {
            if e.file_name().to_string_lossy().starts_with(".env") {
                strict.push(e.path());
            }
        }
        mixed.push(site.join(".git/config"));
        mixed.push(site.join("paddock.toml"));
    }
    let mut walk = Walk {
        seen: Default::default(),
        read: 0,
        out: Secrets {
            words: Vec::new(),
            incomplete: false,
        },
    };
    // Strict first: a file reached both ways must get the strict treatment.
    for p in &strict {
        walk.visit(p, true, 0)?;
    }
    for p in &mixed {
        walk.visit(p, false, 0)?;
    }
    walk.out.words.sort();
    walk.out.words.dedup();
    Ok(walk.out)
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
        // Userinfo goes first: a password may itself hold `/`, `?` or `#`.
        let (login, rest) = match rest.rsplit_once('@') {
            Some((_, after)) => (true, after),
            None => (false, rest),
        };
        // Then the host only: webhook and ping URLs carry their token in the path.
        let authority = rest.split(['?', '#']).next().unwrap_or_default();
        let (host, path) = match authority.split_once('/') {
            Some((h, p)) => (h, if p.is_empty() { "/" } else { "/..." }),
            None => (authority, ""),
        };
        // `user:word` with no `@` is a login cut off by a space, not a port.
        let odd_port = !host.ends_with(']')
            && host
                .rsplit_once(':')
                .is_some_and(|(_, p)| !p.bytes().all(|b| b.is_ascii_digit()));
        let host = match (login, odd_port) {
            (true, _) => format!("{MASK}@{}", mask_runs(host)),
            (false, true) => MASK.to_string(),
            (false, false) => mask_runs(host),
        };
        return format!("{scheme}://{}{path}", host);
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

    #[test]
    fn a_password_with_url_punctuation_never_shows() {
        for url in [
            "postgres://bob:pa/ss@db.local/x",
            "postgres://bob:pa?ss@db.local/x",
            "postgres://bob:pa#ss@db.local",
            "postgres://bob:pa@ss/w@db.local:5432",
            "postgres://bob:passw",
        ] {
            let out = scrub(url, &[], "/h/x");
            assert!(
                !out.contains("pa") || out.starts_with("postgres://[redacted]"),
                "{out}"
            );
            for leak in ["bob", "ss@", "passw", "pa/", "pa?", "pa#"] {
                assert!(!out.contains(leak), "{url} -> {out}");
            }
        }
        assert_eq!(
            scrub("http://127.0.0.1:80", &[], "/h/x"),
            "http://127.0.0.1:80"
        );
    }

    #[cfg(unix)]
    #[test]
    fn secret_stores_are_read_through_symlinks_and_limits_or_refused() {
        use super::secret_words;
        let home = std::env::temp_dir().join(format!("pdk-scrub-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let h = home.to_str().unwrap();
        let root = crate::paths::paddock_dir(Some(h)).unwrap();
        let deep = root.join("secrets/a/b/c/d/e/f/g/h");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("x"), "canaryDeepOne").unwrap();
        let elsewhere = home.join("elsewhere");
        let big = "x ".repeat(3 * 1024 * 1024) + "canaryBigLinked";
        std::fs::write(&elsewhere, big).unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join("api-token")).unwrap();
        // A loop must end.
        std::os::unix::fs::symlink(root.join("secrets"), deep.join("loop")).unwrap();
        let found = secret_words(Some(h), &[]).unwrap();
        for want in ["canaryDeepOne", "canaryBigLinked"] {
            assert!(found.words.iter().any(|w| w == want), "{want}");
        }
        assert!(!found.incomplete);

        // Too big a state file: said, not skipped in silence.
        std::fs::write(root.join("cron.json"), vec![b'x'; 5 * 1024 * 1024]).unwrap();
        assert!(secret_words(Some(h), &[]).unwrap().incomplete);

        // An unreadable credential file stops the report.
        std::os::unix::fs::symlink("/dev/null", root.join("ai-keys.json")).unwrap();
        assert!(secret_words(Some(h), &[]).is_err());
        std::fs::remove_dir_all(home).ok();
    }
}
