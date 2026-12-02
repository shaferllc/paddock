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
const WARNING: &str = "Anyone on this Wi-Fi/LAN can fetch the Paddock CA certificate (and browse any site you \
     opt in below) while this is on. It turns itself off after 15 minutes. Don't use it on a network you don't trust.";

struct Running {
    ip: Ipv4Addr,
    port: u16,
    expires: Instant,
    gen: u64,
    landing: AbortHandle,
    /// site -> (port, abort)
    sites: BTreeMap<String, (u16, AbortHandle)>,
}

impl Running {
    fn stop(self) {
        self.landing.abort();
        for (_, (_, h)) in self.sites {
            h.abort();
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
    q.push_back(format!("{} {line}", chrono::Local::now().format("%H:%M:%S")));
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

/// The public CA certificate PEM, or why it can't be served.
fn public_ca() -> Result<String, String> {
    let path = ca_pem_path().map_err(|e| e.to_string())?;
    let raw = std::fs::read_to_string(&path).map_err(|_| {
        "the local CA doesn't exist yet; it is created when the daemon first serves HTTPS \
         (run `paddock secure <site>` once)"
            .to_string()
    })?;
    dev::public_certs_only(&raw)
        .ok_or_else(|| format!("{} is not a plain certificate PEM", path.display()))
}

pub async fn dispatch(state: &DaemonState, action: &str, site: Option<String>) -> Ipc {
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
        "on" => match enable(state, site).await {
            Ok(()) => status(state, None).await,
            Err(e) => err(e),
        },
        "url" => {
            let Some(site) = site else {
                return err("a site name is required");
            };
            let g = run().lock().await;
            match g.as_ref().and_then(|r| r.sites.get(&site).map(|s| (r.ip, s.0))) {
                Some((ip, p)) => Ipc::Message {
                    text: json!({"site": site, "url": format!("http://{ip}:{p}/")}).to_string(),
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
            "sites": r.sites.iter().map(|(n,(p,_))| json!({"site": n, "url": format!("http://{}:{}/", r.ip, p)})).collect::<Vec<_>>(),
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

async fn enable(state: &DaemonState, site: Option<String>) -> Result<(), String> {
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
        log_access(format!("device helper on at http://{ip}:{p}/ (auto-off in 15 min)"));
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
            let task = tokio::spawn(site_loop(
                l,
                state.clone(),
                name.clone(),
                info.host.clone(),
                info.secure,
            ));
            log_access(format!(
                "LAN proxy for `{name}` on http://{ip}:{p}/ (whole site exposed to the LAN)"
            ));
            r.sites.insert(name, (p, task.abort_handle()));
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
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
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

async fn landing(req: Request<Incoming>, peer: SocketAddr, ip: Ipv4Addr, port: u16) -> Response<Body> {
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
        return reply(StatusCode::METHOD_NOT_ALLOWED, "text/plain", "method not allowed");
    }
    let pem = match public_ca() {
        Ok(p) => p,
        Err(e) => return reply(StatusCode::SERVICE_UNAVAILABLE, "text/plain", e),
    };
    match path {
        "/" => {
            let sites = {
                let g = run().lock().await;
                g.as_ref()
                    .map(|r| {
                        r.sites
                            .iter()
                            .map(|(n, (p, _))| (n.clone(), format!("http://{ip}:{p}/")))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            reply(
                StatusCode::OK,
                "text/html; charset=utf-8",
                landing_html(ip, port, &sites),
            )
        }
        "/ca.pem" => reply(StatusCode::OK, "application/x-pem-file", pem),
        "/ca.crt" => {
            use base64::Engine;
            let der = dev::cert_base64(&pem)
                .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok());
            match der {
                Some(d) => reply(StatusCode::OK, "application/x-x509-ca-cert", d),
                None => reply(StatusCode::INTERNAL_SERVER_ERROR, "text/plain", "bad certificate"),
            }
        }
        "/paddock-ca.mobileconfig" => match dev::mobileconfig(&pem) {
            Some(m) => reply(StatusCode::OK, "application/x-apple-aspen-config", m),
            None => reply(StatusCode::INTERNAL_SERVER_ERROR, "text/plain", "bad certificate"),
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
pub fn landing_html(ip: Ipv4Addr, port: u16, sites: &Vec<(String, String)>) -> String {
    let site_items = if sites.is_empty() {
        "<p>No sites are exposed. Run <code>paddock device on &lt;site&gt;</code> on the Mac to \
         get a phone-reachable URL for one site.</p>"
            .to_string()
    } else {
        let li: String = sites
            .iter()
            .map(|(n, u)| format!("<li><b>{}</b>: <a href=\"{u}\">{u}</a></li>", esc(n)))
            .collect();
        format!("<ul>{li}</ul>")
    };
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
{site_items}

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
        dashed = ip.to_string().replace('.', "-"),
    )
}

async fn site_loop(
    listener: TcpListener,
    state: DaemonState,
    site: String,
    host: String,
    secure: bool,
) {
    let sem = Arc::new(Semaphore::new(MAX_CONNS));
    let mut conns = JoinSet::new();
    loop {
        let Ok((stream, peer)) = listener.accept().await else {
            continue;
        };
        let Ok(permit) = sem.clone().try_acquire_owned() else {
            continue;
        };
        let (state, site, host) = (state.clone(), site.clone(), host.clone());
        conns.spawn(async move {
            let svc = service_fn(move |mut req: Request<Incoming>| {
                let (state, site, host) = (state.clone(), site.clone(), host.clone());
                async move {
                    // The phone's Host is an IP:port; route it to this one site.
                    if let Ok(v) = HeaderValue::from_str(&host) {
                        req.headers_mut().insert(hyper::header::HOST, v);
                    }
                    log_access(format!(
                        "{} {} {} (site `{site}`)",
                        peer.ip(),
                        req.method(),
                        req.uri().path()
                    ));
                    crate::proxy::handle(req, state.registry.clone(), state.http_port, secure)
                        .await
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn landing_page_has_warning_downloads_and_site_urls() {
        let ip: Ipv4Addr = "192.168.1.20".parse().unwrap();
        let html = landing_html(ip, 8765, &vec![("blog".into(), "http://192.168.1.20:8766/".into())]);
        assert!(html.contains("Anyone on this Wi-Fi/LAN can fetch"));
        assert!(html.contains("/paddock-ca.mobileconfig"));
        assert!(html.contains("/ca.crt"));
        assert!(html.contains("192-168-1-20.sslip.io"));
        assert!(html.contains("http://192.168.1.20:8766/"));
        let empty = landing_html(ip, 8765, &vec![]);
        assert!(empty.contains("No sites are exposed"));
    }

    #[test]
    fn site_names_are_escaped() {
        let ip: Ipv4Addr = "10.0.0.2".parse().unwrap();
        let html = landing_html(ip, 8765, &vec![("<script>".into(), "http://x/".into())]);
        assert!(!html.contains("<b><script>"));
        assert!(html.contains("&lt;script&gt;"));
    }
}
