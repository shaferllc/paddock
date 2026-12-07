//! API client (`/api`): saved requests in `~/.paddock/api/<collection>/<name>.json`, per-collection
//! variables with an env switcher, and a SEND that only ever reaches a local site.
//!
//! Safety, same as webhook replay: the connection goes to this daemon's own proxy on loopback
//! (http or https port), the URL's host must be a site in the registry, and sending needs the
//! `x-paddock-tinker` token. Variables marked secret are never returned to the page and are
//! replaced by `{{name}}` in history entries and in the copied curl.
//!
//! Files are plain JSON, mode 0600 in 0700 directories, and bounded in count and size. A collection
//! or request name is `[a-z0-9][a-z0-9_-]{0,47}`, so it can never walk out of the store.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::dumps::DumpsBody;

pub const PAGE: &str = include_str!("api.html");

const MAX_COLLECTIONS: usize = 30;
const MAX_REQUESTS: usize = 100;
const MAX_FILE: usize = 64 * 1024;
const MAX_ENVS: usize = 10;
const MAX_VARS: usize = 50;
const MAX_ROWS: usize = 40;
const MAX_VALUE: usize = 4096;
const MAX_BODY: usize = 1 << 20;
const MAX_RESP: usize = 1 << 20;
const EXAMPLES: usize = 5;
const EXAMPLE_BODY: usize = 16 * 1024;
const HISTORY: usize = 50;
const TIMEOUT: Duration = Duration::from_secs(30);
const METHODS: [&str; 7] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

// ---- model ----------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Body {
    /// `none`, `json`, `form` or `raw`.
    pub kind: String,
    pub text: String,
    pub fields: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Req {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub query: Vec<(String, String)>,
    pub body: Body,
    pub examples: Vec<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Var {
    pub value: String,
    pub secret: bool,
}

pub type Vars = BTreeMap<String, Var>;
/// env name -> variables
pub type Envs = BTreeMap<String, Vars>;

/// `[a-z0-9][a-z0-9_-]{0,47}`: collection, request and env names.
pub fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 48
        && n.as_bytes()[0].is_ascii_alphanumeric()
        && n.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn valid_var(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 40
        && n.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

// ---- variables ------------------------------------------------------------------------

/// Replace each `{{name}}` with its value. Unknown names stay as written and are listed in
/// `missing`; text that merely contains braces (`{{"a":1}}`, an unclosed `{{`) is left alone.
/// Substituted values are not scanned again.
pub fn expand(s: &str, vars: &Vars, missing: &mut Vec<String>) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("{{") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        match after.find("}}") {
            Some(j) if valid_var(after[..j].trim()) => {
                let name = after[..j].trim();
                match vars.get(name) {
                    Some(v) => out.push_str(&v.value),
                    None => {
                        if !missing.iter().any(|m| m == name) {
                            missing.push(name.to_string());
                        }
                        out.push_str(&rest[i..i + 2 + j + 2]);
                    }
                }
                rest = &after[j + 2..];
            }
            _ => {
                out.push_str("{{");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Put `{{name}}` back wherever a secret's value appears (longest value first).
pub fn mask(s: &str, vars: &Vars) -> String {
    let mut secrets: Vec<(&String, &Var)> = vars
        .iter()
        .filter(|(_, v)| v.secret && !v.value.is_empty())
        .collect();
    secrets.sort_by_key(|(_, v)| std::cmp::Reverse(v.value.len()));
    let mut out = s.to_string();
    for (name, v) in secrets {
        out = out.replace(&v.value, &format!("{{{{{name}}}}}"));
    }
    out
}

// ---- building a request ---------------------------------------------------------------

#[derive(Debug)]
pub struct Built {
    pub site: String,
    pub https: bool,
    pub host: String,
    /// `Some((dns name, port))` for a real http(s) site reached directly (staging/production),
    /// `None` for a local site reached through this daemon's proxy.
    pub remote: Option<(String, u16)>,
    /// The user explicitly allowed a remote name that resolves to a private or loopback address.
    pub allow_private: bool,
    pub method: String,
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Built {
    pub fn url(&self) -> String {
        let host = match &self.remote {
            Some((h, p)) if *p != if self.https { 443 } else { 80 } => format!("{h}:{p}"),
            _ => self.host.clone(),
        };
        format!(
            "{}://{}{}",
            if self.https { "https" } else { "http" },
            host,
            self.target
        )
    }
}

const Q: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

fn enc(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, Q).to_string()
}

fn form(fields: &[(String, String)]) -> String {
    fields
        .iter()
        .filter(|(k, _)| !k.is_empty())
        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn header_ok(k: &str, v: &str) -> bool {
    !k.is_empty()
        && k.len() <= 100
        && k.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && v.len() <= MAX_VALUE
        && !v.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
}

/// Resolve variables and check everything; `sites` is `(host, name)` for the registry.
pub fn build(req: &Req, vars: &Vars, sites: &[(String, String)]) -> Result<Built, String> {
    build_with(req, vars, sites, false)
}

/// [`build`], optionally allowing a real http(s) site that is not in the registry (`allow_remote`).
pub fn build_with(
    req: &Req,
    vars: &Vars,
    sites: &[(String, String)],
    allow_remote: bool,
) -> Result<Built, String> {
    let method = req.method.to_ascii_uppercase();
    if !METHODS.contains(&method.as_str()) {
        return Err(format!("method must be one of {}", METHODS.join(", ")));
    }
    if req.headers.len() > MAX_ROWS
        || req.query.len() > MAX_ROWS
        || req.body.fields.len() > MAX_ROWS
    {
        return Err(format!(
            "at most {MAX_ROWS} headers, query parameters or form fields"
        ));
    }
    let mut missing = Vec::new();
    let mut x = |s: &str| expand(s, vars, &mut missing);
    let url = x(req.url.trim());
    let headers: Vec<(String, String)> = req
        .headers
        .iter()
        .filter(|(k, _)| !k.trim().is_empty())
        .map(|(k, v)| (x(k.trim()), x(v)))
        .collect();
    let query: Vec<(String, String)> = req
        .query
        .iter()
        .filter(|(k, _)| !k.trim().is_empty())
        .map(|(k, v)| (x(k.trim()), x(v)))
        .collect();
    let fields: Vec<(String, String)> = req.body.fields.iter().map(|(k, v)| (x(k), x(v))).collect();
    let text = x(&req.body.text);
    if !missing.is_empty() {
        let list: Vec<String> = missing.iter().map(|m| format!("{{{{{m}}}}}")).collect();
        return Err(format!(
            "undefined variable {} (add it to this environment)",
            list.join(", ")
        ));
    }

    if url.is_empty() {
        return Err("enter a URL".into());
    }
    if url.len() > 2048 || !url.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(
            "that isn't a usable URL (no spaces or control characters, under 2048 bytes)".into(),
        );
    }
    let uri: hyper::Uri = url
        .parse()
        .map_err(|_| "that isn't a usable URL".to_string())?;
    let https = match uri.scheme_str() {
        Some("https") => true,
        Some("http") => false,
        _ => return Err("the URL must start with http:// or https://".into()),
    };
    let auth = uri.authority().ok_or("the URL needs a host")?;
    if auth.as_str().contains('@') {
        return Err("no user:password@ in the URL; use an Authorization header".into());
    }
    let host = auth.host().to_ascii_lowercase();
    let local = sites.iter().find(|(h, _)| *h == host);
    let (site, remote) = match local {
        Some(_) if auth.port().is_some() => return Err("no port: requests reach a site by name through Paddock's proxy".into()),
        Some((_, site)) => (site.clone(), None),
        None if allow_remote => {
            let t = paddock_core::target::Target::parse(&url)?;
            if t.is_local() {
                return Err(format!("`{}` is a local name that is not one of your Paddock sites; link it as a site instead", t.host));
            }
            ("remote".to_string(), Some((t.host, t.port)))
        }
        None => {
            return Err(format!(
                "`{host}` is not one of your Paddock sites; only local sites can be called from here (to call a real staging or production site, turn on \"Allow a real site\")"
            ))
        }
    };
    let host = match &remote {
        Some((h, p)) if *p != if https { 443 } else { 80 } => format!("{h}:{p}"),
        _ => host,
    };
    let mut target = uri.path().to_string();
    let mut q: Vec<String> = uri
        .query()
        .filter(|q| !q.is_empty())
        .map(str::to_string)
        .into_iter()
        .collect();
    q.extend(query.iter().map(|(k, v)| format!("{}={}", enc(k), enc(v))));
    if !q.is_empty() {
        target = format!("{target}?{}", q.join("&"));
    }

    let mut out: Vec<(String, String)> = Vec::new();
    for (k, v) in crate::webhooks::replay_headers(&headers) {
        if !header_ok(&k, &v) {
            return Err(format!("header `{k}` has an invalid name or value"));
        }
        out.push((k, v));
    }
    let has =
        |out: &[(String, String)], n: &str| out.iter().any(|(k, _)| k.eq_ignore_ascii_case(n));
    let (body, ctype): (Vec<u8>, Option<&str>) = match req.body.kind.as_str() {
        "" | "none" => (vec![], None),
        _ if method == "GET" || method == "HEAD" => {
            return Err(format!("{method} requests can't have a body"))
        }
        "json" if text.trim().is_empty() => (vec![], None),
        "json" => {
            serde_json::from_str::<Value>(&text)
                .map_err(|e| format!("the body is not valid JSON ({e})"))?;
            (text.into_bytes(), Some("application/json"))
        }
        "form" => (
            form(&fields).into_bytes(),
            Some("application/x-www-form-urlencoded"),
        ),
        "raw" => (text.into_bytes(), Some("text/plain")),
        k => return Err(format!("unknown body type `{k}`")),
    };
    if body.len() > MAX_BODY {
        return Err("the body is over 1 MB".into());
    }
    if let Some(c) = ctype.filter(|_| !body.is_empty() && !has(&out, "content-type")) {
        out.push(("content-type".into(), c.into()));
    }
    if !has(&out, "user-agent") {
        out.push(("user-agent".into(), "paddock-api".into()));
    }
    Ok(Built {
        site,
        https,
        host,
        remote,
        allow_private: false,
        method,
        target,
        headers: out,
        body,
    })
}

fn sh(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// A curl command for the request with every secret shown as `{{name}}`.
pub fn curl(b: &Built, vars: &Vars) -> String {
    let m = |s: &str| mask(s, vars);
    let mut c = format!("curl -sS -i -X {} {}", b.method, sh(&m(&b.url())));
    for (k, v) in &b.headers {
        if k != "user-agent" {
            c.push_str(&format!(" -H {}", sh(&format!("{k}: {}", m(v)))));
        }
    }
    if !b.body.is_empty() {
        c.push_str(&format!(
            " --data-raw {}",
            sh(&m(&String::from_utf8_lossy(&b.body)))
        ));
    }
    c
}

// ---- sending ----------------------------------------------------------------------------

pub struct Resp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub truncated: bool,
    pub ms: u64,
}

/// One request to this daemon's own proxy (loopback), `Host` set to the site. Redirects are not followed.
pub async fn exchange(b: &Built) -> Result<Resp, String> {
    let start = Instant::now();
    let run = async {
        let (tcp, tls, sni) = if let Some((name, port)) = &b.remote {
            // Resolve once, check the answer, and connect to that very address (no second lookup to rebind).
            let addr = checked_addr(name, *port, b.allow_private).await?;
            let tcp = tokio::net::TcpStream::connect(addr).await?;
            (
                tcp,
                b.https.then(crate::loadtest::public_tls_connector),
                name.clone(),
            )
        } else {
            let (port, tls) = if b.https {
                let port = crate::tls::https_port();
                if port == 0 {
                    anyhow::bail!("the daemon's https listener is not running; use an http:// URL");
                }
                (port, Some(crate::loadtest::tls_connector()?))
            } else {
                (crate::webhooks::http_port(), None)
            };
            (
                tokio::net::TcpStream::connect(("127.0.0.1", port)).await?,
                tls,
                b.host.clone(),
            )
        };
        let mut rb = Request::builder()
            .method(Method::from_bytes(b.method.as_bytes())?)
            .uri(&b.target)
            .header("host", &b.host);
        for (k, v) in &b.headers {
            rb = rb.header(
                hyper::header::HeaderName::from_bytes(k.as_bytes())?,
                hyper::header::HeaderValue::from_str(v)?,
            );
        }
        let req = rb.body(Full::new(Bytes::from(b.body.clone())))?;
        let resp = match tls {
            None => send(TokioIo::new(tcp), req).await?,
            Some(c) => {
                let name = rustls::pki_types::ServerName::try_from(sni)?;
                send(TokioIo::new(c.connect(name, tcp).await?), req).await?
            }
        };
        let status = resp.status().as_u16();
        let headers = resp
            .headers()
            .iter()
            .map(|(k, v)| {
                (
                    k.as_str().to_string(),
                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                )
            })
            .collect();
        let (mut body, mut truncated) = (Vec::new(), false);
        let mut inc = resp.into_body();
        while let Some(f) = inc.frame().await {
            if let Some(d) = f?.data_ref() {
                truncated |= crate::webhooks::push_capped(&mut body, d, MAX_RESP);
                if truncated {
                    break;
                }
            }
        }
        anyhow::Ok((status, headers, body, truncated))
    };
    match tokio::time::timeout(TIMEOUT, run).await {
        Err(_) => Err("timed out after 30 s".into()),
        Ok(Err(e)) if b.remote.is_some() => Err(format!(
            "could not reach {}: {e}",
            b.url().split('?').next().unwrap_or("")
        )),
        Ok(Err(e)) => Err(format!("the proxy did not answer: {e}")),
        Ok(Ok((status, headers, body, truncated))) => Ok(Resp {
            status,
            headers,
            body,
            truncated,
            ms: start.elapsed().as_millis() as u64,
        }),
    }
}

/// The first address `name` resolves to, refused unless public (or `allow_private`).
pub(crate) async fn checked_addr(
    name: &str,
    port: u16,
    allow_private: bool,
) -> anyhow::Result<std::net::SocketAddr> {
    let addrs: Vec<_> = tokio::net::lookup_host((name, port)).await?.collect();
    let addr = addrs
        .iter()
        .find(|a| allow_private || paddock_core::target::is_public_ip(a.ip()))
        .copied();
    addr.ok_or_else(|| anyhow::anyhow!("{name} resolves to a private, loopback or link-local address; refusing (tick \"Allow private addresses\" if that is intended)"))
}

async fn send<IO>(io: IO, req: Request<Full<Bytes>>) -> anyhow::Result<Response<Incoming>>
where
    IO: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let (mut tx, conn) = hyper::client::conn::http1::handshake(io).await?;
    tokio::spawn(conn);
    Ok(tx.send_request(req).await?)
}

/// `(host, name)` for every registry site.
pub fn sites() -> Vec<(String, String)> {
    let Ok(p) = paddock_core::paths::local_config(None) else {
        return vec![];
    };
    let Ok(cfg) = paddock_core::config::LocalConfig::load(&p) else {
        return vec![];
    };
    paddock_core::sites::resolve(&cfg)
        .into_iter()
        .map(|s| (s.host(), s.name.clone()))
        .collect()
}

// ---- history (memory only; secrets already masked) ----------------------------------------

static HISTORY_RING: Mutex<VecDeque<Value>> = Mutex::new(VecDeque::new());

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn remember(entry: Value) {
    let mut h = HISTORY_RING.lock().unwrap();
    h.push_front(entry);
    h.truncate(HISTORY);
}

// ---- the file store -----------------------------------------------------------------------

pub struct Store {
    root: PathBuf,
}

const ENV_FILE: &str = "_env.json";

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("tmp");
    let r = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| f.write_all(bytes))
        .and_then(|_| std::fs::rename(&tmp, path));
    r.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

impl Store {
    pub fn at(root: PathBuf) -> Store {
        Store { root }
    }

    pub fn open() -> Result<Store, String> {
        Ok(Store::at(
            paddock_core::paths::paddock_dir(None)
                .map_err(|e| e.to_string())?
                .join("api"),
        ))
    }

    fn dir(&self, coll: &str) -> Result<PathBuf, String> {
        if !valid_name(coll) {
            return Err("a collection name is a-z, 0-9, `-` or `_`, up to 48 characters".into());
        }
        Ok(self.root.join(coll))
    }

    pub fn collections(&self) -> Vec<String> {
        let Ok(rd) = std::fs::read_dir(&self.root) else {
            return vec![];
        };
        let mut v: Vec<String> = rd
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| valid_name(n))
            .collect();
        v.sort();
        v.truncate(MAX_COLLECTIONS);
        v
    }

    /// Create the collection directory (0700) unless it exists, within the collection limit.
    fn ensure(&self, coll: &str) -> Result<PathBuf, String> {
        let d = self.dir(coll)?;
        if !d.is_dir() {
            if self.collections().len() >= MAX_COLLECTIONS {
                return Err(format!("at most {MAX_COLLECTIONS} collections"));
            }
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&d)
                .map_err(|e| e.to_string())?;
        }
        Ok(d)
    }

    pub fn envs(&self, coll: &str) -> Envs {
        let Ok(d) = self.dir(coll) else {
            return Envs::new();
        };
        std::fs::read(d.join(ENV_FILE))
            .ok()
            .filter(|b| b.len() <= 4 * MAX_FILE)
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save_envs(&self, coll: &str, envs: &Envs) -> Result<(), String> {
        if envs.len() > MAX_ENVS {
            return Err(format!("at most {MAX_ENVS} environments"));
        }
        for (name, vars) in envs {
            if !valid_name(name) {
                return Err(format!(
                    "environment name `{name}` must be a-z, 0-9, `-` or `_`"
                ));
            }
            if vars.len() > MAX_VARS {
                return Err(format!("at most {MAX_VARS} variables per environment"));
            }
            if let Some(bad) = vars
                .iter()
                .find(|(k, v)| !valid_var(k) || v.value.len() > MAX_VALUE)
            {
                return Err(format!("variable `{}` has a bad name (letters, digits, `_.-`) or a value over {MAX_VALUE} bytes", bad.0));
            }
        }
        let d = self.ensure(coll)?;
        write_private(
            &d.join(ENV_FILE),
            &serde_json::to_vec_pretty(envs).map_err(|e| e.to_string())?,
        )
    }

    pub fn request_names(&self, coll: &str) -> Vec<String> {
        let Ok(d) = self.dir(coll) else { return vec![] };
        let Ok(rd) = std::fs::read_dir(d) else {
            return vec![];
        };
        let mut v: Vec<String> = rd
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter_map(|n| n.strip_suffix(".json").map(str::to_string))
            .filter(|n| valid_name(n))
            .collect();
        v.sort();
        v.truncate(MAX_REQUESTS);
        v
    }

    pub fn load(&self, coll: &str, name: &str) -> Option<Req> {
        if !valid_name(name) {
            return None;
        }
        let b = std::fs::read(self.dir(coll).ok()?.join(format!("{name}.json"))).ok()?;
        (b.len() <= MAX_FILE)
            .then(|| serde_json::from_slice(&b).ok())
            .flatten()
    }

    pub fn save(&self, coll: &str, name: &str, req: &Req) -> Result<(), String> {
        if !valid_name(name) {
            return Err("a request name is a-z, 0-9, `-` or `_`, up to 48 characters".into());
        }
        if !METHODS.contains(&req.method.to_ascii_uppercase().as_str()) {
            return Err("unknown method".into());
        }
        let bytes = serde_json::to_vec_pretty(req).map_err(|e| e.to_string())?;
        if bytes.len() > MAX_FILE {
            return Err("that request is over 64 KB".into());
        }
        let d = self.ensure(coll)?;
        let names = self.request_names(coll);
        if names.len() >= MAX_REQUESTS && !names.iter().any(|n| n == name) {
            return Err(format!("at most {MAX_REQUESTS} requests per collection"));
        }
        write_private(&d.join(format!("{name}.json")), &bytes)
    }

    pub fn delete(&self, coll: &str, name: Option<&str>) -> Result<(), String> {
        let d = self.dir(coll)?;
        match name {
            Some(n) if valid_name(n) => {
                std::fs::remove_file(d.join(format!("{n}.json"))).map_err(|e| e.to_string())
            }
            Some(_) => Err("bad request name".into()),
            // Only a real directory of ours: never follow a symlink out of the store.
            None if std::fs::symlink_metadata(&d).is_ok_and(|m| m.is_dir()) => {
                std::fs::remove_dir_all(&d).map_err(|e| e.to_string())
            }
            None => Err("no such collection".into()),
        }
    }
}

/// The page's view of environments: secret values never leave the daemon.
fn envs_view(envs: &Envs) -> Value {
    let mut out = serde_json::Map::new();
    for (e, vars) in envs {
        let mut m = serde_json::Map::new();
        for (k, v) in vars {
            m.insert(k.clone(), json!({"value": if v.secret { Value::Null } else { json!(v.value) }, "secret": v.secret, "set": !v.value.is_empty()}));
        }
        out.insert(e.clone(), Value::Object(m));
    }
    Value::Object(out)
}

/// Apply the page's edit to `old`. A secret sent without a value keeps its stored one.
fn merge_envs(old: &Envs, new: &Value) -> Result<Envs, String> {
    let obj = new.as_object().ok_or("envs must be an object")?;
    let mut out = Envs::new();
    for (e, vars) in obj {
        let mut m = Vars::new();
        for (k, v) in vars.as_object().ok_or("variables must be an object")? {
            let secret = v["secret"].as_bool().unwrap_or(false);
            let value = match v["value"].as_str() {
                Some(s) => s.to_string(),
                None => old
                    .get(e)
                    .and_then(|o| o.get(k))
                    .map(|o| o.value.clone())
                    .unwrap_or_default(),
            };
            m.insert(k.clone(), Var { value, secret });
        }
        out.insert(e.clone(), m);
    }
    Ok(out)
}

// ---- viewer routes --------------------------------------------------------------------------

pub fn handles(path: &str) -> bool {
    path == "/api" || path == "/api.json" || path.starts_with("/api/")
}

fn jreply(v: Value) -> Response<DumpsBody> {
    crate::tinker::reply(StatusCode::OK, "application/json", &v.to_string())
}

fn list_json(store: &Store) -> Value {
    let collections: Vec<Value> = store
        .collections()
        .into_iter()
        .map(|c| {
            let requests: Vec<Value> = store
                .request_names(&c)
                .into_iter()
                .filter_map(|n| {
                    store
                        .load(&c, &n)
                        .map(|r| json!({"name": n, "method": r.method, "url": r.url}))
                })
                .collect();
            json!({"name": c, "envs": envs_view(&store.envs(&c)), "requests": requests})
        })
        .collect();
    json!({
        "sites": sites().into_iter().map(|(h, n)| json!({"host": h, "name": n})).collect::<Vec<_>>(),
        "collections": collections,
        "history": HISTORY_RING.lock().unwrap().iter().collect::<Vec<_>>(),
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
    let token = crate::tinker::token_ok(hdr("x-paddock-tinker").as_deref());
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    match (&method, path.as_str()) {
        (&Method::GET, "/api") => {
            crate::tinker::reply(StatusCode::OK, "text/html; charset=utf-8", PAGE)
        }
        (&Method::GET, "/api.json") => {
            let Ok(store) = Store::open() else {
                return jreply(json!({"error": "no home directory"}));
            };
            let q = req.uri().query().unwrap_or("");
            let get = |k: &str| {
                q.split('&')
                    .find_map(|p| p.strip_prefix(&format!("{k}=")).map(str::to_string))
            };
            match (get("c"), get("r")) {
                (Some(c), Some(r)) => match store.load(&c, &r) {
                    Some(v) => jreply(json!(v)),
                    None => plain(StatusCode::NOT_FOUND, "not found"),
                },
                _ => jreply(list_json(&store)),
            }
        }
        (
            &Method::POST,
            "/api/send" | "/api/save" | "/api/env" | "/api/delete" | "/api/example"
            | "/api/discover" | "/api/mock",
        ) => {
            if !token {
                return plain(StatusCode::FORBIDDEN, "forbidden");
            }
            let Ok(raw) = Limited::new(req.into_body(), 3 * MAX_BODY)
                .collect()
                .await
                .map(|c| c.to_bytes())
            else {
                return jreply(json!({"ok": false, "error": "bad body"}));
            };
            let v: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
            jreply(match path.as_str() {
                "/api/discover" => crate::openapi::discover(&v).await,
                "/api/mock" => crate::openapi::create_mock(&v).await,
                p => match action(p, &v).await {
                    Ok(v) => v,
                    Err(e) => json!({"ok": false, "error": e}),
                },
            })
        }
        _ => plain(StatusCode::NOT_FOUND, "not found"),
    }
}

async fn action(path: &str, v: &Value) -> Result<Value, String> {
    let store = Store::open()?;
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    match path {
        "/api/send" => {
            let req: Req =
                serde_json::from_value(v["request"].clone()).map_err(|_| "bad request")?;
            let (coll, env) = (s("collection"), s("env"));
            let vars = store.envs(&coll).remove(&env).unwrap_or_default();
            let allow_remote = v["allow_remote"].as_bool() == Some(true);
            let mut built = build_with(&req, &vars, &sites(), allow_remote)?;
            built.allow_private = allow_remote && v["allow_private"].as_bool() == Some(true);
            let shown = mask(&built.url(), &vars);
            let curl = curl(&built, &vars);
            let r = exchange(&built).await;
            let entry = |status: Value, ms: u64, size: usize| json!({"at": now_ms(), "collection": coll, "env": env, "method": built.method, "url": shown, "status": status, "ms": ms, "size": size});
            match r {
                Err(e) => {
                    remember(entry(json!(null), 0, 0));
                    Err(e)
                }
                Ok(r) => {
                    remember(entry(json!(r.status), r.ms, r.body.len()));
                    let text = std::str::from_utf8(&r.body).ok();
                    Ok(json!({
                        "ok": true, "status": r.status, "ms": r.ms, "size": r.body.len(), "truncated": r.truncated,
                        "headers": r.headers, "body": text.unwrap_or(""), "binary": text.is_none(),
                        "url": shown, "curl": curl, "site": built.site,
                    }))
                }
            }
        }
        "/api/save" => {
            let req: Req =
                serde_json::from_value(v["request"].clone()).map_err(|_| "bad request")?;
            let (coll, name) = (s("collection"), s("name"));
            // Keep examples saved earlier unless the page sent its own.
            let mut req = req;
            if req.examples.is_empty() {
                req.examples = store
                    .load(&coll, &name)
                    .map(|r| r.examples)
                    .unwrap_or_default();
            }
            store.save(&coll, &name, &req)?;
            Ok(json!({"ok": true}))
        }
        "/api/env" => {
            let coll = s("collection");
            let envs = merge_envs(&store.envs(&coll), &v["envs"])?;
            store.save_envs(&coll, &envs)?;
            Ok(json!({"ok": true, "envs": envs_view(&envs)}))
        }
        "/api/delete" => {
            store.delete(&s("collection"), v["request"].as_str())?;
            Ok(json!({"ok": true}))
        }
        "/api/example" => {
            let (coll, name) = (s("collection"), s("request"));
            let mut req = store.load(&coll, &name).ok_or("save the request first")?;
            let body: String = s("body").chars().take(EXAMPLE_BODY).collect();
            let headers: Vec<Value> = v["headers"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter(|h| {
                            !matches!(
                                h[0].as_str().map(str::to_ascii_lowercase).as_deref(),
                                Some("set-cookie" | "authorization")
                            )
                        })
                        .take(MAX_ROWS)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            req.examples.insert(0, json!({"at": now_ms(), "status": v["status"].as_u64().unwrap_or(0), "headers": headers, "body": body}));
            req.examples.truncate(EXAMPLES);
            store.save(&coll, &name, &req)?;
            Ok(json!({"ok": true, "examples": req.examples.len()}))
        }
        _ => Err("unknown action".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(list: &[(&str, &str, bool)]) -> Vars {
        list.iter()
            .map(|(k, v, s)| {
                (
                    k.to_string(),
                    Var {
                        value: v.to_string(),
                        secret: *s,
                    },
                )
            })
            .collect()
    }
    fn sites_() -> Vec<(String, String)> {
        vec![("demo-api.test".into(), "demo-api".into())]
    }
    fn get(url: &str) -> Req {
        Req {
            method: "GET".into(),
            url: url.into(),
            ..Default::default()
        }
    }

    #[test]
    fn substitution_handles_braces_missing_names_and_no_recursion() {
        let v = vars(&[
            ("base", "https://a.test", false),
            ("tok", "s3cret", true),
            ("loop", "{{base}}", false),
        ]);
        let mut miss = vec![];
        assert_eq!(
            expand("{{base}}/x/{{ tok }}", &v, &mut miss),
            "https://a.test/x/s3cret"
        );
        assert!(miss.is_empty());
        // Values are not expanded again; JSON braces and an unclosed `{{` stay as written.
        assert_eq!(expand("{{loop}}", &v, &mut miss), "{{base}}");
        assert_eq!(
            expand(r#"{"a":{"b":1}} {{"x"}} {{open"#, &v, &mut miss),
            r#"{"a":{"b":1}} {{"x"}} {{open"#
        );
        assert!(miss.is_empty());
        assert_eq!(
            expand("{{nope}} {{nope}} {{other}}", &v, &mut miss),
            "{{nope}} {{nope}} {{other}}"
        );
        assert_eq!(miss, ["nope", "other"]);
    }

    #[test]
    fn secrets_are_masked_longest_first() {
        let v = vars(&[
            ("a", "abc", true),
            ("b", "abcdef", true),
            ("c", "plain", false),
            ("e", "", true),
        ]);
        assert_eq!(mask("x abcdef y abc plain", &v), "x {{b}} y {{a}} plain");
    }

    #[tokio::test]
    async fn names_that_resolve_privately_are_refused_unless_explicitly_allowed() {
        // `localhost` resolves to loopback: refused by default, connectable address when allowed.
        let e = checked_addr("localhost", 80, false)
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("private, loopback"), "{e}");
        assert!(checked_addr("localhost", 80, true)
            .await
            .unwrap()
            .ip()
            .is_loopback());
        assert!(checked_addr("127.0.0.1", 80, false).await.is_err());
        assert!(checked_addr("169.254.169.254", 80, false).await.is_err());
        assert!(checked_addr("8.8.8.8", 443, false).await.is_ok());
    }

    #[test]
    fn a_real_site_is_reachable_only_when_allowed_and_never_with_credentials() {
        let no = Vars::new();
        let r = get("https://staging.example.com:8443/api/ping?a=1");
        assert!(build(&r, &no, &sites_())
            .unwrap_err()
            .contains("Allow a real site"));
        let b = build_with(&r, &no, &sites_(), true).unwrap();
        assert_eq!(
            (b.site.as_str(), b.remote.clone(), b.host.as_str()),
            (
                "remote",
                Some(("staging.example.com".into(), 8443)),
                "staging.example.com:8443"
            )
        );
        assert_eq!(b.url(), "https://staging.example.com:8443/api/ping?a=1");
        assert!(build_with(
            &get("https://u:p@staging.example.com/"),
            &no,
            &sites_(),
            true
        )
        .unwrap_err()
        .contains("user:password"));
        assert!(build_with(&get("ftp://staging.example.com/"), &no, &sites_(), true).is_err());
        // Local names that are not registered sites are not "real sites" either.
        for local in [
            "http://localhost:8080/",
            "http://127.0.0.1/",
            "http://other.test/",
        ] {
            assert!(
                build_with(&get(local), &no, &sites_(), true)
                    .unwrap_err()
                    .contains("local name"),
                "{local}"
            );
        }
        // A local site keeps going through the proxy, flag or not.
        assert!(
            build_with(&get("https://demo-api.test/ok"), &no, &sites_(), true)
                .unwrap()
                .remote
                .is_none()
        );
    }

    #[test]
    fn builder_resolves_urls_queries_headers_and_bodies() {
        let v = vars(&[
            ("base", "https://demo-api.test", false),
            ("tok", "t0k", true),
        ]);
        let mut r = get("{{base}}/api/users?x=1");
        r.query = vec![("q".into(), "a b&c".into()), ("".into(), "skipped".into())];
        r.headers = vec![
            ("Authorization".into(), "Bearer {{tok}}".into()),
            ("Host".into(), "evil".into()),
            ("X-Paddock-Tinker".into(), "z".into()),
        ];
        let b = build(&r, &v, &sites_()).unwrap();
        assert_eq!(
            (b.https, b.site.as_str(), b.target.as_str()),
            (true, "demo-api", "/api/users?x=1&q=a%20b%26c")
        );
        assert!(b
            .headers
            .iter()
            .any(|(k, v)| k == "Authorization" && v == "Bearer t0k"));
        assert!(!b
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("host")
                || k.eq_ignore_ascii_case("x-paddock-tinker")));
        // The curl and the history URL never carry the secret.
        let c = curl(&b, &v);
        assert!(c.contains("Bearer {{tok}}") && !c.contains("t0k"), "{c}");

        let mut p = Req {
            method: "post".into(),
            url: "http://demo-api.test/api/users".into(),
            ..Default::default()
        };
        p.body = Body {
            kind: "json".into(),
            text: r#"{"name":"{{who}}"}"#.into(),
            ..Default::default()
        };
        assert!(build(&p, &v, &sites_()).unwrap_err().contains("{{who}}"));
        let v2 = vars(&[("who", "Ada", false)]);
        let b = build(&p, &v2, &sites_()).unwrap();
        assert_eq!(
            (b.method.as_str(), b.body.as_slice()),
            ("POST", br#"{"name":"Ada"}"#.as_slice())
        );
        assert!(b
            .headers
            .contains(&("content-type".into(), "application/json".into())));
        p.body.text = "{oops".into();
        assert!(build(&p, &v2, &sites_())
            .unwrap_err()
            .contains("not valid JSON"));
        p.body = Body {
            kind: "form".into(),
            fields: vec![("a".into(), "1 2".into()), ("b".into(), "&".into())],
            ..Default::default()
        };
        assert_eq!(build(&p, &v2, &sites_()).unwrap().body, b"a=1%202&b=%26");
        // An explicit content-type wins; GET with a body is refused.
        p.headers = vec![("Content-Type".into(), "application/vnd.x+json".into())];
        p.body = Body {
            kind: "raw".into(),
            text: "hi".into(),
            ..Default::default()
        };
        let b = build(&p, &v2, &sites_()).unwrap();
        assert_eq!(
            b.headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                .count(),
            1
        );
        p.method = "GET".into();
        assert!(build(&p, &v2, &sites_()).is_err());
    }

    #[test]
    fn builder_only_reaches_registry_sites() {
        let no = Vars::new();
        for bad in [
            "https://example.com/",
            "http://127.0.0.1/",
            "https://demo-api.test:8443/",
            "https://u:p@demo-api.test/",
            "https://demo-api.test.evil.com/",
            "ftp://demo-api.test/",
            "/relative",
            "https://demo-api.test/a b",
            "",
            "file:///etc/passwd",
        ] {
            assert!(build(&get(bad), &no, &sites_()).is_err(), "{bad:?}");
        }
        assert!(build(&get("https://DEMO-API.test/ok"), &no, &sites_()).is_ok());
        let mut r = get("https://demo-api.test/");
        r.method = "TRACE".into();
        assert!(build(&r, &no, &sites_()).is_err());
        r.method = "GET".into();
        r.headers = vec![("X-A".into(), "a\r\nB: c".into())];
        assert!(build(&r, &no, &sites_()).is_err());
        r.headers = vec![("Bad Name".into(), "v".into())];
        assert!(build(&r, &no, &sites_()).is_err());
    }

    fn tmp(label: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pdk-api-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn store_round_trips_with_private_modes() {
        use std::os::unix::fs::PermissionsExt;
        let root = tmp("rt");
        let st = Store::at(root.clone());
        let mut r = get("{{base}}/api/users");
        r.headers = vec![("Accept".into(), "application/json".into())];
        st.save("shop", "list-users", &r).unwrap();
        assert_eq!(st.load("shop", "list-users"), Some(r.clone()));
        assert_eq!(st.collections(), ["shop"]);
        assert_eq!(st.request_names("shop"), ["list-users"]);
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&root.join("shop")), 0o700);
        assert_eq!(mode(&root.join("shop/list-users.json")), 0o600);
        let mut envs = Envs::new();
        envs.insert(
            "local".into(),
            vars(&[
                ("base", "https://demo-api.test", false),
                ("token", "abc", true),
            ]),
        );
        st.save_envs("shop", &envs).unwrap();
        assert_eq!(st.envs("shop"), envs);
        assert_eq!(mode(&root.join("shop/_env.json")), 0o600);
        assert!(st.request_names("shop").iter().all(|n| n != "_env"));
        // The page never sees the secret, and sending it back without a value keeps it.
        let view = envs_view(&envs);
        assert_eq!(
            view["local"]["token"],
            json!({"value": null, "secret": true, "set": true})
        );
        assert!(!view.to_string().contains("abc"));
        let kept = merge_envs(&envs, &json!({"local": {"token": {"value": null, "secret": true}, "base": {"value": "x", "secret": false}}})).unwrap();
        assert_eq!(kept["local"]["token"].value, "abc");
        assert_eq!(kept["local"]["base"].value, "x");
        st.delete("shop", Some("list-users")).unwrap();
        assert!(st.load("shop", "list-users").is_none());
        st.delete("shop", None).unwrap();
        assert!(st.collections().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn store_rejects_path_traversal_and_oversize() {
        let root = tmp("trav");
        let st = Store::at(root.clone());
        let r = get("https://demo-api.test/");
        for bad in [
            "..",
            "../x",
            "a/b",
            "/abs",
            ".hidden",
            "Up",
            "a b",
            "",
            "a.json",
            "x\0y",
            &"a".repeat(49),
        ] {
            assert!(st.save(bad, "ok", &r).is_err(), "collection {bad:?}");
            assert!(st.save("ok", bad, &r).is_err(), "request {bad:?}");
            assert!(st.delete(bad, None).is_err(), "delete {bad:?}");
            assert!(st.load("ok", bad).is_none() && st.envs(bad).is_empty());
            assert!(st.save_envs(bad, &Envs::new()).is_err());
        }
        // Nothing was created outside (or inside) the store.
        assert!(!root.exists() || std::fs::read_dir(&root).unwrap().count() == 0);
        // A symlinked collection is never followed by delete.
        std::fs::create_dir_all(&root).unwrap();
        let outside = tmp("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        assert!(st.delete("link", None).is_err());
        assert!(outside.join("keep").exists());
        let mut big = r.clone();
        big.body = Body {
            kind: "raw".into(),
            text: "x".repeat(MAX_FILE),
            ..Default::default()
        };
        assert!(st.save("ok", "big", &big).unwrap_err().contains("64 KB"));
        let mut many = Envs::new();
        many.insert(
            "local".into(),
            (0..=MAX_VARS)
                .map(|i| (format!("v{i}"), Var::default()))
                .collect(),
        );
        assert!(st.save_envs("ok", &many).is_err());
        let mut badvar = Envs::new();
        badvar.insert("local".into(), vars(&[("has space", "x", false)]));
        assert!(st.save_envs("ok", &badvar).is_err());
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn collection_and_request_counts_are_bounded() {
        let root = tmp("cap");
        let st = Store::at(root.clone());
        let r = get("https://demo-api.test/");
        for i in 0..MAX_REQUESTS {
            st.save("c", &format!("r{i}"), &r).unwrap();
        }
        assert!(st.save("c", "one-more", &r).is_err());
        st.save("c", "r0", &r).unwrap(); // replacing is fine
        for i in 1..MAX_COLLECTIONS {
            st.save(&format!("c{i}"), "r", &r).unwrap();
        }
        assert!(st
            .save("overflow", "r", &r)
            .unwrap_err()
            .contains("collections"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
