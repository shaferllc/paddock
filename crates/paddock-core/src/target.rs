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
            return Err(
                "that isn't a usable URL (no spaces or control characters, under 2048 bytes)"
                    .into(),
            );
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
            return Err(
                "no user:password@ in the URL; send credentials in a header instead".into(),
            );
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
            Some(p) => p
                .parse::<u16>()
                .ok()
                .filter(|p| *p != 0)
                .ok_or("bad port")?,
            None if https => 443,
            None => 80,
        };
        let host = host.to_ascii_lowercase();
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b))
        {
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
        Ok(Target {
            https,
            host,
            port,
            path,
        })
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
        let h = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        format!(
            "{}://{}{}",
            if self.https { "https" } else { "http" },
            h,
            if self.port == default {
                String::new()
            } else {
                format!(":{}", self.port)
            }
        )
    }
}

/// A routable public address: not loopback, link-local, private (RFC 1918, fc00::/7, CGNAT),
/// unspecified, multicast or documentation space. Mapped IPv4 in IPv6 is judged as IPv4.
pub fn is_public_ip(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            !(v.is_loopback()
                || v.is_private()
                || v.is_link_local()
                || v.is_unspecified()
                || v.is_broadcast()
                || v.is_multicast()
                || v.is_documentation()
                || (o[0] == 100 && (64..128).contains(&o[1]))
                || o[0] == 0
                || o[0] >= 240
                || (o[0] == 198 && (o[1] & 0xfe) == 18))
        }
        IpAddr::V6(v) => {
            if let Some(m) = v.to_ipv4_mapped() {
                return is_public_ip(IpAddr::V4(m));
            }
            let s = v.segments();
            let embedded = |hi: u16, lo: u16| {
                std::net::Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8)
            };
            // IPv4-compatible (::a.b.c.d), NAT64 (64:ff9b::/96) and 6to4 (2002::/16) carry an IPv4 address: judge that.
            if s[..6] == [0; 6] && s[6..] != [0, 0] && s[6..] != [0, 1] {
                return is_public_ip(IpAddr::V4(embedded(s[6], s[7])));
            }
            if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                return is_public_ip(IpAddr::V4(embedded(s[6], s[7])));
            }
            if s[0] == 0x2002 {
                return is_public_ip(IpAddr::V4(embedded(s[1], s[2])));
            }
            // Only global unicast 2000::/3, minus documentation (2001:db8::/32), Teredo (2001::/32) and 64:ff9b:1::/48 (outside 2000::/3 anyway).
            (s[0] & 0xe000) == 0x2000 && !(s[0] == 0x2001 && (s[1] == 0x0db8 || s[1] == 0))
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn embedded_and_special_v6_addresses_are_not_public() {
        for a in [
            "::ffff:10.0.0.1",
            "::10.0.0.1",
            "64:ff9b::7f00:1",
            "2002:7f00:1::1",
            "2002:c0a8:1::1",
            "2001:db8::1",
            "2001::1",
            "fec0::1",
            "100::1",
            "198.18.0.1",
            "::1",
            "fe80::1",
            "fd00::1",
        ] {
            assert!(!super::is_public_ip(a.parse().unwrap()), "{a}");
        }
        for a in ["2606:4700::1111", "2002:0808:0808::1", "8.8.8.8"] {
            assert!(super::is_public_ip(a.parse().unwrap()), "{a}");
        }
    }

    #[test]
    fn only_public_addresses_pass() {
        use super::is_public_ip;
        for ok in ["8.8.8.8", "93.184.216.34", "2606:4700::1111"] {
            assert!(is_public_ip(ok.parse().unwrap()), "{ok}");
        }
        for bad in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "0.0.0.0",
            "100.64.0.1",
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "fd12::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "224.0.0.1",
        ] {
            assert!(!is_public_ip(bad.parse().unwrap()), "{bad}");
        }
    }

    use super::*;

    #[test]
    fn parses_and_refuses() {
        let t = Target::parse("https://Staging.Example.com/a?b=1#x").unwrap();
        assert_eq!(
            (t.https, t.host.as_str(), t.port, t.path.as_str()),
            (true, "staging.example.com", 443, "/a?b=1")
        );
        assert_eq!(t.origin(), "https://staging.example.com");
        assert_eq!(Target::parse("http://x.test:8080").unwrap().path, "/");
        assert_eq!(Target::parse("http://x.test?a=1").unwrap().path, "/?a=1");
        for bad in [
            "ftp://x.com",
            "https://u:p@x.com/",
            "https://",
            "http://a b.com",
            "https://x.com:0",
            "x.com",
            "http://x.com:99999",
        ] {
            assert!(Target::parse(bad).is_err(), "{bad}");
        }
        assert!(
            Target::parse("http://demo.test").unwrap().is_local()
                && Target::parse("http://127.0.0.1:9").unwrap().is_local()
        );
        assert!(
            !t.is_local()
                && !Target::parse("https://localhost.evil.com")
                    .unwrap()
                    .is_local()
        );
    }
}
