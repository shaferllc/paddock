//! A light page-speed audit of a LOCAL site, no Lighthouse needed.
//!
//! The daemon fetches the site's home (or one path) through its own proxy with the
//! site's real `Host` (see [`crate::loadtest::prepare`]), parses the HTML with a
//! small bounded scanner, fetches up to [`MAX_ASSETS`] same-host CSS/JS/images to
//! size them, and scores the result 0-100 from itemised findings. The last
//! [`KEEP`] runs per site are kept in `~/.paddock/state/lighthouse.json`, each
//! diffed against the one before. If `lighthouse` (or `npx lighthouse`) is
//! installed, a token-gated button runs the real thing headless (90 s cap).
//!
//! Safety: registry sites only, requests only to the daemon's own proxy, external
//! asset URLs are counted but never fetched, runs need the tinker token.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{json, Value};
use tokio::time::timeout;

use crate::loadtest::{connect, prepare, validate, Target};

const KEEP: usize = 20;
const MAX_SITES: usize = 64;
const MAX_ASSETS: usize = 30;
const MAX_IMGS: usize = 10;
const HTML_PARSE_MAX: usize = 1 << 20;
const ASSET_CAP: usize = 4 << 20;
const MAX_TAGS: usize = 20_000;
const REQ_TIMEOUT: Duration = Duration::from_secs(10);
const AUDIT_TIMEOUT: Duration = Duration::from_secs(40);
const FULL_TIMEOUT: Duration = Duration::from_secs(90);
const FULL_OUT_MAX: usize = 16 << 20;
/// Smallest text response worth compressing.
const COMPRESS_MIN: usize = 1400;

// ---- HTML scan (pure) --------------------------------------------------------------------

#[derive(Debug, Default, PartialEq)]
pub struct Img {
    pub src: String,
    pub alt: bool,
    pub sized: bool,
}

#[derive(Debug, Default, PartialEq)]
pub struct Page {
    pub title: Option<String>,
    pub description: bool,
    pub viewport: bool,
    pub styles: Vec<String>,
    pub scripts: Vec<String>,
    /// `<script src>` in `<head>` without async, defer or type=module.
    pub blocking_scripts: Vec<String>,
    pub imgs: Vec<Img>,
}

fn attrs(tag: &str) -> Vec<(String, String)> {
    let b = tag.as_bytes();
    let (mut i, mut out) = (0, vec![]);
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        let s = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'/' {
            i += 1;
        }
        let name = tag[s..i].to_ascii_lowercase();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut val = String::new();
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                let vs = i + 1;
                i = vs;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
                val = tag[vs..i.min(b.len())].to_string();
                i += 1;
            } else {
                let vs = i;
                while i < b.len() && !b[i].is_ascii_whitespace() {
                    i += 1;
                }
                val = tag[vs..i].to_string();
            }
        }
        if !name.is_empty() {
            out.push((name, val));
        }
    }
    out
}

/// Scan at most [`HTML_PARSE_MAX`] bytes of HTML. Not a conforming parser: it only
/// needs tag names and attributes, and skips comments and script/style bodies.
pub fn parse_html(html: &str) -> Page {
    let mut end = html.len().min(HTML_PARSE_MAX);
    while !html.is_char_boundary(end) {
        end -= 1;
    }
    let html = &html[..end];
    let low = html.to_ascii_lowercase();
    let (mut p, mut in_head, mut i, mut tags) = (Page::default(), false, 0, 0);
    while let Some(off) = low[i..].find('<') {
        i += off;
        tags += 1;
        if tags > MAX_TAGS {
            break;
        }
        let rest = &low[i..];
        if rest.starts_with("<!--") {
            i += rest.find("-->").map_or(rest.len(), |e| e + 3);
            continue;
        }
        let closing = rest.starts_with("</");
        let ns = i + 1 + closing as usize;
        let name_len = low[ns..]
            .find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')
            .unwrap_or(low.len() - ns);
        let name = &low[ns..ns + name_len];
        if name.is_empty() || !name.as_bytes()[0].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        // The tag ends at the first '>' outside quotes.
        let (mut j, mut q) = (ns + name_len, 0u8);
        let hb = html.as_bytes();
        while j < hb.len() && (q != 0 || hb[j] != b'>') {
            if q == 0 && (hb[j] == b'"' || hb[j] == b'\'') {
                q = hb[j];
            } else if q == hb[j] {
                q = 0;
            }
            j += 1;
        }
        let body = &html[ns + name_len..j.min(html.len())];
        let next = (j + 1).min(html.len());
        if closing {
            if name == "head" {
                in_head = false;
            }
            i = next;
            continue;
        }
        let a = attrs(body);
        let get = |k: &str| a.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        let has = |k: &str| a.iter().any(|(n, _)| n == k);
        i = next;
        match name {
            "head" => in_head = true,
            "body" => in_head = false,
            "title" if p.title.is_none() => {
                let e = low[i..].find("</title").map_or(low.len(), |e| i + e);
                let t = html[i..e].trim();
                p.title = (!t.is_empty()).then(|| t.chars().take(200).collect());
            }
            "meta" => {
                let n = get("name").unwrap_or("").to_ascii_lowercase();
                if n == "description" && get("content").is_some_and(|c| !c.trim().is_empty()) {
                    p.description = true;
                } else if n == "viewport" {
                    p.viewport = true;
                }
            }
            "link"
                if get("rel").is_some_and(|r| {
                    r.to_ascii_lowercase()
                        .split_whitespace()
                        .any(|w| w == "stylesheet")
                }) =>
            {
                if let Some(h) = get("href").filter(|h| !h.is_empty()) {
                    p.styles.push(h.to_string());
                }
            }
            "script" | "style" => {
                if name == "script" {
                    if let Some(src) = get("src").filter(|s| !s.is_empty()) {
                        p.scripts.push(src.to_string());
                        let module = get("type").is_some_and(|t| t.eq_ignore_ascii_case("module"));
                        if in_head && !has("async") && !has("defer") && !module {
                            p.blocking_scripts.push(src.to_string());
                        }
                    }
                }
                let close = format!("</{name}");
                i = low[i..].find(&close).map_or(low.len(), |e| i + e);
            }
            "img" => p.imgs.push(Img {
                src: get("src").unwrap_or("").to_string(),
                // `alt=""` is a deliberate "decorative" marker; only a missing attribute is a finding.
                alt: has("alt"),
                sized: has("width") && has("height"),
            }),
            _ => {}
        }
    }
    p
}

#[derive(Debug, PartialEq)]
pub enum Url {
    /// A path on the audited host, fetchable through the proxy.
    Local(String),
    External,
    Skip,
}

/// Classify an asset reference found in the document at `doc_path` on `host`.
pub fn classify(host: &str, doc_path: &str, raw: &str) -> Url {
    let raw = raw.trim();
    let raw = raw.split('#').next().unwrap_or("");
    let lower = raw.to_ascii_lowercase();
    if raw.is_empty()
        || ["data:", "javascript:", "mailto:", "blob:", "about:"]
            .iter()
            .any(|s| lower.starts_with(s))
    {
        return Url::Skip;
    }
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .or_else(|| lower.strip_prefix("//"));
    let path = if let Some(r) = rest {
        let hostport = r.split('/').next().unwrap_or("");
        let h = hostport.rsplit_once(':').map_or(hostport, |(h, port)| {
            if port.bytes().all(|b| b.is_ascii_digit()) {
                h
            } else {
                hostport
            }
        });
        if h != host.to_ascii_lowercase() {
            return Url::External;
        }
        let cut = raw.len() - r.len() + hostport.len();
        raw[cut..].to_string()
    } else if raw.starts_with('/') {
        raw.to_string()
    } else if raw.contains(':')
        && raw
            .split(':')
            .next()
            .is_some_and(|s| s.bytes().all(|b| b.is_ascii_alphabetic()))
    {
        return Url::Skip; // some other scheme
    } else {
        let dir = doc_path.split(['?', '#']).next().unwrap_or("/");
        format!("{}/{raw}", &dir[..dir.rfind('/').unwrap_or(0)])
    };
    // Normalise ./ and ../ so the result is a plain absolute path.
    let (pth, query) = path
        .split_once('?')
        .map_or((path.as_str(), None), |(a, b)| (a, Some(b)));
    let mut segs: Vec<&str> = vec![];
    for s in pth.split('/') {
        match s {
            "" | "." => {}
            ".." => {
                segs.pop();
            }
            s => segs.push(s),
        }
    }
    let mut out = format!("/{}", segs.join("/"));
    if pth.ends_with('/') && out != "/" {
        out.push('/');
    }
    if let Some(q) = query {
        out = format!("{out}?{q}");
    }
    match validate(&out, 1, 1) {
        Ok(p) => Url::Local(p),
        Err(_) => Url::Skip,
    }
}

// ---- audit rules (pure) ------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Asset {
    pub kind: &'static str, // css | js | img
    pub url: String,
    pub status: u16,
    pub bytes: usize,
    pub encoded: bool,
    pub cached: bool,
}

pub struct Input {
    pub status: u16,
    pub ttfb_ms: f64,
    pub headers: HashMap<String, String>,
    pub html_bytes: usize,
    pub transfer_bytes: usize,
    pub encoded: bool,
    pub https: bool,
    pub page: Page,
    pub assets: Vec<Asset>,
    pub external: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub id: &'static str,
    pub title: String,
    pub detail: String,
    pub points: u32,
}

fn f(
    id: &'static str,
    points: u32,
    title: impl Into<String>,
    detail: impl Into<String>,
) -> Finding {
    Finding {
        id,
        title: title.into(),
        detail: detail.into(),
        points,
    }
}

pub fn is_cached(h: &HashMap<String, String>) -> bool {
    let cc = h
        .get("cache-control")
        .map(|c| c.to_ascii_lowercase())
        .unwrap_or_default();
    if cc.contains("no-store") || cc.contains("no-cache") || cc.contains("max-age=0") {
        return false;
    }
    cc.contains("max-age") || cc.contains("immutable") || h.contains_key("expires")
}

fn kb(n: usize) -> String {
    format!("{:.1} KB", n as f64 / 1024.0)
}

/// Every rule, in a fixed order. A rule that passes yields nothing.
pub fn evaluate(i: &Input) -> Vec<Finding> {
    let mut v = vec![];
    if !(200..300).contains(&i.status) {
        v.push(f(
            "status",
            30,
            format!("The page answered {}", i.status),
            "The audit parsed whatever came back; fix the page first.",
        ));
    }
    if i.ttfb_ms >= 600.0 {
        v.push(f(
            "ttfb",
            15,
            "Slow server response (TTFB)",
            format!(
                "{:.0} ms to the first byte; aim for under 200 ms.",
                i.ttfb_ms
            ),
        ));
    } else if i.ttfb_ms >= 200.0 {
        v.push(f(
            "ttfb",
            7,
            "Server response could be faster (TTFB)",
            format!(
                "{:.0} ms to the first byte; aim for under 200 ms.",
                i.ttfb_ms
            ),
        ));
    }
    if i.html_bytes > 500_000 {
        v.push(f(
            "html_size",
            10,
            "Very large HTML document",
            format!("{} of HTML.", kb(i.html_bytes)),
        ));
    } else if i.html_bytes > 100_000 {
        v.push(f(
            "html_size",
            5,
            "Large HTML document",
            format!("{} of HTML; keep it under 100 KB.", kb(i.html_bytes)),
        ));
    }
    if !i.encoded && i.html_bytes > COMPRESS_MIN {
        v.push(f(
            "compression",
            8,
            "HTML is not compressed",
            "No gzip/br Content-Encoding on the document.",
        ));
    }
    if !(h(i, "cache-control").is_some()
        || h(i, "etag").is_some()
        || h(i, "last-modified").is_some())
    {
        v.push(f(
            "doc_cache",
            2,
            "Document has no cache headers",
            "No Cache-Control, ETag or Last-Modified.",
        ));
    }
    if !i.https {
        v.push(f(
            "https",
            8,
            "http is not redirected to https",
            "The proxy served the page over plain http.",
        ));
    }
    // Head metadata
    if i.page.title.is_none() {
        v.push(f(
            "title",
            5,
            "Missing <title>",
            "Add a short, unique page title.",
        ));
    }
    if !i.page.description {
        v.push(f(
            "description",
            3,
            "Missing meta description",
            "Add <meta name=\"description\" content=\"...\">.",
        ));
    }
    if !i.page.viewport {
        v.push(f(
            "viewport",
            8,
            "Missing viewport meta",
            "Mobile browsers will render the page at desktop width.",
        ));
    }
    let n = i.page.blocking_scripts.len() as u32;
    if n > 0 {
        v.push(f(
            "blocking_scripts",
            (4 * n).min(12),
            format!("{n} render-blocking script{} in <head>", plural(n)),
            format!(
                "Add defer or async: {}",
                i.page
                    .blocking_scripts
                    .iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    let noalt = i.page.imgs.iter().filter(|m| !m.alt).count() as u32;
    if noalt > 0 {
        v.push(f(
            "img_alt",
            (2 * noalt).min(8),
            format!("{noalt} image{} without alt", plural(noalt)),
            "Add alt text (alt=\"\" for decoration).",
        ));
    }
    let nosize = i.page.imgs.iter().filter(|m| !m.sized).count() as u32;
    if nosize > 0 {
        v.push(f(
            "img_size",
            nosize.min(5),
            format!("{nosize} image{} without width and height", plural(nosize)),
            "Missing dimensions cause layout shift.",
        ));
    }
    // Assets
    let measured: Vec<&Asset> = i.assets.iter().filter(|a| a.status != 0).collect();
    let total: usize = measured.iter().map(|a| a.bytes).sum::<usize>() + i.transfer_bytes;
    let count = i.assets.len() + i.external + 1;
    if count > 60 {
        v.push(f(
            "requests",
            5,
            format!("{count} requests for one page"),
            "Bundle or lazy-load to cut the request count.",
        ));
    }
    if total > 5_000_000 {
        v.push(f(
            "weight",
            10,
            "Page weight over 5 MB",
            format!("{} transferred (same-host assets).", kb(total)),
        ));
    } else if total > 2_000_000 {
        v.push(f(
            "weight",
            5,
            "Page weight over 2 MB",
            format!("{} transferred (same-host assets).", kb(total)),
        ));
    }
    let bad: Vec<&&Asset> = measured.iter().filter(|a| a.status >= 400).collect();
    if !bad.is_empty() {
        let n = bad.len() as u32;
        v.push(f(
            "asset_errors",
            (2 * n).min(10),
            format!("{n} asset{} failed to load", plural(n)),
            bad.iter()
                .take(3)
                .map(|a| format!("{} -> {}", a.url, a.status))
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    let text = |a: &&&Asset| a.status < 400 && (a.kind == "css" || a.kind == "js");
    let plain: Vec<&&Asset> = measured
        .iter()
        .filter(|a| text(a) && !a.encoded && a.bytes > COMPRESS_MIN)
        .collect();
    if !plain.is_empty() {
        v.push(f(
            "asset_compression",
            5,
            format!(
                "{} CSS/JS file{} not compressed",
                plain.len(),
                plural(plain.len() as u32)
            ),
            plain
                .iter()
                .take(3)
                .map(|a| a.url.clone())
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    let uncached: Vec<&&Asset> = measured
        .iter()
        .filter(|a| a.status < 400 && !a.cached)
        .collect();
    if !uncached.is_empty() {
        v.push(f(
            "asset_cache",
            5,
            format!(
                "{} asset{} without long-lived cache headers",
                uncached.len(),
                plural(uncached.len() as u32)
            ),
            uncached
                .iter()
                .take(3)
                .map(|a| a.url.clone())
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    // Security headers (a dev server, so each is worth a little)
    if i.https && h(i, "strict-transport-security").is_none() {
        v.push(f(
            "hsts",
            3,
            "No Strict-Transport-Security",
            "Add an HSTS header.",
        ));
    }
    if h(i, "x-content-type-options").is_none() {
        v.push(f("xcto", 2, "No X-Content-Type-Options", "Send `nosniff`."));
    }
    if h(i, "x-frame-options").is_none()
        && !h(i, "content-security-policy").is_some_and(|c| c.contains("frame-ancestors"))
    {
        v.push(f(
            "framing",
            2,
            "Page can be framed by any site",
            "Send X-Frame-Options or CSP frame-ancestors.",
        ));
    }
    if h(i, "content-security-policy").is_none() {
        v.push(f(
            "csp",
            2,
            "No Content-Security-Policy",
            "A CSP limits what injected script can do.",
        ));
    }
    if h(i, "referrer-policy").is_none() {
        v.push(f(
            "referrer",
            1,
            "No Referrer-Policy",
            "Send strict-origin-when-cross-origin.",
        ));
    }
    v
}

fn h<'a>(i: &'a Input, k: &str) -> Option<&'a str> {
    i.headers.get(k).map(String::as_str)
}

fn plural<T: PartialEq + From<u8>>(n: T) -> &'static str {
    if n == T::from(1) {
        ""
    } else {
        "s"
    }
}

pub fn score(findings: &[Finding]) -> u32 {
    100u32.saturating_sub(findings.iter().map(|f| f.points).sum())
}

fn sev(points: u32) -> &'static str {
    if points >= 8 {
        "bad"
    } else if points >= 3 {
        "warn"
    } else {
        "info"
    }
}

/// What changed between two runs (newest first in the history).
pub fn diff(cur: &Value, prev: &Value) -> Value {
    let ids = |v: &Value| {
        v["findings"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|f| f["id"].as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    let (c, p) = (ids(cur), ids(prev));
    let pick = |v: &Value, wanted: &[String], not: &[String]| -> Vec<Value> {
        v["findings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|f| {
                f["id"].as_str().is_some_and(|id| {
                    wanted.iter().any(|w| w == id) && !not.iter().any(|n| n == id)
                })
            })
            .map(|f| json!({"id": f["id"], "title": f["title"], "points": f["points"]}))
            .collect()
    };
    let d = |k: &str| cur[k].as_f64().unwrap_or(0.0) - prev[k].as_f64().unwrap_or(0.0);
    json!({"score": d("score"), "ttfb_ms": d("ttfb_ms"), "transfer_bytes": d("total_bytes"), "requests": d("requests"),
        "new": pick(cur, &c, &p), "resolved": pick(prev, &p, &c)})
}

// ---- fetching ------------------------------------------------------------------------------

struct Resp {
    status: u16,
    headers: HashMap<String, String>,
    bytes: usize,
    body: Vec<u8>,
    ttfb_ms: f64,
}

async fn fetch(t: &Target, path: &str, enc: &str, keep: usize, cap: usize) -> Result<Resp, String> {
    let go = async {
        let mut tx = connect(t).await.map_err(|e| e.to_string())?;
        let req = Request::builder()
            .uri(path)
            .header("host", &t.host)
            .header("user-agent", "paddock-lighthouse")
            .header("accept-encoding", enc)
            .body(Empty::<Bytes>::new())
            .map_err(|e| e.to_string())?;
        tx.ready().await.map_err(|e| e.to_string())?;
        let t0 = Instant::now();
        let resp = tx.send_request(req).await.map_err(|e| e.to_string())?;
        let ttfb_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let status = resp.status().as_u16();
        let mut headers: HashMap<String, String> = HashMap::new();
        for (k, v) in resp.headers() {
            let e = headers.entry(k.as_str().to_string()).or_default();
            if !e.is_empty() {
                e.push_str(", ");
            }
            e.push_str(&String::from_utf8_lossy(v.as_bytes()));
        }
        let (mut bytes, mut body) = (0usize, vec![]);
        let mut b = resp.into_body();
        while let Some(fr) = b.frame().await {
            if let Some(d) = fr.map_err(|e| e.to_string())?.data_ref() {
                bytes += d.len();
                if body.len() < keep {
                    body.extend_from_slice(&d[..d.len().min(keep - body.len())]);
                }
                if bytes >= cap {
                    break;
                }
            }
        }
        Ok(Resp {
            status,
            headers,
            bytes,
            body,
            ttfb_ms,
        })
    };
    timeout(REQ_TIMEOUT, go)
        .await
        .map_err(|_| "timed out".to_string())?
}

fn encoded(h: &HashMap<String, String>) -> bool {
    h.get("content-encoding")
        .is_some_and(|e| !e.is_empty() && !e.eq_ignore_ascii_case("identity"))
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.total_cmp(b));
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn site_host(site: &str) -> Result<String, String> {
    let p = paddock_core::paths::local_config(None).map_err(|e| e.to_string())?;
    let cfg = paddock_core::config::LocalConfig::load(&p).map_err(|e| e.to_string())?;
    paddock_core::sites::resolve(&cfg)
        .into_iter()
        .find(|s| s.name == site)
        .map(|s| s.host())
        .ok_or_else(|| format!("no site named `{site}` (see `paddock sites`)"))
}

async fn audit(site: &str, host: &str, path: &str) -> Result<Value, String> {
    let (target, https) = prepare(host, path).await?;
    audit_target(site, host, path, target, https, false).await
}

/// The audit proper, against a connected [`Target`]: this daemon's proxy, or (`remote`) a real
/// site at the address [`crate::loadtest::remote_target`] resolved and checked. A remote run never
/// keeps a query string (asset URLs and redirects can carry signed tokens).
async fn audit_target(
    site: &str,
    host: &str,
    path: &str,
    target: Target,
    https: bool,
    remote: bool,
) -> Result<Value, String> {
    let first = fetch(&target, path, "gzip, br", HTML_PARSE_MAX, 8 << 20)
        .await
        .map_err(|e| format!("could not fetch the page: {e}"))?;
    let mut ttfb = vec![first.ttfb_ms];
    let is_enc = encoded(&first.headers);
    // Parse the identity body: a compressed one can't be read here.
    let body = if is_enc {
        let r = fetch(&target, path, "identity", HTML_PARSE_MAX, 8 << 20)
            .await
            .map_err(|e| format!("could not fetch the page: {e}"))?;
        ttfb.push(r.ttfb_ms);
        r
    } else {
        Resp {
            status: first.status,
            headers: first.headers.clone(),
            bytes: first.bytes,
            body: first.body.clone(),
            ttfb_ms: first.ttfb_ms,
        }
    };
    while ttfb.len() < 3 {
        ttfb.push(
            fetch(&target, path, "gzip, br", 0, 8 << 20)
                .await
                .map(|r| r.ttfb_ms)
                .unwrap_or(first.ttfb_ms),
        );
    }
    let page = parse_html(&String::from_utf8_lossy(&body.body));

    // Same-host assets through the proxy; the rest are only counted.
    let (mut seen, mut want, mut external) = (std::collections::HashSet::new(), vec![], 0usize);
    let groups: [(&'static str, Vec<&str>); 3] = [
        ("css", page.styles.iter().map(String::as_str).collect()),
        ("js", page.scripts.iter().map(String::as_str).collect()),
        ("img", page.imgs.iter().map(|m| m.src.as_str()).collect()),
    ];
    let mut imgs = 0;
    for (kind, refs) in groups {
        for r in refs {
            match classify(host, path, r) {
                Url::Local(u) if seen.insert(u.clone()) => {
                    if kind == "img" {
                        imgs += 1;
                        if imgs > MAX_IMGS {
                            continue;
                        }
                    }
                    want.push((kind, u));
                }
                Url::External => external += 1,
                _ => {}
            }
        }
    }
    let unmeasured = want.len().saturating_sub(MAX_ASSETS);
    want.truncate(MAX_ASSETS);
    let mut assets = vec![];
    for (kind, url) in want {
        let shown = if remote {
            url.split('?').next().unwrap_or("/").to_string()
        } else {
            url.clone()
        };
        let a = match fetch(&target, &url, "gzip, br", 0, ASSET_CAP).await {
            Ok(r) => Asset {
                kind,
                url: shown,
                status: r.status,
                bytes: r.bytes,
                encoded: encoded(&r.headers),
                cached: is_cached(&r.headers),
            },
            Err(_) => Asset {
                kind,
                url: shown,
                status: 599,
                bytes: 0,
                encoded: false,
                cached: false,
            },
        };
        assets.push(a);
    }

    let input = Input {
        status: first.status,
        ttfb_ms: median(ttfb),
        headers: first.headers.clone(),
        html_bytes: body.bytes,
        transfer_bytes: first.bytes,
        encoded: is_enc,
        https,
        page,
        assets,
        external,
    };
    let mut findings = evaluate(&input);
    if remote {
        // Redirects are not followed; say where it went (origin and path only).
        let loc = first
            .headers
            .get("location")
            .map(|l| crate::envtarget::strip_queries(l));
        for f in findings.iter_mut() {
            f.detail = crate::envtarget::strip_queries(&f.detail);
            if f.id == "status" && (300..400).contains(&input.status) {
                if let Some(l) = loc.as_deref() {
                    f.detail = format!("Redirects to {l} (not followed: audit the final URL).");
                }
            }
        }
    }
    let agg = |k: &str| {
        let a: Vec<&Asset> = input.assets.iter().filter(|a| a.kind == k).collect();
        json!({"count": a.len(), "bytes": a.iter().map(|a| a.bytes).sum::<usize>()})
    };
    let total_bytes = input.transfer_bytes + input.assets.iter().map(|a| a.bytes).sum::<usize>();
    Ok(json!({
        "at_ms": now_ms(), "site": site, "path": if remote { path.split('?').next().unwrap_or("/") } else { path }, "tls": https, "status": input.status,
        "score": score(&findings), "ttfb_ms": input.ttfb_ms,
        "html_bytes": input.html_bytes, "transfer_bytes": input.transfer_bytes, "compressed": input.encoded,
        "total_bytes": total_bytes, "requests": input.assets.len() + input.external + 1,
        "assets": {"css": agg("css"), "js": agg("js"), "img": agg("img"), "external": input.external, "unmeasured": unmeasured},
        "title": input.page.title,
        "findings": findings.iter().map(|x| json!({"id": x.id, "title": x.title, "detail": x.detail, "points": x.points, "sev": sev(x.points)})).collect::<Vec<_>>(),
    }))
}

// ---- state ---------------------------------------------------------------------------------

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct State {
    runs: BTreeMap<String, VecDeque<Value>>,
    full: BTreeMap<String, Value>,
}

fn file() -> Option<std::path::PathBuf> {
    paddock_core::paths::state_dir(None)
        .ok()
        .map(|d| d.join("lighthouse.json"))
}

fn state() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(|| {
        Mutex::new(
            file()
                .and_then(|p| std::fs::read(p).ok())
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default(),
        )
    })
}

fn save(s: &State) {
    if let Some(p) = file() {
        if let Err(e) = serde_json::to_vec(s)
            .map_err(Into::into)
            .and_then(|b| crate::pulse::write_private(&p, &b))
        {
            tracing::warn!(error = %e, "lighthouse: could not save history");
        }
    }
}

impl State {
    fn push_run(&mut self, run: Value) {
        // Local runs are filed under the site name (as they always were); a remote run under
        // `site@environment` (or `host@environment`), so production never diffs against local.
        let site = run["key"]
            .as_str()
            .or(run["site"].as_str())
            .unwrap_or("")
            .to_string();
        if !self.runs.contains_key(&site) && self.runs.len() >= MAX_SITES {
            return;
        }
        let q = self.runs.entry(site).or_default();
        q.push_front(run);
        q.truncate(KEEP);
    }

    fn view(&self) -> Value {
        let runs: serde_json::Map<String, Value> = self
            .runs
            .iter()
            .map(|(site, q)| {
                let v: Vec<Value> = q
                    .iter()
                    .enumerate()
                    .map(|(i, r)| {
                        let mut r = r.clone();
                        if let Some(p) = q.get(i + 1) {
                            r["diff"] = diff(&r.clone(), p);
                        }
                        r
                    })
                    .collect();
                (site.clone(), Value::Array(v))
            })
            .collect();
        json!({"runs": runs, "full": self.full})
    }
}

struct Guard(&'static AtomicBool);
impl Guard {
    fn take(b: &'static AtomicBool) -> Option<Guard> {
        b.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| Guard(b))
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}
static AUDITING: AtomicBool = AtomicBool::new(false);
static FULL_BUSY: AtomicBool = AtomicBool::new(false);
static FULL_SITE: Mutex<Option<String>> = Mutex::new(None);

pub async fn run_audit(site: &str, path: &str) -> Result<Value, String> {
    let path = validate(path, 1, 1)?;
    let host = site_host(site)?;
    let _g = Guard::take(&AUDITING).ok_or("an audit is already running")?;
    let run = timeout(AUDIT_TIMEOUT, audit(site, &host, &path))
        .await
        .map_err(|_| "the audit took longer than 40 s".to_string())??;
    let mut s = state().lock().unwrap();
    s.push_run(run.clone());
    save(&s);
    Ok(run)
}

// ---- real staging and production sites ----------------------------------------------------------

/// Remote audits and full runs allowed per minute (each is up to ~40 requests to someone's server).
const REMOTE_PER_MIN: usize = 4;
const REMOTE_AUDIT_TIMEOUT: Duration = Duration::from_secs(60);
static REMOTE_WINDOW: crate::envtarget::Window = crate::envtarget::Window::new();

/// Where a remote run goes, after every check that needs no network: the history key
/// (`site@environment`), the path to fetch, and the confirmation.
pub(crate) struct Remote {
    pub r: crate::envtarget::Resolved,
    pub path: String,
    pub key: String,
}

impl Remote {
    pub(crate) fn plan(
        site: &str,
        env: &str,
        url: Option<&str>,
        path: Option<&str>,
        confirm: bool,
    ) -> Result<Remote, String> {
        let r = crate::envtarget::resolve(site, env, url)?;
        if !confirm {
            return Err(format!(
                "refusing to audit {}: it is a real {} site, not one Paddock serves. If you own it, confirm (--i-own-this; the page: tick \"I own this site\"). \
                 It sends about 40 requests to that server, at most {REMOTE_PER_MIN} runs a minute.",
                r.t.origin(),
                r.env
            ));
        }
        let path = match path.map(str::trim).filter(|p| !p.is_empty() && *p != "/") {
            Some(p) => validate(p, 1, 1)?,
            None => validate(&r.t.path, 1, 1)?,
        };
        let label = r.site.clone().unwrap_or_else(|| r.t.host.clone());
        let key = format!("{label}@{}", r.env);
        Ok(Remote { r, path, key })
    }

    fn label(&self) -> String {
        self.r.site.clone().unwrap_or_else(|| self.r.t.host.clone())
    }

    fn tag(&self, v: &mut Value) {
        v["key"] = json!(self.key);
        v["environment"] = json!(self.r.env);
        v["target"] = json!(self.r.t.origin());
    }
}

/// The light audit of a real site: resolve once, public addresses only, connect to that address.
pub async fn run_remote(
    site: &str,
    env: &str,
    url: Option<&str>,
    path: Option<&str>,
    confirm: bool,
) -> Result<Value, String> {
    let plan = Remote::plan(site, env, url, path, confirm)?;
    if !REMOTE_WINDOW.allow(REMOTE_PER_MIN, Duration::from_secs(60)) {
        return Err(format!(
            "at most {REMOTE_PER_MIN} audits of real sites a minute; wait a little"
        ));
    }
    let _g = Guard::take(&AUDITING).ok_or("an audit is already running")?;
    let target = crate::loadtest::remote_target(&plan.r.t, &plan.path, 1, 20).await?;
    let mut run = timeout(
        REMOTE_AUDIT_TIMEOUT,
        audit_target(
            &plan.label(),
            &plan.r.t.host,
            &plan.path,
            target,
            plan.r.t.https,
            true,
        ),
    )
    .await
    .map_err(|_| "the audit took longer than 60 s".to_string())??;
    plan.tag(&mut run);
    crate::envtarget::audit(
        "lighthouse",
        &plan.r.env,
        &plan.r.t.origin(),
        &format!(
            "path={} score={}",
            plan.path.split('?').next().unwrap_or("/"),
            run["score"]
        ),
    );
    let mut s = state().lock().unwrap();
    s.push_run(run.clone());
    save(&s);
    Ok(run)
}

// ---- optional full Lighthouse -----------------------------------------------------------------

fn on_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

/// The command prefix that runs Lighthouse here, found once (a `--version` probe, 20 s cap).
async fn full_cmd() -> Option<&'static Vec<String>> {
    static CMD: tokio::sync::OnceCell<Option<Vec<String>>> = tokio::sync::OnceCell::const_new();
    CMD.get_or_init(|| async {
        for c in [
            vec!["lighthouse"],
            vec!["npx", "--no-install", "lighthouse"],
        ] {
            if !on_path(c[0]) {
                continue;
            }
            let mut cmd = tokio::process::Command::new(c[0]);
            cmd.args(&c[1..])
                .arg("--version")
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true);
            if let Ok(Ok(o)) = timeout(Duration::from_secs(20), cmd.output()).await {
                if o.status.success() {
                    return Some(c.iter().map(|s| s.to_string()).collect());
                }
            }
        }
        None
    })
    .await
    .as_ref()
}

fn category_scores(out: &[u8]) -> Option<Value> {
    let v: Value = serde_json::from_slice(out).ok()?;
    let cats = v["categories"].as_object()?;
    let m: serde_json::Map<String, Value> = cats
        .iter()
        .filter_map(|(k, c)| {
            Some((
                k.clone(),
                json!({"title": c["title"], "score": (c["score"].as_f64()? * 100.0).round()}),
            ))
        })
        .collect();
    (!m.is_empty()).then_some(Value::Object(m))
}

/// Chrome does its own DNS lookup, so a remote run pins the audited host to the address already
/// checked as public and fails every other name (a page cannot steer Chrome at a private address).
pub(crate) fn chrome_flags(pin: Option<(&str, std::net::IpAddr)>) -> String {
    match pin {
        None => "--chrome-flags=--headless=new".into(),
        Some((host, ip)) => {
            let ip = if ip.is_ipv6() {
                format!("[{ip}]")
            } else {
                ip.to_string()
            };
            format!("--chrome-flags=--headless=new --host-resolver-rules=\"MAP {host} {ip},MAP * ~NOTFOUND\"")
        }
    }
}

async fn run_full(
    site: String,
    url: String,
    cmd: &'static Vec<String>,
    flags: String,
    meta: Value,
) {
    use tokio::io::AsyncReadExt;
    let outcome = async {
        let mut c = tokio::process::Command::new(&cmd[0]);
        c.args(&cmd[1..])
            .arg(&url)
            .args(["--output=json", "--output-path=stdout", "--quiet"])
            .arg(&flags)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let mut child = c.spawn().map_err(|e| e.to_string())?;
        let mut out = child.stdout.take().ok_or("no stdout")?;
        let work = async {
            let mut buf = vec![];
            let _ = (&mut out)
                .take(FULL_OUT_MAX as u64)
                .read_to_end(&mut buf)
                .await;
            let st = child.wait().await.map_err(|e| e.to_string())?;
            Ok::<_, String>((st.success(), buf))
        };
        let (ok, buf) = timeout(FULL_TIMEOUT, work)
            .await
            .map_err(|_| "Lighthouse took longer than 90 s and was stopped".to_string())??;
        category_scores(&buf).ok_or_else(|| {
            if ok {
                "Lighthouse printed no category scores".to_string()
            } else {
                "Lighthouse failed (is Chrome installed?)".to_string()
            }
        })
    }
    .await;
    let mut rec = match outcome {
        Ok(scores) => json!({"at_ms": now_ms(), "url": url, "ok": true, "scores": scores}),
        Err(e) => json!({"at_ms": now_ms(), "url": url, "ok": false, "error": e}),
    };
    if let (Some(m), Some(r)) = (meta.as_object(), rec.as_object_mut()) {
        r.extend(m.clone());
    }
    let mut s = state().lock().unwrap();
    s.full.insert(site, rec);
    while s.full.len() > MAX_SITES {
        let k = s.full.keys().next().cloned().unwrap();
        s.full.remove(&k);
    }
    save(&s);
    *FULL_SITE.lock().unwrap() = None;
    FULL_BUSY.store(false, Ordering::SeqCst);
}

async fn start_full(site: &str) -> Result<(), String> {
    let cmd = full_cmd()
        .await
        .ok_or("Lighthouse is not installed (npm i -g lighthouse)")?;
    let host = site_host(site)?;
    if FULL_BUSY
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("a Lighthouse run is already in progress".into());
    }
    let url = match prepare(&host, "/").await {
        Ok((_, https)) => format!("{}://{host}/", if https { "https" } else { "http" }),
        Err(e) => {
            FULL_BUSY.store(false, Ordering::SeqCst);
            return Err(e);
        }
    };
    *FULL_SITE.lock().unwrap() = Some(site.to_string());
    tokio::spawn(run_full(
        site.to_string(),
        url,
        cmd,
        chrome_flags(None),
        json!({}),
    ));
    Ok(())
}

/// Real Lighthouse against a real site, with Chrome pinned to the checked address.
async fn start_full_remote(plan: Remote) -> Result<(), String> {
    let cmd = full_cmd()
        .await
        .ok_or("Lighthouse is not installed (npm i -g lighthouse)")?;
    if !REMOTE_WINDOW.allow(REMOTE_PER_MIN, Duration::from_secs(60)) {
        return Err(format!(
            "at most {REMOTE_PER_MIN} runs against real sites a minute; wait a little"
        ));
    }
    if FULL_BUSY
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("a Lighthouse run is already in progress".into());
    }
    let target = match crate::loadtest::remote_target(&plan.r.t, &plan.path, 1, 20).await {
        Ok(t) => t,
        Err(e) => {
            FULL_BUSY.store(false, Ordering::SeqCst);
            return Err(e);
        }
    };
    // No query string reaches the process list, the history file or the audit line.
    let url = format!(
        "{}{}",
        plan.r.t.origin(),
        plan.path.split('?').next().unwrap_or("/")
    );
    let flags = chrome_flags(Some((&plan.r.t.host, target.addr.ip())));
    crate::envtarget::audit(
        "lighthouse-full",
        &plan.r.env,
        &plan.r.t.origin(),
        &format!("path={}", plan.path.split('?').next().unwrap_or("/")),
    );
    *FULL_SITE.lock().unwrap() = Some(plan.key.clone());
    let meta = json!({"environment": plan.r.env, "target": plan.r.t.origin()});
    tokio::spawn(run_full(plan.key, url, cmd, flags, meta));
    Ok(())
}

// ---- viewer --------------------------------------------------------------------------------------

pub const PAGE: &str = include_str!("lighthouse.html");

pub fn handles(path: &str) -> bool {
    matches!(
        path,
        "/lighthouse" | "/lighthouse.json" | "/lighthouse/run" | "/lighthouse/full"
    )
}

pub async fn handle(req: Request<hyper::body::Incoming>) -> Response<crate::dumps::DumpsBody> {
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
    let json_reply =
        |v: Value| crate::tinker::reply(StatusCode::OK, "application/json", &v.to_string());
    match (req.method().clone(), req.uri().path()) {
        (Method::GET, "/lighthouse") => {
            crate::tinker::reply(StatusCode::OK, "text/html; charset=utf-8", PAGE)
        }
        (Method::GET, "/lighthouse.json") => {
            let mut v = state().lock().unwrap().view();
            v["sites"] = json!(crate::tinker::site_names());
            // Origins only: the page shows what a click would audit, never a path or query.
            v["links"] = crate::envtarget::links_overview();
            v["auditing"] = json!(AUDITING.load(Ordering::SeqCst));
            v["full_running"] = json!(FULL_SITE.lock().unwrap().clone());
            // The probe runs once; the first page load pays for it.
            v["full_available"] = json!(full_cmd().await.is_some());
            json_reply(v)
        }
        (Method::POST, p @ ("/lighthouse/run" | "/lighthouse/full")) => {
            if !token {
                return plain(StatusCode::FORBIDDEN, "forbidden");
            }
            let full = p.ends_with("full");
            let Ok(raw) = http_body_util::Limited::new(req.into_body(), 4096)
                .collect()
                .await
                .map(|c| c.to_bytes())
            else {
                return plain(StatusCode::BAD_REQUEST, "bad body");
            };
            let v: Value = serde_json::from_slice(&raw).unwrap_or_default();
            let site = v["site"].as_str().unwrap_or("").to_lowercase();
            // A real site: `env` (the site's staging/production link) or a typed `url`, and `confirm`.
            // Everything else is the local audit, exactly as before.
            let env = v["env"].as_str().unwrap_or("").trim().to_lowercase();
            let url = v["url"].as_str().map(str::trim).filter(|u| !u.is_empty());
            if url.is_some() || !(env.is_empty() || env == "local") {
                let (path, confirm) = (v["path"].as_str(), v["confirm"].as_bool() == Some(true));
                return json_reply(
                    if full {
                        match Remote::plan(&site, &env, url, path, confirm) {
                            Ok(plan) => start_full_remote(plan).await.map(|()| json!({"ok": true})),
                            Err(e) => Err(e),
                        }
                    } else {
                        run_remote(&site, &env, url, path, confirm)
                            .await
                            .map(|run| json!({"ok": true, "run": run}))
                    }
                    .unwrap_or_else(|e| json!({"ok": false, "error": e})),
                );
            }
            json_reply(if full {
                match start_full(&site).await {
                    Ok(()) => json!({"ok": true}),
                    Err(e) => json!({"ok": false, "error": e}),
                }
            } else {
                match run_audit(&site, v["path"].as_str().unwrap_or("/")).await {
                    Ok(run) => json!({"ok": true, "run": run}),
                    Err(e) => json!({"ok": false, "error": e}),
                }
            })
        }
        _ => plain(StatusCode::NOT_FOUND, "not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = r#"<!doctype html><html lang="en"><head>
        <!-- <script src="/commented.js"></script> -->
        <title> Hello  </title>
        <meta name="viewport" content="width=device-width">
        <META NAME="Description" CONTENT="A page">
        <link rel="stylesheet" href="/app.css?v=3"><link rel="preload" href="/font.woff2">
        <link rel='stylesheet' href=theme.css>
        <script src="/blocking.js"></script>
        <script src="/a.js" defer></script><script src="/b.js" async></script><script type="module" src="/m.js"></script>
        <script>var x = "<img src='/inline-trap.png'>";</script>
        <style>.a{background:url(/nope.png)}</style>
        </head><body>
        <img src="/logo.png" alt="Logo" width="10" height="10">
        <img src=hero.jpg alt="">
        <img src="/raw.png" data-note="a > b">
        <script src="https://cdn.example.com/lib.js"></script>
        </body></html>"#;

    #[test]
    fn extracts_head_metadata_assets_and_images() {
        let p = parse_html(DOC);
        assert_eq!(p.title.as_deref(), Some("Hello"));
        assert!(p.viewport && p.description);
        assert_eq!(p.styles, ["/app.css?v=3", "theme.css"]);
        assert_eq!(
            p.scripts,
            [
                "/blocking.js",
                "/a.js",
                "/b.js",
                "/m.js",
                "https://cdn.example.com/lib.js"
            ]
        );
        assert_eq!(p.blocking_scripts, ["/blocking.js"]); // defer/async/module and body scripts are fine
        assert_eq!(
            p.imgs.len(),
            3,
            "script/style bodies and comments are skipped"
        );
        assert_eq!(
            p.imgs[0],
            Img {
                src: "/logo.png".into(),
                alt: true,
                sized: true
            }
        );
        assert_eq!(
            p.imgs[1],
            Img {
                src: "hero.jpg".into(),
                alt: true,
                sized: false
            }
        ); // alt="" counts
        assert_eq!(
            p.imgs[2],
            Img {
                src: "/raw.png".into(),
                alt: false,
                sized: false
            }
        ); // '>' inside a quoted value
        let empty = parse_html("<html><head><title></title></head>");
        assert!(empty.title.is_none() && !empty.viewport && !empty.description);
        // Truncated and hostile input never panics or loops.
        parse_html("<img src=\"x");
        parse_html("<script src=a>");
        parse_html(&"<".repeat(100_000));
        parse_html("<title>é");
    }

    #[test]
    fn asset_urls_stay_on_the_site() {
        let l = |s: &str| Url::Local(s.into());
        assert_eq!(classify("a.test", "/", "/x.css"), l("/x.css"));
        assert_eq!(classify("a.test", "/", "x.css"), l("/x.css"));
        assert_eq!(classify("a.test", "/blog/post", "x.css"), l("/blog/x.css"));
        assert_eq!(
            classify("a.test", "/blog/post/", "../x.css?v=1"),
            l("/blog/x.css?v=1")
        );
        assert_eq!(
            classify("a.test", "/", "https://A.test/build/app.js#x"),
            l("/build/app.js")
        );
        assert_eq!(classify("a.test", "/", "//a.test:8443/x.js"), l("/x.js"));
        assert_eq!(
            classify("a.test", "/", "https://cdn.example.com/x.js"),
            Url::External
        );
        assert_eq!(classify("a.test", "/", "//evil.test/x.js"), Url::External);
        assert_eq!(
            classify("a.test", "/", "https://a.test.evil.com/x.js"),
            Url::External
        );
        assert_eq!(
            classify("a.test", "/", "data:image/png;base64,AAA"),
            Url::Skip
        );
        assert_eq!(classify("a.test", "/", "javascript:void(0)"), Url::Skip);
        assert_eq!(classify("a.test", "/", ""), Url::Skip);
        assert_eq!(classify("a.test", "/", "/a b.css"), Url::Skip);
    }

    fn base() -> Input {
        let mut headers = HashMap::new();
        for k in [
            "cache-control",
            "strict-transport-security",
            "x-content-type-options",
            "x-frame-options",
            "content-security-policy",
            "referrer-policy",
        ] {
            headers.insert(k.to_string(), "x".to_string());
        }
        Input {
            status: 200,
            ttfb_ms: 50.0,
            headers,
            html_bytes: 5000,
            transfer_bytes: 1500,
            encoded: true,
            https: true,
            page: Page {
                title: Some("t".into()),
                description: true,
                viewport: true,
                ..Default::default()
            },
            assets: vec![],
            external: 0,
        }
    }
    fn ids(i: &Input) -> Vec<&'static str> {
        evaluate(i).iter().map(|f| f.id).collect()
    }
    fn asset(
        kind: &'static str,
        url: &str,
        status: u16,
        bytes: usize,
        encoded: bool,
        cached: bool,
    ) -> Asset {
        Asset {
            kind,
            url: url.into(),
            status,
            bytes,
            encoded,
            cached,
        }
    }

    #[test]
    fn a_clean_page_scores_100_and_each_rule_fires_alone() {
        let i = base();
        assert!(evaluate(&i).is_empty());
        assert_eq!(score(&evaluate(&i)), 100);
        let case = |m: fn(&mut Input), want: &str, pts: u32| {
            let mut i = base();
            m(&mut i);
            let fs = evaluate(&i);
            assert_eq!(
                fs.iter().map(|f| f.id).collect::<Vec<_>>(),
                [want],
                "{want}"
            );
            assert_eq!(fs[0].points, pts, "{want}");
        };
        case(|i| i.status = 500, "status", 30);
        case(|i| i.ttfb_ms = 250.0, "ttfb", 7);
        case(|i| i.ttfb_ms = 900.0, "ttfb", 15);
        case(|i| i.html_bytes = 200_000, "html_size", 5);
        case(|i| i.html_bytes = 600_000, "html_size", 10);
        case(|i| i.encoded = false, "compression", 8);
        let mut tiny = base();
        tiny.encoded = false;
        tiny.html_bytes = 800;
        assert!(
            evaluate(&tiny).is_empty(),
            "under 1400 B is not worth compressing"
        );
    }

    #[test]
    fn head_image_security_and_transport_rules() {
        let case = |m: fn(&mut Input), want: &[&str]| {
            let mut i = base();
            m(&mut i);
            assert_eq!(ids(&i), want);
        };
        case(
            |i| {
                i.headers.clear();
                i.https = false;
            },
            &["doc_cache", "https", "xcto", "framing", "csp", "referrer"],
        );
        case(
            |i| {
                i.headers.remove("strict-transport-security");
            },
            &["hsts"],
        );
        case(
            |i| {
                i.headers.remove("x-frame-options");
                i.headers.insert(
                    "content-security-policy".into(),
                    "frame-ancestors 'none'".into(),
                );
            },
            &[],
        );
        case(|i| i.page.title = None, &["title"]);
        case(|i| i.page.description = false, &["description"]);
        case(|i| i.page.viewport = false, &["viewport"]);
        case(
            |i| i.page.blocking_scripts = vec!["/a.js".into(); 5],
            &["blocking_scripts"],
        );
        case(
            |i| {
                i.page.imgs = vec![Img {
                    src: "/a".into(),
                    alt: false,
                    sized: true,
                }]
            },
            &["img_alt"],
        );
        case(
            |i| {
                i.page.imgs = vec![Img {
                    src: "/a".into(),
                    alt: true,
                    sized: false,
                }]
            },
            &["img_size"],
        );
        let mut i = base();
        i.page.blocking_scripts = vec!["/a.js".into(); 5];
        assert_eq!(evaluate(&i)[0].points, 12, "capped");
    }

    #[test]
    fn asset_rules_use_measured_sizes_and_headers() {
        let mut i = base();
        i.assets = vec![
            asset("css", "/ok.css", 200, 5000, true, true),
            asset("js", "/big.js", 200, 90_000, false, true),
            asset("js", "/nocache.js", 200, 900, false, false),
            asset("img", "/gone.png", 404, 0, false, false),
        ];
        let fs = evaluate(&i);
        let by = |id: &str| fs.iter().find(|f| f.id == id).map(|f| f.detail.clone());
        assert!(by("asset_compression").unwrap().contains("/big.js"));
        assert!(
            !by("asset_compression").unwrap().contains("nocache"),
            "under 1400 B is not worth compressing"
        );
        assert!(by("asset_cache").unwrap().contains("/nocache.js"));
        assert!(
            !by("asset_cache").unwrap().contains("gone"),
            "a 404 is reported once, as an error"
        );
        assert!(by("asset_errors").unwrap().contains("/gone.png -> 404"));
        i.assets = vec![asset("js", "/huge.js", 200, 3_000_000, true, true)];
        assert_eq!(ids(&i), ["weight"]);
        i.assets = (0..61)
            .map(|n| asset("img", &format!("/{n}.png"), 200, 10, true, true))
            .collect();
        assert_eq!(ids(&i), ["requests"]);
        i.assets.clear();
        i.external = 61;
        assert_eq!(ids(&i), ["requests"]);
    }

    #[test]
    fn cache_header_parsing() {
        let h = |k: &str, v: &str| HashMap::from([(k.to_string(), v.to_string())]);
        assert!(is_cached(&h(
            "cache-control",
            "public, max-age=31536000, immutable"
        )));
        assert!(is_cached(&h("expires", "Wed, 21 Oct 2037 07:28:00 GMT")));
        assert!(!is_cached(&h("cache-control", "no-cache, private")));
        assert!(!is_cached(&h("cache-control", "max-age=0")));
        assert!(!is_cached(&HashMap::new()));
    }

    #[test]
    fn score_is_100_minus_points_and_never_negative() {
        let fs = [f("a", 30, "", ""), f("b", 15, "", "")];
        assert_eq!(score(&fs), 55);
        assert_eq!(score(&[]), 100);
        let many: Vec<_> = (0..20).map(|_| f("x", 20, "", "")).collect();
        assert_eq!(score(&many), 0);
        assert_eq!((sev(2), sev(3), sev(8)), ("info", "warn", "bad"));
    }

    #[test]
    fn history_is_capped_diffed_against_the_previous_run_and_bounded_by_site() {
        let run = |site: &str, score: u32, ids: &[&str]| {
            json!({"site": site, "score": score, "ttfb_ms": 100.0 + score as f64, "total_bytes": 1000, "requests": 3,
                "findings": ids.iter().map(|i| json!({"id": i, "title": i, "points": 5})).collect::<Vec<_>>()})
        };
        let mut s = State::default();
        for n in 0..25 {
            s.push_run(run("a", 50 + n, &["viewport"]));
        }
        assert_eq!(s.runs["a"].len(), KEEP);
        s.push_run(run("a", 90, &["title"]));
        let v = s.view();
        let r = &v["runs"]["a"];
        assert_eq!(r[0]["score"], 90);
        assert_eq!(r[0]["diff"]["score"], 90.0 - 74.0);
        assert_eq!(r[0]["diff"]["new"][0]["id"], "title");
        assert_eq!(r[0]["diff"]["resolved"][0]["id"], "viewport");
        assert!(
            r[KEEP - 1]["diff"].is_null(),
            "the oldest run has nothing to diff against"
        );
        for n in 0..(MAX_SITES + 5) {
            s.push_run(run(&format!("s{n}"), 1, &[]));
        }
        assert!(s.runs.len() <= MAX_SITES);
    }

    /// A one-shot http server: every request gets `route(path)`'s (status, headers, body).
    async fn serve(route: fn(&str) -> (u16, &'static str, String)) -> std::net::SocketAddr {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = l.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let (code, hdr, body) = route(&path);
                    let _ = s.write_all(format!("HTTP/1.1 {code} X\r\ncontent-length: {}\r\nconnection: close\r\n{hdr}\r\n{body}", body.len()).as_bytes()).await;
                });
            }
        });
        addr
    }

    fn pinned(addr: std::net::SocketAddr, host: &str, path: &str) -> Target {
        Target {
            addr,
            host: host.into(),
            path: path.into(),
            tls: None,
            gap: None,
        }
    }

    #[tokio::test]
    async fn a_remote_audit_labels_the_environment_and_keeps_no_query_string() {
        let addr = serve(|p| match p.split('?').next().unwrap() {
            "/page" => (200, "content-type: text/html\r\n", "<html><head><title>T</title><script src=\"/a.js?sig=SECRETSIG\"></script></head><body><img src=\"/gone.png?t=SECRETIMG\"></body></html>".into()),
            _ => (404, "", "no".into()),
        })
        .await;
        let run = audit_target(
            "shop",
            "staging.example.com",
            "/page?token=SECRETTOKEN",
            pinned(addr, "staging.example.com", "/page"),
            false,
            true,
        )
        .await
        .unwrap();
        let text = run.to_string();
        assert!(
            !text.contains("SECRET"),
            "no query string reaches a run record: {text}"
        );
        assert_eq!(run["path"], "/page");
        assert_eq!(
            run["assets"]["js"]["count"], 1,
            "same-host assets are measured through the pinned address"
        );
        assert!(run["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["id"] == "asset_errors"
                && f["detail"].as_str().unwrap().contains("/gone.png -> 404")));
        // The record is tagged by the caller and filed under site@environment.
        let plan = Remote::plan(
            "shop",
            "prod",
            Some("https://staging.example.com/page"),
            None,
            true,
        )
        .unwrap();
        let mut run = run;
        plan.tag(&mut run);
        assert_eq!(
            (
                run["environment"].as_str(),
                run["key"].as_str(),
                run["target"].as_str()
            ),
            (
                Some("production"),
                Some("shop@production"),
                Some("https://staging.example.com")
            )
        );
        let mut s = State::default();
        s.push_run(run);
        s.push_run(json!({"site": "shop", "score": 1}));
        assert_eq!(
            s.runs.keys().map(String::as_str).collect::<Vec<_>>(),
            ["shop", "shop@production"],
            "production never diffs against local"
        );
    }

    #[tokio::test]
    async fn a_redirect_is_reported_not_followed() {
        let addr = serve(|_| {
            (
                301,
                "location: https://www.example.com/home?utm=SECRET\r\n",
                String::new(),
            )
        })
        .await;
        let run = audit_target(
            "s",
            "example.com",
            "/",
            pinned(addr, "example.com", "/"),
            false,
            true,
        )
        .await
        .unwrap();
        let f = run["findings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["id"] == "status")
            .unwrap();
        assert!(
            f["detail"]
                .as_str()
                .unwrap()
                .contains("https://www.example.com/home ")
                && !run.to_string().contains("SECRET"),
            "{f}"
        );
    }

    #[tokio::test]
    async fn remote_runs_need_confirmation_a_real_url_and_a_public_address() {
        let no = |r: Result<Remote, String>| r.err().unwrap();
        assert!(no(Remote::plan(
            "",
            "staging",
            Some("https://x.example.com/"),
            None,
            false
        ))
        .contains("--i-own-this"));
        assert!(no(Remote::plan(
            "",
            "staging",
            Some("http://127.0.0.1:8080/"),
            None,
            true
        ))
        .contains("local"));
        assert!(no(Remote::plan(
            "",
            "staging",
            Some("https://u:p@x.example.com/"),
            None,
            true
        ))
        .contains("user:password"));
        assert!(no(Remote::plan(
            "",
            "staging",
            Some("https://x.example.com/"),
            Some("//evil"),
            true
        ))
        .contains("path"));
        let p = Remote::plan(
            "",
            "staging",
            Some("https://x.example.com:8443/a?b=1"),
            None,
            true,
        )
        .unwrap();
        assert_eq!(
            (p.key.as_str(), p.path.as_str()),
            ("x.example.com@staging", "/a?b=1"),
            "a typed URL is filed under its host"
        );
        assert_eq!(
            Remote::plan(
                "shop",
                "staging",
                Some("https://x.example.com/a"),
                Some("/b"),
                true
            )
            .unwrap()
            .path,
            "/b"
        );
        // A name that is not a public address is refused at connect time, before any request.
        for host in ["10.0.0.1", "169.254.169.254", "[::1]", "192.168.1.5"] {
            let t = paddock_core::target::Target::parse(&format!("https://{host}/")).unwrap();
            if t.is_local() {
                continue;
            }
            let e = crate::loadtest::remote_target(&t, "/", 1, 20)
                .await
                .err()
                .expect(host);
            assert!(e.contains("private, loopback or link-local"), "{host}: {e}");
        }
        assert!(
            crate::loadtest::remote_target(
                &paddock_core::target::Target::parse("https://8.8.8.8/").unwrap(),
                "/",
                1,
                20
            )
            .await
            .is_ok(),
            "a public literal is fine (no request is made)"
        );
    }

    #[test]
    fn full_lighthouse_is_pinned_to_the_checked_address() {
        assert_eq!(chrome_flags(None), "--chrome-flags=--headless=new");
        let f = chrome_flags(Some((
            "staging.example.com",
            "93.184.216.34".parse().unwrap(),
        )));
        assert_eq!(f, "--chrome-flags=--headless=new --host-resolver-rules=\"MAP staging.example.com 93.184.216.34,MAP * ~NOTFOUND\"");
        assert!(
            chrome_flags(Some(("a.example.com", "2606:4700::1111".parse().unwrap())))
                .contains("MAP a.example.com [2606:4700::1111],MAP * ~NOTFOUND")
        );
    }

    #[test]
    fn lighthouse_json_becomes_category_scores() {
        let out = br#"{"categories":{"performance":{"title":"Performance","score":0.874},"seo":{"title":"SEO","score":1},"pwa":{"title":"PWA","score":null}}}"#;
        let v = category_scores(out).unwrap();
        assert_eq!(v["performance"]["score"], 87.0);
        assert_eq!(v["seo"]["score"], 100.0);
        assert!(v.get("pwa").is_none());
        assert!(category_scores(b"not json").is_none());
        assert!(category_scores(b"{}").is_none());
    }
}
