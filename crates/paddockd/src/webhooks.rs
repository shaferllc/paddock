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
//! * **Real sites (opt-in)** — `POST /webhooks/replay` may instead carry `env`
//!   (`staging`, `production`, a name) with the site's configured link or an explicit `url`.
//!   That is a different animal from a local replay, so it is gated hard: the host must be
//!   typed back (`confirm_host`), cookies, authorization and forwarding headers are always
//!   dropped, signature headers only with `keep_signatures` (or a re-sign secret), private and
//!   loopback addresses are refused (resolve once, connect to that address), at most
//!   [`REMOTE_PER_MIN`] a minute, `preview` returns the exact request without sending, and one
//!   audit line (no header values, query or body) goes to the daemon log.
//! * **Viewer** — `GET /webhooks`, `GET /webhooks.json[?id=N|hook=&q=&full=1]`,
//!   `POST /webhooks/verify` and `POST /webhooks/replay` on the dumps listener
//!   (9912), guarded like Web Tinker: `Host`/`Origin` must be our own loopback
//!   page, and verify/replay also need the daemon's secret token. Replay only
//!   ever connects to this daemon's own proxy port, with `Host: <site>.<tld>`
//!   for a known site; it may carry an edited method/headers/body.
//!
//! Signature checks (Stripe `Stripe-Signature`, GitHub `X-Hub-Signature-256`)
//! take the signing secret from the request that asks for them. The secret is
//! never stored, logged, or echoed back; HMAC comparison is constant-time
//! (`ring::hmac::verify`).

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
/// Replays to real sites per minute (each is a real side effect on someone's server).
const REMOTE_PER_MIN: usize = 10;
static REMOTE_WINDOW: crate::envtarget::Window = crate::envtarget::Window::new();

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

    /// Newest first, optionally one hook and/or containing `q`; `full` gives
    /// the whole capture (headers + body) instead of the summary.
    pub fn list(&self, hook: Option<&str>, q: Option<&str>, full: bool) -> Vec<Value> {
        self.ring
            .iter()
            .rev()
            .filter(|c| hook.is_none_or(|h| c.hook == h) && q.is_none_or(|q| c.matches(q)))
            .map(|c| if full { detail(c) } else { summary(c) })
            .collect()
    }
}

fn summary(c: &Capture) -> Value {
    json!({
        "id": c.id, "hook": c.hook, "method": c.method, "path": c.path, "query": c.query,
        "received_at": c.received_ms, "body_len": c.body.len(), "truncated": c.truncated,
        "sig": detect_scheme(&c.headers),
        "environment": env_of(&c.headers),
    })
}

/// A sender (a staging app firing its own webhook, a replay script) may label a capture with
/// `X-Paddock-Env`; everything else is `local`.
fn env_of(h: &[(String, String)]) -> String {
    let v = h
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("x-paddock-env"))
        .map_or("", |(_, v)| v.as_str());
    paddock_core::ingest::normalize_env(v)
}

/// Case-insensitive substring test on bytes; `needle` must already be lowercase.
fn contains_ci(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty()
        || hay.windows(needle.len()).any(|w| {
            w.iter()
                .zip(needle)
                .all(|(a, b)| a.to_ascii_lowercase() == *b)
        })
}

impl Capture {
    /// Does `q` (any case) appear in the hook, method, path, query, headers or body?
    fn matches(&self, q: &str) -> bool {
        let q = q.to_ascii_lowercase();
        let q = q.as_bytes();
        [self.hook.as_str(), &self.method, &self.path, &self.query]
            .iter()
            .any(|f| contains_ci(f.as_bytes(), q))
            || self
                .headers
                .iter()
                .any(|(k, v)| contains_ci(k.as_bytes(), q) || contains_ci(v.as_bytes(), q))
            || contains_ci(&self.body, q)
    }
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

// ---- signatures ---------------------------------------------------------------------

/// How far a Stripe timestamp may be from now before we call it stale (Stripe's default).
const STRIPE_TOLERANCE: u64 = 300;
const MAX_SECRET: usize = 512;

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Valid,
    /// Signature is right but the timestamp is outside the tolerance (seconds off).
    Stale(i64),
    Invalid(String),
}

impl Verdict {
    fn json(&self) -> Value {
        match self {
            Verdict::Valid => {
                json!({"status": "valid", "detail": "The signature matches this body."})
            }
            Verdict::Stale(age) => json!({"status": "stale", "detail": format!(
                "The signature matches, but its timestamp is {}s {} (Stripe rejects anything over {}s).",
                age.abs(), if *age >= 0 { "old" } else { "in the future" }, STRIPE_TOLERANCE)}),
            Verdict::Invalid(why) => json!({"status": "invalid", "detail": why}),
        }
    }
}

fn hmac_key(secret: &[u8]) -> ring::hmac::Key {
    ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret)
}

fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 || !s.is_ascii() {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// Which provider signed this capture, going by its headers.
fn detect_scheme(h: &[(String, String)]) -> Option<&'static str> {
    let has = |n: &str| h.iter().any(|(k, _)| k.eq_ignore_ascii_case(n));
    if has("stripe-signature") {
        Some("stripe")
    } else if has("x-hub-signature-256") {
        Some("github")
    } else {
        None
    }
}

fn header<'a>(h: &'a [(String, String)], name: &str) -> Option<&'a str> {
    h.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// `sha256=<hex hmac of the body>`, the value of `X-Hub-Signature-256`.
pub fn sign_github(secret: &[u8], body: &[u8]) -> String {
    format!(
        "sha256={}",
        to_hex(ring::hmac::sign(&hmac_key(secret), body).as_ref())
    )
}

pub fn verify_github(secret: &[u8], body: &[u8], header: &str) -> Verdict {
    let Some(hex) = header.trim().strip_prefix("sha256=") else {
        return Verdict::Invalid("the header isn't `sha256=<hex>`".into());
    };
    let Some(sig) = from_hex(hex.trim()) else {
        return Verdict::Invalid("the signature isn't valid hex".into());
    };
    match ring::hmac::verify(&hmac_key(secret), body, &sig) {
        Ok(()) => Verdict::Valid,
        Err(_) => Verdict::Invalid("no match: wrong secret, or the body was changed".into()),
    }
}

/// `t=<unix>,v1=<hex hmac of "<t>.<body>">`, the value of `Stripe-Signature`.
pub fn sign_stripe(secret: &[u8], body: &[u8], t: u64) -> String {
    let mut msg = format!("{t}.").into_bytes();
    msg.extend_from_slice(body);
    format!(
        "t={t},v1={}",
        to_hex(ring::hmac::sign(&hmac_key(secret), &msg).as_ref())
    )
}

pub fn verify_stripe(secret: &[u8], body: &[u8], header: &str, now: u64) -> Verdict {
    let (mut t, mut sigs) = (None, Vec::new());
    for part in header.split(',') {
        match part.trim().split_once('=') {
            Some(("t", v)) => t = v.trim().parse::<u64>().ok(),
            Some(("v1", v)) => sigs.extend(from_hex(v.trim())),
            _ => {}
        }
    }
    let Some(t) = t else {
        return Verdict::Invalid("the header has no `t=` timestamp".into());
    };
    if sigs.is_empty() {
        return Verdict::Invalid("the header has no usable `v1=` signature".into());
    }
    let mut msg = format!("{t}.").into_bytes();
    msg.extend_from_slice(body);
    let key = hmac_key(secret);
    if !sigs
        .iter()
        .any(|s| ring::hmac::verify(&key, &msg, s).is_ok())
    {
        return Verdict::Invalid("no match: wrong secret, or the body was changed".into());
    }
    let age = now as i64 - t as i64;
    if age.unsigned_abs() > STRIPE_TOLERANCE {
        Verdict::Stale(age)
    } else {
        Verdict::Valid
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Check capture `c` against `secret`. `scheme` forces a provider; `None` goes by the headers.
fn verify(c: &Capture, secret: &str, scheme: Option<&str>) -> Value {
    let fail = |m: &str| json!({"ok": false, "error": m});
    if secret.is_empty() || secret.len() > MAX_SECRET {
        return fail("paste the signing secret first");
    }
    if c.truncated {
        return fail("the body was truncated at capture, so its signature can't be checked");
    }
    let Some(scheme) = scheme.or_else(|| detect_scheme(&c.headers)) else {
        return fail("no Stripe-Signature or X-Hub-Signature-256 header on this request");
    };
    let (name, check): (&str, fn(&[u8], &[u8], &str, u64) -> Verdict) = match scheme {
        "stripe" => ("Stripe-Signature", verify_stripe),
        "github" => ("X-Hub-Signature-256", |s, b, h, _| verify_github(s, b, h)),
        _ => return fail("unknown scheme"),
    };
    let Some(h) = header(&c.headers, name) else {
        return fail(&format!("no {name} header on this request"));
    };
    let mut v = check(secret.as_bytes(), &c.body, h, unix_now()).json();
    v["ok"] = json!(true);
    v["scheme"] = json!(scheme);
    v
}

/// Replace the signature header(s) in `h` with a fresh signature of `body`.
/// Returns the scheme that was re-signed, `None` if the request wasn't signed.
fn resign(
    h: &mut [(String, String)],
    body: &[u8],
    secret: &[u8],
    now: u64,
) -> Option<&'static str> {
    let scheme = detect_scheme(h)?;
    for (k, v) in h.iter_mut() {
        if scheme == "stripe" && k.eq_ignore_ascii_case("stripe-signature") {
            *v = sign_stripe(secret, body, now);
        } else if scheme == "github" && k.eq_ignore_ascii_case("x-hub-signature-256") {
            *v = sign_github(secret, body);
        }
    }
    Some(scheme)
}

// ---- pure helpers ----------------------------------------------------------------

/// Value of `key` in a raw query string, percent-decoded.
fn query_param(q: &str, key: &str) -> Option<String> {
    q.split('&').find_map(|p| {
        let (k, v) = p.split_once('=')?;
        (k == key).then(|| {
            percent_encoding::percent_decode_str(&v.replace('+', " "))
                .decode_utf8_lossy()
                .into_owned()
        })
    })
}

/// 1..=64 chars of `[A-Za-z0-9_-]`.
pub fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= MAX_NAME
        && n.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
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
    s[..paddock_core::floor_char_boundary(s, max)].to_string()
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
pub(crate) fn replay_headers(h: &[(String, String)]) -> Vec<(String, String)> {
    const DROP: [&str; 11] = [
        "host",
        "content-length",
        "connection",
        "transfer-encoding",
        "keep-alive",
        "upgrade",
        "te",
        "trailer",
        "expect",
        "accept-encoding",
        "x-paddock-tinker",
    ];
    h.iter()
        .filter(|(k, _)| {
            let k = k.to_ascii_lowercase();
            !DROP.contains(&k.as_str()) && !k.starts_with("proxy-")
        })
        .cloned()
        .collect()
}

/// Headers a real site never receives from a replay, signatures aside: credentials of the capture's
/// own session, and hop or proxy detail about the machine that captured it.
fn drop_remote(k: &str) -> bool {
    const DROP: [&str; 14] = [
        "cookie",
        "set-cookie",
        "authorization",
        "proxy-authorization",
        "forwarded",
        "x-real-ip",
        "true-client-ip",
        "via",
        "x-api-key",
        "x-auth-token",
        "x-csrf-token",
        "x-xsrf-token",
        "x-amzn-trace-id",
        "x-request-start",
    ];
    DROP.contains(&k)
        || k.starts_with("x-forwarded-")
        || k.starts_with("x-paddock-")
        || k.starts_with("cf-")
        || k.starts_with("proxy-")
}

fn is_signature(k: &str) -> bool {
    k.contains("signature") || k.contains("hmac")
}

/// `replay_headers`, then what a real site must not get: `(kept, names dropped)`.
pub(crate) fn remote_headers(
    h: &[(String, String)],
    keep_signatures: bool,
) -> (Vec<(String, String)>, Vec<String>) {
    let (mut kept, mut dropped) = (vec![], vec![]);
    for (k, v) in h {
        let low = k.to_ascii_lowercase();
        if drop_remote(&low) || (is_signature(&low) && !keep_signatures) {
            dropped.push(low);
        } else {
            kept.push((k.clone(), v.clone()));
        }
    }
    (kept, dropped)
}

/// What the user asked for beyond a local replay.
struct RemoteOpts {
    env: String,
    url: Option<String>,
    confirm_host: String,
    keep_signatures: bool,
    preview: bool,
}

impl RemoteOpts {
    /// `Some` when the request names a real target (an environment other than local, or a URL).
    fn from_json(v: &Value) -> Option<RemoteOpts> {
        let env = v["env"].as_str().unwrap_or("").trim().to_lowercase();
        let url = v["url"]
            .as_str()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(str::to_string);
        if url.is_none() && (env.is_empty() || env == "local") {
            return None;
        }
        Some(RemoteOpts {
            env,
            url,
            confirm_host: v["confirm_host"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_lowercase(),
            keep_signatures: v["keep_signatures"].as_bool() == Some(true),
            preview: v["preview"].as_bool() == Some(true),
        })
    }
}

/// Everything that will go on the wire to a real site; the preview and the send both use this.
struct Prepared {
    r: crate::envtarget::Resolved,
    method: Method,
    /// Path and query.
    target: String,
    headers: Vec<(String, String)>,
    dropped: Vec<String>,
    body: Vec<u8>,
}

impl Prepared {
    fn built(&self) -> crate::apiclient::Built {
        let t = &self.r.t;
        let default = if t.https { 443 } else { 80 };
        crate::apiclient::Built {
            site: "remote".into(),
            https: t.https,
            host: if t.port == default {
                t.host.clone()
            } else {
                format!("{}:{}", t.host, t.port)
            },
            remote: Some((t.host.clone(), t.port)),
            allow_private: false,
            method: self.method.to_string(),
            target: self.target.clone(),
            headers: self.headers.clone(),
            body: self.body.clone(),
        }
    }

    /// The exact request, for the page and `--preview`. Values go through the secret mask; the
    /// query string stays (it is part of the request) but never reaches a log.
    fn preview(&self) -> Value {
        let b = self.built();
        let body = String::from_utf8_lossy(&self.body);
        json!({
            "env": self.r.env, "method": self.method.as_str(), "url": b.url(), "host": self.r.t.host,
            "headers": self.headers.iter().map(|(k, v)| json!([k, crate::exceptions::mask(&clamp(v, 200))])).collect::<Vec<_>>(),
            "dropped": self.dropped,
            "body": body.chars().take(8192).collect::<String>(), "body_len": self.body.len(),
            "binary": std::str::from_utf8(&self.body).is_err(),
            "confirm": self.r.t.host,
        })
    }
}

/// Checks that need no network: target, path, method, headers. The confirmation is checked by the caller.
fn prepare_remote(
    c: &Capture,
    site: &str,
    path: Option<&str>,
    edit: Edit,
    o: &RemoteOpts,
) -> Result<Prepared, String> {
    let r = crate::envtarget::resolve(site, &o.env, o.url.as_deref())?;
    let target = match path {
        Some(p) if !valid_replay_path(p) => return Err("invalid path".into()),
        Some(p) => p.to_string(),
        // The capture's own path is whatever the sender used (`/h/<name>/..`): never guess it for a real site.
        None if r.t.path != "/" => r.t.path.clone(),
        None => return Err(format!("say which path on {} to send to (--path /webhooks/stripe); a real site is never sent the capture's own path by default", r.t.host)),
    };
    if !valid_replay_path(&target) {
        return Err("invalid path".into());
    }
    let method_name = edit
        .method
        .as_deref()
        .unwrap_or(&c.method)
        .to_ascii_uppercase();
    if !["GET", "POST", "PUT", "PATCH", "DELETE"].contains(&method_name.as_str()) {
        return Err("method must be GET, POST, PUT, PATCH or DELETE".into());
    }
    let method =
        Method::from_bytes(method_name.as_bytes()).map_err(|_| "bad method".to_string())?;
    let body = edit.body.unwrap_or_else(|| c.body.clone());
    if body.len() > MAX_BODY {
        return Err("the edited body is over 1 MB".into());
    }
    let mut headers = replay_headers(edit.headers.as_deref().unwrap_or(&c.headers));
    let mut resigned = false;
    if let Some(secret) = edit.resign.as_deref().filter(|s| s.len() <= MAX_SECRET) {
        resigned = resign(&mut headers, &body, secret.as_bytes(), unix_now()).is_some();
    }
    // A re-sign secret is an explicit request for a signature.
    let (headers, dropped) = remote_headers(&headers, o.keep_signatures || resigned);
    Ok(Prepared {
        r,
        method,
        target,
        headers,
        dropped,
        body,
    })
}

/// A replay path override: absolute path (+query) on the local site, nothing else.
pub(crate) fn valid_replay_path(p: &str) -> bool {
    p.starts_with('/')
        && !p.starts_with("//")
        && p.len() <= MAX_PATH + MAX_QUERY
        && p.bytes().all(|b| b.is_ascii_graphic())
        && p.parse::<hyper::Uri>()
            .is_ok_and(|u| u.authority().is_none())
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
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        // Over the cap: drop the connection rather than queue it.
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            continue;
        };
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
        .map(|(k, v)| {
            (
                k.as_str().to_string(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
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
    matches!(
        path,
        "/webhooks"
            | "/webhooks.json"
            | "/webhooks/replay"
            | "/webhooks/verify"
            | "/webhooks/catalog.json"
            | "/webhooks/trigger"
    )
}

pub async fn handle(req: Request<Incoming>) -> Response<DumpsBody> {
    let hdr = |n: &str| {
        req.headers()
            .get(n)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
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
            let query = req.uri().query().unwrap_or("");
            let id = query_param(query, "id").and_then(|v| v.parse::<u64>().ok());
            let hook = query_param(query, "hook").filter(|h| !h.is_empty());
            let q = query_param(query, "q")
                .filter(|q| !q.is_empty())
                .map(|q| clamp(&q, 200));
            let full = query_param(query, "full").is_some_and(|v| v == "1");
            let s = store().lock().unwrap();
            let body = match id {
                Some(id) => match s.get(id) {
                    Some(c) => detail(&c),
                    None => return plain(StatusCode::NOT_FOUND, "not found"),
                },
                None => Value::Array(s.list(hook.as_deref(), q.as_deref(), full)),
            };
            crate::tinker::reply(StatusCode::OK, "application/json", &body.to_string())
        }
        (&Method::GET, "/webhooks/catalog.json") => crate::tinker::reply(
            StatusCode::OK,
            "application/json",
            &crate::webhook_samples::list().to_string(),
        ),
        (&Method::POST, "/webhooks/replay" | "/webhooks/verify" | "/webhooks/trigger") => {
            if !crate::tinker::token_ok(hdr("x-paddock-tinker").as_deref()) {
                return plain(StatusCode::FORBIDDEN, "forbidden");
            }
            // An edited body rides inside JSON, so allow for its escaping.
            let Ok(raw) = Limited::new(req.into_body(), 4 * MAX_BODY)
                .collect()
                .await
                .map(|c| c.to_bytes())
            else {
                return jreply(json!({"ok": false, "error": "bad body"}));
            };
            let v: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
            if path == "/webhooks/trigger" {
                return jreply(trigger(&v).await);
            }
            let Some(id) = v["id"].as_u64() else {
                return jreply(json!({"ok": false, "error": "missing id"}));
            };
            if path == "/webhooks/verify" {
                let Some(c) = store().lock().unwrap().get(id) else {
                    return jreply(json!({"ok": false, "error": "that capture is gone"}));
                };
                return jreply(verify(
                    &c,
                    v["secret"].as_str().unwrap_or(""),
                    v["scheme"].as_str(),
                ));
            }
            jreply(
                replay(
                    id,
                    v["site"].as_str().unwrap_or(""),
                    v["path"].as_str(),
                    Edit::from_json(&v),
                    RemoteOpts::from_json(&v),
                )
                .await,
            )
        }
        _ => plain(StatusCode::NOT_FOUND, "not found"),
    }
}

fn jreply(v: Value) -> Response<DumpsBody> {
    crate::tinker::reply(StatusCode::OK, "application/json", &v.to_string())
}

/// Send a catalog sample (signed with the request's secret, if any) to a local site.
async fn trigger(v: &Value) -> Value {
    let fail = |m: &str| json!({"ok": false, "error": m});
    let secret = v["secret"].as_str().unwrap_or("");
    if secret.len() > MAX_SECRET {
        return fail("that secret is too long");
    }
    let path = v["path"]
        .as_str()
        .filter(|p| !p.is_empty())
        .unwrap_or("/webhook");
    if !valid_replay_path(path) {
        return fail("invalid path");
    }
    let now = unix_now();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos() as u64);
    let Some((headers, body)) = crate::webhook_samples::build(
        v["provider"].as_str().unwrap_or(""),
        v["event"].as_str().unwrap_or(""),
        secret,
        (now << 20) ^ nanos,
        now,
    ) else {
        return fail("unknown provider or event (see /webhooks/catalog.json)");
    };
    let mut out = send_local(
        v["site"].as_str().unwrap_or(""),
        Method::POST,
        path,
        headers,
        body,
    )
    .await;
    out["signed"] = json!(!secret.is_empty());
    out
}

/// What the user changed before replaying. Everything optional.
#[derive(Default)]
struct Edit {
    method: Option<String>,
    headers: Option<Vec<(String, String)>>,
    body: Option<Vec<u8>>,
    /// Signing secret: recompute the signature header for the final body.
    resign: Option<String>,
}

impl Edit {
    fn from_json(v: &Value) -> Edit {
        Edit {
            method: v["method"].as_str().map(str::to_string),
            headers: v["headers"].as_array().map(|a| {
                a.iter()
                    .take(MAX_HEADERS)
                    .filter_map(|p| {
                        Some((
                            clamp(p[0].as_str()?, MAX_HEADER_NAME),
                            clamp(p[1].as_str()?, MAX_HEADER_VALUE),
                        ))
                    })
                    .collect()
            }),
            body: v["body"].as_str().map(|b| b.as_bytes().to_vec()),
            resign: v["resign_secret"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        }
    }
}

/// Forward capture `id` (with `edit` applied) to the local site `site`; never to any other target.
async fn replay(
    id: u64,
    site: &str,
    path: Option<&str>,
    edit: Edit,
    remote: Option<RemoteOpts>,
) -> Value {
    let fail = |m: String| json!({"ok": false, "error": m});
    let Some(c) = store().lock().unwrap().get(id) else {
        return fail("that capture is gone".into());
    };
    if let Some(o) = remote {
        return replay_remote(&c, site, path, edit, &o).await;
    }
    let target = match path {
        Some(p) if !valid_replay_path(p) => return fail("invalid path".into()),
        Some(p) => p.to_string(),
        None if c.query.is_empty() => c.path.clone(),
        None => format!("{}?{}", c.path, c.query),
    };
    let method_name = edit
        .method
        .as_deref()
        .unwrap_or(&c.method)
        .to_ascii_uppercase();
    if edit.method.is_some()
        && !["GET", "POST", "PUT", "PATCH", "DELETE"].contains(&method_name.as_str())
    {
        return fail("method must be GET, POST, PUT, PATCH or DELETE".into());
    }
    let (Ok(method), true) = (
        Method::from_bytes(method_name.as_bytes()),
        valid_replay_path(&target),
    ) else {
        return fail("capture has an unreplayable method or path".into());
    };
    let body = edit.body.unwrap_or_else(|| c.body.clone());
    if body.len() > MAX_BODY {
        return fail("the edited body is over 1 MB".into());
    }
    let mut headers = replay_headers(edit.headers.as_deref().unwrap_or(&c.headers));
    let mut resigned = None;
    if let Some(secret) = edit.resign.as_deref().filter(|s| s.len() <= MAX_SECRET) {
        resigned = resign(&mut headers, &body, secret.as_bytes(), unix_now());
    }
    let mut out = send_local(site, method, &target, headers, body).await;
    out["resigned"] = json!(resigned);
    out
}

/// Replay to a real staging or production site. See the module docs for the rules.
async fn replay_remote(
    c: &Capture,
    site: &str,
    path: Option<&str>,
    edit: Edit,
    o: &RemoteOpts,
) -> Value {
    let fail = |m: String| json!({"ok": false, "error": m});
    let p = match prepare_remote(c, site, path, edit, o) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    if o.preview {
        return json!({"ok": true, "preview": p.preview()});
    }
    let origin = p.r.t.origin();
    if o.confirm_host != p.r.t.host {
        return fail(format!(
            "to send this to a real site, confirm its host: type {} (--confirm-host {})",
            p.r.t.host, p.r.t.host
        ));
    }
    if !REMOTE_WINDOW.allow(REMOTE_PER_MIN, Duration::from_secs(60)) {
        return fail(format!(
            "at most {REMOTE_PER_MIN} replays to real sites a minute; wait a little"
        ));
    }
    let shown_path = p.target.split('?').next().unwrap_or("/").to_string();
    let res = crate::apiclient::exchange(&p.built()).await;
    let detail = |outcome: &str| {
        format!(
            "capture={} method={} path={shown_path} {outcome} headers_sent={} headers_dropped={}",
            c.id,
            p.method,
            p.headers.len(),
            p.dropped.len()
        )
    };
    match res {
        Ok(r) => {
            crate::envtarget::audit(
                "webhook-replay",
                &p.r.env,
                &origin,
                &detail(&format!("status={}", r.status)),
            );
            let mut snippet = Vec::new();
            push_capped(&mut snippet, &r.body, REPLAY_SNIPPET);
            // What a real server answered is not ours to show raw.
            let body = crate::exceptions::mask(&String::from_utf8_lossy(&snippet));
            json!({"ok": true, "status": r.status, "body": body, "to": format!("{origin}{shown_path}"), "env": p.r.env})
        }
        Err(e) => {
            crate::envtarget::audit("webhook-replay", &p.r.env, &origin, &detail("status=error"));
            let e = if e.contains("private, loopback or link-local") {
                format!("{} resolves to a private, loopback or link-local address; real-site replay refuses those. Replay to the local site instead.", p.r.t.host)
            } else {
                e
            };
            fail(e)
        }
    }
}

/// The site's `<name>.<tld>` host, for a site this machine knows.
fn site_host(site: &str) -> Result<String, String> {
    let p = paddock_core::paths::local_config(None).map_err(|_| "no config".to_string())?;
    let cfg = paddock_core::config::LocalConfig::load(&p).map_err(|_| "no config".to_string())?;
    paddock_core::sites::resolve(&cfg)
        .into_iter()
        .find(|s| s.name == site)
        .map(|s| s.host())
        .ok_or_else(|| format!("no site named `{site}`"))
}

/// Send one request to local site `site` through this daemon's own proxy, the
/// only destination replay and trigger ever use.
async fn send_local(
    site: &str,
    method: Method,
    target: &str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
) -> Value {
    let fail = |m: String| json!({"ok": false, "error": m});
    let host = match site_host(site) {
        Ok(h) => h,
        Err(e) => return fail(e),
    };
    let target = target.to_string();
    let mut rb = Request::builder()
        .method(method)
        .uri(&target)
        .header("host", &host);
    for (k, v) in headers {
        if let (Ok(k), Ok(v)) = (
            hyper::header::HeaderName::from_bytes(k.as_bytes()),
            hyper::header::HeaderValue::from_str(&v),
        ) {
            rb = rb.header(k, v);
        }
    }
    let Ok(req) = rb.body(Full::new(Bytes::from(body))) else {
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
        Ok(Ok((status, body))) => {
            json!({"ok": true, "status": status, "body": body, "to": format!("{host}{target}")})
        }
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
        for bad in [
            "/",
            "/h",
            "/h/",
            "/h//x",
            "/webhooks",
            "/dumps/stream",
            "/health",
            "/hx/y",
            "/h/a b",
        ] {
            assert_eq!(parse_target(bad), None, "{bad}");
        }
    }

    #[test]
    fn ring_keeps_the_newest_200() {
        let mut s = Store::default();
        for _ in 0..250 {
            s.insert(cap("a", 10)).unwrap();
        }
        let l = s.list(None, None, false);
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
        let c = build(
            "a",
            "POST",
            &big,
            &big,
            vec![(big.clone(), big.clone()); 500],
            vec![],
            false,
        );
        assert!(c.path.len() <= MAX_PATH && c.query.len() <= MAX_QUERY);
        assert_eq!(c.headers.len(), MAX_HEADERS);
        assert!(
            c.headers[0].0.len() <= MAX_HEADER_NAME && c.headers[0].1.len() <= MAX_HEADER_VALUE
        );
    }

    #[test]
    fn replay_drops_hop_by_hop_and_secret_headers() {
        let h = |k: &str| (k.to_string(), "v".to_string());
        let out = replay_headers(&[
            h("Host"),
            h("Content-Length"),
            h("X-Paddock-Tinker"),
            h("Proxy-Authorization"),
            h("Stripe-Signature"),
            h("content-type"),
        ]);
        let names: Vec<&str> = out.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, ["Stripe-Signature", "content-type"]);
    }

    fn opts(env: &str, url: Option<&str>, confirm: &str) -> RemoteOpts {
        RemoteOpts {
            env: env.into(),
            url: url.map(str::to_string),
            confirm_host: confirm.into(),
            keep_signatures: false,
            preview: false,
        }
    }

    fn hooked() -> Capture {
        let h = |k: &str, v: &str| (k.to_string(), v.to_string());
        build(
            "stripe",
            "POST",
            "/",
            "",
            vec![
                h("Host", "x.test"),
                h("Content-Type", "application/json"),
                h("Cookie", "session=SECRETCOOKIE"),
                h("Authorization", "Bearer SECRETBEARER"),
                h("X-Forwarded-For", "1.2.3.4"),
                h("X-Paddock-Env", "staging"),
                h("CF-Connecting-IP", "1.2.3.4"),
                h("Stripe-Signature", "t=1,v1=abcdef0123456789"),
                h("X-Custom", "keep me"),
            ],
            br#"{"id":"evt_1"}"#.to_vec(),
            false,
        )
    }

    #[test]
    fn a_real_site_never_gets_cookies_credentials_or_forwarding_headers() {
        let c = hooked();
        let names = |v: &[(String, String)]| {
            v.iter()
                .map(|(k, _)| k.to_ascii_lowercase())
                .collect::<Vec<_>>()
        };
        let (kept, dropped) = remote_headers(&replay_headers(&c.headers), false);
        assert_eq!(
            names(&kept),
            ["content-type", "x-custom"],
            "signatures are off by default: {kept:?}"
        );
        for d in [
            "cookie",
            "authorization",
            "x-forwarded-for",
            "x-paddock-env",
            "cf-connecting-ip",
            "stripe-signature",
        ] {
            assert!(dropped.iter().any(|x| x == d), "{d} in {dropped:?}");
        }
        let (kept, _) = remote_headers(&replay_headers(&c.headers), true);
        assert_eq!(
            names(&kept),
            ["content-type", "stripe-signature", "x-custom"]
        );
        for sig in [
            "X-Hub-Signature-256",
            "X-Shopify-Hmac-Sha256",
            "Svix-Signature",
            "Webhook-Signature",
        ] {
            assert!(
                remote_headers(&[(sig.into(), "v".into())], false)
                    .0
                    .is_empty(),
                "{sig}"
            );
        }
    }

    #[test]
    fn the_preview_is_the_request_that_would_be_sent() {
        let c = hooked();
        let mut o = opts(
            "prod",
            Some("https://Shop.Example.com:8443/hooks/stripe?k=1"),
            "",
        );
        o.keep_signatures = true;
        let p = prepare_remote(&c, "", None, Edit::default(), &o).unwrap();
        let v = p.preview();
        assert_eq!(
            (v["env"].as_str(), v["method"].as_str(), v["host"].as_str()),
            (Some("production"), Some("POST"), Some("shop.example.com"))
        );
        assert_eq!(v["url"], "https://shop.example.com:8443/hooks/stripe?k=1");
        assert_eq!(v["body"], r#"{"id":"evt_1"}"#);
        assert!(!v.to_string().contains("SECRET"), "{v}");
        assert!(v["dropped"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d == "cookie"));
        // What the preview lists is what the sender gets.
        let b = p.built();
        assert!(
            !b.allow_private
                && b.remote == Some(("shop.example.com".into(), 8443))
                && b.host == "shop.example.com:8443"
        );
        assert_eq!(b.headers.len(), v["headers"].as_array().unwrap().len());
    }

    #[test]
    fn real_site_replay_refusals_need_no_network() {
        let c = hooked();
        let no = |o: RemoteOpts, path: Option<&str>| {
            prepare_remote(&c, "", path, Edit::default(), &o)
                .err()
                .unwrap()
        };
        assert!(no(
            opts("staging", Some("http://127.0.0.1:9/x"), ""),
            Some("/x")
        )
        .contains("local"));
        assert!(no(opts("staging", Some("http://demo.test/x"), ""), Some("/x")).contains("local"));
        assert!(no(
            opts("local", Some("https://shop.example.com/x"), ""),
            Some("/x")
        )
        .contains("environment"));
        assert!(no(
            opts("staging", Some("https://u:p@shop.example.com/x"), ""),
            Some("/x")
        )
        .contains("user:password"));
        assert!(
            no(opts("staging", Some("https://shop.example.com/"), ""), None).contains("--path"),
            "never the capture's own path by default"
        );
        assert!(no(
            opts("staging", Some("https://shop.example.com/"), ""),
            Some("//evil.example.com")
        )
        .contains("invalid"));
        assert!(no(opts("staging", None, ""), Some("/x")).contains("site"));
        let ok = prepare_remote(
            &c,
            "",
            Some("/"),
            Edit::default(),
            &opts("staging", Some("https://shop.example.com/"), ""),
        )
        .unwrap();
        assert_eq!(ok.target, "/", "an explicit path wins, even /");
        let e = Edit {
            method: Some("TRACE".into()),
            ..Edit::default()
        };
        assert!(prepare_remote(
            &c,
            "",
            Some("/x"),
            e,
            &opts("staging", Some("https://shop.example.com/"), "")
        )
        .is_err());
        assert!(
            RemoteOpts::from_json(&json!({"env": "local"})).is_none()
                && RemoteOpts::from_json(&json!({"site": "x"})).is_none()
        );
        assert!(
            RemoteOpts::from_json(&json!({"env": "staging"})).is_some()
                && RemoteOpts::from_json(&json!({"url": "https://a.example.com"})).is_some()
        );
    }

    #[tokio::test]
    async fn sending_needs_the_typed_host_and_never_reaches_a_private_address() {
        let c = hooked();
        let go = |confirm: &str, url: &str| {
            let o = opts("staging", Some(url), confirm);
            let c = c.clone();
            async move { replay_remote(&c, "", Some("/hook"), Edit::default(), &o).await }
        };
        for wrong in [
            "",
            "other.example.com",
            "https://shop.example.com",
            "shop.example.com:8443",
        ] {
            let r = go(wrong, "https://shop.example.com/").await;
            assert!(
                r["error"].as_str().unwrap().contains("confirm its host"),
                "{wrong:?}: {r}"
            );
        }
        // Even with the right words, a name that is not a public address is refused before connecting.
        for ip in ["10.0.0.5", "169.254.169.254"] {
            let r = go(ip, &format!("http://{ip}/")).await;
            assert!(
                r["error"]
                    .as_str()
                    .unwrap()
                    .contains("private, loopback or link-local"),
                "{r}"
            );
        }
        // A preview sends nothing and needs no confirmation.
        let mut o = opts("staging", Some("https://shop.example.com/hook"), "");
        o.preview = true;
        assert_eq!(
            replay_remote(&c, "", None, Edit::default(), &o).await["preview"]["confirm"],
            "shop.example.com"
        );
    }

    #[tokio::test]
    async fn on_the_wire_the_stripped_headers_are_gone() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let got = tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = s.read(&mut buf).await.unwrap();
            let _ = s
                .write_all(
                    b"HTTP/1.1 202 Accepted\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok",
                )
                .await;
            String::from_utf8_lossy(&buf[..n]).to_lowercase()
        });
        let p = prepare_remote(
            &hooked(),
            "",
            Some("/hook?x=1"),
            Edit::default(),
            &opts("staging", Some("http://shop.example.com/"), ""),
        )
        .unwrap();
        // The test redirects the connection to its own listener; the Host header and the headers stay as built.
        let mut b = p.built();
        b.remote = Some(("127.0.0.1".into(), port));
        b.allow_private = true;
        let r = crate::apiclient::exchange(&b).await.unwrap();
        let wire = got.await.unwrap();
        assert_eq!(r.status, 202);
        assert!(
            wire.starts_with("post /hook?x=1 http/1.1")
                && wire.contains("host: shop.example.com\r\n"),
            "{wire}"
        );
        for gone in [
            "cookie",
            "secretcookie",
            "authorization",
            "secretbearer",
            "x-forwarded-for",
            "x-paddock",
            "cf-connecting-ip",
            "stripe-signature",
        ] {
            assert!(!wire.contains(gone), "{gone} leaked: {wire}");
        }
        assert!(
            wire.contains("x-custom: keep me")
                && wire.contains("content-type: application/json")
                && wire.contains(r#"{"id":"evt_1"}"#),
            "{wire}"
        );
    }

    #[test]
    fn replay_paths_stay_on_the_local_site() {
        assert!(valid_replay_path("/api/stripe?x=1"));
        for bad in [
            "http://evil.example/x",
            "//evil.example/x",
            "x",
            "/a b",
            "/a\r\nHost: x",
            "",
        ] {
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

    // ---- signatures: known vectors ----

    #[test]
    fn hmac_matches_rfc_4231_case_2() {
        let sig = ring::hmac::sign(&hmac_key(b"Jefe"), b"what do ya want for nothing?");
        assert_eq!(
            to_hex(sig.as_ref()),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    // The documented example for X-Hub-Signature-256.
    const GH_SECRET: &[u8] = b"It's a Secret to Everybody";
    const GH_BODY: &[u8] = b"Hello, World!";
    const GH_SIG: &str = "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";

    #[test]
    fn github_signatures() {
        assert_eq!(sign_github(GH_SECRET, GH_BODY), GH_SIG);
        assert_eq!(verify_github(GH_SECRET, GH_BODY, GH_SIG), Verdict::Valid);
        assert!(matches!(
            verify_github(b"wrong", GH_BODY, GH_SIG),
            Verdict::Invalid(_)
        ));
        assert!(matches!(
            verify_github(GH_SECRET, b"Hello, World?", GH_SIG),
            Verdict::Invalid(_)
        ));
        for bad in [
            "",
            "sha256=",
            "sha256=zz",
            "sha1=757107ea",
            GH_SIG.trim_start_matches("sha256="),
        ] {
            assert!(
                matches!(verify_github(GH_SECRET, GH_BODY, bad), Verdict::Invalid(_)),
                "{bad:?}"
            );
        }
        // A truncated signature must not pass.
        assert!(matches!(
            verify_github(GH_SECRET, GH_BODY, &GH_SIG[..GH_SIG.len() - 2]),
            Verdict::Invalid(_)
        ));
    }

    // Computed independently:
    //   printf '1700000000.{"id":"evt_1"}' | openssl dgst -sha256 -hmac 'whsec_test_secret'
    const ST_SECRET: &[u8] = b"whsec_test_secret";
    const ST_BODY: &[u8] = br#"{"id":"evt_1"}"#;
    const ST_T: u64 = 1_700_000_000;
    const ST_V1: &str = "248a374f50f943a28b0f6ab50faf9a7e7e29b710fa26df9fb1618b9bf8ea9c9a";

    #[test]
    fn stripe_signatures() {
        let header = format!("t={ST_T},v1={ST_V1}");
        assert_eq!(sign_stripe(ST_SECRET, ST_BODY, ST_T), header);
        assert_eq!(
            verify_stripe(ST_SECRET, ST_BODY, &header, ST_T + 10),
            Verdict::Valid
        );
        // Other schemes are ignored and any v1 may match.
        let multi = format!("t={ST_T},v0=abcd,v1=00,v1={ST_V1}");
        assert_eq!(
            verify_stripe(ST_SECRET, ST_BODY, &multi, ST_T),
            Verdict::Valid
        );
        assert_eq!(
            verify_stripe(ST_SECRET, ST_BODY, &header, ST_T + 301),
            Verdict::Stale(301)
        );
        assert_eq!(
            verify_stripe(ST_SECRET, ST_BODY, &header, ST_T - 400),
            Verdict::Stale(-400)
        );
        assert!(matches!(
            verify_stripe(b"whsec_other", ST_BODY, &header, ST_T),
            Verdict::Invalid(_)
        ));
        assert!(matches!(
            verify_stripe(ST_SECRET, b"{}", &header, ST_T),
            Verdict::Invalid(_)
        ));
        // The timestamp is part of what is signed.
        let moved = format!("t={},v1={ST_V1}", ST_T + 1);
        assert!(matches!(
            verify_stripe(ST_SECRET, ST_BODY, &moved, ST_T),
            Verdict::Invalid(_)
        ));
        let only_v1 = format!("v1={ST_V1}");
        for bad in [
            "",
            "v1=00",
            only_v1.as_str(),
            "t=abc,v1=00",
            "t=1700000000",
            "t=1700000000,v1=xyz",
        ] {
            assert!(
                matches!(
                    verify_stripe(ST_SECRET, ST_BODY, bad, ST_T),
                    Verdict::Invalid(_)
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn verify_uses_headers_and_hides_the_secret() {
        let h = |k: &str, v: &str| (k.to_string(), v.to_string());
        let mut c = build(
            "hook",
            "POST",
            "/",
            "",
            vec![h("X-Hub-Signature-256", GH_SIG)],
            GH_BODY.to_vec(),
            false,
        );
        let v = verify(&c, "It's a Secret to Everybody", None);
        assert_eq!(
            (v["ok"].clone(), v["status"].clone(), v["scheme"].clone()),
            (json!(true), json!("valid"), json!("github"))
        );
        let bad = verify(&c, "nope", None);
        assert_eq!(bad["status"], "invalid");
        assert!(!bad.to_string().contains("nope"));
        assert_eq!(verify(&c, "", None)["ok"], false);
        assert_eq!(verify(&c, "x", Some("stripe"))["ok"], false); // no Stripe-Signature header
        c.truncated = true;
        assert_eq!(verify(&c, "x", None)["ok"], false);
        assert_eq!(
            detect_scheme(&[h("stripe-signature", "t=1")]),
            Some("stripe")
        );
        assert_eq!(detect_scheme(&[h("content-type", "x")]), None);
    }

    #[test]
    fn resigning_follows_an_edited_body() {
        let h = |k: &str, v: &str| (k.to_string(), v.to_string());
        let mut hs = vec![
            h("Content-Type", "application/json"),
            h("Stripe-Signature", "t=1,v1=00"),
        ];
        assert_eq!(
            resign(&mut hs, b"{\"edited\":1}", ST_SECRET, ST_T),
            Some("stripe")
        );
        assert_eq!(
            verify_stripe(ST_SECRET, b"{\"edited\":1}", &hs[1].1, ST_T),
            Verdict::Valid
        );
        let mut gh = vec![h("x-hub-signature-256", "sha256=00")];
        assert_eq!(resign(&mut gh, GH_BODY, GH_SECRET, 0), Some("github"));
        assert_eq!(gh[0].1, GH_SIG);
        assert_eq!(resign(&mut [h("a", "b")], b"", b"s", 0), None);
    }

    #[test]
    fn search_and_filters() {
        let h = |k: &str, v: &str| (k.to_string(), v.to_string());
        let mut s = Store::default();
        s.insert(build(
            "stripe",
            "POST",
            "/a",
            "x=1",
            vec![h("X-Thing", "Hello")],
            br#"{"type":"charge.SUCCEEDED"}"#.to_vec(),
            false,
        ))
        .unwrap();
        s.insert(build(
            "other",
            "POST",
            "/b",
            "",
            vec![],
            b"push".to_vec(),
            false,
        ))
        .unwrap();
        assert_eq!(s.list(None, None, false).len(), 2);
        assert_eq!(s.list(Some("other"), None, false).len(), 1);
        assert_eq!(s.list(None, Some("charge.succeeded"), false).len(), 1); // body, any case
        assert_eq!(s.list(None, Some("HELLO"), false).len(), 1); // header value
        assert_eq!(s.list(None, Some("/b"), false).len(), 1); // path
        assert_eq!(s.list(None, Some("nothing"), false).len(), 0);
        assert!(s.list(Some("stripe"), Some("charge"), true)[0]["body"].is_string());
        assert_eq!(
            query_param("a=1&q=he%20llo+x&full=1", "q").as_deref(),
            Some("he llo x")
        );
        assert_eq!(query_param("a=1", "q"), None);
    }
}
