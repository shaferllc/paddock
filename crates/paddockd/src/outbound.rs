//! `paddock outbound` — see the HTTP(S) requests your local apps make to third
//! parties (Stripe, Mailgun, ...).
//!
//! A loopback-only forward proxy ([`serve`]) that opted-in sites reach through
//! `HTTP(S)_PROXY` env vars injected into their FastCGI params ([`params`]).
//! * Plain `http://` requests are forwarded and fully recorded.
//! * `CONNECT` (https) is tunnelled: host, port, bytes, duration are recorded.
//!   Only hosts the user toggled with "inspect" are decrypted, with a leaf cert
//!   minted by the local CA (the app must trust the Paddock CA).
//!
//! Never an open relay: it binds 127.0.0.1, refuses loopback / private /
//! link-local targets (except `.test` registry sites, which go to the daemon's own
//! proxy), and caps connections, body sizes, idle time and tunnel bytes.
//! Everything is in memory and bounded; secrets are masked at record time.

use std::collections::{HashMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::header::{HeaderMap, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use paddock_core::ipc::Response as Ipc;
use paddock_core::reqlog::{self, REDACTED};
use rustls::pki_types::ServerName;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, Semaphore};
use tokio::time::timeout;

use crate::ca::LocalCa;
use crate::registry::Registry;
use crate::server::DaemonState;

const PAGE: &str = include_str!("outbound.html");
/// Default port; if it is taken the daemon falls back to a free one.
pub const DEFAULT_PORT: u16 = 9914;
const RING: usize = 300;
/// Largest body kept per side (only when body capture is on).
const BODY_KEEP: usize = 32 * 1024;
/// Largest request or response body the proxy will buffer and relay.
const MAX_BODY: usize = 8 * 1024 * 1024;
const MAX_CONNS: usize = 128;
/// Per-direction cap on a tunnel's bytes.
const MAX_TUNNEL: u64 = 256 * 1024 * 1024;
const TUNNEL_IDLE: Duration = Duration::from_secs(120);
const CONN_LIFETIME: Duration = Duration::from_secs(15 * 60);
const CONNECT_T: Duration = Duration::from_secs(10);
const EXCHANGE_T: Duration = Duration::from_secs(60);
const HEAD_T: Duration = Duration::from_secs(15);
const MAX_INSPECT: usize = 32;
const MAX_SITES: usize = 32;

// ---- pure rules ---------------------------------------------------------------------

/// `host:port` / `[v6]:port` of a CONNECT target (the port is required).
pub fn parse_authority(s: &str) -> Result<(String, u16), &'static str> {
    let (host, port) = if let Some(rest) = s.strip_prefix('[') {
        let (h, p) = rest.split_once("]:").ok_or("bad CONNECT target")?;
        (h, p)
    } else {
        s.rsplit_once(':').ok_or("CONNECT needs host:port")?
    };
    let port: u16 = port.parse().map_err(|_| "bad port")?;
    let host = clean_host(host).ok_or("bad host")?;
    if port == 0 {
        return Err("bad port");
    }
    Ok((host, port))
}

/// Lowercased host without a trailing dot, if it is a plausible DNS name or IP.
fn clean_host(h: &str) -> Option<String> {
    let h = h.trim_end_matches('.').to_ascii_lowercase();
    let ok = !h.is_empty()
        && h.len() <= 253
        && (h.parse::<IpAddr>().is_ok()
            || h.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.' || b == b'_'));
    ok.then_some(h)
}

/// Whether `ip` is a routable public address (nothing local, private or reserved).
pub fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let o = a.octets();
            !(a.is_loopback()
                || a.is_private()
                || a.is_link_local()
                || a.is_broadcast()
                || a.is_unspecified()
                || a.is_multicast()
                || a.is_documentation()
                || o[0] == 0
                || o[0] >= 240
                || (o[0] == 100 && (64..128).contains(&o[1]))
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
                || (o[0] == 192 && o[1] == 0 && o[2] == 0))
        }
        IpAddr::V6(a) => {
            if let Some(v4) = a.to_ipv4_mapped() {
                return public_ip(IpAddr::V4(v4));
            }
            let s = a.segments();
            !(a.is_loopback()
                || a.is_unspecified()
                || a.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
                || (s[0] == 0x2001 && s[1] == 0x0db8)
                || (s[0] == 0x64 && s[1] == 0xff9b))
        }
    }
}

/// Parse `PADDOCK_OUTBOUND_RESOLVE`: `host=ip:port,host2=ip:port`. Maps a name
/// to an explicit (possibly loopback) address, e.g. to stub `api.stripe.com`.
pub fn parse_resolve(s: &str) -> HashMap<String, SocketAddr> {
    s.split(',')
        .filter_map(|p| {
            let (h, a) = p.trim().split_once('=')?;
            Some((clean_host(h)?, a.trim().parse().ok()?))
        })
        .collect()
}

fn site_name(h: &HeaderMap) -> String {
    let v = h
        .get("proxy-authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Basic "));
    let user = v
        .and_then(|b| {
            base64::engine::general_purpose::STANDARD
                .decode(b.trim())
                .ok()
        })
        .map(|b| {
            String::from_utf8_lossy(&b)
                .split(':')
                .next()
                .unwrap_or("")
                .to_string()
        })
        .unwrap_or_default();
    if user.len() <= 64
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.' || b == b'_')
    {
        user
    } else {
        String::new()
    }
}

fn masked_headers(h: &HeaderMap) -> Vec<(String, String)> {
    h.iter()
        .take(reqlog::MAX_HEADERS)
        .map(|(k, v)| {
            let val = if reqlog::is_secret_name(k.as_str()) {
                REDACTED.to_string()
            } else {
                String::from_utf8_lossy(v.as_bytes())
                    .chars()
                    .take(reqlog::MAX_HEADER_VALUE)
                    .collect()
            };
            (k.as_str().to_string(), val)
        })
        .collect()
}

/// A text body worth keeping: only when `on`, small, textual and not compressed.
fn kept_body(on: bool, h: &HeaderMap, body: &[u8]) -> String {
    let encoded = h
        .get("content-encoding")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| !v.eq_ignore_ascii_case("identity"));
    if !on || body.is_empty() || encoded || !crate::requests::is_text(h) {
        return String::new();
    }
    String::from_utf8_lossy(&body[..body.len().min(BODY_KEEP)]).into_owned()
}

fn hop_by_hop(name: &str) -> bool {
    matches!(
        name,
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
            | "host"
    )
}

// ---- records ------------------------------------------------------------------------

#[derive(Clone, Default, Serialize)]
struct Rec {
    id: u64,
    at_ms: u64,
    site: String,
    /// `http`, `https` (decrypted) or `tunnel` (opaque CONNECT).
    kind: &'static str,
    method: String,
    host: String,
    port: u16,
    /// Path and query, secrets masked.
    target: String,
    status: u16,
    dur_ms: u64,
    bytes_out: u64,
    bytes_in: u64,
    inspected: bool,
    open: bool,
    error: Option<String>,
    req_headers: Vec<(String, String)>,
    res_headers: Vec<(String, String)>,
    #[serde(skip)]
    req_body: String,
    #[serde(skip)]
    res_body: String,
    #[serde(skip)]
    req_ct: String,
    #[serde(skip)]
    res_ct: String,
}

impl Rec {
    fn url(&self) -> String {
        let scheme = if self.kind == "http" { "http" } else { "https" };
        let default = if self.kind == "http" { 80 } else { 443 };
        let p = if self.port == default {
            String::new()
        } else {
            format!(":{}", self.port)
        };
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        format!("{scheme}://{host}{p}{}", self.target)
    }

    fn summary(&self) -> Value {
        json!({"id": self.id, "at_ms": self.at_ms, "site": self.site, "kind": self.kind, "method": self.method, "host": self.host,
               "port": self.port, "target": self.target, "status": self.status, "dur_ms": self.dur_ms, "bytes_out": self.bytes_out,
               "bytes_in": self.bytes_in, "inspected": self.inspected, "open": self.open, "error": self.error})
    }

    fn view(&self) -> Value {
        let body = |ct: &str, b: &str| reqlog::redact_body(ct, b);
        let mut v = self.summary();
        v["req_headers"] = json!(self.req_headers);
        v["res_headers"] = json!(self.res_headers);
        v["req_body"] = json!(body(&self.req_ct, &self.req_body));
        v["res_body"] = json!(body(&self.res_ct, &self.res_body));
        v["url"] = json!(self.url());
        v
    }

    /// `curl` for the (masked) request. Redacted values stay redacted.
    fn curl(&self) -> String {
        let sq = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
        let mut out = format!("curl -X {} {}", sq(&self.method), sq(&self.url()));
        for (k, v) in &self.req_headers {
            if !matches!(
                k.as_str(),
                "host" | "content-length" | "accept-encoding" | "proxy-connection"
            ) {
                out.push_str(&format!(" -H {}", sq(&format!("{k}: {v}"))));
            }
        }
        if !self.req_body.is_empty() {
            out.push_str(&format!(
                " --data-raw {}",
                sq(&reqlog::redact_body(&self.req_ct, &self.req_body))
            ));
        }
        out
    }
}

#[derive(Default)]
struct St {
    ring: VecDeque<Rec>,
    next: u64,
    sites: HashSet<String>,
    inspect: HashSet<String>,
}

enum Kind {
    Public,
    Local,
}

pub struct Cfg {
    pub registry: Option<Arc<Mutex<Registry>>>,
    pub http_port: u16,
    pub resolve: HashMap<String, SocketAddr>,
    pub ca: Option<Arc<LocalCa>>,
    /// Trust for public upstreams (webpki roots in production).
    pub up_tls: Arc<rustls::ClientConfig>,
    pub max_conns: usize,
}

pub struct Shared {
    cfg: Cfg,
    port: AtomicU64,
    st: StdMutex<St>,
    bodies: AtomicBool,
    any_site: AtomicBool,
    conns: Arc<Semaphore>,
    leaf: StdMutex<HashMap<String, Arc<rustls::ServerConfig>>>,
}

static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

pub fn public_client_config() -> Arc<rustls::ClientConfig> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

impl Shared {
    pub fn new(cfg: Cfg) -> Arc<Self> {
        Arc::new(Shared {
            conns: Arc::new(Semaphore::new(cfg.max_conns)),
            cfg,
            port: AtomicU64::new(0),
            st: StdMutex::default(),
            bodies: AtomicBool::new(false),
            any_site: AtomicBool::new(false),
            leaf: StdMutex::default(),
        })
    }

    fn st(&self) -> std::sync::MutexGuard<'_, St> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn port(&self) -> u16 {
        self.port.load(Ordering::Relaxed) as u16
    }

    fn url(&self, site: &str) -> String {
        if site.is_empty() {
            format!("http://127.0.0.1:{}", self.port())
        } else {
            format!("http://{site}@127.0.0.1:{}", self.port())
        }
    }

    /// FastCGI params for a site: only when it opted in and the proxy is up.
    fn params(&self, site: &str) -> Vec<(String, String)> {
        if !self.any_site.load(Ordering::Relaxed)
            || self.port() == 0
            || !self.st().sites.contains(site)
        {
            return Vec::new();
        }
        let url = self.url(site);
        let no = "127.0.0.1,localhost,::1".to_string();
        vec![
            ("PADDOCK_OUTBOUND_PROXY".into(), url.clone()),
            ("HTTP_PROXY".into(), url.clone()),
            ("http_proxy".into(), url.clone()),
            ("HTTPS_PROXY".into(), url.clone()),
            ("https_proxy".into(), url),
            ("NO_PROXY".into(), no.clone()),
            ("no_proxy".into(), no),
        ]
    }

    fn set_site(&self, site: &str, on: bool) -> Result<(), String> {
        let mut st = self.st();
        if on {
            if st.sites.len() >= MAX_SITES && !st.sites.contains(site) {
                return Err("too many sites".into());
            }
            st.sites.insert(site.to_string());
        } else {
            st.sites.remove(site);
        }
        self.any_site.store(!st.sites.is_empty(), Ordering::Relaxed);
        Ok(())
    }

    fn set_inspect(&self, host: &str, on: bool) -> Result<(), String> {
        let host = clean_host(host).ok_or("not a host name")?;
        if host.parse::<IpAddr>().is_ok() {
            return Err(
                "only DNS names can be inspected (a certificate for an IP isn't supported)".into(),
            );
        }
        if on && self.cfg.ca.is_none() {
            return Err("the local CA isn't available".into());
        }
        let mut st = self.st();
        if on {
            if st.inspect.len() >= MAX_INSPECT && !st.inspect.contains(&host) {
                return Err("too many inspected hosts".into());
            }
            st.inspect.insert(host);
        } else {
            st.inspect.remove(&host);
        }
        Ok(())
    }

    fn push(&self, mut r: Rec) -> u64 {
        let mut st = self.st();
        st.next += 1;
        r.id = st.next;
        let id = r.id;
        st.ring.push_back(r);
        while st.ring.len() > RING {
            st.ring.pop_front();
        }
        id
    }

    fn update(&self, id: u64, f: impl FnOnce(&mut Rec)) {
        if let Some(r) = self.st().ring.iter_mut().rev().find(|r| r.id == id) {
            f(r);
        }
    }

    /// Where to connect for `host:port`, or why not. DNS is resolved once and the
    /// checked address is the one connected to (no rebinding window).
    async fn resolve(&self, host: &str, port: u16) -> Result<(Kind, SocketAddr), String> {
        if let Some(a) = self.cfg.resolve.get(host) {
            return Ok((Kind::Public, *a));
        }
        let local = match &self.cfg.registry {
            Some(r) => r.lock().await.site_for_host(host).is_some(),
            None => false,
        };
        if local {
            let p = if port == 443 {
                crate::tls::https_port()
            } else {
                self.cfg.http_port
            };
            if p == 0 {
                return Err("the daemon's own proxy isn't listening there".into());
            }
            return Ok((Kind::Local, SocketAddr::from(([127, 0, 0, 1], p))));
        }
        let refuse = || {
            format!("refused: {host} is a loopback or private address, which this proxy never connects to")
        };
        if let Ok(ip) = host.parse::<IpAddr>() {
            return if public_ip(ip) {
                Ok((Kind::Public, SocketAddr::new(ip, port)))
            } else {
                Err(refuse())
            };
        }
        let addrs: Vec<SocketAddr> = timeout(CONNECT_T, tokio::net::lookup_host((host, port)))
            .await
            .map_err(|_| format!("DNS lookup of {host} timed out"))?
            .map_err(|e| format!("DNS lookup of {host} failed: {e}"))?
            .collect();
        if addrs.is_empty() {
            return Err(format!("{host} did not resolve"));
        }
        if !addrs.iter().all(|a| public_ip(a.ip())) {
            return Err(refuse());
        }
        Ok((Kind::Public, addrs[0]))
    }

    fn connector(&self, kind: &Kind) -> Result<tokio_rustls::TlsConnector, String> {
        match kind {
            Kind::Public => Ok(tokio_rustls::TlsConnector::from(self.cfg.up_tls.clone())),
            Kind::Local => crate::loadtest::tls_connector().map_err(|e| format!("local CA: {e}")),
        }
    }

    // ---- the proxy ----

    async fn handle(self: Arc<Self>, req: Request<Incoming>) -> Response<Full<Bytes>> {
        let site = site_name(req.headers());
        if req.method() == Method::CONNECT {
            return self.connect(req, site).await;
        }
        let uri = req.uri().clone();
        match (uri.scheme_str(), uri.host()) {
            (Some("http"), Some(h)) => match clean_host(h) {
                Some(host) => {
                    let port = uri.port_u16().unwrap_or(80);
                    self.forward(req, "http", host, port, &site, false).await
                }
                None => text(StatusCode::BAD_REQUEST, "bad host"),
            },
            _ => text(
                StatusCode::BAD_REQUEST,
                "This is the Paddock outbound proxy: point HTTP_PROXY / HTTPS_PROXY here, don't browse to it. See `paddock outbound open`.",
            ),
        }
    }

    async fn connect(
        self: Arc<Self>,
        req: Request<Incoming>,
        site: String,
    ) -> Response<Full<Bytes>> {
        let t0 = Instant::now();
        let (host, port) = match req
            .uri()
            .authority()
            .map(|a| a.as_str())
            .map(parse_authority)
        {
            Some(Ok(v)) => v,
            Some(Err(e)) => return text(StatusCode::BAD_REQUEST, e),
            None => return text(StatusCode::BAD_REQUEST, "CONNECT needs host:port"),
        };
        let mut rec = Rec {
            at_ms: now_ms(),
            site: site.clone(),
            kind: "tunnel",
            method: "CONNECT".into(),
            host: host.clone(),
            port,
            ..Default::default()
        };
        let (_, addr) = match self.resolve(&host, port).await {
            Ok(v) => v,
            Err(e) => {
                let code = refusal(&e);
                rec.status = code.as_u16();
                rec.error = Some(e.clone());
                self.push(rec);
                return text(code, &e);
            }
        };
        let inspect = self.st().inspect.contains(&host);
        if inspect {
            let me = self.clone();
            let on = hyper::upgrade::on(req);
            tokio::spawn(async move {
                if let Ok(up) = on.await {
                    me.mitm(TokioIo::new(up), host, port, site).await;
                }
            });
            return Response::new(Full::default());
        }
        let up = match timeout(CONNECT_T, TcpStream::connect(addr)).await {
            Ok(Ok(s)) => s,
            other => {
                let e = match other {
                    Ok(Err(e)) => format!("connect to {host}:{port} failed: {e}"),
                    _ => format!("connect to {host}:{port} timed out"),
                };
                rec.status = 502;
                rec.error = Some(e.clone());
                rec.dur_ms = t0.elapsed().as_millis() as u64;
                self.push(rec);
                return text(StatusCode::BAD_GATEWAY, &e);
            }
        };
        rec.status = 200;
        rec.open = true;
        let id = self.push(rec);
        let me = self.clone();
        let on = hyper::upgrade::on(req);
        tokio::spawn(async move {
            let (out, inb) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
            if let Ok(client) = on.await {
                let (cr, cw) = tokio::io::split(TokioIo::new(client));
                let (ur, uw) = tokio::io::split(up);
                let _ = timeout(CONN_LIFETIME, async {
                    tokio::join!(pump(cr, uw, out.clone()), pump(ur, cw, inb.clone()));
                })
                .await;
            }
            me.update(id, |r| {
                r.open = false;
                r.dur_ms = t0.elapsed().as_millis() as u64;
                r.bytes_out = out.load(Ordering::Relaxed);
                r.bytes_in = inb.load(Ordering::Relaxed);
            });
        });
        Response::new(Full::default())
    }

    /// A decrypted CONNECT: serve the client over TLS with a leaf for `host`.
    async fn mitm<IO>(self: Arc<Self>, io: IO, host: String, port: u16, site: String)
    where
        IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let t0 = Instant::now();
        let fail = |e: String| {
            self.push(Rec {
                at_ms: now_ms(),
                site: site.clone(),
                kind: "tunnel",
                method: "CONNECT".into(),
                host: host.clone(),
                port,
                status: 495,
                inspected: true,
                dur_ms: t0.elapsed().as_millis() as u64,
                error: Some(e),
                ..Default::default()
            });
        };
        let cfg = match self.leaf_config(&host) {
            Ok(c) => c,
            Err(e) => return fail(e),
        };
        let tls = match timeout(CONNECT_T, tokio_rustls::TlsAcceptor::from(cfg).accept(io)).await {
            Ok(Ok(t)) => t,
            Ok(Err(e)) => {
                return fail(format!(
                    "TLS handshake with the app failed ({e}); does it trust the Paddock CA?"
                ))
            }
            Err(_) => return fail("TLS handshake with the app timed out".into()),
        };
        let me = self.clone();
        let svc = service_fn(move |req: Request<Incoming>| {
            let (me, host, site) = (me.clone(), host.clone(), site.clone());
            async move { Ok::<_, Infallible>(me.forward(req, "https", host, port, &site, true).await) }
        });
        let conn = http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(HEAD_T)
            .serve_connection(TokioIo::new(tls), svc);
        let _ = timeout(CONN_LIFETIME, conn).await;
    }

    fn leaf_config(&self, host: &str) -> Result<Arc<rustls::ServerConfig>, String> {
        if let Some(c) = self
            .leaf
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(host)
        {
            return Ok(c.clone());
        }
        let ca = self.cfg.ca.as_ref().ok_or("the local CA isn't available")?;
        let (cert, key) = ca
            .issue(host)
            .map_err(|e| format!("minting a certificate for {host}: {e}"))?;
        let mut c = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .map_err(|e| e.to_string())?;
        // HTTP/1.1 only: the relay below speaks nothing else.
        c.alpn_protocols = vec![b"http/1.1".to_vec()];
        let c = Arc::new(c);
        self.leaf
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(host.to_string(), c.clone());
        Ok(c)
    }

    /// Relay one request upstream, buffering both bodies (<= [`MAX_BODY`]) and recording it.
    async fn forward(
        &self,
        req: Request<Incoming>,
        scheme: &'static str,
        host: String,
        port: u16,
        site: &str,
        inspected: bool,
    ) -> Response<Full<Bytes>> {
        let t0 = Instant::now();
        let bodies = self.bodies.load(Ordering::Relaxed);
        let (parts, body) = req.into_parts();
        let target = parts
            .uri
            .path_and_query()
            .map(|p| p.as_str().to_string())
            .unwrap_or_else(|| "/".into());
        let mut rec = Rec {
            at_ms: now_ms(),
            site: site.into(),
            kind: if scheme == "http" { "http" } else { "https" },
            method: parts.method.to_string(),
            host: host.clone(),
            port,
            target: reqlog::redact_target(&target),
            inspected,
            req_headers: masked_headers(&parts.headers),
            req_ct: parts
                .headers
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .into(),
            ..Default::default()
        };
        let done = |this: &Self, mut rec: Rec, status: StatusCode, err: Option<String>| {
            rec.dur_ms = t0.elapsed().as_millis() as u64;
            rec.status = status.as_u16();
            rec.error = err.clone();
            this.push(rec);
            text(status, &err.unwrap_or_default())
        };
        let Ok(reqb) = Limited::new(body, MAX_BODY)
            .collect()
            .await
            .map(|c| c.to_bytes())
        else {
            return done(
                self,
                rec,
                StatusCode::PAYLOAD_TOO_LARGE,
                Some("request body over the 8 MiB cap".into()),
            );
        };
        rec.bytes_out = reqb.len() as u64;
        rec.req_body = kept_body(bodies, &parts.headers, &reqb);

        let (kind, addr) = match self.resolve(&host, port).await {
            Ok(v) => v,
            Err(e) => return done(self, rec, refusal(&e), Some(e)),
        };
        let mut out = Request::builder()
            .method(parts.method.clone())
            .uri(target.as_str());
        for (k, v) in &parts.headers {
            if hop_by_hop(k.as_str()) || (bodies && k.as_str() == "accept-encoding") {
                continue;
            }
            out = out.header(k, v);
        }
        let default = if scheme == "http" { 80 } else { 443 };
        let hostport = if port == default {
            host.clone()
        } else {
            format!("{host}:{port}")
        };
        let Ok(out) = out
            .header("host", hostport)
            .header("connection", "close")
            .body(Full::new(reqb))
        else {
            return done(
                self,
                rec,
                StatusCode::BAD_REQUEST,
                Some("malformed request".into()),
            );
        };
        let res = timeout(EXCHANGE_T, async {
            let tcp = timeout(CONNECT_T, TcpStream::connect(addr))
                .await
                .map_err(|_| format!("connect to {host}:{port} timed out"))?
                .map_err(|e| format!("connect to {host}:{port} failed: {e}"))?;
            let resp = if scheme == "https" {
                let name =
                    ServerName::try_from(host.clone()).map_err(|_| "bad host name".to_string())?;
                let tls = timeout(CONNECT_T, self.connector(&kind)?.connect(name, tcp))
                    .await
                    .map_err(|_| "TLS handshake with the server timed out".to_string())?
                    .map_err(|e| format!("TLS to {host} failed: {e}"))?;
                exchange(TokioIo::new(tls), out).await?
            } else {
                exchange(TokioIo::new(tcp), out).await?
            };
            let (p, b) = resp.into_parts();
            let b = Limited::new(b, MAX_BODY)
                .collect()
                .await
                .map_err(|_| "response body over the 8 MiB cap".to_string())?
                .to_bytes();
            Ok::<_, String>((p, b))
        })
        .await;
        let (p, b) = match res {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => return done(self, rec, StatusCode::BAD_GATEWAY, Some(e)),
            Err(_) => {
                return done(
                    self,
                    rec,
                    StatusCode::GATEWAY_TIMEOUT,
                    Some("the server took over 60 s".into()),
                )
            }
        };
        rec.status = p.status.as_u16();
        rec.bytes_in = b.len() as u64;
        rec.res_headers = masked_headers(&p.headers);
        rec.res_ct = p
            .headers
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .into();
        rec.res_body = kept_body(bodies, &p.headers, &b);
        rec.dur_ms = t0.elapsed().as_millis() as u64;
        self.push(rec);
        let mut r = Response::builder().status(p.status);
        for (k, v) in &p.headers {
            if !hop_by_hop(k.as_str()) {
                r = r.header(k, v);
            }
        }
        r.body(Full::new(b))
            .unwrap_or_else(|_| text(StatusCode::BAD_GATEWAY, "bad response"))
    }
}

/// 403 for a policy refusal, 502 when the name just didn't resolve.
fn refusal(e: &str) -> StatusCode {
    if e.starts_with("refused") {
        StatusCode::FORBIDDEN
    } else {
        StatusCode::BAD_GATEWAY
    }
}

fn text(status: StatusCode, msg: &str) -> Response<Full<Bytes>> {
    let mut r = Response::new(Full::new(Bytes::from(msg.to_string())));
    *r.status_mut() = status;
    r.headers_mut().insert(
        "content-type",
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    r
}

async fn exchange<IO>(io: IO, req: Request<Full<Bytes>>) -> Result<Response<Incoming>, String>
where
    IO: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let (mut tx, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(|e| e.to_string())?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    tx.send_request(req)
        .await
        .map_err(|e| format!("upstream: {e}"))
}

/// Copy `r` to `w` counting bytes; ends on EOF, idle timeout, error or the byte cap.
async fn pump<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(mut r: R, mut w: W, n: Arc<AtomicU64>) {
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let k = match timeout(TUNNEL_IDLE, r.read(&mut buf)).await {
            Ok(Ok(k)) if k > 0 => k,
            _ => break,
        };
        if n.fetch_add(k as u64, Ordering::Relaxed) + k as u64 > MAX_TUNNEL
            || w.write_all(&buf[..k]).await.is_err()
        {
            break;
        }
    }
    let _ = w.shutdown().await;
}

/// Accept loop: loopback only (the caller bound it), at most `max_conns` at once.
pub async fn run(listener: TcpListener, sh: Arc<Shared>) {
    if let Ok(a) = listener.local_addr() {
        sh.port.store(a.port() as u64, Ordering::Relaxed);
    }
    loop {
        let Ok((stream, peer)) = listener.accept().await else {
            continue;
        };
        if !peer.ip().is_loopback() {
            continue;
        }
        let Ok(permit) = sh.conns.clone().try_acquire_owned() else {
            continue; // over the cap: drop the connection
        };
        let sh = sh.clone();
        tokio::spawn(async move {
            let svc = service_fn(move |req| sh.clone().handle(req).map_infallible());
            let _ = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(HEAD_T)
                .serve_connection(TokioIo::new(stream), svc)
                .with_upgrades()
                .await;
            drop(permit);
        });
    }
}

trait MapInfallible: std::future::Future + Sized {
    fn map_infallible(self) -> impl std::future::Future<Output = Result<Self::Output, Infallible>> {
        async { Ok(self.await) }
    }
}
impl<F: std::future::Future> MapInfallible for F {}

/// Bind and run the daemon's proxy. `PADDOCK_OUTBOUND_PORT`, else 9914, else any free port.
pub async fn serve(registry: Arc<Mutex<Registry>>, http_port: u16) -> anyhow::Result<()> {
    let ca = LocalCa::load_or_create().ok().map(Arc::new);
    let resolve = paddock_core::env::var("PADDOCK_OUTBOUND_RESOLVE")
        .map(|s| parse_resolve(&s))
        .unwrap_or_default();
    let sh = Shared::new(Cfg {
        registry: Some(registry),
        http_port,
        resolve,
        ca,
        up_tls: public_client_config(),
        max_conns: MAX_CONNS,
    });
    let preferred = paddock_core::env::var("PADDOCK_OUTBOUND_PORT")
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_PORT);
    let listener = match TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], preferred))).await {
        Ok(l) => l,
        Err(_) => TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?,
    };
    let _ = SHARED.set(sh.clone());
    tracing::info!(
        port = listener.local_addr()?.port(),
        "outbound proxy listening"
    );
    run(listener, sh).await;
    Ok(())
}

// ---- hooks used by the registry, the viewer, and the CLI -----------------------------------

/// `PADDOCK_OUTBOUND_PROXY` / `HTTP(S)_PROXY` FastCGI params for an opted-in site.
pub fn params(site: &str) -> Vec<(String, String)> {
    SHARED.get().map(|s| s.params(site)).unwrap_or_default()
}

pub fn handles(path: &str) -> bool {
    path == "/outbound" || path == "/outbound.json" || path.starts_with("/outbound/")
}

fn jreply(v: Value) -> Response<crate::dumps::DumpsBody> {
    crate::tinker::reply(StatusCode::OK, "application/json", &v.to_string())
}

impl Shared {
    fn status(&self) -> Value {
        let st = self.st();
        let mut sites: Vec<_> = st.sites.iter().cloned().collect();
        sites.sort();
        let mut inspect: Vec<_> = st.inspect.iter().cloned().collect();
        inspect.sort();
        json!({"port": self.port(), "url": self.url(""), "sites": sites, "inspect": inspect, "bodies": self.bodies.load(Ordering::Relaxed),
               "ca": paddock_core::paths::certs_dir(None).map(|d| d.join("ca.pem").display().to_string()).unwrap_or_default(),
               "ring": RING, "captured": st.ring.len()})
    }

    fn list(&self, after: u64) -> Value {
        let rows: Vec<Value> = self
            .st()
            .ring
            .iter()
            .filter(|r| r.id > after || r.open)
            .map(Rec::summary)
            .collect();
        let mut v = self.status();
        v["recs"] = json!(rows);
        v["known"] = json!(crate::tinker::site_names());
        v
    }

    fn ctl(&self, v: &Value) -> Result<Value, String> {
        let on = v["on"].as_bool().unwrap_or(false);
        match v["action"].as_str().unwrap_or("") {
            "site" => self.set_site(
                v["site"]
                    .as_str()
                    .filter(|s| clean_host(s).is_some())
                    .ok_or("site required")?,
                on,
            )?,
            "inspect" => self.set_inspect(v["host"].as_str().ok_or("host required")?, on)?,
            "bodies" => self.bodies.store(on, Ordering::Relaxed),
            "clear" => self.st().ring.clear(),
            _ => return Err("unknown action".into()),
        }
        Ok(self.status())
    }

    /// A mock route from a captured response (`paddock mock` file `name`).
    fn mock(&self, id: u64, name: &str) -> Result<Value, String> {
        if !paddock_core::mock::valid_name(name) {
            return Err("name must be a-z, 0-9, `-`".into());
        }
        let rec = self
            .st()
            .ring
            .iter()
            .find(|r| r.id == id)
            .cloned()
            .ok_or("that request is gone")?;
        let route_path = rec.target.split('?').next().unwrap_or("/").to_string();
        let route = mock_route(&rec, &route_path)?;
        let dir = paddock_core::mock::mocks_dir(None).map_err(|e| e.to_string())?;
        let routes = crate::mocks::save_route(&dir, name, route)?;
        crate::mocks::RELOAD.notify_one();
        Ok(
            json!({"ok": true, "name": name, "method": rec.method, "path": route_path, "status": rec.status, "routes": routes, "host": format!("{name}.mock.<tld>")}),
        )
    }
}

fn mock_route(rec: &Rec, path: &str) -> Result<paddock_core::mock::Route, String> {
    if rec.kind == "tunnel" || rec.status == 0 || rec.error.is_some() {
        return Err("only a request that got a response can become a mock".into());
    }
    if !["GET", "POST", "PUT", "PATCH", "DELETE"].contains(&rec.method.as_str()) {
        return Err("method must be GET, POST, PUT, PATCH or DELETE".into());
    }
    if rec.res_body.is_empty() && rec.bytes_in > 0 {
        return Err("no response body was captured: turn on \"Capture text bodies\" (and inspect the host for https), then repeat the call".into());
    }
    let headers: Vec<(String, String)> = rec
        .res_headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
        .collect();
    crate::mocks::recorded_route(
        &rec.method,
        path,
        rec.status,
        &headers,
        rec.res_body.as_bytes(),
    )
}

pub async fn handle(req: Request<Incoming>) -> Response<crate::dumps::DumpsBody> {
    let hdr = |n: &str| {
        req.headers()
            .get(n)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let plain = |s: StatusCode, m: &'static str| crate::tinker::reply(s, "text/plain", m);
    if !crate::tinker::same_origin(
        hdr("host").as_deref(),
        hdr("origin").as_deref(),
        crate::dumps::port(),
    ) {
        return plain(StatusCode::FORBIDDEN, "forbidden");
    }
    let token = crate::tinker::token_ok(hdr("x-paddock-tinker").as_deref());
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    let q = |k: &str| {
        let pre = format!("{k}=");
        req.uri()
            .query()
            .and_then(|q| q.split('&').find_map(|p| p.strip_prefix(pre.as_str())))
            .map(str::to_string)
    };
    if method == Method::GET && path == "/outbound" {
        return crate::tinker::reply(StatusCode::OK, "text/html; charset=utf-8", PAGE);
    }
    let Some(sh) = SHARED.get() else {
        return plain(
            StatusCode::SERVICE_UNAVAILABLE,
            "the outbound proxy isn't running",
        );
    };
    match (&method, path.as_str()) {
        (&Method::GET, "/outbound.json") => match q("id").and_then(|v| v.parse::<u64>().ok()) {
            Some(id) => match sh.st().ring.iter().find(|r| r.id == id) {
                Some(r) => jreply(json!({"rec": r.view(), "curl": r.curl()})),
                None => plain(StatusCode::NOT_FOUND, "not found"),
            },
            None => jreply(sh.list(q("after").and_then(|v| v.parse().ok()).unwrap_or(0))),
        },
        (&Method::POST, "/outbound/ctl" | "/outbound/mock") => {
            if !token {
                return plain(StatusCode::FORBIDDEN, "forbidden");
            }
            let Ok(raw) = Limited::new(req.into_body(), 4096)
                .collect()
                .await
                .map(|c| c.to_bytes())
            else {
                return plain(StatusCode::BAD_REQUEST, "bad body");
            };
            let v: Value = serde_json::from_slice(&raw).unwrap_or_default();
            let r = if path == "/outbound/mock" {
                sh.mock(
                    v["id"].as_u64().unwrap_or(0),
                    v["name"].as_str().unwrap_or(""),
                )
            } else {
                sh.ctl(&v)
            };
            jreply(r.unwrap_or_else(|e| json!({"ok": false, "error": e})))
        }
        _ => plain(StatusCode::NOT_FOUND, "not found"),
    }
}

/// `paddock outbound`: `status` (url, port, sites), `on`, `off`.
pub async fn dispatch(state: &DaemonState, action: &str, site: Option<String>) -> Ipc {
    let msg = |v: Value| Ipc::Message {
        text: v.to_string(),
    };
    let err = |m: &str| Ipc::Error { message: m.into() };
    let Some(sh) = SHARED.get() else {
        return err("the outbound proxy isn't running");
    };
    match action {
        "status" => msg(sh.status()),
        "on" | "off" => {
            let Some(site) = site.map(|s| s.to_lowercase()) else {
                return err("a site name is required");
            };
            if action == "on"
                && !state
                    .registry
                    .lock()
                    .await
                    .site_infos()
                    .iter()
                    .any(|s| s.name == site)
            {
                return err(&format!("no site named `{site}` (see `paddock sites`)"));
            }
            match sh.set_site(&site, action == "on") {
                Ok(()) => msg(sh.status()),
                Err(e) => err(&e),
            }
        }
        _ => err("unknown action"),
    }
}

// ---- tests --------------------------------------------------------------------------

#[cfg(test)]
mod tests;
