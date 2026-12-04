//! Request capture for `paddock requests`: a bounded per-site ring buffer of
//! proxied requests, secret redaction, and the pure logic that turns a captured
//! request back into a replayable one.
//!
//! Raw values are kept in memory only (replay needs the real `Authorization`
//! header); everything shown or persisted goes through [`Captured::view`], which
//! redacts unless the caller explicitly opts in to raw.

use std::collections::{HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Requests kept per site; the oldest is evicted past this.
pub const RING_CAP: usize = 500;
/// Largest request body stored. Bigger or unknown-length bodies are not captured.
pub const BODY_CAP: usize = 64 * 1024;
/// Header count / value-length bounds, so a hostile client can't inflate an entry.
pub const MAX_HEADERS: usize = 64;
pub const MAX_HEADER_VALUE: usize = 4096;
/// Sites that may have capture on at once.
pub const MAX_SITES: usize = 32;
/// Body bytes returned in a replay preview.
pub const PREVIEW_CAP: usize = 8 * 1024;

pub const REDACTED: &str = "[REDACTED]";
pub const REPLAY_HEADER: &str = "x-paddock-replay";

/// Whether a header / query / JSON-field name looks like it carries a secret.
pub fn is_secret_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    const EXACT: &[&str] = &[
        "authorization",
        "proxy-authorization",
        "cookie",
        "set-cookie",
        "x-api-key",
        "x-csrf-token",
        "x-xsrf-token",
    ];
    const FRAGMENTS: &[&str] = &[
        "token",
        "secret",
        "password",
        "passwd",
        "api_key",
        "api-key",
        "apikey",
        "auth",
        "credential",
        "private_key",
        "signature",
        "session",
        "jwt",
        "cookie",
    ];
    EXACT.contains(&n.as_str()) || FRAGMENTS.iter().any(|f| n.contains(f))
}

/// Redact secret-looking `k=v` pairs in a query string / urlencoded body.
pub fn redact_pairs(s: &str) -> String {
    s.split('&')
        .map(|pair| match pair.split_once('=') {
            Some((k, _)) if is_secret_name(&percent_decode_lossy(k)) => {
                format!("{k}={REDACTED}")
            }
            _ => pair.to_string(),
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn percent_decode_lossy(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 3 <= b.len() {
            if let Some(v) = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Redact the query of a request target (`/path?a=1&token=x`).
pub fn redact_target(target: &str) -> String {
    match target.split_once('?') {
        Some((p, q)) => format!("{p}?{}", redact_pairs(q)),
        None => target.to_string(),
    }
}

fn redact_json(v: &mut Value) {
    match v {
        Value::Object(m) => {
            for (k, val) in m.iter_mut() {
                if is_secret_name(k) {
                    *val = Value::String(REDACTED.into());
                } else {
                    redact_json(val);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(redact_json),
        _ => {}
    }
}

/// Redact a body given its content type. JSON by field name, urlencoded forms by
/// key; anything else is returned as-is (it is opaque, and capped in size).
pub fn redact_body(content_type: &str, body: &str) -> String {
    let ct = content_type.to_ascii_lowercase();
    if ct.contains("json") {
        if let Ok(mut v) = serde_json::from_str::<Value>(body) {
            redact_json(&mut v);
            return v.to_string();
        }
        // Unparseable "JSON" (e.g. truncated): don't risk leaking it.
        return REDACTED.into();
    }
    if ct.contains("x-www-form-urlencoded") {
        return redact_pairs(body);
    }
    body.to_string()
}

pub type Headers = Vec<(String, String)>;

pub fn header<'a>(h: &'a Headers, name: &str) -> &'a str {
    h.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
        .unwrap_or("")
}

/// One proxied request, raw. Never serialised directly — see [`Captured::view`].
#[derive(Debug, Clone)]
pub struct Captured {
    pub id: u64,
    pub at_ms: u64,
    pub method: String,
    /// Host header without the port.
    pub host: String,
    /// Path and query as sent.
    pub target: String,
    pub https: bool,
    pub req_headers: Headers,
    pub req_body: Vec<u8>,
    /// False when the body was too large / of unknown length and was skipped.
    pub body_complete: bool,
    pub status: u16,
    pub resp_headers: Headers,
    pub duration_ms: u64,
    /// True when this request was itself a replay (`X-Paddock-Replay`).
    pub replay: bool,
}

/// A request as shown to users: redacted unless `raw` was asked for.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct View {
    pub id: u64,
    pub at_ms: u64,
    pub method: String,
    pub host: String,
    pub target: String,
    pub https: bool,
    pub request_headers: Headers,
    pub request_body: String,
    pub body_bytes: usize,
    pub body_complete: bool,
    pub status: u16,
    pub response_headers: Headers,
    pub duration_ms: u64,
    pub replay: bool,
    /// Whether secrets were masked in this view.
    pub redacted: bool,
}

impl Captured {
    pub fn view(&self, raw: bool) -> View {
        let scrub = |h: &Headers| -> Headers {
            h.iter()
                .map(|(k, v)| {
                    if !raw && is_secret_name(k) {
                        (k.clone(), REDACTED.to_string())
                    } else {
                        (k.clone(), v.clone())
                    }
                })
                .collect()
        };
        let text = String::from_utf8_lossy(&self.req_body).into_owned();
        let ct = header(&self.req_headers, "content-type");
        let body = if raw { text } else { redact_body(ct, &text) };
        View {
            id: self.id,
            at_ms: self.at_ms,
            method: self.method.clone(),
            host: self.host.clone(),
            target: if raw {
                self.target.clone()
            } else {
                redact_target(&self.target)
            },
            https: self.https,
            request_headers: scrub(&self.req_headers),
            request_body: body,
            body_bytes: self.req_body.len(),
            body_complete: self.body_complete,
            status: self.status,
            response_headers: scrub(&self.resp_headers),
            duration_ms: self.duration_ms,
            replay: self.replay,
            redacted: !raw,
        }
    }

    /// Bound a freshly built entry (header count and value sizes).
    pub fn bounded(mut self) -> Self {
        for h in [&mut self.req_headers, &mut self.resp_headers] {
            h.truncate(MAX_HEADERS);
            for (_, v) in h.iter_mut() {
                if v.len() > MAX_HEADER_VALUE {
                    let mut cut = MAX_HEADER_VALUE;
                    while !v.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    v.truncate(cut);
                }
            }
        }
        self.req_body.truncate(BODY_CAP);
        self
    }
}

/// Per-site bounded buffers, plus which sites are capturing at all.
#[derive(Debug, Default)]
pub struct Capture {
    enabled: HashSet<String>,
    rings: HashMap<String, VecDeque<Captured>>,
    next_id: u64,
}

impl Capture {
    pub fn new() -> Self {
        Capture {
            next_id: 1,
            ..Default::default()
        }
    }

    pub fn is_enabled(&self, site: &str) -> bool {
        self.enabled.contains(site)
    }

    pub fn enabled_sites(&self) -> Vec<String> {
        let mut v: Vec<String> = self.enabled.iter().cloned().collect();
        v.sort();
        v
    }

    pub fn enable(&mut self, site: &str) -> Result<(), String> {
        if !self.enabled.contains(site) && self.enabled.len() >= MAX_SITES {
            return Err(format!("capture is limited to {MAX_SITES} sites at once"));
        }
        self.enabled.insert(site.to_string());
        Ok(())
    }

    /// Turn capture off and discard the buffer (captured secrets don't linger).
    pub fn disable(&mut self, site: &str) {
        self.enabled.remove(site);
        self.rings.remove(site);
    }

    pub fn clear(&mut self, site: &str) {
        self.rings.remove(site);
    }

    /// Store `c` if `site` is capturing; returns the assigned id.
    pub fn push(&mut self, site: &str, mut c: Captured) -> Option<u64> {
        if !self.enabled.contains(site) {
            return None;
        }
        if self.next_id == 0 {
            self.next_id = 1;
        }
        c.id = self.next_id;
        self.next_id += 1;
        let ring = self.rings.entry(site.to_string()).or_default();
        if ring.len() >= RING_CAP {
            ring.pop_front();
        }
        let id = c.id;
        ring.push_back(c.bounded());
        Some(id)
    }

    /// Newest first, at most `limit`.
    pub fn list(&self, site: &str, limit: usize) -> Vec<&Captured> {
        self.rings
            .get(site)
            .map(|r| r.iter().rev().take(limit).collect())
            .unwrap_or_default()
    }

    pub fn get(&self, site: &str, id: u64) -> Option<&Captured> {
        self.rings.get(site)?.iter().find(|c| c.id == id)
    }

    pub fn len(&self, site: &str) -> usize {
        self.rings.get(site).map(|r| r.len()).unwrap_or(0)
    }

    pub fn is_empty(&self, site: &str) -> bool {
        self.len(site) == 0
    }
}

/// A request ready to send back through the daemon.
#[derive(Debug, Clone, PartialEq)]
pub struct ReplayRequest {
    pub method: String,
    pub host: String,
    pub target: String,
    pub https: bool,
    pub headers: Headers,
    pub body: Vec<u8>,
}

const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-connection",
    "transfer-encoding",
    "te",
    "trailer",
    "upgrade",
    "content-length",
    "host",
    // Dropped so the preview isn't compressed.
    "accept-encoding",
];

/// Rebuild a captured request for replay: original method, target, headers and
/// body, minus hop-by-hop headers, plus `X-Paddock-Replay: 1`.
///
/// Refuses when the body was not fully captured (replaying a truncated POST would
/// silently send different data).
pub fn build_replay(c: &Captured) -> Result<ReplayRequest, String> {
    if !c.body_complete && !matches!(c.method.as_str(), "GET" | "HEAD") {
        return Err(format!(
            "request #{} had a body that was too large or streamed, so it was not captured in full; \
             it can't be replayed faithfully",
            c.id
        ));
    }
    let mut headers: Headers = c
        .req_headers
        .iter()
        .filter(|(k, _)| {
            let k = k.to_ascii_lowercase();
            !HOP_BY_HOP.contains(&k.as_str()) && k != REPLAY_HEADER
        })
        .cloned()
        .collect();
    headers.push(("X-Paddock-Replay".into(), "1".into()));
    Ok(ReplayRequest {
        method: c.method.clone(),
        host: c.host.clone(),
        target: c.target.clone(),
        https: c.https,
        headers,
        body: c.req_body.clone(),
    })
}

/// How a replay compares with the original.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Diff {
    pub original_status: u16,
    pub replay_status: u16,
    pub status_changed: bool,
    pub original_ms: u64,
    pub replay_ms: u64,
    /// Positive = the replay was slower.
    pub delta_ms: i64,
}

pub fn diff(c: &Captured, replay_status: u16, replay_ms: u64) -> Diff {
    Diff {
        original_status: c.status,
        replay_status,
        status_changed: c.status != replay_status,
        original_ms: c.duration_ms,
        replay_ms,
        delta_ms: replay_ms as i64 - c.duration_ms as i64,
    }
}

/// Lossy UTF-8 preview of at most [`PREVIEW_CAP`] bytes.
pub fn preview(body: &[u8]) -> (String, bool) {
    let cut = body.len().min(PREVIEW_CAP);
    (
        String::from_utf8_lossy(&body[..cut]).into_owned(),
        body.len() > cut,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(method: &str, headers: &[(&str, &str)], body: &str) -> Captured {
        Captured {
            id: 0,
            at_ms: 1,
            method: method.into(),
            host: "blog.test".into(),
            target: "/login?token=abc&page=2".into(),
            https: true,
            req_headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            req_body: body.as_bytes().to_vec(),
            body_complete: true,
            status: 200,
            resp_headers: vec![("Set-Cookie".into(), "sid=1".into())],
            duration_ms: 40,
            replay: false,
        }
    }

    #[test]
    fn redacts_headers_query_and_bodies_by_default() {
        let c = cap(
            "POST",
            &[
                ("Authorization", "Bearer xyz"),
                ("Cookie", "a=b"),
                ("X-Api-Key", "k"),
                ("X-Custom-Token", "t"),
                ("Content-Type", "application/json"),
                ("Accept", "*/*"),
            ],
            r#"{"email":"a@b.c","password":"hunter2","nested":{"api_key":"k","ok":1}}"#,
        );
        let v = c.view(false);
        let h: HashMap<_, _> = v.request_headers.iter().cloned().collect();
        assert_eq!(h["Authorization"], REDACTED);
        assert_eq!(h["Cookie"], REDACTED);
        assert_eq!(h["X-Api-Key"], REDACTED);
        assert_eq!(h["X-Custom-Token"], REDACTED);
        assert_eq!(h["Accept"], "*/*");
        assert_eq!(v.response_headers[0].1, REDACTED);
        assert_eq!(v.target, "/login?token=[REDACTED]&page=2");
        assert!(!v.request_body.contains("hunter2"));
        assert!(!v.request_body.contains("\"k\""));
        assert!(v.request_body.contains("a@b.c"));
        assert!(v.redacted);

        let raw = c.view(true);
        assert!(raw.request_body.contains("hunter2"));
        assert_eq!(raw.target, c.target);
        assert!(!raw.redacted);
    }

    #[test]
    fn redacts_form_bodies_and_bad_json() {
        assert_eq!(
            redact_body(
                "application/x-www-form-urlencoded",
                "u=a&pass%77ord=b&_token=c"
            ),
            "u=a&pass%77ord=[REDACTED]&_token=[REDACTED]"
        );
        assert_eq!(redact_body("application/json", "{\"password\":"), REDACTED);
        assert_eq!(redact_body("text/plain", "hello"), "hello");
    }

    #[test]
    fn ring_is_bounded_and_capture_is_off_by_default() {
        let mut cap_ = Capture::new();
        assert_eq!(cap_.push("blog", cap("GET", &[], "")), None);
        assert!(cap_.is_empty("blog"));
        cap_.enable("blog").unwrap();
        for _ in 0..RING_CAP + 25 {
            cap_.push("blog", cap("GET", &[], ""));
        }
        assert_eq!(cap_.len("blog"), RING_CAP);
        let newest = cap_.list("blog", 5);
        assert_eq!(newest.len(), 5);
        assert!(newest[0].id > newest[1].id);
        // Oldest 25 evicted.
        assert!(cap_.get("blog", 1).is_none());
        assert!(cap_.get("blog", newest[0].id).is_some());
        cap_.disable("blog");
        assert!(cap_.is_empty("blog") && !cap_.is_enabled("blog"));
    }

    #[test]
    fn entries_and_site_count_are_bounded() {
        let mut c = cap("POST", &[("X", "y")], "");
        c.req_body = vec![b'a'; BODY_CAP * 2];
        c.req_headers = (0..200)
            .map(|i| (format!("h{i}"), "v".repeat(10_000)))
            .collect();
        let b = c.bounded();
        assert_eq!(b.req_body.len(), BODY_CAP);
        assert_eq!(b.req_headers.len(), MAX_HEADERS);
        assert!(b.req_headers[0].1.len() <= MAX_HEADER_VALUE);
        let mut cp = Capture::new();
        for i in 0..MAX_SITES {
            cp.enable(&format!("s{i}")).unwrap();
        }
        assert!(cp.enable("one-too-many").is_err());
    }

    #[test]
    fn replay_request_keeps_original_and_adds_marker() {
        let c = cap(
            "POST",
            &[
                ("Authorization", "Bearer xyz"),
                ("Content-Length", "5"),
                ("Connection", "keep-alive"),
                ("Host", "blog.test"),
                ("Accept-Encoding", "gzip"),
                ("X-Paddock-Replay", "old"),
                ("Content-Type", "text/plain"),
            ],
            "hello",
        );
        let r = build_replay(&c).unwrap();
        assert_eq!(r.method, "POST");
        assert_eq!(r.target, "/login?token=abc&page=2");
        assert_eq!(r.host, "blog.test");
        assert!(r.https);
        assert_eq!(r.body, b"hello");
        let names: Vec<&str> = r.headers.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, ["Authorization", "Content-Type", "X-Paddock-Replay"]);
        assert_eq!(r.headers.last().unwrap().1, "1");
    }

    #[test]
    fn replay_refuses_incomplete_bodies_but_allows_get() {
        let mut c = cap("POST", &[], "partial");
        c.body_complete = false;
        assert!(build_replay(&c).is_err());
        c.method = "GET".into();
        assert!(build_replay(&c).is_ok());
    }

    #[test]
    fn diff_reports_status_and_timing() {
        let c = cap("GET", &[], "");
        let d = diff(&c, 500, 100);
        assert!(d.status_changed);
        assert_eq!(d.delta_ms, 60);
        assert!(!diff(&c, 200, 10).status_changed);
        assert_eq!(diff(&c, 200, 10).delta_ms, -30);
    }

    #[test]
    fn preview_truncates() {
        let (p, t) = preview(&vec![b'x'; PREVIEW_CAP + 1]);
        assert!(t);
        assert_eq!(p.len(), PREVIEW_CAP);
        assert!(!preview(b"ok").1);
    }
}
