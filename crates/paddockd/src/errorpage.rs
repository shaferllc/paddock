//! The error page: what the proxy shows instead of a blank screen when a site fails.
//!
//! It acts only on a browser navigation (the debug bar's rules, plus: not shared, not from the
//! LAN, because the page shows source code and local paths) whose response is a 500/502/504 AND
//! either
//! * the proxy itself produced the failure (php-fpm unreachable, 60s timeout, backend refused),
//!   tagged with a [`Failure`] response extension, or
//! * the app answered with a blank body (a PHP fatal with `display_errors` off, a Go/Rust/Node
//!   handler that panicked) or only the bare reason phrase (`Internal Server Error`).
//!
//! A response with any real body is never replaced: Laravel and Symfony render good pages.
//! Opt out per site with `paddock errorpage off <site>`, or for the daemon with `PADDOCK_ERRORPAGE=0`.
//!
//! This is server-side HTML generation: every dynamic string goes through [`esc`], and nothing
//! else is interpolated into markup except numbers and [`enc`]-encoded URL parts.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Body;
use hyper::{HeaderMap, Response, StatusCode};

use crate::exceptions::Latest;
use crate::proxy::ProxyBody;

/// How far back an exception counts as "the one that just happened".
const WINDOW_MS: u64 = 60_000;
/// Largest app body we will buffer to decide it is blank.
const MAX_PROBE: u64 = 4096;
/// Source files are read at most this far (a line past it gets no snippet).
const MAX_SRC: u64 = 1024 * 1024;
const CONTEXT: u32 = 4;
const MAX_LINE: usize = 300;
const MAX_HEADERS: usize = 64;
const MAX_VALUE: usize = 300;
const MAX_FRAMES: usize = 60;
const MAX_TEXT: usize = 4000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// php-fpm did not answer.
    Fpm,
    /// The 60s limit passed.
    Timeout,
    /// A reverse-proxy target refused or broke the connection.
    Upstream,
    /// The app answered 5xx with nothing to show.
    Empty,
}

/// Set (as a response extension) on pages the proxy itself generated for a failure.
#[derive(Clone, Debug)]
pub struct Failure {
    pub kind: Kind,
    pub detail: String,
}

/// What is known about the request, captured before it is consumed.
pub struct Req {
    pub site: String,
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub root: Option<PathBuf>,
}

impl Req {
    pub fn new(
        site: &str,
        method: &str,
        scheme: &str,
        host: &str,
        target: &str,
        h: &HeaderMap,
        root: Option<PathBuf>,
    ) -> Req {
        let headers = h
            .iter()
            .take(MAX_HEADERS)
            .map(|(k, v)| {
                let name = k.as_str().to_string();
                let val = if paddock_core::reqlog::is_secret_name(&name) {
                    paddock_core::reqlog::REDACTED.to_string()
                } else {
                    clip(&String::from_utf8_lossy(v.as_bytes()), MAX_VALUE)
                };
                (name, val)
            })
            .collect();
        Req {
            site: site.to_string(),
            method: method.to_string(),
            url: format!(
                "{scheme}://{host}{}",
                paddock_core::reqlog::redact_target(target)
            ),
            headers,
            root,
        }
    }
}

// ---- which requests ---------------------------------------------------------------

static OFF: Mutex<Option<(Option<SystemTime>, BTreeSet<String>)>> = Mutex::new(None);

pub fn enabled(site: &str) -> bool {
    static KILL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *KILL.get_or_init(|| {
        crate::debugbar::killed(paddock_core::env::var("PADDOCK_ERRORPAGE").as_deref())
    }) {
        return false;
    }
    let Ok(file) = paddock_core::errorpage::path(None) else {
        return true;
    };
    let stamp = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
    let mut g = OFF.lock().unwrap_or_else(|e| e.into_inner());
    let c = g.get_or_insert_with(|| (None, BTreeSet::new()));
    if c.0 != stamp || (stamp.is_none() && !c.1.is_empty()) {
        c.1 = if stamp.is_some() {
            paddock_core::errorpage::load(&file)
        } else {
            BTreeSet::new()
        };
        c.0 = stamp;
    }
    !c.1.contains(site)
}

// ---- the response decision --------------------------------------------------------

fn reason_only(status: StatusCode, body: &[u8]) -> bool {
    let t = String::from_utf8_lossy(body);
    let t = t.trim();
    let reason = status.canonical_reason().unwrap_or("");
    !t.is_empty()
        && (t.eq_ignore_ascii_case(reason)
            || t.eq_ignore_ascii_case(&format!("{} {reason}", status.as_u16())))
}

/// Blank, or nothing but the bare status text: nothing the app wanted to show.
pub fn useless_body(status: StatusCode, content_type: &str, body: &[u8]) -> bool {
    if body.iter().all(u8::is_ascii_whitespace) {
        return true;
    }
    let ct = content_type.to_ascii_lowercase();
    !ct.contains("html") && body.len() <= 64 && reason_only(status, body)
}

/// Replace a failing response with the page when the rules at the top of this file allow it.
pub async fn apply(
    resp: Response<ProxyBody>,
    req: Option<std::sync::Arc<Req>>,
) -> Response<ProxyBody> {
    let (mut parts, body) = resp.into_parts();
    let failure = parts.extensions.remove::<Failure>();
    let status = parts.status;
    let Some(req) = req.filter(|_| matches!(status.as_u16(), 500 | 502 | 504)) else {
        return Response::from_parts(parts, body);
    };
    let failure = match failure {
        Some(f) => f,
        None => {
            let ct = parts
                .headers
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let encoded = parts
                .headers
                .get("content-encoding")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|e| !e.trim().eq_ignore_ascii_case("identity"));
            if encoded || !body.size_hint().exact().is_some_and(|n| n <= MAX_PROBE) {
                return Response::from_parts(parts, body);
            }
            let bytes = body
                .collect()
                .await
                .map(|c| c.to_bytes())
                .unwrap_or_default();
            if !useless_body(status, &ct, &bytes) {
                return Response::from_parts(
                    parts,
                    Full::new(bytes).map_err(|e| match e {}).boxed(),
                );
            }
            Failure {
                kind: Kind::Empty,
                detail: String::new(),
            }
        }
    };
    let html = tokio::task::spawn_blocking(move || {
        let since = now_ms().saturating_sub(WINDOW_MS);
        let exc = crate::exceptions::latest_for(&req.site, since);
        let snippet = exc
            .as_ref()
            .and_then(|e| snippet_for(req.root.as_deref(), e));
        render(&Page {
            status: status.as_u16(),
            failure,
            req: &req,
            exc,
            snippet,
            port: crate::dumps::port(),
        })
    })
    .await
    .unwrap_or_default();
    Response::builder()
        .status(status)
        .header("content-type", "text/html; charset=utf-8")
        .header("cache-control", "no-store")
        .body(Full::new(Bytes::from(html)).map_err(|e| match e {}).boxed())
        .unwrap()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---- source around the failing line -----------------------------------------------

pub struct Snippet {
    pub file: String,
    pub line: u32,
    pub lines: Vec<(u32, String)>,
}

/// The top in-app frame that lies inside the site root, with its source.
fn snippet_for(root: Option<&Path>, e: &Latest) -> Option<Snippet> {
    let root = root?;
    let f = e
        .frames
        .iter()
        .find(|f| !f.vendor && f.open && f.line > 0)?;
    let lines = read_snippet(root, &f.file, f.line)?;
    Some(Snippet {
        file: f.file.clone(),
        line: f.line,
        lines,
    })
}

/// `CONTEXT` lines either side of `line` (1-based) from `file`, only if `file` really is a
/// regular, non-hidden file under `root` once symlinks and `..` are resolved. Reads at most
/// [`MAX_SRC`] bytes, clips each line.
pub fn read_snippet(root: &Path, file: &str, line: u32) -> Option<Vec<(u32, String)>> {
    let p = Path::new(file);
    if line == 0 || !p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    let root = root.canonicalize().ok()?;
    let real = p.canonicalize().ok()?;
    let rel = real.strip_prefix(&root).ok()?;
    // `.env`, `.git/config` and friends are never shown.
    if rel
        .components()
        .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
    {
        return None;
    }
    let mut f = std::fs::File::open(&real).ok()?;
    if !f.metadata().ok()?.is_file() {
        return None;
    }
    let mut buf = Vec::new();
    (&mut f).take(MAX_SRC).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let (from, to) = (line.saturating_sub(CONTEXT).max(1), line + CONTEXT);
    let out: Vec<(u32, String)> = text
        .lines()
        .enumerate()
        .map(|(i, l)| (i as u32 + 1, l))
        .skip_while(|(n, _)| *n < from)
        .take_while(|(n, _)| *n <= to)
        .map(|(n, l)| (n, clip(l, MAX_LINE)))
        .collect();
    out.iter().any(|(n, _)| *n == line).then_some(out)
}

// ---- rendering --------------------------------------------------------------------

pub struct Page<'a> {
    pub status: u16,
    pub failure: Failure,
    pub req: &'a Req,
    pub exc: Option<Latest>,
    pub snippet: Option<Snippet>,
    pub port: u16,
}

/// The single HTML escape: text and attribute values alike.
pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            '`' => o.push_str("&#96;"),
            c if c.is_control() && c != '\n' && c != '\t' => o.push('\u{fffd}'),
            c => o.push(c),
        }
    }
    o
}

/// Percent-encode a URL component (`/` kept when `keep_slash`).
pub fn enc(s: &str, keep_slash: bool) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'~')
            || (keep_slash && b == b'/')
        {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

fn title_of(kind: Kind, status: u16) -> &'static str {
    match (kind, status) {
        (Kind::Fpm, _) => "php-fpm is not answering",
        (Kind::Timeout, _) => "The app timed out",
        (Kind::Upstream, _) => "The backend is unreachable",
        (Kind::Empty, 502) => "Bad gateway with nothing to show",
        (Kind::Empty, 504) => "Gateway timeout with nothing to show",
        (Kind::Empty, _) => "The app failed and sent an empty response",
    }
}

fn what_of(kind: Kind) -> &'static str {
    match kind {
        Kind::Fpm => "The proxy could not get an answer from php-fpm for this request.",
        Kind::Timeout => "The request ran longer than 60 seconds and was cut off.",
        Kind::Upstream => "The proxy could not read a response from the site's backend process.",
        Kind::Empty => "The site answered with an error status and an empty body: usually a fatal error with display_errors off, a crash, or a panic.",
    }
}

fn editor_href(scheme: &str, file: &str, line: u32) -> String {
    if scheme == "phpstorm" {
        format!("phpstorm://open?file={}&amp;line={line}", enc(file, false))
    } else {
        format!("vscode://file{}:{line}", enc(file, true))
    }
}

/// The text "Copy for AI" puts on the clipboard.
fn ai_text(p: &Page) -> String {
    let t = title_of(p.failure.kind, p.status);
    let mut s = format!(
        "My local site \"{}\" failed with HTTP {} ({t}).\n{}\n\nRequest: {} {}\n",
        p.req.site,
        p.status,
        if p.failure.detail.is_empty() {
            what_of(p.failure.kind)
        } else {
            &p.failure.detail
        },
        p.req.method,
        p.req.url
    );
    if let Some(e) = &p.exc {
        s.push_str(&format!(
            "\nException ({}): {}: {}\n",
            e.language,
            e.class,
            clip(&e.message, 800)
        ));
        if !e.location.is_empty() {
            s.push_str(&format!("At: {}\n", e.location));
        }
        if let Some(sn) = &p.snippet {
            s.push_str(&format!("\nSource {}:{}\n", sn.file, sn.line));
            for (n, l) in &sn.lines {
                s.push_str(&format!(
                    "{}{n:>5}  {l}\n",
                    if *n == sn.line { ">" } else { " " }
                ));
            }
        }
        s.push_str("\nStack (app frames first):\n");
        for f in e.frames.iter().filter(|f| !f.vendor).take(12) {
            s.push_str(&format!("  {}:{} {}\n", f.file, f.line, f.call));
        }
    } else {
        s.push_str("\nNo exception was captured for this site in the last minute.\n");
    }
    s.push_str("\nWhat is the likely cause, and how do I fix it?\n");
    clip(&s, MAX_TEXT * 3)
}

const CSS: &str = "\
:root{color-scheme:light dark;--bg:#f4f4f0;--card:#fff;--soft:#f8f8f5;--line:rgba(30,36,50,.14);--text:#14171d;--dim:#4b5264;--bad:#c9283a;--badsoft:rgba(201,40,58,.09);--acc:#2557c9;--hl:rgba(201,40,58,.13)}\
@media(prefers-color-scheme:dark){:root{--bg:#08090c;--card:#101319;--soft:#151922;--line:rgba(160,175,210,.18);--text:#eceff5;--dim:#a4acbc;--bad:#ff6b72;--badsoft:rgba(255,107,114,.12);--acc:#6fa8ff;--hl:rgba(255,107,114,.16)}}\
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--text);font:15px/1.5 ui-sans-serif,-apple-system,system-ui,sans-serif}\
main{max-width:60rem;margin:0 auto;padding:32px 16px 64px}\
code,pre,.mono{font-family:ui-monospace,\"SF Mono\",Menlo,monospace}\
header{display:flex;gap:18px;align-items:center}\
.status{font:700 44px/1 ui-monospace,Menlo,monospace;color:var(--bad);background:var(--badsoft);padding:14px 18px;border-radius:12px}\
h1{font-size:22px;margin:0 0 4px}h2{font-size:17px;margin:0 0 6px;word-break:break-word}h3{font-size:12px;letter-spacing:.07em;text-transform:uppercase;color:var(--dim);margin:0 0 8px}\
.sub,.dim{color:var(--dim);margin:0}.url{font:13px ui-monospace,Menlo,monospace;color:var(--dim);margin:14px 0 0;word-break:break-all}\
section{background:var(--card);border:1px solid var(--line);border-radius:10px;padding:14px 16px;margin-top:16px}\
.lang{display:inline-block;font:600 11px ui-monospace,Menlo,monospace;background:var(--soft);border:1px solid var(--line);border-radius:5px;padding:1px 6px;margin-bottom:6px}\
.msg{margin:0 0 6px;white-space:pre-wrap;word-break:break-word}.loc{font:12px ui-monospace,Menlo,monospace;color:var(--dim);word-break:break-all}\
pre{margin:0;overflow:auto;font-size:12.5px;line-height:1.55;background:var(--soft);border:1px solid var(--line);border-radius:8px;padding:8px 0}\
pre .l{display:block;padding:0 12px;white-space:pre-wrap;word-break:break-all}pre .l.hit{background:var(--hl)}pre .n{display:inline-block;min-width:3.2em;color:var(--dim);user-select:none}\
.fr{font:12px/1.5 ui-monospace,Menlo,monospace;padding:4px 10px;margin:2px 0;border-left:2px solid var(--acc);background:var(--soft);border-radius:0 6px 6px 0;word-break:break-all;list-style:none}\
.fr.v{opacity:.65;border-left-color:var(--line)}.fr .fn{color:var(--dim)}ol{margin:0;padding:0}details summary{cursor:pointer;color:var(--dim);font-size:12px;padding:4px 10px}\
table{border-collapse:collapse;width:100%;font:12px ui-monospace,Menlo,monospace}td{padding:3px 8px 3px 0;vertical-align:top;word-break:break-all;border-top:1px solid var(--line)}td:first-child{color:var(--dim);white-space:nowrap;width:1%}\
.acts{display:flex;flex-wrap:wrap;gap:8px;margin-top:20px}\
.btn{font:600 13px ui-sans-serif,system-ui,sans-serif;color:var(--text);background:var(--card);border:1px solid var(--line);border-radius:8px;padding:8px 14px;text-decoration:none;cursor:pointer}\
.btn:hover{border-color:var(--acc)}.btn.p{background:var(--acc);border-color:var(--acc);color:#fff}.btn.sm{font-weight:500;padding:8px 10px}\
.hint{color:var(--dim);font-size:13px;margin:0}.hint code{background:var(--soft);padding:1px 5px;border-radius:4px}\
@media(max-width:560px){header{flex-direction:column;align-items:flex-start}}";

const JS: &str = "\
document.getElementById('retry').addEventListener('click',function(){location.reload()});\
document.getElementById('copy').addEventListener('click',function(e){var b=e.currentTarget,t=document.getElementById('ai');\
function ok(){b.textContent='Copied';setTimeout(function(){b.textContent='Copy for AI'},1500)}\
if(navigator.clipboard&&navigator.clipboard.writeText){navigator.clipboard.writeText(t.value).then(ok,function(){t.hidden=false;t.select();document.execCommand('copy');t.hidden=true;ok()})}\
else{t.hidden=false;t.select();document.execCommand('copy');t.hidden=true;ok()}});";

pub fn render(p: &Page) -> String {
    let title = title_of(p.failure.kind, p.status);
    let mut h = String::with_capacity(8192);
    h.push_str("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">");
    h.push_str(&format!(
        "<title>{} {} | {}</title><style>{CSS}</style></head><body><main>",
        p.status,
        esc(title),
        esc(&p.req.site)
    ));
    h.push_str(&format!(
        "<header><div class=\"status\">{}</div><div><h1>{}</h1><p class=\"sub\">{}</p></div></header>",
        p.status,
        esc(title),
        esc(what_of(p.failure.kind))
    ));
    if !p.failure.detail.is_empty() {
        h.push_str(&format!(
            "<p class=\"hint\" style=\"margin-top:10px\">{}</p>",
            esc(&p.failure.detail)
        ));
    }
    h.push_str(&format!(
        "<p class=\"url\"><b>{}</b> {}</p>",
        esc(&p.req.method),
        esc(&p.req.url)
    ));

    let mut top: Option<(String, u32)> = None;
    match &p.exc {
        Some(e) => {
            h.push_str("<section><h3>Latest exception for this site</h3>");
            h.push_str(&format!("<span class=\"lang\">{}</span><h2>{}</h2>", esc(e.language), esc(&clip(&e.class, 300))));
            h.push_str(&format!("<p class=\"msg\">{}</p>", esc(&clip(&e.message, 1500))));
            if !e.location.is_empty() {
                h.push_str(&format!("<div class=\"loc\">{}</div>", esc(&clip(&e.location, 400))));
            }
            if e.count > 1 {
                h.push_str(&format!("<p class=\"hint\" style=\"margin-top:6px\">Seen {} times.</p>", e.count));
            }
            h.push_str("</section>");
            if let Some(f) = e.frames.iter().find(|f| !f.vendor && f.open && f.line > 0) {
                top = Some((f.file.clone(), f.line));
            }
            if let Some(s) = &p.snippet {
                h.push_str(&format!("<section><h3>{}:{}</h3><pre>", esc(&s.file), s.line));
                for (n, l) in &s.lines {
                    h.push_str(&format!(
                        "<span class=\"l{}\"><span class=\"n\">{n}</span>{}</span>",
                        if *n == s.line { " hit" } else { "" },
                        esc(l)
                    ));
                }
                h.push_str("</pre></section>");
            }
            if !e.frames.is_empty() {
                h.push_str("<section><h3>Stack</h3><ol>");
                stack(&mut h, &e.frames);
                h.push_str("</ol></section>");
            }
        }
        None => h.push_str(
            "<section><h3>No exception captured</h3><p class=\"hint\">Nothing was logged for this site in the last minute. \
             Check the site's own log in the Logs viewer; for PHP, set <code>display_errors</code> or read <code>storage/logs</code>. \
             For a Go, Rust or Node process, look at its output with <code>paddock logs</code>.</p></section>",
        ),
    }

    h.push_str("<section><h3>Request</h3><table>");
    h.push_str(&format!(
        "<tr><td>{}</td><td>{}</td></tr>",
        esc(&p.req.method),
        esc(&p.req.url)
    ));
    for (k, v) in &p.req.headers {
        h.push_str(&format!("<tr><td>{}</td><td>{}</td></tr>", esc(k), esc(v)));
    }
    h.push_str("</table></section>");

    h.push_str("<div class=\"acts\">");
    if let Some((file, line)) = &top {
        h.push_str(&format!(
            "<a class=\"btn p\" href=\"{}\">Open in editor</a>",
            editor_href("vscode", file, *line)
        ));
        h.push_str(&format!(
            "<a class=\"btn sm\" href=\"{}\">PhpStorm</a>",
            editor_href("phpstorm", file, *line)
        ));
    }
    h.push_str("<button class=\"btn\" id=\"copy\" type=\"button\">Copy for AI</button>");
    let base = format!("http://127.0.0.1:{}", p.port);
    h.push_str(&format!("<a class=\"btn\" href=\"{base}/exceptions\" target=\"_blank\" rel=\"noopener\">Open in Exceptions</a>"));
    let path = p
        .req
        .url
        .splitn(4, '/')
        .nth(3)
        .map(|x| format!("/{x}"))
        .unwrap_or_else(|| "/".into());
    let path = path.split(['?', '#']).next().unwrap_or("/");
    h.push_str(&format!("<a class=\"btn\" href=\"{base}/timeline?q={}\" target=\"_blank\" rel=\"noopener\">Open in Timeline</a>", enc(path, false)));
    h.push_str("<button class=\"btn\" id=\"retry\" type=\"button\">Retry</button></div>");
    h.push_str(&format!(
        "<textarea id=\"ai\" hidden readonly>{}</textarea><p class=\"hint\" style=\"margin-top:18px\">Shown by Paddock because the site returned no page of its own. \
         Turn it off with <code>paddock errorpage off {}</code> or <code>PADDOCK_ERRORPAGE=0</code>.</p>",
        esc(&ai_text(p)),
        esc(&p.req.site)
    ));
    h.push_str(&format!("<script>{JS}</script></main></body></html>"));
    h
}

/// App frames one per line; each run of vendor frames collapses into a `<details>`.
fn stack(h: &mut String, frames: &[crate::exceptions::Frame]) {
    let one = |f: &crate::exceptions::Frame, v: bool| {
        let file = if f.file.is_empty() {
            "[internal]"
        } else {
            &f.file
        };
        let line = if f.line > 0 {
            format!(":{}", f.line)
        } else {
            String::new()
        };
        format!(
            "<li class=\"fr{}\">{}{} <span class=\"fn\">{}</span></li>",
            if v { " v" } else { "" },
            esc(file),
            line,
            esc(&clip(&f.call, 200))
        )
    };
    let mut i = 0;
    let frames = &frames[..frames.len().min(MAX_FRAMES)];
    while i < frames.len() {
        if !frames[i].vendor {
            h.push_str(&one(&frames[i], false));
            i += 1;
            continue;
        }
        let j = frames[i..]
            .iter()
            .position(|f| !f.vendor)
            .map_or(frames.len(), |n| i + n);
        h.push_str(&format!(
            "<li style=\"list-style:none\"><details><summary>{} vendor frame{}</summary><ol>",
            j - i,
            if j - i == 1 { "" } else { "s" }
        ));
        for f in &frames[i..j] {
            h.push_str(&one(f, true));
        }
        h.push_str("</ol></details></li>");
        i = j;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exceptions::Frame;

    const HOSTILE: &str = "<script>alert(1)</script>\"'><img src=x onerror=alert(2)>&amp;`";

    fn req(h: &str) -> Req {
        Req {
            site: h.into(),
            method: h.into(),
            url: format!("http://{h}/{h}"),
            headers: vec![(h.into(), h.into())],
            root: None,
        }
    }

    fn frame(file: &str, vendor: bool, open: bool) -> Frame {
        Frame {
            file: file.into(),
            line: 3,
            call: HOSTILE.into(),
            vendor,
            open,
        }
    }

    fn page_with<'a>(r: &'a Req, exc: Option<Latest>, snippet: Option<Snippet>) -> String {
        render(&Page {
            status: 500,
            failure: Failure {
                kind: Kind::Empty,
                detail: HOSTILE.into(),
            },
            req: r,
            exc,
            snippet,
            port: 9912,
        })
    }

    fn assert_inert(html: &str) {
        for bad in ["<script>alert", "<img src=x", "onerror=alert(2)>", "\"'>"] {
            assert!(!html.contains(bad), "unescaped {bad:?} in {html}");
        }
        // The only script is ours.
        assert_eq!(html.matches("<script").count(), 1, "{html}");
    }

    #[test]
    fn esc_covers_markup_quotes_and_controls() {
        assert_eq!(
            esc("<a href=\"x\">'&`"),
            "&lt;a href=&quot;x&quot;&gt;&#39;&amp;&#96;"
        );
        assert_eq!(esc("a\u{0}b\u{1b}c\nd\te"), "a\u{fffd}b\u{fffd}c\nd\te");
    }

    #[test]
    fn hostile_exception_request_and_paths_never_become_markup() {
        let r = req(HOSTILE);
        let e = Latest {
            language: "php",
            class: HOSTILE.into(),
            message: HOSTILE.into(),
            location: HOSTILE.into(),
            frames: vec![
                frame(HOSTILE, false, true),
                frame("/v/vendor/<b>.php", true, false),
            ],
            count: 2,
        };
        let sn = Snippet {
            file: HOSTILE.into(),
            line: 2,
            lines: vec![(1, HOSTILE.into()), (2, HOSTILE.into())],
        };
        let html = page_with(&r, Some(e), Some(sn));
        assert_inert(&html);
        // The file path in the editor link is percent-encoded, not merely escaped.
        assert!(html.contains("vscode://file"), "{html}");
        assert!(!html.contains("vscode://file<"), "{html}");
        assert!(html.contains("%3Cscript%3E"), "{html}");
    }

    #[test]
    fn a_hostile_site_name_stays_text_in_the_title_and_the_opt_out_hint() {
        let html = page_with(&req("</title><script>x()</script>"), None, None);
        assert!(!html.contains("</title><script>x()"), "{html}");
        assert!(html.contains("&lt;/title&gt;"), "{html}");
    }

    #[test]
    fn enc_encodes_everything_but_unreserved() {
        assert_eq!(enc("/a b/c\"d?&<.php", true), "/a%20b/c%22d%3F%26%3C.php");
        assert_eq!(enc("/a", false), "%2Fa");
    }

    #[test]
    fn vendor_runs_collapse_and_app_frames_stay_listed() {
        let fr = vec![
            frame("/a/app.php", false, true),
            frame("/a/vendor/x.php", true, false),
            frame("/a/vendor/y.php", true, false),
            frame("/a/b.php", false, true),
        ];
        let mut h = String::new();
        stack(&mut h, &fr);
        assert_eq!(h.matches("<details>").count(), 1, "{h}");
        assert!(h.contains("2 vendor frames"), "{h}");
        assert!(h.contains("/a/app.php") && h.contains("/a/b.php"));
    }

    #[test]
    fn page_has_status_buttons_masked_headers_and_no_external_loads() {
        let mut r = req("shop");
        r.headers = vec![
            ("cookie".into(), "[REDACTED]".into()),
            ("accept".into(), "text/html".into()),
        ];
        let e = Latest {
            language: "go",
            class: "panic".into(),
            message: "nil map".into(),
            location: "main.go:9".into(),
            frames: vec![frame("/p/main.go", false, true)],
            count: 1,
        };
        let html = page_with(&r, Some(e), None);
        for want in [
            "500",
            "Open in editor",
            "Copy for AI",
            "Open in Exceptions",
            "Open in Timeline",
            "Retry",
            "prefers-color-scheme:dark",
            "/exceptions",
            "/timeline?q=%2Fshop",
        ] {
            assert!(html.contains(want), "missing {want}: {html}");
        }
        assert!(
            !html.contains("src=\"http")
                && !html.contains("href=\"https")
                && !html.contains("<link"),
            "{html}"
        );
        assert!(html.contains("[REDACTED]"));
    }

    #[test]
    fn request_masks_secret_headers_and_query_and_bounds_values() {
        let mut h = HeaderMap::new();
        h.insert("authorization", "Bearer abc".parse().unwrap());
        h.insert("cookie", "sid=1".parse().unwrap());
        h.insert("x-long", "y".repeat(5000).parse().unwrap());
        h.insert("accept", "text/html".parse().unwrap());
        let r = Req::new(
            "s",
            "GET",
            "http",
            "s.test",
            "/p?token=hunter2&a=1",
            &h,
            None,
        );
        let all = format!("{:?}", r.headers) + &r.url;
        assert!(
            !all.contains("abc") && !all.contains("sid=1") && !all.contains("hunter2"),
            "{all}"
        );
        assert!(r
            .headers
            .iter()
            .all(|(_, v)| v.chars().count() <= MAX_VALUE + 1));
        assert!(r
            .headers
            .iter()
            .any(|(k, v)| k == "accept" && v == "text/html"));
    }

    #[test]
    fn only_blank_or_bare_reason_bodies_are_useless() {
        let s500 = StatusCode::INTERNAL_SERVER_ERROR;
        assert!(useless_body(s500, "", b""));
        assert!(useless_body(s500, "text/html", b" \r\n\t"));
        assert!(useless_body(
            s500,
            "text/plain; charset=utf-8",
            b"Internal Server Error\n"
        ));
        assert!(useless_body(
            s500,
            "text/plain",
            b"500 internal server error"
        ));
        assert!(
            !useless_body(s500, "text/html", b"Internal Server Error"),
            "an HTML body is the app's own page"
        );
        assert!(!useless_body(s500, "text/html", b"<h1>Whoops</h1>"));
        assert!(!useless_body(
            s500,
            "application/json",
            b"{\"error\":\"x\"}"
        ));
        assert!(!useless_body(s500, "text/plain", b"database is on fire"));
    }

    fn tree(tag: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("paddock-errorpage-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("site/app")).unwrap();
        std::fs::create_dir_all(d.join("outside")).unwrap();
        d
    }

    #[test]
    fn snippets_stay_inside_the_root_and_skip_hidden_files() {
        let d = tree("snip");
        let root = d.join("site");
        let src: String = (1..=20).map(|i| format!("line{i}\n")).collect();
        std::fs::write(root.join("app/a.php"), &src).unwrap();
        std::fs::write(root.join(".env"), "SECRET=1\nX=2\n").unwrap();
        std::fs::write(d.join("outside/o.php"), &src).unwrap();
        std::os::unix::fs::symlink(d.join("outside/o.php"), root.join("app/link.php")).unwrap();
        let f = |p: &Path| p.to_string_lossy().into_owned();

        let ok = read_snippet(&root, &f(&root.join("app/a.php")), 10).unwrap();
        assert_eq!((ok.first().unwrap().0, ok.last().unwrap().0), (6, 14));
        assert_eq!(ok.iter().find(|(n, _)| *n == 10).unwrap().1, "line10");
        let top = read_snippet(&root, &f(&root.join("app/a.php")), 2).unwrap();
        assert_eq!(top.first().unwrap().0, 1);

        assert!(
            read_snippet(&root, &f(&d.join("outside/o.php")), 3).is_none(),
            "outside the root"
        );
        assert!(
            read_snippet(&root, &f(&root.join("app/link.php")), 3).is_none(),
            "symlink escape"
        );
        assert!(
            read_snippet(
                &root,
                &format!("{}/app/../../outside/o.php", root.display()),
                3
            )
            .is_none(),
            "dot-dot"
        );
        assert!(
            read_snippet(&root, &f(&root.join(".env")), 1).is_none(),
            "hidden file"
        );
        assert!(
            read_snippet(&root, "app/a.php", 3).is_none(),
            "relative path"
        );
        assert!(read_snippet(&root, "/etc/passwd", 1).is_none());
        assert!(
            read_snippet(&root, &f(&root.join("app/a.php")), 99).is_none(),
            "line past the end"
        );
        assert!(
            read_snippet(&root, &f(&root.join("app")), 1).is_none(),
            "a directory"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn snippet_reads_are_bounded() {
        let d = tree("big");
        let root = d.join("site");
        let big = format!("{}\nneedle\n", "x".repeat(MAX_SRC as usize + 10));
        std::fs::write(root.join("big.php"), big).unwrap();
        let long = format!("{}\n", "y".repeat(5000));
        std::fs::write(root.join("long.php"), long).unwrap();
        assert!(read_snippet(&root, &root.join("big.php").to_string_lossy(), 2).is_none());
        let l = read_snippet(&root, &root.join("long.php").to_string_lossy(), 1).unwrap();
        assert!(l[0].1.chars().count() <= MAX_LINE + 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}
