//! The `/mail` page: a Mailpit-style viewer over the `.eml` files the SMTP sink
//! ([`crate::mail`]) captures. Served on the dumps listener (loopback only).
//!
//! Untrusted content (the message) reaches the browser three ways, each boxed in:
//! JSON the page renders with `textContent` only; the HTML body in a sandboxed
//! `<iframe src="/mail/html?...">` whose response carries `CSP: sandbox` (no scripts,
//! no forms, no same-origin) and blocks remote loads unless asked; and attachments
//! as `Content-Disposition: attachment` + `nosniff` + a generic content type.
//! Anything that deletes, downloads an attachment or makes a request needs the token.

use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, Response, StatusCode};
use mail_parser::{MessageParser, MimeHeaders, PartType};
use serde_json::{json, Value};

use crate::dumps::DumpsBody;

pub const PAGE: &str = include_str!("mail.html");

const LIST_MAX: usize = 200;
/// Newest files a search will open (each up to `SEARCH_READ`).
const SEARCH_SCAN: usize = 300;
const HEAD_READ: usize = 64 * 1024;
const SEARCH_READ: usize = 1024 * 1024;
const FULL_READ: usize = 25 * 1024 * 1024;
const TEXT_MAX: usize = 256 * 1024;
const RAW_MAX: usize = 512 * 1024;
const LINKS_MAX: usize = 50;

pub fn handles(path: &str) -> bool {
    matches!(
        path,
        "/mail"
            | "/mail.json"
            | "/mail/html"
            | "/mail/attachment"
            | "/mail/delete"
            | "/mail/clear"
            | "/mail/links"
    )
}

fn dir() -> Option<PathBuf> {
    paddock_core::paths::mail_dir(None).ok()
}

/// Message ids are `<millis>-<seq>`; nothing else may reach the filesystem.
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 40 && id.bytes().all(|b| b.is_ascii_digit() || b == b'-')
}

fn path_of(id: &str) -> Option<PathBuf> {
    valid_id(id)
        .then(|| dir().map(|d| d.join(format!("{id}.eml"))))
        .flatten()
}

fn read_capped(path: &Path, cap: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut buf = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(cap as u64)
        .read_to_end(&mut buf)
        .ok()?;
    Some(buf)
}

/// Newest-first ids of the `.eml` files in `dir`.
fn ids(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let p = e.path();
                    if p.extension()? != "eml" {
                        return None;
                    }
                    p.file_stem()?.to_str().map(str::to_string)
                })
                .filter(|s| valid_id(s))
                .collect()
        })
        .unwrap_or_default();
    // Names are `<millis>-<seq>`; compare numerically so 9-... < 10-... .
    let key = |s: &str| {
        let (a, b) = s.split_once('-').unwrap_or((s, "0"));
        (
            a.parse::<u128>().unwrap_or(0),
            b.parse::<u64>().unwrap_or(0),
        )
    };
    v.sort_by(|a, b| key(b).cmp(&key(a)));
    v
}

/// Read-only feed for the request timeline: up to `cap` messages captured at or after
/// `since_ms` (the file name is the capture time), with mailbox and subject from the head.
pub(crate) fn since(since_ms: u64, cap: usize) -> Vec<crate::timeline::MailHit> {
    let Some(dir) = dir() else { return Vec::new() };
    let mut out = Vec::new();
    for id in ids(&dir).into_iter().take(cap * 3) {
        let at_ms = id
            .split('-')
            .next()
            .and_then(|m| m.parse::<u64>().ok())
            .unwrap_or(0);
        if at_ms < since_ms || out.len() >= cap {
            break; // newest first
        }
        let Some(raw) = read_capped(&dir.join(format!("{id}.eml")), HEAD_READ) else {
            continue;
        };
        let subject = MessageParser::default()
            .parse(&raw)
            .and_then(|m| m.subject().map(str::to_string))
            .unwrap_or_default();
        out.push(crate::timeline::MailHit {
            mailbox: mailbox_of(&raw),
            subject,
            id,
            at_ms,
        });
    }
    out
}

/// Mailbox from the `X-Paddock-Mailbox` header, read from the raw head.
fn mailbox_of(raw: &[u8]) -> String {
    let head = String::from_utf8_lossy(&raw[..raw.len().min(HEAD_READ)]);
    for line in head.lines() {
        if line.is_empty() {
            break;
        }
        if let Some((n, v)) = line.split_once(':') {
            let n = n.trim().to_ascii_lowercase();
            if n == "x-paddock-mailbox" || n == "x-dpl-mailbox" {
                return v.trim().to_string();
            }
        }
    }
    "(unattributed)".into()
}

fn addrs(a: Option<&mail_parser::Address<'_>>) -> String {
    a.map(|a| {
        a.iter()
            .filter_map(|x| x.address.as_deref())
            .collect::<Vec<_>>()
            .join(", ")
    })
    .unwrap_or_default()
}

/// Real HTML part only: `body_html` fabricates one from plain text.
fn html_of(m: &mail_parser::Message<'_>) -> Option<String> {
    m.html_part(0)
        .filter(|p| matches!(p.body, PartType::Html(_)))
        .and_then(|_| m.body_html(0))
        .map(|c| c.into_owned())
}
fn text_of(m: &mail_parser::Message<'_>) -> Option<String> {
    m.text_part(0)
        .filter(|p| matches!(p.body, PartType::Text(_)))
        .and_then(|_| m.body_text(0))
        .map(|c| c.into_owned())
}

fn strip_tags(html: &str) -> String {
    let (mut out, mut depth) = (String::with_capacity(html.len()), 0usize);
    for c in html.chars() {
        match c {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

fn mime_of(a: &mail_parser::MessagePart<'_>) -> String {
    a.content_type()
        .map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("octet-stream")))
        .unwrap_or_default()
}

fn matches(m: &mail_parser::Message<'_>, mailbox: &str, q: &str) -> bool {
    let hay = [
        m.subject().unwrap_or_default().to_string(),
        addrs(m.from()),
        addrs(m.to()),
        mailbox.to_string(),
        text_of(m).unwrap_or_default(),
        html_of(m).map(|h| strip_tags(&h)).unwrap_or_default(),
    ];
    hay.iter().any(|h| h.to_lowercase().contains(q))
}

/// The list. A search opens up to [`SEARCH_SCAN`] newest messages (first 1 MB each);
/// a plain listing reads only each head.
pub(crate) fn list_json(q: &str, mailbox: &str) -> Value {
    let Some(dir) = dir() else {
        return json!({"rows": [], "mailboxes": {}, "total": 0});
    };
    let all = ids(&dir);
    let q = q.trim().to_lowercase();
    let (read, scan) = if q.is_empty() {
        (HEAD_READ, all.len().min(LIST_MAX * 5))
    } else {
        (SEARCH_READ, all.len().min(SEARCH_SCAN))
    };
    let (mut rows, mut boxes) = (Vec::new(), std::collections::BTreeMap::<String, u64>::new());
    for id in &all[..scan] {
        let p = dir.join(format!("{id}.eml"));
        let Some(raw) = read_capped(&p, read) else {
            continue;
        };
        let Some(m) = MessageParser::default().parse(&raw) else {
            continue;
        };
        let mb = mailbox_of(&raw);
        if !mailbox.is_empty() && mb != mailbox {
            continue;
        }
        if !q.is_empty() && !matches(&m, &mb, &q) {
            continue;
        }
        *boxes.entry(mb.clone()).or_default() += 1;
        if rows.len() < LIST_MAX {
            let size = std::fs::metadata(&p)
                .map(|m| m.len())
                .unwrap_or(raw.len() as u64);
            rows.push(json!({"id": id, "mailbox": mb, "from": addrs(m.from()), "to": addrs(m.to()),
                "subject": m.subject().unwrap_or_default(), "date": m.date().map(|d| d.to_rfc3339()), "size": size,
                "environment": paddock_core::ingest::normalize_env(
                    m.header_raw(mail_parser::HeaderName::Other("X-Paddock-Env".into())).unwrap_or(""))}));
        }
    }
    json!({"rows": rows, "mailboxes": boxes, "total": all.len(), "list_cap": LIST_MAX, "scan_cap": SEARCH_SCAN})
}

fn trunc(s: &str, n: usize) -> (String, bool) {
    if s.len() <= n {
        (s.to_string(), false)
    } else {
        (
            s[..paddock_core::floor_char_boundary(s, n)].to_string(),
            true,
        )
    }
}

fn remote_resources(html: &str) -> usize {
    let lower = html.to_lowercase();
    lower
        .match_indices("http")
        .filter(|(i, _)| {
            let b = lower[..*i].trim_end_matches(['"', '\'', '(', ' ', '=']);
            ["src", "background", "poster", "url", "srcset"]
                .iter()
                .any(|a| b.ends_with(a))
        })
        .count()
}

/// Links in document order: anchors, then bare URLs in the text part.
fn extract_links(html: Option<&str>, text: Option<&str>) -> Vec<String> {
    let mut links: Vec<String> = Vec::new();
    let mut push = |u: String| {
        if !u.is_empty() && !links.contains(&u) {
            links.push(u);
        }
    };
    if let Some(html) = html {
        let lower = html.to_ascii_lowercase();
        for (i, _) in lower.match_indices("href=") {
            let rest = &html[i + 5..];
            let (quote, rest) = match rest.chars().next() {
                Some(q @ ('"' | '\'')) => (q, &rest[1..]),
                _ => (' ', rest),
            };
            let end = rest
                .find(quote)
                .unwrap_or_else(|| rest.find('>').unwrap_or(rest.len()));
            let u = rest[..end].trim().replace("&amp;", "&");
            if u.starts_with("http://") || u.starts_with("https://") {
                push(u);
            }
        }
    }
    for w in text.unwrap_or("").split_whitespace() {
        if w.starts_with("http://") || w.starts_with("https://") {
            push(w.trim_end_matches(['.', ',', ')', '>', ';']).to_string());
        }
    }
    links
}

/// Basic HTML checks: a plain-text alternative, and `<img>` without `alt`.
fn html_checks(html: Option<&str>, text: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    if html.is_some() && text.is_none() {
        out.push("No plain-text part: clients that can't show HTML will see nothing.".to_string());
    }
    if let Some(html) = html {
        let lower = html.to_ascii_lowercase();
        let mut missing = 0;
        for (i, _) in lower.match_indices("<img") {
            if !lower[i + 4..].starts_with(|c: char| c.is_ascii_whitespace() || c == '/') {
                continue;
            }
            let end = lower[i..].find('>').map_or(lower.len(), |e| i + e);
            if !lower[i..end]
                .split_whitespace()
                .any(|a| a == "alt" || a.starts_with("alt="))
            {
                missing += 1;
            }
        }
        if missing > 0 {
            out.push(format!("{missing} image(s) missing an alt attribute."));
        }
    }
    out
}

pub(crate) fn detail_json(id: &str) -> Value {
    let Some(p) = path_of(id) else {
        return json!({"error": "bad id"});
    };
    let Some(raw) = read_capped(&p, FULL_READ) else {
        return json!({"error": "not found"});
    };
    let Some(m) = MessageParser::default().parse(&raw) else {
        return json!({"error": "not a parsable message"});
    };
    let (text, html) = (text_of(&m), html_of(&m));
    let headers: Vec<_> = m
        .headers_raw()
        .map(|(n, v)| json!([n.to_string(), v.trim()]))
        .collect();
    let attachments: Vec<_> = m
        .attachments()
        .enumerate()
        .map(|(i, a)| {
            json!({"index": i, "name": a.attachment_name().unwrap_or("(unnamed)"), "mime": mime_of(a),
                "size": a.contents().len(), "inline": a.content_id().is_some()})
        })
        .collect();
    let mut links = extract_links(html.as_deref(), text.as_deref());
    let links_total = links.len();
    links.truncate(LINKS_MAX);
    let (raw_s, raw_cut) = trunc(&String::from_utf8_lossy(&raw), RAW_MAX);
    let (text_s, text_cut) = trunc(text.as_deref().unwrap_or(""), TEXT_MAX);
    json!({"id": id, "mailbox": mailbox_of(&raw), "from": addrs(m.from()), "to": addrs(m.to()), "cc": addrs(m.cc()),
        "subject": m.subject().unwrap_or_default(), "date": m.date().map(|d| d.to_rfc3339()), "size": raw.len(),
        "text": text.as_ref().map(|_| text_s), "text_truncated": text_cut, "has_html": html.is_some(),
        "remote_resources": html.as_deref().map(remote_resources).unwrap_or(0),
        "headers": headers, "attachments": attachments, "raw": raw_s, "raw_truncated": raw_cut,
        "links": links, "links_total": links_total, "checks": html_checks(html.as_deref(), text.as_deref())})
}

/// HTML body with `cid:` images inlined as `data:` URIs.
fn html_body(id: &str) -> Option<String> {
    let raw = read_capped(&path_of(id)?, FULL_READ)?;
    let m = MessageParser::default().parse(&raw)?;
    let mut html = html_of(&m)?;
    for a in m.attachments() {
        if let Some(cid) = a.content_id().map(|c| c.trim_matches(['<', '>'])) {
            let mime = mime_of(a);
            // Only image types become data: URIs; anything else stays a dead cid:.
            if mime.starts_with("image/") && !mime.contains(['"', '\'', ';', ' ']) {
                html = html.replace(
                    &format!("cid:{cid}"),
                    &format!("data:{mime};base64,{}", B64.encode(a.contents())),
                );
            }
        }
    }
    Some(html)
}

fn attachment(id: &str, n: usize) -> Option<(String, Vec<u8>)> {
    let raw = read_capped(&path_of(id)?, FULL_READ)?;
    let m = MessageParser::default().parse(&raw)?;
    let a = m.attachments().nth(n)?;
    Some((
        a.attachment_name().unwrap_or("attachment").to_string(),
        a.contents().to_vec(),
    ))
}

/// A header-safe download name: no path, quotes, or control characters.
fn safe_filename(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .take(100)
        .collect();
    let s = s.trim_matches(['.', ' ']);
    if s.is_empty() {
        "attachment".into()
    } else {
        s.to_string()
    }
}

/// CSP for the sandboxed HTML body. Remote loads only when the reader opts in.
fn body_csp(remote: bool) -> &'static str {
    if remote {
        "default-src 'none'; img-src data: http: https:; style-src 'unsafe-inline' https: http:; font-src data: https: http:; sandbox; frame-ancestors 'self'"
    } else {
        "default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:; sandbox; frame-ancestors 'self'"
    }
}

fn resp(status: StatusCode, headers: &[(&str, String)], body: Vec<u8>) -> Response<DumpsBody> {
    let mut b = Response::builder()
        .status(status)
        .header("cache-control", "no-store")
        .header("x-content-type-options", "nosniff");
    for (k, v) in headers {
        b = b.header(*k, v.as_str());
    }
    b.body(
        Full::new(Bytes::from(body))
            .map_err(|e: std::convert::Infallible| match e {})
            .boxed(),
    )
    .unwrap()
}

fn plain(s: StatusCode, m: &str) -> Response<DumpsBody> {
    resp(s, &[("content-type", "text/plain".into())], m.into())
}
fn jreply(v: Value) -> Response<DumpsBody> {
    resp(
        StatusCode::OK,
        &[("content-type", "application/json".into())],
        v.to_string().into_bytes(),
    )
}

/// `(host, path)` when `url` points at one of our sites on a default port; only
/// those are ever requested. Userinfo and non-default ports are never "local".
fn local_target(url: &str, hosts: &[String]) -> Option<(String, String)> {
    let (rest, scheme_port) = url
        .strip_prefix("https://")
        .map(|r| (r, 443))
        .or_else(|| url.strip_prefix("http://").map(|r| (r, 80)))?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (auth, tail) = rest.split_at(end);
    if auth.contains('@') {
        return None;
    }
    let host = match auth.rsplit_once(':') {
        Some((h, p)) if p.parse::<u16>().ok() == Some(scheme_port) => h,
        Some(_) => return None,
        None => auth,
    }
    .to_ascii_lowercase();
    if !hosts.contains(&host) {
        return None;
    }
    let tail = tail.split('#').next().unwrap_or("");
    let path = if tail.starts_with('/') {
        tail.to_string()
    } else {
        format!("/{tail}")
    };
    path.bytes()
        .all(|b| b.is_ascii_graphic())
        .then_some((host, path))
}

fn site_hosts() -> Vec<String> {
    let Ok(p) = paddock_core::paths::local_config(None) else {
        return vec![];
    };
    let Ok(cfg) = paddock_core::config::LocalConfig::load(&p) else {
        return vec![];
    };
    paddock_core::sites::resolve(&cfg)
        .into_iter()
        .map(|s| s.host().to_ascii_lowercase())
        .collect()
}

/// HEAD through this daemon's own proxy as `host`, so it can only reach a local site.
async fn head(host: String, path: String) -> Value {
    let run = async {
        let req = Request::builder()
            .method("HEAD")
            .uri(&path)
            .header("host", &host)
            .body(Full::new(Bytes::new()))?;
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], crate::webhooks::http_port()));
        let io = hyper_util::rt::TokioIo::new(tokio::net::TcpStream::connect(addr).await?);
        let (mut tx, conn) = hyper::client::conn::http1::handshake(io).await?;
        tokio::spawn(conn);
        anyhow::Ok(tx.send_request(req).await?.status().as_u16())
    };
    match tokio::time::timeout(Duration::from_secs(5), run).await {
        Err(_) => json!({"error": "timed out", "broken": true}),
        Ok(Err(e)) => json!({"error": e.to_string(), "broken": true}),
        // 3xx is a working link (often http -> https).
        Ok(Ok(s)) => json!({"status": s, "broken": s >= 400}),
    }
}

async fn check_links(id: &str) -> Value {
    let d = detail_json(id);
    let hosts = site_hosts();
    let urls: Vec<String> = d["links"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let jobs: Vec<_> = urls
        .iter()
        .map(|u| local_target(u, &hosts).map(|(h, p)| tokio::spawn(head(h, p))))
        .collect();
    let mut out = Vec::new();
    for (u, j) in urls.into_iter().zip(jobs) {
        out.push(match j {
            None => json!({"url": u, "local": false}),
            Some(j) => {
                let mut r = j
                    .await
                    .unwrap_or_else(|_| json!({"error": "failed", "broken": true}));
                r["url"] = u.into();
                r["local"] = true.into();
                r
            }
        });
    }
    json!({"links": out})
}

pub(crate) fn delete(id: &str) -> bool {
    path_of(id).is_some_and(|p| std::fs::remove_file(p).is_ok())
}

pub(crate) fn clear(mailbox: &str) -> usize {
    let Some(dir) = dir() else { return 0 };
    let mut n = 0;
    for id in ids(&dir) {
        let p = dir.join(format!("{id}.eml"));
        if (mailbox.is_empty()
            || read_capped(&p, HEAD_READ).is_some_and(|r| mailbox_of(&r) == mailbox))
            && std::fs::remove_file(&p).is_ok()
        {
            n += 1;
        }
    }
    n
}

pub async fn handle(req: Request<hyper::body::Incoming>) -> Response<DumpsBody> {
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
    let token = crate::tinker::token_ok(hdr("x-paddock-tinker").as_deref());
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    let q = |k: &str| {
        let pre = format!("{k}=");
        req.uri()
            .query()
            .and_then(|q| q.split('&').find_map(|p| p.strip_prefix(pre.as_str())))
            .map(|v| {
                percent_encoding::percent_decode_str(&v.replace('+', " "))
                    .decode_utf8_lossy()
                    .into_owned()
            })
    };
    match (&method, path.as_str()) {
        (&Method::GET, "/mail") => resp(
            StatusCode::OK,
            &[
                ("content-type", "text/html; charset=utf-8".into()),
                (
                    "content-security-policy",
                    "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-src 'self'; frame-ancestors 'none'".into(),
                ),
            ],
            crate::tinker::expand_ui(PAGE).into_owned().into_bytes(),
        ),
        (&Method::GET, "/mail.json") => {
            let (id, s, mb) = (q("id"), q("q").unwrap_or_default(), q("mailbox").unwrap_or_default());
            let v = tokio::task::spawn_blocking(move || match id {
                Some(id) => detail_json(&id),
                None => list_json(&s, &mb),
            })
            .await
            .unwrap_or_default();
            jreply(v)
        }
        (&Method::GET, "/mail/html") => {
            let (id, remote) = (q("id").unwrap_or_default(), q("remote").as_deref() == Some("1"));
            match tokio::task::spawn_blocking(move || html_body(&id)).await.ok().flatten() {
                Some(h) => resp(
                    StatusCode::OK,
                    &[
                        ("content-type", "text/html; charset=utf-8".into()),
                        ("content-security-policy", body_csp(remote).into()),
                        ("referrer-policy", "no-referrer".into()),
                    ],
                    h.into_bytes(),
                ),
                None => plain(StatusCode::NOT_FOUND, "no HTML body"),
            }
        }
        _ if !token => plain(StatusCode::FORBIDDEN, "forbidden"),
        (&Method::GET, "/mail/attachment") => {
            let (id, n) = (q("id").unwrap_or_default(), q("n").and_then(|n| n.parse::<usize>().ok()));
            let found = match n {
                Some(n) => tokio::task::spawn_blocking(move || attachment(&id, n)).await.ok().flatten(),
                None => None,
            };
            match found {
                Some((name, bytes)) => resp(
                    StatusCode::OK,
                    &[
                        ("content-type", "application/octet-stream".into()),
                        ("content-disposition", format!("attachment; filename=\"{}\"", safe_filename(&name))),
                        ("content-security-policy", "sandbox".into()),
                    ],
                    bytes,
                ),
                None => plain(StatusCode::NOT_FOUND, "no such attachment"),
            }
        }
        (&Method::POST, "/mail/delete" | "/mail/clear" | "/mail/links") => {
            let Ok(raw) = http_body_util::Limited::new(req.into_body(), 4096).collect().await.map(|c| c.to_bytes()) else {
                return plain(StatusCode::BAD_REQUEST, "bad body");
            };
            let v: Value = serde_json::from_slice(&raw).unwrap_or_default();
            let (id, mb) = (v["id"].as_str().unwrap_or("").to_string(), v["mailbox"].as_str().unwrap_or("").to_string());
            jreply(match path.as_str() {
                "/mail/delete" => json!({"ok": delete(&id)}),
                "/mail/clear" => json!({"ok": true, "deleted": tokio::task::spawn_blocking(move || clear(&mb)).await.unwrap_or(0)}),
                _ => check_links(&id).await,
            })
        }
        _ => plain(StatusCode::NOT_FOUND, "not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIME: &str = "X-Paddock-Mailbox: blog\nFrom: a@blog.test\nTo: u@x.test\nSubject: Reset\nMIME-Version: 1.0\n\
Content-Type: multipart/mixed; boundary=B\n\n--B\nContent-Type: text/html\n\n<p><img src=\"cid:c1\"><img src=\"http://t.example/p.gif\" alt=\"\">\
<a href=\"http://blog.test/reset?a=1&amp;b=2\">go</a></p>\n--B\nContent-Type: image/png\nContent-ID: <c1>\nContent-Transfer-Encoding: base64\n\niVBORw==\n\
--B\nContent-Type: text/plain\nContent-Disposition: attachment; filename=\"x.txt\"\n\nhello\n--B--\n";

    #[test]
    fn ids_cannot_escape_the_mail_dir() {
        assert!(valid_id("1733-0"));
        for bad in ["", "../x", "1/2", "1733-0.eml", "a", "1 2"] {
            assert!(!valid_id(bad), "{bad}");
        }
    }

    #[test]
    fn parses_mailbox_links_attachments_and_checks() {
        let m = MessageParser::default().parse(MIME.as_bytes()).unwrap();
        assert_eq!(mailbox_of(MIME.as_bytes()), "blog");
        assert_eq!(m.attachments().count(), 2);
        let (html, text) = (html_of(&m), text_of(&m));
        assert_eq!(
            extract_links(html.as_deref(), text.as_deref()),
            vec!["http://blog.test/reset?a=1&b=2"]
        );
        let checks = html_checks(html.as_deref(), text.as_deref());
        // The cid image has no alt; the tracker has alt="" (valid).
        assert!(
            checks.iter().any(|c| c.starts_with("1 image")),
            "{checks:?}"
        );
        assert_eq!(remote_resources(html.as_deref().unwrap()), 1);
        assert!(html_checks(Some("<p>x</p>"), None)
            .iter()
            .any(|c| c.contains("No plain-text")));
    }

    #[test]
    fn alt_check_ignores_non_img_tags_and_alt_in_urls() {
        assert!(html_checks(Some("<imgx src=a><p alt>"), Some("t")).is_empty());
        assert_eq!(html_checks(Some("<img src='alt=1'>"), Some("t")).len(), 1);
        assert!(html_checks(Some("<img alt=\"x\" src=a>"), Some("t")).is_empty());
    }

    #[test]
    fn only_default_port_local_hosts_are_checked() {
        let hosts = vec!["blog.test".to_string()];
        assert_eq!(
            local_target("https://Blog.test/a?b=1#f", &hosts),
            Some(("blog.test".into(), "/a?b=1".into()))
        );
        assert_eq!(
            local_target("http://blog.test", &hosts),
            Some(("blog.test".into(), "/".into()))
        );
        assert_eq!(
            local_target("http://blog.test:80/x", &hosts).map(|t| t.1),
            Some("/x".into())
        );
        for bad in [
            "http://evil.com/",
            "http://blog.test:9912/x",
            "http://blog.test@evil.com/",
            "http://blog.test.evil.com/",
            "http://blog.test:80@127.0.0.1/",
            "ftp://blog.test/",
        ] {
            assert_eq!(local_target(bad, &hosts), None, "{bad}");
        }
    }

    #[test]
    fn download_names_and_csp_are_locked_down() {
        assert_eq!(safe_filename("../x\"y\r\n.txt"), "_x_y__.txt");
        assert_eq!(safe_filename("..."), "attachment");
        assert!(body_csp(false).contains("sandbox") && !body_csp(false).contains("http"));
        assert!(!body_csp(true).contains("script-src") && body_csp(true).contains("sandbox"));
        assert_eq!(trunc(&"é".repeat(10), 5), ("éé".to_string(), true));
    }
}
