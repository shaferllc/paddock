//! URLs that probe tools (load test, API client, ...) are pointed at: real http(s)
//! sites, validated once, with credentials refused so they can never reach a log.

#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub https: bool,
    /// Lowercase host (no brackets).
    pub host: String,
    pub port: u16,
    /// Path plus query, always starting with `/`.
    pub path: String,
}

impl Target {
    /// `http://` or `https://` only; no `user:pass@`; no control characters or spaces.
    pub fn parse(url: &str) -> Result<Target, String> {
        let url = url.trim();
        if url.is_empty() || url.len() > 2048 || !url.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("that isn't a usable URL (no spaces or control characters, under 2048 bytes)".into());
        }
        let (https, rest) = if let Some(r) = url.strip_prefix("https://") {
            (true, r)
        } else if let Some(r) = url.strip_prefix("http://") {
            (false, r)
        } else {
            return Err("the URL must start with http:// or https://".into());
        };
        let (auth, path) = match rest.find(['/', '?', '#']) {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        if auth.contains('@') {
            return Err("no user:password@ in the URL; send credentials in a header instead".into());
        }
        let (host, port) = if let Some(r) = auth.strip_prefix('[') {
            let (h, p) = r.split_once(']').ok_or("bad IPv6 host")?;
            (h, p.strip_prefix(':'))
        } else {
            match auth.rsplit_once(':') {
                Some((h, p)) => (h, Some(p)),
                None => (auth, None),
            }
        };
        let port = match port {
            Some(p) => p.parse::<u16>().ok().filter(|p| *p != 0).ok_or("bad port")?,
            None if https => 443,
            None => 80,
        };
        let host = host.to_ascii_lowercase();
        if host.is_empty() || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b)) {
            return Err("the URL needs a valid host".into());
        }
        let path = path.split('#').next().unwrap_or("");
        let path = if path.is_empty() {
            "/".to_string()
        } else if path.starts_with('?') {
            format!("/{path}")
        } else {
            path.to_string()
        };
        Ok(Target { https, host, port, path })
    }

    /// Loopback, `localhost`, or a `.test`/`.localhost` name: somewhere this machine serves.
    pub fn is_local(&self) -> bool {
        matches!(self.host.as_str(), "localhost" | "::1")
            || self.host.ends_with(".test")
            || self.host.ends_with(".localhost")
            || self.host.starts_with("127.")
    }

    /// `scheme://host[:port]` for display and logs; never includes the path or query.
    pub fn origin(&self) -> String {
        let default = if self.https { 443 } else { 80 };
        let h = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        format!(
            "{}://{}{}",
            if self.https { "https" } else { "http" },
            h,
            if self.port == default { String::new() } else { format!(":{}", self.port) }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_refuses() {
        let t = Target::parse("https://Staging.Example.com/a?b=1#x").unwrap();
        assert_eq!((t.https, t.host.as_str(), t.port, t.path.as_str()), (true, "staging.example.com", 443, "/a?b=1"));
        assert_eq!(t.origin(), "https://staging.example.com");
        assert_eq!(Target::parse("http://x.test:8080").unwrap().path, "/");
        assert_eq!(Target::parse("http://x.test?a=1").unwrap().path, "/?a=1");
        for bad in ["ftp://x.com", "https://u:p@x.com/", "https://", "http://a b.com", "https://x.com:0", "x.com", "http://x.com:99999"] {
            assert!(Target::parse(bad).is_err(), "{bad}");
        }
        assert!(Target::parse("http://demo.test").unwrap().is_local() && Target::parse("http://127.0.0.1:9").unwrap().is_local());
        assert!(!t.is_local() && !Target::parse("https://localhost.evil.com").unwrap().is_local());
    }
}
