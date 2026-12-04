//! HTTP mock servers (`paddock mock`). Each mock in `~/.paddock/mocks` gets a
//! loopback listener on a free port; the registry routes `<name>.mock.<tld>` to
//! it through the same path as a reverse proxy (see `Registry::proxy_target`).
//! The last [`LOG_CAP`] requests per mock are kept for `/mocks` on the viewer.

use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use paddock_core::mock::Mock;
use serde_json::{json, Value};

const LOG_CAP: usize = 200;
pub const PAGE: &str = include_str!("mocks.html");

type Log = Arc<Mutex<VecDeque<Value>>>;

struct Running {
    port: u16,
    def: Arc<RwLock<Mock>>,
    log: Log,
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
    let Some(handle) = HANDLE.get() else { return BTreeMap::new() };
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
        let task = handle.spawn(accept(listener, name.clone(), def.clone(), log.clone()));
        state.insert(name, Running { port, def, log, task });
    }
    state
        .iter()
        .map(|(n, r)| (format!("{n}.mock"), format!("http://127.0.0.1:{}", r.port)))
        .collect()
}

async fn accept(listener: tokio::net::TcpListener, name: String, def: Arc<RwLock<Mock>>, log: Log) {
    loop {
        let Ok((stream, _)) = listener.accept().await else { continue };
        let (name, def, log) = (name.clone(), def.clone(), log.clone());
        tokio::spawn(async move {
            let svc = service_fn(move |req| serve(req, name.clone(), def.clone(), log.clone()));
            let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), svc).await;
        });
    }
}

fn decode(s: &str) -> String {
    percent_encoding::percent_decode_str(&s.replace('+', " ")).decode_utf8_lossy().into_owned()
}

async fn serve(
    req: Request<Incoming>,
    name: String,
    def: Arc<RwLock<Mock>>,
    log: Log,
) -> Result<Response<Full<Bytes>>, Infallible> {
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
    let reply = def.read().unwrap().respond(&method, &path, &query, &headers);
    if !reply.delay.is_zero() {
        tokio::time::sleep(reply.delay).await;
    }
    {
        let mut l = log.lock().unwrap();
        if l.len() >= LOG_CAP {
            l.pop_front();
        }
        let at = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        l.push_back(json!({
            "at": at,
            "mock": name,
            "method": method,
            "path": req.uri().path_and_query().map(|p| p.as_str()).unwrap_or("/"),
            "status": reply.status,
            "matched": reply.matched,
            "ms": start.elapsed().as_millis() as u64,
        }));
    }
    let mut resp = Response::builder().status(reply.status);
    for (k, v) in &reply.headers {
        resp = resp.header(k, v);
    }
    Ok(resp
        .body(Full::new(Bytes::from(reply.body)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::from("bad mock headers")))))
}

/// `[{name, port, routes, log: [newest first]}]` for the viewer and CLI.
pub fn json() -> String {
    let state = STATE.lock().unwrap();
    let rows: Vec<Value> = state
        .iter()
        .map(|(n, r)| {
            let log: Vec<Value> = r.log.lock().unwrap().iter().rev().cloned().collect();
            json!({ "name": n, "port": r.port, "routes": r.def.read().unwrap().routes.len(), "log": log })
        })
        .collect();
    Value::Array(rows).to_string()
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
        let sync_dir = |d: std::path::PathBuf| async move { tokio::task::spawn_blocking(move || sync(&d)).await.unwrap() };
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
        let t1 = rows.as_array().unwrap().iter().find(|r| r["name"] == "t1").unwrap();
        assert_eq!(t1["log"].as_array().unwrap().len(), 3);
        assert_eq!(t1["log"][0]["path"], "/hi/5");
        std::fs::remove_file(dir.join("t1.toml")).unwrap();
        assert!(!sync_dir(dir.clone()).await.contains_key("t1.mock"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn log_cap_is_200() {
        assert_eq!(LOG_CAP, 200);
    }
}
