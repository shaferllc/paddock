// Copyright (c) 2026 Shafer LLC. MIT License (see LICENSE-MIT in the repo root).

//! Paddock client: send dumps, timers, queries, requests, logs and panics to
//! Paddock's debug tools. No dependencies (raw HTTP/1.1 over `std::net`); every
//! call swallows its errors and waits at most 1s (a paused dump waits for Continue).
//!
//! ```no_run
//! use std::time::Duration;
//! paddock_client::install_panic_hook();
//! paddock_client::dump!(vec![1, 2, 3], "numbers", "green");
//! {
//!     let _t = paddock_client::measure("checkout"); // sends stop on drop
//! }
//! paddock_client::query("select * from users where id = ?", &["1"], Duration::from_millis(12));
//! ```
//!
//! Env: `DUMPS_HOST` / `DUMPS_PORT` (default 127.0.0.1:9912), `PADDOCK_TRACES_PORT`
//! (4318, for panics), `PADDOCK_SITE` (default: program name). Call `set_async(true)`
//! in servers to post from one background thread instead of inline, and `flush()`
//! before exit.

use std::fmt::Debug;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

type Job = Box<dyn FnOnce() + Send>;
static ASYNC: AtomicBool = AtomicBool::new(false);
static WORKER: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();

/// Post from a background thread (in order) instead of inline.
pub fn set_async(on: bool) {
    ASYNC.store(on, Ordering::Relaxed);
}

fn run(job: Job, bg: bool) {
    if bg || ASYNC.load(Ordering::Relaxed) {
        // ponytail: unbounded queue; bound it if a producer can outrun a dead daemon for long.
        let w = WORKER.get_or_init(|| {
            let (tx, rx) = channel::<Job>();
            std::thread::spawn(move || {
                for j in rx {
                    let _ = std::panic::catch_unwind(AssertUnwindSafe(j));
                }
            });
            Mutex::new(tx)
        });
        if let Ok(tx) = w.lock() {
            let _ = tx.send(job);
        }
    } else {
        let _ = std::panic::catch_unwind(AssertUnwindSafe(job));
    }
}

/// Wait (up to 2s) for background posts to finish. Call before exiting.
pub fn flush() {
    let (tx, rx) = channel();
    run(Box::new(move || { let _ = tx.send(()); }), true);
    let _ = rx.recv_timeout(Duration::from_secs(2));
}

fn env(k: &str, d: &str) -> String {
    std::env::var(k).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| d.to_string())
}

/// PADDOCK_ENV, else APP_ENV, normalised: local | staging | production | custom.
pub fn environment() -> String {
    let e = std::env::var("PADDOCK_ENV").or_else(|_| std::env::var("APP_ENV")).unwrap_or_default().trim().to_lowercase();
    let e = match e.as_str() {
        "prod" => "production".to_string(),
        "stage" => "staging".into(),
        "" | "dev" | "development" | "testing" => "local".into(),
        _ => e,
    };
    if e.len() <= 32 && e.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)) { e } else { "local".into() }
}

/// (host, port, path prefix) of PADDOCK_INGEST_URL when it and PADDOCK_INGEST_TOKEN are set.
/// Plain `http://` only: this kit has no TLS, so point it at a local tunnel endpoint.
fn remote() -> Option<(String, String, String)> {
    let (u, _) = (std::env::var("PADDOCK_INGEST_URL").ok()?, std::env::var("PADDOCK_INGEST_TOKEN").ok().filter(|t| !t.is_empty())?);
    let rest = u.strip_prefix("http://")?;
    let (auth, path) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
    let (h, port) = auth.rsplit_once(':').unwrap_or((auth, "80"));
    if auth.contains('@') {
        return None; // no credentials in the URL
    }
    Some((h.to_string(), port.to_string(), if path.trim_matches('/').is_empty() { String::new() } else { format!("/{}", path.trim_matches('/')) }))
}

fn site() -> String {
    std::env::var("PADDOCK_SITE").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "rust".into())
    })
}

// ---- tiny JSON writer (values below are already-encoded JSON) ----------------------

#[doc(hidden)]
pub fn jstr(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn jnum(n: f64) -> String {
    if n.is_finite() { n.to_string() } else { "0".into() }
}

fn obj(pairs: &[(&str, String)]) -> String {
    let body: Vec<String> = pairs.iter().map(|(k, v)| format!("{}:{}", jstr(k), v)).collect();
    format!("{{{}}}", body.join(","))
}

fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

// ---- transport ---------------------------------------------------------------------

/// Post to the local receiver, or, when remote ingest is configured, to `<prefix><remote_path>` there.
fn post_to(host: &str, port: &str, path: &str, remote_path: &str, ctype: &str, body: &str, read: Duration) {
    match remote() {
        Some((h, p, prefix)) => post_raw(&h, &p, &format!("{prefix}{remote_path}"), ctype, body, read),
        None => post_raw(host, port, path, ctype, body, read),
    }
}

fn post_raw(host: &str, port: &str, path: &str, ctype: &str, body: &str, read: Duration) {
    let Some(addr) = format!("{host}:{port}").to_socket_addrs().ok().and_then(|mut a| a.next()) else { return };
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_secs(1)) else { return };
    let _ = s.set_read_timeout(Some(read));
    let _ = s.set_write_timeout(Some(Duration::from_secs(1)));
    // The token only goes out when this post is bound for the configured remote.
    let auth = match (remote(), std::env::var("PADDOCK_INGEST_TOKEN")) {
        (Some((h, p, _)), Ok(t)) if h == host && p == port => format!("Authorization: Bearer {t}\r\n"),
        _ => String::new(),
    };
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: {ctype}\r\nX-Paddock-Env: {}\r\n{auth}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        environment(),
        body.len()
    );
    if s.write_all(req.as_bytes()).is_ok() {
        let _ = s.read_to_end(&mut Vec::new());
    }
}

fn send(pairs: Vec<(&'static str, String)>, read: Duration, bg: bool) {
    let mut p = pairs;
    p.push(("site", jstr(&site())));
    p.push(("environment", jstr(&environment())));
    if let Ok(r) = std::env::var("PADDOCK_RELEASE") {
        p.push(("release", jstr(&r)));
    }
    let body = obj(&p);
    run(
        Box::new(move || post_to(&env("DUMPS_HOST", "127.0.0.1"), &env("DUMPS_PORT", "9912"), "/", "/dumps", "application/json", &body, read)),
        bg,
    );
}

// ---- dumps -------------------------------------------------------------------------

/// A dump being built. Usually made through [`dump!`].
pub struct Dump {
    value: String,
    label: Option<String>,
    color: Option<String>,
    pause: bool,
}

impl Dump {
    /// Show `v` pretty-printed with `{:#?}`.
    pub fn debug<T: Debug + ?Sized>(v: &T) -> Self {
        Self::raw(jstr(&format!("{v:#?}")))
    }
    /// Show already-encoded JSON.
    pub fn raw(json: impl Into<String>) -> Self {
        Dump { value: json.into(), label: None, color: None, pause: false }
    }
    /// Show anything serde can serialize (needs the `serde` feature).
    #[cfg(feature = "serde")]
    pub fn json<T: serde::Serialize>(v: &T) -> Self {
        Self::raw(serde_json::to_string(v).unwrap_or_else(|_| "null".into()))
    }
    pub fn label(mut self, l: &str) -> Self {
        self.label = Some(l.into());
        self
    }
    /// red, green, blue, orange, purple or gray.
    pub fn color(mut self, c: &str) -> Self {
        self.color = Some(c.into());
        self
    }
    /// Hold this call until you click Continue in the Dumps page (max 65s).
    pub fn pause(mut self) -> Self {
        self.pause = true;
        self
    }
    pub fn send(self) {
        self.dispatch(false)
    }
    fn dispatch(self, bg: bool) {
        let mut p = vec![("type", jstr("dump")), ("value", self.value)];
        if let Some(l) = self.label {
            p.push(("label", jstr(&l)));
        }
        if let Some(c) = self.color {
            p.push(("color", jstr(&c)));
        }
        if self.pause {
            p.push(("pause", "true".into()));
        }
        // A paused dump must block this caller; never push it onto the shared queue.
        send(p, if self.pause { Duration::from_secs(65) } else { Duration::from_secs(1) }, bg && !self.pause);
    }
}

/// Send one log line. Remote (`PADDOCK_INGEST_URL` + token): POST `<url>/logs` (the daemon masks
/// secrets). Local: a dump labelled `log:LEVEL`. `level`: error | warning | info | debug | critical.
pub fn log(level: &str, message: &str) {
    log_as(level, message, None, false)
}

fn log_as(level: &str, message: &str, logger: Option<&str>, bg: bool) {
    let lg = logger.map_or("null".to_string(), jstr);
    if remote().is_none() {
        let color = match level {
            "error" | "critical" => "red",
            "warning" | "warn" => "orange",
            _ => "gray",
        };
        let v = obj(&[("message", jstr(message)), ("logger", lg)]);
        return Dump::raw(v).label(&format!("log:{}", level.to_uppercase())).color(color).dispatch(bg);
    }
    let mut p = vec![
        ("level", jstr(level)),
        ("message", jstr(&message.chars().take(4000).collect::<String>())),
        ("logger", lg),
        ("site", jstr(&site())),
        ("environment", jstr(&environment())),
    ];
    if let Ok(r) = std::env::var("PADDOCK_RELEASE") {
        p.push(("release", jstr(&r)));
    }
    p.push(("time", (now_ms() as u64).to_string()));
    let body = obj(&p);
    run(
        Box::new(move || {
            if let Some((h, port, prefix)) = remote() {
                post_raw(&h, &port, &format!("{prefix}/logs"), "application/json", &body, Duration::from_secs(1));
            }
        }),
        bg,
    );
}

/// `dump!(value)`, `dump!(value, "label")`, `dump!(value, "label", "green")`.
#[macro_export]
macro_rules! dump {
    ($v:expr) => { $crate::Dump::debug(&$v).send() };
    ($v:expr, $label:expr) => { $crate::Dump::debug(&$v).label($label).send() };
    ($v:expr, $label:expr, $color:expr) => { $crate::Dump::debug(&$v).label($label).color($color).send() };
}

/// Timer guard: sends `start` now and `stop` when dropped.
pub struct Measure(String);

pub fn measure(name: &str) -> Measure {
    timer(name, "start");
    Measure(name.to_string())
}

impl Drop for Measure {
    fn drop(&mut self) {
        timer(&self.0, "stop");
    }
}

fn timer(name: &str, action: &str) {
    send(vec![("type", jstr("measure")), ("name", jstr(name)), ("action", jstr(action)), ("time_ms", jnum(now_ms()))], Duration::from_secs(1), false);
}

/// Record one SQL query.
#[track_caller]
pub fn query(sql: &str, bindings: &[&str], dur: Duration) {
    let b: Vec<String> = bindings.iter().map(|s| jstr(s)).collect();
    let loc = std::panic::Location::caller();
    send(
        vec![
            ("type", jstr("query")),
            ("sql", jstr(sql)),
            ("bindings", format!("[{}]", b.join(","))),
            ("time_ms", jnum(ms(dur))),
            ("file", jstr(loc.file())),
            ("line", loc.line().to_string()),
        ],
        Duration::from_secs(1),
        false,
    );
}

/// Record one HTTP request your app served.
pub fn request(method: &str, url: &str, status: u16, dur: Duration) {
    request_with(method, url, status, dur, false)
}

fn request_with(method: &str, url: &str, status: u16, dur: Duration, bg: bool) {
    send(
        vec![
            ("type", jstr("request")),
            ("method", jstr(method)),
            ("url", jstr(url)),
            ("request", jstr(url)),
            ("status", status.to_string()),
            ("time_ms", jnum(ms(dur))),
        ],
        Duration::from_secs(1),
        bg,
    );
}

// ---- errors ------------------------------------------------------------------------

/// Turn `Backtrace` text into Sentry frames, oldest first.
fn parse_frames(bt: &str) -> String {
    let mut fr: Vec<(String, String, u32)> = Vec::new();
    for line in bt.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("at ") {
            if let Some(last) = fr.last_mut() {
                let mut p = rest.rsplitn(3, ':'); // col, line, file
                let _col = p.next();
                last.2 = p.next().and_then(|l| l.parse().ok()).unwrap_or(0);
                last.1 = p.next().unwrap_or(rest).to_string();
            }
        } else if let Some((n, name)) = t.split_once(": ") {
            if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) {
                fr.push((name.to_string(), String::new(), 0));
            }
        }
    }
    let items: Vec<String> = fr
        .iter()
        .rev()
        .map(|(f, file, line)| {
            let app = !file.is_empty() && !file.contains("/rustc/") && !file.contains("/.cargo/") && !f.starts_with("std::") && !f.starts_with("core::");
            obj(&[("function", jstr(f)), ("filename", jstr(file)), ("lineno", line.to_string()), ("in_app", app.to_string())])
        })
        .collect();
    format!("[{}]", items.join(","))
}

fn event_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut id = String::new();
    for _ in 0..2 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        id.push_str(&format!("{:016x}", h.finish()));
    }
    id
}

fn post_event(typ: &str, value: &str, level: &str, frames: String) {
    let id = event_id();
    let ts = jnum(now_ms() / 1000.0);
    let ex = obj(&[("type", jstr(typ)), ("value", jstr(value)), ("stacktrace", obj(&[("frames", frames)]))]);
    let event = obj(&[
        ("event_id", jstr(&id)),
        ("timestamp", ts.clone()),
        ("platform", jstr("rust")),
        ("level", jstr(level)),
        ("environment", jstr(&environment())),
        ("server_name", jstr(&site())),
        ("exception", obj(&[("values", format!("[{ex}]"))])),
    ]);
    let body = format!("{}\n{{\"type\":\"event\"}}\n{event}\n", obj(&[("event_id", jstr(&id)), ("sent_at", ts)]));
    post_to(&env("DUMPS_HOST", "127.0.0.1"), &env("PADDOCK_TRACES_PORT", "4318"), "/api/1/envelope/", "/api/1/envelope/", "application/x-sentry-envelope", &body, Duration::from_secs(1));
}

/// Report an error (with this call's backtrace) to the Errors page.
pub fn capture_error(err: &dyn std::error::Error) {
    let bt = std::backtrace::Backtrace::force_capture().to_string();
    let typ = format!("{err:?}");
    let typ = typ.split(|c: char| !c.is_alphanumeric() && c != '_').next().unwrap_or("Error").to_string();
    post_event(&typ, &err.to_string(), "error", parse_frames(&bt));
}

/// Report every panic to the Errors page (then run the previous hook, so the usual message still prints).
pub fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
            s.to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "panic".to_string()
        };
        let bt = std::backtrace::Backtrace::force_capture().to_string();
        let _ = std::panic::catch_unwind(|| post_event("panic", &msg, "fatal", parse_frames(&bt)));
        prev(info);
    }));
}

// ---- tracing -----------------------------------------------------------------------

/// `tracing_subscriber::registry().with(paddock_client::TracingLayer)` shows every
/// event as a dump labelled `log:LEVEL` (posted from the background thread), or, with remote
/// ingest configured, POSTs it to `<url>/logs`.
#[cfg(feature = "tracing")]
pub struct TracingLayer;

#[cfg(feature = "tracing")]
#[derive(Default)]
struct Visit {
    message: String,
    fields: Vec<(String, String)>,
}

#[cfg(feature = "tracing")]
impl tracing::field::Visit for Visit {
    fn record_debug(&mut self, f: &tracing::field::Field, v: &dyn Debug) {
        if f.name() == "message" {
            self.message = format!("{v:?}");
        } else {
            self.fields.push((f.name().to_string(), jstr(&format!("{v:?}"))));
        }
    }
}

#[cfg(feature = "tracing")]
impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for TracingLayer {
    fn on_event(&self, ev: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        let mut v = Visit::default();
        ev.record(&mut v);
        let lvl = *ev.metadata().level();
        if remote().is_some() {
            let l = if lvl == tracing::Level::ERROR { "error" } else if lvl == tracing::Level::WARN { "warning" } else if lvl == tracing::Level::INFO { "info" } else { "debug" };
            let mut m = v.message.clone();
            for (k, x) in &v.fields {
                m.push_str(&format!(" {k}={}", x.trim_matches('"')));
            }
            return log_as(l, &m, Some(ev.metadata().target()), true);
        }
        let mut ctx: Vec<(&str, String)> = v.fields.iter().map(|(k, x)| (k.as_str(), x.clone())).collect();
        ctx.push(("target", jstr(ev.metadata().target())));
        let value = obj(&[("message", jstr(&v.message)), ("context", obj(&ctx))]);
        let color = if lvl <= tracing::Level::ERROR { "red" } else if lvl == tracing::Level::WARN { "orange" } else { "gray" };
        Dump::raw(value).label(&format!("log:{lvl}")).color(color).dispatch(true);
    }
}

// ---- tower / axum ------------------------------------------------------------------

/// `Router::new().layer(paddock_client::RequestLayer)` posts a `request` event per
/// request (from the background thread, so it never stalls the runtime).
#[cfg(feature = "axum")]
#[derive(Clone, Copy)]
pub struct RequestLayer;

#[cfg(feature = "axum")]
#[derive(Clone)]
pub struct RequestService<S>(S);

#[cfg(feature = "axum")]
impl<S> tower::Layer<S> for RequestLayer {
    type Service = RequestService<S>;
    fn layer(&self, inner: S) -> Self::Service {
        RequestService(inner)
    }
}

#[cfg(feature = "axum")]
impl<S, B, R> tower::Service<http::Request<B>> for RequestService<S>
where
    S: tower::Service<http::Request<B>, Response = http::Response<R>> + Clone + Send + 'static,
    S::Future: Send + 'static,
    B: Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = std::pin::Pin<Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut std::task::Context<'_>) -> std::task::Poll<Result<(), Self::Error>> {
        self.0.poll_ready(cx)
    }

    fn call(&mut self, req: http::Request<B>) -> Self::Future {
        let method = req.method().to_string();
        let url = req.uri().path_and_query().map(|p| p.as_str().to_string()).unwrap_or_else(|| req.uri().path().to_string());
        let clone = self.0.clone();
        let mut inner = std::mem::replace(&mut self.0, clone);
        let start = std::time::Instant::now();
        Box::pin(async move {
            let res = inner.call(req).await;
            let status = res.as_ref().map(|r| r.status().as_u16()).unwrap_or(500);
            request_with(&method, &url, status, start.elapsed(), true);
            res
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn escapes() {
        assert_eq!(jstr("a\"b\\c\n\u{1}é"), "\"a\\\"b\\\\c\\n\\u0001é\"");
    }

    #[test]
    fn frames_are_oldest_first() {
        let bt = "   0: app::inner\n             at ./src/a.rs:10:5\n   1: app::outer\n             at ./src/a.rs:20:9\n   2: std::rt::lang_start\n";
        let f = parse_frames(bt);
        assert!(f.starts_with("[{\"function\":\"std::rt::lang_start\""), "{f}");
        assert!(f.contains("\"function\":\"app::inner\",\"filename\":\"./src/a.rs\",\"lineno\":10,\"in_app\":true"), "{f}");
    }

    #[test]
    fn posts_valid_http_and_json() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port().to_string();
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut buf = vec![0u8; 4096];
            let n = s.read(&mut buf).unwrap();
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        post_raw("127.0.0.1", &port, "/", "application/json", &obj(&[("type", jstr("dump"))]), Duration::from_secs(1));
        let got = t.join().unwrap();
        assert!(got.starts_with("POST / HTTP/1.1\r\nHost: 127.0.0.1:"), "{got}");
        assert!(got.contains("Content-Length: 15\r\n") && got.ends_with("{\"type\":\"dump\"}"), "{got}");
    }

    #[test]
    fn dead_port_is_silent() {
        post_raw("127.0.0.1", "1", "/", "application/json", "{}", Duration::from_secs(1));
    }
}
