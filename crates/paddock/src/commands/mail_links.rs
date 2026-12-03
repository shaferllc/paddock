//! `paddock mail check-links` — do the links in a captured message resolve?
//!
//! This visits the URLs, and an email is hostile input, so a link can be aimed
//! at something it should not reach (a cloud metadata endpoint, a router admin
//! page, a database on localhost), directly or through a redirect. Rules:
//!
//! * It only runs when the user asks (CLI command or the viewer's button).
//! * `http`/`https` only; no cookies, no `Authorization` (credentials embedded
//!   in a URL are stripped); no proxy; 5 s per link; at most 5 redirects; at
//!   most 50 links, 8 at a time.
//! * **Every address a host resolves to is checked before connecting**, for the
//!   first request and for every redirect hop (redirects are followed here, not
//!   by the HTTP client). The connection is then **pinned** to the addresses
//!   that were checked, so a DNS answer that changes between "check" and
//!   "connect" (rebinding) is never used.
//! * Link-local (incl. `169.254.169.254`), unspecified, multicast, broadcast
//!   and reserved addresses (and IPv4-mapped IPv6 forms) are always refused.
//! * Loopback and private LAN ranges are refused unless the host is one of the
//!   user's own Paddock sites (`shop.test`: local-dev mail is full of those) or
//!   the user passed `--allow-private`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use super::mail;

pub const MAX_LINKS: usize = 50;
pub const MAX_REDIRECTS: usize = 5;
pub const TIMEOUT: Duration = Duration::from_secs(5);
pub const CONCURRENCY: usize = 8;

#[derive(Debug, Clone, serde::Serialize)]
pub struct LinkResult {
    pub url: String,
    /// HTTP status of the final response; `None` when the request failed.
    pub status: Option<u16>,
    pub ok: bool,
    /// Refused by the address policy; nothing was sent to that address.
    pub blocked: bool,
    /// Where the request ended up after redirects.
    pub final_url: Option<String>,
    pub redirects: usize,
    /// `HEAD` or `GET` — which request produced this result.
    pub method: String,
    pub ms: u64,
    pub error: Option<String>,
}

#[derive(Debug, serde::Serialize)]
pub struct Report {
    pub id: String,
    pub checked: usize,
    /// Links beyond the 50-link cap that were not visited.
    pub skipped: usize,
    pub results: Vec<LinkResult>,
}

// ------------------------------------------------------------- address policy

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Addr {
    Public,
    /// Loopback or a private LAN range: allowed only for the user's own sites
    /// or with `--allow-private`.
    Private,
    /// Never allowed. The text says why.
    Blocked(&'static str),
}

pub fn classify(ip: IpAddr) -> Addr {
    match ip {
        IpAddr::V4(v4) => classify_v4(v4),
        IpAddr::V6(v6) => classify_v6(v6),
    }
}

fn classify_v4(ip: Ipv4Addr) -> Addr {
    let o = ip.octets();
    if o[0] == 0 {
        Addr::Blocked("unspecified address")
    } else if ip.is_broadcast() {
        Addr::Blocked("broadcast address")
    } else if ip.is_multicast() {
        Addr::Blocked("multicast address")
    } else if o[0] == 169 && o[1] == 254 {
        Addr::Blocked("link-local address")
    } else if o[0] >= 240 {
        Addr::Blocked("reserved address")
    } else if o[0] == 127
        || o[0] == 10
        || (o[0] == 172 && (16..=31).contains(&o[1]))
        || (o[0] == 192 && o[1] == 168)
        || (o[0] == 100 && (64..=127).contains(&o[1]))
    {
        Addr::Private
    } else {
        Addr::Public
    }
}

fn classify_v6(ip: Ipv6Addr) -> Addr {
    // `::ffff:a.b.c.d` is just a.b.c.d. (Not `to_ipv4()`: that also maps `::1`.)
    if let Some(v4) = ip.to_ipv4_mapped() {
        return classify_v4(v4);
    }
    let s = ip.segments();
    // NAT64 `64:ff9b::a.b.c.d` embeds a v4 address the same way.
    if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        let v4 = Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8);
        return classify_v4(v4);
    }
    if ip.is_unspecified() {
        Addr::Blocked("unspecified address")
    } else if ip.is_multicast() {
        Addr::Blocked("multicast address")
    } else if s[0] & 0xffc0 == 0xfe80 {
        Addr::Blocked("link-local address")
    } else if ip.is_loopback() || s[0] & 0xfe00 == 0xfc00 {
        Addr::Private
    } else {
        Addr::Public
    }
}

/// Resolver seam: tests swap in their own to script DNS answers.
pub type Resolver<'a> = dyn Fn(&str, u16) -> std::io::Result<Vec<IpAddr>> + Sync + 'a;

pub fn system_resolver(host: &str, port: u16) -> std::io::Result<Vec<IpAddr>> {
    Ok((host, port).to_socket_addrs()?.map(|a| a.ip()).collect())
}

#[derive(Debug, Clone, Default)]
pub struct Policy {
    pub allow_private: bool,
    /// The user's own site hostnames (`shop.test`), lowercase.
    pub local_hosts: Vec<String>,
    /// Ports the Paddock proxy listens on, besides 80 and 443.
    pub proxy_ports: Vec<u16>,
}

fn is_loopback(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.octets()[0] == 127,
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v| v.octets()[0] == 127)
        }
    }
}

impl Policy {
    /// The user's registered sites (every configured TLD) count as local.
    pub fn from_config(home: Option<&str>, allow_private: bool) -> Policy {
        let mut local_hosts: Vec<String> = Vec::new();
        if let Some(cfg) = paddock_core::paths::local_config(home)
            .ok()
            .and_then(|p| paddock_core::config::LocalConfig::load(&p).ok())
        {
            let tlds = cfg.tlds();
            let mut names: Vec<String> = paddock_core::sites::resolve(&cfg)
                .into_iter()
                .map(|s| s.name)
                .collect();
            names.extend(cfg.proxies.keys().cloned());
            for n in names {
                for t in &tlds {
                    local_hosts.push(format!("{}.{}", n.to_lowercase(), t.to_lowercase()));
                }
            }
        }
        let port = |name: &str| paddock_core::env::var(name).and_then(|v| v.parse::<u16>().ok());
        let proxy_ports = ["PADDOCK_HTTP_PORT", "PADDOCK_HTTPS_PORT"]
            .iter()
            .filter_map(|n| port(n))
            .collect();
        Policy {
            allow_private,
            local_hosts,
            proxy_ports,
        }
    }

    /// `shop.test` and its subdomains (`feature.shop.test` worktree hosts).
    fn is_local_host(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.local_hosts
            .iter()
            .any(|h| host == *h || host.ends_with(&format!(".{h}")))
    }

    /// Check every address `host` resolved to. `Err` is the reason shown to the user.
    ///
    /// A registered site hostname is exempt from the private-address rule only
    /// on the proxy's ports (80, 443, the configured ones) and only when every
    /// address is loopback: `shop.test:5432`, or a `shop.test` that resolves to
    /// the LAN, is a way to probe other services, not a link to a site.
    pub fn check(
        &self,
        host: &str,
        port: u16,
        addrs: &[IpAddr],
    ) -> std::result::Result<(), String> {
        let mut private = false;
        for ip in addrs {
            match classify(*ip) {
                Addr::Blocked(why) => return Err(format!("blocked: {why} ({ip})")),
                Addr::Private => private = true,
                Addr::Public => {}
            }
        }
        let site = self.is_local_host(host)
            && (port == 80 || port == 443 || self.proxy_ports.contains(&port))
            && addrs.iter().all(is_loopback);
        if private && !(self.allow_private || site) {
            return Err("blocked: private address".to_string());
        }
        Ok(())
    }
}

// ------------------------------------------------------------ URL selection

/// Normalise a candidate: `http`/`https` only, no embedded credentials, no
/// fragment. `None` means "do not visit this".
pub fn sanitize_url(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.len() > 4096 || raw.contains(|c: char| c.is_control()) {
        return None;
    }
    let mut url = reqwest::Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return None;
    }
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_fragment(None);
    Some(url.to_string())
}

/// The links worth visiting from `links`, capped, and how many were dropped.
pub fn select_links(links: &[String]) -> (Vec<String>, usize) {
    let mut out: Vec<String> = Vec::new();
    for l in links {
        if let Some(u) = sanitize_url(l) {
            if !out.contains(&u) {
                out.push(u);
            }
        }
    }
    let skipped = out.len().saturating_sub(MAX_LINKS);
    out.truncate(MAX_LINKS);
    (out, skipped)
}

// ------------------------------------------------------------------ fetching

enum Fetched {
    Done {
        status: u16,
        final_url: String,
        redirects: usize,
    },
    Blocked {
        why: String,
        redirects: usize,
    },
    Failed {
        why: String,
        redirects: usize,
    },
}

/// One request, following redirects by hand so each hop is vetted and pinned.
fn follow(
    method: &reqwest::Method,
    start: &str,
    policy: &Policy,
    resolve: &Resolver<'_>,
    deadline: Instant,
) -> Fetched {
    let mut current = match reqwest::Url::parse(start) {
        Ok(u) => u,
        Err(_) => {
            return Fetched::Failed {
                why: "invalid URL".into(),
                redirects: 0,
            }
        }
    };
    let mut hops = 0usize;
    loop {
        let fail = |why: String| Fetched::Failed {
            why,
            redirects: hops,
        };
        if !matches!(current.scheme(), "http" | "https") {
            return fail("not an http(s) URL".into());
        }
        let port = current.port_or_known_default().unwrap_or(80);
        let mut builder = reqwest::blocking::Client::builder()
            // Redirects are followed below, after the next hop is vetted.
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .user_agent("paddock-link-check");
        // No cookie store is configured, so no cookies are kept or sent.

        let (host_text, addrs): (String, Vec<IpAddr>) = match current.host() {
            Some(url::Host::Ipv4(ip)) => (ip.to_string(), vec![IpAddr::V4(ip)]),
            Some(url::Host::Ipv6(ip)) => (ip.to_string(), vec![IpAddr::V6(ip)]),
            Some(url::Host::Domain(d)) => match resolve(d, port) {
                Ok(a) if !a.is_empty() => (d.to_string(), a),
                _ => return fail("could not resolve the host".into()),
            },
            None => return fail("no host in URL".into()),
        };
        if let Err(why) = policy.check(&host_text, port, &addrs) {
            return Fetched::Blocked {
                why,
                redirects: hops,
            };
        }
        if let Some(url::Host::Domain(d)) = current.host() {
            // Pin: connect to exactly the addresses that were just vetted.
            let pinned: Vec<SocketAddr> =
                addrs.iter().map(|ip| SocketAddr::new(*ip, port)).collect();
            builder = builder.resolve_to_addrs(d, &pinned);
        }

        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return fail("timed out after 5s".into());
        }
        let client = match builder.timeout(left).connect_timeout(left).build() {
            Ok(c) => c,
            Err(_) => return fail("could not build the HTTP client".into()),
        };
        let resp = match client.request(method.clone(), current.clone()).send() {
            Ok(r) => r,
            Err(e) => return fail(describe(&e)),
        };
        let status = resp.status();
        if status.is_redirection() {
            if let Some(loc) = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            {
                if hops >= MAX_REDIRECTS {
                    return fail("too many redirects (more than 5)".into());
                }
                let Ok(mut next) = current.join(loc) else {
                    return fail("redirect to an invalid URL".into());
                };
                if !matches!(next.scheme(), "http" | "https") {
                    return fail("redirect to a non-http URL".into());
                }
                let _ = next.set_username("");
                let _ = next.set_password(None);
                hops += 1;
                current = next;
                continue;
            }
        }
        return Fetched::Done {
            status: status.as_u16(),
            final_url: current.to_string(),
            redirects: hops,
        };
    }
}

fn describe(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "timed out after 5s".into()
    } else if e.is_connect() {
        "connection failed".into()
    } else {
        // The full error text repeats the URL, which is already in the row.
        "request failed".to_string()
    }
}

/// Probe one URL: `HEAD`, then `GET` if the server answered `HEAD` with an
/// error status (many reject or mishandle it). A timeout is not retried, and a
/// blocked target is never retried with another method.
pub fn check_one(policy: &Policy, resolve: &Resolver<'_>, url: &str) -> LinkResult {
    let started = Instant::now();
    let deadline = started + TIMEOUT;
    let mut method = "HEAD";
    let mut out = follow(&reqwest::Method::HEAD, url, policy, resolve, deadline);
    if matches!(&out, Fetched::Done { status, .. } if *status >= 400) {
        method = "GET";
        out = follow(&reqwest::Method::GET, url, policy, resolve, deadline);
    }
    let ms = started.elapsed().as_millis() as u64;
    let mut r = LinkResult {
        url: url.into(),
        status: None,
        ok: false,
        blocked: false,
        final_url: None,
        redirects: 0,
        method: method.into(),
        ms,
        error: None,
    };
    match out {
        Fetched::Done {
            status,
            final_url,
            redirects,
        } => {
            r.status = Some(status);
            r.ok = status < 400;
            r.final_url = Some(final_url);
            r.redirects = redirects;
        }
        Fetched::Blocked { why, redirects } => {
            r.blocked = true;
            r.redirects = redirects;
            r.error = Some(why);
        }
        Fetched::Failed { why, redirects } => {
            r.redirects = redirects;
            r.error = Some(why);
        }
    }
    r
}

/// Check every link, 8 at a time, keeping the input order.
pub fn check_all(urls: &[String], policy: &Policy, resolve: &Resolver) -> Vec<LinkResult> {
    let next = AtomicUsize::new(0);
    let slots: Mutex<Vec<Option<LinkResult>>> = Mutex::new(vec![None; urls.len()]);
    std::thread::scope(|s| {
        for _ in 0..CONCURRENCY.min(urls.len()) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(url) = urls.get(i) else { break };
                let r = check_one(policy, resolve, url);
                slots.lock().unwrap()[i] = Some(r);
            });
        }
    });
    slots.into_inner().unwrap().into_iter().flatten().collect()
}

pub fn run(home: Option<&str>, id: &str, json: bool, allow_private: bool) -> Result<()> {
    let dir = paddock_core::paths::mail_dir(home)?;
    let m = mail::parse(&mail::path_for(&dir, id)).with_context(|| format!("no message {id}"))?;
    let (urls, skipped) = select_links(&m.links);
    let policy = Policy::from_config(home, allow_private);
    let results = check_all(&urls, &policy, &system_resolver);
    let report = Report {
        id: m.id.clone(),
        checked: results.len(),
        skipped,
        results,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if report.results.is_empty() {
        println!("No http(s) links in this message.");
        return Ok(());
    }
    for r in &report.results {
        let status = r.status.map_or("ERR".to_string(), |s| s.to_string());
        let mark = if r.blocked {
            "BLK"
        } else if r.ok {
            "ok "
        } else {
            "BAD"
        };
        println!("{mark} {status:>3}  {:>5} ms  {}", r.ms, r.url);
        if let Some(f) = r.final_url.as_ref().filter(|f| **f != r.url) {
            println!("             -> {f}");
        }
        if let Some(e) = &r.error {
            println!("             {e}");
        }
    }
    let bad = report.results.iter().filter(|r| !r.ok).count();
    println!("\n{} checked, {bad} failing.", report.checked);
    if report.results.iter().any(|r| r.blocked) {
        println!("Blocked links point at private or internal addresses; pass --allow-private to check them anyway.");
    }
    if skipped > 0 {
        println!("{skipped} more link(s) not checked (limit {MAX_LINKS}).");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn classifies_ipv4() {
        use Addr::*;
        let cases = [
            ("8.8.8.8", Public),
            ("93.184.216.34", Public),
            ("127.0.0.1", Private),
            ("127.255.255.254", Private),
            ("10.0.0.1", Private),
            ("172.16.0.1", Private),
            ("172.31.255.255", Private),
            ("172.15.255.255", Public),
            ("172.32.0.0", Public),
            ("192.168.1.1", Private),
            ("192.169.0.1", Public),
            ("100.64.0.1", Private),
            ("100.127.255.255", Private),
            ("100.63.255.255", Public),
            ("100.128.0.0", Public),
            ("169.254.169.254", Blocked("link-local address")),
            ("169.254.0.1", Blocked("link-local address")),
            ("0.0.0.0", Blocked("unspecified address")),
            ("0.1.2.3", Blocked("unspecified address")),
            ("224.0.0.1", Blocked("multicast address")),
            ("239.255.255.255", Blocked("multicast address")),
            ("255.255.255.255", Blocked("broadcast address")),
            ("240.0.0.1", Blocked("reserved address")),
        ];
        for (s, want) in cases {
            assert_eq!(classify(ip(s)), want, "{s}");
        }
    }

    #[test]
    fn classifies_ipv6_including_mapped_forms() {
        use Addr::*;
        let cases = [
            ("2606:4700:4700::1111", Public),
            ("::1", Private),
            ("fc00::1", Private),
            ("fd12:3456::1", Private),
            ("fe80::1", Blocked("link-local address")),
            ("febf::1", Blocked("link-local address")),
            ("::", Blocked("unspecified address")),
            ("ff02::1", Blocked("multicast address")),
            ("::ffff:127.0.0.1", Private),
            ("::ffff:10.1.2.3", Private),
            ("::ffff:8.8.8.8", Public),
            ("::ffff:169.254.169.254", Blocked("link-local address")),
            ("::ffff:0.0.0.0", Blocked("unspecified address")),
            ("::ffff:255.255.255.255", Blocked("broadcast address")),
            ("64:ff9b::a9fe:a9fe", Blocked("link-local address")),
            ("64:ff9b::7f00:1", Private),
        ];
        for (s, want) in cases {
            assert_eq!(classify(ip(s)), want, "{s}");
        }
    }

    #[test]
    fn policy_blocks_private_unless_allowed_or_a_local_site() {
        let strict = Policy::default();
        assert!(strict
            .check("example.com", 80, &[ip("93.184.216.34")])
            .is_ok());
        assert_eq!(
            strict
                .check("example.com", 80, &[ip("127.0.0.1")])
                .unwrap_err(),
            "blocked: private address"
        );
        let local = Policy {
            allow_private: false,
            local_hosts: vec!["shop.test".into()],
            proxy_ports: vec![],
        };
        assert!(local.check("shop.test", 80, &[ip("127.0.0.1")]).is_ok());
        assert!(local.check("Shop.Test.", 80, &[ip("::1")]).is_ok());
        assert!(local
            .check("feature.shop.test", 80, &[ip("127.0.0.1")])
            .is_ok());
        assert!(local.check("notshop.test", 80, &[ip("127.0.0.1")]).is_err());
        assert!(local
            .check("shop.test.evil.com", 80, &[ip("127.0.0.1")])
            .is_err());
        let open = Policy {
            allow_private: true,
            local_hosts: vec![],
            proxy_ports: vec![],
        };
        assert!(open.check("x.test", 80, &[ip("192.168.1.5")]).is_ok());
    }

    #[test]
    fn link_local_is_refused_even_with_allow_private_or_for_a_local_site() {
        let open = Policy {
            allow_private: true,
            local_hosts: vec!["shop.test".into()],
            proxy_ports: vec![],
        };
        for a in [
            "169.254.169.254",
            "fe80::1",
            "0.0.0.0",
            "::ffff:169.254.169.254",
        ] {
            let e = open.check("shop.test", 80, &[ip(a)]).unwrap_err();
            assert!(e.starts_with("blocked:"), "{a}: {e}");
        }
    }

    #[test]
    fn every_resolved_address_is_checked_not_just_the_first() {
        let p = Policy::default();
        let e = p
            .check("x.test", 80, &[ip("93.184.216.34"), ip("169.254.169.254")])
            .unwrap_err();
        assert!(e.contains("link-local"), "{e}");
        assert!(p
            .check("x.test", 80, &[ip("93.184.216.34"), ip("10.0.0.1")])
            .is_err());
    }

    #[test]
    fn only_http_and_https_are_visited() {
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ftp://x.test/",
            "mailto:a@b.test",
            "data:text/html,hi",
            "cid:logo",
            "not a url",
            "http://",
            "https://x.test/\r\nHost: evil",
        ] {
            assert_eq!(sanitize_url(bad), None, "{bad}");
        }
        assert!(sanitize_url("https://x.test/a?b=1").is_some());
        assert!(sanitize_url("http://127.0.0.1:8080/").is_some());
    }

    #[test]
    fn credentials_and_fragments_are_stripped() {
        assert_eq!(
            sanitize_url("https://user:secret@x.test/p#frag").as_deref(),
            Some("https://x.test/p")
        );
    }

    #[test]
    fn selection_dedupes_and_caps_at_fifty() {
        let links: Vec<String> = (0..70).map(|i| format!("https://x.test/{i}")).collect();
        let (sel, skipped) = select_links(&links);
        assert_eq!(sel.len(), MAX_LINKS);
        assert_eq!(skipped, 20);
        let dup = vec![
            "https://x.test/".to_string(),
            "https://x.test/#a".to_string(),
        ];
        assert_eq!(select_links(&dup).0.len(), 1);
    }

    /// Serve `n` connections with `handler(request_head) -> raw response`.
    fn serve(n: usize, handler: fn(&str) -> String) -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for _ in 0..n {
                let Ok((mut s, _)) = l.accept() else { return };
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    let n = s.read(&mut buf).unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let _ = s.write_all(handler(&head).as_bytes());
                    let _ = s.flush();
                });
            }
        });
        port
    }

    fn resp(status: &str, extra: &str) -> String {
        format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n{extra}\r\n")
    }

    fn open() -> Policy {
        Policy {
            allow_private: true,
            local_hosts: vec![],
            proxy_ports: vec![],
        }
    }

    fn real(host: &str, port: u16) -> std::io::Result<Vec<IpAddr>> {
        system_resolver(host, port)
    }

    #[test]
    fn classifies_ok_missing_and_redirecting_links() {
        let port = serve(8, |req| {
            let path = req.split_whitespace().nth(1).unwrap_or("/");
            // Prove no cookie/auth header is sent.
            assert!(!req.to_lowercase().contains("authorization"), "{req}");
            assert!(!req.to_lowercase().contains("cookie"), "{req}");
            match path {
                "/ok" => resp("200 OK", ""),
                "/hop" => resp("302 Found", "Location: /ok\r\n"),
                _ => resp("404 Not Found", ""),
            }
        });
        let base = format!("http://127.0.0.1:{port}");
        let ok = check_one(&open(), &real, &format!("{base}/ok"));
        assert_eq!(
            (ok.status, ok.ok, ok.method.as_str()),
            (Some(200), true, "HEAD")
        );
        let hop = check_one(&open(), &real, &format!("{base}/hop"));
        assert_eq!(hop.status, Some(200));
        assert_eq!(
            hop.final_url.as_deref(),
            Some(format!("{base}/ok").as_str())
        );
        assert_eq!(hop.redirects, 1);
        let gone = check_one(&open(), &real, &format!("{base}/missing"));
        assert_eq!((gone.status, gone.ok), (Some(404), false));
        // A HEAD error status falls back to GET before being reported.
        assert_eq!(gone.method, "GET");
    }

    #[test]
    fn private_targets_are_blocked_by_default_without_any_request() {
        // The listener would record a connection; nothing may arrive.
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        l.set_nonblocking(true).unwrap();
        let r = check_one(
            &Policy::default(),
            &real,
            &format!("http://127.0.0.1:{port}/x"),
        );
        assert!(r.blocked && !r.ok && r.status.is_none(), "{r:?}");
        assert_eq!(r.error.as_deref(), Some("blocked: private address"));
        assert_eq!(r.method, "HEAD", "no GET fallback for a blocked target");
        assert!(
            l.accept().is_err(),
            "a connection was made to a blocked address"
        );
    }

    #[test]
    fn a_registered_site_hostname_may_resolve_to_loopback() {
        let port = serve(4, |_| resp("200 OK", ""));
        let policy = Policy {
            allow_private: false,
            local_hosts: vec!["shop.test".into()],
            proxy_ports: vec![port],
        };
        let dns = |host: &str, _p: u16| -> std::io::Result<Vec<IpAddr>> {
            Ok(match host {
                "shop.test" => vec![ip("127.0.0.1")],
                // A public-looking name that resolves to loopback is the attack.
                "evil.example" => vec![ip("127.0.0.1")],
                _ => vec![],
            })
        };
        let ok = check_one(&policy, &dns, &format!("http://shop.test:{port}/reset"));
        assert_eq!(ok.status, Some(200), "{ok:?}");
        let evil = check_one(&policy, &dns, &format!("http://evil.example:{port}/"));
        assert!(evil.blocked, "{evil:?}");
        let nx = check_one(&policy, &dns, &format!("http://nope.example:{port}/"));
        assert!(
            !nx.blocked && nx.error.as_deref().unwrap().contains("resolve"),
            "{nx:?}"
        );
    }

    #[test]
    fn a_redirect_to_the_metadata_address_is_blocked() {
        let port = serve(4, |req| {
            if req.contains("/meta") {
                resp(
                    "302 Found",
                    "Location: http://169.254.169.254/latest/meta-data/\r\n",
                )
            } else {
                resp(
                    "302 Found",
                    "Location: http://[::ffff:169.254.169.254]/\r\n",
                )
            }
        });
        for path in ["meta", "mapped"] {
            let t = Instant::now();
            // Even with --allow-private: link-local is never reachable.
            let r = check_one(&open(), &real, &format!("http://127.0.0.1:{port}/{path}"));
            assert!(r.blocked, "{path}: {r:?}");
            assert!(
                r.error
                    .as_deref()
                    .unwrap()
                    .starts_with("blocked: link-local"),
                "{r:?}"
            );
            assert_eq!(r.redirects, 1);
            assert_eq!(r.method, "HEAD");
            assert!(
                t.elapsed() < Duration::from_secs(3),
                "must not try to connect"
            );
        }
    }

    #[test]
    fn a_redirect_to_a_private_host_is_blocked_each_hop() {
        let port = serve(4, |_| {
            resp("302 Found", "Location: http://intranet.corp/admin\r\n")
        });
        let policy = Policy {
            allow_private: false,
            local_hosts: vec!["shop.test".into()],
            proxy_ports: vec![port],
        };
        let dns = |host: &str, _p: u16| -> std::io::Result<Vec<IpAddr>> {
            Ok(match host {
                "shop.test" => vec![ip("127.0.0.1")],
                "intranet.corp" => vec![ip("10.0.0.5")],
                _ => vec![],
            })
        };
        let r = check_one(&policy, &dns, &format!("http://shop.test:{port}/go"));
        assert!(r.blocked, "{r:?}");
        assert_eq!(r.error.as_deref(), Some("blocked: private address"));
    }

    #[test]
    fn a_host_that_re_resolves_elsewhere_is_not_followed() {
        // DNS rebinding: the first answer is the allowed loopback site, any
        // later answer is the metadata address. The connection must use the
        // first (vetted) answer, and must not look the name up again.
        let port = serve(4, |_| resp("200 OK", ""));
        let policy = Policy {
            allow_private: false,
            local_hosts: vec!["shop.test".into()],
            proxy_ports: vec![port],
        };
        let calls = AtomicUsize::new(0);
        let dns = |_h: &str, _p: u16| -> std::io::Result<Vec<IpAddr>> {
            Ok(if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                vec![ip("127.0.0.1")]
            } else {
                vec![ip("169.254.169.254")]
            })
        };
        let r = check_one(&policy, &dns, &format!("http://shop.test:{port}/ok"));
        assert_eq!(
            r.status,
            Some(200),
            "connected to the pinned address: {r:?}"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "one lookup per hop; the client must not re-resolve"
        );

        // A later lookup that answers differently is vetted afresh and refused.
        let again = check_one(&policy, &dns, &format!("http://shop.test:{port}/ok"));
        assert!(again.blocked, "{again:?}");
    }

    #[test]
    fn a_redirect_loop_stops_after_five_hops() {
        let port = serve(16, |_| resp("302 Found", "Location: /again\r\n"));
        let r = check_one(&open(), &real, &format!("http://127.0.0.1:{port}/start"));
        assert!(!r.ok && !r.blocked);
        assert_eq!(r.status, None);
        assert!(r.error.as_deref().unwrap().contains("redirect"), "{r:?}");
        assert_eq!(r.redirects, MAX_REDIRECTS);
    }

    #[test]
    fn a_connection_failure_is_reported_not_raised() {
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let r = check_one(&open(), &real, &format!("http://127.0.0.1:{port}/"));
        assert!(!r.ok && r.status.is_none() && r.error.is_some() && !r.blocked);
    }

    #[test]
    fn a_site_hostname_is_exempt_only_on_proxy_ports_and_only_for_loopback() {
        let p = Policy {
            allow_private: false,
            local_hosts: vec!["shop.test".into()],
            proxy_ports: vec![8080],
        };
        let lo = [ip("127.0.0.1")];
        assert!(p.check("shop.test", 80, &lo).is_ok());
        assert!(p.check("shop.test", 443, &lo).is_ok());
        assert!(
            p.check("shop.test", 8080, &lo).is_ok(),
            "configured proxy port"
        );
        assert!(p.check("shop.test", 80, &[ip("::1")]).is_ok());
        for port in [5432, 6379, 3306, 9000, 81] {
            assert_eq!(
                p.check("shop.test", port, &lo).unwrap_err(),
                "blocked: private address",
                "port {port}"
            );
        }
        // A site name that resolves to the LAN, or to loopback plus the LAN.
        assert!(p.check("shop.test", 80, &[ip("10.0.0.5")]).is_err());
        assert!(p
            .check("shop.test", 80, &[ip("127.0.0.1"), ip("192.168.1.9")])
            .is_err());
        // The explicit flag overrides all of it (but never the hard blocks).
        let open = Policy {
            allow_private: true,
            ..p.clone()
        };
        assert!(open.check("shop.test", 5432, &lo).is_ok());
        assert!(open.check("shop.test", 80, &[ip("10.0.0.5")]).is_ok());
        assert!(open
            .check("shop.test", 80, &[ip("169.254.169.254")])
            .is_err());
    }

    #[test]
    fn a_redirect_from_a_site_to_another_local_port_is_blocked() {
        let port = serve(8, |req| {
            let target = if req.contains("/db") {
                "http://shop.test:5432/"
            } else {
                "http://localhost:5432/"
            };
            resp("302 Found", &format!("Location: {target}\r\n"))
        });
        let dns = |host: &str, _p: u16| -> std::io::Result<Vec<IpAddr>> {
            Ok(match host {
                "shop.test" | "localhost" => vec![ip("127.0.0.1")],
                _ => vec![],
            })
        };
        let policy = Policy {
            allow_private: false,
            local_hosts: vec!["shop.test".into()],
            proxy_ports: vec![port],
        };
        for path in ["db", "lo"] {
            let r = check_one(&policy, &dns, &format!("http://shop.test:{port}/{path}"));
            assert!(r.blocked, "{path}: {r:?}");
            assert_eq!(r.error.as_deref(), Some("blocked: private address"));
            assert_eq!(r.redirects, 1);
        }
        // With --allow-private the hop is attempted (nothing listens on :5432
        // here, so it fails to connect rather than being blocked).
        let open = Policy {
            allow_private: true,
            ..policy
        };
        let r = check_one(&open, &dns, &format!("http://shop.test:{port}/db"));
        assert!(!r.blocked, "{r:?}");
    }

    #[test]
    fn check_all_keeps_input_order() {
        let port = serve(20, |req| {
            let path = req.split_whitespace().nth(1).unwrap_or("/");
            if path == "/b" {
                resp("500 Oops", "")
            } else {
                resp("200 OK", "")
            }
        });
        let urls: Vec<String> = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]
            .iter()
            .map(|p| format!("http://127.0.0.1:{port}/{p}"))
            .collect();
        let rs = check_all(&urls, &open(), &real);
        assert_eq!(rs.len(), 10);
        assert!(rs.iter().zip(&urls).all(|(r, u)| &r.url == u));
        assert_eq!(rs[1].status, Some(500));
        assert_eq!(rs[0].status, Some(200));
    }
}
