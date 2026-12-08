//! The `dumps` receiver — the app-side of a LaraDumps-style debugger.
//!
//! A dedicated HTTP listener (default :9912) that the `shaferllc/dumps` PHP
//! package POSTs JSON payloads to when a site calls `dumps($x)`. Payloads land
//! in a bounded ring buffer and are broadcast to any connected viewer.
//!
//! Endpoints:
//! - `POST /`             ingest one dump payload (JSON)
//! - `GET  /dumps/stream` backfill the ring, then live-tail as NDJSON
//! - `POST /dumps/clear`  empty the ring
//!
//! Because `paddockd` launches the php-fpm pools, it injects `DUMPS_HOST/PORT/
//! ENABLED` into their environment (see [`crate::fpm`]) so `dumps()` works with
//! zero config in any served `.test` site — and is a silent no-op everywhere
//! else (production, CI).

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use bytes::Bytes;
use http_body_util::{combinators::BoxBody, BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, oneshot};
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;

pub(crate) type DumpsBody = BoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>;

const RING_CAP: usize = 1000;
pub const DEFAULT_PORT: u16 = 9912;

/// Receiver port; php-fpm is told the same via env injection.
pub fn port() -> u16 {
    paddock_core::env::var("PADDOCK_DUMPS_PORT")
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_PORT)
}

/// Shared buffer + broadcast for received dumps.
pub struct Dumps {
    ring: Mutex<VecDeque<Value>>,
    tx: broadcast::Sender<Value>,
    next_id: AtomicU64,
    /// Paused breakpoints awaiting Continue/Stop, keyed by token.
    pending: Mutex<HashMap<String, oneshot::Sender<String>>>,
    /// Turns the stream into alerts (see [`crate::notify`]).
    detector: Mutex<crate::notify::Detector>,
    /// Route and query rollups (see [`crate::perf`]).
    pub(crate) perf: Mutex<crate::perf::Perf>,
}

impl Dumps {
    pub fn new() -> Arc<Self> {
        let (tx, _) = broadcast::channel(512);
        // Thresholds are read once at start; edit `[detector]` then restart the daemon.
        let th = paddock_core::paths::local_config(None)
            .ok()
            .and_then(|p| paddock_core::config::LocalConfig::load(&p).ok())
            .map(|c| c.detector.thresholds())
            .unwrap_or_default();
        Arc::new(Dumps {
            ring: Mutex::new(VecDeque::with_capacity(RING_CAP)),
            tx,
            next_id: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            detector: Mutex::new(crate::notify::Detector::new(th)),
            perf: Mutex::new(Default::default()),
        })
    }

    /// Register a paused breakpoint; the returned receiver resolves when the
    /// app resumes it (or the caller times out).
    fn register_pause(&self, token: String) -> oneshot::Receiver<String> {
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(token, tx);
        rx
    }

    /// Resume a paused breakpoint with an action ("continue"/"stop").
    fn resume(&self, token: &str, action: String) {
        if let Some(tx) = self.pending.lock().unwrap().remove(token) {
            let _ = tx.send(action);
        }
    }

    fn drop_pause(&self, token: &str) {
        self.pending.lock().unwrap().remove(token);
    }

    /// Stamp a payload with a monotonic id + receive time, buffer it (evicting
    /// the oldest past the cap), and broadcast it to live viewers.
    /// A daemon-raised alert (the ingest path refuses clients' `type:"alert"`).
    pub(crate) fn push_alert(&self, alert: Value) {
        let _ = self.push(alert);
    }

    /// A payload from the token-gated remote listener (already tagged by it).
    pub(crate) fn push_remote(&self, payload: Value) {
        self.push(payload);
    }

    fn push(&self, mut payload: Value) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if let Value::Object(map) = &mut payload {
            map.insert("id".into(), Value::from(id));
            map.insert("received_at".into(), Value::from(now));
            stamp_env(map, None);
            crate::dumpview::enrich(map, now);
            // The Query inspector groups duplicates by the same shape the N+1 detector uses.
            if map.get("type").and_then(Value::as_str) == Some("query") {
                let sql = ["sql", "raw_sql"]
                    .iter()
                    .find_map(|k| map.get(*k)?.as_str())
                    .unwrap_or("");
                let shape = paddock_core::querydetect::shape(sql);
                map.insert("shape".into(), Value::from(shape));
            }
        }
        {
            let mut ring = self.ring.lock().unwrap();
            if ring.len() >= RING_CAP {
                ring.pop_front();
            }
            ring.push_back(payload.clone());
        }
        let _ = self.tx.send(payload.clone()); // ignore "no receivers"

        // Alerts are stored and broadcast like any payload; they never re-enter
        // the detector (it ignores `type:"alert"`).
        self.perf.lock().unwrap().observe(&payload);
        crate::pulse::observe(&payload);
        let alerts = self
            .detector
            .lock()
            .unwrap()
            .observe(&payload, std::time::Instant::now());
        for alert in alerts {
            self.push(alert);
        }
        id
    }

    /// Read the ring in place (no copy), for per-request lookups on the proxy path.
    pub(crate) fn scan<R>(&self, f: impl FnOnce(&VecDeque<Value>) -> R) -> R {
        f(&self.ring.lock().unwrap())
    }

    pub(crate) fn snapshot(&self) -> Vec<Value> {
        self.ring.lock().unwrap().iter().cloned().collect()
    }

    fn clear(&self) {
        self.ring.lock().unwrap().clear();
    }
}

static GLOBAL: std::sync::OnceLock<Arc<Dumps>> = std::sync::OnceLock::new();

/// The daemon's one ring, for code that has no handle to it (the proxy's debug bar, the
/// Sentry ingest's alerts). Set once at startup; `None` in unit tests.
pub(crate) fn set_global(d: &Arc<Dumps>) {
    let _ = GLOBAL.set(d.clone());
}

pub(crate) fn global() -> Option<&'static Arc<Dumps>> {
    GLOBAL.get()
}

/// Give a payload a normalised `environment` (default `local`). A claim already in the
/// payload wins over `fallback` (the `X-Paddock-Env` header); `release` and `host` are
/// kept only when they are short strings.
pub(crate) fn stamp_env(map: &mut serde_json::Map<String, Value>, fallback: Option<&str>) {
    let claimed = map
        .get("environment")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or(fallback)
        .unwrap_or("");
    map.insert(
        "environment".into(),
        Value::from(paddock_core::ingest::normalize_env(claimed)),
    );
    for k in ["release", "host"] {
        if map
            .get(k)
            .is_some_and(|v| v.as_str().is_none_or(|s| s.len() > 128))
        {
            map.remove(k);
        }
    }
}

/// Fill `environment` from the header only when the payload did not say.
fn stamp_env_default(map: &mut serde_json::Map<String, Value>, header: &str) {
    if map
        .get("environment")
        .and_then(Value::as_str)
        .is_none_or(|s| s.trim().is_empty())
    {
        map.insert("environment".into(), Value::from(header));
    }
}

/// Serve the receiver forever.
pub async fn serve(dumps: Arc<Dumps>) -> Result<()> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port()));
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding dumps on {addr}"))?;
    tracing::info!(port = port(), "dumps receiver listening");

    loop {
        let (stream, _peer) = match listener.accept().await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(error = %e, "dumps accept failed");
                continue;
            }
        };
        let io = TokioIo::new(stream);
        let dumps = dumps.clone();
        tokio::spawn(async move {
            let service = service_fn(move |req| handle(req, dumps.clone()));
            // Keep-alive so a viewer's long stream connection stays open.
            let _ = http1::Builder::new().serve_connection(io, service).await;
        });
    }
}

/// Pages (and their JSON/stream feeds) served to the user's own browser.
fn is_viewer_path(path: &str, method: &Method) -> bool {
    crate::tinker::handles(path)
        || crate::webhooks::handles(path)
        || crate::mocks::handles(path)
        || crate::redis::handles(path)
        || crate::dbbrowse::handles(path)
        || crate::storage::handles(path)
        || crate::exceptions::handles(path)
        || crate::logs::handles(path)
        || crate::requests::handles(path)
        || crate::queues::handles(path)
        || crate::dumpview::handles(path)
        || crate::mailview::handles(path)
        || crate::frontend::handles(path)
        || crate::loadtest::handles(path)
        || crate::outbound::handles(path)
        || crate::timeline::handles(path)
        || crate::cron::viewer(path)
        || crate::pulse::handles(path)
        || crate::lighthouse::handles(path)
        || crate::procs::handles(path)
        || crate::flags::handles(path)
        || crate::snapshots::handles(path)
        || crate::traces::handles(path)
        || crate::debugger::handles(path)
        || crate::apiclient::handles(path)
        || (method == Method::GET
            && matches!(
                path,
                "/" | "/queries"
                    | "/dashboard"
                    | "/exceptions"
                    | "/exceptions.json"
                    | "/performance"
                    | "/performance.json"
                    | "/mocks"
                    | "/mocks.json"
                    | "/dumps/stream"
            ))
}

async fn handle(
    req: Request<Incoming>,
    dumps: Arc<Dumps>,
) -> Result<Response<DumpsBody>, std::convert::Infallible> {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();

    // The management API has its own, stricter gate (token on every route).
    if crate::manage::handles(&path) {
        return Ok(crate::manage::handle(req).await);
    }

    // A web page must never reach this listener (DNS rebinding or a cross-origin
    // fetch would let it read captured dumps or inject fake ones).
    let header = |n: &str| req.headers().get(n).and_then(|v| v.to_str().ok());
    let ingest_path = method == Method::POST && (path == "/" || path == "/dumps");
    // Our own viewer pages fetch from the page itself, so those requests carry
    // `Sec-Fetch-Site: same-origin` (and POSTs an `Origin`). Let exactly that
    // through for viewer paths — the Host check above still refuses rebound
    // hostnames, `cross-site`/`same-site` pages stay refused, and each handler
    // checks Host + Origin (and a token for anything that acts) itself.
    let viewer = is_viewer_path(&path, &method);
    // A top-level page load (a link clicked in another app, the Paddock app's
    // webview) may be `cross-site`; the other site can't read what it navigates
    // to, and `frame-ancestors 'none'` stops embedding, so it is safe to allow.
    let navigation = viewer
        && method == Method::GET
        && header("sec-fetch-mode") == Some("navigate")
        && header("sec-fetch-dest") == Some("document");
    let fetch_site =
        header("sec-fetch-site").filter(|v| !(navigation || viewer && *v == "same-origin"));
    if let Some(why) = guard(
        header("host"),
        header("origin").is_some() && !viewer,
        fetch_site,
        &method,
        ingest_path,
    ) {
        return Ok(text(StatusCode::FORBIDDEN, why));
    }

    if crate::tinker::handles(&path) {
        return Ok(crate::tinker::handle(req).await);
    }

    if crate::webhooks::handles(&path) {
        return Ok(crate::webhooks::handle(req).await);
    }
    if crate::mocks::handles(&path) {
        return Ok(crate::mocks::handle(req).await);
    }
    if crate::storage::handles(&path) {
        return Ok(crate::storage::handle(req).await);
    }
    if crate::dbbrowse::handles(&path) {
        return Ok(crate::dbbrowse::handle(req).await);
    }
    if crate::redis::handles(&path) {
        return Ok(crate::redis::handle(req).await);
    }
    if crate::exceptions::handles(&path) {
        return Ok(crate::exceptions::handle(req).await);
    }
    if crate::logs::handles(&path) {
        return Ok(crate::logs::handle(req).await);
    }
    if crate::flags::handles(&path) {
        return Ok(crate::flags::handle(req).await);
    }
    if crate::requests::handles(&path) {
        return Ok(crate::requests::handle(req).await);
    }
    if crate::queues::handles(&path) {
        return Ok(crate::queues::handle(req).await);
    }
    if crate::dumpview::handles(&path) {
        return Ok(crate::dumpview::handle(req).await);
    }
    if crate::mailview::handles(&path) {
        return Ok(crate::mailview::handle(req).await);
    }
    if crate::frontend::handles(&path) {
        return Ok(crate::frontend::handle(req).await);
    }
    if crate::loadtest::handles(&path) {
        return Ok(crate::loadtest::handle(req).await);
    }
    if crate::outbound::handles(&path) {
        return Ok(crate::outbound::handle(req).await);
    }
    if crate::timeline::handles(&path) {
        return Ok(crate::timeline::handle(req, &dumps).await);
    }
    if crate::cron::handles(&path) {
        return Ok(crate::cron::handle(req).await);
    }
    if crate::pulse::handles(&path) {
        return Ok(crate::pulse::handle(req).await);
    }
    if crate::lighthouse::handles(&path) {
        return Ok(crate::lighthouse::handle(req).await);
    }
    if crate::procs::handles(&path) {
        return Ok(crate::procs::handle(req).await);
    }
    if crate::snapshots::handles(&path) {
        return Ok(crate::snapshots::handle(req).await);
    }
    if crate::traces::handles(&path) {
        return Ok(crate::traces::handle(req).await);
    }
    if crate::debugger::handles(&path) {
        return Ok(crate::debugger::handle(req).await);
    }
    if crate::apiclient::handles(&path) {
        return Ok(crate::apiclient::handle(req).await);
    }

    // Pause/resume carry a token in the path.
    if method == Method::GET {
        if let Some(token) = path.strip_prefix("/dumps/pause/") {
            return Ok(pause(token.to_string(), dumps).await);
        }
    }
    if method == Method::POST {
        if let Some(token) = path.strip_prefix("/dumps/resume/") {
            let action = if query.contains("action=stop") {
                "stop"
            } else {
                "continue"
            };
            dumps.resume(token, action.to_string());
            return Ok(text(StatusCode::OK, "ok"));
        }
    }

    let resp = match (&method, path.as_str()) {
        // Same-host only: the page shows query bindings, which a DNS-rebinding
        // page must not be able to read.
        (&Method::GET, "/queries") => {
            let host = req.headers().get("host").and_then(|v| v.to_str().ok());
            if crate::tinker::same_origin(host, None, port()) {
                crate::tinker::reply(
                    StatusCode::OK,
                    "text/html; charset=utf-8",
                    include_str!("queries.html"),
                )
            } else {
                text(StatusCode::FORBIDDEN, "forbidden")
            }
        }
        (&Method::GET, "/dashboard") => {
            let host = req.headers().get("host").and_then(|v| v.to_str().ok());
            if crate::tinker::same_origin(host, None, port()) {
                crate::tinker::reply(
                    StatusCode::OK,
                    "text/html; charset=utf-8",
                    crate::manage::PAGE,
                )
            } else {
                text(StatusCode::FORBIDDEN, "forbidden")
            }
        }
        (&Method::GET, "/mocks") | (&Method::GET, "/mocks.json") => {
            let host = req.headers().get("host").and_then(|v| v.to_str().ok());
            if !crate::tinker::same_origin(host, None, port()) {
                text(StatusCode::FORBIDDEN, "forbidden")
            } else if path == "/mocks" {
                crate::tinker::reply(
                    StatusCode::OK,
                    "text/html; charset=utf-8",
                    crate::mocks::PAGE,
                )
            } else {
                crate::tinker::reply(StatusCode::OK, "application/json", &crate::mocks::json())
            }
        }
        (&Method::GET, "/performance") | (&Method::GET, "/performance.json") => {
            let host = req.headers().get("host").and_then(|v| v.to_str().ok());
            if !crate::tinker::same_origin(host, None, port()) {
                text(StatusCode::FORBIDDEN, "forbidden")
            } else if path == "/performance" {
                crate::tinker::reply(
                    StatusCode::OK,
                    "text/html; charset=utf-8",
                    crate::perf::PAGE,
                )
            } else {
                let body = dumps.perf.lock().unwrap().json().to_string();
                crate::tinker::reply(StatusCode::OK, "application/json", &body)
            }
        }
        (&Method::GET, "/dumps/stream") => stream_response(dumps),
        (&Method::POST, "/dumps/clear") => {
            dumps.clear();
            text(StatusCode::OK, "cleared")
        }
        // Browsers stamp every cross-site POST with an Origin; PHP clients
        // don't. Refusing it keeps a web page from planting payloads here.
        (&Method::POST, "/") | (&Method::POST, "/dumps")
            if req.headers().contains_key("origin") =>
        {
            text(StatusCode::FORBIDDEN, "cross-site ingest refused")
        }
        (&Method::POST, "/") | (&Method::POST, "/dumps") => ingest(req, dumps).await,
        // A browser asking for `/` gets the tools hub; health probes keep "dumps ok".
        (&Method::GET, "/")
            if req
                .headers()
                .get("accept")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|a| a.contains("text/html")) =>
        {
            crate::tinker::reply(
                StatusCode::OK,
                "text/html; charset=utf-8",
                include_str!("hub.html"),
            )
        }
        (&Method::GET, "/") | (&Method::GET, "/health") => text(StatusCode::OK, "dumps ok"),
        _ => text(StatusCode::NOT_FOUND, "not found"),
    };
    Ok(resp)
}

/// Why a request must be refused, or `None` when it may proceed. The legitimate
/// callers (the app, `paddock mcp`, the PHP package) send a loopback `Host`, no
/// `Origin` and no `Sec-Fetch-Site`; a browser, or a rebound hostname, fails one.
/// `host.docker.internal` and Podman's `host.containers.internal` are accepted
/// only for ingest, so a container can post dumps but nothing reads them through
/// those names.
fn guard(
    host: Option<&str>,
    has_origin: bool,
    sec_fetch_site: Option<&str>,
    method: &Method,
    ingest: bool,
) -> Option<&'static str> {
    let host = host.unwrap_or("").to_lowercase();
    let (name, port) = match host.rsplit_once(':') {
        Some((n, p)) if !p.contains(']') => (n.to_string(), p.parse::<u16>().ok()),
        _ => (host.clone(), None),
    };
    let ok = match name.as_str() {
        "127.0.0.1" | "localhost" | "[::1]" => port.is_none_or(|p| p == self::port()),
        "host.docker.internal" | "host.containers.internal" => {
            ingest && port.is_none_or(|p| p == self::port())
        }
        _ => false,
    };
    if !ok {
        return Some("forbidden: unexpected Host");
    }
    if has_origin {
        return Some("forbidden: browser requests are not accepted");
    }
    if sec_fetch_site.is_some_and(|v| v != "none") {
        return Some("forbidden: cross-site request");
    }
    if method == Method::OPTIONS {
        return Some("forbidden: CORS is not supported");
    }
    None
}

#[cfg(test)]
pub(crate) fn guard_for_tests(
    host: Option<&str>,
    has_origin: bool,
    site: Option<&str>,
    ingest: bool,
) -> Option<&'static str> {
    guard(host, has_origin, site, &Method::POST, ingest)
}

/// Hold a paused breakpoint open until the app resumes it or we time out
/// (fail-open to "continue" so a closed app never hangs the site).
async fn pause(token: String, dumps: Arc<Dumps>) -> Response<DumpsBody> {
    let rx = dumps.register_pause(token.clone());
    let action = match tokio::time::timeout(Duration::from_secs(300), rx).await {
        Ok(Ok(action)) => action,
        _ => {
            dumps.drop_pause(&token);
            "continue".to_string()
        }
    };
    text(StatusCode::OK, &action)
}

async fn ingest(req: Request<Incoming>, dumps: Arc<Dumps>) -> Response<DumpsBody> {
    let env = req
        .headers()
        .get("x-paddock-env")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let body = match req.into_body().collect().await {
        Ok(c) => c.to_bytes(),
        Err(_) => return text(StatusCode::BAD_REQUEST, "bad body"),
    };
    match serde_json::from_slice::<Value>(&body) {
        // `alert` is reserved for the daemon's own detector (see `notify`): the app
        // turns alerts into native notifications, so a client must not forge one.
        Ok(payload) if payload["type"] == "alert" => text(StatusCode::BAD_REQUEST, "reserved type"),
        Ok(mut payload) => {
            let paused = crate::dumpview::wants_pause(&payload);
            if let (Some(m), Some(e)) = (payload.as_object_mut(), env.as_deref()) {
                stamp_env_default(m, e);
            }
            let id = dumps.push(payload);
            if paused {
                crate::dumpview::hold(id).await; // the client's request stays open until Continue (or 60 s)
            }
            text(StatusCode::OK, "ok")
        }
        Err(e) => text(StatusCode::BAD_REQUEST, &format!("invalid json: {e}")),
    }
}

/// Backfill the ring, then live-tail — one NDJSON line per dump.
fn stream_response(dumps: Arc<Dumps>) -> Response<DumpsBody> {
    let rx = dumps.tx.subscribe();
    let backfill: Vec<Result<Frame<Bytes>, Box<dyn std::error::Error + Send + Sync>>> = dumps
        .snapshot()
        .into_iter()
        .map(|v| Ok(Frame::data(ndjson(&v))))
        .collect();

    let live = BroadcastStream::new(rx).filter_map(|item| match item {
        Ok(v) => Some(Ok(Frame::data(ndjson(&v)))),
        Err(_) => None, // lagged — the ring already holds recent ones
    });

    let stream = tokio_stream::iter(backfill).chain(live);
    let body = StreamBody::new(stream).boxed();

    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/x-ndjson")
        .header("cache-control", "no-cache")
        .body(body)
        .unwrap()
}

fn ndjson(v: &Value) -> Bytes {
    let mut s = serde_json::to_vec(v).unwrap_or_default();
    s.push(b'\n');
    Bytes::from(s)
}

fn text(status: StatusCode, msg: &str) -> Response<DumpsBody> {
    Response::builder()
        .status(status)
        .header("content-type", "text/plain")
        .body(
            Full::new(Bytes::from(msg.to_string()))
                .map_err(|e: std::convert::Infallible| match e {})
                .boxed(),
        )
        .unwrap()
}

#[cfg(test)]
mod guard_tests {
    use super::*;

    fn g(host: &str, origin: bool, sfs: Option<&str>, m: &Method, ingest: bool) -> bool {
        guard(Some(host), origin, sfs, m, ingest).is_none()
    }

    #[test]
    fn loopback_callers_without_origin_pass() {
        let p = port();
        assert!(g(
            &format!("127.0.0.1:{p}"),
            false,
            None,
            &Method::POST,
            true
        ));
        assert!(g("localhost", false, None, &Method::GET, false)); // `paddock mcp` omits the port
        assert!(g(
            &format!("[::1]:{p}"),
            false,
            Some("none"),
            &Method::GET,
            false
        ));
    }

    #[test]
    fn rebound_hosts_and_browsers_are_refused() {
        let p = port();
        assert!(!g(
            &format!("evil.example:{p}"),
            false,
            None,
            &Method::GET,
            false
        ));
        assert!(!g("127.0.0.1:1", false, None, &Method::GET, false)); // wrong port
        assert!(!g(
            &format!("127.0.0.1:{p}"),
            true,
            None,
            &Method::POST,
            true
        ));
        assert!(!g(
            &format!("127.0.0.1:{p}"),
            false,
            Some("cross-site"),
            &Method::GET,
            false
        ));
        assert!(!g(
            &format!("127.0.0.1:{p}"),
            false,
            None,
            &Method::OPTIONS,
            false
        ));
        assert!(guard(None, false, None, &Method::GET, false).is_some());
    }

    #[test]
    fn docker_host_name_may_ingest_but_never_read() {
        assert!(g("host.docker.internal", false, None, &Method::POST, true));
        assert!(!g("host.docker.internal", false, None, &Method::GET, false));
        assert!(g(
            "host.containers.internal",
            false,
            None,
            &Method::POST,
            true
        ));
        assert!(!g(
            "host.containers.internal",
            false,
            None,
            &Method::GET,
            false
        ));
    }
}

#[cfg(test)]
mod viewer_guard_tests {
    use super::*;

    /// Mirrors how `handle` applies the guard: viewer pages may send their own
    /// same-origin fetches; nothing else browser-shaped gets through.
    fn gate(
        path: &str,
        method: &Method,
        host: &str,
        origin: bool,
        site: Option<&str>,
    ) -> Option<&'static str> {
        gate_nav(path, method, host, origin, site, false)
    }

    fn gate_nav(
        path: &str,
        method: &Method,
        host: &str,
        origin: bool,
        site: Option<&str>,
        nav: bool,
    ) -> Option<&'static str> {
        let viewer = is_viewer_path(path, method);
        let navigation = viewer && nav && method == Method::GET;
        guard(
            Some(host),
            origin && !viewer,
            site.filter(|v| !(navigation || viewer && *v == "same-origin")),
            method,
            false,
        )
    }

    #[test]
    fn viewer_pages_work_in_a_browser_but_nothing_else_does() {
        let (get, post, h) = (Method::GET, Method::POST, "127.0.0.1:9912");
        for p in [
            "/queries",
            "/exceptions.json",
            "/exceptions/tinker.json",
            "/performance.json",
            "/dumps/stream",
            "/tinker/sites",
            "/webhooks.json",
            "/redis/keys.json",
            "/mocks",
            "/mocks.json",
            "/requests",
            "/requests.json",
            "/queues",
            "/queues/overview.json",
            "/dumps-view",
            "/dumps-view/holds",
            "/mail",
            "/mail.json",
            "/mail/html",
            "/frontend",
            "/frontend.json",
            "/frontend/bundle.json",
            "/loadtest",
            "/loadtest.json",
            "/flags",
            "/flags.json",
            "/snapshots",
            "/snapshots.json",
            "/timeline",
            "/timeline.json",
            "/traces",
            "/traces.json",
            "/debugger",
            "/debugger.json",
            "/debugger/source",
            "/database",
            "/database/instances.json",
            "/storage",
            "/storage/instances.json",
            "/storage/objects.json",
            "/storage/object",
            "/pulse",
            "/pulse.json",
            "/lighthouse",
            "/lighthouse.json",
            "/logs",
            "/logs/sources.json",
            "/logs/tail.json",
            "/outbound",
            "/outbound.json",
            "/api",
            "/api.json",
            "/cron",
            "/cron.json",
            "/cron/runs.json",
            "/processes",
            "/processes.json",
            "/processes/profile.json",
            "/processes/scrape.json",
        ] {
            assert_eq!(gate(p, &get, h, false, Some("same-origin")), None, "{p}");
        }
        assert_eq!(
            gate("/tinker/run", &post, h, true, Some("same-origin")),
            None
        );
        for p in [
            "/dumps-view/continue",
            "/mocks/record",
            "/lighthouse/run",
            "/lighthouse/full",
            "/webhooks/verify",
            "/webhooks/replay",
            "/webhooks/trigger",
            "/traces/clear",
            "/debugger/listen",
            "/debugger/action",
            "/debugger/breakpoint",
            "/debugger/prop",
            "/api/send",
            "/api/save",
            "/api/mock",
        ] {
            assert_eq!(gate(p, &post, h, true, Some("same-origin")), None, "{p}");
            assert!(gate(p, &post, h, true, Some("cross-site")).is_some(), "{p}");
        }
        // A cross-site page, or a rebound hostname, is refused even on viewer paths.
        assert!(gate("/exceptions.json", &get, h, false, Some("cross-site")).is_some());
        assert!(gate(
            "/queries",
            &get,
            "evil.example:9912",
            false,
            Some("same-origin")
        )
        .is_some());
        // A top-level page load from another app/site is fine; a fetch is not.
        assert_eq!(
            gate_nav("/exceptions", &get, h, false, Some("cross-site"), true),
            None
        );
        assert!(gate_nav(
            "/exceptions.json",
            &get,
            h,
            false,
            Some("cross-site"),
            false
        )
        .is_some());
        assert!(gate_nav(
            "/dumps/clear",
            &Method::POST,
            h,
            false,
            Some("cross-site"),
            true
        )
        .is_some());
        assert!(gate_nav(
            "/exceptions",
            &get,
            "evil.example:9912",
            false,
            Some("cross-site"),
            true
        )
        .is_some());
        // Ingest and everything non-viewer keep refusing browser requests.
        assert!(gate("/dumps/clear", &post, h, true, Some("same-origin")).is_some());
        assert!(gate("/", &post, h, true, Some("cross-site")).is_some());
    }

    /// The Query inspector's "copy as SQL" inliner, run under node when it is installed.
    #[test]
    fn query_page_inlines_bindings_safely() {
        let html = include_str!("queries.html");
        let (a, b) = (
            html.find("// <pure>").unwrap(),
            html.find("// </pure>").unwrap(),
        );
        let js = format!(
            "{}\nconst eq=(a,b)=>{{if(a!==b)throw new Error(a+' != '+b)}};\n\
             eq(inlineSql('select * from t where a = ? and b = ? and c = ?',[1,\"o'brien\",null]),\"select * from t where a = 1 and b = 'o''brien' and c = NULL\");\n\
             eq(inlineSql(\"select '?' , ? \",[true]),\"select '?' , TRUE \");\n\
             eq(inlineSql('select ?, ?',[7]),'select 7, ?');\n\
             eq(inlineSql('select ?',['a\\\\\\'||x']),\"select 'a\\\\\\\\''||x'\");",
            &html[a..b]
        );
        match std::process::Command::new("node")
            .args(["-e", &js])
            .output()
        {
            Ok(o) => assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr)),
            Err(_) => eprintln!("node not installed; skipped"),
        }
    }
}
