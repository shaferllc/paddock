//! `/debugger` — a browser step debugger for PHP over Xdebug's DBGp.
//!
//! Off by default. `paddock debug on` (or the page's Listen button) makes the daemon listen for
//! Xdebug on `127.0.0.1:<port>` (9003, or the port `paddock xdebug port` set). Only the loopback
//! address is ever bound, and the port is released again on `debug off`, so an IDE can have it the
//! rest of the time. A taken port is reported with a free suggestion, never silently skipped.
//!
//! One Xdebug session is driven at a time. Others queue (at most [`MAX_QUEUE`]) and are detached
//! after the idle limit, as is a session nobody has acted on for that long (60 s,
//! `PADDOCK_DEBUG_IDLE_SECS`), so a forgotten page never wedges a PHP request. Closing the
//! listener drops every connection, which lets blocked requests carry on without a debugger.
//!
//! The browser sees: `GET /debugger` (page), `GET /debugger.json` (state, read-only, no token),
//! and token-gated (`x-paddock-tinker`, [`crate::tinker::token_ok`]) `GET /debugger/source` and
//! `POST /debugger/{listen,action,breakpoint,prop}`. Every request passes the same Host/Origin
//! check as Web Tinker (`tinker::same_origin`) and the viewer listener's Sec-Fetch-Site guard.
//!
//! What it never does: evaluate code. Watches and variable expansion are `property_get` on a
//! validated variable path ([`dbgp::valid_var_name`]); conditional breakpoints are one validated
//! comparison ([`dbgp::condition_expr`]). `eval`, `property_set` and `expr` cannot even be encoded.
//! Source reads and breakpoints are confined to linked site roots (canonicalized, prefix-checked,
//! no dot-components, source-like extensions only, 1 MiB).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use http_body_util::{BodyExt, Limited};
use hyper::body::Incoming;
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::task::JoinHandle;

use crate::dbgp::{self, Node};
use crate::dumps::DumpsBody;

pub const DEFAULT_PORT: u16 = 9003;
pub const PAGE: &str = include_str!("debugger.html");

const MAX_QUEUE: usize = 8;
const MAX_EVENTS: usize = 200;
const MAX_BPS: usize = 100;
const MAX_FRAMES: usize = 50;
const MAX_SOURCE: usize = 1024 * 1024;
const MAX_BODY: usize = 16 * 1024;
const INIT_TIMEOUT: Duration = Duration::from_secs(5);
const CMD_TIMEOUT: Duration = Duration::from_secs(10);
const RUN_TIMEOUT: Duration = Duration::from_secs(120);
const SOURCE_EXTS: &[&str] = &[
    "php", "phtml", "inc", "module", "theme", "install", "twig", "tpl", "html",
];

fn idle() -> Duration {
    Duration::from_secs(
        paddock_core::env::var("PADDOCK_DEBUG_IDLE_SECS")
            .and_then(|s| s.parse().ok())
            .filter(|n| *n > 0)
            .unwrap_or(60),
    )
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------- shared state

struct Bp {
    id: u32,
    file: String,
    line: u32,
    cond: Option<String>,
    /// Xdebug's id for it in the active session; `None` until applied.
    xid: Option<String>,
    err: Option<String>,
}

struct Queued {
    id: u64,
    conn: Conn,
}

#[derive(Default)]
struct Inner {
    tasks: Vec<JoinHandle<()>>,
    port: Option<u16>,
    bps: Vec<Bp>,
    next_bp: u32,
    removed: Vec<String>,
    events: VecDeque<Value>,
    view: Option<Value>,
    queue: VecDeque<Queued>,
    tx: Option<mpsc::Sender<Msg>>,
}

fn st() -> &'static Mutex<Inner> {
    static S: OnceLock<Mutex<Inner>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Inner::default()))
}

fn notify() -> &'static Arc<Notify> {
    static N: OnceLock<Arc<Notify>> = OnceLock::new();
    N.get_or_init(|| Arc::new(Notify::new()))
}

fn log(msg: impl AsRef<str>) {
    let mut s = st().lock().unwrap();
    if s.events.len() >= MAX_EVENTS {
        s.events.pop_front();
    }
    s.events
        .push_back(json!({"t": now_ms(), "m": dbgp::cut(msg.as_ref(), 240)}));
}

fn set_view(f: impl FnOnce(&mut Value)) {
    let mut s = st().lock().unwrap();
    if let Some(v) = s.view.as_mut() {
        f(v);
    }
}

// ---------------------------------------------------------------------------- paths

/// `file:///a%20b.php` -> `/a b.php`; anything not a plain `file://` URI is returned as is.
fn path_of_uri(uri: &str) -> String {
    match uri.strip_prefix("file://") {
        Some(p) => percent_encoding::percent_decode_str(p)
            .decode_utf8_lossy()
            .into_owned(),
        None => uri.to_string(),
    }
}

fn uri_of_path(path: &str) -> String {
    const SET: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS
        .add(b' ')
        .add(b'"')
        .add(b'%')
        .add(b'#')
        .add(b'?')
        .add(b'<')
        .add(b'>')
        .add(b'`')
        .add(b'\\')
        .add(b'^')
        .add(b'{')
        .add(b'}')
        .add(b'|');
    format!(
        "file://{}",
        percent_encoding::utf8_percent_encode(path, SET)
    )
}

fn site_roots() -> Vec<(String, PathBuf)> {
    let Ok(path) = paddock_core::paths::local_config(None) else {
        return vec![];
    };
    let Ok(cfg) = paddock_core::config::LocalConfig::load(&path) else {
        return vec![];
    };
    paddock_core::sites::resolve(&cfg)
        .into_iter()
        .filter_map(|s| s.path.canonicalize().ok().map(|p| (s.name, p)))
        .collect()
}

/// Canonicalize `path` and require it inside one of `roots` with no dot-component below the root
/// (`.env`, `.git`). Returns the canonical path and the site name.
fn confine(path: &str, roots: &[(String, PathBuf)]) -> Result<(PathBuf, String), String> {
    if path.is_empty() || path.len() > 1024 || path.contains('\0') || !Path::new(path).is_absolute()
    {
        return Err("not an absolute file path".into());
    }
    let real = Path::new(path)
        .canonicalize()
        .map_err(|_| "no such file".to_string())?;
    for (name, root) in roots {
        if let Ok(rel) = real.strip_prefix(root) {
            if rel
                .components()
                .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
            {
                return Err("hidden files are not shown".into());
            }
            return Ok((real, name.clone()));
        }
    }
    Err("outside every linked site".into())
}

fn read_source(path: &Path) -> Result<(String, bool), String> {
    let ext_ok = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| SOURCE_EXTS.contains(&e.to_ascii_lowercase().as_str()));
    if !ext_ok {
        return Err("only source files (php, phtml, inc, twig, ...) are shown".into());
    }
    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    if !f.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("not a regular file".into());
    }
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(f, MAX_SOURCE as u64 + 1), &mut buf)
        .map_err(|e| e.to_string())?;
    let truncated = buf.len() > MAX_SOURCE;
    buf.truncate(MAX_SOURCE);
    Ok((String::from_utf8_lossy(&buf).into_owned(), truncated))
}

// ---------------------------------------------------------------------------- connection

struct Conn {
    stream: TcpStream,
    buf: Vec<u8>,
    txid: u32,
    init: Node,
}

impl Conn {
    async fn read_node(&mut self) -> Result<Node, String> {
        let mut tmp = [0u8; 8192];
        loop {
            if let Some(xml) = dbgp::take_frame(&mut self.buf)? {
                return dbgp::parse_xml(&xml);
            }
            let n = self
                .stream
                .read(&mut tmp)
                .await
                .map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("Xdebug closed the connection".into());
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
    }

    async fn send(
        &mut self,
        cmd: &str,
        args: &[(char, &str)],
        data: Option<&str>,
    ) -> Result<u32, String> {
        self.txid += 1;
        let bytes = dbgp::encode(cmd, self.txid, args, data)?;
        tokio::time::timeout(CMD_TIMEOUT, self.stream.write_all(&bytes))
            .await
            .map_err(|_| "write timed out".to_string())?
            .map_err(|e| e.to_string())?;
        Ok(self.txid)
    }

    /// Wait for the response to `tx`; `stream` and `notify` packets in between are skipped.
    async fn response(&mut self, tx: u32) -> Result<Node, String> {
        for _ in 0..32 {
            let n = self.read_node().await?;
            if n.name == "response" && n.attr("transaction_id") == Some(&tx.to_string()) {
                return match dbgp::response_error(&n) {
                    Some(e) => Err(e),
                    None => Ok(n),
                };
            }
        }
        Err("no matching response".into())
    }

    async fn call(
        &mut self,
        cmd: &str,
        args: &[(char, &str)],
        data: Option<&str>,
    ) -> Result<Node, String> {
        let tx = self.send(cmd, args, data).await?;
        tokio::time::timeout(CMD_TIMEOUT, self.response(tx))
            .await
            .map_err(|_| format!("`{cmd}` timed out"))?
    }
}

enum Msg {
    Act(&'static str, oneshot::Sender<Result<(), String>>),
    Prop {
        name: String,
        ctx: u8,
        depth: u32,
        page: u32,
        reply: oneshot::Sender<Result<Value, String>>,
    },
    Sync,
}

enum Outcome {
    Break,
    Ended,
}

// ---------------------------------------------------------------------------- listener

fn permits() -> &'static Arc<tokio::sync::Semaphore> {
    static P: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
    P.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(16)))
}

/// Read the init packet, then queue the connection for the runner.
async fn admit(stream: TcpStream) {
    let mut c = Conn {
        stream,
        buf: Vec::new(),
        txid: 0,
        init: Node::default(),
    };
    match tokio::time::timeout(INIT_TIMEOUT, c.read_node()).await {
        Ok(Ok(n)) if n.name == "init" => c.init = n,
        _ => return log("a connection to the debug port did not speak DBGp; dropped"),
    }
    static IDS: AtomicU64 = AtomicU64::new(1);
    let id = IDS.fetch_add(1, Ordering::Relaxed);
    {
        let mut s = st().lock().unwrap();
        if s.queue.len() >= MAX_QUEUE {
            drop(s);
            return log("debug queue full; a session was refused");
        }
        s.queue.push_back(Queued { id, conn: c });
    }
    notify().notify_one();
    // Released (dropped, so PHP carries on) if the runner has not reached it within the idle limit.
    tokio::spawn(async move {
        tokio::time::sleep(idle()).await;
        let mut s = st().lock().unwrap();
        if let Some(i) = s.queue.iter().position(|q| q.id == id) {
            s.queue.remove(i);
            drop(s);
            log("a queued session waited too long and was released");
        }
    });
}

async fn runner() {
    loop {
        let next = st().lock().unwrap().queue.pop_front();
        match next {
            Some(q) => session(q.conn).await,
            None => notify().notified().await,
        }
    }
}

/// Bind loopback only. On failure: the reason and a free port to offer instead.
async fn start(port: u16) -> Result<(), (String, Option<u16>)> {
    if st().lock().unwrap().port == Some(port) {
        return Ok(());
    }
    stop();
    let l = match TcpListener::bind(("127.0.0.1", port)).await {
        Ok(l) => l,
        Err(e) => {
            let free = (port.saturating_add(1)..=port.saturating_add(100))
                .find(|p| std::net::TcpListener::bind(("127.0.0.1", *p)).is_ok());
            let why = if e.kind() == std::io::ErrorKind::AddrInUse {
                format!("port {port} is in use, probably by your IDE's debug listener. Stop that, or use another port")
            } else {
                format!("can't listen on 127.0.0.1:{port}: {e}")
            };
            return Err((why, free));
        }
    };
    let accept = tokio::spawn(async move {
        loop {
            match l.accept().await {
                Ok((s, _)) => match permits().clone().try_acquire_owned() {
                    Ok(p) => {
                        tokio::spawn(async move {
                            admit(s).await;
                            drop(p);
                        });
                    }
                    Err(_) => drop(s),
                },
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    });
    let run = tokio::spawn(runner());
    let mut s = st().lock().unwrap();
    s.port = Some(port);
    s.tasks = vec![accept, run];
    drop(s);
    log(format!("listening on 127.0.0.1:{port}"));
    Ok(())
}

/// Close the listener and every connection (queued or active); PHP carries on without a debugger.
fn stop() {
    let mut s = st().lock().unwrap();
    for t in s.tasks.drain(..) {
        t.abort();
    }
    let was = s.port.take();
    s.queue.clear();
    s.tx = None;
    s.view = None;
    for b in s.bps.iter_mut() {
        b.xid = None;
    }
    s.removed.clear();
    drop(s);
    if was.is_some() {
        log("stopped listening");
    }
}

// ---------------------------------------------------------------------------- one session

async fn session(mut c: Conn) {
    let file = c.init.attr("fileuri").map(path_of_uri).unwrap_or_default();
    let site = confine(&file, &site_roots()).ok().map(|x| x.1);
    let (tx, mut rx) = mpsc::channel(16);
    {
        let mut s = st().lock().unwrap();
        s.tx = Some(tx);
        s.removed.clear();
        for b in s.bps.iter_mut() {
            b.xid = None;
            b.err = None;
        }
        s.view = Some(
            json!({"state": "starting", "file": dbgp::cut(&file, 300), "line": 0, "site": site,
            "idekey": dbgp::cut(c.init.attr("idekey").unwrap_or(""), 40), "since": now_ms(), "stack": [], "locals": [], "globals": []}),
        );
    }
    log(format!("session from {}", dbgp::cut(&file, 200)));
    let reason = match drive(&mut c, &mut rx).await {
        Ok(r) | Err(r) => r,
    };
    {
        let mut s = st().lock().unwrap();
        s.tx = None;
        if let Some(v) = s.view.as_mut() {
            v["state"] = json!("ended");
            v["reason"] = json!(dbgp::cut(&reason, 200));
        }
    }
    log(format!("session ended: {reason}"));
}

async fn drive(c: &mut Conn, rx: &mut mpsc::Receiver<Msg>) -> Result<String, String> {
    for (k, v) in [
        ("max_depth", "1".to_string()),
        ("max_children", dbgp::MAX_CHILDREN.to_string()),
        ("max_data", dbgp::MAX_STR.to_string()),
        ("show_hidden", "0".into()),
    ] {
        let _ = c.call("feature_set", &[('n', k), ('v', &v)], None).await;
    }
    sync_bps(c).await;
    // With breakpoints, run to the first; without, stop on the first line so there is something to see.
    let has_bps = !st().lock().unwrap().bps.is_empty();
    let mut out = exec(c, rx, if has_bps { "run" } else { "step_into" }).await?;
    loop {
        if let Outcome::Ended = out {
            return Ok("the request finished".into());
        }
        snapshot(c).await?;
        let cmd = loop {
            let Ok(Some(msg)) = tokio::time::timeout(idle(), rx.recv()).await else {
                let _ = c.send("detach", &[], None).await;
                return Ok(format!(
                    "idle for {} s, detached so the request could finish",
                    idle().as_secs()
                ));
            };
            match msg {
                Msg::Sync => sync_bps(c).await,
                Msg::Prop {
                    name,
                    ctx,
                    depth,
                    page,
                    reply,
                } => {
                    let _ = reply.send(prop(c, &name, ctx, depth, page).await);
                }
                Msg::Act(cmd @ ("stop" | "detach"), reply) => {
                    let r = c.send(cmd, &[], None).await;
                    let _ = reply.send(r.map(|_| ()));
                    return Ok(if cmd == "stop" {
                        "stopped from the page".into()
                    } else {
                        "detached from the page".into()
                    });
                }
                Msg::Act(cmd, reply) => {
                    let _ = reply.send(Ok(()));
                    break cmd;
                }
            }
        };
        out = exec(c, rx, cmd).await?;
    }
}

/// Send an execution command and wait for the script to stop again. Meanwhile the page's requests
/// are answered "running"; only Stop is honoured (by dropping the connection).
async fn exec(c: &mut Conn, rx: &mut mpsc::Receiver<Msg>, cmd: &str) -> Result<Outcome, String> {
    let tx = c.send(cmd, &[], None).await?;
    set_view(|v| v["state"] = json!("running"));
    let deadline = tokio::time::sleep(RUN_TIMEOUT);
    tokio::pin!(deadline);
    let resp = loop {
        tokio::select! {
            r = c.response(tx) => break r?,
            m = rx.recv() => match m {
                Some(Msg::Act("stop" | "detach", reply)) => {
                    let _ = reply.send(Ok(()));
                    return Err("stopped from the page while running".into());
                }
                Some(Msg::Act(_, reply)) => { let _ = reply.send(Err("the script is running; wait for the next break".into())); }
                Some(Msg::Prop { reply, .. }) => { let _ = reply.send(Err("the script is running".into())); }
                Some(Msg::Sync) => {}
                None => return Err("closed".into()),
            },
            _ = &mut deadline => return Err(format!("the script ran {} s without stopping; connection dropped", RUN_TIMEOUT.as_secs())),
        }
    };
    Ok(match resp.attr("status") {
        Some("break") => Outcome::Break,
        _ => Outcome::Ended,
    })
}

async fn snapshot(c: &mut Conn) -> Result<(), String> {
    let stack = c.call("stack_get", &[], None).await?;
    let frames: Vec<Value> = stack
        .children
        .iter()
        .filter(|n| n.name == "stack")
        .take(MAX_FRAMES)
        .map(|n| {
            json!({"level": n.attr("level").and_then(|v| v.parse::<u32>().ok()).unwrap_or(0), "where": dbgp::cut(n.attr("where").unwrap_or(""), 120),
                "file": dbgp::cut(&path_of_uri(n.attr("filename").unwrap_or("")), 300), "line": n.attr("lineno").and_then(|v| v.parse::<u32>().ok()).unwrap_or(0)})
        })
        .collect();
    let locals = c
        .call("context_get", &[('c', "0"), ('d', "0")], None)
        .await
        .map(|r| dbgp::props_json(&r.children))
        .unwrap_or_default();
    let globals = c
        .call("context_get", &[('c', "1"), ('d', "0")], None)
        .await
        .map(|r| dbgp::props_json(&r.children))
        .unwrap_or_default();
    let (file, line) = frames
        .first()
        .map(|f| (f["file"].clone(), f["line"].clone()))
        .unwrap_or((Value::Null, json!(0)));
    log(format!(
        "break at {}:{}",
        file.as_str().unwrap_or("?"),
        line
    ));
    set_view(|v| {
        v["state"] = json!("break");
        v["seq"] = json!(v["seq"].as_u64().unwrap_or(0) + 1);
        v["stack"] = json!(frames);
        v["locals"] = json!(locals);
        v["globals"] = json!(globals);
        v["file"] = file;
        v["line"] = line;
    });
    Ok(())
}

async fn prop(c: &mut Conn, name: &str, ctx: u8, depth: u32, page: u32) -> Result<Value, String> {
    let (cs, ds, ps) = (ctx.to_string(), depth.to_string(), page.to_string());
    let mut args = vec![('n', name), ('c', cs.as_str()), ('d', ds.as_str())];
    if page > 0 {
        args.push(('p', ps.as_str()));
    }
    let n = c.call("property_get", &args, None).await?;
    Ok(json!(dbgp::props_json(&n.children)))
}

/// Push breakpoint changes to Xdebug: remove what the page removed, set what is new.
async fn sync_bps(c: &mut Conn) {
    let (rm, add) = {
        let mut s = st().lock().unwrap();
        let rm = std::mem::take(&mut s.removed);
        let add: Vec<(u32, String, u32, Option<String>)> = s
            .bps
            .iter()
            .filter(|b| b.xid.is_none() && b.err.is_none())
            .map(|b| (b.id, b.file.clone(), b.line, b.cond.clone()))
            .collect();
        (rm, add)
    };
    for x in rm {
        let _ = c.call("breakpoint_remove", &[('d', &x)], None).await;
    }
    for (id, file, line, cond) in add {
        let (uri, ln) = (uri_of_path(&file), line.to_string());
        let r = match &cond {
            Some(e) => {
                c.call(
                    "breakpoint_set",
                    &[('t', "conditional"), ('f', &uri), ('n', &ln)],
                    Some(e),
                )
                .await
            }
            None => {
                c.call(
                    "breakpoint_set",
                    &[('t', "line"), ('f', &uri), ('n', &ln)],
                    None,
                )
                .await
            }
        };
        let mut s = st().lock().unwrap();
        if let Some(b) = s.bps.iter_mut().find(|b| b.id == id) {
            match r {
                Ok(n) => b.xid = Some(dbgp::cut(n.attr("id").unwrap_or("?"), 40)),
                Err(e) => b.err = Some(e),
            }
        }
    }
}

// ---------------------------------------------------------------------------- HTTP

pub fn handles(path: &str) -> bool {
    path == "/debugger" || path == "/debugger.json" || path.starts_with("/debugger/")
}

fn jr(status: StatusCode, v: Value) -> Response<DumpsBody> {
    crate::tinker::reply(status, "application/json", &v.to_string())
}

fn state_json() -> Value {
    let s = st().lock().unwrap();
    json!({
        "listening": s.port.is_some(), "port": s.port, "default_port": DEFAULT_PORT, "idle_secs": idle().as_secs(),
        "session": s.view, "queue": s.queue.len(),
        "breakpoints": s.bps.iter().map(|b| json!({"id": b.id, "file": b.file, "line": b.line, "cond": b.cond, "applied": b.xid.is_some(), "error": b.err})).collect::<Vec<_>>(),
        "events": s.events,
    })
}

async fn ask<T>(msg: impl FnOnce(oneshot::Sender<Result<T, String>>) -> Msg) -> Result<T, String> {
    let tx = st()
        .lock()
        .unwrap()
        .tx
        .clone()
        .ok_or("no debug session is waiting")?;
    let (r, rx) = oneshot::channel();
    tx.send(msg(r))
        .await
        .map_err(|_| "the session just ended".to_string())?;
    tokio::time::timeout(CMD_TIMEOUT + Duration::from_secs(2), rx)
        .await
        .map_err(|_| "timed out".to_string())?
        .map_err(|_| "the session just ended".to_string())?
}

fn query_param(q: &str, k: &str) -> Option<String> {
    q.split('&')
        .find_map(|p| p.strip_prefix(k)?.strip_prefix('='))
        .map(|v| {
            percent_encoding::percent_decode_str(v)
                .decode_utf8_lossy()
                .into_owned()
        })
}

pub async fn handle(req: Request<Incoming>) -> Response<DumpsBody> {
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
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    let query = req.uri().query().unwrap_or("").to_string();
    match (&method, path.as_str()) {
        (&Method::GET, "/debugger") => {
            return crate::tinker::reply(StatusCode::OK, "text/html; charset=utf-8", PAGE)
        }
        (&Method::GET, "/debugger.json") => return jr(StatusCode::OK, state_json()),
        _ => {}
    }
    // Everything below reads source or acts on a session.
    if !crate::tinker::token_ok(hdr("x-paddock-tinker").as_deref()) {
        return plain(StatusCode::FORBIDDEN, "forbidden");
    }
    if method == Method::GET && path == "/debugger/source" {
        let Some(file) = query_param(&query, "file") else {
            return jr(
                StatusCode::BAD_REQUEST,
                json!({"ok": false, "error": "no file"}),
            );
        };
        return match confine(&file, &site_roots()).and_then(|(p, site)| {
            read_source(&p).map(|(text, truncated)| (p, site, text, truncated))
        }) {
            Ok((p, site, text, truncated)) => jr(
                StatusCode::OK,
                json!({"ok": true, "file": p.to_string_lossy(), "site": site, "text": text, "truncated": truncated}),
            ),
            Err(e) => jr(StatusCode::OK, json!({"ok": false, "error": e})),
        };
    }
    if method != Method::POST {
        return plain(StatusCode::NOT_FOUND, "not found");
    }
    let Ok(body) = Limited::new(req.into_body(), MAX_BODY)
        .collect()
        .await
        .map(|c| c.to_bytes())
    else {
        return jr(
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "bad body"}),
        );
    };
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let fail = |e: String| jr(StatusCode::OK, json!({"ok": false, "error": e}));
    match path.as_str() {
        "/debugger/listen" => {
            if v["on"] != json!(true) {
                stop();
                return jr(StatusCode::OK, json!({"ok": true, "listening": false}));
            }
            let port = v["port"].as_u64().unwrap_or(DEFAULT_PORT as u64);
            if !(1024..=65535).contains(&port) {
                return fail("the port must be between 1024 and 65535".into());
            }
            match start(port as u16).await {
                Ok(()) => jr(
                    StatusCode::OK,
                    json!({"ok": true, "listening": true, "port": port}),
                ),
                Err((why, free)) => jr(
                    StatusCode::OK,
                    json!({"ok": false, "error": why, "suggested": free}),
                ),
            }
        }
        "/debugger/action" => {
            let cmd: &'static str = match v["cmd"].as_str() {
                Some("continue") => "run",
                Some("over") => "step_over",
                Some("into") => "step_into",
                Some("out") => "step_out",
                Some("stop") => "stop",
                Some("detach") => "detach",
                _ => return fail("unknown action".into()),
            };
            match ask(|r| Msg::Act(cmd, r)).await {
                Ok(()) => jr(StatusCode::OK, json!({"ok": true})),
                Err(e) => fail(e),
            }
        }
        "/debugger/prop" => {
            let name = v["name"].as_str().unwrap_or("");
            if !dbgp::valid_var_name(name) {
                return fail(
                    "only plain variable paths ($a, $a->b, $a['k']) can be looked up".into(),
                );
            }
            let (ctx, depth, page) = (
                v["ctx"].as_u64().unwrap_or(0),
                v["depth"].as_u64().unwrap_or(0),
                v["page"].as_u64().unwrap_or(0),
            );
            if ctx > 1 || depth >= MAX_FRAMES as u64 || page > 1000 {
                return fail("bad context, depth or page".into());
            }
            let name = name.to_string();
            match ask(|reply| Msg::Prop {
                name,
                ctx: ctx as u8,
                depth: depth as u32,
                page: page as u32,
                reply,
            })
            .await
            {
                Ok(props) => jr(StatusCode::OK, json!({"ok": true, "props": props})),
                Err(e) => fail(e),
            }
        }
        "/debugger/breakpoint" => match breakpoint(&v) {
            Ok(()) => {
                let tx = st().lock().unwrap().tx.clone();
                if let Some(tx) = tx {
                    let _ = tx.try_send(Msg::Sync);
                }
                jr(StatusCode::OK, json!({"ok": true}))
            }
            Err(e) => fail(e),
        },
        _ => plain(StatusCode::NOT_FOUND, "not found"),
    }
}

fn breakpoint(v: &Value) -> Result<(), String> {
    match v["op"].as_str() {
        Some("remove") => {
            let id = v["id"].as_u64().ok_or("no breakpoint id")? as u32;
            let mut s = st().lock().unwrap();
            let i = s
                .bps
                .iter()
                .position(|b| b.id == id)
                .ok_or("no such breakpoint")?;
            if let Some(x) = s.bps.remove(i).xid {
                s.removed.push(x);
            }
            Ok(())
        }
        Some("add") => {
            let (real, _) = confine(v["file"].as_str().unwrap_or(""), &site_roots())?;
            let line = v["line"]
                .as_u64()
                .filter(|l| (1..=1_000_000).contains(l))
                .ok_or("bad line number")? as u32;
            let cond = match v["cond"].as_str().map(str::trim).filter(|c| !c.is_empty()) {
                Some(c) => Some(dbgp::condition_expr(c)?),
                None => None,
            };
            let file = real.to_string_lossy().into_owned();
            let mut s = st().lock().unwrap();
            if let Some(i) = s.bps.iter().position(|b| b.file == file && b.line == line) {
                let old = s.bps.remove(i);
                if let Some(x) = old.xid {
                    s.removed.push(x);
                }
            } else if s.bps.len() >= MAX_BPS {
                return Err(format!("at most {MAX_BPS} breakpoints"));
            }
            s.next_bp += 1;
            let id = s.next_bp;
            s.bps.push(Bp {
                id,
                file,
                line,
                cond,
                xid: None,
                err: None,
            });
            Ok(())
        }
        _ => Err("unknown breakpoint operation".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_round_trip_and_stay_one_token() {
        for p in [
            "/srv/app/index.php",
            "/Users/me/My Site/a b#c.php",
            "/x/%41/é.php",
        ] {
            let u = uri_of_path(p);
            assert!(!u.contains(' ') && !u.contains('#'), "{u}");
            assert_eq!(path_of_uri(&u), p);
        }
        assert_eq!(path_of_uri("dbgp://x"), "dbgp://x");
    }

    #[test]
    fn confine_keeps_reads_inside_a_site() {
        let d = std::env::temp_dir().join(format!("pdbg{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (site, other) = (d.join("site"), d.join("other"));
        std::fs::create_dir_all(site.join("src")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(site.join("src/a.php"), "<?php\n").unwrap();
        std::fs::write(site.join(".env"), "SECRET=1").unwrap();
        std::fs::write(site.join("notes.txt"), "x").unwrap();
        std::fs::write(other.join("secret.php"), "<?php").unwrap();
        std::os::unix::fs::symlink(&other, site.join("link")).unwrap();
        let roots = vec![("s".to_string(), site.canonicalize().unwrap())];
        let ok = |p: &Path| confine(&p.to_string_lossy(), &roots);
        assert_eq!(ok(&site.join("src/a.php")).unwrap().1, "s");
        assert!(ok(&site.join(".env")).is_err(), "dotfiles");
        assert!(
            ok(&site.join("src/../../other/secret.php")).is_err(),
            "dotdot escape"
        );
        assert!(ok(&site.join("link/secret.php")).is_err(), "symlink escape");
        assert!(ok(&other.join("secret.php")).is_err());
        assert!(confine("relative.php", &roots).is_err());
        assert!(confine("/etc/passwd", &roots).is_err());
        assert!(confine("/a\0b", &roots).is_err());
        assert!(read_source(&site.join("src/a.php")).is_ok());
        assert!(
            read_source(&site.join("notes.txt")).is_err(),
            "extension allow-list"
        );
        std::fs::write(site.join("big.php"), vec![b'x'; MAX_SOURCE + 10]).unwrap();
        let (text, truncated) = read_source(&site.join("big.php")).unwrap();
        assert!(truncated && text.len() == MAX_SOURCE);
        let _ = std::fs::remove_dir_all(&d);
    }
}
