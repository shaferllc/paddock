//! The debug bar: an opt-in toolbar the proxy adds to a linked site's HTML pages.
//!
//! `paddock debugbar on <site>` writes `~/.paddock/debugbar.json`; [`enabled`] re-reads it when
//! its mtime changes. The proxy then calls [`apply`] on each response. Because it works on the
//! response, it is language-agnostic (PHP, Go, Rust, Node...).
//!
//! The bar never breaks a page. It is injected only when ALL of these hold:
//! * the request is a browser navigation (GET, `Accept` names `text/html`, no
//!   `X-Requested-With`, `Sec-Fetch-Dest` absent or `document`, no `Range`) that did not come
//!   through a tunnel or the LAN, and the site is not shared;
//! * the response is a non-redirect, non-empty `text/html` with a known body length of at most
//!   [`MAX_BODY`], not compressed, not an attachment, no `Content-Security-Policy` (an inline
//!   script would be blocked, so we do not try), and the body has a `</body>`.
//!
//! Streamed (chunked / unknown length) bodies are passed through untouched: buffering them would
//! stall SSE and long-lived HTML. `Content-Length` is rewritten and `ETag` dropped.
//! Kill-switch: `PADDOCK_DEBUGBAR=0` in the daemon's environment, or `paddock debugbar off --all`.

use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Body;
use hyper::{HeaderMap, Method, Response, StatusCode};
use serde_json::{json, Value};

use crate::proxy::ProxyBody;

const JS: &str = include_str!("debugbar.js");
/// Largest body we will buffer to inject into.
pub const MAX_BODY: u64 = 1024 * 1024;
/// Events can reach the daemon marginally after the request began.
const SKEW_MS: u64 = 50;

// ---- which sites ------------------------------------------------------------------

#[derive(Default)]
struct Cache {
    stamp: Option<SystemTime>,
    sites: BTreeSet<String>,
}

impl Cache {
    fn has(&mut self, file: &std::path::Path, site: &str) -> bool {
        let stamp = std::fs::metadata(file).and_then(|m| m.modified()).ok();
        if stamp != self.stamp {
            self.sites = if stamp.is_some() {
                paddock_core::debugbar::load(file)
            } else {
                BTreeSet::new()
            };
            self.stamp = stamp;
        }
        self.sites.contains(site)
    }
}

/// `PADDOCK_DEBUGBAR=0|off|false` switches the feature off for the whole daemon.
pub(crate) fn killed(v: Option<&str>) -> bool {
    v.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

pub fn enabled(site: &str) -> bool {
    static KILL: OnceLock<bool> = OnceLock::new();
    static CACHE: Mutex<Option<Cache>> = Mutex::new(None);
    if *KILL.get_or_init(|| killed(paddock_core::env::var("PADDOCK_DEBUGBAR").as_deref())) {
        return false;
    }
    let Ok(file) = paddock_core::debugbar::path(None) else {
        return false;
    };
    CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(Cache::default)
        .has(&file, site)
}

// ---- eligibility ------------------------------------------------------------------

fn header<'a>(h: &'a HeaderMap, n: &str) -> Option<&'a str> {
    h.get(n).and_then(|v| v.to_str().ok())
}

/// A browser asking for a page, directly (not through a tunnel / proxy chain).
pub fn wants_request(method: &Method, h: &HeaderMap) -> bool {
    *method == Method::GET
        && header(h, "accept").is_some_and(|a| a.to_ascii_lowercase().contains("text/html"))
        && !h.contains_key("x-requested-with")
        && !h.contains_key("range")
        && header(h, "sec-fetch-dest").is_none_or(|d| d.eq_ignore_ascii_case("document"))
        && ![
            "x-forwarded-for",
            "forwarded",
            "cf-connecting-ip",
            "x-real-ip",
        ]
        .iter()
        .any(|n| h.contains_key(*n))
}

pub fn eligible_response(status: StatusCode, h: &HeaderMap) -> bool {
    let s = status.as_u16();
    if !(200..=599).contains(&s) || matches!(s, 204 | 205 | 206 | 300..=399) {
        return false;
    }
    let ct = header(h, "content-type").unwrap_or("").to_ascii_lowercase();
    ct.starts_with("text/html")
        && !ct.contains("utf-16")
        && header(h, "content-encoding").is_none_or(|e| e.trim().eq_ignore_ascii_case("identity"))
        && !header(h, "content-disposition")
            .is_some_and(|d| d.to_ascii_lowercase().contains("attachment"))
        && !h.contains_key("content-security-policy")
        && !h.contains_key("upgrade")
        && !header(h, "x-paddock-debugbar").is_some_and(|v| v.trim().eq_ignore_ascii_case("off"))
}

// ---- the numbers ------------------------------------------------------------------

#[derive(Debug, Default, PartialEq)]
pub struct Stats {
    pub queries: u64,
    pub dup: u64,
    pub db_ms: f64,
    pub memory: Option<u64>,
}

/// Queries for one request. With the backend's `X-Request-Id` the ring events that carry that
/// id; otherwise the site's events received since the request began.
/// ponytail: two overlapping requests on one site share the time window; send X-Request-Id to split.
pub fn stats<'a>(
    ring: impl Iterator<Item = &'a Value>,
    site: &str,
    from_ms: u64,
    rid: Option<&str>,
) -> Stats {
    let mut out = Stats::default();
    let mut shapes: std::collections::HashMap<&str, u64> = Default::default();
    for p in ring.filter(|p| p["site"] == site) {
        let mine = match rid {
            Some(r) => p["request"] == r,
            None => p["received_at"]
                .as_u64()
                .is_some_and(|t| t + SKEW_MS >= from_ms),
        };
        if !mine {
            continue;
        }
        match p["type"].as_str() {
            Some("query") => {
                out.queries += 1;
                out.db_ms += ["time_ms", "duration_ms"]
                    .iter()
                    .find_map(|k| p[*k].as_f64())
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .unwrap_or(0.0);
                *shapes.entry(p["shape"].as_str().unwrap_or("")).or_default() += 1;
            }
            Some("request") => {
                let m = ["memory_peak", "peak_memory", "memory"]
                    .iter()
                    .find_map(|k| p[*k].as_f64());
                out.memory = m
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .map(|v| v as u64)
                    .or(out.memory);
            }
            _ => {}
        }
    }
    out.dup = shapes.values().filter(|c| **c > 1).map(|c| c - 1).sum();
    out
}

// ---- injection --------------------------------------------------------------------

/// Everything the snippet shows, plus where it links.
pub struct Ctx {
    pub site: String,
    /// Path only (no query string): it ends up in a link.
    pub path: String,
    pub started: Instant,
    pub wall_start_ms: u64,
}

impl Ctx {
    pub fn new(site: &str, target: &str) -> Ctx {
        Ctx {
            site: site.to_string(),
            path: target.split(['?', '#']).next().unwrap_or("/").to_string(),
            started: Instant::now(),
            wall_start_ms: now_ms(),
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn pct(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// JSON that is safe inside `<script>`: no `<`, `>`, `&` or non-ASCII ever appears raw.
pub fn script_json(v: &Value) -> String {
    let mut o = String::new();
    for c in v.to_string().chars() {
        match c {
            '<' | '>' | '&' | '\u{2028}' | '\u{2029}' => {
                o.push_str(&format!("\\u{:04x}", c as u32))
            }
            c if (c as u32) > 0x7e => {
                let mut b = [0u16; 2];
                for u in c.encode_utf16(&mut b) {
                    o.push_str(&format!("\\u{u:04x}"));
                }
            }
            c => o.push(c),
        }
    }
    o
}

/// The `<script>` element for one response.
pub fn snippet(
    ctx: &Ctx,
    status: u16,
    ms: f64,
    st: &Stats,
    exceptions: u64,
    have_events: bool,
) -> String {
    let base = format!("http://127.0.0.1:{}", crate::dumps::port());
    let cfg = json!({
        "ms": ms, "status": status, "exceptions": exceptions,
        "queries": if have_events { json!(st.queries) } else { Value::Null },
        "dup": st.dup, "dbMs": if st.queries > 0 { json!(st.db_ms) } else { Value::Null },
        "memory": st.memory,
        "timeline": format!("{base}/timeline?q={}", pct(&ctx.path)),
        "queriesUrl": format!("{base}/queries"),
        "exceptionsUrl": format!("{base}/exceptions"),
    });
    format!(
        "<script data-paddock-debugbar>({JS})({});</script>",
        script_json(&cfg)
    )
}

/// Insert `snippet` before the last `</body>`. `None` when there is none, or it is already there.
pub fn inject_bytes(body: &[u8], snippet: &str) -> Option<Vec<u8>> {
    const MARK: &[u8] = b"data-paddock-debugbar";
    if body.windows(MARK.len()).any(|w| w == MARK) {
        return None;
    }
    let at = body
        .windows(7)
        .rposition(|w| w.eq_ignore_ascii_case(b"</body>"))?;
    let mut out = Vec::with_capacity(body.len() + snippet.len());
    out.extend_from_slice(&body[..at]);
    out.extend_from_slice(snippet.as_bytes());
    out.extend_from_slice(&body[at..]);
    Some(out)
}

fn full(b: Vec<u8>) -> ProxyBody {
    Full::new(Bytes::from(b)).map_err(|e| match e {}).boxed()
}

/// Add the bar to `resp` when every rule in the module docs holds; otherwise return it as is.
pub async fn apply(resp: Response<ProxyBody>, ctx: &Ctx) -> Response<ProxyBody> {
    let ms = ctx.started.elapsed().as_secs_f64() * 1000.0;
    rewrite(resp, |bytes, parts| {
        let rid = header(&parts.headers, "x-request-id")
            .filter(|r| r.len() <= 128)
            .map(str::to_string);
        let (st, have) = match crate::dumps::global() {
            Some(d) => (
                d.scan(|r| stats(r.iter(), &ctx.site, ctx.wall_start_ms, rid.as_deref())),
                true,
            ),
            None => (Stats::default(), false),
        };
        let exc =
            crate::exceptions::count_since(&ctx.site, ctx.wall_start_ms.saturating_sub(SKEW_MS));
        let snip = snippet(ctx, parts.status.as_u16(), ms, &st, exc, have);
        inject_bytes(bytes, &snip)
    })
    .await
}

/// Buffer an eligible HTML response and let `edit` rewrite it (`None`: unchanged).
pub async fn rewrite(
    resp: Response<ProxyBody>,
    edit: impl FnOnce(&[u8], &hyper::http::response::Parts) -> Option<Vec<u8>>,
) -> Response<ProxyBody> {
    if !eligible_response(resp.status(), resp.headers()) {
        return resp;
    }
    // The length must be known up front: from the body itself, or a declared Content-Length
    // (static files stream, but say how long they are).
    let declared = resp.body().size_hint().exact().or_else(|| {
        header(resp.headers(), "content-length")?
            .trim()
            .parse()
            .ok()
    });
    match declared {
        Some(n) if n > 0 && n <= MAX_BODY => {}
        _ => return resp,
    }
    let (mut parts, mut body) = resp.into_parts();
    let mut buf: Vec<u8> = Vec::with_capacity(declared.unwrap_or(0) as usize);
    while let Some(frame) = body.frame().await {
        match frame.map(|f| f.into_data()) {
            Ok(Ok(d)) if buf.len() + d.len() <= MAX_BODY as usize => buf.extend_from_slice(&d),
            Ok(Err(_)) => {}
            _ => return crate::proxy::bad_gateway(),
        }
    }
    let bytes = Bytes::from(buf);
    match edit(&bytes, &parts) {
        Some(out) => {
            parts
                .headers
                .insert(hyper::header::CONTENT_LENGTH, out.len().into());
            parts.headers.remove(hyper::header::ETAG);
            Response::from_parts(parts, full(out))
        }
        None => Response::from_parts(parts, full(bytes.to_vec())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::header::HeaderValue;

    fn hm(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(
                hyper::header::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        h
    }

    #[test]
    fn only_browser_navigations_are_wanted() {
        let nav = hm(&[
            ("accept", "text/html,application/xhtml+xml,*/*;q=0.8"),
            ("sec-fetch-dest", "document"),
        ]);
        assert!(wants_request(&Method::GET, &nav));
        assert!(!wants_request(&Method::POST, &nav));
        assert!(!wants_request(&Method::HEAD, &nav));
        // fetch()/XHR default to */*; explicit JSON; an iframe or image; a header-marked XHR; a range.
        assert!(!wants_request(&Method::GET, &hm(&[("accept", "*/*")])));
        assert!(!wants_request(
            &Method::GET,
            &hm(&[("accept", "application/json")])
        ));
        assert!(!wants_request(
            &Method::GET,
            &hm(&[("accept", "text/html"), ("sec-fetch-dest", "iframe")])
        ));
        assert!(!wants_request(
            &Method::GET,
            &hm(&[
                ("accept", "text/html"),
                ("x-requested-with", "XMLHttpRequest")
            ])
        ));
        assert!(!wants_request(
            &Method::GET,
            &hm(&[("accept", "text/html"), ("range", "bytes=0-9")])
        ));
        // Through a tunnel or another proxy: never.
        assert!(!wants_request(
            &Method::GET,
            &hm(&[("accept", "text/html"), ("cf-connecting-ip", "1.2.3.4")])
        ));
        assert!(!wants_request(
            &Method::GET,
            &hm(&[("accept", "text/html"), ("x-forwarded-for", "1.2.3.4")])
        ));
        // curl-style: no Sec-Fetch-Dest at all is fine.
        assert!(wants_request(&Method::GET, &hm(&[("accept", "text/html")])));
    }

    #[test]
    fn response_rules() {
        let ok = StatusCode::OK;
        let html = [("content-type", "text/html; charset=utf-8")];
        assert!(eligible_response(ok, &hm(&html)));
        assert!(eligible_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &hm(&html)
        ));
        for s in [101u16, 204, 206, 301, 302, 304, 307] {
            assert!(
                !eligible_response(StatusCode::from_u16(s).unwrap(), &hm(&html)),
                "{s}"
            );
        }
        let with = |extra: (&'static str, &'static str)| hm(&[html[0], extra]);
        assert!(!eligible_response(
            ok,
            &hm(&[("content-type", "text/event-stream")])
        ));
        assert!(!eligible_response(
            ok,
            &hm(&[("content-type", "application/json")])
        ));
        assert!(!eligible_response(
            ok,
            &hm(&[("content-type", "application/pdf")])
        ));
        assert!(!eligible_response(ok, &with(("content-encoding", "gzip"))));
        assert!(eligible_response(
            ok,
            &with(("content-encoding", "identity"))
        ));
        assert!(!eligible_response(
            ok,
            &with(("content-disposition", "attachment; filename=a.html"))
        ));
        assert!(!eligible_response(
            ok,
            &with(("content-security-policy", "default-src 'self'"))
        ));
        assert!(!eligible_response(ok, &with(("x-paddock-debugbar", "off"))));
        assert!(!eligible_response(
            ok,
            &hm(&[("content-type", "text/html; charset=utf-16")])
        ));
        assert!(!eligible_response(ok, &HeaderMap::new()));
    }

    #[test]
    fn inject_goes_before_the_last_body_close_case_insensitively() {
        let out = inject_bytes(b"<html><body>x</BODY></html>", "<S>").unwrap();
        assert_eq!(out, b"<html><body>x<S></BODY></html>");
        // A `</body>` inside a script string earlier on does not win over the real, last one.
        let out = inject_bytes(b"<script>'</body>'</script><body></body>", "<S>").unwrap();
        assert_eq!(out, b"<script>'</body>'</script><body><S></body>");
        assert!(inject_bytes(b"<p>fragment</p>", "<S>").is_none());
        // Never twice.
        let once =
            inject_bytes(b"<body></body>", "<script data-paddock-debugbar>1</script>").unwrap();
        assert!(inject_bytes(&once, "<script data-paddock-debugbar>1</script>").is_none());
    }

    #[test]
    fn script_json_cannot_close_the_script_or_carry_raw_non_ascii() {
        let s = script_json(
            &json!({"a": "</script><!--", "b": "caf\u{e9} \u{1F600} \u{2028}", "n": 1.5}),
        );
        assert!(
            !s.contains('<') && !s.contains('>') && !s.contains('&') && s.is_ascii(),
            "{s}"
        );
        assert!(s.contains("\\u003c/script\\u003e"));
        assert_eq!(
            serde_json::from_str::<Value>(&s).unwrap()["b"],
            "caf\u{e9} \u{1F600} \u{2028}"
        );
    }

    #[test]
    fn snippet_escapes_a_hostile_path_and_names_no_external_host() {
        let ctx = Ctx::new(
            "shop",
            "/a\"</script><img src=x onerror=alert(1)>?token=secret#f",
        );
        let s = snippet(&ctx, 200, 12.5, &Stats::default(), 0, true);
        assert!(
            !s.contains("token") && !s.contains("secret"),
            "query strings never leak into links"
        );
        assert_eq!(s.matches("</script>").count(), 1, "{s}");
        assert!(!s.contains("onerror=alert(1)>"));
        for url in s.split("http").skip(1) {
            assert!(
                url.starts_with("://127.0.0.1:"),
                "only loopback links: {url}"
            );
        }
    }

    #[test]
    fn stats_count_queries_dups_and_time_for_this_request_only() {
        let q = |site: &str, t: u64, shape: &str, ms: f64| json!({"type": "query", "site": site, "received_at": t, "shape": shape, "time_ms": ms});
        let ring = [
            q("a", 500, "old", 1.0), // before the request
            q("a", 1000, "select ?", 2.0),
            q("a", 1100, "select ?", 3.0),
            q("a", 1200, "select ?", 4.0),
            q("a", 1300, "other", 0.5),
            q("b", 1200, "select ?", 9.0), // another site
            json!({"type": "dump", "site": "a", "received_at": 1250}),
        ];
        let s = stats(ring.iter(), "a", 1000, None);
        assert_eq!((s.queries, s.dup), (4, 2));
        assert!((s.db_ms - 9.5).abs() < 1e-9);
        // With a request id only the events carrying it count, whatever their time.
        let ring = [
            json!({"type": "query", "site": "a", "request": "r1", "received_at": 1, "shape": "s", "time_ms": 1.0}),
            json!({"type": "query", "site": "a", "request": "r2", "received_at": 2000, "shape": "s", "time_ms": 1.0}),
            json!({"type": "request", "site": "a", "request": "r1", "peak_memory": 4194304}),
        ];
        let s = stats(ring.iter(), "a", 1000, Some("r1"));
        assert_eq!((s.queries, s.dup, s.memory), (1, 0, Some(4194304)));
        assert_eq!(stats(std::iter::empty(), "a", 0, None), Stats::default());
    }

    #[test]
    fn kill_switch_values() {
        for v in ["0", "off", "FALSE", " no "] {
            assert!(killed(Some(v)), "{v}");
        }
        assert!(!killed(None) && !killed(Some("1")) && !killed(Some("")));
    }

    #[test]
    fn site_list_cache_follows_the_file() {
        let p =
            std::env::temp_dir().join(format!("paddock-dbar-cache-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let mut c = Cache::default();
        assert!(!c.has(&p, "a"));
        std::fs::write(&p, r#"["a"]"#).unwrap();
        assert!(c.has(&p, "a") && !c.has(&p, "b"));
        std::fs::remove_file(&p).unwrap();
        assert!(!c.has(&p, "a"), "deleting the file turns the bar off");
    }

    #[tokio::test]
    async fn apply_rewrites_length_drops_etag_and_leaves_ineligible_responses_alone() {
        let resp = |ct: &str, body: &'static str| {
            Response::builder()
                .header("content-type", ct)
                .header("content-length", body.len())
                .header("etag", "\"x\"")
                .body(Full::new(Bytes::from(body)).map_err(|e| match e {}).boxed())
                .unwrap()
        };
        let ctx = Ctx::new("shop", "/p?x=1");
        let out = apply(resp("text/html", "<body>hi</body>"), &ctx).await;
        let len: usize = out.headers()["content-length"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!(out.headers().get("etag").is_none());
        let body = out.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(body.len(), len);
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(
            text.starts_with("<body>hi<script data-paddock-debugbar>")
                && text.ends_with("</script></body>"),
            "{text}"
        );
        assert!(text.contains("/timeline?q=/p\""), "{text}");
        // JSON and fragments pass through byte for byte, headers intact.
        let out = apply(resp("application/json", "{\"a\":1}"), &ctx).await;
        assert!(out.headers().get("etag").is_some());
        assert_eq!(
            out.into_body().collect().await.unwrap().to_bytes(),
            "{\"a\":1}"
        );
        let out = apply(resp("text/html", "<p>no body tag</p>"), &ctx).await;
        assert_eq!(
            out.into_body().collect().await.unwrap().to_bytes(),
            "<p>no body tag</p>"
        );
    }

    #[tokio::test]
    async fn oversized_and_streamed_bodies_are_not_buffered() {
        let big = vec![b'x'; MAX_BODY as usize + 1];
        let r = Response::builder()
            .header("content-type", "text/html")
            .body(Full::new(Bytes::from(big)).map_err(|e| match e {}).boxed())
            .unwrap();
        let out = apply(r, &Ctx::new("a", "/")).await;
        assert_eq!(
            out.into_body().collect().await.unwrap().to_bytes().len(),
            MAX_BODY as usize + 1
        );
        // No known length (chunked): untouched, even though it has a </body>.
        let chunks = tokio_stream::iter(vec![Ok::<_, Box<dyn std::error::Error + Send + Sync>>(
            hyper::body::Frame::data(Bytes::from("<body></body>")),
        )]);
        let r = Response::builder()
            .header("content-type", "text/html")
            .body(http_body_util::StreamBody::new(chunks).boxed())
            .unwrap();
        let out = apply(r, &Ctx::new("a", "/")).await;
        assert_eq!(
            out.into_body().collect().await.unwrap().to_bytes(),
            "<body></body>"
        );
    }

    #[test]
    fn the_script_parses_and_is_self_contained() {
        for bad in [
            "innerHTML",
            "outerHTML",
            "insertAdjacentHTML",
            "document.write",
            "fetch(",
            "XMLHttpRequest",
            "import(",
            "eval(",
            "src =",
            ".src=",
            "<script",
            "http:",
            "https:",
        ] {
            assert!(!JS.contains(bad), "debugbar.js uses {bad}");
        }
        if std::process::Command::new("node")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("node missing; skipping");
            return;
        }
        let f = std::env::temp_dir().join(format!("paddock-debugbar-js-{}.js", std::process::id()));
        std::fs::write(&f, format!("({JS})")).unwrap();
        let out = std::process::Command::new("node")
            .arg("--check")
            .arg(&f)
            .output()
            .unwrap();
        let _ = std::fs::remove_file(&f);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
