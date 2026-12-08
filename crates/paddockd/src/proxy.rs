//! The local HTTP server. Routes each request to a site by `Host` header, then
//! serves it like a real web server: static files straight from disk, and PHP
//! via FastCGI to the site's php-fpm pool with `try_files`-style front-
//! controller fallback to `index.php` (so Laravel/WordPress pretty URLs work).

use std::convert::Infallible;
use std::error::Error as StdError;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::Result;
use bytes::Bytes;
use http_body_util::{combinators::BoxBody, BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{HeaderName, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode, Uri};
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use crate::errorpage::{Failure, Kind};
use crate::registry::{Registry, SiteRoute};

pub(crate) type ProxyBody = BoxBody<Bytes, Box<dyn StdError + Send + Sync>>;
/// Request bodies are boxed so capture/replay can substitute a buffered body.
pub(crate) type ReqBody = BoxBody<Bytes, hyper::Error>;

/// Request extension set only by the LAN device listener (`device.rs`): the real
/// remote peer. A request carrying it is never treated as loopback: PHP sees the
/// peer as REMOTE_ADDR, access logs name it, and the http->https redirect is
/// skipped (the leg is cleartext; the scheme is reported as it is).
#[derive(Clone, Copy)]
pub(crate) struct LanPeer(pub std::net::SocketAddr);

/// FastCGI `(REMOTE_ADDR, REMOTE_PORT)` for a request.
fn remote_addr_params(peer: Option<LanPeer>) -> (String, String) {
    match peer {
        Some(LanPeer(a)) => (a.ip().to_string(), a.port().to_string()),
        None => ("127.0.0.1".into(), "0".into()),
    }
}

/// Bind the HTTP server.
///
/// launchd first: when `paddock setup` has installed the LaunchDaemon, :80 arrives
/// as an already-bound descriptor and no privileged bind is attempted at all.
/// Otherwise fall back to binding ourselves — port 80 if we somehow may, else
/// 8080 (rootless, pre-setup).
pub async fn bind_preferred() -> Result<(TcpListener, u16)> {
    if let Some((listener, port)) = crate::launchd::activated_listener("http") {
        tracing::debug!(port, "adopted the http socket from launchd");
        return Ok((listener, port));
    }
    for port in [preferred_port(), 8080] {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        match TcpListener::bind(addr).await {
            Ok(l) => return Ok((l, port)),
            Err(e) => tracing::warn!(port, error = %e, "could not bind http port, trying next"),
        }
    }
    anyhow::bail!("could not bind the http server on port 80 or 8080")
}

fn preferred_port() -> u16 {
    paddock_core::env::var("PADDOCK_HTTP_PORT")
        .and_then(|s| s.parse().ok())
        .unwrap_or(80)
}

/// Serve HTTP forever. `server_port` is reported to PHP as `SERVER_PORT`.
pub async fn serve(
    listener: TcpListener,
    registry: Arc<Mutex<Registry>>,
    server_port: u16,
) -> Result<()> {
    accept_loop(listener, registry, server_port, false).await
}

/// Shared accept loop, used by both the HTTP and (wrapped) HTTPS servers.
pub async fn accept_loop(
    listener: TcpListener,
    registry: Arc<Mutex<Registry>>,
    server_port: u16,
    https: bool,
) -> Result<()> {
    loop {
        let (stream, _peer) = match listener.accept().await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(error = %e, "http accept failed");
                continue;
            }
        };
        let io = TokioIo::new(stream);
        let registry = registry.clone();
        tokio::spawn(async move {
            let service = service_fn(move |req| handle(req, registry.clone(), server_port, https));
            if let Err(e) = http1::Builder::new()
                .serve_connection(io, service)
                .with_upgrades()
                .await
            {
                tracing::debug!(error = %e, "http connection closed");
            }
        });
    }
}

pub(crate) async fn handle(
    req: Request<Incoming>,
    registry: Arc<Mutex<Registry>>,
    server_port: u16,
    https: bool,
) -> Result<Response<ProxyBody>, Infallible> {
    handle_boxed(req.map(|b| b.boxed()), registry, server_port, https).await
}

pub(crate) async fn handle_boxed(
    req: Request<ReqBody>,
    registry: Arc<Mutex<Registry>>,
    server_port: u16,
    https: bool,
) -> Result<Response<ProxyBody>, Infallible> {
    let host = req
        .headers()
        .get(hyper::header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(strip_port)
        .unwrap_or_default();
    let lan = req.extensions().get::<LanPeer>().copied();

    // Captured before `req` is consumed downstream, for the access log.
    let start = std::time::Instant::now();
    let method = req.method().to_string();
    let target = req
        .uri()
        .path_and_query()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| "/".into());

    // One lock: look up the site name, a reverse-proxy target, and a route.
    let upgrade = is_upgrade(req.headers());
    let (site_name, proxy, route, interim, proxy_secure, reverb, gate, shared, root) = {
        let mut reg = registry.lock().await;
        match reg.site_for_host(&host) {
            Some(name) if reg.is_paused(&name) => {
                return Ok(paused_page(&name));
            }
            Some(name) => {
                let gate = reg.share_gate(&name);
                // A shared site is reached through a tunnel whose edge already
                // terminates TLS and talks plain http to us; bouncing that to
                // `https://<site>.test` would send a visitor to a name that
                // only exists on this Mac.
                let shared = reg.is_shared(&name);
                let proxy = reg.proxy_target(&name);
                let mut route = reg.resolve_request(&name);
                if shared {
                    if let Some(r) = route.as_mut() {
                        r.secure = false;
                    }
                }
                let secure = !shared && proxy.is_some() && reg.proxy_secure(&name);
                // A secure site is redirected before its process is woken: a
                // cleartext hit shouldn't start a compile just to be bounced.
                let wants_https = secure || route.as_ref().map(|r| r.secure).unwrap_or(false);
                // Laravel Reverb's websocket (/app) and API (/apps) paths go to
                // its own server, ahead of the site's backend and interim page.
                let reverb = reg.reverb_route(&name, req.uri().path(), upgrade);
                let interim = if (wants_https && !https && lan.is_none()) || reverb.is_some() {
                    None
                } else {
                    reg.gate(&name)
                };
                let root = reg.site_root(&name);
                (
                    Some(name),
                    proxy,
                    route,
                    interim,
                    secure,
                    reverb,
                    gate,
                    shared,
                    root,
                )
            }
            None => (None, None, None, None, false, None, None, false, None),
        }
    };

    // Basic-auth gate for a shared site (`paddock share on --auth`). Decided
    // before anything is forwarded, from the `Authorization` header alone —
    // never from `X-Forwarded-For` / `CF-Connecting-IP`, which any client can
    // send. The credential is then removed so the app never sees it; capture
    // below therefore never records it either.
    let mut req = req;
    let denied = match gate {
        Some(auth) => {
            let header = req
                .headers()
                .get(hyper::header::AUTHORIZATION)
                .and_then(|h| h.to_str().ok())
                .map(str::to_string);
            let ok = tokio::task::spawn_blocking(move || {
                crate::shareauth::check(&auth, header.as_deref())
            })
            .await
            .unwrap_or(false);
            req.headers_mut().remove(hyper::header::AUTHORIZATION);
            (!ok).then(crate::shareauth::challenge)
        }
        None => None,
    };

    // A box's responses are untrusted: no debug bar, no error page.
    let boxed = site_name
        .as_deref()
        .is_some_and(|n| paddock_core::boxes::is_box(None, n));

    // Browser console capture (`paddock browser-logs on <site>`). Local requests
    // only; anything else falls through to the app as if it did not exist.
    let js_site = site_name.as_deref().filter(|site| {
        !boxed
            && !shared
            && lan.is_none()
            && !upgrade
            && crate::jscapture::direct(req.headers())
            && crate::jscapture::enabled(site)
    });
    if let Some(site) = js_site {
        if req.uri().path() == crate::jscapture::PATH {
            let (parts, body) = req.into_parts();
            return Ok(crate::jscapture::receive(site, &parts.method, &parts.headers, body).await);
        }
    }
    let js = js_site.is_some() && crate::debugbar::wants_request(req.method(), req.headers());

    // Debug bar (`paddock debugbar on <site>`): decided from the request, applied to the response.
    let bar = match site_name.as_deref() {
        Some(site)
            if !boxed
                && !shared
                && lan.is_none()
                && !upgrade
                && crate::debugbar::wants_request(req.method(), req.headers())
                && crate::debugbar::enabled(site) =>
        {
            Some(crate::debugbar::Ctx::new(site, &target))
        }
        _ => None,
    };

    // Error page: for a browser navigation on an unshared, loopback site (the page shows source
    // and local paths), unless the site or the daemon opted out.
    let errpage = match site_name.as_deref() {
        Some(site)
            if !boxed
                && !shared
                && lan.is_none()
                && !upgrade
                && crate::debugbar::wants_request(req.method(), req.headers())
                && crate::errorpage::enabled(site) =>
        {
            Some(Arc::new(crate::errorpage::Req::new(
                site,
                &method,
                if https { "https" } else { "http" },
                &host,
                &target,
                req.headers(),
                root,
            )))
        }
        _ => None,
    };

    // Request capture (`paddock requests on <site>`): off unless enabled per site.
    let capturing = site_name.as_deref().is_some_and(crate::requests::enabled);
    let (req, pre) = if capturing {
        let (r, p) = crate::requests::prepare(req, &host, https).await;
        (r, Some(p))
    } else {
        (req, None)
    };

    let response = if let Some(challenge) = denied {
        challenge
    } else if proxy_secure && !https && lan.is_none() {
        let pq = req
            .uri()
            .path_and_query()
            .map(|p| p.as_str())
            .unwrap_or("/");
        redirect_to(https_target(&host, server_port, pq))
    } else if let Some(port) = reverb {
        if wait_for_port(port, REVERB_START_WAIT).await {
            forward_proxy(req, &format!("http://127.0.0.1:{port}"), https).await
        } else {
            error_page(
                StatusCode::SERVICE_UNAVAILABLE,
                "Laravel Reverb is starting or failed to start — see `paddock reverb status` \
                 and `paddock reverb logs`.",
            )
        }
    } else if let Some(page) = interim {
        // The site's process is starting (or failed): say what it's doing.
        let (status, body) = crate::interim::render(&page);
        let mut resp = html(
            StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
            body.into_bytes(),
        );
        resp.headers_mut()
            .insert("cache-control", HeaderValue::from_static("no-store"));
        resp
    } else if site_name.is_none() && lan.is_none() && host == "sms.test" {
        // The SMS catcher, reachable as http://sms.test/ (a site named `sms`
        // takes precedence). Local peers only.
        forward_proxy(
            req,
            &format!("http://127.0.0.1:{}", paddock_core::sms::port()),
            false,
        )
        .await
    } else if let Some(target) = proxy {
        forward_proxy(req, &target, https).await
    } else {
        match route {
            Some(route) => serve_site(req, route, &host, server_port, https).await,
            None => fallback_index(&registry, &host).await,
        }
    };

    let response = match &bar {
        Some(ctx) => crate::debugbar::apply(response, ctx).await,
        None => response,
    };
    let response = crate::errorpage::apply(response, errpage).await;
    let response = if js {
        crate::jscapture::apply(response).await
    } else {
        response
    };

    if let (Some(pre), Some(site)) = (pre, site_name.as_deref()) {
        crate::requests::finish(site, pre, &response, start.elapsed());
    }

    let client = lan
        .map(|l| l.0.ip().to_string())
        .unwrap_or_else(|| "127.0.0.1".into());
    crate::access::record(
        &client,
        &method,
        &target,
        &host,
        site_name.as_deref(),
        response.status().as_u16(),
        start.elapsed().as_millis(),
    );
    Ok(response)
}

/// How long the first websocket hit waits for a lazily started Reverb to listen.
const REVERB_START_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

/// Poll until something accepts connections on loopback `port`, or `max` passes.
async fn wait_for_port(port: u16, max: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + max;
    loop {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// Explain a failed FastCGI exchange using what the pool last told us about
/// itself.
///
/// "php-fpm did not respond" is true and useless: the overwhelmingly common
/// cause is that every worker is busy and the connection sat in the listen
/// queue until it timed out, which is a capacity problem with an obvious fix,
/// not a crash. The numbers come from the supervision tick's cache rather than
/// a fresh scrape because a pool with no free worker cannot serve its own
/// status page either — asking now would time out too, and say nothing.
fn fpm_failure_detail(port: u16, err: &str) -> String {
    describe_fpm_failure(
        crate::fpm::cached_stats(port),
        crate::fpm::cached_max_children(),
        err,
    )
}

/// The wording, split from the cache lookup so it can be tested directly rather
/// than by arranging a saturated pool on a live machine.
fn describe_fpm_failure(
    stats: Option<paddock_core::ipc::FpmPoolStats>,
    max: u32,
    err: &str,
) -> String {
    let Some(stats) = stats else {
        return format!("php-fpm did not respond ({err})");
    };
    if stats.saturated(max) {
        return format!(
            "php-fpm has no free workers: {}/{} busy, {} request(s) queued. \
             The pool is at its limit — raise `fpm_max_children` in ~/.paddock/config.toml, \
             or find what is holding workers (`paddock fpm status`, and the pool's slow log).",
            stats.active, max, stats.listen_queue,
        );
    }
    if stats.max_children_reached > 0 {
        return format!(
            "php-fpm did not respond ({err}). This pool has hit its {max}-worker limit \
             {} time(s) since it started, so it may be saturating under load — `paddock fpm status`.",
            stats.max_children_reached,
        );
    }
    format!(
        "php-fpm did not respond ({err}). Pool: {} active / {} idle of {max} max — `paddock fpm status`.",
        stats.active, stats.idle,
    )
}

type HttpClient = Client<hyper_util::client::legacy::connect::HttpConnector, ReqBody>;
static CLIENT: OnceLock<HttpClient> = OnceLock::new();

fn http_client() -> &'static HttpClient {
    CLIENT.get_or_init(|| Client::builder(TokioExecutor::new()).build_http())
}

/// How long an upgraded (WebSocket) tunnel may carry no bytes in either
/// direction before it is closed. Reverb pings every 60s and Vite HMR every
/// 30s, so a healthy socket never gets near this; an abandoned one is reaped.
const UPGRADE_IDLE: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Whether a request asks for an HTTP/1.1 protocol switch (`Connection:
/// Upgrade` plus an `Upgrade:` header) — a WebSocket handshake in practice.
fn is_upgrade(headers: &hyper::HeaderMap) -> bool {
    headers.contains_key(hyper::header::UPGRADE)
        && headers
            .get_all(hyper::header::CONNECTION)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .any(|v| {
                v.split(',')
                    .any(|t| t.trim().eq_ignore_ascii_case("upgrade"))
            })
}

/// Reverse-proxy a request to another local service (`paddock proxy`). Keeps the
/// original Host header (like Valet) and adds X-Forwarded-* hints. An HTTP/1.1
/// Upgrade (WebSocket: Vite HMR, Reverb) is forwarded and, once the backend
/// answers 101, the two connections are spliced together.
async fn forward_proxy(req: Request<ReqBody>, target: &str, https: bool) -> Response<ProxyBody> {
    forward_proxy_idle(req, target, https, UPGRADE_IDLE).await
}

async fn forward_proxy_idle(
    mut req: Request<ReqBody>,
    target: &str,
    https: bool,
    idle: std::time::Duration,
) -> Response<ProxyBody> {
    let upgrading = is_upgrade(req.headers());
    // Must be taken before the request is consumed by the client.
    let client_side = upgrading.then(|| hyper::upgrade::on(&mut req));
    let (mut parts, body) = req.into_parts();
    let pq = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or("/");
    let uri: Uri = match format!("{}{pq}", target.trim_end_matches('/')).parse() {
        Ok(u) => u,
        Err(_) => return error_page(StatusCode::BAD_GATEWAY, "invalid proxy target"),
    };
    let scheme = if https { "https" } else { "http" };
    if let Some(host) = parts.headers.get(hyper::header::HOST).cloned() {
        parts.headers.insert("x-forwarded-host", host);
    }
    if let Ok(proto) = HeaderValue::from_str(scheme) {
        parts.headers.insert("x-forwarded-proto", proto);
    }
    parts.uri = uri;

    match http_client()
        .request(Request::from_parts(parts, body))
        .await
    {
        Ok(mut resp) => {
            if let (Some(client_side), StatusCode::SWITCHING_PROTOCOLS) =
                (client_side, resp.status())
            {
                let backend_side = hyper::upgrade::on(&mut resp);
                tokio::spawn(async move {
                    match tokio::try_join!(client_side, backend_side) {
                        Ok((client, backend)) => {
                            splice(TokioIo::new(client), TokioIo::new(backend), idle).await
                        }
                        Err(e) => tracing::debug!(error = %e, "websocket upgrade failed"),
                    }
                });
            }
            resp.map(|b| b.map_err(boxed).boxed())
        }
        Err(e) => fail_page(
            StatusCode::BAD_GATEWAY,
            Kind::Upstream,
            &format!("proxy target {target} is unreachable ({e})"),
        ),
    }
}

/// Copy bytes both ways until either side closes, or until neither direction
/// has moved a byte for `idle`.
async fn splice<A, B>(a: A, b: B, idle: std::time::Duration)
where
    A: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    B: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (ar, aw) = tokio::io::split(a);
    let (br, bw) = tokio::io::split(b);
    let epoch = std::time::Instant::now();
    let last = std::sync::atomic::AtomicU64::new(0);
    let _ = tokio::join!(
        pump(ar, bw, idle, epoch, &last),
        pump(br, aw, idle, epoch, &last)
    );
}

async fn pump<R, W>(
    mut r: R,
    mut w: W,
    idle: std::time::Duration,
    epoch: std::time::Instant,
    last: &std::sync::atomic::AtomicU64,
) where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    use std::sync::atomic::Ordering::Relaxed;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        match tokio::time::timeout(idle, r.read(&mut buf)).await {
            Ok(Ok(0)) | Ok(Err(_)) => break,
            Ok(Ok(n)) => {
                last.store(epoch.elapsed().as_millis() as u64, Relaxed);
                if w.write_all(&buf[..n]).await.is_err() {
                    break;
                }
            }
            // This direction was quiet; the tunnel is only idle if the other
            // one was too (a push-only socket is healthy).
            Err(_) => {
                let quiet = epoch.elapsed().as_millis() as u64 - last.load(Relaxed);
                if quiet >= idle.as_millis() as u64 {
                    break;
                }
            }
        }
    }
    let _ = w.shutdown().await;
}

/// Serve one request for a resolved site.
async fn serve_site(
    req: Request<ReqBody>,
    route: SiteRoute,
    host: &str,
    server_port: u16,
    https: bool,
) -> Response<ProxyBody> {
    let lan = req.extensions().get::<LanPeer>().copied();
    // A secure site reached over plain http redirects to its https origin, so a
    // typed URL or an old bookmark lands on the trusted-cert scheme instead of
    // silently serving cleartext. 307 keeps the method and body intact, and being
    // temporary it won't stick in the browser cache if the site is later un-secured.
    if route.secure && !https && lan.is_none() {
        let pq = req
            .uri()
            .path_and_query()
            .map(|p| p.as_str())
            .unwrap_or("/");
        return redirect_to(https_target(host, server_port, pq));
    }

    // Octane runtime: the site is served by its own HTTP server on a loopback
    // port — reverse-proxy to it rather than serving over FastCGI.
    if let Some(port) = route.upstream {
        return forward_proxy(req, &format!("http://127.0.0.1:{port}"), https).await;
    }

    let method = req.method().clone();
    let uri = req.uri().clone();
    let path = percent_decode(uri.path());
    let query = uri.query().unwrap_or("").to_string();
    let headers = req.headers().clone();

    // Subdirectory multisite: `/shop/wp-admin/x.php` is `/wp-admin/x.php` on disk.
    let on_disk = match route.wp {
        Some(paddock_core::wordpress::Multisite::Subdirectory) => {
            paddock_core::wordpress::strip_subsite_prefix(&route.docroot, &path)
        }
        _ => None,
    };
    let target = resolve_target(&route.docroot, on_disk.as_deref().unwrap_or(&path));
    let target = match target {
        // Logs, backups and dumps in a WordPress tree are never served.
        Target::Static(ref f)
            if route.wp.is_some() && paddock_core::wordpress::is_private_file(f) =>
        {
            Target::NotFound
        }
        t => t,
    };

    match target {
        Target::Static(file) => serve_static(&file, &headers),
        Target::NotFound => error_page(StatusCode::NOT_FOUND, "Not found."),
        Target::Php {
            script,
            script_name,
            path_info,
        } => {
            // Buffer the request body for FastCGI STDIN.
            let body = match req.into_body().collect().await {
                Ok(c) => c.to_bytes(),
                Err(_) => {
                    return error_page(StatusCode::BAD_REQUEST, "could not read request body")
                }
            };
            let mut params = build_params(
                &route,
                host,
                server_port,
                https,
                &method,
                &uri,
                &query,
                &script,
                &script_name,
                &path_info,
                &headers,
                body.len(),
            );
            let (raddr, rport) = remote_addr_params(lan);
            for (k, v) in params.iter_mut() {
                match k.as_str() {
                    "REMOTE_ADDR" => *v = raddr.clone(),
                    "REMOTE_PORT" => *v = rport.clone(),
                    _ => {}
                }
            }
            // Bound the whole exchange: a request whose PHP app hangs (e.g. an
            // unreachable DB) must not hold a worker — and the connection —
            // forever, which would starve the pool and wedge every other site.
            let fcgi = crate::fastcgi::request(route.fpm_addr, &params, &body);
            match tokio::time::timeout(std::time::Duration::from_secs(60), fcgi).await {
                Ok(Ok(resp)) => parse_cgi(&resp.stdout),
                Ok(Err(e)) => fail_page(
                    StatusCode::BAD_GATEWAY,
                    Kind::Fpm,
                    &fpm_failure_detail(route.fpm_addr.port(), &e.to_string()),
                ),
                Err(_) => fail_page(
                    StatusCode::GATEWAY_TIMEOUT,
                    Kind::Timeout,
                    "The app took too long to respond (over 60s) — check its database/services.",
                ),
            }
        }
    }
}

/// What to do with a request path within a document root.
#[derive(Debug)]
enum Target {
    Static(PathBuf),
    Php {
        script: PathBuf,
        script_name: String,
        path_info: String,
    },
    NotFound,
}

/// URL prefixes that only ever contain files on disk.
///
/// `/build` is Vite's output; `/storage` is the symlink into `storage/app/public`.
/// Nothing routes through PHP under either, so a miss there is a genuine 404.
///
/// This list is deliberately about *directories*, not extensions. A missing
/// `.js` is not automatically a 404 — Livewire and friends serve real assets from
/// PHP routes with no file behind them, and short-circuiting on extension would
/// return 404 for a file the app was about to generate.
const STATIC_ONLY_PREFIXES: &[&str] = &["/build/", "/storage/"];

/// Whether a miss at `url_path` should 404 rather than boot the front controller.
fn is_static_only(url_path: &str) -> bool {
    STATIC_ONLY_PREFIXES
        .iter()
        .any(|prefix| url_path.starts_with(prefix))
}

/// `try_files`-style resolution: real file → serve/execute it; a directory →
/// its index; otherwise fall through to the front controller `index.php`.
///
/// The fallback is not free: it boots the whole framework to render an error page
/// (81KB, with the debugbar, in a dev Laravel app) and occupies a php-fpm worker
/// for the duration. Under load that turns a page's worth of missing assets into a
/// worker shortage. Misses under a static-only prefix skip it.
fn resolve_target(docroot: &Path, url_path: &str) -> Target {
    let rel = sanitize(url_path);
    let candidate = docroot.join(&rel);

    // Only a real directory gets its own index. A trailing slash on a route
    // (`/projects/abc/`) must reach the front controller with SCRIPT_NAME
    // `/index.php`; claiming `/projects/abc/index.php` makes Symfony treat
    // `/projects/abc` as the base URL and route the request as `/`.
    if candidate.is_dir() {
        let dir = candidate.clone();
        let php = dir.join("index.php");
        if php.is_file() {
            return Target::Php {
                script: php,
                script_name: format!("{}index.php", ensure_trailing_slash(url_path)),
                path_info: String::new(),
            };
        }
        let html = dir.join("index.html");
        if html.is_file() {
            return Target::Static(html);
        }
    } else if candidate.is_file() {
        return if candidate.extension().and_then(|e| e.to_str()) == Some("php") {
            Target::Php {
                script: candidate,
                script_name: url_path.to_string(),
                path_info: String::new(),
            }
        } else {
            Target::Static(candidate)
        };
    }

    // A miss under a build-output directory is final — don't wake PHP to say so.
    if is_static_only(url_path) {
        return Target::NotFound;
    }

    // Front controller fallback.
    let front = docroot.join("index.php");
    if front.is_file() {
        Target::Php {
            script: front,
            script_name: "/index.php".to_string(),
            path_info: url_path.to_string(),
        }
    } else {
        Target::NotFound
    }
}

/// Assemble the FastCGI/CGI parameters for a PHP request.
#[allow(clippy::too_many_arguments)]
fn build_params(
    route: &SiteRoute,
    host: &str,
    server_port: u16,
    https: bool,
    method: &hyper::Method,
    uri: &hyper::Uri,
    query: &str,
    script: &Path,
    script_name: &str,
    path_info: &str,
    headers: &hyper::HeaderMap,
    content_length: usize,
) -> Vec<(String, String)> {
    let request_uri = uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/");
    let mut p: Vec<(String, String)> = vec![
        ("GATEWAY_INTERFACE".into(), "CGI/1.1".into()),
        ("SERVER_SOFTWARE".into(), "paddock".into()),
        ("SERVER_PROTOCOL".into(), "HTTP/1.1".into()),
        ("REQUEST_METHOD".into(), method.to_string()),
        ("REQUEST_URI".into(), request_uri.to_string()),
        ("QUERY_STRING".into(), query.to_string()),
        (
            "DOCUMENT_ROOT".into(),
            route.docroot.to_string_lossy().into_owned(),
        ),
        (
            "SCRIPT_FILENAME".into(),
            script.to_string_lossy().into_owned(),
        ),
        ("SCRIPT_NAME".into(), script_name.to_string()),
        ("DOCUMENT_URI".into(), script_name.to_string()),
        ("REMOTE_ADDR".into(), "127.0.0.1".into()),
        ("REMOTE_PORT".into(), "0".into()),
        ("SERVER_ADDR".into(), "127.0.0.1".into()),
        ("SERVER_NAME".into(), host.to_string()),
        ("SERVER_PORT".into(), server_port.to_string()),
        (
            "REQUEST_SCHEME".into(),
            if https { "https".into() } else { "http".into() },
        ),
    ];
    if https {
        p.push(("HTTPS".into(), "on".into()));
    }
    p.extend(route.flags.iter().cloned());
    if !path_info.is_empty() {
        p.push(("PATH_INFO".into(), path_info.to_string()));
    }
    if content_length > 0 {
        p.push(("CONTENT_LENGTH".into(), content_length.to_string()));
    }
    if let Some(ct) = headers
        .get(hyper::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    {
        p.push(("CONTENT_TYPE".into(), ct.to_string()));
    }
    // Forward request headers as HTTP_*.
    for (name, value) in headers {
        if let Ok(v) = value.to_str() {
            let key = format!("HTTP_{}", name.as_str().to_uppercase().replace('-', "_"));
            p.push((key, v.to_string()));
        }
    }
    p
}

/// Parse php-fpm's CGI output (headers + blank line + body) into a response.
fn parse_cgi(stdout: &[u8]) -> Response<ProxyBody> {
    let split = find_header_end(stdout);
    let (head, body) = match split {
        Some((end, body_start)) => (&stdout[..end], &stdout[body_start..]),
        None => return html(StatusCode::OK, stdout.to_vec()),
    };

    let head_str = String::from_utf8_lossy(head);
    let mut status = StatusCode::OK;
    let mut builder = Response::builder();

    for line in head_str.split("\r\n").flat_map(|l| l.split('\n')) {
        if line.is_empty() {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if key.eq_ignore_ascii_case("Status") {
            if let Some(code) = value
                .split_whitespace()
                .next()
                .and_then(|c| c.parse::<u16>().ok())
            {
                status = StatusCode::from_u16(code).unwrap_or(StatusCode::OK);
            }
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(key.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            builder = builder.header(name, val);
        }
    }

    builder
        .status(status)
        .body(
            Full::new(Bytes::copy_from_slice(body))
                .map_err(boxed)
                .boxed(),
        )
        .unwrap_or_else(|_| error_page(StatusCode::INTERNAL_SERVER_ERROR, "bad CGI response"))
}

/// How a `Range` request header applies to a file of `len` bytes.
#[derive(Debug, PartialEq, Eq)]
enum RangeOf {
    /// No (usable) range: send the whole file with 200.
    Whole,
    /// `start..=end`, both inside the file: 206.
    Part(u64, u64),
    /// Nothing of the file is in range: 416.
    Unsatisfiable,
}

/// Single-range `bytes=` parsing (`a-b`, `a-`, `-n`). Several ranges, or a unit
/// other than bytes, are ignored (the whole file is sent, which is always valid).
fn parse_range(header: Option<&str>, len: u64) -> RangeOf {
    let Some(spec) = header.and_then(|h| h.trim().strip_prefix("bytes=")) else {
        return RangeOf::Whole;
    };
    if spec.contains(',') {
        return RangeOf::Whole;
    }
    let Some((a, b)) = spec.trim().split_once('-') else {
        return RangeOf::Whole;
    };
    let (start, end) = match (a.trim(), b.trim()) {
        ("", "") => return RangeOf::Whole,
        ("", n) => match n.parse::<u64>() {
            Ok(0) | Err(_) => return RangeOf::Unsatisfiable,
            Ok(n) => (len.saturating_sub(n), len.saturating_sub(1)),
        },
        (s, "") => match s.parse::<u64>() {
            Ok(s) => (s, len.saturating_sub(1)),
            Err(_) => return RangeOf::Whole,
        },
        (s, e) => match (s.parse::<u64>(), e.parse::<u64>()) {
            (Ok(s), Ok(e)) if s <= e => (s, e.min(len.saturating_sub(1))),
            _ => return RangeOf::Whole,
        },
    };
    if len == 0 || start >= len {
        RangeOf::Unsatisfiable
    } else {
        RangeOf::Part(start, end)
    }
}

/// Serve a static file with a guessed content-type. The file is streamed (a
/// WordPress uploads folder holds videos), and a `Range` request gets just that
/// slice, so seeking in <video>/<audio> and resuming downloads work.
fn serve_static(file: &Path, req_headers: &hyper::HeaderMap) -> Response<ProxyBody> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let Ok(f) = std::fs::File::open(file) else {
        return error_page(StatusCode::NOT_FOUND, "Not found.");
    };
    let Ok(meta) = f.metadata() else {
        return error_page(StatusCode::NOT_FOUND, "Not found.");
    };
    if !meta.is_file() {
        return error_page(StatusCode::NOT_FOUND, "Not found.");
    }
    let len = meta.len();
    let range = parse_range(
        req_headers
            .get(hyper::header::RANGE)
            .and_then(|v| v.to_str().ok()),
        len,
    );
    let (status, start, count) = match range {
        RangeOf::Whole => (StatusCode::OK, 0, len),
        RangeOf::Part(s, e) => (StatusCode::PARTIAL_CONTENT, s, e - s + 1),
        RangeOf::Unsatisfiable => {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header("content-range", format!("bytes */{len}"))
                .header("content-length", 0)
                .body(Full::new(Bytes::new()).map_err(boxed).boxed())
                .unwrap();
        }
    };
    let mut b = Response::builder()
        .status(status)
        .header("content-type", content_type(file))
        .header("content-length", count)
        .header("accept-ranges", "bytes");
    if status == StatusCode::PARTIAL_CONTENT {
        b = b.header(
            "content-range",
            format!("bytes {start}-{}/{len}", start + count - 1),
        );
    }
    // Hand the open handle to a reader task; chunks flow through a small channel,
    // so a slow client holds back the read instead of the whole file in memory.
    let (tx, rx) = tokio::sync::mpsc::channel::<
        Result<hyper::body::Frame<Bytes>, Box<dyn StdError + Send + Sync>>,
    >(4);
    tokio::spawn(async move {
        let mut f = tokio::fs::File::from_std(f);
        if start > 0 && f.seek(std::io::SeekFrom::Start(start)).await.is_err() {
            return;
        }
        let mut left = count;
        let mut buf = vec![0u8; 64 * 1024];
        while left > 0 {
            let want = (buf.len() as u64).min(left) as usize;
            match f.read(&mut buf[..want]).await {
                Ok(0) => break,
                Ok(n) => {
                    left -= n as u64;
                    if tx
                        .send(Ok(hyper::body::Frame::data(Bytes::copy_from_slice(
                            &buf[..n],
                        ))))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(boxed(e))).await;
                    return;
                }
            }
        }
    });
    let body = http_body_util::StreamBody::new(tokio_stream::wrappers::ReceiverStream::new(rx));
    b.body(body.boxed()).unwrap()
}

async fn fallback_index(registry: &Arc<Mutex<Registry>>, host: &str) -> Response<ProxyBody> {
    let sites = registry.lock().await.site_infos();
    let mut list = String::new();
    for s in sites.iter().filter(|s| s.serving) {
        list.push_str(&format!(
            "<li><a href=\"{url}\">{host}</a> <small>({src})</small></li>",
            url = s.url,
            host = s.host,
            src = s.source
        ));
    }
    if list.is_empty() {
        list.push_str("<li><em>No sites are being served. Try <code>paddock link .</code> in a project.</em></li>");
    }
    let body = format!(
        "<!doctype html><meta charset=utf-8><title>paddock</title>\
         <style>body{{font:15px -apple-system,system-ui,sans-serif;max-width:40rem;margin:4rem auto;padding:0 1rem}}\
         h1{{font-size:1.2rem}} li{{margin:.3rem 0}} code{{background:#eee;padding:.1rem .3rem;border-radius:3px}}</style>\
         <h1>paddock — local sites</h1>\
         <p>No site is registered for <code>{host}</code>. Served sites:</p><ul>{list}</ul>"
    );
    html(StatusCode::NOT_FOUND, body.into_bytes())
}

// ---- helpers ----

fn strip_port(host: &str) -> String {
    host.split(':').next().unwrap_or(host).to_lowercase()
}

/// Percent-decode a URL path.
fn percent_decode(path: &str) -> String {
    percent_encoding::percent_decode_str(path)
        .decode_utf8_lossy()
        .into_owned()
}

/// Turn a URL path into a safe relative path (drops `.`/`..`/empty segments).
fn sanitize(url_path: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for seg in url_path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            continue;
        }
        out.push(seg);
    }
    out
}

fn ensure_trailing_slash(s: &str) -> String {
    if s.ends_with('/') {
        s.to_string()
    } else {
        format!("{s}/")
    }
}

/// Find the end of the CGI header block (`\r\n\r\n` or `\n\n`).
fn find_header_end(buf: &[u8]) -> Option<(usize, usize)> {
    for i in 0..buf.len() {
        if buf[i..].starts_with(b"\r\n\r\n") {
            return Some((i, i + 4));
        }
        if buf[i..].starts_with(b"\n\n") {
            return Some((i, i + 2));
        }
    }
    None
}

fn content_type(file: &Path) -> &'static str {
    match file
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase()
        .as_str()
    {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "txt" | "log" => "text/plain; charset=utf-8",
        "pdf" => "application/pdf",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "heic" => "image/heic",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "ogv" => "video/ogg",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "ogg" | "oga" => "audio/ogg",
        "wav" => "audio/wav",
        "otf" => "font/otf",
        "eot" => "application/vnd.ms-fontobject",
        "xml" => "application/xml",
        "csv" => "text/csv; charset=utf-8",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "webmanifest" => "application/manifest+json",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "wasm" => "application/wasm",
        "map" => "application/json",
        _ => "application/octet-stream",
    }
}

/// The https URL to redirect a cleartext request for a secure site to.
///
/// `path_and_query` is preserved verbatim (so `?SPX_UI_URI=…` and the like
/// survive). The port follows the http listener: on the privileged :80 (setup
/// done) https is :443 and omitted; on the :8080 fallback it's :8443.
fn https_target(host: &str, http_port: u16, path_and_query: &str) -> String {
    let authority = if http_port == 80 {
        host.to_string()
    } else {
        format!("{host}:8443")
    };
    format!("https://{authority}{path_and_query}")
}

/// A 307 redirect to `location`, method- and body-preserving.
fn redirect_to(location: String) -> Response<ProxyBody> {
    let mut resp = html(
        StatusCode::TEMPORARY_REDIRECT,
        format!(
            "<!doctype html><meta charset=utf-8><title>paddock</title>\
             <body style=\"font:15px system-ui;max-width:40rem;margin:4rem auto\">\
             <p>Redirecting to <a href=\"{location}\">{location}</a> …</p>"
        )
        .into_bytes(),
    );
    if let Ok(value) = HeaderValue::from_str(&location) {
        resp.headers_mut().insert(hyper::header::LOCATION, value);
    }
    resp
}

pub(crate) fn bad_gateway() -> Response<ProxyBody> {
    fail_page(
        StatusCode::BAD_GATEWAY,
        Kind::Upstream,
        "The response could not be read from the backend.",
    )
}

/// A proxy-generated failure page, tagged so [`crate::errorpage::apply`] can swap it for the richer one.
fn fail_page(status: StatusCode, kind: Kind, message: &str) -> Response<ProxyBody> {
    let mut r = error_page(status, message);
    r.extensions_mut().insert(Failure {
        kind,
        detail: message.to_string(),
    });
    r
}

fn error_page(status: StatusCode, message: &str) -> Response<ProxyBody> {
    html(
        status,
        format!(
            "<!doctype html><meta charset=utf-8><title>paddock</title>\
             <body style=\"font:15px system-ui;max-width:40rem;margin:4rem auto\">\
             <h1>{}</h1><p>{message}</p>",
            status.as_u16()
        )
        .into_bytes(),
    )
}

fn paused_page(site: &str) -> Response<ProxyBody> {
    // Site names are DNS labels, so there is nothing to escape.
    let body = format!(
        "<!doctype html><meta charset=utf-8><title>Paused</title>\
         <body style=\"font:16px system-ui;margin:20vh auto;max-width:32rem;text-align:center\">\
         <h1>{site} is paused</h1><p><code>paddock unpause {site}</code> brings it back.</p>"
    );
    html(StatusCode::SERVICE_UNAVAILABLE, body.into_bytes())
}

fn html(status: StatusCode, body: Vec<u8>) -> Response<ProxyBody> {
    Response::builder()
        .status(status)
        .header("content-type", "text/html; charset=utf-8")
        .body(Full::new(Bytes::from(body)).map_err(boxed).boxed())
        .unwrap()
}

fn boxed<E: Into<Box<dyn StdError + Send + Sync>>>(e: E) -> Box<dyn StdError + Send + Sync> {
    e.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(active: u32, idle: u32, total: u32, queue: u32) -> paddock_core::ipc::FpmPoolStats {
        paddock_core::ipc::FpmPoolStats {
            active,
            idle,
            total,
            listen_queue: queue,
            ..Default::default()
        }
    }

    #[test]
    fn a_lan_peer_is_never_reported_as_loopback() {
        let peer = LanPeer("192.168.1.77:51234".parse().unwrap());
        assert_eq!(
            remote_addr_params(Some(peer)),
            ("192.168.1.77".into(), "51234".into())
        );
        assert_eq!(remote_addr_params(None), ("127.0.0.1".into(), "0".into()));
    }

    #[test]
    fn a_saturated_pool_is_named_as_such_rather_than_blamed_on_php() {
        // The case that motivated all this: every worker busy, callers queued.
        // "did not respond" was true and useless; the fix has to say *why*.
        let msg = describe_fpm_failure(Some(stats(40, 0, 40, 12)), 40, "timed out");
        assert!(msg.contains("no free workers"), "{msg}");
        assert!(msg.contains("40/40"), "{msg}");
        assert!(msg.contains("12 request(s) queued"), "{msg}");
        assert!(
            msg.contains("fpm_max_children"),
            "should point at the actual remedy: {msg}"
        );
    }

    #[test]
    fn a_healthy_pool_still_reports_the_underlying_error() {
        // Not every 502 is saturation — a crash must not be mislabelled as load.
        let msg = describe_fpm_failure(Some(stats(1, 5, 6, 0)), 40, "connection refused");
        assert!(msg.contains("connection refused"), "{msg}");
        assert!(!msg.contains("no free workers"), "{msg}");
    }

    #[test]
    fn with_no_cached_stats_it_says_only_what_it_knows() {
        let msg = describe_fpm_failure(None, 40, "timed out");
        assert_eq!(msg, "php-fpm did not respond (timed out)");
    }

    #[test]
    fn a_pool_that_has_hit_its_ceiling_before_is_flagged_even_when_idle_now() {
        // Saturation is bursty: by the time a human looks, the queue has
        // drained. The historical counter is what survives the burst.
        let mut s = stats(2, 3, 5, 0);
        s.max_children_reached = 4;
        let msg = describe_fpm_failure(Some(s), 40, "timed out");
        assert!(msg.contains("hit its 40-worker limit"), "{msg}");
        assert!(msg.contains("4 time(s)"), "{msg}");
    }

    /// A throwaway docroot. No `tempfile` dep here, so build one by hand and
    /// name it uniquely — tests share a process and run in parallel.
    struct Docroot(PathBuf);

    impl Docroot {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("paddockd-proxy-{}-{}", std::process::id(), tag));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create docroot");
            Docroot(dir)
        }

        fn file(&self, rel: &str) -> &Self {
            let path = self.0.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).expect("create parent");
            std::fs::write(&path, b"x").expect("write file");
            self
        }

        fn dir(&self, rel: &str) -> &Self {
            std::fs::create_dir_all(self.0.join(rel)).expect("create dir");
            self
        }
    }

    impl Drop for Docroot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn is_php(t: &Target) -> bool {
        matches!(t, Target::Php { .. })
    }

    #[test]
    fn a_missing_build_asset_is_a_plain_404_not_a_php_boot() {
        let root = Docroot::new("build-miss");
        root.file("index.php").dir("build/assets");
        let target = resolve_target(&root.0, "/build/assets/app-abc123.js");
        assert!(
            matches!(target, Target::NotFound),
            "expected 404, got a PHP boot"
        );
    }

    #[test]
    fn a_missing_storage_file_is_a_plain_404() {
        let root = Docroot::new("storage-miss");
        root.file("index.php");
        assert!(matches!(
            resolve_target(&root.0, "/storage/nope.png"),
            Target::NotFound
        ));
    }

    /// The whole point of keying on directories: a missing `.js` elsewhere may be a
    /// PHP route (Livewire serves `/livewire/livewire.js` with no file on disk).
    #[test]
    fn a_missing_js_outside_those_dirs_still_reaches_the_front_controller() {
        let root = Docroot::new("livewire");
        root.file("index.php");
        assert!(is_php(&resolve_target(&root.0, "/livewire/livewire.js")));
    }

    #[test]
    fn a_build_asset_that_exists_is_served_from_disk() {
        let root = Docroot::new("build-hit");
        root.file("index.php").file("build/assets/app.js");
        match resolve_target(&root.0, "/build/assets/app.js") {
            Target::Static(path) => assert!(path.ends_with("build/assets/app.js")),
            other => panic!("expected a static file, got {other:?}"),
        }
    }

    #[test]
    fn ordinary_pretty_urls_still_reach_the_front_controller() {
        let root = Docroot::new("pretty");
        root.file("index.php");
        assert!(is_php(&resolve_target(&root.0, "/dashboard/settings")));
    }

    #[test]
    fn a_trailing_slash_route_reaches_the_front_controller_as_index_php() {
        let root = Docroot::new("trailing-slash");
        root.file("index.php");
        match resolve_target(&root.0, "/projects/abc/") {
            Target::Php {
                script_name,
                path_info,
                ..
            } => {
                assert_eq!(script_name, "/index.php");
                assert_eq!(path_info, "/projects/abc/");
            }
            other => panic!("expected the front controller, got {other:?}"),
        }
    }

    /// `/buildings` starts with "/build" but is not inside `/build/`.
    #[test]
    fn https_redirect_preserves_path_query_and_picks_the_right_port() {
        // Setup done: http on 80 → https on 443 (no port).
        assert_eq!(https_target("dplyi.test", 80, "/"), "https://dplyi.test/");
        assert_eq!(
            https_target("dplyi.test", 80, "/dashboard?tab=x&y=1"),
            "https://dplyi.test/dashboard?tab=x&y=1"
        );
        // Fallback: http on 8080 → https on 8443.
        assert_eq!(
            https_target("dplyi.test", 8080, "/"),
            "https://dplyi.test:8443/"
        );
    }

    #[test]
    fn a_prefix_that_merely_starts_with_build_is_not_static_only() {
        assert!(!is_static_only("/buildings/list"));
        assert!(!is_static_only("/build"));
        assert!(is_static_only("/build/app.js"));
        assert!(is_static_only("/storage/a/b.png"));
    }

    #[test]
    fn a_traversal_out_of_build_cannot_smuggle_a_php_boot() {
        // sanitize() drops `..`, so this resolves inside the docroot; either way it
        // must not escape, and the static-only prefix still applies.
        let root = Docroot::new("traversal");
        root.file("index.php");
        assert!(matches!(
            resolve_target(&root.0, "/build/../secret.php"),
            Target::NotFound
        ));
    }

    // ---- HTTP/1.1 Upgrade (WebSocket-ish) proxying ----

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A backend that completes any Upgrade with a 101 and then echoes bytes.
    /// Non-upgrade requests get a plain 200. Reports the request head it saw.
    async fn echo_backend() -> (u16, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = l.accept().await else {
                    return;
                };
                let tx = tx.clone();
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut b = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        if s.read(&mut b).await.unwrap_or(0) == 0 {
                            return;
                        }
                        head.push(b[0]);
                    }
                    let head = String::from_utf8_lossy(&head).to_lowercase();
                    let upgrade = head.contains("upgrade: websocket");
                    let _ = tx.send(head);
                    if !upgrade {
                        let _ = s
                            .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok")
                            .await;
                        return;
                    }
                    let _ = s
                        .write_all(b"HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: Upgrade\r\n\r\n")
                        .await;
                    let mut buf = [0u8; 1024];
                    while let Ok(n) = s.read(&mut buf).await {
                        if n == 0 || s.write_all(&buf[..n]).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (port, rx)
    }

    /// A hyper server in front of the backend, using `forward_proxy_idle`.
    async fn proxy_front(backend: u16, idle: std::time::Duration) -> u16 {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((s, _)) = l.accept().await else { return };
                tokio::spawn(async move {
                    let svc = service_fn(move |req: Request<Incoming>| async move {
                        Ok::<_, Infallible>(
                            forward_proxy_idle(
                                req.map(|b| b.boxed()),
                                &format!("http://127.0.0.1:{backend}"),
                                true,
                                idle,
                            )
                            .await,
                        )
                    });
                    let _ = http1::Builder::new()
                        .serve_connection(TokioIo::new(s), svc)
                        .with_upgrades()
                        .await;
                });
            }
        });
        port
    }

    async fn read_head(s: &mut tokio::net::TcpStream) -> String {
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            assert_eq!(s.read(&mut b).await.unwrap(), 1, "eof in head");
            head.push(b[0]);
        }
        String::from_utf8(head).unwrap()
    }

    #[test]
    fn upgrade_tunnels_idle_out_after_fifteen_minutes() {
        // The production constant: Reverb pings every 60s, Vite HMR every 30s,
        // so a tunnel quiet for 15 minutes is dead. (`an_idle_tunnel_is_closed`
        // covers the mechanism with a short override.)
        assert_eq!(UPGRADE_IDLE, std::time::Duration::from_secs(15 * 60));
    }

    #[test]
    fn upgrade_detection_needs_both_headers_and_tolerates_token_lists() {
        let mut h = hyper::HeaderMap::new();
        assert!(!is_upgrade(&h));
        h.insert(
            "connection",
            HeaderValue::from_static("keep-alive, Upgrade"),
        );
        assert!(!is_upgrade(&h), "no Upgrade header");
        h.insert("upgrade", HeaderValue::from_static("websocket"));
        assert!(is_upgrade(&h));
    }

    #[tokio::test]
    async fn a_websocket_upgrade_is_forwarded_and_bytes_flow_both_ways() {
        let (backend, mut seen) = echo_backend().await;
        let front = proxy_front(backend, UPGRADE_IDLE).await;
        let mut c = tokio::net::TcpStream::connect(("127.0.0.1", front))
            .await
            .unwrap();
        c.write_all(
            b"GET /app/key?protocol=7 HTTP/1.1\r\nHost: x.test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: abc\r\nSec-WebSocket-Version: 13\r\n\r\n",
        )
        .await
        .unwrap();
        let head = read_head(&mut c).await;
        assert!(head.starts_with("HTTP/1.1 101"), "{head}");
        c.write_all(b"hello").await.unwrap();
        let mut buf = [0u8; 5];
        c.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"hello");
        c.write_all(b"again").await.unwrap();
        c.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"again");

        let head = seen.recv().await.unwrap();
        assert!(head.contains("get /app/key?protocol=7"), "{head}");
        assert!(head.contains("upgrade: websocket"), "{head}");
        assert!(head.contains("sec-websocket-key: abc"), "{head}");
        assert!(head.contains("x-forwarded-proto: https"), "{head}");
    }

    #[tokio::test]
    async fn plain_requests_still_proxy_normally() {
        let (backend, _seen) = echo_backend().await;
        let front = proxy_front(backend, UPGRADE_IDLE).await;
        let mut c = tokio::net::TcpStream::connect(("127.0.0.1", front))
            .await
            .unwrap();
        c.write_all(b"GET / HTTP/1.1\r\nHost: x.test\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut out = String::new();
        c.read_to_string(&mut out).await.unwrap();
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
        assert!(out.ends_with("ok"), "{out}");
    }

    #[tokio::test]
    async fn an_idle_tunnel_is_closed() {
        let (backend, _seen) = echo_backend().await;
        let front = proxy_front(backend, std::time::Duration::from_millis(200)).await;
        let mut c = tokio::net::TcpStream::connect(("127.0.0.1", front))
            .await
            .unwrap();
        c.write_all(b"GET /app HTTP/1.1\r\nHost: x.test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n")
            .await
            .unwrap();
        assert!(read_head(&mut c).await.starts_with("HTTP/1.1 101"));
        // Say nothing; the proxy must hang up on its own.
        let mut b = [0u8; 1];
        let n = tokio::time::timeout(std::time::Duration::from_secs(5), c.read(&mut b))
            .await
            .expect("tunnel should have been closed by the idle timeout");
        assert_eq!(n.unwrap_or(0), 0);
    }

    #[test]
    fn range_headers_parse_like_a_web_server() {
        use RangeOf::*;
        assert_eq!(parse_range(None, 100), Whole);
        assert_eq!(parse_range(Some("bytes=0-9"), 100), Part(0, 9));
        assert_eq!(parse_range(Some("bytes=90-"), 100), Part(90, 99));
        assert_eq!(parse_range(Some("bytes=-10"), 100), Part(90, 99));
        assert_eq!(
            parse_range(Some("bytes=50-500"), 100),
            Part(50, 99),
            "end is clamped"
        );
        assert_eq!(parse_range(Some("bytes=100-"), 100), Unsatisfiable);
        assert_eq!(
            parse_range(Some("bytes=0-1,5-6"), 100),
            Whole,
            "multi-range is ignored"
        );
        assert_eq!(parse_range(Some("items=0-1"), 100), Whole);
        assert_eq!(parse_range(Some("bytes=9-3"), 100), Whole);
        assert_eq!(parse_range(Some("bytes=0-0"), 0), Unsatisfiable);
    }

    #[test]
    fn wordpress_private_files_are_not_served_and_subsite_prefixes_resolve() {
        let root = Docroot::new("wp-private");
        root.file("index.php")
            .file("wp-content/debug.log")
            .file("wp-admin/x.php");
        // resolve_target alone serves the log (other sites may want that); the guard lives in serve_site.
        assert!(matches!(
            resolve_target(&root.0, "/wp-content/debug.log"),
            Target::Static(_)
        ));
        assert!(paddock_core::wordpress::is_private_file(Path::new(
            "/s/wp-content/debug.log"
        )));
        let p =
            paddock_core::wordpress::strip_subsite_prefix(&root.0, "/shop/wp-admin/x.php").unwrap();
        assert!(matches!(resolve_target(&root.0, &p), Target::Php { .. }));
    }
}
