//! `paddock requests` — per-site request capture and replay.
//!
//! Capture is OFF for every site until `paddock requests on <site>`; state lives
//! in memory (a daemon restart turns it off again). The proxy calls [`prepare`]
//! before handling a request on a capturing site and [`finish`] afterwards.
//! Buffers are bounded (see [`paddock_core::reqlog`]); persistence to disk is a
//! separate opt-in and only ever writes redacted entries.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::header::{HeaderName, HeaderValue};
use hyper::{Request, Response};
use paddock_core::ipc::Response as Ipc;
use paddock_core::reqlog::{self, Capture, Captured};
use serde_json::json;

use crate::proxy::ReqBody;
use crate::server::DaemonState;

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
/// Fast path: the proxy checks this before touching the lock, so a daemon with
/// capture off pays one relaxed atomic load per request.
static ANY: AtomicBool = AtomicBool::new(false);
/// Request bodies are only buffered while this is on (off by default: bodies
/// carry the most sensitive data and cost memory). Set from the viewer.
static BODIES: AtomicBool = AtomicBool::new(false);

struct State {
    cap: Capture,
    persist: std::collections::HashSet<String>,
}

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| {
        Mutex::new(State {
            cap: Capture::new(),
            persist: Default::default(),
        })
    })
}

/// Whether `site` is capturing.
pub fn enabled(site: &str) -> bool {
    ANY.load(Ordering::Relaxed) && state().lock().unwrap().cap.is_enabled(site)
}

/// What is known about a request before it runs.
pub struct Pre {
    method: String,
    host: String,
    target: String,
    https: bool,
    headers: reqlog::Headers,
    body: Vec<u8>,
    body_complete: bool,
    replay: bool,
}

fn headers_of(h: &hyper::HeaderMap) -> reqlog::Headers {
    h.iter()
        .take(reqlog::MAX_HEADERS)
        .map(|(k, v)| {
            (
                k.as_str().to_string(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect()
}

/// Only text-ish bodies are worth keeping (json, xml, forms, plain, js).
pub(crate) fn is_text(h: &hyper::HeaderMap) -> bool {
    let ct = h
        .get(hyper::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    ct.starts_with("text/")
        || ["json", "xml", "x-www-form-urlencoded", "javascript"]
            .iter()
            .any(|t| ct.contains(t))
}

fn boxed_full(b: Bytes) -> ReqBody {
    Full::new(b).map_err(|e| match e {}).boxed()
}

/// Snapshot the request, buffering its body when that is cheap and bounded
/// (declared `Content-Length` within the cap, or no body at all). Streamed or
/// oversized bodies are passed through untouched and flagged incomplete.
pub async fn prepare(req: Request<ReqBody>, host: &str, https: bool) -> (Request<ReqBody>, Pre) {
    let (parts, body) = req.into_parts();
    let len = parts
        .headers
        .get(hyper::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok());
    let chunked = parts.headers.contains_key(hyper::header::TRANSFER_ENCODING);
    let keep_body = BODIES.load(Ordering::Relaxed) && is_text(&parts.headers);
    let mut pre = Pre {
        method: parts.method.to_string(),
        host: host.to_string(),
        target: parts
            .uri
            .path_and_query()
            .map(|p| p.as_str().to_string())
            .unwrap_or_else(|| "/".into()),
        https,
        headers: headers_of(&parts.headers),
        body: Vec::new(),
        body_complete: false,
        replay: parts.headers.contains_key(reqlog::REPLAY_HEADER),
    };
    let body = match (len, chunked) {
        (Some(0) | None, false) => {
            pre.body_complete = true;
            body
        }
        _ if !keep_body => body,
        (Some(n), false) if n <= reqlog::BODY_CAP => match body.collect().await {
            Ok(c) => {
                let bytes = c.to_bytes();
                pre.body = bytes.to_vec();
                pre.body_complete = true;
                boxed_full(bytes)
            }
            Err(_) => boxed_full(Bytes::new()),
        },
        _ => body,
    };
    (Request::from_parts(parts, body), pre)
}

/// Record the finished exchange.
pub fn finish(site: &str, pre: Pre, resp: &Response<crate::proxy::ProxyBody>, took: Duration) {
    let c = Captured {
        id: 0,
        at_ms: now_ms(),
        method: pre.method,
        host: pre.host,
        target: pre.target,
        https: pre.https,
        req_headers: pre.headers,
        req_body: pre.body,
        body_complete: pre.body_complete,
        status: resp.status().as_u16(),
        resp_headers: headers_of(resp.headers()),
        duration_ms: took.as_millis() as u64,
        replay: pre.replay,
    };
    let mut st = state().lock().unwrap();
    if let Some(id) = st.cap.push(site, c) {
        if st.persist.contains(site) {
            if let Some(c) = st.cap.get(site, id) {
                persist(site, &c.view(false));
            }
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

const PERSIST_MAX_BYTES: u64 = 1024 * 1024;

/// Append one redacted entry to `~/.paddock/requests/<site>.ndjson` (0600). When the
/// file passes 1 MiB it is rotated to `.1` (one generation kept).
fn persist(site: &str, view: &reqlog::View) {
    if !site
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return;
    }
    let Ok(base) = paddock_core::paths::paddock_dir(None) else {
        return;
    };
    let dir = base.join("requests");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join(format!("{site}.ndjson"));
    if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > PERSIST_MAX_BYTES {
        let _ = std::fs::rename(&path, dir.join(format!("{site}.ndjson.1")));
    }
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    if let (Ok(mut f), Ok(line)) = (opts.open(&path), serde_json::to_string(view)) {
        let _ = writeln!(f, "{line}");
    }
}

fn msg(v: serde_json::Value) -> Ipc {
    Ipc::Message {
        text: v.to_string(),
    }
}

fn err(m: impl Into<String>) -> Ipc {
    Ipc::Error { message: m.into() }
}

pub async fn dispatch(
    state_: &DaemonState,
    action: &str,
    site: Option<String>,
    id: Option<u64>,
    limit: Option<usize>,
    raw: bool,
    persist_on: bool,
) -> Ipc {
    if action == "status" {
        let st = state().lock().unwrap();
        let sites: Vec<_> = st
            .cap
            .enabled_sites()
            .into_iter()
            .map(|s| {
                json!({"site": s, "captured": st.cap.len(&s), "persist": st.persist.contains(&s)})
            })
            .collect();
        return msg(json!({
            "sites": sites,
            "ring_cap": reqlog::RING_CAP,
            "body_cap_bytes": reqlog::BODY_CAP,
        }));
    }
    let Some(site) = site.map(|s| s.to_lowercase()) else {
        return err("a site name is required");
    };

    // Everything but `off`/`clear` needs a real site (so typos don't silently
    // "enable" nothing).
    if !matches!(action, "off" | "clear") {
        let known = state_
            .registry
            .lock()
            .await
            .site_infos()
            .iter()
            .any(|s| s.name == site);
        if !known {
            return err(format!("no site named `{site}` (see `paddock sites`)"));
        }
    }

    match action {
        "on" => {
            let mut st = state().lock().unwrap();
            if let Err(e) = st.cap.enable(&site) {
                return err(e);
            }
            if persist_on {
                st.persist.insert(site.clone());
            } else {
                st.persist.remove(&site);
            }
            ANY.store(true, Ordering::Relaxed);
            // The CLI is an explicit opt-in that also replays POSTs, so it keeps
            // text bodies (the /requests viewer toggles this too).
            BODIES.store(true, Ordering::Relaxed);
            msg(json!({"site": site, "capture": true, "persist": persist_on,
                "note": "in memory only; small text request bodies are kept; secrets are redacted in output unless --raw; a daemon restart turns capture off"}))
        }
        "off" => {
            let mut st = state().lock().unwrap();
            st.cap.disable(&site);
            st.persist.remove(&site);
            ANY.store(!st.cap.enabled_sites().is_empty(), Ordering::Relaxed);
            msg(json!({"site": site, "capture": false}))
        }
        "clear" => {
            state().lock().unwrap().cap.clear(&site);
            msg(json!({"site": site, "cleared": true}))
        }
        "list" => {
            let st = state().lock().unwrap();
            let rows: Vec<_> = st
                .cap
                .list(&site, limit.unwrap_or(20).min(reqlog::RING_CAP))
                .into_iter()
                .map(|c| c.view(raw))
                .collect();
            msg(json!({"site": site, "capture": st.cap.is_enabled(&site), "requests": rows}))
        }
        "show" => {
            let st = state().lock().unwrap();
            let found = match id {
                Some(id) => st.cap.get(&site, id),
                None => st.cap.list(&site, 1).into_iter().next(),
            };
            match found {
                Some(c) => msg(json!({"site": site, "request": c.view(raw)})),
                None => err(not_found(&site, id, st.cap.is_enabled(&site))),
            }
        }
        "replay" => replay(state_, &site, id, raw).await,
        other => err(format!("unknown requests action `{other}`")),
    }
}

fn not_found(site: &str, id: Option<u64>, on: bool) -> String {
    match (id, on) {
        (Some(id), _) => {
            format!("no captured request #{id} for `{site}` (it may have been evicted)")
        }
        (None, true) => format!("nothing captured yet for `{site}`"),
        (None, false) => format!("capture is off for `{site}`; run `paddock requests on {site}`"),
    }
}

async fn replay(state_: &DaemonState, site: &str, id: Option<u64>, raw: bool) -> Ipc {
    let original = {
        let st = state().lock().unwrap();
        let found = match id {
            Some(id) => st.cap.get(site, id),
            // Default: the newest request that isn't itself a replay.
            None => st
                .cap
                .list(site, reqlog::RING_CAP)
                .into_iter()
                .find(|c| !c.replay),
        };
        match found {
            Some(c) => c.clone(),
            None => return err(not_found(site, id, st.cap.is_enabled(site))),
        }
    };
    let rr = match reqlog::build_replay(&original) {
        Ok(r) => r,
        Err(e) => return err(e),
    };
    let mut b = Request::builder()
        .method(rr.method.as_str())
        .uri(&rr.target);
    b = b.header(hyper::header::HOST, rr.host.as_str());
    for (k, v) in &rr.headers {
        if let (Ok(k), Ok(v)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            b = b.header(k, v);
        }
    }
    if !rr.body.is_empty() {
        b = b.header(hyper::header::CONTENT_LENGTH, rr.body.len());
    }
    let req = match b.body(boxed_full(Bytes::from(rr.body.clone()))) {
        Ok(r) => r,
        Err(e) => return err(format!("could not build the replay request: {e}")),
    };

    let start = Instant::now();
    let fut = crate::proxy::handle_boxed(req, state_.registry.clone(), state_.http_port, rr.https);
    let resp = match tokio::time::timeout(Duration::from_secs(70), fut).await {
        Ok(Ok(r)) => r,
        Ok(Err(never)) => match never {},
        Err(_) => return err("replay timed out after 70s"),
    };
    let (parts, body) = resp.into_parts();
    let bytes = match tokio::time::timeout(Duration::from_secs(10), body.collect()).await {
        Ok(Ok(c)) => c.to_bytes(),
        _ => Bytes::new(),
    };
    let took = start.elapsed();
    let status = parts.status.as_u16();
    let (preview, truncated) = reqlog::preview(&bytes);
    let headers: reqlog::Headers = headers_of(&parts.headers)
        .into_iter()
        .map(|(k, v)| {
            if !raw && reqlog::is_secret_name(&k) {
                (k, reqlog::REDACTED.to_string())
            } else {
                (k, v)
            }
        })
        .collect();
    let ct = parts
        .headers
        .get(hyper::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let preview = if raw {
        preview
    } else {
        reqlog::redact_body(ct, &preview)
    };
    let d = reqlog::diff(&original, status, took.as_millis() as u64);
    msg(json!({
        "site": site,
        "original": original.view(raw),
        "replay": {
            "status": status,
            "headers": headers,
            "body_preview": preview,
            "body_bytes": bytes.len(),
            "body_truncated": truncated,
            "duration_ms": took.as_millis() as u64,
        },
        "diff": d,
    }))
}

// ---- viewer (served on the dumps listener) ----------------------------------------

pub const PAGE: &str = include_str!("requests.html");

pub fn handles(path: &str) -> bool {
    matches!(
        path,
        "/requests" | "/requests.json" | "/requests/ctl" | "/requests/replay"
    )
}

const MAX_LIST: usize = 1000;
const REPLAY_SNIPPET: usize = 4096;

fn sq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// `curl` for a (possibly redacted) view. Redacted values stay redacted.
fn curl_of(v: &reqlog::View) -> String {
    let mut out = format!(
        "curl -X {} {}",
        sq(&v.method),
        sq(&format!(
            "{}://{}{}",
            if v.https { "https" } else { "http" },
            v.host,
            v.target
        ))
    );
    for (k, val) in &v.request_headers {
        if !matches!(
            k.to_ascii_lowercase().as_str(),
            "host" | "content-length" | "accept-encoding"
        ) {
            out.push_str(&format!(" -H {}", sq(&format!("{k}: {val}"))));
        }
    }
    if !v.request_body.is_empty() {
        out.push_str(&format!(" --data-raw {}", sq(&v.request_body)));
    }
    out
}

fn jreply(v: serde_json::Value) -> Response<crate::dumps::DumpsBody> {
    crate::tinker::reply(hyper::StatusCode::OK, "application/json", &v.to_string())
}

fn list_json(after: u64, site: Option<&str>) -> serde_json::Value {
    let names = crate::tinker::site_names();
    let st = state().lock().unwrap();
    let mut rows: Vec<(u64, serde_json::Value)> = Vec::new();
    for s in st.cap.enabled_sites() {
        if site.is_some_and(|f| f != s) {
            continue;
        }
        for c in st
            .cap
            .list(&s, reqlog::RING_CAP)
            .into_iter()
            .take_while(|c| c.id > after)
        {
            let size = reqlog::header(&c.resp_headers, "content-length")
                .parse::<u64>()
                .ok();
            rows.push((
                c.id,
                json!({"id": c.id, "site": s, "environment": "local", "at_ms": c.at_ms, "method": c.method,
                    "host": c.host, "target": reqlog::redact_target(&c.target), "status": c.status,
                    "duration_ms": c.duration_ms, "size": size, "replay": c.replay}),
            ));
        }
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.0));
    rows.truncate(MAX_LIST);
    let sites: Vec<_> = names
        .into_iter()
        .map(|n| json!({"name": n, "on": st.cap.is_enabled(&n), "count": st.cap.len(&n)}))
        .collect();
    json!({"sites": sites, "bodies": BODIES.load(Ordering::Relaxed), "ring_cap": reqlog::RING_CAP,
        "body_cap_bytes": reqlog::BODY_CAP, "rows": rows.into_iter().map(|r| r.1).collect::<Vec<_>>()})
}

/// Read-only feed for the request timeline: the newest captured requests across sites
/// (targets redacted like the list view).
pub(crate) fn timeline_rows(limit: usize) -> Vec<crate::timeline::CapRow> {
    let st = state().lock().unwrap();
    let mut rows: Vec<_> = st
        .cap
        .enabled_sites()
        .iter()
        .flat_map(|s| {
            st.cap
                .list(s, limit)
                .into_iter()
                .filter(|c| !c.replay)
                .map(move |c| crate::timeline::CapRow {
                    site: s.clone(),
                    id: c.id,
                    end_ms: c.at_ms,
                    dur_ms: c.duration_ms,
                    method: c.method.clone(),
                    target: reqlog::redact_target(&c.target),
                    status: c.status,
                })
        })
        .collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.end_ms));
    rows.truncate(limit);
    rows
}

pub async fn handle(req: Request<hyper::body::Incoming>) -> Response<crate::dumps::DumpsBody> {
    use hyper::{Method, StatusCode};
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
    match (&method, path.as_str()) {
        (&Method::GET, "/requests") => {
            crate::tinker::reply(StatusCode::OK, "text/html; charset=utf-8", PAGE)
        }
        (&Method::GET, "/requests.json") => {
            let site = q("site").map(|s| s.to_lowercase());
            let Some(id) = q("id").and_then(|v| v.parse::<u64>().ok()) else {
                let after = q("after").and_then(|v| v.parse().ok()).unwrap_or(0);
                return jreply(list_json(after, site.as_deref()));
            };
            // Unredacted output is the one read that needs the token.
            let raw = q("raw").as_deref() == Some("1");
            if raw && !token {
                return plain(StatusCode::FORBIDDEN, "forbidden");
            }
            let st = state().lock().unwrap();
            match site.as_deref().and_then(|s| st.cap.get(s, id)) {
                Some(c) => {
                    let v = c.view(raw);
                    let curl = curl_of(&v);
                    jreply(json!({"request": v, "curl": curl}))
                }
                None => plain(StatusCode::NOT_FOUND, "not found"),
            }
        }
        (&Method::POST, "/requests/ctl" | "/requests/replay") => {
            if !token {
                return plain(StatusCode::FORBIDDEN, "forbidden");
            }
            let Ok(raw) = http_body_util::Limited::new(req.into_body(), 4096)
                .collect()
                .await
                .map(|c| c.to_bytes())
            else {
                return plain(StatusCode::BAD_REQUEST, "bad body");
            };
            let v: serde_json::Value = serde_json::from_slice(&raw).unwrap_or_default();
            let site = v["site"].as_str().unwrap_or("").to_lowercase();
            jreply(if path == "/requests/replay" {
                replay_local(&site, v["id"].as_u64()).await
            } else {
                ctl(
                    v["action"].as_str().unwrap_or(""),
                    &site,
                    v["on"].as_bool().unwrap_or(false),
                )
            })
        }
        _ => plain(StatusCode::NOT_FOUND, "not found"),
    }
}

fn ctl(action: &str, site: &str, on: bool) -> serde_json::Value {
    if action == "bodies" {
        BODIES.store(on, Ordering::Relaxed);
        return json!({"ok": true});
    }
    if !crate::tinker::site_names().iter().any(|n| n == site) {
        return json!({"ok": false, "error": format!("no site named `{site}`")});
    }
    let mut st = state().lock().unwrap();
    match action {
        "on" => {
            if let Err(e) = st.cap.enable(site) {
                return json!({"ok": false, "error": e});
            }
            ANY.store(true, Ordering::Relaxed);
        }
        "off" => {
            st.cap.disable(site);
            st.persist.remove(site);
            ANY.store(!st.cap.enabled_sites().is_empty(), Ordering::Relaxed);
        }
        "clear" => st.cap.clear(site),
        _ => return json!({"ok": false, "error": "unknown action"}),
    }
    json!({"ok": true})
}

/// Replay a captured request to this daemon's own proxy, as the site's own
/// configured host (never the captured Host header), so it can only reach a
/// local site.
async fn replay_local(site: &str, id: Option<u64>) -> serde_json::Value {
    let fail = |m: String| json!({"ok": false, "error": m});
    let Some(id) = id else {
        return fail("missing id".into());
    };
    let original = match state().lock().unwrap().cap.get(site, id) {
        Some(c) => c.clone(),
        None => return fail("that request is gone".into()),
    };
    let rr = match reqlog::build_replay(&original) {
        Ok(r) => r,
        Err(e) => return fail(format!("{e} (turn on body capture first to replay POSTs)")),
    };
    let host = {
        let Ok(p) = paddock_core::paths::local_config(None) else {
            return fail("no config".into());
        };
        let Ok(cfg) = paddock_core::config::LocalConfig::load(&p) else {
            return fail("no config".into());
        };
        match paddock_core::sites::resolve(&cfg)
            .into_iter()
            .find(|s| s.name == site)
        {
            Some(s) => s.host(),
            None => return fail(format!("no site named `{site}`")),
        }
    };
    let mut b = Request::builder()
        .method(rr.method.as_str())
        .uri(&rr.target)
        .header("host", &host);
    for (k, v) in &rr.headers {
        if let (Ok(k), Ok(v)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            b = b.header(k, v);
        }
    }
    let Ok(req) = b.body(Full::new(Bytes::from(rr.body))) else {
        return fail("couldn't build the request".into());
    };
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], crate::webhooks::http_port()));
    let start = Instant::now();
    let run = async {
        let io = hyper_util::rt::TokioIo::new(tokio::net::TcpStream::connect(addr).await?);
        let (mut tx, conn) = hyper::client::conn::http1::handshake(io).await?;
        tokio::spawn(conn);
        let resp = tx.send_request(req).await?;
        let status = resp.status().as_u16();
        let mut body = resp.into_body();
        let mut buf = Vec::new();
        while let Some(f) = body.frame().await {
            if let Some(d) = f?.data_ref() {
                if crate::webhooks::push_capped(&mut buf, d, REPLAY_SNIPPET) {
                    break;
                }
            }
        }
        anyhow::Ok((status, String::from_utf8_lossy(&buf).into_owned()))
    };
    match tokio::time::timeout(Duration::from_secs(15), run).await {
        Err(_) => fail("timed out".into()),
        Ok(Err(e)) => fail(format!("{e}")),
        Ok(Ok((status, body))) => json!({"ok": true, "status": status, "body": body,
            "duration_ms": start.elapsed().as_millis() as u64, "original_status": original.status}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::StatusCode;

    fn req(site_len: Option<usize>, body: &'static [u8]) -> Request<ReqBody> {
        let mut b = Request::builder()
            .method("POST")
            .uri("/login?token=abc")
            .header("authorization", "Bearer s3cret")
            .header("content-type", "application/json");
        if let Some(n) = site_len {
            b = b.header("content-length", n);
        }
        b.body(boxed_full(Bytes::from_static(body))).unwrap()
    }

    fn resp(code: u16) -> Response<crate::proxy::ProxyBody> {
        Response::builder()
            .status(StatusCode::from_u16(code).unwrap())
            .header("set-cookie", "sid=1")
            .body(
                Full::new(Bytes::new())
                    .map_err(|e: std::convert::Infallible| match e {})
                    .boxed(),
            )
            .unwrap()
    }

    #[tokio::test]
    async fn off_by_default_then_captures_body_and_restores_it() {
        assert!(!enabled("req-test-a"));
        state().lock().unwrap().cap.enable("req-test-a").unwrap();
        ANY.store(true, Ordering::Relaxed);
        assert!(enabled("req-test-a"));
        BODIES.store(true, Ordering::Relaxed);

        let body = br#"{"password":"hunter2"}"#;
        let (r, pre) = prepare(req(Some(body.len()), body), "a.test", true).await;
        // The downstream handler still sees the full body.
        let seen = r.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&seen[..], body);
        finish("req-test-a", pre, &resp(201), Duration::from_millis(7));

        let st = state().lock().unwrap();
        let c = st.cap.list("req-test-a", 1)[0];
        assert_eq!((c.status, c.duration_ms, c.body_complete), (201, 7, true));
        let v = c.view(false);
        assert!(!v.request_body.contains("hunter2"));
        assert!(!format!("{:?}", v.request_headers).contains("s3cret"));
        assert!(c.view(true).request_body.contains("hunter2"));
        BODIES.store(false, Ordering::Relaxed);
    }

    #[tokio::test]
    async fn bodies_are_skipped_unless_enabled() {
        let body = br#"{"a":1}"#;
        let (r, pre) = prepare(req(Some(body.len()), body), "c.test", false).await;
        assert!(pre.body.is_empty() && !pre.body_complete);
        // Still passes through untouched.
        assert_eq!(&r.into_body().collect().await.unwrap().to_bytes()[..], body);
    }

    #[test]
    fn curl_quotes_and_follows_redaction() {
        let c = Captured {
            id: 1,
            at_ms: 0,
            method: "POST".into(),
            host: "a.test".into(),
            target: "/x?token=abc&q=it's".into(),
            https: true,
            req_headers: vec![
                ("Authorization".into(), "Bearer s3".into()),
                ("Host".into(), "a.test".into()),
                ("Content-Type".into(), "application/json".into()),
            ],
            req_body: br#"{"k":"it's"}"#.to_vec(),
            body_complete: true,
            status: 200,
            resp_headers: vec![],
            duration_ms: 1,
            replay: false,
        };
        let safe = curl_of(&c.view(false));
        assert!(!safe.contains("s3") && !safe.contains("abc"), "{safe}");
        let raw = curl_of(&c.view(true));
        assert!(
            raw.starts_with("curl -X 'POST' 'https://a.test/x?token=abc&q=it'\\''s'"),
            "{raw}"
        );
        assert!(raw.contains("-H 'Authorization: Bearer s3'") && !raw.contains("Host:"));
        assert!(raw.contains("--data-raw '{\"k\":\"it'\\''s\"}'"), "{raw}");
    }

    #[tokio::test]
    async fn oversized_or_streamed_bodies_are_not_buffered() {
        state().lock().unwrap().cap.enable("req-test-b").unwrap();
        let (_, pre) = prepare(req(Some(reqlog::BODY_CAP + 1), b"x"), "b.test", false).await;
        assert!(!pre.body_complete && pre.body.is_empty());
        let (_, pre) = prepare(
            Request::builder()
                .header("transfer-encoding", "chunked")
                .body(boxed_full(Bytes::new()))
                .unwrap(),
            "b.test",
            false,
        )
        .await;
        assert!(!pre.body_complete);
    }
}
