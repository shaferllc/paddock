//! `/api/v1`, the management API, on the dumps listener (loopback only).
//!
//! The operations, their validation and the confirm rule live in
//! [`paddock_core::api`]; this file is the gate (Host, Origin, bearer token,
//! rate and size limits, audit) and the executor. Unlike the debug feeds, every
//! route here, reads included, needs the token.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use http_body_util::{BodyExt, Limited};
use hyper::body::Body;
use hyper::header::HeaderValue;
use hyper::{Method, Request, Response, StatusCode};
use paddock_core::api::{self, Action, ApiError, Call};
use paddock_core::ipc;
use serde_json::{json, Value};

use crate::dumps::DumpsBody;
use crate::server::DaemonState;

pub const PAGE: &str = include_str!("dashboard.html");

const MAX_BODY: usize = 32 * 1024;
const MAX_OUTPUT: usize = 64 * 1024;
const PER_MINUTE: u32 = 600;
const WRITES_PER_MINUTE: u32 = 60;
const BAD_TOKENS_PER_MINUTE: u32 = 20;
const MAX_RUNNING_JOBS: usize = 4;
const KEEP_JOBS: usize = 50;
const READ_TIMEOUT: Duration = Duration::from_secs(90);
const JOB_TIMEOUT: Duration = Duration::from_secs(30 * 60);

static STATE: std::sync::OnceLock<DaemonState> = std::sync::OnceLock::new();

/// Called once the daemon's state exists (the listener starts before it).
pub fn init(state: DaemonState) {
    let _ = STATE.set(state);
    if let Err(e) = api::ensure_token(None) {
        tracing::warn!("couldn't create the API token: {e:#}");
    }
}

pub fn handles(path: &str) -> bool {
    path == api::PREFIX || path.starts_with("/api/v1/")
}

// ------------------------------------------------------------------ gate

#[derive(Default)]
struct Limits {
    since: Option<Instant>,
    all: u32,
    writes: u32,
    bad: u32,
}

impl Limits {
    fn roll(&mut self, now: Instant) {
        if self
            .since
            .is_none_or(|s| now.duration_since(s) >= Duration::from_secs(60))
        {
            *self = Limits {
                since: Some(now),
                ..Default::default()
            };
        }
    }
    /// Authenticated traffic. Failed logins are counted apart, so a stranger
    /// hammering the port can't lock the owner out.
    fn allow(&mut self, now: Instant, write: bool) -> bool {
        self.roll(now);
        self.all += 1;
        self.writes += u32::from(write);
        self.all <= PER_MINUTE && (!write || self.writes <= WRITES_PER_MINUTE)
    }
    fn bad_token(&mut self, now: Instant) -> bool {
        self.roll(now);
        self.bad += 1;
        self.bad <= BAD_TOKENS_PER_MINUTE
    }
}

static LIMITS: Mutex<Limits> = Mutex::new(Limits {
    since: None,
    all: 0,
    writes: 0,
    bad: 0,
});

fn limits() -> std::sync::MutexGuard<'static, Limits> {
    LIMITS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Everything decided before the body is read.
fn gate<B>(
    req: &Request<B>,
    port: u16,
    token: Option<&str>,
    limits: &mut Limits,
) -> Result<(), ApiError> {
    let h = |n: &str| {
        req.headers()
            .get(n)
            .map(|v| v.to_str().unwrap_or("invalid"))
    };
    // Exact loopback Host (DNS rebinding) and, if present, our own Origin.
    if !crate::tinker::same_origin(h("host"), h("origin"), port) {
        return Err(ApiError::new(403, "refused Host or Origin"));
    }
    if h("sec-fetch-site").is_some_and(|v| v != "same-origin" && v != "none") {
        return Err(ApiError::new(403, "cross-site request refused"));
    }
    if req.method() == Method::OPTIONS {
        return Err(ApiError::new(403, "CORS is not supported"));
    }
    let given = h("authorization").and_then(|v| v.strip_prefix("Bearer "));
    if !matches!((given, token), (Some(g), Some(t)) if api::token_matches(g, t)) {
        return Err(if limits.bad_token(Instant::now()) {
            ApiError::new(
                401,
                "missing or wrong token (`paddock api token` prints it)",
            )
        } else {
            ApiError::new(429, "too many failed attempts")
        });
    }
    Ok(())
}

// ----------------------------------------------------------------- audit

/// One line per change, reveal or refusal. Names the operation and URL path
/// only: no query, body, header or output ever goes in.
fn audit(method: &str, path: &str, op: &str, status: u16, reveal: bool) {
    #[cfg(not(test))]
    {
        use std::io::Write;
        let Ok(dir) = paddock_core::paths::logs_dir(None) else {
            return;
        };
        let _ = std::fs::create_dir_all(&dir);
        let mut o = std::fs::OpenOptions::new();
        o.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600).custom_flags(nix::libc::O_NOFOLLOW);
        }
        if let Ok(mut f) = o.open(dir.join("api-audit.log")) {
            let _ = writeln!(f, "{}", audit_line(method, path, op, status, reveal));
        }
    }
    #[cfg(test)]
    let _ = (method, path, op, status, reveal);
}

fn audit_line(method: &str, path: &str, op: &str, status: u16, reveal: bool) -> Value {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let path: String = path.chars().take(200).collect();
    json!({ "at": at, "method": method, "path": path, "op": op, "status": status, "reveal": reveal })
}

// ------------------------------------------------------------------ jobs

#[derive(Clone, serde::Serialize)]
struct Job {
    id: String,
    op: &'static str,
    state: &'static str,
    started_at: u64,
    finished_at: Option<u64>,
    result: Option<Value>,
    error: Option<String>,
}

static JOBS: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());
static NEXT_JOB: AtomicU64 = AtomicU64::new(1);

fn jobs() -> std::sync::MutexGuard<'static, VecDeque<Job>> {
    JOBS.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn start_job(
    op: &'static str,
    work: impl std::future::Future<Output = Result<Value, ApiError>> + Send + 'static,
) -> Result<Value, ApiError> {
    let id = format!("j{}", NEXT_JOB.fetch_add(1, Ordering::Relaxed));
    let job = Job {
        id: id.clone(),
        op,
        state: "running",
        started_at: now_secs(),
        finished_at: None,
        result: None,
        error: None,
    };
    {
        let mut all = jobs();
        if all.iter().filter(|j| j.state == "running").count() >= MAX_RUNNING_JOBS {
            return Err(ApiError::new(429, "too many jobs are running"));
        }
        while all.len() >= KEEP_JOBS {
            let done = all.iter().position(|j| j.state != "running").unwrap_or(0);
            all.remove(done);
        }
        all.push_back(job);
    }
    let jid = id.clone();
    tokio::spawn(async move {
        // A separate task, so a panic still ends the job.
        let out = tokio::spawn(work)
            .await
            .unwrap_or_else(|_| Err(ApiError::new(500, "the operation crashed")));
        if let Some(j) = jobs().iter_mut().find(|j| j.id == jid) {
            j.finished_at = Some(now_secs());
            match out {
                Ok(v) => (j.state, j.result) = ("succeeded", Some(v)),
                Err(e) => (j.state, j.error) = ("failed", Some(e.message)),
            }
        }
    });
    Ok(json!({ "job": id, "status_url": format!("{}/jobs/{id}", api::PREFIX) }))
}

// --------------------------------------------------------------- execute

fn tail(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    let mut cut = s.len().saturating_sub(MAX_OUTPUT);
    while !s.is_char_boundary(cut) {
        cut += 1;
    }
    s[cut..].to_string()
}

/// Mask secrets in every string (logs, mail, command output).
fn mask_strings(v: &mut Value) {
    match v {
        Value::String(s) => *s = crate::exceptions::mask(s),
        Value::Array(a) => a.iter_mut().for_each(mask_strings),
        Value::Object(m) => m.values_mut().for_each(mask_strings),
        _ => {}
    }
}

static CLI_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(MAX_RUNNING_JOBS);

/// Run the `paddock` binary that ships next to this daemon. No shell, no stdin.
async fn paddock(argv: &[String], wait: Duration) -> Result<std::process::Output, ApiError> {
    let fail = |m: String| ApiError::new(422, m);
    let exe = std::env::current_exe()
        .map_err(|e| fail(e.to_string()))?
        .with_file_name(if cfg!(windows) {
            "paddock.exe"
        } else {
            "paddock"
        });
    // Jobs are capped by `start_job`; this caps the reads, so a long install
    // never makes `doctor` wait behind it.
    let _slot = match wait == READ_TIMEOUT {
        true => CLI_SLOTS.acquire().await.ok(),
        false => None,
    };
    let child = tokio::process::Command::new(&exe)
        .args(argv)
        .stdin(std::process::Stdio::null())
        // launchd's PATH has no Homebrew.
        .env("PATH", crate::devserver::path_with_toolchains())
        .kill_on_drop(true)
        .output();
    tokio::time::timeout(wait, child)
        .await
        .map_err(|_| ApiError::new(504, "timed out"))?
        .map_err(|e| fail(format!("could not run paddock: {e}")))
}

async fn cli(argv: Vec<String>, want_json: bool, wait: Duration) -> Result<Value, ApiError> {
    let fail = |m: String| ApiError::new(422, m);
    let out = paddock(&argv, wait).await?;
    // `doctor` and `health` exit non-zero when they find problems; the report is the answer.
    if want_json {
        if let Ok(v) = serde_json::from_slice(&out.stdout) {
            return Ok(v);
        }
    }
    let mut text = tail(&out.stdout);
    if !out.status.success() {
        text.push_str(&tail(&out.stderr));
        return Err(fail(crate::exceptions::mask(text.trim())));
    }
    Ok(json!({ "output": text.trim_end() }))
}

/// The answer in a `paddock repo --json` event stream. A run that stopped for
/// approval is a result, not an error: it carries what to show the person.
fn repo_result(stdout: &[u8], stderr: &[u8]) -> Result<Value, ApiError> {
    let mut log = String::new();
    let mut failed = None;
    for line in String::from_utf8_lossy(stdout).lines() {
        let Ok(mut e) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match e["event"].as_str() {
            Some("plan") if e["dry_run"] == true => return Ok(e),
            None if e.get("actions").is_some() => return Ok(e),
            Some("confirm") => {
                e["needs_approval"] = true.into();
                // CLI argv, of no use to an API caller.
                if let Some(m) = e.as_object_mut() {
                    m.remove("rerun");
                }
                return Ok(e);
            }
            Some("output" | "stderr") => {
                log.push_str(e["line"].as_str().unwrap_or(""));
                log.push('\n');
            }
            Some("fail") => failed = e["message"].as_str().map(str::to_string),
            Some("finished") => {
                return Ok(json!({
                    "message": e["message"], "notes": e["notes"],
                    "output": crate::exceptions::mask(&tail(log.as_bytes())),
                }))
            }
            _ => {}
        }
    }
    let why = failed.unwrap_or_else(|| tail(stderr));
    let text = format!("{}{why}", tail(log.as_bytes()));
    Err(ApiError::new(422, crate::exceptions::mask(text.trim())))
}

async fn ipc_call(state: &DaemonState, r: ipc::Request) -> Result<Value, ApiError> {
    // `Shutdown` is not in the operation table, so this channel is never used.
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    match crate::server::dispatch(r, state, &tx).await {
        ipc::Response::Error { message } => Err(ApiError::new(422, message)),
        other => serde_json::to_value(other).map_err(|e| ApiError::new(500, e.to_string())),
    }
}

async fn sites(state: &DaemonState) -> Result<Vec<Value>, ApiError> {
    let v = ipc_call(state, ipc::Request::ListSites).await?;
    Ok(v["sites"].as_array().cloned().unwrap_or_default())
}

fn organization(sites: &[Value]) -> Value {
    let mut out = json!({ "projects": {}, "groups": {}, "tags": {} });
    for s in sites {
        let name = s["name"].clone();
        let mut add = |kind: &str, key: Option<&str>| {
            if let Some(k) = key {
                let slot = &mut out[kind][k];
                if slot.is_null() {
                    *slot = json!([]);
                }
                if let Some(a) = slot.as_array_mut() {
                    a.push(name.clone());
                }
            }
        };
        add("projects", s["project"].as_str());
        add("groups", s["group"].as_str());
        for t in s["tags"].as_array().into_iter().flatten() {
            add("tags", t.as_str());
        }
    }
    out
}

async fn blocking(f: impl FnOnce() -> Value + Send + 'static) -> Result<Value, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ApiError::new(500, e.to_string()))
}

async fn execute(call: Call, action: Action) -> Result<Value, ApiError> {
    let state = || {
        STATE
            .get()
            .ok_or_else(|| ApiError::new(503, "the daemon is still starting"))
    };
    // A path to be served or parked must exist and be a directory.
    if matches!(call.op.id, "site_link" | "parked_add") {
        let p = call.args["path"].as_str().unwrap_or("");
        if !std::path::Path::new(p).is_dir() {
            return Err(ApiError::new(400, "`path` is not a directory"));
        }
    }
    let mut text_output = false;
    let wait = if call.op.job {
        JOB_TIMEOUT
    } else {
        READ_TIMEOUT
    };
    let mut v = match action {
        Action::Ipc(r) => ipc_call(state()?, r).await?,
        Action::Cli { argv, json } => {
            text_output = !json;
            cli(argv, json, wait).await?
        }
        Action::Repo {
            mut flags,
            mut positional,
            site,
            clone_into,
        } => {
            // Not `text_output`: its masking eats the approval token (a long
            // hash) and parts of the commands the person is approving.
            if let Some(dir) = clone_into {
                let config = paddock_core::paths::local_config(None)
                    .and_then(|p| paddock_core::config::LocalConfig::load(&p))
                    .map_err(|e| ApiError::new(500, e.to_string()))?;
                let dir = api::clone_dir(&config.parked, dir.as_deref())?;
                flags.push(format!("--dir={}", dir.display()));
            }
            if let Some(name) = site {
                let path = sites(state()?)
                    .await?
                    .iter()
                    .find(|s| s["name"] == name.as_str())
                    .and_then(|s| s["path"].as_str().map(str::to_string))
                    .ok_or_else(|| ApiError::new(404, "no such site"))?;
                positional.push(path);
            }
            if !positional.is_empty() {
                flags.push("--".into());
                flags.extend(positional);
            }
            let out = paddock(&flags, wait).await?;
            repo_result(&out.stdout, &out.stderr)?
        }
        Action::Index => json!({
            "operations": api::OPS.iter().map(|o| json!({
                "id": o.id, "method": o.method, "path": format!("{}{}", api::PREFIX, o.path),
                "summary": o.summary, "confirm": o.confirm, "job": o.job,
            })).collect::<Vec<_>>(),
        }),
        Action::OpenApi => return Ok(api::openapi()),
        Action::SiteGet(name) => sites(state()?)
            .await?
            .into_iter()
            .find(|s| s["name"] == name.as_str())
            .ok_or_else(|| ApiError::new(404, "no such site"))?,
        Action::Organization => organization(&sites(state()?).await?),
        Action::MailList { q, mailbox } => {
            text_output = true;
            blocking(move || crate::mailview::list_json(&q, &mailbox)).await?
        }
        Action::MailGet(id) => {
            text_output = true;
            blocking(move || crate::mailview::detail_json(&id)).await?
        }
        Action::MailDelete(id) => {
            if !crate::mailview::delete(&id) {
                return Err(ApiError::new(404, "no such message"));
            }
            json!({ "deleted": 1 })
        }
        Action::MailClear(mailbox) => {
            blocking(move || json!({ "deleted": crate::mailview::clear(&mailbox) })).await?
        }
        Action::Jobs => json!({ "jobs": jobs().iter().rev().cloned().collect::<Vec<_>>() }),
        Action::Job(id) => {
            let job = jobs().iter().find(|j| j.id == id).cloned();
            json!(job.ok_or_else(|| ApiError::new(404, "no such job"))?)
        }
    };
    if !call.reveal {
        api::redact(&mut v);
        if text_output {
            mask_strings(&mut v);
        }
    }
    Ok(v)
}

// ----------------------------------------------------------------- serve

fn reply(status: u16, v: &Value) -> Response<DumpsBody> {
    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut r = crate::tinker::reply(code, "application/json", &v.to_string());
    let h = r.headers_mut();
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    if status == 401 {
        h.insert("www-authenticate", HeaderValue::from_static("Bearer"));
    }
    r
}

pub async fn handle<B>(req: Request<B>) -> Response<DumpsBody>
where
    B: Body,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    serve(req, crate::dumps::port(), api::read_token(None).as_deref()).await
}

async fn serve<B>(req: Request<B>, port: u16, token: Option<&str>) -> Response<DumpsBody>
where
    B: Body,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let method = req.method().as_str().to_string();
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();
    let mut op_id = "";
    let mut reveal = false;
    let mut write = !matches!(req.method(), &Method::GET);
    let out: Result<(u16, Value), ApiError> = async {
        let gated = gate(&req, port, token, &mut limits());
        gated?;
        let (op, args) = api::route(&method, &path)?;
        op_id = op.id;
        write = op.is_write();
        if !limits().allow(Instant::now(), write) {
            return Err(ApiError::new(429, "rate limited, try again in a minute"));
        }
        let is_json = req
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|c| c.starts_with("application/json"));
        let body = Limited::new(req.into_body(), MAX_BODY)
            .collect()
            .await
            .map_err(|_| ApiError::new(413, "request body too large"))?
            .to_bytes();
        if !body.is_empty() && !is_json {
            return Err(ApiError::new(415, "send application/json"));
        }
        let call = api::check(op, args, &query, &body)?;
        reveal = call.reveal;
        let action = api::plan(&call)?;
        if op.job {
            Ok((202, start_job(op.id, execute(call, action))?))
        } else {
            Ok((200, execute(call, action).await?))
        }
    }
    .await;
    let (status, body) = match out {
        Ok(ok) => ok,
        Err(e) => (e.status, json!({ "error": e.message })),
    };
    if write || reveal || matches!(status, 401 | 403 | 429) {
        audit(&method, &path, op_id, status, reveal);
    }
    reply(status, &body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use http_body_util::Full;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const HOST: &str = "127.0.0.1:9912";

    fn request(method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Response<()> {
        let mut b = Request::builder().method(method).uri(path);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let req = b.body(Full::new(Bytes::from(body.to_string()))).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let r = rt.block_on(serve(req, 9912, Some(TOKEN)));
        assert!(
            r.headers()
                .keys()
                .all(|k| !k.as_str().starts_with("access-control-")),
            "no CORS"
        );
        r.map(|_| ())
    }

    fn status(method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> u16 {
        request(method, path, headers, body).status().as_u16()
    }

    fn bearer() -> String {
        format!("Bearer {TOKEN}")
    }

    // One test: the rate limiter is process-wide, so order matters.
    #[test]
    fn the_gate_refuses_what_it_should() {
        let auth = bearer();
        let ok = [("host", HOST), ("authorization", auth.as_str())];
        assert_eq!(status("GET", "/api/v1", &ok, ""), 200);
        assert_eq!(status("GET", "/api/v1/openapi.json", &ok, ""), 200);

        // no token, wrong token, same-length wrong token, wrong scheme
        let wrong = format!("Bearer {}", "f".repeat(64));
        for a in [None, Some("Bearer nope"), Some(wrong.as_str()), Some(TOKEN)] {
            let mut h = vec![("host", HOST)];
            h.extend(a.map(|a| ("authorization", a)));
            for (m, p) in [("GET", "/api/v1/sites"), ("DELETE", "/api/v1/sites/a")] {
                assert_eq!(status(m, p, &h, ""), 401, "{a:?} {m} {p}");
            }
        }
        // the existing Tinker header is not a credential here
        assert_eq!(
            status(
                "GET",
                "/api/v1",
                &[("host", HOST), ("x-paddock-tinker", TOKEN)],
                ""
            ),
            401
        );

        // bad Host (rebinding, other port, LAN, none) and Origin, even with the token
        for host in [
            "evil.test:9912",
            "127.0.0.1:80",
            "192.168.1.2:9912",
            "127.0.0.1",
            "host.docker.internal:9912",
            "host.containers.internal:9912",
        ] {
            let h = [("host", host), ("authorization", auth.as_str())];
            assert_eq!(status("GET", "/api/v1", &h, ""), 403, "{host}");
        }
        assert_eq!(
            status("GET", "/api/v1", &[("authorization", &auth)], ""),
            403
        );
        for (k, v) in [
            ("origin", "http://evil.test"),
            ("origin", "null"),
            ("origin", "http://localhost:9912"), // not this Host
            ("sec-fetch-site", "cross-site"),
            ("sec-fetch-site", "same-site"),
        ] {
            let h = [ok[0], ok[1], (k, v)];
            assert_eq!(status("GET", "/api/v1", &h, ""), 403, "{k}: {v}");
        }
        assert_eq!(status("OPTIONS", "/api/v1", &ok, ""), 403);
        let own = [
            ok[0],
            ok[1],
            ("origin", "http://127.0.0.1:9912"),
            ("sec-fetch-site", "same-origin"),
        ];
        assert_eq!(status("GET", "/api/v1", &own, ""), 200);

        // confirm, size, type (all refused before anything runs: there is no daemon state here)
        let json = [ok[0], ok[1], ("content-type", "application/json")];
        assert_eq!(status("DELETE", "/api/v1/sites/shop", &ok, ""), 400);
        assert_eq!(
            status("DELETE", "/api/v1/sites/shop", &json, r#"{"confirm":"x"}"#),
            400
        );
        assert_eq!(
            status(
                "DELETE",
                "/api/v1/sites/shop",
                &json,
                r#"{"confirm":"shop"}"#
            ),
            503
        );
        assert_eq!(status("POST", "/api/v1/sites", &ok, "path=/tmp"), 415);
        let huge = format!(r#"{{"path":"/{}"}}"#, "a".repeat(MAX_BODY));
        assert_eq!(status("POST", "/api/v1/sites", &json, &huge), 413);
        assert_eq!(status("GET", "/api/v1/backends/repair", &ok, ""), 405);

        let r = request("GET", "/api/v1", &[("host", HOST)], "");
        assert_eq!(r.headers()["www-authenticate"], "Bearer");

        // rate limits: writes first, then failed logins; the owner is not locked out by the latter
        let codes: Vec<u16> = (0..70)
            .map(|_| status("POST", "/api/v1/backends/reload", &ok, ""))
            .collect();
        assert_eq!(codes.last(), Some(&429));
        let bad: Vec<u16> = (0..30)
            .map(|_| status("GET", "/api/v1", &[("host", HOST)], ""))
            .collect();
        assert_eq!(bad.last(), Some(&429));
        assert_eq!(status("GET", "/api/v1", &ok, ""), 200);
    }

    #[test]
    fn the_audit_line_has_no_secrets_to_leak() {
        let l = audit_line("POST", "/api/v1/sites", "site_link", 200, false);
        let keys: Vec<&String> = l.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["at", "method", "op", "path", "reveal", "status"]);
    }

    #[test]
    fn a_stopped_repo_run_says_what_needs_approval() {
        let confirm = br#"{"event":"plan","steps":[]}
{"event":"confirm","approve":"abc","steps":[],"rerun":["repo"]}
"#;
        let v = repo_result(confirm, b"").unwrap();
        assert_eq!(v["needs_approval"], true);
        assert!(v["approve"] == "abc" && v.get("rerun").is_none(), "{v}");
        let e = repo_result(
            br#"{"event":"output","line":"password=hunter2"}
{"event":"fail","message":"boom"}"#,
            b"",
        )
        .unwrap_err();
        assert!(e.message.contains("boom") && !e.message.contains("hunter2"));
    }

    #[test]
    fn organization_groups_sites() {
        let o = organization(&[
            json!({ "name": "a", "project": "shop", "tags": ["x"] }),
            json!({ "name": "b", "project": "shop", "group": "g" }),
        ]);
        assert_eq!(o["projects"]["shop"], json!(["a", "b"]));
        assert_eq!(o["groups"]["g"], json!(["b"]));
        assert_eq!(o["tags"]["x"], json!(["a"]));
    }
}
