//! Make text safe to paste into a bug report. Fails closed: a line that even
//! mentions a credential is dropped whole, and anything that looks like one
//! (known value, URL login, query string, long random string, email) is masked.

const CREDENTIAL_WORDS: [&str; 11] = [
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
    // A URL keeps its scheme, host and path only.
    if let Some((scheme, rest)) = w.split_once("://") {
        let rest = rest.split(['?', '#']).next().unwrap_or_default();
        let rest = match rest.rsplit_once('@') {
            Some((_, host)) => format!("{MASK}@{host}"),
            None => rest.to_string(),
        };
        return format!("{scheme}://{}", mask_runs(&rest));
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
}
