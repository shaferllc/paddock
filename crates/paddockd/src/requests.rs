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
        (Some(n), false) if n <= reqlog::BODY_CAP => match body.collect().await {
            Ok(c) => {
                let bytes = c.to_bytes();
                pre.body = bytes.to_vec();
                pre.body_complete = true;
                boxed_full(bytes)
            }
            Err(_) => boxed_full(Bytes::new()),
        },
        (None, false) => {
            pre.body_complete = true;
            body
        }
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
            msg(json!({"site": site, "capture": true, "persist": persist_on,
                "note": "in memory only; secrets are redacted in output unless --raw; a daemon restart turns capture off"}))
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
