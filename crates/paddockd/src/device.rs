//! `paddock device` — a small, opt-in, LAN-facing helper for testing on a phone.
//!
//! SECURITY MODEL. Everything here is OFF until `paddock device on`. When on:
//! - listeners bind to the Mac's single private LAN address, never `0.0.0.0`;
//! - the helper port serves a fixed whitelist of routes and only the *public* CA
//!   certificate (the PEM is filtered to `CERTIFICATE` blocks and refused outright
//!   if the file contains any private-key material). The CA key is never read here;
//! - per-site proxy ports are opt-in per site and expose that whole site to the LAN;
//! - everything shuts off 15 minutes after the last `on`, and each access is logged.
//!
//! Anyone on the same network can fetch the CA certificate and (for opted-in
//! sites) browse them. The landing page and CLI both say so.

use std::collections::{BTreeMap, VecDeque};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::HeaderValue;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use paddock_core::device as dev;
use paddock_core::ipc::Response as Ipc;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, Semaphore};
use tokio::task::{AbortHandle, JoinSet};

use crate::server::DaemonState;

const AUTO_OFF: Duration = Duration::from_secs(15 * 60);
const DEFAULT_PORT: u16 = 8765;
const SITE_PORTS: std::ops::RangeInclusive<u16> = 8766..=8799;
const MAX_CONNS: usize = 64;
const LAN_NOTICE: &str =
    "The per-site LAN leg is cleartext http on your network: use it only on a network you trust.";
const WARNING: &str = "Anyone on this Wi-Fi/LAN can fetch the Paddock CA certificate (and browse any site you \
     opt in below) while this is on. It turns itself off after 15 minutes. Don't use it on a network you don't trust.";

struct SiteLan {
    port: u16,
    /// 128-bit random secret (hex) the device must present; shown only to the
    /// local user (CLI/QR), never on the LAN-visible landing page.
    token: String,
    abort: AbortHandle,
}

struct Running {
    ip: Ipv4Addr,
    port: u16,
    expires: Instant,
    gen: u64,
    landing: AbortHandle,
    /// site -> (port, abort)
    sites: BTreeMap<String, SiteLan>,
}

impl Running {
    fn stop(self) {
        self.landing.abort();
        for (_, s) in self.sites {
            s.abort.abort();
        }
    }
}

static RUN: OnceLock<Mutex<Option<Running>>> = OnceLock::new();
static ACCESS: OnceLock<StdMutex<VecDeque<String>>> = OnceLock::new();
static GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn run() -> &'static Mutex<Option<Running>> {
    RUN.get_or_init(|| Mutex::new(None))
}

fn log_access(line: String) {
    tracing::info!(target: "paddockd::device", "{line}");
    let mut q = ACCESS.get_or_init(Default::default).lock().unwrap();
    if q.len() >= 25 {
        q.pop_front();
    }
    q.push_back(format!(
        "{} {line}",
        chrono::Local::now().format("%H:%M:%S")
    ));
}

fn err(m: impl Into<String>) -> Ipc {
    Ipc::Error { message: m.into() }
}

fn port() -> u16 {
    paddock_core::env::var("PADDOCK_DEVICE_PORT")
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_PORT)
}

fn ca_pem_path() -> anyhow::Result<std::path::PathBuf> {
    Ok(paddock_core::paths::certs_dir(None)?.join("ca.pem"))
}

#[cfg(test)]
static TEST_PEM: OnceLock<String> = OnceLock::new();

/// The public CA certificate PEM, or why it can't be served.
fn public_ca() -> Result<String, String> {
    #[cfg(test)]
    if let Some(p) = TEST_PEM.get() {
        return dev::public_certs_only(p).ok_or_else(|| "not a plain certificate PEM".to_string());
    }
    let path = ca_pem_path().map_err(|e| e.to_string())?;
    let raw = std::fs::read_to_string(&path).map_err(|_| {
        "the local CA doesn't exist yet; it is created when the daemon first serves HTTPS \
         (run `paddock secure <site>` once)"
            .to_string()
    })?;
    dev::public_certs_only(&raw)
        .ok_or_else(|| format!("{} is not a plain certificate PEM", path.display()))
}

pub async fn dispatch(
    state: &DaemonState,
    action: &str,
    site: Option<String>,
    allow_insecure: bool,
) -> Ipc {
    let site = site.map(|s| s.to_lowercase());
    match action {
        "status" => status(state, site).await,
        "off" => {
            if let Some(r) = run().lock().await.take() {
                r.stop();
                log_access("device helper turned off".into());
            }
            Ipc::Message {
                text: json!({"enabled": false}).to_string(),
            }
        }
        "on" => match enable(state, site, allow_insecure).await {
            Ok(()) => status(state, None).await,
            Err(e) => err(e),
        },
        "url" => {
            let Some(site) = site else {
                return err("a site name is required");
            };
            let g = run().lock().await;
            match g.as_ref().and_then(|r| r.sites.get(&site).map(|s| (r.ip, s.port, s.token.clone()))) {
                Some((ip, p, tok)) => Ipc::Message {
                    text: json!({"site": site, "url": entry_url(ip, p, &tok)}).to_string(),
                },
                None => err(format!(
                    "`{site}` has no LAN URL. Run `paddock device on {site}` first (the helper is off by default)."
                )),
            }
        }
        other => err(format!("unknown device action `{other}`")),
    }
}

async fn status(state: &DaemonState, _site: Option<String>) -> Ipc {
    let lan = dev::detect_lan_ip();
    let g = run().lock().await;
    let access: Vec<String> = ACCESS
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .iter()
        .cloned()
        .collect();
    let tld_hint = state.registry.lock().await.tld_list();
    let doc = match g.as_ref() {
        Some(r) => json!({
            "enabled": true,
            "lan_ip": r.ip.to_string(),
            "port": r.port,
            "url": format!("http://{}:{}/", r.ip, r.port),
            "expires_in_secs": r.expires.saturating_duration_since(Instant::now()).as_secs(),
            "sites": r.sites.iter().map(|(n, s)| json!({"site": n, "url": entry_url(r.ip, s.port, &s.token)})).collect::<Vec<_>>(),
            "lan_proxy_notice": LAN_NOTICE,
            "warning": WARNING,
            "recent_access": access,
        }),
        None => json!({
            "enabled": false,
            "lan_ip": lan.map(|i| i.to_string()),
            "port": port(),
            "sites": [],
            "warning": WARNING,
            "recent_access": access,
            "hint": if lan.is_some() { "run `paddock device on [site]` to start the helper" } else { "no private LAN address found; set PADDOCK_LAN_IP if this is wrong" },
        }),
    };
    let mut doc = doc;
    doc["tlds"] = json!(tld_hint);
    Ipc::Message {
        text: doc.to_string(),
    }
}

async fn enable(
    state: &DaemonState,
    site: Option<String>,
    allow_insecure: bool,
) -> Result<(), String> {
    let ip = dev::detect_lan_ip().ok_or(
        "could not find a private LAN IPv4 address (not on Wi-Fi/Ethernet?). \
         Set PADDOCK_LAN_IP=<address> to override.",
    )?;
    public_ca()?; // refuse to start with nothing safe to serve

    // The site's host/secure flag, looked up before taking the device lock.
    let site_info = match &site {
        Some(name) => Some(
            state
                .registry
                .lock()
                .await
                .site_infos()
                .into_iter()
                .find(|s| &s.name == name)
                .ok_or_else(|| format!("no site named `{name}` (see `paddock sites`)"))?,
        ),
        None => None,
    };

    if let Some(info) = &site_info {
        if !allow_insecure {
            if info.secure {
                return Err(format!(
                    "`{}` is HTTPS-only, but the LAN URL is plain http on your network. \
                     Re-run with --allow-insecure to expose it anyway.",
                    info.name
                ));
            }
            let env = std::fs::read_to_string(std::path::Path::new(&info.path).join(".env"))
                .unwrap_or_default();
            if app_url_is_https(&env) {
                return Err(format!(
                    "`{}` has an https APP_URL in .env, so the app will redirect/generate https links \
                     the phone can't follow. Fix APP_URL or re-run with --allow-insecure.",
                    info.name
                ));
            }
        }
    }

    let mut g = run().lock().await;
    // A changed LAN address (new network) invalidates the old binds.
    if g.as_ref().is_some_and(|r| r.ip != ip) {
        g.take().map(Running::stop);
    }
    if g.is_none() {
        let p = port();
        let listener = TcpListener::bind(SocketAddr::from((ip, p)))
            .await
            .map_err(|e| format!("could not bind {ip}:{p}: {e}"))?;
        let gen = GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let task = tokio::spawn(landing_loop(listener, ip, p));
        *g = Some(Running {
            ip,
            port: p,
            expires: Instant::now() + AUTO_OFF,
            gen,
            landing: task.abort_handle(),
            sites: BTreeMap::new(),
        });
        tokio::spawn(expiry_watch(gen));
        log_access(format!(
            "device helper on at http://{ip}:{p}/ (auto-off in 15 min)"
        ));
    }
    let r = g.as_mut().expect("just ensured");
    r.expires = Instant::now() + AUTO_OFF;

    if let (Some(info), Some(name)) = (site_info, site) {
        if !r.sites.contains_key(&name) {
            let mut bound = None;
            for p in SITE_PORTS {
                if let Ok(l) = TcpListener::bind(SocketAddr::from((ip, p))).await {
                    bound = Some((l, p));
                    break;
                }
            }
            let (l, p) = bound.ok_or("no free port for a per-site proxy (8766-8799)")?;
            let token = new_token()?;
            let task = tokio::spawn(site_loop(
                l,
                state.clone(),
                name.clone(),
                info.host.clone(),
                p,
                token.clone(),
            ));
            log_access(format!(
                "LAN proxy for `{name}` on http://{ip}:{p}/ (whole site exposed to the LAN)"
            ));
            r.sites.insert(
                name,
                SiteLan {
                    port: p,
                    token,
                    abort: task.abort_handle(),
                },
            );
        }
    }
    Ok(())
}

async fn expiry_watch(gen: u64) {
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let mut g = run().lock().await;
        match g.as_ref() {
            Some(r) if r.gen == gen => {
                if Instant::now() >= r.expires {
                    g.take().map(Running::stop);
                    log_access("device helper auto-off (15 minute timer)".into());
                    return;
                }
            }
            _ => return, // turned off, or replaced by a newer run
        }
    }
}

type Body = http_body_util::combinators::BoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>;

fn reply(status: StatusCode, ctype: &str, body: impl Into<Bytes>) -> Response<Body> {
    let mut r = Response::new(
        Full::new(body.into())
            .map_err(|e: std::convert::Infallible| match e {})
            .boxed(),
    );
    *r.status_mut() = status;
    let h = r.headers_mut();
    h.insert(
        "content-type",
        HeaderValue::from_str(ctype).unwrap_or(HeaderValue::from_static("text/plain")),
    );
    h.insert("cache-control", HeaderValue::from_static("no-store"));
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    r
}

async fn landing_loop(listener: TcpListener, ip: Ipv4Addr, port: u16) {
    let sem = Arc::new(Semaphore::new(MAX_CONNS));
    let mut conns = JoinSet::new(); // dropped (aborted) with this task
    loop {
        let Ok((stream, peer)) = listener.accept().await else {
            continue;
        };
        let Ok(permit) = sem.clone().try_acquire_owned() else {
            continue; // too many open connections: drop
        };
        conns.spawn(async move {
            let svc = service_fn(move |req: Request<Incoming>| async move {
                Ok::<_, std::convert::Infallible>(landing(req, peer, ip, port).await)
            });
            let _ = http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(stream), svc)
                .await;
            drop(permit);
        });
        while conns.try_join_next().is_some() {}
    }
}

async fn landing(
    req: Request<Incoming>,
    peer: SocketAddr,
    ip: Ipv4Addr,
    port: u16,
) -> Response<Body> {
    let path = req.uri().path().to_string();
    let resp = route(req.method(), &path, ip, port).await;
    log_access(format!(
        "{} {} {} -> {}",
        peer.ip(),
        req.method(),
        path,
        resp.status().as_u16()
    ));
    resp
}

/// The strict route table. Nothing but these paths is ever served.
async fn route(method: &Method, path: &str, ip: Ipv4Addr, port: u16) -> Response<Body> {
    if method != Method::GET && method != Method::HEAD {
        return reply(
            StatusCode::METHOD_NOT_ALLOWED,
            "text/plain",
            "method not allowed",
        );
    }
    let pem = match public_ca() {
        Ok(p) => p,
        Err(e) => return reply(StatusCode::SERVICE_UNAVAILABLE, "text/plain", e),
    };
    match path {
        "/" => reply(
            StatusCode::OK,
            "text/html; charset=utf-8",
            landing_html(ip, port),
        ),
        "/ca.pem" => reply(StatusCode::OK, "application/x-pem-file", pem),
        "/ca.crt" => {
            use base64::Engine;
            let der = dev::cert_base64(&pem)
                .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok());
            match der {
                Some(d) => reply(StatusCode::OK, "application/x-x509-ca-cert", d),
                None => reply(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "text/plain",
                    "bad certificate",
                ),
            }
        }
        "/paddock-ca.mobileconfig" => match dev::mobileconfig(&pem) {
            Some(m) => reply(StatusCode::OK, "application/x-apple-aspen-config", m),
            None => reply(
                StatusCode::INTERNAL_SERVER_ERROR,
                "text/plain",
                "bad certificate",
            ),
        },
        "/qr.svg" => match dev::qr_svg(&format!("http://{ip}:{port}/")) {
            Some(s) => reply(StatusCode::OK, "image/svg+xml", s),
            None => reply(StatusCode::INTERNAL_SERVER_ERROR, "text/plain", "qr failed"),
        },
        _ => reply(StatusCode::NOT_FOUND, "text/plain", "not found"),
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The landing page (pure; snapshot-tested).
pub fn landing_html(ip: Ipv4Addr, port: u16) -> String {
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Paddock device setup</title>
<style>body{{font:16px/1.5 -apple-system,system-ui,sans-serif;max-width:40em;margin:1em auto;padding:0 1em}}
.warn{{background:#fff3cd;border:1px solid #e0c36a;padding:.7em 1em;border-radius:8px}}
code{{background:#eee;padding:0 .3em;border-radius:4px}}a.btn{{display:inline-block;margin:.3em 0;padding:.6em 1em;background:#1a73e8;color:#fff;border-radius:8px;text-decoration:none}}</style></head><body>
<h1>Paddock device setup</h1>
<p class="warn"><b>Heads up:</b> {warning}</p>
<p>This page: <code>http://{ip}:{port}/</code> &middot; <img src="/qr.svg" alt="QR code for this page" width="160" height="160" style="vertical-align:middle"></p>

<h2>1. Open a site on this phone</h2>
<p>Phones can't resolve <code>*.test</code> on their own: Paddock's DNS only answers on the Mac itself. Honest options:</p>
<ol>
<li><b>Per-site LAN URL (recommended).</b> On the Mac run <code>paddock device on &lt;site&gt;</code>; the site is then reachable at an <code>http://{ip}:&lt;port&gt;/</code> URL (listed below), no DNS needed. Absolute URLs your app generates (e.g. from <code>APP_URL</code>) still point at <code>*.test</code> and won't load on the phone; set <code>APP_URL</code> to the LAN URL while testing.</li>
<li><b>A real hostname for the IP.</b> A name such as <code>{dashed}.sslip.io</code> resolves to {ip}, so <code>http://{dashed}.sslip.io:&lt;port&gt;/</code> reaches the same per-site URLs (handy when you need a hostname rather than an IP, e.g. for cookies or CORS). It does <i>not</i> make <code>*.test</code> resolve, and it needs internet DNS.</li>
<li><b>Your own DNS or hosts entry.</b> A router/DNS server mapping <code>name.test</code> to {ip} would still fail: Paddock's :80/:443 listen on 127.0.0.1 only, and this tool does not change that.</li>
</ol>
<p>Per-site URLs are deliberately <b>not</b> listed here: each carries a one-time secret and is shown only on the Mac (terminal and QR code from <code>paddock device on &lt;site&gt;</code>). {lan_notice}</p>

<h2>2. Trust the Paddock CA (only needed for HTTPS <code>*.test</code>)</h2>
<h3>iPhone / iPad</h3>
<ol><li><a class="btn" href="/paddock-ca.mobileconfig">Download profile</a> and tap Allow.</li>
<li>Settings &rarr; <b>Profile Downloaded</b> &rarr; Install.</li>
<li>Settings &rarr; General &rarr; About &rarr; <b>Certificate Trust Settings</b> &rarr; enable <b>Paddock Local CA</b>.</li></ol>
<h3>Android</h3>
<ol><li><a class="btn" href="/ca.crt">Download ca.crt</a></li>
<li>Settings &rarr; Security (or Security &amp; privacy) &rarr; Encryption &amp; credentials &rarr; Install a certificate &rarr; <b>CA certificate</b> &rarr; pick the file.</li>
<li>Chrome trusts user-installed CAs; many other apps (targeting Android 7+) do not.</li></ol>
<p>Raw PEM: <a href="/ca.pem">/ca.pem</a>. Only the public certificate is served here, never the key.</p>
</body></html>"#,
        warning = esc(WARNING),
        lan_notice = esc(LAN_NOTICE),
        dashed = ip.to_string().replace('.', "-"),
    )
}

async fn site_loop(
    listener: TcpListener,
    state: DaemonState,
    site: String,
    host: String,
    port: u16,
    token: String,
) {
    let sem = Arc::new(Semaphore::new(MAX_CONNS));
    let mut conns = JoinSet::new();
    let cookie = cookie_name(port);
    loop {
        let Ok((stream, peer)) = listener.accept().await else {
            continue;
        };
        let Ok(permit) = sem.clone().try_acquire_owned() else {
            continue;
        };
        let (state, site, host, token, cookie) = (
            state.clone(),
            site.clone(),
            host.clone(),
            token.clone(),
            cookie.clone(),
        );
        conns.spawn(async move {
            let svc = service_fn(move |mut req: Request<Incoming>| {
                let (state, site, host, token, cookie) = (
                    state.clone(),
                    site.clone(),
                    host.clone(),
                    token.clone(),
                    cookie.clone(),
                );
                async move {
                    let cookie_hdr = req
                        .headers()
                        .get(hyper::header::COOKIE)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    let verdict = gate(req.uri().path(), cookie_hdr.as_deref(), &token, &cookie);
                    log_access(format!(
                        "{} {} {} (site `{site}`) {}",
                        peer.ip(),
                        req.method(),
                        redact_path(req.uri().path()),
                        match verdict {
                            Gate::Allow => "ok",
                            Gate::SetCookie => "token accepted",
                            Gate::Deny => "denied",
                        }
                    ));
                    match verdict {
                        Gate::Deny => Ok(not_found()),
                        Gate::SetCookie => Ok(token_redirect(&cookie, &token)),
                        Gate::Allow => {
                            // The phone's Host is an IP:port; route it to this one
                            // site, and make the request look like what it is: a
                            // cleartext request from a real LAN peer.
                            if let Ok(v) = HeaderValue::from_str(&host) {
                                req.headers_mut().insert(hyper::header::HOST, v);
                            }
                            sanitize_lan_headers(req.headers_mut(), peer.ip(), &cookie);
                            req.extensions_mut().insert(crate::proxy::LanPeer(peer));
                            crate::proxy::handle(
                                req,
                                state.registry.clone(),
                                state.http_port,
                                false,
                            )
                            .await
                        }
                    }
                }
            });
            let _ = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .await;
            drop(permit);
        });
        while conns.try_join_next().is_some() {}
    }
}

const TOKEN_PREFIX: &str = "/__paddock/";

fn cookie_name(port: u16) -> String {
    // Cookies are shared across ports on one host, so name it per port.
    format!("paddock_device_{port}")
}

fn entry_url(ip: Ipv4Addr, port: u16, token: &str) -> String {
    format!("http://{ip}:{port}{TOKEN_PREFIX}{token}")
}

/// 128 bits from the OS RNG, hex.
fn new_token() -> Result<String, String> {
    let mut b = [0u8; 16];
    getrandom::getrandom(&mut b)
        .map_err(|e| format!("no OS randomness for the access token: {e}"))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// Constant-time equality (length is public: all tokens are the same length).
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Gate {
    Allow,
    SetCookie,
    Deny,
}

/// Decide a LAN-proxy request: a valid cookie passes; the token path sets the
/// cookie; anything else is denied identically.
fn gate(path: &str, cookie_header: Option<&str>, token: &str, cookie: &str) -> Gate {
    let from_path = path
        .strip_prefix(TOKEN_PREFIX)
        .map(|t| t.trim_end_matches('/'))
        .is_some_and(|t| ct_eq(t.as_bytes(), token.as_bytes()));
    let mut from_cookie = false;
    for pair in cookie_header.unwrap_or("").split(';') {
        if let Some((k, v)) = pair.trim().split_once('=') {
            if k == cookie && ct_eq(v.as_bytes(), token.as_bytes()) {
                from_cookie = true;
            }
        }
    }
    if from_cookie {
        Gate::Allow
    } else if from_path {
        Gate::SetCookie
    } else {
        Gate::Deny
    }
}

/// A path safe to log: the secret is never written to logs.
fn redact_path(path: &str) -> String {
    if path.starts_with(TOKEN_PREFIX) {
        format!("{TOKEN_PREFIX}[token]")
    } else {
        path.to_string()
    }
}

fn not_found() -> Response<Body> {
    reply(StatusCode::NOT_FOUND, "text/plain", "not found")
}

fn token_redirect(cookie: &str, token: &str) -> Response<Body> {
    let mut r = reply(StatusCode::FOUND, "text/plain", "ok");
    r.headers_mut()
        .insert("location", HeaderValue::from_static("/"));
    if let Ok(v) =
        HeaderValue::from_str(&format!("{cookie}={token}; Path=/; HttpOnly; SameSite=Lax"))
    {
        r.headers_mut().insert("set-cookie", v);
    }
    r
}

/// Make a LAN request honest before it reaches the app: drop every client-supplied
/// forwarding header (a phone must not be able to claim to be 127.0.0.1 or HTTPS),
/// remove our own access cookie, and state the real peer and scheme.
fn sanitize_lan_headers(h: &mut hyper::HeaderMap, peer: std::net::IpAddr, cookie: &str) {
    let doomed: Vec<_> = h
        .keys()
        .filter(|k| {
            // Normalise like CGI/PHP and many frameworks do: `X_Forwarded_For` and
            // `x-forwarded-for` are the same header downstream, so match on the
            // underscore-folded name, and drop underscore-named headers outright
            // on this untrusted LAN path (nginx and Apache do the same by default).
            if k.as_str().contains('_') {
                return true;
            }
            let k = k.as_str();
            k == "forwarded"
                || k.starts_with("x-forwarded-")
                || matches!(
                    k,
                    "x-real-ip"
                        | "x-client-ip"
                        | "true-client-ip"
                        | "cf-connecting-ip"
                        | "x-cluster-client-ip"
                        | "x-original-forwarded-for"
                        | "front-end-https"
                        | "x-url-scheme"
                )
        })
        .cloned()
        .collect();
    for k in doomed {
        h.remove(k);
    }
    // Strip our cookie from the Cookie header(s), keep the app's own.
    let kept: Vec<String> = h
        .get_all(hyper::header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .map(str::trim)
        .filter(|p| !p.is_empty() && p.split_once('=').map(|(k, _)| k) != Some(cookie))
        .map(str::to_string)
        .collect();
    h.remove(hyper::header::COOKIE);
    if !kept.is_empty() {
        if let Ok(v) = HeaderValue::from_str(&kept.join("; ")) {
            h.insert(hyper::header::COOKIE, v);
        }
    }
    if let Ok(v) = HeaderValue::from_str(&peer.to_string()) {
        h.insert("x-forwarded-for", v);
    }
    h.insert("x-forwarded-proto", HeaderValue::from_static("http"));
}

/// Whether a `.env` sets `APP_URL=https://...`.
fn app_url_is_https(env: &str) -> bool {
    env.lines().any(|l| {
        l.trim()
            .strip_prefix("APP_URL=")
            .map(|v| {
                v.trim()
                    .trim_matches(|c| c == '"' || c == '\'')
                    .starts_with("https://")
            })
            .unwrap_or(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn landing_page_has_warning_downloads_and_no_site_urls() {
        let ip: Ipv4Addr = "192.168.1.20".parse().unwrap();
        let html = landing_html(ip, 8765);
        assert!(html.contains("Anyone on this Wi-Fi/LAN can fetch"));
        assert!(html.contains("/paddock-ca.mobileconfig"));
        assert!(html.contains("/ca.crt"));
        assert!(html.contains("192-168-1-20.sslip.io"));
        assert!(html.contains("cleartext http"));
        assert!(!html.contains(TOKEN_PREFIX));
    }

    #[test]
    fn token_is_128_bit_random_and_compared_in_constant_time_path() {
        let a = new_token().unwrap();
        let b = new_token().unwrap();
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
        assert!(ct_eq(a.as_bytes(), a.as_bytes()));
        assert!(!ct_eq(a.as_bytes(), b.as_bytes()));
        assert!(!ct_eq(b"abc", b"abcd"));
    }

    #[test]
    fn gate_requires_the_token_via_path_or_cookie() {
        let t = "0123456789abcdef0123456789abcdef";
        let c = cookie_name(8766);
        assert_eq!(gate("/", None, t, &c), Gate::Deny);
        assert_eq!(gate("/anything", Some("a=b"), t, &c), Gate::Deny);
        assert_eq!(gate("/__paddock/wrong", None, t, &c), Gate::Deny);
        assert_eq!(gate("/__paddock/", None, t, &c), Gate::Deny);
        assert_eq!(
            gate(&format!("/__paddock/{t}"), None, t, &c),
            Gate::SetCookie
        );
        assert_eq!(
            gate(&format!("/__paddock/{t}/"), None, t, &c),
            Gate::SetCookie
        );
        assert_eq!(
            gate("/x", Some(&format!("a=b; {c}={t}")), t, &c),
            Gate::Allow
        );
        // Another port's cookie, or a wrong value, does not count.
        assert_eq!(
            gate("/x", Some(&format!("{}={t}", cookie_name(9))), t, &c),
            Gate::Deny
        );
        assert_eq!(gate("/x", Some(&format!("{c}=nope")), t, &c), Gate::Deny);
        assert!(!redact_path(&format!("/__paddock/{t}")).contains(t));
        let r = token_redirect(&c, t);
        let sc = r.headers()["set-cookie"].to_str().unwrap().to_string();
        assert!(sc.contains("HttpOnly") && sc.contains(&format!("{c}={t}")));
        assert_eq!(not_found().status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn lan_headers_are_sanitized_and_peer_is_real() {
        let mut h = hyper::HeaderMap::new();
        for (k, v) in [
            ("x-forwarded-for", "127.0.0.1"),
            ("x-forwarded-host", "evil.test"),
            ("x-forwarded-proto", "https"),
            ("x-forwarded-ssl", "on"),
            ("forwarded", "for=127.0.0.1;proto=https"),
            ("x-real-ip", "127.0.0.1"),
            ("x_forwarded_for", "127.0.0.1"),
            ("cf-connecting-ip", "127.0.0.1"),
            ("cookie", "app=1; paddock_device_8766=SECRET; other=2"),
            ("accept", "*/*"),
        ] {
            h.insert(
                hyper::header::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                v.parse().unwrap(),
            );
        }
        sanitize_lan_headers(
            &mut h,
            "192.168.1.77".parse().unwrap(),
            "paddock_device_8766",
        );
        assert_eq!(h["x-forwarded-for"], "192.168.1.77");
        assert_eq!(h["x-forwarded-proto"], "http");
        for gone in [
            "x-forwarded-host",
            "x-forwarded-ssl",
            "forwarded",
            "x-real-ip",
            "x_forwarded_for",
            "cf-connecting-ip",
        ] {
            assert!(!h.contains_key(gone), "{gone}");
        }
        assert_eq!(h["cookie"], "app=1; other=2");
        assert_eq!(h["accept"], "*/*");
    }

    #[test]
    fn https_app_url_is_detected() {
        assert!(app_url_is_https("A=1\nAPP_URL=https://x.test\n"));
        assert!(app_url_is_https("APP_URL=\"https://x.test\""));
        assert!(!app_url_is_https("APP_URL=http://x.test"));
        assert!(!app_url_is_https("# APP_URL=https://x.test"));
        assert!(!app_url_is_https(""));
    }

    const PEM: &str = "-----BEGIN CERTIFICATE-----\nQUJDRA==\n-----END CERTIFICATE-----\n";

    async fn get(addr: SocketAddr, method: &str, path: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        s.write_all(
            format!("{method} {path} HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n").as_bytes(),
        )
        .await
        .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        out
    }

    #[tokio::test]
    async fn helper_serves_only_the_public_cert_and_stops_when_aborted() {
        // The test PEM also carries a key, to prove the route table can't leak it:
        // everything must refuse rather than serve a mixed file.
        let _ = TEST_PEM.set(PEM.to_string());
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let task = tokio::spawn(landing_loop(l, "127.0.0.1".parse().unwrap(), addr.port()));

        let r = get(addr, "GET", "/ca.pem").await;
        assert!(r.starts_with("HTTP/1.1 200"), "{r}");
        assert!(r.contains("BEGIN CERTIFICATE") && !r.contains("PRIVATE"));
        let r = get(addr, "GET", "/paddock-ca.mobileconfig").await;
        assert!(
            r.contains("application/x-apple-aspen-config") && r.contains("com.apple.security.root")
        );
        let r = get(addr, "GET", "/qr.svg").await;
        assert!(r.contains("image/svg+xml") && r.contains("<svg"));
        let r = get(addr, "GET", "/").await;
        assert!(r.contains("Paddock device setup"));
        for bad in [
            "/ca.key",
            "/certs/ca.key",
            "/../ca.key",
            "/ca.pem/../ca.key",
            "/ca.pem?x=1/../../ca.key",
            "/etc/passwd",
        ] {
            let r = get(addr, "GET", bad).await;
            // `?query` is ignored by routing (path only) so that one is the cert; the rest 404.
            if bad.starts_with("/ca.pem?") {
                assert!(!r.contains("PRIVATE"));
            } else {
                assert!(r.starts_with("HTTP/1.1 404"), "{bad}: {r}");
            }
        }
        assert!(get(addr, "POST", "/ca.pem")
            .await
            .starts_with("HTTP/1.1 405"));

        task.abort();
        let _ = task.await;
        // Give the runtime a moment to drop the listener (and tolerate another
        // parallel test briefly reusing the freed ephemeral port).
        let mut closed = false;
        for _ in 0..20 {
            if tokio::net::TcpStream::connect(addr).await.is_err() {
                closed = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(closed, "listener must be closed");
    }

    #[test]
    fn mixed_pem_with_a_key_is_refused() {
        let mixed = format!("{PEM}-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n");
        assert!(dev::public_certs_only(&mixed).is_none());
    }
}
