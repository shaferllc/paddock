//! Webhook inbox: capture third-party webhooks (Stripe, GitHub, ...) locally,
//! inspect them, and replay them to a local site.
//!
//! Two surfaces, deliberately on different listeners:
//!
//! * **Capture** — its own listener (default 127.0.0.1:9913, `PADDOCK_HOOKS_PORT`).
//!   `ANY /h/<name>[/anything]` is stored and answered `200 {"ok":true}`; every
//!   other path is a 404. This is the only port that may be tunnelled, so it is
//!   treated as hostile internet input and serves nothing else: no viewer, no
//!   `/dumps/stream`. Memory is bounded (ring, byte budget, hook-name count,
//!   per-field clamps, connection cap, timeouts).
//! * **Viewer** — `GET /webhooks`, `GET /webhooks.json[?id=N]` and
//!   `POST /webhooks/replay` on the dumps listener (9912), guarded like Web
//!   Tinker: `Host`/`Origin` must be our own loopback page, and replay also
//!   needs the daemon's secret token. Replay only ever connects to this
//!   daemon's own proxy port, with `Host: <site>.<tld>` for a known site.

use std::collections::{HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::{json, Value};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

use crate::dumps::DumpsBody;

pub const DEFAULT_PORT: u16 = 9913;
pub const PAGE: &str = include_str!("webhooks.html");

const RING_CAP: usize = 200;
const MAX_HOOKS: usize = 64;
const MAX_NAME: usize = 64;
pub const MAX_BODY: usize = 1024 * 1024;
/// Total stored bytes (bodies + metadata); the oldest captures go first.
const BYTE_BUDGET: usize = 32 * 1024 * 1024;
const MAX_HEADERS: usize = 64;
const MAX_HEADER_NAME: usize = 128;
const MAX_HEADER_VALUE: usize = 4096;
const MAX_PATH: usize = 2048;
const MAX_QUERY: usize = 4096;
const MAX_CONNS: usize = 64;
const CONN_TIMEOUT: Duration = Duration::from_secs(20);
const REPLAY_TIMEOUT: Duration = Duration::from_secs(15);
const REPLAY_SNIPPET: usize = 4096;

/// Capture listener port.
pub fn port() -> u16 {
    paddock_core::env::var("PADDOCK_HOOKS_PORT")
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_PORT)
}

#[derive(Clone, Debug)]
pub struct Capture {
    pub id: u64,
    pub hook: String,
    pub method: String,
    /// Everything after `/h/<name>`, raw (percent-encoded); `/` when empty.
    pub path: String,
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub truncated: bool,
    pub received_ms: u64,
}

impl Capture {
    fn size(&self) -> usize {
        let h: usize = self.headers.iter().map(|(k, v)| k.len() + v.len()).sum();
        self.body.len() + h + self.path.len() + self.query.len() + 256
    }
}

/// The bounded ring of captures. Pure, so the limits are testable.
#[derive(Default)]
pub struct Store {
    ring: VecDeque<Capture>,
    bytes: usize,
    next_id: u64,
}

impl Store {
    /// Store `c`, or `Err(())` when it would be the 65th distinct hook name.
    /// Names age out with their captures, so the set is bounded by the ring.
    pub fn insert(&mut self, mut c: Capture) -> Result<u64, ()> {
        if !self.ring.iter().any(|x| x.hook == c.hook) {
            let names: HashSet<&str> = self.ring.iter().map(|x| x.hook.as_str()).collect();
            if names.len() >= MAX_HOOKS {
                return Err(());
            }
        }
        self.next_id += 1;
        c.id = self.next_id;
        self.bytes += c.size();
        self.ring.push_back(c);
        while self.ring.len() > RING_CAP || (self.bytes > BYTE_BUDGET && self.ring.len() > 1) {
            if let Some(old) = self.ring.pop_front() {
                self.bytes -= old.size();
            }
        }
        Ok(self.next_id)
    }

    pub fn get(&self, id: u64) -> Option<Capture> {
        self.ring.iter().find(|c| c.id == id).cloned()
    }

    /// Newest first.
    pub fn list(&self) -> Vec<Value> {
        self.ring.iter().rev().map(summary).collect()
    }
}

fn summary(c: &Capture) -> Value {
    json!({
        "id": c.id, "hook": c.hook, "method": c.method, "path": c.path, "query": c.query,
        "received_at": c.received_ms, "body_len": c.body.len(), "truncated": c.truncated,
    })
}

fn detail(c: &Capture) -> Value {
    let (body, binary) = match std::str::from_utf8(&c.body) {
        Ok(s) => (s.to_string(), false),
        Err(_) => (String::from_utf8_lossy(&c.body).into_owned(), true),
    };
    let mut v = summary(c);
    v["headers"] = json!(c.headers);
    v["body"] = json!(body);
    v["binary"] = json!(binary);
    v
}

fn store() -> &'static Mutex<Store> {
    static S: OnceLock<Mutex<Store>> = OnceLock::new();
    S.get_or_init(Default::default)
}

static HTTP_PORT: AtomicU16 = AtomicU16::new(80);

pub(crate) fn http_port() -> u16 {
    HTTP_PORT.load(Ordering::Relaxed)
}

/// Tell replay which port the daemon's own site proxy listens on.
pub fn set_http_port(p: u16) {
    HTTP_PORT.store(p, Ordering::Relaxed);
}

// ---- pure helpers ----------------------------------------------------------------

/// 1..=64 chars of `[A-Za-z0-9_-]`.
pub fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= MAX_NAME
        && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `/h/<name>[/rest]` -> (name, rest) with `rest` starting with `/`.
pub fn parse_target(path: &str) -> Option<(&str, &str)> {
    let tail = path.strip_prefix("/h/")?;
    let (name, rest) = match tail.find('/') {
        Some(i) => (&tail[..i], &tail[i..]),
        None => (tail, "/"),
    };
    valid_name(name).then_some((name, rest))
}

fn clamp(s: &str, max: usize) -> String {
    s[..s.floor_char_boundary(max)].to_string()
}

/// Build a capture from raw request parts, clamping every field.
pub fn build(
    hook: &str,
    method: &str,
    rest: &str,
    query: &str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    truncated: bool,
) -> Capture {
    let received_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    Capture {
        id: 0,
        hook: hook.to_string(),
        method: clamp(method, 16),
        path: clamp(rest, MAX_PATH),
        query: clamp(query, MAX_QUERY),
        headers: headers
            .into_iter()
            .take(MAX_HEADERS)
            .map(|(k, v)| (clamp(&k, MAX_HEADER_NAME), clamp(&v, MAX_HEADER_VALUE)))
            .collect(),
        body,
        truncated,
        received_ms,
    }
}

/// Append `chunk` without ever holding more than `cap` bytes; true when data
/// was dropped.
pub fn push_capped(buf: &mut Vec<u8>, chunk: &[u8], cap: usize) -> bool {
    let room = cap.saturating_sub(buf.len());
    buf.extend_from_slice(&chunk[..chunk.len().min(room)]);
    chunk.len() > room
}

/// Headers that must not be forwarded on replay: connection-level ones, ones
/// we recompute, and our own secret.
fn replay_headers(h: &[(String, String)]) -> Vec<(String, String)> {
    const DROP: [&str; 11] = [
        "host", "content-length", "connection", "transfer-encoding", "keep-alive", "upgrade",
        "te", "trailer", "expect", "accept-encoding", "x-paddock-tinker",
    ];
    h.iter()
        .filter(|(k, _)| {
            let k = k.to_ascii_lowercase();
            !DROP.contains(&k.as_str()) && !k.starts_with("proxy-")
        })
        .cloned()
        .collect()
}

/// A replay path override: absolute path (+query) on the local site, nothing else.
fn valid_replay_path(p: &str) -> bool {
    p.starts_with('/')
        && !p.starts_with("//")
        && p.len() <= MAX_PATH + MAX_QUERY
        && p.bytes().all(|b| b.is_ascii_graphic())
        && p.parse::<hyper::Uri>().is_ok_and(|u| u.authority().is_none())
}

// ---- capture listener --------------------------------------------------------------

/// Serve the capture listener forever. Serves `/h/...` and nothing else.
pub async fn serve() -> Result<()> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port()));
    if port() == crate::dumps::port() {
        anyhow::bail!("PADDOCK_HOOKS_PORT must differ from the dumps port");
    }
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding webhooks on {addr}"))?;
    tracing::info!(port = port(), "webhook capture listening");
    let slots = Arc::new(Semaphore::new(MAX_CONNS));
    loop {
        let Ok((stream, _)) = listener.accept().await else { continue };
        // Over the cap: drop the connection rather than queue it.
        let Ok(permit) = slots.clone().try_acquire_owned() else { continue };
        tokio::spawn(async move {
            let io = TokioIo::new(stream);
            let conn = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(5))
                .max_buf_size(32 * 1024)
                .keep_alive(false)
                .serve_connection(io, service_fn(capture));
            let _ = tokio::time::timeout(CONN_TIMEOUT, conn).await;
            drop(permit);
        });
    }
}

async fn capture(req: Request<Incoming>) -> Result<Response<DumpsBody>, std::convert::Infallible> {
    let (parts, body) = req.into_parts();
    let Some((hook, rest)) = parse_target(parts.uri.path()) else {
        return Ok(plain(StatusCode::NOT_FOUND, "not found"));
    };
    let headers: Vec<(String, String)> = parts
        .headers
        .iter()
        .take(MAX_HEADERS)
        .map(|(k, v)| (k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned()))
        .collect();

    let (mut buf, mut truncated, mut body) = (Vec::new(), false, body);
    while let Some(frame) = body.frame().await {
        let Ok(frame) = frame else {
            return Ok(plain(StatusCode::BAD_REQUEST, "bad body"));
        };
        if let Some(data) = frame.data_ref() {
            if push_capped(&mut buf, data, MAX_BODY) {
                truncated = true;
                break; // don't read (or buffer) the rest
            }
        }
    }
    let c = build(
        hook,
        parts.method.as_str(),
        rest,
        parts.uri.query().unwrap_or(""),
        headers,
        buf,
        truncated,
    );
    if store().lock().unwrap().insert(c).is_err() {
        return Ok(plain(StatusCode::NOT_FOUND, "not found"));
    }
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/json")
        .header("connection", "close")
        .body(
            Full::new(Bytes::from_static(br#"{"ok":true}"#))
                .map_err(|e: std::convert::Infallible| match e {})
                .boxed(),
        )
        .unwrap())
}

fn plain(status: StatusCode, msg: &'static str) -> Response<DumpsBody> {
    crate::tinker::reply(status, "text/plain", msg)
}

// ---- viewer + replay (served on the dumps listener) ---------------------------------

pub fn handles(path: &str) -> bool {
    path == "/webhooks" || path == "/webhooks.json" || path == "/webhooks/replay"
}

pub async fn handle(req: Request<Incoming>) -> Response<DumpsBody> {
    let hdr = |n: &str| req.headers().get(n).and_then(|v| v.to_str().ok()).map(str::to_string);
    if !crate::tinker::same_origin(
        hdr("host").as_deref(),
        hdr("origin").as_deref(),
        crate::dumps::port(),
    ) {
        return plain(StatusCode::FORBIDDEN, "forbidden");
    }
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    match (&method, path.as_str()) {
        (&Method::GET, "/webhooks") => {
            crate::tinker::reply(StatusCode::OK, "text/html; charset=utf-8", PAGE)
        }
        (&Method::GET, "/webhooks.json") => {
            let id = req
                .uri()
                .query()
                .and_then(|q| q.split('&').find_map(|p| p.strip_prefix("id=")))
                .and_then(|v| v.parse::<u64>().ok());
            let s = store().lock().unwrap();
            let body = match id {
                Some(id) => match s.get(id) {
                    Some(c) => detail(&c),
                    None => return plain(StatusCode::NOT_FOUND, "not found"),
                },
                None => Value::Array(s.list()),
            };
            crate::tinker::reply(StatusCode::OK, "application/json", &body.to_string())
        }
        (&Method::POST, "/webhooks/replay") => {
            if !crate::tinker::token_ok(hdr("x-paddock-tinker").as_deref()) {
                return plain(StatusCode::FORBIDDEN, "forbidden");
            }
            let Ok(raw) = Limited::new(req.into_body(), 8192).collect().await.map(|c| c.to_bytes())
            else {
                return jreply(json!({"ok": false, "error": "bad body"}));
            };
            let v: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
            let (id, site, path) = (v["id"].as_u64(), v["site"].as_str().unwrap_or(""), v["path"].as_str());
            jreply(match id {
                Some(id) => replay(id, site, path).await,
                None => json!({"ok": false, "error": "missing id"}),
            })
        }
        _ => plain(StatusCode::NOT_FOUND, "not found"),
    }
}

fn jreply(v: Value) -> Response<DumpsBody> {
    crate::tinker::reply(StatusCode::OK, "application/json", &v.to_string())
}

/// Forward capture `id` to the local site `site`; never to any other target.
async fn replay(id: u64, site: &str, path: Option<&str>) -> Value {
    let fail = |m: String| json!({"ok": false, "error": m});
    let Some(c) = store().lock().unwrap().get(id) else {
        return fail("that capture is gone".into());
    };
    let host = {
        let Ok(p) = paddock_core::paths::local_config(None) else { return fail("no config".into()) };
        let Ok(cfg) = paddock_core::config::LocalConfig::load(&p) else { return fail("no config".into()) };
        match paddock_core::sites::resolve(&cfg).into_iter().find(|s| s.name == site) {
            Some(s) => s.host(),
            None => return fail(format!("no site named `{site}`")),
        }
    };
    let target = match path {
        Some(p) if !valid_replay_path(p) => return fail("invalid path".into()),
        Some(p) => p.to_string(),
        None if c.query.is_empty() => c.path.clone(),
        None => format!("{}?{}", c.path, c.query),
    };
    let (Ok(method), true) = (Method::from_bytes(c.method.as_bytes()), valid_replay_path(&target)) else {
        return fail("capture has an unreplayable method or path".into());
    };
    let mut rb = Request::builder().method(method).uri(&target).header("host", &host);
    for (k, v) in replay_headers(&c.headers) {
        if let (Ok(k), Ok(v)) = (
            hyper::header::HeaderName::from_bytes(k.as_bytes()),
            hyper::header::HeaderValue::from_str(&v),
        ) {
            rb = rb.header(k, v);
        }
    }
    let Ok(req) = rb.body(Full::new(Bytes::from(c.body.clone()))) else {
        return fail("couldn't build the request".into());
    };
    // The one and only destination: this daemon's own proxy.
    let addr = SocketAddr::from(([127, 0, 0, 1], HTTP_PORT.load(Ordering::Relaxed)));
    let run = async {
        let io = TokioIo::new(TcpStream::connect(addr).await?);
        let (mut tx, conn) = hyper::client::conn::http1::handshake(io).await?;
        tokio::spawn(conn);
        let resp = tx.send_request(req).await?;
        let status = resp.status().as_u16();
        let mut body = resp.into_body();
        let mut buf = Vec::new();
        while let Some(f) = body.frame().await {
            if let Some(d) = f?.data_ref() {
                if push_capped(&mut buf, d, REPLAY_SNIPPET) {
                    break;
                }
            }
        }
        anyhow::Ok((status, String::from_utf8_lossy(&buf).into_owned()))
    };
    match tokio::time::timeout(REPLAY_TIMEOUT, run).await {
        Err(_) => fail("timed out".into()),
        Ok(Err(e)) => fail(format!("{e}")),
        Ok(Ok((status, body))) => json!({"ok": true, "status": status, "body": body, "to": format!("{host}{target}")}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(hook: &str, body: usize) -> Capture {
        build(hook, "POST", "/", "", vec![], vec![0; body], false)
    }

    #[test]
    fn names_are_validated() {
        assert!(valid_name("stripe"));
        assert!(valid_name("a_b-C9"));
        assert!(valid_name(&"a".repeat(64)));
        assert!(!valid_name(&"a".repeat(65)));
        assert!(!valid_name(""));
        for bad in ["a b", "a.b", "../x", "a%2fb", "é", "a/b", "a\n"] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn only_h_paths_are_targets() {
        assert_eq!(parse_target("/h/stripe"), Some(("stripe", "/")));
        assert_eq!(parse_target("/h/stripe/"), Some(("stripe", "/")));
        assert_eq!(parse_target("/h/stripe/a/b"), Some(("stripe", "/a/b")));
        for bad in ["/", "/h", "/h/", "/h//x", "/webhooks", "/dumps/stream", "/health", "/hx/y", "/h/a b"] {
            assert_eq!(parse_target(bad), None, "{bad}");
        }
    }

    #[test]
    fn ring_keeps_the_newest_200() {
        let mut s = Store::default();
        for _ in 0..250 {
            s.insert(cap("a", 10)).unwrap();
        }
        let l = s.list();
        assert_eq!(l.len(), RING_CAP);
        assert_eq!(l[0]["id"], 250); // newest first
        assert!(s.get(50).is_none() && s.get(51).is_some());
    }

    #[test]
    fn at_most_64_distinct_names() {
        let mut s = Store::default();
        for i in 0..MAX_HOOKS {
            s.insert(cap(&format!("h{i}"), 1)).unwrap();
        }
        assert!(s.insert(cap("one-too-many", 1)).is_err());
        assert!(s.insert(cap("h3", 1)).is_ok()); // existing names still work
    }

    #[test]
    fn byte_budget_evicts_oldest_but_keeps_the_newest() {
        let mut s = Store::default();
        for _ in 0..60 {
            s.insert(cap("a", MAX_BODY)).unwrap();
        }
        assert!(s.bytes <= BYTE_BUDGET);
        assert!(s.ring.len() < 60 && s.ring.len() >= 30);
        assert_eq!(s.ring.back().unwrap().id, 60);
    }

    #[test]
    fn bodies_are_capped_without_buffering_the_rest() {
        let mut b = Vec::new();
        assert!(!push_capped(&mut b, &[1; 10], 16));
        assert!(push_capped(&mut b, &[1; 10], 16));
        assert_eq!(b.len(), 16);
        assert!(push_capped(&mut b, &[1; 1], 16));
        assert_eq!(b.len(), 16);
    }

    #[test]
    fn fields_are_clamped() {
        let big = "é".repeat(10_000);
        let c = build("a", "POST", &big, &big, vec![(big.clone(), big.clone()); 500], vec![], false);
        assert!(c.path.len() <= MAX_PATH && c.query.len() <= MAX_QUERY);
        assert_eq!(c.headers.len(), MAX_HEADERS);
        assert!(c.headers[0].0.len() <= MAX_HEADER_NAME && c.headers[0].1.len() <= MAX_HEADER_VALUE);
    }

    #[test]
    fn replay_drops_hop_by_hop_and_secret_headers() {
        let h = |k: &str| (k.to_string(), "v".to_string());
        let out = replay_headers(&[
            h("Host"), h("Content-Length"), h("X-Paddock-Tinker"), h("Proxy-Authorization"),
            h("Stripe-Signature"), h("content-type"),
        ]);
        let names: Vec<&str> = out.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, ["Stripe-Signature", "content-type"]);
    }

    #[test]
    fn replay_paths_stay_on_the_local_site() {
        assert!(valid_replay_path("/api/stripe?x=1"));
        for bad in ["http://evil.example/x", "//evil.example/x", "x", "/a b", "/a\r\nHost: x", ""] {
            assert!(!valid_replay_path(bad), "{bad:?}");
        }
    }

    #[test]
    fn non_utf8_bodies_are_flagged_binary() {
        let mut c = cap("a", 0);
        c.body = vec![0xff, 0xfe];
        assert_eq!(detail(&c)["binary"], true);
        c.body = b"{}".to_vec();
        assert_eq!(detail(&c)["binary"], false);
    }
}
