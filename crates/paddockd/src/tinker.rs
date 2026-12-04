//! Web Tinker — run PHP in a Laravel site from the browser, served on the
//! dumps listener (`http://127.0.0.1:9912/tinker`).
//!
//! This is remote code execution as the login user by design, so the browser
//! can't be allowed to reach it from anywhere but its own page:
//! * `Host` must be exactly our loopback address — a DNS-rebinding page arrives
//!   with its own hostname and is refused;
//! * a present `Origin` must match it — a cross-site `fetch` is refused;
//! * the site-list and run endpoints need a per-daemon secret token (32 random
//!   bytes, in a 0600 file under the runtime dir, compared in constant time).
//!   The page gets it from the URL *fragment* (`/tinker#<token>`), which the
//!   browser never sends to a server; `paddock tinker --web` opens that URL. A local
//!   process that can't read the user's 0600 file can't run code.
//!
//! The listener binds 127.0.0.1 only, so every peer is loopback.

use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{json, Value};

use crate::dumps::DumpsBody;

static TOKEN: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Where the token lives, for `paddock tinker --web`.
pub fn token_file() -> Option<std::path::PathBuf> {
    paddock_core::paths::runtime_dir(None).ok().map(|d| d.join("tinker-token"))
}

/// Generate this daemon's token and write it (mode 0600). Call once at start.
pub fn init() {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let mut raw = [0u8; 32];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut raw)).is_err() {
        tracing::warn!("no randomness for the Web Tinker token — Web Tinker disabled");
        return;
    }
    let token: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let Some(path) = token_file() else { return };
    std::fs::create_dir_all(path.parent().unwrap()).ok();
    let written = std::fs::OpenOptions::new()
        .write(true).create(true).truncate(true).mode(0o600).open(&path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, token.as_bytes()));
    // Tighten a pre-existing file's mode too (`mode` only applies on create).
    if written.is_ok() {
        let _ = std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600));
        let _ = TOKEN.set(token);
    } else {
        tracing::warn!("couldn't write the Web Tinker token — Web Tinker disabled");
    }
}

/// Constant-time comparison; a missing token (init failed) never matches.
pub(crate) fn token_ok(given: Option<&str>) -> bool {
    let (Some(given), Some(want)) = (given, TOKEN.get()) else { return false };
    given.len() == want.len() && given.bytes().zip(want.bytes()).fold(0u8, |d, (a, b)| d | (a ^ b)) == 0
}

const PAGE: &str = include_str!("tinker.html");
const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_OUTPUT: usize = 256 * 1024;

/// Is this request from our own page? Pure, so the rules are testable.
pub(crate) fn same_origin(host: Option<&str>, origin: Option<&str>, port: u16) -> bool {
    let ok_hosts = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    let Some(host) = host.filter(|h| ok_hosts.iter().any(|o| o == h)) else { return false };
    origin.map_or(true, |o| o == format!("http://{host}"))
}

pub fn handles(path: &str) -> bool {
    path == "/tinker" || path.starts_with("/tinker/")
}

pub async fn handle(req: Request<Incoming>) -> Response<DumpsBody> {
    let hdr = |n: &str| req.headers().get(n).and_then(|v| v.to_str().ok()).map(str::to_string);
    if !same_origin(hdr("host").as_deref(), hdr("origin").as_deref(), crate::dumps::port()) {
        return reply(StatusCode::FORBIDDEN, "text/plain", "forbidden");
    }
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    if method == Method::GET && path == "/tinker" {
        return reply(StatusCode::OK, "text/html; charset=utf-8", PAGE);
    }
    if !token_ok(hdr("x-paddock-tinker").as_deref()) {
        return reply(StatusCode::FORBIDDEN, "text/plain", "forbidden");
    }
    match (&method, path.as_str()) {
        (&Method::GET, "/tinker/sites") => {
            let names = site_names();
            json_reply(StatusCode::OK, json!(names))
        }
        (&Method::POST, "/tinker/run") => {
            let Ok(body) = req.into_body().collect().await.map(|c| c.to_bytes()) else {
                return json_reply(StatusCode::BAD_REQUEST, json!({"ok": false, "error": "bad body"}));
            };
            let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let (site, code) = (v["site"].as_str().unwrap_or(""), v["code"].as_str().unwrap_or(""));
            json_reply(StatusCode::OK, run(site, code).await)
        }
        _ => reply(StatusCode::NOT_FOUND, "text/plain", "not found"),
    }
}

/// Every local site's name — the engine picks the driver, so it isn't only Laravel.
pub(crate) fn site_names() -> Vec<String> {
    let Ok(path) = paddock_core::paths::local_config(None) else { return vec![] };
    let Ok(cfg) = paddock_core::config::LocalConfig::load(&path) else { return vec![] };
    paddock_core::sites::resolve(&cfg).into_iter().map(|s| s.name).collect()
}

/// Run `code` through the Paddock Tinker engine (drivers, project trust gate),
/// the same path `paddock tinker run` takes, rendered as plain text.
pub(crate) async fn run(site: &str, code: &str) -> Value {
    use paddock_core::tinker::{self, events::render_value, Event, Request};
    let fail = |m: String| json!({"ok": false, "error": m});
    if code.trim().is_empty() {
        return fail("nothing to run".into());
    }
    if !site_names().iter().any(|n| n == site) {
        return fail(format!("no site named `{site}`"));
    }
    let (site, code) = (site.to_string(), code.to_string());
    let job = tokio::task::spawn_blocking(move || -> anyhow::Result<(bool, String)> {
        let target = tinker::locate(None, Some(&site))?;
        let req = Request::run(code, target.dir.to_string_lossy());
        let (mut text, mut ok) = (String::new(), false);
        let node = |v: &paddock_core::tinker::events::Node| render_value(&serde_json::to_value(v).unwrap_or(Value::Null), 0);
        tinker::run(None, &target, None, req, None, &mut |ev, _| match ev {
            Event::Stdout { text: t, .. } => text.push_str(&t),
            Event::Result { value, .. } => text.push_str(&format!("=> {}\n", node(&value))),
            Event::Dump { value, .. } => text.push_str(&format!("dump: {}\n", node(&value))),
            Event::Log { level, message, .. } => text.push_str(&format!("log.{level}: {message}\n")),
            Event::Warning { severity, message, line, .. } => {
                text.push_str(&format!("{severity}: {message} (line {line})\n"))
            }
            Event::Error { class, message, line, .. } => {
                text.push_str(&format!("{class}: {message} (line {line})\n"))
            }
            Event::End { ok: o, .. } => ok = o,
            _ => {}
        })?;
        Ok((ok, text))
    });
    match tokio::time::timeout(TIMEOUT, job).await {
        Err(_) => fail(format!("timed out after {}s", TIMEOUT.as_secs())),
        Ok(Err(e)) => fail(format!("{e}")),
        Ok(Ok(Err(e))) => fail(format!("{e:#}")),
        Ok(Ok(Ok((ok, mut text)))) => {
            text.truncate(text.floor_char_boundary(MAX_OUTPUT));
            json!({"ok": ok, "output": text.trim_end()})
        }
    }
}

/// Pages put `<!--paddock-ui-->` in their <head>; it expands to the shared design system
/// (ui.css + ui.js) inline, since the CSP forbids external loads.
const UI_MARK: &str = "<!--paddock-ui-->";

/// Expands the UI marker in an HTML page; bodies without it pass through.
pub(crate) fn expand_ui(body: &str) -> std::borrow::Cow<'_, str> {
    if body.contains(UI_MARK) {
        body.replace(UI_MARK, &format!("<style>{}</style><script>{}</script>", include_str!("ui.css"), include_str!("ui.js"))).into()
    } else {
        body.into()
    }
}

pub(crate) fn reply(status: StatusCode, ctype: &str, body: &str) -> Response<DumpsBody> {
    let expanded;
    let body = if ctype.starts_with("text/html") {
        expanded = expand_ui(body);
        &*expanded
    } else {
        body
    };
    Response::builder()
        .status(status)
        .header("content-type", ctype)
        .header("cache-control", "no-store")
        // Defense in depth for the inline pages: no external loads, no framing,
        // and nothing but same-origin fetches.
        .header(
            "content-security-policy",
            "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'",
        )
        .body(Full::new(Bytes::from(body.to_string())).map_err(|e: std::convert::Infallible| match e {}).boxed())
        .unwrap()
}

fn json_reply(status: StatusCode, v: Value) -> Response<DumpsBody> {
    reply(status, "application/json", &v.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_must_match_exactly() {
        let _ = TOKEN.set("abc123".into());
        assert!(token_ok(Some("abc123")));
        assert!(!token_ok(Some("abc124")));
        assert!(!token_ok(Some("abc12")));
        assert!(!token_ok(None));
    }

    #[test]
    fn only_our_own_loopback_page_is_allowed() {
        assert!(same_origin(Some("127.0.0.1:9912"), None, 9912));
        assert!(same_origin(Some("localhost:9912"), Some("http://localhost:9912"), 9912));
        // DNS rebinding: attacker hostname resolving to 127.0.0.1.
        assert!(!same_origin(Some("evil.example:9912"), None, 9912));
        // Cross-site fetch carries a foreign Origin.
        assert!(!same_origin(Some("127.0.0.1:9912"), Some("https://evil.example"), 9912));
        assert!(!same_origin(None, None, 9912));
    }
}
