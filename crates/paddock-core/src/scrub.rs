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
    if let Some((scheme, rest)) = w.split_once("://") {
        return url(scheme, rest);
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

/// A URL keeps its scheme and host, and nothing it is not sure about. Anything
/// unusual becomes `scheme://[redacted]`, because parsers disagree about where
/// a login ends once a password holds `@`, `/`, `?` or `#`.
fn url(scheme: &str, rest: &str) -> String {
    // Whatever else sits before `://` is not a scheme and may be a secret.
    let rfc3986 = scheme.len() <= 16
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b));
    if !rfc3986 {
        return MASK.to_string();
    }
    // A key can be shaped like a scheme too.
    let scheme = &mask_runs(scheme);
    let hidden = || format!("{scheme}://{MASK}");
    let (login, after) = match rest.rsplit_once('@') {
        Some((before, after)) if !before.contains(['/', '?', '#']) => (true, after),
        Some(_) => return hidden(),
        None => (false, rest),
    };
    let end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let (host, tail) = after.split_at(end);
    if !is_host(host) {
        return hidden();
    }
    // Webhook and ping URLs carry their token in the path or query.
    match (login, tail) {
        (true, _) => format!("{scheme}://{MASK}@{}", mask_runs(host)),
        (false, "") => format!("{scheme}://{}", mask_runs(host)),
        (false, "/") => format!("{scheme}://{}/", mask_runs(host)),
        (false, _) => format!("{scheme}://{}/...", mask_runs(host)),
    }
}

/// Exactly `name[:port]` or `[ipv6][:port]`.
fn is_host(h: &str) -> bool {
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    if let Some(v6) = h.strip_prefix('[') {
        let Some((addr, port)) = v6.split_once(']') else {
            return false;
        };
        return !addr.is_empty()
            && addr
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
            && (port.is_empty() || port.strip_prefix(':').is_some_and(digits));
    }
    let (name, port) = match h.split_once(':') {
        Some((n, p)) => (n, Some(p)),
        None => (h, None),
    };
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        && port.is_none_or(digits)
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

    #[test]
    fn adversarial_urls_leak_nothing() {
        // `Zq7` marks every secret part.
        for url in [
            "postgres://u:Zq7?x@db.local/x",
            "postgres://u:Zq7#x@db.local/x",
            "postgres://u:Zq7/x@db.local/x",
            "postgres://u:a@Zq7@db.local/x",
            "postgres://u:a?b@Zq7",
            "postgres://u:a#b@Zq7.example",
            "https://u:pw@h.example/p?next=a@Zq7",
            "https://h.example/p?email=a@Zq7",
            "https://h.example/p#a@Zq7",
            "https://h.example?k=Zq7",
            "https://h.example#Zq7",
            "https://u:pw@h.example?k=Zq7#Zq7",
            "https://u:pw@h.example/Zq7",
            "https://h.example/?r=http://u:Zq7@x",
            "redis://:Zq7",
            "redis://:Zq7@",
            "http://[::1]Zq7",
            "http://h.example:Zq7/",
            "http://a%40Zq7/",
        ] {
            let out = scrub(url, &[], "/h/x");
            assert!(!out.contains("Zq7"), "{url} -> {out}");
        }
        for (url, want) in [
            ("http://127.0.0.1:80", "http://127.0.0.1:80"),
            ("http://[::1]:5432/db", "http://[::1]:5432/..."),
            (
                "redis://u:pw@cache:6379?x=1",
                "redis://[redacted]@cache:6379",
            ),
        ] {
            assert_eq!(scrub(url, &[], "/h/x"), want);
        }
    }

    #[test]
    fn nothing_before_the_scheme_survives() {
        for text in [
            "Zq7=https://h.example",
            "k:Zq7://h.example",
            "Zq7@https://h.example",
            "Zq7,postgres://u:pw@db.local",
            "Zq7_Zq7://h.example",
            "7Zq7://h.example",
            "Zq7aaaaaaaaaaaaaaaaaaaa://h.example",
        ] {
            assert_eq!(scrub(text, &[], "/h/x"), "[redacted]", "{text}");
        }
        assert_eq!(
            scrub("git+ssh://h.example", &[], "/h/x"),
            "git+ssh://h.example"
        );
    }
}

#[cfg(test)]
mod scheme_shaped_key {
    #[test]
    fn is_masked() {
        let out = super::url("Ab12Cd34Ef56Gh78", "h.example");
        assert!(!out.contains("Ab12Cd34"), "{out}");
    }
}
