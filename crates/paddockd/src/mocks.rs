//! HTTP mock servers (`paddock mock`). Each mock in `~/.paddock/mocks` gets a
//! loopback listener on a free port; the registry routes `<name>.mock.<tld>` to
//! it through the same path as a reverse proxy (see `Registry::proxy_target`).
//! The last [`LOG_CAP`] requests per mock are kept for `/mocks` on the viewer.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use paddock_core::mock::{Fault, Mock};
use serde_json::{json, Value};

use crate::dumps::DumpsBody;

const LOG_CAP: usize = 200;
pub const PAGE: &str = include_str!("mocks.html");

type Log = Arc<Mutex<VecDeque<Value>>>;

/// Lifetime counters and the last request, per mock (the log is capped).
#[derive(Default)]
struct Stats {
    count: AtomicU64,
    misses: AtomicU64,
    faults: AtomicU64,
    last: Mutex<Option<Value>>,
}

/// What a viewer may keep of the request body.
const LAST_BODY: usize = 4096;
/// How long a `timeout` fault holds the connection.
const HANG: Duration = Duration::from_secs(60);

/// Pinged when a recording wrote a mock file; `main` reloads the registry.
pub static RELOAD: tokio::sync::Notify = tokio::sync::Notify::const_new();

struct Running {
    port: u16,
    def: Arc<RwLock<Mock>>,
    log: Log,
    stats: Arc<Stats>,
    task: tokio::task::JoinHandle<()>,
}

static HANDLE: OnceLock<tokio::runtime::Handle> = OnceLock::new();
static STATE: Mutex<BTreeMap<String, Running>> = Mutex::new(BTreeMap::new());

/// Capture the runtime so `sync` can spawn from the registry's sync code.
/// Without it (registry unit tests) `sync` serves nothing.
pub fn init() {
    let _ = HANDLE.set(tokio::runtime::Handle::current());
}

/// Make the running servers match the mock files in `dir`. Returns the routing
/// table the registry layers over its proxies: `<name>.mock` -> target URL.
pub fn sync(dir: &Path) -> BTreeMap<String, String> {
    let Some(handle) = HANDLE.get() else {
        return BTreeMap::new();
    };
    let mut want: BTreeMap<String, Mock> = BTreeMap::new();
    for m in paddock_core::mock::load_dir(dir) {
        match m {
            Ok(m) => {
                want.insert(m.name.clone(), m);
            }
            Err(e) => tracing::warn!(error = %e, "skipping mock"),
        }
    }
    let mut state = STATE.lock().unwrap();
    // Only this dir's mocks are managed; the test below uses a private dir name.
    state.retain(|name, r| {
        let keep = want.contains_key(name);
        if !keep {
            r.task.abort();
        }
        keep
    });
    for (name, mock) in want {
        if let Some(r) = state.get(&name) {
            *r.def.write().unwrap() = mock;
            continue;
        }
        let _guard = handle.enter();
        let bound = std::net::TcpListener::bind(("127.0.0.1", 0)).and_then(|l| {
            l.set_nonblocking(true)?;
            let port = l.local_addr()?.port();
            tokio::net::TcpListener::from_std(l).map(|l| (l, port))
        });
        let (listener, port) = match bound {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(mock = %name, error = %e, "mock not started");
                continue;
            }
        };
        let def = Arc::new(RwLock::new(mock));
        let log: Log = Arc::default();
        let stats: Arc<Stats> = Arc::default();
        let task = handle.spawn(accept(
            listener,
            name.clone(),
            def.clone(),
            log.clone(),
            stats.clone(),
        ));
        state.insert(
            name,
            Running {
                port,
                def,
                log,
                stats,
                task,
            },
        );
    }
    state
        .iter()
        .map(|(n, r)| (format!("{n}.mock"), format!("http://127.0.0.1:{}", r.port)))
        .collect()
}

async fn accept(
    listener: tokio::net::TcpListener,
    name: String,
    def: Arc<RwLock<Mock>>,
    log: Log,
    stats: Arc<Stats>,
) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let (name, def, log, stats) = (name.clone(), def.clone(), log.clone(), stats.clone());
        tokio::spawn(async move {
            let svc = service_fn(move |req| {
                serve(req, name.clone(), def.clone(), log.clone(), stats.clone())
            });
            let _ = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .await;
        });
    }
}

fn decode(s: &str) -> String {
    percent_encoding::percent_decode_str(&s.replace('+', " "))
        .decode_utf8_lossy()
        .into_owned()
}

async fn serve(
    req: Request<Incoming>,
    name: String,
    def: Arc<RwLock<Mock>>,
    log: Log,
    stats: Arc<Stats>,
) -> Result<Response<Full<Bytes>>, std::io::Error> {
    let start = Instant::now();
    let method = req.method().as_str().to_string();
    let path = req.uri().path().to_string();
    let query: Vec<(String, String)> = req
        .uri()
        .query()
        .unwrap_or("")
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (decode(k), decode(v)),
            None => (decode(p), String::new()),
        })
        .collect();
    let headers: Vec<(String, String)> = req
        .headers()
        .iter()
        .filter_map(|(k, v)| Some((k.as_str().to_string(), v.to_str().ok()?.to_string())))
        .collect();
    let reply = def
        .read()
        .unwrap()
        .respond(&method, &path, &query, &headers);
    let (parts, body) = req.into_parts();
    // Keep a bounded preview of the body for the "last request" view.
    let mut preview = Vec::new();
    let mut body = Limited::new(body, 1 << 20);
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(Ok(f)) = body.frame().await {
            if let Some(d) = f.data_ref() {
                let room = LAST_BODY.saturating_sub(preview.len());
                preview.extend_from_slice(&d[..d.len().min(room)]);
            }
        }
    })
    .await;
    if !reply.delay.is_zero() {
        tokio::time::sleep(reply.delay).await;
    }
    stats.count.fetch_add(1, Ordering::Relaxed);
    if reply.matched.is_none() {
        stats.misses.fetch_add(1, Ordering::Relaxed);
    }
    let fault = reply.fault;
    if fault.is_some() {
        stats.faults.fetch_add(1, Ordering::Relaxed);
    }
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let full_path = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or("/")
        .to_string();
    *stats.last.lock().unwrap() = Some(json!({
        "at": at, "method": method, "path": full_path, "status": reply.status,
        "headers": headers.iter().map(|(k, v)| (k.clone(), redact(k, v))).collect::<Vec<_>>(),
        "body": String::from_utf8_lossy(&preview),
    }));
    {
        let mut l = log.lock().unwrap();
        if l.len() >= LOG_CAP {
            l.pop_front();
        }
        l.push_back(json!({
            "at": at,
            "mock": name,
            "method": method,
            "path": full_path,
            "status": reply.status,
            "matched": reply.matched,
            "fault": fault.map(|f| if f == Fault::Reset { "reset" } else { "timeout" }),
            "ms": start.elapsed().as_millis() as u64,
        }));
    }
    match fault {
        Some(Fault::Reset) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "injected reset",
            ))
        }
        Some(Fault::Timeout) => {
            tokio::time::sleep(HANG).await;
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "injected timeout",
            ));
        }
        None => {}
    }
    let mut resp = Response::builder().status(reply.status);
    for (k, v) in &reply.headers {
        resp = resp.header(k, v);
    }
    Ok(resp
        .body(Full::new(Bytes::from(reply.body)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::from("bad mock headers")))))
}

/// Credentials never reach the viewer.
fn redact(name: &str, value: &str) -> String {
    const SECRET: [&str; 5] = [
        "authorization",
        "proxy-authorization",
        "cookie",
        "x-api-key",
        "x-auth-token",
    ];
    if SECRET.iter().any(|s| name.eq_ignore_ascii_case(s)) {
        "[redacted]".into()
    } else {
        value.to_string()
    }
}

/// `[{name, port, routes, count, misses, last, log: [newest first]}]` for the viewer and CLI.
pub fn json() -> String {
    let state = STATE.lock().unwrap();
    let rows: Vec<Value> = state
        .iter()
        .map(|(n, r)| {
            let log: Vec<Value> = r.log.lock().unwrap().iter().rev().cloned().collect();
            let d = r.def.read().unwrap();
            json!({
                "name": n, "port": r.port, "routes": d.routes.len(), "log": log,
                "route_list": d.routes.iter().map(|x| json!({"method": x.method, "path": x.path, "status": x.status, "template": x.template})).collect::<Vec<_>>(),
                "count": r.stats.count.load(Ordering::Relaxed),
                "misses": r.stats.misses.load(Ordering::Relaxed),
                "faults": r.stats.faults.load(Ordering::Relaxed),
                "last": *r.stats.last.lock().unwrap(),
                "delay_ms": d.delay_ms, "delay_max_ms": d.delay_max_ms,
                "fail_pct": d.fail_pct, "fail_mode": d.fail_mode, "fail_status": d.fail_status,
            })
        })
        .collect();
    Value::Array(rows).to_string()
}

// ---- record mode -------------------------------------------------------------------
//
// `POST /mocks/record` fetches ONE url the user typed and saves the answer as a
// mock route. It makes the daemon send a request, so it needs the token. The
// fetch is `curl` (system trust store, no TLS stack of our own): http/https
// only, redirects are never followed (a 3xx is reported with its Location, so
// the user decides), the output is read through a hard cap, and a binary or
// compressed body is refused rather than stored.

/// Largest response (headers + body) read from the origin.
const RECORD_CAP: usize = paddock_core::mock::MAX_BODY + 64 * 1024;
const RECORD_TIMEOUT: Duration = Duration::from_secs(25);
/// Response headers worth keeping; cookies and the like are dropped.
const KEEP_HEADERS: [&str; 5] = [
    "content-type",
    "cache-control",
    "etag",
    "link",
    "content-language",
];

pub fn handles(path: &str) -> bool {
    path == "/mocks/record"
}

pub async fn handle(req: Request<Incoming>) -> Response<DumpsBody> {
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
    ) || req.method() != Method::POST
        || !crate::tinker::token_ok(hdr("x-paddock-tinker").as_deref())
    {
        return crate::tinker::reply(StatusCode::FORBIDDEN, "text/plain", "forbidden");
    }
    let reply = |v: Value| crate::tinker::reply(StatusCode::OK, "application/json", &v.to_string());
    let Ok(raw) = Limited::new(req.into_body(), 16 * 1024)
        .collect()
        .await
        .map(|c| c.to_bytes())
    else {
        return reply(json!({"ok": false, "error": "bad body"}));
    };
    let v: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let s = |k: &str| v[k].as_str().map(str::to_string);
    let extra: Vec<String> = v["headers"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    reply(
        match record(s("name"), s("url"), s("method"), s("path"), extra).await {
            Ok(v) => v,
            Err(e) => json!({"ok": false, "error": e}),
        },
    )
}

async fn record(
    name: Option<String>,
    url: Option<String>,
    method: Option<String>,
    path: Option<String>,
    extra: Vec<String>,
) -> Result<Value, String> {
    let name = name
        .filter(|n| paddock_core::mock::valid_name(n))
        .ok_or("name must be a-z, 0-9, `-`")?;
    let url = url.ok_or("missing url")?;
    let uri = check_target(&url)?;
    let method = method.unwrap_or_else(|| "GET".into()).to_ascii_uppercase();
    if !["GET", "POST", "PUT", "PATCH", "DELETE"].contains(&method.as_str()) {
        return Err("method must be GET, POST, PUT, PATCH or DELETE".into());
    }
    let route_path = match path {
        Some(p) if p.starts_with('/') && p.bytes().all(|b| b.is_ascii_graphic()) => p,
        Some(_) => return Err("path must start with `/`".into()),
        None => uri.path().to_string(),
    };
    check_headers(&extra)?;
    let raw = fetch(&method, &url, &extra).await?;
    let (status, headers, body) = parse_response(&raw)?;
    if (300..400).contains(&status) {
        let to = headers
            .iter()
            .find(|(k, _)| k == "location")
            .map(|x| x.1.as_str())
            .unwrap_or("?");
        return Err(format!(
            "the server redirected (HTTP {status}) to {to}; redirects aren't followed, so record that URL instead if you meant it"
        ));
    }
    let route = recorded_route(&method, &route_path, status, &headers, &body)?;
    let dir = paddock_core::mock::mocks_dir(None).map_err(|e| e.to_string())?;
    let routes = save_route(&dir, &name, route)?;
    RELOAD.notify_one();
    Ok(
        json!({"ok": true, "name": name, "method": method, "path": route_path, "status": status, "bytes": body.len(), "routes": routes}),
    )
}

/// http(s) with a host and no credentials in the URL; nothing but printable ASCII.
fn check_target(url: &str) -> Result<hyper::Uri, String> {
    if url.len() > 2048 || !url.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("that isn't a usable URL".into());
    }
    let uri: hyper::Uri = url
        .parse()
        .map_err(|_| "that isn't a usable URL".to_string())?;
    if !matches!(uri.scheme_str(), Some("http" | "https")) {
        return Err("only http:// and https:// URLs can be recorded".into());
    }
    match uri.authority() {
        Some(a) if !a.as_str().contains('@') && !a.host().is_empty() => Ok(uri),
        _ => Err("the URL needs a host and no user:password@".into()),
    }
}

fn check_headers(h: &[String]) -> Result<(), String> {
    let ok = |l: &String| {
        l.split_once(':').is_some_and(|(k, v)| {
            !k.is_empty()
                && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && v.bytes()
                    .all(|b| b == b' ' || b == b'\t' || b.is_ascii_graphic())
        })
    };
    if h.len() > 10 || !h.iter().all(ok) {
        return Err("headers must be `Name: value` lines (at most 10)".into());
    }
    Ok(())
}

async fn fetch(method: &str, url: &str, headers: &[String]) -> Result<Vec<u8>, String> {
    use tokio::io::AsyncReadExt;
    let mut cmd = tokio::process::Command::new("curl");
    // `-q` first: ignore any curlrc. `-g`: no URL globbing.
    cmd.args([
        "-q",
        "-sS",
        "-g",
        "-i",
        "--max-time",
        "20",
        "--proto",
        "=http,https",
        "-X",
        method,
    ]);
    for h in headers {
        cmd.arg("-H").arg(h);
    }
    cmd.arg("--url").arg(url);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| format!("couldn't run curl: {e}"))?;
    let (mut so, mut se) = (
        child.stdout.take().ok_or("no stdout")?,
        child.stderr.take().ok_or("no stderr")?,
    );
    let run = async {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let (mut so, mut se) = ((&mut so).take(RECORD_CAP as u64 + 1), (&mut se).take(2048));
        let (a, _) = tokio::join!(so.read_to_end(&mut out), se.read_to_end(&mut err));
        a.map_err(|e| e.to_string())?;
        if out.len() > RECORD_CAP {
            let _ = child.kill().await;
            return Err("the response is over 1 MB".to_string());
        }
        let st = child.wait().await.map_err(|e| e.to_string())?;
        if !st.success() {
            let e = String::from_utf8_lossy(&err).trim().to_string();
            return Err(if e.is_empty() {
                "the request failed".into()
            } else {
                e
            });
        }
        Ok(out)
    };
    tokio::time::timeout(RECORD_TIMEOUT, run)
        .await
        .unwrap_or_else(|_| Err("timed out".into()))
}

type Parsed = (u16, Vec<(String, String)>, Vec<u8>);

/// `curl -i` output -> (status, lowercase-named headers, body). Skips 1xx blocks.
fn parse_response(raw: &[u8]) -> Result<Parsed, String> {
    let mut rest = raw;
    loop {
        let end = rest
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or("no HTTP response")?;
        let head = String::from_utf8_lossy(&rest[..end]).into_owned();
        rest = &rest[end + 4..];
        let mut lines = head.lines();
        let status: u16 = lines
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .ok_or("no HTTP status")?;
        if (100..200).contains(&status) {
            continue;
        }
        let headers = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            .collect();
        return Ok((status, headers, rest.to_vec()));
    }
}

pub(crate) fn recorded_route(
    method: &str,
    path: &str,
    status: u16,
    headers: &[(String, String)],
    body: &[u8],
) -> Result<paddock_core::mock::Route, String> {
    use paddock_core::mock::{Body, Route};
    if headers
        .iter()
        .any(|(k, v)| k == "content-encoding" && !v.eq_ignore_ascii_case("identity"))
    {
        return Err("the response is compressed; can't store it".into());
    }
    let text = std::str::from_utf8(body)
        .map_err(|_| "the response isn't text (binary bodies can't be stored)".to_string())?;
    Ok(Route {
        method: method.into(),
        path: path.into(),
        status,
        headers: headers
            .iter()
            .filter(|(k, _)| KEEP_HEADERS.contains(&k.as_str()))
            .cloned()
            .collect(),
        body: (!text.is_empty()).then(|| Body::Text(text.to_string())),
        ..Default::default()
    })
}

static SAVE: Mutex<()> = Mutex::new(());

/// Add `route` to mock `name` in `dir` (same method+path replaces). Returns the route count.
pub(crate) fn save_route(
    dir: &Path,
    name: &str,
    route: paddock_core::mock::Route,
) -> Result<usize, String> {
    let _g = SAVE.lock().unwrap();
    let file = dir.join(format!("{name}.toml"));
    let mut m = match std::fs::read_to_string(&file) {
        Ok(t) => Mock::parse(name, &t)?,
        Err(_) => Mock {
            name: name.into(),
            ..Default::default()
        },
    };
    m.routes
        .retain(|r| !(r.method == route.method && r.path == route.path && r.when == route.when));
    m.routes.push(route);
    m.validate()?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!(".{name}.toml.tmp"));
    std::fs::write(&tmp, m.to_toml()?)
        .and_then(|_| std::fs::rename(&tmp, &file))
        .map_err(|e| e.to_string())?;
    Ok(m.routes.len())
}

/// Write a whole mock file (from an OpenAPI import). An existing mock is only replaced with `overwrite`.
pub fn create(dir: &Path, mock: &Mock, overwrite: bool) -> Result<(), String> {
    let _g = SAVE.lock().unwrap();
    mock.validate()?;
    let file = dir.join(format!("{}.toml", mock.name));
    if file.exists() && !overwrite {
        return Err(format!(
            "a mock named `{}` already exists; choose another name or overwrite it",
            mock.name
        ));
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!(".{}.toml.tmp", mock.name));
    std::fs::write(&tmp, mock.to_toml()?)
        .and_then(|_| std::fs::rename(&tmp, &file))
        .map_err(|e| e.to_string())?;
    RELOAD.notify_one();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn serves_logs_reloads_and_stops() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        init();
        let dir = std::env::temp_dir().join(format!("pdk-mocks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let toml = |body: &str| format!("[[route]]\npath = \"/hi/:n\"\nbody = \"{body}\"\n");
        let sync_dir = |d: std::path::PathBuf| async move {
            tokio::task::spawn_blocking(move || sync(&d)).await.unwrap()
        };
        std::fs::write(dir.join("t1.toml"), toml("one")).unwrap();
        let targets = sync_dir(dir.clone()).await;
        let addr = targets["t1.mock"].trim_start_matches("http://").to_string();
        let get = |addr: String, path: &'static str| async move {
            let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
            let req = format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
            s.write_all(req.as_bytes()).await.unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).await.unwrap();
            out
        };
        assert!(get(addr.clone(), "/hi/5").await.ends_with("one"));
        assert!(get(addr.clone(), "/nope").await.starts_with("HTTP/1.1 404"));
        // Editing the file and syncing again swaps the routes on the same port.
        std::fs::write(dir.join("t1.toml"), toml("two")).unwrap();
        let again = sync_dir(dir.clone()).await;
        assert_eq!(again["t1.mock"], targets["t1.mock"]);
        assert!(get(addr, "/hi/5").await.ends_with("two"));
        let rows: Value = serde_json::from_str(&json()).unwrap();
        let t1 = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == "t1")
            .unwrap();
        assert_eq!(t1["log"].as_array().unwrap().len(), 3);
        assert_eq!(t1["log"][0]["path"], "/hi/5");
        std::fs::remove_file(dir.join("t1.toml")).unwrap();
        assert!(!sync_dir(dir.clone()).await.contains_key("t1.mock"));
        let _ = std::fs::remove_dir_all(&dir);
        injected_faults_and_counters().await;
    }

    #[test]
    fn record_targets_are_http_only_without_credentials() {
        assert!(check_target("https://api.example.com/v1/x?y=1").is_ok());
        assert!(check_target("http://127.0.0.1:8080/").is_ok());
        for bad in [
            "file:///etc/passwd",
            "ftp://x/y",
            "gopher://x",
            "https://u:p@x.com/",
            "https://x.com@evil.com/",
            "/relative",
            "https://a b/",
            "https:///x",
            "",
            "https://x.com/\r\nHost: y",
        ] {
            assert!(check_target(bad).is_err(), "{bad:?}");
        }
        assert!(check_headers(&["Authorization: Bearer x".into()]).is_ok());
        for bad in ["@/etc/passwd", "no-colon", "Bad Name: v", "X: a\r\nY: b"] {
            assert!(check_headers(&[bad.to_string()]).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn parses_curl_output_and_builds_a_route() {
        let raw = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/2 201\r\ncontent-type: application/json\r\nSet-Cookie: s=1\r\nETag: \"a\"\r\n\r\n{\"id\":1}";
        let (st, h, body) = parse_response(raw).unwrap();
        assert_eq!((st, body.as_slice()), (201, br#"{"id":1}"#.as_slice()));
        let r = recorded_route("GET", "/v1/x", st, &h, &body).unwrap();
        assert_eq!(r.status, 201);
        assert_eq!(r.headers.len(), 2); // no set-cookie
        assert!(r.headers.contains_key("etag"));
        assert!(parse_response(b"garbage").is_err());
        assert!(recorded_route("GET", "/", 200, &[], &[0xff, 0xfe]).is_err());
        assert!(recorded_route(
            "GET",
            "/",
            200,
            &[("content-encoding".into(), "gzip".into())],
            b"x"
        )
        .is_err());
        assert!(recorded_route("GET", "/", 204, &[], b"")
            .unwrap()
            .body
            .is_none());
    }

    #[test]
    fn saved_routes_replace_the_same_method_and_path() {
        let dir = std::env::temp_dir().join(format!("pdk-rec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rt = |p: &str, b: &str| {
            recorded_route(
                "GET",
                p,
                200,
                &[("content-type".into(), "text/plain".into())],
                b.as_bytes(),
            )
            .unwrap()
        };
        assert_eq!(save_route(&dir, "up", rt("/a", "one")).unwrap(), 1);
        assert_eq!(save_route(&dir, "up", rt("/b", "x")).unwrap(), 2);
        assert_eq!(save_route(&dir, "up", rt("/a", "two")).unwrap(), 2);
        let m = Mock::parse("up", &std::fs::read_to_string(dir.join("up.toml")).unwrap()).unwrap();
        assert_eq!(m.respond("GET", "/a", &[], &[]).body, b"two");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Run from the test above: `sync` owns the process-wide mock set and the
    /// runtime handle, so only one test may drive it.
    async fn injected_faults_and_counters() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = std::env::temp_dir().join(format!("pdk-faults-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("flaky.toml"),
            "fail_pct = 100\nfail_mode = \"reset\"\n[[route]]\npath = \"/\"\nbody = \"ok\"\n",
        )
        .unwrap();
        let d = dir.clone();
        let targets = tokio::task::spawn_blocking(move || sync(&d)).await.unwrap();
        let addr = targets["flaky.mock"]
            .trim_start_matches("http://")
            .to_string();
        let mut s = tokio::net::TcpStream::connect(&addr).await.unwrap();
        s.write_all(b"POST /?a=1 HTTP/1.1\r\nHost: x\r\nAuthorization: secret\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc").await.unwrap();
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out).await;
        assert!(out.is_empty(), "a reset sends nothing");
        let rows: Value = serde_json::from_str(&json()).unwrap();
        let row = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == "flaky")
            .unwrap();
        assert_eq!(
            (row["count"].as_u64(), row["faults"].as_u64()),
            (Some(1), Some(1))
        );
        assert_eq!(row["last"]["body"], "abc");
        assert_eq!(row["last"]["path"], "/?a=1");
        assert!(row["last"]["headers"].to_string().contains("[redacted]"));
        assert!(!row["last"]["headers"].to_string().contains("secret"));
        std::fs::remove_file(dir.join("flaky.toml")).unwrap();
        let d = dir.clone();
        tokio::task::spawn_blocking(move || sync(&d)).await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_refuses_to_clobber_unless_told() {
        let dir = std::env::temp_dir().join(format!("pdk-create-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let m = Mock {
            name: "spec".into(),
            routes: vec![paddock_core::mock::Route::default()],
            ..Default::default()
        };
        create(&dir, &m, false).unwrap();
        assert!(create(&dir, &m, false)
            .unwrap_err()
            .contains("already exists"));
        create(&dir, &m, true).unwrap();
        assert_eq!(
            Mock::parse(
                "spec",
                &std::fs::read_to_string(dir.join("spec.toml")).unwrap()
            )
            .unwrap()
            .routes
            .len(),
            1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn log_cap_is_200() {
        assert_eq!(LOG_CAP, 200);
    }
}
