//! `paddock mail check-links` — do the links in a captured message resolve?
//!
//! This visits the URLs. It therefore only ever runs when the user asks for it
//! (the CLI command, or the button in the viewer) and never as a side effect of
//! viewing a message. The request is deliberately bare: no cookies, no
//! `Authorization` (credentials embedded in a URL are stripped, not forwarded),
//! no proxy, only `http`/`https`, 5 s per request, at most 5 redirects, at most
//! 50 links, 8 at a time.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use super::mail;

pub const MAX_LINKS: usize = 50;
pub const MAX_REDIRECTS: usize = 5;
pub const TIMEOUT: Duration = Duration::from_secs(5);
pub const CONCURRENCY: usize = 8;

#[derive(Debug, Clone, serde::Serialize)]
pub struct LinkResult {
    pub url: String,
    /// HTTP status of the final response; `None` when the request failed.
    pub status: Option<u16>,
    pub ok: bool,
    /// Where the request ended up after redirects.
    pub final_url: Option<String>,
    pub redirects: usize,
    /// `HEAD` or `GET` — which request produced this result.
    pub method: String,
    pub ms: u64,
    pub error: Option<String>,
}

#[derive(Debug, serde::Serialize)]
pub struct Report {
    pub id: String,
    pub checked: usize,
    /// Links beyond the 50-link cap that were not visited.
    pub skipped: usize,
    pub results: Vec<LinkResult>,
}

/// Normalise a candidate: `http`/`https` only, no embedded credentials, no
/// fragment. `None` means "do not visit this".
pub fn sanitize_url(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.len() > 4096 || raw.contains(|c: char| c.is_control()) {
        return None;
    }
    let mut url = reqwest::Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return None;
    }
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_fragment(None);
    Some(url.to_string())
}

/// The links worth visiting from `links`, capped, and how many were dropped.
pub fn select_links(links: &[String]) -> (Vec<String>, usize) {
    let mut out: Vec<String> = Vec::new();
    for l in links {
        if let Some(u) = sanitize_url(l) {
            if !out.contains(&u) {
                out.push(u);
            }
        }
    }
    let skipped = out.len().saturating_sub(MAX_LINKS);
    out.truncate(MAX_LINKS);
    (out, skipped)
}

fn client() -> Result<reqwest::blocking::Client> {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= MAX_REDIRECTS {
            attempt.error("too many redirects")
        } else if !matches!(attempt.url().scheme(), "http" | "https") {
            attempt.error("redirect to a non-http URL")
        } else {
            attempt.follow()
        }
    });
    reqwest::blocking::Client::builder()
        .timeout(TIMEOUT)
        .connect_timeout(TIMEOUT)
        .redirect(policy)
        .no_proxy()
        .user_agent("paddock-link-check")
        // No cookie store is configured, so no cookies are kept or sent.
        .build()
        .context("building the HTTP client")
}

/// Probe one URL: `HEAD`, then `GET` if the server answered `HEAD` with an
/// error status (many reject or mishandle it). A timeout is not retried.
pub fn check_one(client: &reqwest::blocking::Client, url: &str) -> LinkResult {
    let started = Instant::now();
    let attempt = |method: reqwest::Method| client.request(method, url).send();

    let mut method = "HEAD";
    let mut res = attempt(reqwest::Method::HEAD);
    if matches!(&res, Ok(r) if r.status().as_u16() >= 400) {
        method = "GET";
        res = attempt(reqwest::Method::GET);
    }
    let ms = started.elapsed().as_millis() as u64;
    match res {
        Ok(r) => {
            let status = r.status().as_u16();
            let final_url = r.url().to_string();
            LinkResult {
                url: url.into(),
                status: Some(status),
                ok: status < 400,
                // `reqwest` does not expose the hop count; a changed URL is a redirect.
                redirects: usize::from(final_url != url),
                final_url: Some(final_url),
                method: method.into(),
                ms,
                error: None,
            }
        }
        Err(e) => LinkResult {
            url: url.into(),
            status: None,
            ok: false,
            final_url: None,
            redirects: 0,
            method: method.into(),
            ms,
            error: Some(describe(&e)),
        },
    }
}

fn describe(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "timed out after 5s".into()
    } else if e.is_redirect() {
        "too many redirects (more than 5)".into()
    } else if e.is_connect() {
        "connection failed".into()
    } else {
        // Strip the URL: it is already in the row.
        "request failed".to_string()
    }
}

/// Check every link, 8 at a time, keeping the input order.
pub fn check_all(urls: &[String]) -> Result<Vec<LinkResult>> {
    let client = client()?;
    let next = AtomicUsize::new(0);
    let slots: Mutex<Vec<Option<LinkResult>>> = Mutex::new(vec![None; urls.len()]);
    std::thread::scope(|s| {
        for _ in 0..CONCURRENCY.min(urls.len()) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(url) = urls.get(i) else { break };
                let r = check_one(&client, url);
                slots.lock().unwrap()[i] = Some(r);
            });
        }
    });
    Ok(slots.into_inner().unwrap().into_iter().flatten().collect())
}

pub fn run(home: Option<&str>, id: &str, json: bool) -> Result<()> {
    let dir = paddock_core::paths::mail_dir(home)?;
    let m = mail::parse(&mail::path_for(&dir, id)).with_context(|| format!("no message {id}"))?;
    let (urls, skipped) = select_links(&m.links);
    let results = check_all(&urls)?;
    let report = Report {
        id: m.id.clone(),
        checked: results.len(),
        skipped,
        results,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if report.results.is_empty() {
        println!("No http(s) links in this message.");
        return Ok(());
    }
    for r in &report.results {
        let status = r.status.map_or("ERR".to_string(), |s| s.to_string());
        let mark = if r.ok { "ok " } else { "BAD" };
        println!("{mark} {status:>3}  {:>5} ms  {}", r.ms, r.url);
        if let Some(f) = r.final_url.as_ref().filter(|f| **f != r.url) {
            println!("             -> {f}");
        }
        if let Some(e) = &r.error {
            println!("             {e}");
        }
    }
    let bad = report.results.iter().filter(|r| !r.ok).count();
    println!("\n{} checked, {bad} failing.", report.checked);
    if skipped > 0 {
        println!("{skipped} more link(s) not checked (limit {MAX_LINKS}).");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn only_http_and_https_are_visited() {
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ftp://x.test/",
            "mailto:a@b.test",
            "data:text/html,hi",
            "cid:logo",
            "not a url",
            "http://",
            "https://x.test/\r\nHost: evil",
        ] {
            assert_eq!(sanitize_url(bad), None, "{bad}");
        }
        assert!(sanitize_url("https://x.test/a?b=1").is_some());
        assert!(sanitize_url("http://127.0.0.1:8080/").is_some());
    }

    #[test]
    fn credentials_and_fragments_are_stripped() {
        assert_eq!(
            sanitize_url("https://user:secret@x.test/p#frag").as_deref(),
            Some("https://x.test/p")
        );
    }

    #[test]
    fn selection_dedupes_and_caps_at_fifty() {
        let links: Vec<String> = (0..70).map(|i| format!("https://x.test/{i}")).collect();
        let (sel, skipped) = select_links(&links);
        assert_eq!(sel.len(), MAX_LINKS);
        assert_eq!(skipped, 20);
        let dup = vec![
            "https://x.test/".to_string(),
            "https://x.test/#a".to_string(),
        ];
        assert_eq!(select_links(&dup).0.len(), 1);
    }

    /// Serve `n` connections with `handler(request_head) -> raw response`.
    fn serve(n: usize, handler: fn(&str) -> String) -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for _ in 0..n {
                let Ok((mut s, _)) = l.accept() else { return };
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    let n = s.read(&mut buf).unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let _ = s.write_all(handler(&head).as_bytes());
                    let _ = s.flush();
                    drop::<TcpStream>(s);
                });
            }
        });
        port
    }

    fn resp(status: &str, extra: &str) -> String {
        format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n{extra}\r\n")
    }

    #[test]
    fn classifies_ok_missing_and_redirecting_links() {
        let port = serve(8, |req| {
            let path = req.split_whitespace().nth(1).unwrap_or("/");
            // Prove no cookie/auth header is sent.
            assert!(!req.to_lowercase().contains("authorization"), "{req}");
            assert!(!req.to_lowercase().contains("cookie"), "{req}");
            match path {
                "/ok" => resp("200 OK", ""),
                "/hop" => resp("302 Found", "Location: /ok\r\n"),
                _ => resp("404 Not Found", ""),
            }
        });
        let base = format!("http://127.0.0.1:{port}");
        let c = client().unwrap();
        let ok = check_one(&c, &format!("{base}/ok"));
        assert_eq!(
            (ok.status, ok.ok, ok.method.as_str()),
            (Some(200), true, "HEAD")
        );
        let hop = check_one(&c, &format!("{base}/hop"));
        assert_eq!(hop.status, Some(200));
        assert_eq!(
            hop.final_url.as_deref(),
            Some(format!("{base}/ok").as_str())
        );
        assert_eq!(hop.redirects, 1);
        let gone = check_one(&c, &format!("{base}/missing"));
        assert_eq!((gone.status, gone.ok), (Some(404), false));
        // A HEAD error status falls back to GET before being reported.
        assert_eq!(gone.method, "GET");
    }

    #[test]
    fn a_redirect_loop_stops_after_five_hops() {
        let port = serve(16, |_| resp("302 Found", "Location: /again\r\n"));
        let c = client().unwrap();
        let r = check_one(&c, &format!("http://127.0.0.1:{port}/start"));
        assert!(!r.ok);
        assert_eq!(r.status, None);
        assert!(r.error.as_deref().unwrap().contains("redirect"), "{r:?}");
    }

    #[test]
    fn a_connection_failure_is_reported_not_raised() {
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let r = check_one(&client().unwrap(), &format!("http://127.0.0.1:{port}/"));
        assert!(!r.ok && r.status.is_none() && r.error.is_some());
    }

    #[test]
    fn check_all_keeps_input_order() {
        let port = serve(20, |req| {
            let path = req.split_whitespace().nth(1).unwrap_or("/");
            if path == "/b" {
                resp("500 Oops", "")
            } else {
                resp("200 OK", "")
            }
        });
        let urls: Vec<String> = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]
            .iter()
            .map(|p| format!("http://127.0.0.1:{port}/{p}"))
            .collect();
        let rs = check_all(&urls).unwrap();
        assert_eq!(rs.len(), 10);
        assert!(rs.iter().zip(&urls).all(|(r, u)| &r.url == u));
        assert_eq!(rs[1].status, Some(500));
        assert_eq!(rs[0].status, Some(200));
    }
}
