//! `paddock loadtest` — a small, capped load generator for a LOCAL site.
//!
//! Requests go to this daemon's own proxy (plain http, or TLS to its https
//! listener when the proxy redirects the site there), with the site's real
//! `Host`, so routing, TLS and the PHP/app backend are exercised as a browser
//! would. Hard caps: [`MAX_SECS`], [`MAX_CONC`], registry sites only, one run at
//! a time. Results live in memory: a ring of [`KEEP`] summaries.
//!
//! Latency is kept in a fixed log-spaced histogram (5% bucket width), so a run
//! costs a few hundred KB however many requests it makes.

use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use paddock_core::ipc::Response as Ipc;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::time::timeout;

pub const MAX_SECS: u64 = 60;
pub const MAX_CONC: u64 = 64;
/// A real site is somebody's server: shorter, narrower, and rate-capped.
pub const REMOTE_MAX_SECS: u64 = 30;
pub const REMOTE_MAX_CONC: u64 = 16;
pub const REMOTE_MAX_RPS: u64 = 100;
pub const REMOTE_DEFAULT_RPS: u64 = 20;
const KEEP: usize = 8;
const PATH_MAX: usize = 2000;
const REQ_TIMEOUT: Duration = Duration::from_secs(10);

// ---- aggregation (pure) -------------------------------------------------------------

const RATIO: f64 = 1.05;
/// 1.05^400 is ~3e8 us (five minutes), well past the 10 s request timeout.
const NB: usize = 400;

struct Hist {
    b: Vec<u32>,
    n: u64,
    max_us: u64,
}

impl Hist {
    fn new() -> Self {
        Hist {
            b: vec![0; NB],
            n: 0,
            max_us: 0,
        }
    }

    fn add(&mut self, us: u64) {
        let i = ((us.max(1) as f64).ln() / RATIO.ln()).ceil() as usize;
        self.b[i.min(NB - 1)] += 1;
        self.n += 1;
        self.max_us = self.max_us.max(us);
    }

    /// The `p`th percentile in ms (within one bucket, <= 5% high, never above the max).
    fn pct(&self, p: f64) -> f64 {
        if self.n == 0 {
            return 0.0;
        }
        let rank = ((p / 100.0 * self.n as f64).ceil() as u64).clamp(1, self.n);
        let mut seen = 0u64;
        for (i, c) in self.b.iter().enumerate() {
            seen += *c as u64;
            if seen >= rank {
                let us = (RATIO.powi(i as i32) as u64).min(self.max_us);
                return us as f64 / 1000.0;
            }
        }
        self.max_us as f64 / 1000.0
    }
}

struct Run {
    id: u64,
    site: String,
    host: String,
    path: String,
    duration: u64,
    concurrency: u64,
    started_ms: u64,
    tls: bool,
    t0: Instant,
    /// Set when the run ends; until then the live elapsed time is used.
    elapsed_ms: Option<u64>,
    /// Every attempt: replies and transport failures.
    total: u64,
    transport: u64,
    status: BTreeMap<u16, u64>,
    hist: Hist,
    /// Per elapsed second: latency histogram and attempts that failed in transport.
    secs: Vec<(Hist, u32)>,
}

impl Run {
    fn new(
        id: u64,
        site: &str,
        host: &str,
        path: &str,
        duration: u64,
        concurrency: u64,
        tls: bool,
    ) -> Self {
        Run {
            id,
            site: site.into(),
            host: host.into(),
            path: path.into(),
            duration,
            concurrency,
            started_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64),
            tls,
            t0: Instant::now(),
            elapsed_ms: None,
            total: 0,
            transport: 0,
            status: BTreeMap::new(),
            hist: Hist::new(),
            secs: Vec::new(),
        }
    }

    /// One finished attempt, `at_ms` after the start. `status` 0 = transport failure
    /// (refused, reset, timed out): counted, but kept out of the latency figures.
    fn record(&mut self, at_ms: u64, us: u64, status: u16) {
        let s = (at_ms / 1000).min(MAX_SECS) as usize;
        while self.secs.len() <= s {
            self.secs.push((Hist::new(), 0));
        }
        self.total += 1;
        if status == 0 {
            self.transport += 1;
            self.secs[s].1 += 1;
        } else {
            *self.status.entry(status).or_default() += 1;
            self.hist.add(us);
            self.secs[s].0.add(us);
        }
    }

    fn errors(&self) -> u64 {
        self.transport + self.status.range(500..).map(|(_, n)| n).sum::<u64>()
    }

    fn summary(&self) -> Value {
        let el = self
            .elapsed_ms
            .unwrap_or_else(|| self.t0.elapsed().as_millis() as u64)
            .max(1);
        let series: Vec<Value> = self
            .secs
            .iter()
            .enumerate()
            .map(|(i, (h, tr))| {
                json!({"s": i, "rps": h.n + *tr as u64, "p50": h.pct(50.0), "p95": h.pct(95.0), "errors": tr})
            })
            .collect();
        json!({
            "id": self.id, "site": self.site, "host": self.host, "path": self.path,
            "duration": self.duration, "concurrency": self.concurrency, "started_ms": self.started_ms,
            "tls": self.tls, "elapsed_ms": el, "done": self.elapsed_ms.is_some(),
            "requests": self.total, "rps": self.total as f64 * 1000.0 / el as f64,
            "errors": self.errors(), "transport_errors": self.transport,
            "p50": self.hist.pct(50.0), "p95": self.hist.pct(95.0), "p99": self.hist.pct(99.0),
            "max": self.hist.max_us as f64 / 1000.0,
            "status": self.status.iter().map(|(k, v)| (k.to_string(), json!(v))).collect::<serde_json::Map<_, _>>(),
            "series": series,
        })
    }
}

/// Check the user's knobs against the hard caps; returns the normalised path.
/// Rejects rather than clamps, so a typo can't silently run something else.
pub(crate) fn validate(path: &str, secs: u64, conc: u64) -> Result<String, String> {
    if !(1..=MAX_SECS).contains(&secs) {
        return Err(format!("duration must be 1-{MAX_SECS} seconds"));
    }
    if !(1..=MAX_CONC).contains(&conc) {
        return Err(format!("concurrency must be 1-{MAX_CONC}"));
    }
    let p = if path.is_empty() { "/" } else { path };
    let p = if p.starts_with('/') {
        p.to_string()
    } else {
        format!("/{p}")
    };
    if p.len() > PATH_MAX || p.starts_with("//") || p.bytes().any(|b| b <= b' ' || b == 0x7f) {
        return Err("path must be a plain absolute path like /api/health?x=1".into());
    }
    Ok(p)
}

// ---- client ---------------------------------------------------------------------------

pub(crate) type Sender = hyper::client::conn::http1::SendRequest<Empty<Bytes>>;

pub(crate) struct Target {
    pub(crate) addr: SocketAddr,
    pub(crate) host: String,
    pub(crate) path: String,
    pub(crate) tls: Option<(
        tokio_rustls::TlsConnector,
        rustls::pki_types::ServerName<'static>,
    )>,
    /// Minimum time between one worker's requests (the rate cap), if any.
    pub(crate) gap: Option<Duration>,
}

async fn handshake<IO>(io: IO) -> anyhow::Result<Sender>
where
    IO: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let (tx, conn) = hyper::client::conn::http1::handshake(io).await?;
    tokio::spawn(conn);
    Ok(tx)
}

pub(crate) async fn connect(t: &Target) -> anyhow::Result<Sender> {
    let tcp = TcpStream::connect(t.addr).await?;
    tcp.set_nodelay(true)?;
    match &t.tls {
        None => handshake(TokioIo::new(tcp)).await,
        Some((c, name)) => handshake(TokioIo::new(c.connect(name.clone(), tcp).await?)).await,
    }
}

/// One request, body drained. Returns the status and any `Location`.
async fn one(tx: &mut Sender, t: &Target) -> anyhow::Result<(u16, Option<String>)> {
    let req = Request::builder()
        .uri(&t.path)
        .header("host", &t.host)
        .header("user-agent", "paddock-loadtest")
        .body(Empty::<Bytes>::new())?;
    tx.ready().await?;
    let resp = tx.send_request(req).await?;
    let status = resp.status().as_u16();
    let loc = resp
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let mut body = resp.into_body();
    while let Some(f) = body.frame().await {
        f?;
    }
    Ok((status, loc))
}

async fn worker(t: Arc<Target>, run: Arc<Mutex<Run>>, t0: Instant, deadline: Instant) {
    let mut tx: Option<Sender> = None;
    while Instant::now() < deadline {
        if tx.as_ref().map_or(true, |s| s.is_closed()) {
            match timeout(Duration::from_secs(5), connect(&t)).await {
                Ok(Ok(s)) => tx = Some(s),
                _ => {
                    run.lock()
                        .unwrap()
                        .record(t0.elapsed().as_millis() as u64, 0, 0);
                    // A failed connect still counts against the rate cap.
                    tokio::time::sleep(t.gap.unwrap_or_default().max(Duration::from_millis(50)))
                        .await;
                    continue;
                }
            }
        }
        let start = Instant::now();
        let status = match timeout(REQ_TIMEOUT, one(tx.as_mut().unwrap(), &t)).await {
            Ok(Ok((s, _))) => s,
            _ => {
                tx = None;
                0
            }
        };
        let us = start.elapsed().as_micros() as u64;
        // ponytail: one mutex shared by <=64 workers; per-worker histograms merged
        // on read if lock contention ever shows up in the numbers.
        run.lock()
            .unwrap()
            .record(t0.elapsed().as_millis() as u64, us, status);
        if let Some(gap) = t.gap {
            tokio::time::sleep(gap.saturating_sub(start.elapsed())).await;
        }
    }
}

/// A rustls client that trusts only the daemon's local CA.
pub(crate) fn tls_connector() -> anyhow::Result<tokio_rustls::TlsConnector> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let pem = std::fs::read(paddock_core::paths::certs_dir(None)?.join("ca.pem"))?;
    let mut roots = rustls::RootCertStore::empty();
    for c in rustls_pemfile::certs(&mut pem.as_slice()) {
        roots.add(c?)?;
    }
    let cfg = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(tokio_rustls::TlsConnector::from(Arc::new(cfg)))
}

// ---- state + start ----------------------------------------------------------------------

static BUSY: AtomicBool = AtomicBool::new(false);
static NEXT: AtomicU64 = AtomicU64::new(1);
static CUR: Mutex<Option<Arc<Mutex<Run>>>> = Mutex::new(None);
static DONE: OnceLock<Mutex<VecDeque<Value>>> = OnceLock::new();

fn done() -> &'static Mutex<VecDeque<Value>> {
    DONE.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn snapshot() -> Value {
    let running = CUR
        .lock()
        .unwrap()
        .as_ref()
        .map(|r| r.lock().unwrap().summary());
    json!({"running": running, "runs": done().lock().unwrap().iter().collect::<Vec<_>>(),
        "max_secs": MAX_SECS, "max_conc": MAX_CONC, "keep": KEEP})
}

/// Begin a run in the background; returns its id. Errors are user-facing text.
pub async fn start(site: &str, path: &str, secs: u64, conc: u64) -> Result<u64, String> {
    let path = validate(path, secs, conc)?;
    let host = {
        let p = paddock_core::paths::local_config(None).map_err(|e| e.to_string())?;
        let cfg = paddock_core::config::LocalConfig::load(&p).map_err(|e| e.to_string())?;
        paddock_core::sites::resolve(&cfg)
            .into_iter()
            .find(|s| s.name == site)
            .map(|s| s.host())
            .ok_or_else(|| format!("no site named `{site}` (see `paddock sites`)"))?
    };
    if BUSY
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("a load test is already running".into());
    }
    let prepared = prepare(&host, &path).await;
    let (target, tls) = match prepared {
        Ok(v) => v,
        Err(e) => {
            BUSY.store(false, Ordering::SeqCst);
            return Err(e);
        }
    };
    let run = Run::new(
        NEXT.fetch_add(1, Ordering::SeqCst),
        site,
        &host,
        &path,
        secs,
        conc,
        tls,
    );
    Ok(launch(run, target, secs, conc))
}

/// Run `conc` workers against `target` for `secs`, in the background; the caller holds `BUSY`.
fn launch(run: Run, target: Target, secs: u64, conc: u64) -> u64 {
    let id = run.id;
    let run = Arc::new(Mutex::new(run));
    *CUR.lock().unwrap() = Some(run.clone());
    let target = Arc::new(target);
    tokio::spawn(async move {
        let t0 = Instant::now();
        let deadline = t0 + Duration::from_secs(secs);
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..conc {
            set.spawn(worker(target.clone(), run.clone(), t0, deadline));
        }
        while set.join_next().await.is_some() {}
        let summary = {
            let mut r = run.lock().unwrap();
            r.elapsed_ms = Some(t0.elapsed().as_millis() as u64);
            r.summary()
        };
        let mut d = done().lock().unwrap();
        d.push_front(summary);
        d.truncate(KEEP);
        drop(d);
        *CUR.lock().unwrap() = None;
        BUSY.store(false, Ordering::SeqCst);
    });
    id
}

/// What the CLI prints (and the page shows) before a run against a real site.
pub fn remote_warning(origin: &str) -> String {
    format!(
        "WARNING: this sends real traffic to {origin}. Only load-test sites you own or have permission to test; \
         a busy or small server can slow down or fall over. Capped at {REMOTE_MAX_SECS}s, {REMOTE_MAX_CONC} connections, {REMOTE_MAX_RPS} requests/s."
    )
}

/// Start a run against an http(s) URL. A `.test` URL is routed to the matching local site;
/// anything else needs `confirm` (`--i-own-this`), and gets the remote caps and a rate limit.
pub async fn start_url(
    url: &str,
    secs: u64,
    conc: u64,
    confirm: bool,
    rps: Option<u64>,
) -> Result<(u64, Option<String>), String> {
    let t = paddock_core::target::Target::parse(url)?;
    if t.is_local() {
        let site = t.host.strip_suffix(".test").unwrap_or(&t.host).to_string();
        let id = start(&site, &t.path, secs, conc).await?;
        return Ok((id, None));
    }
    if !confirm {
        return Err(format!(
            "refusing to load-test {}: it is not a local site. If you own it, add --i-own-this (the page: tick the confirmation). {}",
            t.origin(),
            remote_warning(&t.origin())
        ));
    }
    if !(1..=REMOTE_MAX_SECS).contains(&secs) {
        return Err(format!(
            "duration against a real site must be 1-{REMOTE_MAX_SECS} seconds"
        ));
    }
    if !(1..=REMOTE_MAX_CONC).contains(&conc) {
        return Err(format!(
            "concurrency against a real site must be 1-{REMOTE_MAX_CONC}"
        ));
    }
    let rps = rps.unwrap_or(REMOTE_DEFAULT_RPS);
    if !(1..=REMOTE_MAX_RPS).contains(&rps) {
        return Err(format!(
            "rate cap must be 1-{REMOTE_MAX_RPS} requests per second"
        ));
    }
    let path = validate(&t.path, secs, conc)?;
    if BUSY
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("a load test is already running".into());
    }
    let target = match remote_target(&t, &path, conc, rps).await {
        Ok(v) => v,
        Err(e) => {
            BUSY.store(false, Ordering::SeqCst);
            return Err(e);
        }
    };
    // The query string may carry tokens: the run record shows the path only.
    let shown = path.split('?').next().unwrap_or("/").to_string();
    let run = Run::new(
        NEXT.fetch_add(1, Ordering::SeqCst),
        "remote",
        &t.host,
        &shown,
        secs,
        conc,
        t.https,
    );
    tracing::info!(target = %t.origin(), secs, conc, rps, "remote load test started");
    Ok((
        launch(run, target, secs, conc),
        Some(remote_warning(&t.origin())),
    ))
}

pub(crate) async fn remote_target(
    t: &paddock_core::target::Target,
    path: &str,
    conc: u64,
    rps: u64,
) -> Result<Target, String> {
    // Resolve once, require a public address, and connect to exactly that address.
    let addr = timeout(
        Duration::from_secs(5),
        crate::apiclient::checked_addr(&t.host, t.port, false),
    )
    .await
    .map_err(|_| format!("DNS lookup for {} timed out", t.host))?
    .map_err(|e| e.to_string())?;
    let tls = if t.https {
        let name =
            rustls::pki_types::ServerName::try_from(t.host.clone()).map_err(|e| e.to_string())?;
        Some((public_tls_connector(), name))
    } else {
        None
    };
    let host = if t.port == if t.https { 443 } else { 80 } {
        t.host.clone()
    } else {
        format!("{}:{}", t.host, t.port)
    };
    // Each worker waits `conc / rps` between requests, so the total stays at or under `rps`.
    let gap = Some(Duration::from_secs_f64(conc as f64 / rps as f64));
    Ok(Target {
        addr,
        host,
        path: path.to_string(),
        tls,
        gap,
    })
}

/// A rustls client that trusts the public web PKI (for real staging and production sites).
pub(crate) fn public_tls_connector() -> tokio_rustls::TlsConnector {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let cfg = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    tokio_rustls::TlsConnector::from(Arc::new(cfg))
}

/// Probe the site once over plain http; if the proxy bounces it to https, run over TLS.
pub(crate) async fn prepare(host: &str, path: &str) -> Result<(Target, bool), String> {
    let mut t = Target {
        addr: SocketAddr::from(([127, 0, 0, 1], crate::webhooks::http_port())),
        host: host.into(),
        path: path.into(),
        tls: None,
        gap: None,
    };
    let probe = async {
        let mut tx = connect(&t).await?;
        one(&mut tx, &t).await
    };
    let (status, loc) = match timeout(REQ_TIMEOUT, probe).await {
        Ok(Ok(r)) => r,
        _ => return Err("the proxy did not answer; is the daemon serving this site?".into()),
    };
    if status == 307 && loc.as_deref().is_some_and(|l| l.starts_with("https://")) {
        let port = crate::tls::https_port();
        if port == 0 {
            return Err(
                "the site wants https but the daemon's https listener is not running".into(),
            );
        }
        let connector =
            tls_connector().map_err(|e| format!("could not trust the local CA: {e}"))?;
        let name =
            rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|e| e.to_string())?;
        t.addr = SocketAddr::from(([127, 0, 0, 1], port));
        t.tls = Some((connector, name));
        return Ok((t, true));
    }
    Ok((t, false))
}

// ---- IPC (the CLI) ----------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub async fn dispatch(
    action: &str,
    site: Option<String>,
    path: Option<String>,
    secs: Option<u64>,
    conc: Option<u64>,
    url: Option<String>,
    confirm: bool,
    rps: Option<u64>,
) -> Ipc {
    match action {
        "status" => Ipc::Message {
            text: snapshot().to_string(),
        },
        "start" if url.is_some() => match start_url(
            url.as_deref().unwrap_or(""),
            secs.unwrap_or(10),
            conc.unwrap_or(8),
            confirm,
            rps,
        )
        .await
        {
            Ok((id, warning)) => Ipc::Message {
                text: json!({"id": id, "warning": warning}).to_string(),
            },
            Err(message) => Ipc::Error { message },
        },
        "start" => {
            let Some(site) = site else {
                return Ipc::Error {
                    message: "missing site".into(),
                };
            };
            match start(
                &site.to_lowercase(),
                path.as_deref().unwrap_or("/"),
                secs.unwrap_or(10),
                conc.unwrap_or(8),
            )
            .await
            {
                Ok(id) => Ipc::Message {
                    text: json!({"id": id}).to_string(),
                },
                Err(message) => Ipc::Error { message },
            }
        }
        other => Ipc::Error {
            message: format!("unknown loadtest action `{other}`"),
        },
    }
}

// ---- viewer (the dumps listener) --------------------------------------------------------

pub const PAGE: &str = include_str!("loadtest.html");

pub fn handles(path: &str) -> bool {
    matches!(path, "/loadtest" | "/loadtest.json" | "/loadtest/start")
}

pub async fn handle(req: Request<hyper::body::Incoming>) -> Response<crate::dumps::DumpsBody> {
    use hyper::{Method, StatusCode};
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
        (Method::GET, "/loadtest") => {
            crate::tinker::reply(StatusCode::OK, "text/html; charset=utf-8", PAGE)
        }
        (Method::GET, "/loadtest.json") => {
            let mut v = snapshot();
            v["sites"] = json!(crate::tinker::site_names());
            json_reply(v)
        }
        (Method::POST, "/loadtest/start") => {
            if !token {
                return plain(StatusCode::FORBIDDEN, "forbidden");
            }
            let Ok(raw) = http_body_util::Limited::new(req.into_body(), 4096)
                .collect()
                .await
                .map(|c| c.to_bytes())
            else {
                return plain(StatusCode::BAD_REQUEST, "bad body");
            };
            let v: Value = serde_json::from_slice(&raw).unwrap_or_default();
            let site = v["site"].as_str().unwrap_or("").to_lowercase();
            // Missing numbers become 0, which validate() refuses.
            let n = |k: &str| v[k].as_u64().unwrap_or(0);
            if let Some(url) = v["url"].as_str().filter(|u| !u.trim().is_empty()) {
                let rps = v["rps"].as_u64();
                return json_reply(
                    match start_url(
                        url,
                        n("duration"),
                        n("concurrency"),
                        v["confirm"].as_bool() == Some(true),
                        rps,
                    )
                    .await
                    {
                        Ok((id, warning)) => json!({"ok": true, "id": id, "warning": warning}),
                        Err(e) => json!({"ok": false, "error": e}),
                    },
                );
            }
            json_reply(
                match start(
                    &site,
                    v["path"].as_str().unwrap_or("/"),
                    n("duration"),
                    n("concurrency"),
                )
                .await
                {
                    Ok(id) => json!({"ok": true, "id": id}),
                    Err(e) => json!({"ok": false, "error": e}),
                },
            )
        }
        _ => plain(StatusCode::NOT_FOUND, "not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_are_within_a_bucket_and_never_above_the_max() {
        let mut h = Hist::new();
        for ms in 1..=1000u64 {
            h.add(ms * 1000);
        }
        for (p, want) in [(50.0, 500.0), (95.0, 950.0), (99.0, 990.0), (100.0, 1000.0)] {
            let got = h.pct(p);
            assert!(got >= want && got <= want * 1.06, "p{p}: {got} vs {want}");
        }
        assert_eq!(Hist::new().pct(99.0), 0.0);
        let mut one = Hist::new();
        one.add(1234);
        assert_eq!(one.pct(50.0), 1.234);
    }

    #[test]
    fn aggregation_splits_status_transport_and_seconds() {
        let mut r = Run::new(1, "s", "s.test", "/", 10, 2, false);
        r.record(100, 10_000, 200);
        r.record(900, 20_000, 200);
        r.record(1500, 30_000, 503);
        r.record(1600, 5_000_000, 0); // transport failure: no latency
        r.finish(2000);
        let s = r.summary();
        assert_eq!(
            (
                s["requests"].as_u64(),
                s["errors"].as_u64(),
                s["transport_errors"].as_u64()
            ),
            (Some(4), Some(2), Some(1))
        );
        assert_eq!(s["status"]["200"], 2);
        assert_eq!(s["status"]["503"], 1);
        assert_eq!(s["rps"].as_f64(), Some(2.0));
        assert!(
            s["max"].as_f64().unwrap() < 31.0,
            "timeouts must not skew latency"
        );
        let series = s["series"].as_array().unwrap();
        assert_eq!(series.len(), 2);
        assert_eq!(
            (
                series[0]["rps"].as_u64(),
                series[1]["rps"].as_u64(),
                series[1]["errors"].as_u64()
            ),
            (Some(2), Some(2), Some(1))
        );
    }

    #[tokio::test]
    async fn a_real_site_needs_the_confirmation_and_the_remote_caps() {
        let refuse = |r: Result<(u64, Option<String>), String>| r.unwrap_err();
        let e = refuse(start_url("https://staging.example.com/", 10, 4, false, None).await);
        assert!(e.contains("--i-own-this") && e.contains("WARNING"), "{e}");
        assert!(
            refuse(start_url("https://u:p@staging.example.com/", 10, 4, true, None).await)
                .contains("user:password")
        );
        assert!(refuse(start_url("ftp://x.com/", 10, 4, true, None).await).contains("http"));
        assert!(refuse(
            start_url(
                "https://staging.example.com/",
                REMOTE_MAX_SECS + 1,
                4,
                true,
                None
            )
            .await
        )
        .contains("duration"));
        assert!(refuse(
            start_url(
                "https://staging.example.com/",
                10,
                REMOTE_MAX_CONC + 1,
                true,
                None
            )
            .await
        )
        .contains("concurrency"));
        assert!(refuse(
            start_url(
                "https://staging.example.com/",
                10,
                4,
                true,
                Some(REMOTE_MAX_RPS + 1)
            )
            .await
        )
        .contains("rate cap"));
        assert!(
            !BUSY.load(Ordering::SeqCst),
            "a refusal must not leave the run slot taken"
        );
    }

    #[test]
    fn caps_and_paths_are_enforced() {
        assert_eq!(validate("", 10, 8).unwrap(), "/");
        assert_eq!(validate("api/x?a=1", 60, 64).unwrap(), "/api/x?a=1");
        assert!(validate("/", 61, 8).is_err());
        assert!(validate("/", 0, 8).is_err());
        assert!(validate("/", 10, 65).is_err());
        assert!(validate("/", 10, 0).is_err());
        for bad in [
            "//evil.test/x",
            "/a b",
            "/a\r\nHost: x",
            &format!("/{}", "a".repeat(PATH_MAX)),
        ] {
            assert!(validate(bad, 10, 8).is_err(), "{bad:?}");
        }
    }
}

#[cfg(test)]
impl Run {
    fn finish(&mut self, ms: u64) {
        self.elapsed_ms = Some(ms);
    }
}
