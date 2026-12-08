//! Browser console and JavaScript errors in the debug stream
//! (`paddock browser-logs on <site>`).
//!
//! The proxy adds a small script to the site's HTML pages and takes what it
//! sends on the same origin at [`PATH`]. Both happen only for a local request:
//! never for a shared site, the LAN, a box, or anything that came through
//! another proxy (a tunnel agent connects from 127.0.0.1, so the peer address
//! says nothing; its forwarding headers and the site's share switch do).
//!
//! What a page sends is untrusted: size capped, rate limited per site, and only
//! the named fields are copied into the event.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use http_body_util::{BodyExt, Limited};
use hyper::body::Body;
use hyper::{HeaderMap, Method, Response, StatusCode};
use serde_json::{json, Value};

use crate::proxy::ProxyBody;

pub const PATH: &str = "/__paddock/js";
const MARK: &str = "data-paddock-js";
const MAX_BYTES: usize = 16 * 1024;
const PER_MINUTE: u32 = 300;

const SCRIPT: &str = include_str!("jscapture.js");

pub fn enabled(site: &str) -> bool {
    let Ok(file) = paddock_core::debugbar::browser_logs_path(None) else {
        return false;
    };
    // ponytail: one small file read per page load / report; cache by mtime if it shows up.
    on_in(&file, site)
}

fn on_in(file: &PathBuf, site: &str) -> bool {
    paddock_core::debugbar::load(file).contains(site)
}

/// Came straight from a browser on this machine.
pub fn direct(h: &HeaderMap) -> bool {
    !h.keys().any(|k| {
        let k = k.as_str();
        k.starts_with("x-forwarded-")
            || matches!(
                k,
                "forwarded" | "x-real-ip" | "cf-connecting-ip" | "true-client-ip" | "via"
            )
    })
}

/// The report must come from the page itself.
fn same_origin(h: &HeaderMap) -> bool {
    let get = |n: &str| h.get(n).and_then(|v| v.to_str().ok());
    let (Some(origin), Some(host)) = (get("origin"), get("host")) else {
        return false;
    };
    origin
        .split_once("://")
        .is_some_and(|(_, o)| o.eq_ignore_ascii_case(host))
        && get("sec-fetch-site").is_none_or(|s| s == "same-origin")
}

fn allow(site: &str) -> bool {
    static SEEN: OnceLock<Mutex<HashMap<String, (Instant, u32)>>> = OnceLock::new();
    let mut m = SEEN
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let e = m.entry(site.into()).or_insert((Instant::now(), 0));
    if e.0.elapsed() >= Duration::from_secs(60) {
        *e = (Instant::now(), 0);
    }
    e.1 += 1;
    e.1 <= PER_MINUTE
}

/// The event for the debug stream: only these fields, each cut short.
fn event(site: &str, raw: &Value) -> Option<Value> {
    let text = |k: &str, max: usize| -> String {
        raw[k].as_str().unwrap_or("").chars().take(max).collect()
    };
    let level = match raw["level"].as_str()? {
        l @ ("log" | "info" | "warn" | "error" | "debug") => l,
        _ => return None,
    };
    let mut out = json!({
        "type": "js",
        "language": "javascript",
        "site": site,
        "level": level,
        "message": text("message", 4000),
        "url": text("url", 500),
    });
    for (k, max) in [("stack", 6000), ("source", 500)] {
        let v = text(k, max);
        if !v.is_empty() {
            out[k] = v.into();
        }
    }
    Some(out)
}

fn empty(status: StatusCode) -> Response<ProxyBody> {
    let mut r = Response::new(http_body_util::Empty::new().map_err(|e| match e {}).boxed());
    *r.status_mut() = status;
    r
}

/// `POST /__paddock/js`. The caller has already checked the request is local.
pub async fn receive<B>(
    site: &str,
    method: &Method,
    headers: &HeaderMap,
    body: B,
) -> Response<ProxyBody>
where
    B: Body,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    if *method != Method::POST || !same_origin(headers) {
        return empty(StatusCode::FORBIDDEN);
    }
    if !allow(site) {
        return empty(StatusCode::TOO_MANY_REQUESTS);
    }
    let Ok(bytes) = Limited::new(body, MAX_BYTES).collect().await else {
        return empty(StatusCode::PAYLOAD_TOO_LARGE);
    };
    let Some(ev) = serde_json::from_slice::<Value>(&bytes.to_bytes())
        .ok()
        .and_then(|raw| event(site, &raw))
    else {
        return empty(StatusCode::BAD_REQUEST);
    };
    if let Some(d) = crate::dumps::global() {
        d.push_remote(ev);
    }
    empty(StatusCode::NO_CONTENT)
}

/// Put the script first in `<head>`, so errors from later scripts are seen.
fn inject(body: &[u8]) -> Option<Vec<u8>> {
    if body.windows(MARK.len()).any(|w| w == MARK.as_bytes()) {
        return None;
    }
    let find = |tag: &[u8]| {
        body.windows(tag.len())
            .position(|w| w.eq_ignore_ascii_case(tag))
    };
    let at = match find(b"<head>").or_else(|| find(b"<head ")) {
        Some(i) => i + body[i..].iter().position(|b| *b == b'>')? + 1,
        None => find(b"</body>")?,
    };
    let tag = format!("<script {MARK}>{SCRIPT}</script>");
    let mut out = Vec::with_capacity(body.len() + tag.len());
    out.extend_from_slice(&body[..at]);
    out.extend_from_slice(tag.as_bytes());
    out.extend_from_slice(&body[at..]);
    Some(out)
}

/// Add the script, under the debug bar's rules for what may be rewritten.
pub async fn apply(resp: Response<ProxyBody>) -> Response<ProxyBody> {
    crate::debugbar::rewrite(resp, |body, _| inject(body)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hm(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, v.parse().unwrap());
        }
        h
    }

    #[test]
    fn tunnelled_and_cross_origin_requests_are_refused() {
        let ok = [("host", "shop.test"), ("origin", "https://shop.test")];
        assert!(direct(&hm(&ok)) && same_origin(&hm(&ok)));
        for h in [
            "x-forwarded-for",
            "x-forwarded-host",
            "cf-connecting-ip",
            "via",
        ] {
            assert!(!direct(&hm(&[(h, "1.2.3.4")])), "{h}");
        }
        assert!(!same_origin(&hm(&[
            ("host", "shop.test"),
            ("origin", "http://evil.test")
        ])));
        assert!(!same_origin(&hm(&[("host", "shop.test")])));
        assert!(!same_origin(&hm(&[
            ok[0],
            ok[1],
            ("sec-fetch-site", "cross-site")
        ])));
    }

    #[test]
    fn only_named_fields_reach_the_stream() {
        let ev = event(
            "shop",
            &json!({"level":"error","message":"x".repeat(9000),"type":"alert","pause":true,"site":"other"}),
        )
        .unwrap();
        assert_eq!(ev["type"], "js");
        assert_eq!(ev["site"], "shop");
        assert!(ev.get("pause").is_none());
        assert_eq!(ev["message"].as_str().unwrap().len(), 4000);
        assert!(event("shop", &json!({"level":"alert"})).is_none());
    }

    #[test]
    fn the_script_goes_first_in_head_once() {
        let out = inject(b"<html><HEAD data-x><script>a</script></head></html>").unwrap();
        let s = String::from_utf8(out.clone()).unwrap();
        assert!(
            s.starts_with("<html><HEAD data-x><script data-paddock-js>"),
            "{s}"
        );
        assert!(inject(&out).is_none());
        assert!(!SCRIPT.contains("</script"));
    }
}
