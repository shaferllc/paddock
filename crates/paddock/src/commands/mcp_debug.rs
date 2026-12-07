//! The debug-tool half of `paddock mcp`: model-friendly views of the daemon's loopback
//! JSON feeds (queries, exceptions, requests, timeline, ...), plus the acting tools that
//! POST to it behind `--allow-actions`.
//!
//! Everything here talks plain HTTP/1.0 to `127.0.0.1:<PADDOCK_DUMPS_PORT or 9912>` the way a
//! non-browser client may (no `Origin`, no `Sec-Fetch-*`). Reads send no credentials. Acting
//! calls send the daemon's secret token from `~/.paddock/run/tinker-token` in
//! `x-paddock-tinker`; the token is never part of any output, and any echo of it is scrubbed.
//! Output is compacted: long strings cut, arrays capped, bulky keys dropped, secret-looking
//! header values masked.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

/// Max serialized size we aim for before the caller's hard clip (60 KB) would cut JSON mid-way.
const SOFT_CAP: usize = 50_000;

/// Where the daemon is and where its token lives. Tests point it at a fake daemon.
pub struct Api {
    pub port: u16,
    pub token_path: Option<PathBuf>,
}

impl Api {
    pub fn from_env(home: Option<&str>) -> Api {
        Api {
            port: paddock_core::env::var("PADDOCK_DUMPS_PORT")
                .and_then(|s| s.parse().ok())
                .unwrap_or(9912),
            token_path: paddock_core::paths::runtime_dir(home)
                .ok()
                .map(|d| d.join("tinker-token")),
        }
    }

    fn token(&self) -> Result<String> {
        let p = self
            .token_path
            .as_ref()
            .context("can't locate the daemon's token file")?;
        let t = std::fs::read_to_string(p).with_context(|| {
            "the daemon's token file is missing — is paddockd running? Acting tools need it"
        })?;
        let t = t.trim().to_string();
        if t.is_empty() {
            bail!("the daemon's token file is empty — restart paddockd");
        }
        Ok(t)
    }

    /// One management-API request with the bearer token: (status, body).
    pub(super) fn bearer(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        token: &str,
    ) -> Result<(u16, String)> {
        self.send(method, path, body, Some(&format!("Bearer {token}")), false)
    }

    /// One request. `stream`: a never-ending NDJSON body, read for a moment then dropped.
    fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        token: Option<&str>,
        stream: bool,
    ) -> Result<(u16, String)> {
        let addr = SocketAddr::from(([127, 0, 0, 1], self.port));
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(500)).with_context(|| {
            format!("paddockd isn't answering on 127.0.0.1:{} — is the Paddock daemon running? (`paddock status`)", self.port)
        })?;
        let payload = body.map(|b| b.to_string()).unwrap_or_default();
        let mut req = format!(
            "{method} {path} HTTP/1.0\r\nHost: 127.0.0.1:{}\r\nAccept: application/json\r\n",
            self.port
        );
        if let Some(t) = token {
            // `/api/v1` takes `Bearer <api token>`; the debug tools their own header.
            let name = if t.starts_with("Bearer ") {
                "Authorization"
            } else {
                "x-paddock-tinker"
            };
            req.push_str(&format!("{name}: {t}\r\n"));
        }
        if body.is_some() {
            req.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                payload.len()
            ));
        }
        req.push_str("\r\n");
        req.push_str(&payload);
        s.write_all(req.as_bytes())?;

        let slow = method != "GET" || path.starts_with(paddock_core::api::PREFIX);
        let wait = Duration::from_secs(if slow { 90 } else { 20 });
        let deadline = Instant::now()
            + if stream {
                Duration::from_millis(800)
            } else {
                wait
            };
        s.set_read_timeout(Some(if stream {
            Duration::from_millis(250)
        } else {
            wait
        }))?;
        let mut raw = Vec::new();
        let mut buf = [0u8; 16 * 1024];
        while Instant::now() < deadline && raw.len() < 8 * 1024 * 1024 {
            match s.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => raw.extend_from_slice(&buf[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    if stream {
                        break;
                    }
                    bail!("paddockd didn't answer {path} in time");
                }
                Err(e) => return Err(e.into()),
            }
        }
        let text = String::from_utf8_lossy(&raw);
        let (head, body) = text
            .split_once("\r\n\r\n")
            .context("paddockd sent no HTTP response")?;
        let status = head
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse().ok())
            .context("paddockd sent a malformed status line")?;
        Ok((status, body.to_string()))
    }

    fn get(&self, path: &str) -> Result<Value> {
        let (status, body) = self.send("GET", path, None, None, false)?;
        if status != 200 {
            bail!(
                "paddockd answered {status} for {path}: {}",
                trunc(body.trim(), 160)
            );
        }
        serde_json::from_str(&body)
            .with_context(|| format!("paddockd's answer for {path} wasn't JSON"))
    }

    /// The dump ring (oldest first): queries, requests, dumps, ... as the debug bridge sent them.
    fn ring(&self) -> Result<Vec<Value>> {
        let (status, body) = self.send("GET", "/dumps/stream", None, None, true)?;
        if status != 200 {
            bail!("paddockd answered {status} for /dumps/stream");
        }
        Ok(body
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with('{'))
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect())
    }

    /// An acting POST. A refusal or `{ok:false}` is an error; the token never leaks into either.
    fn act(&self, path: &str, body: Value) -> Result<Value> {
        let token = self.token()?;
        let (status, text) = self.send("POST", path, Some(&body), Some(&token), false)?;
        let text = text.replace(&token, "[redacted]");
        if status == 403 {
            bail!("paddockd refused the action (403): the access token was rejected — restart paddockd if it was restarted since this server read the token");
        }
        if status != 200 {
            bail!(
                "paddockd answered {status} for {path}: {}",
                trunc(text.trim(), 160)
            );
        }
        let v: Value = serde_json::from_str(&text)
            .unwrap_or_else(|_| json!({ "ok": true, "response": trunc(text.trim(), 300) }));
        if v["ok"] == false || (v.get("error").is_some_and(|e| !e.is_null()) && v["ok"] != true) {
            bail!(
                "{}",
                v["error"]
                    .as_str()
                    .unwrap_or("the daemon refused the request")
            );
        }
        Ok(v)
    }
}

// ---------------------------------------------------------------- shaping helpers

fn trunc(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

fn sensitive(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "authorization",
        "cookie",
        "api-key",
        "apikey",
        "api_key",
        "token",
        "secret",
        "password",
    ]
    .iter()
    .any(|k| n.contains(k))
}

/// Bounded copy of `v`: strings cut to `smax`, arrays to `amax` (+ a "… N more" marker), keys in
/// `drop` removed, values of secret-looking keys (and of `[name, value]` header pairs) masked.
fn compact(v: &Value, smax: usize, amax: usize, drop: &[&str]) -> Value {
    match v {
        Value::String(s) => json!(trunc(s, smax)),
        Value::Array(a) => {
            if let [Value::String(k), Value::String(_)] = a.as_slice() {
                if sensitive(k) {
                    return json!([k, "***"]);
                }
            }
            let mut out: Vec<Value> = a
                .iter()
                .take(amax)
                .map(|x| compact(x, smax, amax, drop))
                .collect();
            if a.len() > amax {
                out.push(json!(format!("… {} more", a.len() - amax)));
            }
            Value::Array(out)
        }
        Value::Object(m) => Value::Object(
            m.iter()
                .filter(|(k, _)| !drop.contains(&k.as_str()))
                .map(|(k, x)| {
                    let masked = sensitive(k) && x.is_string();
                    (
                        k.clone(),
                        if masked {
                            json!("***")
                        } else {
                            compact(x, smax, amax, drop)
                        },
                    )
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Serialize, tightening the caps until it fits under [`SOFT_CAP`], so the result stays valid JSON.
fn finish(v: Value, drop: &[&str]) -> String {
    let mut out = v.to_string();
    for (smax, amax) in [(600usize, 25usize), (300, 12), (160, 6)] {
        if out.len() <= SOFT_CAP {
            break;
        }
        out = compact(&v, smax, amax, drop).to_string();
    }
    out
}

/// `?k=v&...` for the set values. Unreserved characters (including `~`, which timeline keys
/// contain) stay as they are: several daemon handlers compare the raw query without decoding it.
fn qs(pairs: &[(&str, Option<&str>)]) -> String {
    let enc = |v: &str| -> String {
        v.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect()
    };
    let q: Vec<String> = pairs
        .iter()
        .filter_map(|(k, v)| v.map(|v| format!("{k}={}", enc(v))))
        .collect();
    if q.is_empty() {
        String::new()
    } else {
        format!("?{}", q.join("&"))
    }
}

fn s_arg<'a>(args: &'a Value, k: &str) -> Option<&'a str> {
    args.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn n_arg(args: &Value, k: &str, default: usize, max: usize) -> usize {
    args.get(k)
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(default)
        .clamp(1, max)
}

fn need<'a>(args: &'a Value, k: &str) -> Result<&'a str> {
    s_arg(args, k).with_context(|| format!("`{k}` is required"))
}

fn site_eq(v: &Value, want: Option<&str>) -> bool {
    want.is_none_or(|w| {
        v["site"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(w))
    })
}

// ------------------------------------------------------------------ tool catalogue

fn tool(name: &str, description: &str, props: Value, required: &[&str], read_only: bool) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": { "type": "object", "properties": props, "required": required },
        "annotations": { "readOnlyHint": read_only },
    })
}

/// The always-available, read-only debug tools.
pub fn read_tools() -> Vec<Value> {
    let site = json!({ "type": "string", "description": "Only this site (name from list_sites)" });
    let limit = |d: u32, m: u32| json!({ "type": "integer", "description": format!("How many (default {d}, max {m})") });
    vec![
        tool("get_queries", "Database query analysis for the user's PHP sites, from the debug bridge's recent events (last ~1000). Use it when asked why a page is slow, about N+1 queries, duplicate queries or the slowest SQL. Returns per-request query counts and total time, repeated query shapes (3 or more repeats in one request is a likely N+1), and the slowest queries with file:line. Empty until the site's PHP debug package has sent events.",
            json!({ "site": site, "limit": limit(10, 50) }), &[], true),
        tool("get_exceptions", "Grouped exceptions captured from the sites' logs: class, message, count, first/last seen, status and the application (non-vendor) stack frames. Use it first when something is erroring. Defaults to open groups only.",
            json!({ "site": site, "status": { "type": "string", "enum": ["open", "resolved", "ignored", "all"], "description": "Default open" }, "limit": limit(10, 50) }), &[], true),
        tool("get_requests", "HTTP requests the Paddock proxy captured for sites with capture turned on: method, host, path, status, duration, size. With `id` and `site` returns one request in full (headers and bodies masked/truncated) plus a curl command. Empty if capture is off for every site (the result lists the sites and their state).",
            json!({ "site": site, "id": { "type": "integer", "description": "Capture id from the list (needs `site`)" }, "limit": limit(30, 100) }), &[], true),
        tool("get_timeline", "One request end to end: its queries (duplicates flagged), exceptions, mail, jobs, dumps and timers on one time axis. Use it to explain what happened during a single slow or failing request. `request` is 'latest' (default), 'list' (recent requests to choose from) or a request key / request id / capture id from that list.",
            json!({ "request": { "type": "string", "description": "'latest' (default), 'list', or a key/request id/capture id" } }), &[], true),
        tool("get_performance", "Live performance rollup: slowest routes and endpoints, query and request timings per site. Use for 'what is slow right now'. For history over hours or days use get_pulse.",
            json!({}), &[], true),
        tool("get_pulse", "Performance over time (hourly buckets): slowest routes, heaviest endpoints, costliest queries, error rate by status class. `range` is 1h, 24h (default) or 7d.",
            json!({ "range": { "type": "string", "enum": ["1h", "24h", "7d"] } }), &[], true),
        tool("get_traces", "OpenTelemetry traces and Sentry-style error events received on the local ingest port. No args: recent traces and events. `trace` returns that trace's spans; `event` one Sentry event with its stack trace.",
            json!({ "trace": { "type": "string", "description": "Trace id from the list" }, "event": { "type": "integer", "description": "Event number from the list" }, "limit": limit(15, 50) }), &[], true),
        tool("get_webhooks", "Inbound webhooks (Stripe, GitHub, ...) captured on the local webhook port: id, hook name, method, path, signature scheme, size. Pass `id` for one capture with headers and body (body cut at 20 KB). `q` searches headers and body.",
            json!({ "id": { "type": "integer", "description": "Capture id for the full body" }, "hook": { "type": "string", "description": "Only this hook name (/h/<name>)" }, "q": { "type": "string", "description": "Search text" }, "limit": limit(20, 100) }), &[], true),
        tool("get_mocks", "The local mock API servers: port, routes, chaos settings (delay, failure rate), hit and miss counts and the newest request-log entries (misses show what the app asked for that has no route).",
            json!({}), &[], true),
        tool("get_outbound", "Outbound HTTP the sites made to third parties (Stripe, Mailgun, ...) through the capture proxy: host, method, path, status, duration. Pass `id` for one call in full (secrets masked) plus a curl command.",
            json!({ "id": { "type": "integer", "description": "Record id from the list" } }), &[], true),
        tool("get_cron", "Scheduled-task and cron monitor: each site's scheduler and ping jobs with last/next run, failure streak and missed runs. `job` returns that job's recent runs with output tails.",
            json!({ "job": { "type": "string", "description": "Job id from the list" } }), &[], true),
        tool("get_processes", "CPU, memory and threads of everything Paddock supervises (php-fpm, dev servers, queue workers, services): top consumers, restarts, uptime.",
            json!({}), &[], true),
        tool("get_flags", "Feature flags per site and branch, as the local flag store holds them.", json!({}), &[], true),
        tool("list_snapshots", "Saved site snapshots (database + .env backups): id, site, time, size, notes. Use before suggesting a restore.",
            json!({ "site": site }), &[], true),
        tool("get_loadtest", "The load-test history and any run in progress: requests, errors, rps and latency percentiles, status mix. Start one with run_loadtest (needs --allow-actions).",
            json!({}), &[], true),
        tool("get_lighthouse", "Page-speed audit results per site (0-100 score with itemised findings: TTFB, sizes, compression, cache and security headers, render-blocking scripts, image alt/size) and the diff against the previous run.",
            json!({ "site": site }), &[], true),
        tool("get_frontend", "Front-end dev servers (Vite, webpack, ...): status, recent output with compile/HMR errors parsed to file:line. With `site`, adds the production bundle report (largest assets, estimated gzip, diff against baseline).",
            json!({ "site": site }), &[], true),
        tool("list_log_sources", "Log files the daemon can tail (Laravel logs, dev servers, queue workers, scheduler, the daemon itself): ids to pass to read_log_source.", json!({}), &[], true),
        tool("read_log_source", "The newest lines of one log source from list_log_sources, parsed (time, level, text; secret-looking values masked). Use for dev-server, queue or framework logs that read_logs does not cover.",
            json!({ "source": { "type": "string", "description": "Source id from list_log_sources" }, "lines": limit(100, 500) }), &["source"], true),
        tool("get_storage", "Local S3 storage (MinIO/RustFS), read-only. No args: the instances. `port` lists its buckets; `port` + `bucket` lists objects (optionally under `prefix`). Never downloads object contents.",
            json!({ "port": { "type": "integer", "description": "Instance port from the list" }, "bucket": { "type": "string" }, "prefix": { "type": "string", "description": "Key prefix, e.g. `uploads/`" } }), &[], true),
    ]
}

/// Tools that change local state. Listed only when the server was started with `--allow-actions`.
pub fn action_tools() -> Vec<Value> {
    let site = json!({ "type": "string", "description": "Local site name (see list_sites)" });
    vec![
        tool("trigger_webhook", "Send a realistic sample webhook (optionally signed with a secret you supply) to a local site's route, as if the provider had called. Use it to test a webhook handler. Changes state: the site's handler runs. Providers/events: stripe (payment_intent.succeeded, charge.refunded, checkout.session.completed, invoice.paid, customer.subscription.updated), github (push, pull_request, issues), shopify (orders/create, products/update). Returns the site's response status.",
            json!({ "site": site, "provider": { "type": "string" }, "event": { "type": "string" }, "path": { "type": "string", "description": "Route on the site (default /webhook)" }, "secret": { "type": "string", "description": "Signing secret to sign the payload with; never stored" } }),
            &["site", "provider", "event"], false),
        tool("replay_webhook", "Re-send a captured webhook (from get_webhooks) to a local site, unchanged. Changes state: the site's handler runs again. Returns the site's response status.",
            json!({ "id": { "type": "integer", "description": "Capture id" }, "site": site, "path": { "type": "string", "description": "Route to send to (default: the captured path)" } }),
            &["id", "site"], false),
        tool("mock_add", "Record one real HTTP response into a local mock server: the daemon fetches `url` once (GET by default; redirects are not followed) and saves the answer as a route of mock `name`. Changes state: writes a mock file and makes one outbound request.",
            json!({ "name": { "type": "string", "description": "Mock name, a-z 0-9 and `-`" }, "url": { "type": "string", "description": "http(s) URL to record" }, "method": { "type": "string", "enum": ["GET", "POST", "PUT", "PATCH", "DELETE"] }, "path": { "type": "string", "description": "Route path to serve it at (default: the URL's path)" } }),
            &["name", "url"], false),
        tool("flags_set", "Set a feature flag for a site (optionally for one git branch). Changes state: edits the local flag store the app reads. `value` is true/false or a string (numbers and JSON strings are parsed).",
            json!({ "site": site, "name": { "type": "string" }, "value": { "description": "true, false, or a string" }, "branch": { "type": "string" } }),
            &["site", "name", "value"], false),
        tool("flags_unset", "Remove a feature flag for a site (or one branch). Changes state.",
            json!({ "site": site, "name": { "type": "string" }, "branch": { "type": "string" } }),
            &["site", "name"], false),
        tool("run_loadtest", "Start a load test against a local site through the proxy. Changes state: generates real traffic and fills the site's logs and database. Capped here at 30 s and 32 connections. Returns a run id immediately; poll get_loadtest for results.",
            json!({ "site": site, "path": { "type": "string", "description": "Path to hit (default /)" }, "duration": { "type": "integer", "description": "Seconds (default 10, max 30)" }, "concurrency": { "type": "integer", "description": "Parallel connections (default 8, max 32)" } }),
            &["site"], false),
        tool("run_audit", "Run the page-speed audit on one local page and return the scored result (TTFB, sizes, compression, headers, render-blocking scripts, ...). Changes state: makes requests to the site and saves the run in history.",
            json!({ "site": site, "path": { "type": "string", "description": "Path to audit (default /)" } }), &["site"], false),
        tool("snapshot_create", "Create a snapshot (database + .env, optionally files) of a local site. Changes state: writes a backup to disk and dumps the database. Never restores or deletes.",
            json!({ "site": site, "files": { "type": "boolean", "description": "Also include project files (default false)" } }), &["site"], false),
        tool("resolve_exception", "Mark an exception group (id from get_exceptions) resolved, ignored, or open again. Changes state: only the local triage mark; the app is untouched.",
            json!({ "id": { "type": "string", "description": "Group id" }, "state": { "type": "string", "enum": ["resolved", "ignored", "open"] } }),
            &["id", "state"], false),
    ]
}

pub fn is_read(name: &str) -> bool {
    read_tools().iter().any(|t| t["name"] == name)
}

pub fn is_action(name: &str) -> bool {
    action_tools().iter().any(|t| t["name"] == name)
}

// ----------------------------------------------------------------------- dispatch

pub fn call(api: &Api, name: &str, args: &Value) -> Result<String> {
    match name {
        "get_queries" => queries(api, args),
        "get_exceptions" => exceptions(api, args),
        "get_requests" => requests(api, args),
        "get_timeline" => timeline(api, args),
        "get_performance" => plain(
            api,
            "/performance.json",
            12,
            &["spark", "series", "samples"],
        ),
        "get_pulse" => plain(
            api,
            &format!("/pulse.json{}", qs(&[("range", s_arg(args, "range"))])),
            12,
            &["spark", "series", "buckets"],
        ),
        "get_traces" => traces(api, args),
        "get_webhooks" => webhooks(api, args),
        "get_mocks" => mocks(api),
        "get_outbound" => match args.get("id").and_then(Value::as_u64) {
            Some(id) => plain(api, &format!("/outbound.json?id={id}"), 20, &[]),
            None => plain(api, "/outbound.json", 30, &["series"]),
        },
        "get_cron" => match s_arg(args, "job") {
            Some(j) => plain(
                api,
                &format!("/cron/runs.json{}", qs(&[("job", Some(j))])),
                15,
                &[],
            ),
            None => plain(api, "/cron.json", 25, &[]),
        },
        "get_processes" => plain(
            api,
            "/processes.json",
            12,
            &["spark", "series", "history", "samples"],
        ),
        "get_flags" => plain(api, "/flags.json", 100, &[]),
        "list_snapshots" => snapshots(api, args),
        "get_loadtest" => plain(api, "/loadtest.json", 10, &["series"]),
        "get_lighthouse" => lighthouse(api, args),
        "get_frontend" => frontend(api, args),
        "list_log_sources" => plain(api, "/logs/sources.json", 100, &[]),
        "read_log_source" => log_source(api, args),
        "get_storage" => storage(api, args),
        "trigger_webhook" => act_simple(
            api,
            "/webhooks/trigger",
            json!({
            "site": need(args, "site")?, "provider": need(args, "provider")?, "event": need(args, "event")?,
            "path": s_arg(args, "path"), "secret": s_arg(args, "secret") }),
        ),
        "replay_webhook" => act_simple(
            api,
            "/webhooks/replay",
            json!({
            "id": args.get("id").and_then(Value::as_u64).context("`id` is required")?, "site": need(args, "site")?, "path": s_arg(args, "path") }),
        ),
        "mock_add" => act_simple(
            api,
            "/mocks/record",
            json!({
            "name": need(args, "name")?, "url": need(args, "url")?, "method": s_arg(args, "method"), "path": s_arg(args, "path") }),
        ),
        "flags_set" => {
            let value = match args.get("value") {
                Some(v @ (Value::Bool(_) | Value::String(_))) => v.clone(),
                _ => bail!("`value` must be true, false or a string"),
            };
            act_simple(
                api,
                "/flags/set",
                json!({ "site": need(args, "site")?, "name": need(args, "name")?, "value": value, "branch": s_arg(args, "branch") }),
            )
        }
        "flags_unset" => act_simple(
            api,
            "/flags/unset",
            json!({ "site": need(args, "site")?, "name": need(args, "name")?, "branch": s_arg(args, "branch") }),
        ),
        "run_loadtest" => act_simple(
            api,
            "/loadtest/start",
            json!({
            "site": need(args, "site")?, "path": s_arg(args, "path").unwrap_or("/"),
            "duration": n_arg(args, "duration", 10, 30), "concurrency": n_arg(args, "concurrency", 8, 32) }),
        ),
        "run_audit" => {
            let v = api.act(
                "/lighthouse/run",
                json!({ "site": need(args, "site")?, "path": s_arg(args, "path").unwrap_or("/") }),
            )?;
            Ok(finish(compact(&v, 400, 20, &["series"]), &["series"]))
        }
        "snapshot_create" => act_simple(
            api,
            "/snapshots/act",
            json!({
            "action": "create", "site": need(args, "site")?, "files": args.get("files").and_then(Value::as_bool).unwrap_or(false) }),
        ),
        "resolve_exception" => {
            let state = need(args, "state")?;
            if !["resolved", "ignored", "open"].contains(&state) {
                bail!("`state` must be resolved, ignored or open");
            }
            act_simple(
                api,
                "/exceptions/state",
                json!({ "id": need(args, "id")?, "state": state }),
            )
        }
        other => bail!("unknown tool `{other}`"),
    }
}

fn act_simple(api: &Api, path: &str, body: Value) -> Result<String> {
    let v = api.act(path, body)?;
    Ok(finish(compact(&v, 400, 20, &[]), &[]))
}

fn plain(api: &Api, path: &str, amax: usize, drop: &[&str]) -> Result<String> {
    Ok(finish(compact(&api.get(path)?, 400, amax, drop), drop))
}

// ------------------------------------------------------------------- shaped views

fn queries(api: &Api, args: &Value) -> Result<String> {
    let site = s_arg(args, "site");
    let limit = n_arg(args, "limit", 10, 50);
    let ring = api.ring()?;
    let mut routes: HashMap<(String, String), String> = HashMap::new();
    for p in ring.iter().filter(|p| p["type"] == "request") {
        let rid = p["request"].as_str().unwrap_or("").to_string();
        let route = format!(
            "{} {}",
            p["method"].as_str().unwrap_or("GET").to_uppercase(),
            p["route"].as_str().or(p["url"].as_str()).unwrap_or("")
        );
        routes.insert((p["site"].as_str().unwrap_or("").to_string(), rid), route);
    }
    let qs: Vec<&Value> = ring
        .iter()
        .filter(|p| p["type"] == "query" && site_eq(p, site))
        .collect();
    if qs.is_empty() {
        return Ok("No queries captured yet. The site's PHP debug package must be installed and the site visited; check get_requests or `paddock queries` to see whether anything is arriving.".into());
    }
    let ms = |q: &Value| q["time_ms"].as_f64().unwrap_or(0.0);
    let mut groups: BTreeMap<(String, String), Vec<&Value>> = BTreeMap::new();
    for q in &qs {
        groups
            .entry((
                q["site"].as_str().unwrap_or("").to_string(),
                q["request"].as_str().unwrap_or("").to_string(),
            ))
            .or_default()
            .push(q);
    }
    let mut ordered: Vec<_> = groups.into_iter().collect();
    ordered.sort_by_key(|(_, v)| {
        std::cmp::Reverse(
            v.iter()
                .filter_map(|q| q["received_at"].as_u64())
                .max()
                .unwrap_or(0),
        )
    });
    let requests: Vec<Value> = ordered
        .iter()
        .take(limit)
        .map(|((s, rid), v)| {
            let mut shapes: HashMap<String, (usize, f64)> = HashMap::new();
            for q in v {
                let sql = q["sql"].as_str().or(q["raw_sql"].as_str()).unwrap_or("");
                let shape = q["shape"].as_str().unwrap_or(sql).to_string();
                let e = shapes.entry(shape).or_default();
                e.0 += 1;
                e.1 += ms(q);
            }
            let mut dup: Vec<_> = shapes.into_iter().filter(|(_, (n, _))| *n > 1).collect();
            dup.sort_by(|a, b| b.1 .0.cmp(&a.1 .0));
            json!({
                "site": s, "request": if rid.is_empty() { "(no request id)" } else { rid },
                "route": routes.get(&(s.clone(), rid.clone())),
                "queries": v.len(), "total_ms": (v.iter().map(|q| ms(q)).sum::<f64>() * 10.0).round() / 10.0,
                "repeated": dup.iter().take(5).map(|(shape, (n, t))| json!({
                    "shape": trunc(shape, 240), "times": n, "total_ms": (t * 10.0).round() / 10.0, "likely_n_plus_one": *n >= 3 })).collect::<Vec<_>>(),
            })
        })
        .collect();
    let mut slow = qs.clone();
    slow.sort_by(|a, b| ms(b).total_cmp(&ms(a)));
    let slowest: Vec<Value> = slow
        .iter()
        .take(10)
        .map(|q| {
            json!({
                "ms": ms(q), "site": q["site"], "request": q["request"],
                "sql": trunc(q["sql"].as_str().or(q["raw_sql"].as_str()).unwrap_or(""), 300),
                "at": q["file"].as_str().map(|f| format!("{}:{}", f, q["line"])),
            })
        })
        .collect();
    Ok(finish(
        json!({ "queries_seen": qs.len(), "requests_total": ordered.len(), "requests": requests, "slowest": slowest }),
        &[],
    ))
}

fn exceptions(api: &Api, args: &Value) -> Result<String> {
    let (site, want, limit) = (
        s_arg(args, "site"),
        s_arg(args, "status").unwrap_or("open"),
        n_arg(args, "limit", 10, 50),
    );
    let all = api.get("/exceptions.json")?;
    let rows: Vec<&Value> = all
        .as_array()
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let hit: Vec<&Value> = rows
        .into_iter()
        .filter(|g| site_eq(g, site) && (want == "all" || g["status"] == want))
        .collect();
    let groups: Vec<Value> = hit
        .iter()
        .take(limit)
        .map(|g| {
            let frames: Vec<Value> = g["frames"].as_array().map(|f| f.iter().filter(|x| x["vendor"] != true).take(5).map(|x| json!(format!("{}:{} {}", x["file"].as_str().unwrap_or("?"), x["line"], trunc(x["call"].as_str().unwrap_or(""), 80)))).collect()).unwrap_or_default();
            json!({
                "id": g["id"], "site": g["site"], "level": g["level"], "class": g["class"], "message": trunc(g["message"].as_str().unwrap_or(""), 300),
                "count": g["count"], "first": g["first"], "last": g["last"], "status": g["status"],
                "location": g["location"], "app_frames": frames,
            })
        })
        .collect();
    if groups.is_empty() {
        return Ok(format!(
            "No {want} exception groups{}.",
            site.map(|s| format!(" for {s}")).unwrap_or_default()
        ));
    }
    Ok(finish(
        json!({ "matching": hit.len(), "shown": groups.len(), "groups": groups }),
        &[],
    ))
}

fn requests(api: &Api, args: &Value) -> Result<String> {
    let site = s_arg(args, "site").map(str::to_lowercase);
    if let Some(id) = args.get("id").and_then(Value::as_u64) {
        let site = site.context("`site` is required with `id`")?;
        let v = api.get(&format!(
            "/requests.json{}",
            qs(&[("id", Some(&id.to_string())), ("site", Some(&site))])
        ))?;
        return Ok(finish(compact(&v, 2000, 30, &[]), &[]));
    }
    let v = api.get(&format!(
        "/requests.json{}",
        qs(&[("site", site.as_deref())])
    ))?;
    let limit = n_arg(args, "limit", 30, 100);
    let rows = v["rows"].as_array().cloned().unwrap_or_default();
    let shown: Vec<Value> = rows.iter().take(limit).cloned().collect();
    Ok(finish(
        compact(
            &json!({ "sites": v["sites"], "total": rows.len(), "rows": shown, "note": if rows.is_empty() { "No captured requests. Capture is per site: turn it on with `paddock requests on <site>`." } else { "" } }),
            300,
            100,
            &[],
        ),
        &[],
    ))
}

fn timeline(api: &Api, args: &Value) -> Result<String> {
    let want = s_arg(args, "request").unwrap_or("latest");
    let list = api.get("/timeline.json")?;
    let reqs = list["requests"].as_array().cloned().unwrap_or_default();
    if reqs.is_empty() {
        return Ok("No requests in the timeline yet. Visit a site with the PHP debug package, or turn on request capture.".into());
    }
    if want == "list" {
        return Ok(finish(
            json!({ "requests": reqs.iter().take(20).collect::<Vec<_>>() }),
            &[],
        ));
    }
    let pick = if want == "latest" {
        reqs.first()
    } else {
        reqs.iter()
            .find(|r| r["key"] == want || r["request_id"] == want || r["capture_id"] == want)
    };
    let Some(pick) = pick else {
        bail!("no request `{want}` in the timeline (try request: \"list\")")
    };
    let key = pick["key"].as_str().context("timeline row without a key")?;
    let d = api.get(&format!("/timeline.json{}", qs(&[("key", Some(key))])))?;
    let items: Vec<Value> = d["items"].as_array().map(|a| a.iter().take(120).map(|i| json!({
        "kind": i["kind"], "off_ms": i["off_ms"], "dur_ms": i["dur_ms"], "title": trunc(i["title"].as_str().unwrap_or(""), 220),
        "sub": trunc(i["sub"].as_str().unwrap_or(""), 160), "duplicate": i["dup"] })).collect()).unwrap_or_default();
    let total = d["items"].as_array().map_or(0, Vec::len);
    let mut out = json!({ "request": { "key": d["key"], "site": d["site"], "method": d["method"], "path": d["path"], "status": d["status"],
        "dur_ms": d["dur_ms"], "request_id": d["request_id"], "counts": d["counts"] }, "items": items });
    if total > 120 {
        out["items_omitted"] = json!(total - 120);
    }
    Ok(finish(out, &[]))
}

fn traces(api: &Api, args: &Value) -> Result<String> {
    if let Some(t) = s_arg(args, "trace") {
        let v = api.get(&format!("/traces.json{}", qs(&[("trace", Some(t))])))?;
        return Ok(finish(compact(&v, 300, 60, &[]), &[]));
    }
    if let Some(e) = args.get("event").and_then(Value::as_u64) {
        return Ok(finish(
            compact(&api.get(&format!("/traces.json?event={e}"))?, 500, 30, &[]),
            &[],
        ));
    }
    let v = api.get("/traces.json")?;
    let n = n_arg(args, "limit", 15, 50);
    Ok(finish(
        compact(
            &json!({ "traces": v["traces"], "events": v["events"], "otlp": v["otlp"], "dsn": v["dsn"] }),
            300,
            n,
            &[],
        ),
        &[],
    ))
}

fn webhooks(api: &Api, args: &Value) -> Result<String> {
    if let Some(id) = args.get("id").and_then(Value::as_u64) {
        let v = api.get(&format!("/webhooks.json?id={id}"))?;
        return Ok(finish(compact(&v, 20_000, 60, &[]), &[]));
    }
    let v = api.get(&format!(
        "/webhooks.json{}",
        qs(&[("hook", s_arg(args, "hook")), ("q", s_arg(args, "q"))])
    ))?;
    let n = n_arg(args, "limit", 20, 100);
    let total = v.as_array().map_or(0, Vec::len);
    Ok(finish(
        json!({ "total": total, "captures": compact(&v, 200, n, &[]) }),
        &[],
    ))
}

fn mocks(api: &Api) -> Result<String> {
    let v = api.get("/mocks.json")?;
    let rows: Vec<Value> = v
        .as_array()
        .map(|a| {
            a.iter()
                .map(|m| {
                    let mut m = compact(m, 300, 30, &["series"]);
                    if let Some(log) = m["log"].as_array_mut() {
                        log.truncate(10);
                    }
                    m
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(finish(json!({ "mocks": rows }), &[]))
}

fn snapshots(api: &Api, args: &Value) -> Result<String> {
    let v = api.get("/snapshots.json")?;
    let site = s_arg(args, "site");
    let rows: Vec<Value> = v["rows"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|r| site_eq(r, site))
                .take(50)
                .map(|r| compact(r, 200, 5, &["entries"]))
                .collect()
        })
        .unwrap_or_default();
    Ok(finish(json!({ "total": v["total"], "rows": rows }), &[]))
}

fn lighthouse(api: &Api, args: &Value) -> Result<String> {
    let v = api.get("/lighthouse.json")?;
    let mut out = compact(&v, 300, 15, &["series", "full"]);
    if let (Some(site), Some(o)) = (s_arg(args, "site"), out.as_object_mut()) {
        for (_, val) in o.iter_mut() {
            if let Some(a) = val.as_array_mut() {
                a.retain(|r| !r["site"].is_string() || site_eq(r, Some(site)));
            }
        }
    }
    Ok(finish(out, &[]))
}

fn frontend(api: &Api, args: &Value) -> Result<String> {
    let list = api.get("/frontend.json")?;
    let mut out = json!({ "dev_servers": compact(&list, 400, 15, &[]) });
    if let Some(site) = s_arg(args, "site") {
        let b = api.get(&format!(
            "/frontend/bundle.json{}",
            qs(&[("site", Some(&site.to_lowercase()))])
        ))?;
        out["bundle"] = compact(&b, 200, 15, &[]);
    }
    Ok(finish(out, &[]))
}

fn log_source(api: &Api, args: &Value) -> Result<String> {
    let src = need(args, "source")?;
    let n = n_arg(args, "lines", 100, 500);
    let v = api.get(&format!("/logs/tail.json{}", qs(&[("source", Some(src))])))?;
    let lines = v["lines"].as_array().cloned().unwrap_or_default();
    let tail: Vec<Value> = lines[lines.len().saturating_sub(n)..]
        .iter()
        .map(|l| json!({ "ts": l["ts"], "level": l["level"], "text": trunc(l["text"].as_str().unwrap_or(""), 600) }))
        .collect();
    if tail.is_empty() {
        return Ok("(log is empty)".into());
    }
    Ok(finish(
        json!({ "source": src, "shown": tail.len(), "lines": tail }),
        &[],
    ))
}

fn storage(api: &Api, args: &Value) -> Result<String> {
    let port = args
        .get("port")
        .and_then(Value::as_u64)
        .map(|p| p.to_string());
    let Some(port) = port else {
        let v = api.get("/storage/instances.json")?;
        let rows: Vec<Value> = v["instances"].as_array().map(|a| a.iter().map(|i| json!({
            "name": i["name"], "engine": i["engine"], "port": i["port"], "console_port": i["console_port"] })).collect()).unwrap_or_default();
        return Ok(finish(json!({ "instances": rows }), &[]));
    };
    match s_arg(args, "bucket") {
        None => plain(api, &format!("/storage/buckets.json?port={port}"), 100, &[]),
        Some(b) => plain(
            api,
            &format!(
                "/storage/objects.json{}",
                qs(&[
                    ("port", Some(&port)),
                    ("bucket", Some(b)),
                    ("prefix", s_arg(args, "prefix"))
                ])
            ),
            100,
            &[],
        ),
    }
}

// ====================================================================== tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    const TOKEN: &str = "s3cr3t-token-0123456789abcdef";

    /// A fake daemon: answers by path prefix from fixtures and records what it was sent.
    struct Fake {
        port: u16,
        seen: Arc<Mutex<Vec<(String, String, String)>>>, // (request line, token header, body)
        _dir: std::path::PathBuf,
        token_path: PathBuf,
    }

    fn fixture(path: &str) -> Option<(u16, String)> {
        let p = path.split('?').next().unwrap();
        let ok = |v: Value| Some((200, v.to_string()));
        match p {
            "/dumps/stream" => {
                let mut lines = vec![
                    json!({"type":"request","site":"shop","request":"r1","method":"GET","url":"/orders","received_at":1000}),
                ];
                for i in 0..6 {
                    lines.push(json!({"type":"query","site":"shop","request":"r1","sql":"select * from users where id = ?","shape":"select * from users where id = ?","time_ms":1.5,"received_at":1001+i,"file":"/app/O.php","line":9}));
                }
                lines.push(json!({"type":"query","site":"shop","request":"r1","sql":format!("select {}", "x".repeat(900)),"time_ms":250.0,"received_at":1100}));
                lines.push(json!({"type":"query","site":"blog","request":"r9","sql":"select 1","time_ms":0.2,"received_at":2000}));
                Some((
                    200,
                    lines
                        .iter()
                        .map(|l| l.to_string())
                        .collect::<Vec<_>>()
                        .join("\n")
                        + "\n",
                ))
            }
            "/exceptions.json" => ok(json!([
                {"id":"a1","site":"shop","level":"ERROR","class":"RuntimeException","message":"Boom","count":3,"first":"t0","last":"t1","status":"open","location":"app/X.php:3","trace":"BIG".repeat(5000),
                 "frames":[{"file":"vendor/laravel/x.php","line":1,"call":"v()","vendor":true},{"file":"app/X.php","line":3,"call":"X->run()","vendor":false}]},
                {"id":"b2","site":"shop","class":"Old","message":"gone","count":1,"status":"resolved","frames":[]},
                {"id":"c3","site":"blog","class":"Other","message":"m","count":1,"status":"open","frames":[]}])),
            "/requests.json" => ok(
                json!({"sites":[{"name":"shop","on":true,"count":1}],"rows":[{"id":1,"site":"shop","method":"GET","target":"/","status":200}]}),
            ),
            "/timeline.json" => {
                if path.contains("key=") {
                    ok(
                        json!({"key":"shop|r|r1","site":"shop","method":"GET","path":"/orders","status":200,"dur_ms":40,"counts":{"query":7},"ai":"huge markdown","items":
                        (0..200).map(|i| json!({"kind":"query","off_ms":i,"dur_ms":1,"title":"select","sub":"","dup":false,"q":"x","page":"/queries"})).collect::<Vec<_>>()}),
                    )
                } else {
                    ok(
                        json!({"requests":[{"key":"shop|r|r1","site":"shop","path":"/orders","request_id":"r1","capture_id":null}]}),
                    )
                }
            }
            "/performance.json" | "/pulse.json" | "/loadtest.json" | "/processes.json"
            | "/flags.json" | "/lighthouse.json" | "/outbound.json" | "/cron.json"
            | "/logs/sources.json" => ok(
                json!({"rows": (0..100).map(|i| json!({"n": i, "authorization": "Bearer abc", "spark": [1,2,3]})).collect::<Vec<_>>(), "sources":[{"id":"daemon","label":"Daemon"}]}),
            ),
            "/traces.json" => ok(
                json!({"traces":[],"events":[],"ring":500,"otlp":"http://127.0.0.1:4318/v1/traces","dsn":"d"}),
            ),
            "/webhooks.json" => {
                if path.contains("id=") {
                    ok(
                        json!({"id":7,"hook":"stripe","headers":[["authorization","Bearer zzz"],["content-type","application/json"]],"body":"B".repeat(30_000)}),
                    )
                } else {
                    ok(
                        json!([{"id":7,"hook":"stripe","method":"POST","path":"/h/stripe","body_len":10}]),
                    )
                }
            }
            "/mocks.json" => ok(
                json!([{"name":"m","port":1,"routes":1,"log":(0..40).map(|i| json!({"i":i})).collect::<Vec<_>>(),"count":3}]),
            ),
            "/snapshots.json" => {
                ok(json!({"rows":[{"site":"shop","id":"s1"},{"site":"blog","id":"s2"}],"total":2}))
            }
            "/frontend.json" => ok(json!([{"site":"shop","status":"running"}])),
            "/frontend/bundle.json" => ok(json!({"assets":[]})),
            "/logs/tail.json" => ok(
                json!({"lines": (0..300).map(|i| json!({"ts":i,"level":"info","text":format!("line {i}")})).collect::<Vec<_>>(),"next":1}),
            ),
            "/storage/instances.json" => ok(
                json!({"instances":[{"name":"files","engine":"minio","port":9000,"console_port":9001,"env":{"AWS_SECRET_ACCESS_KEY":"hunter2"},"env_text":"AWS_SECRET..."}]}),
            ),
            "/storage/buckets.json" => ok(json!({"buckets":["uploads"]})),
            "/storage/objects.json" => ok(json!({"bucket":"uploads","listing":[]})),
            _ => None,
        }
    }

    impl Fake {
        fn start(token_path: Option<PathBuf>) -> Fake {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let s2 = seen.clone();
            std::thread::spawn(move || {
                for conn in l.incoming() {
                    let Ok(mut c) = conn else { break };
                    let mut buf = vec![0u8; 65536];
                    let n = c.read(&mut buf).unwrap_or(0);
                    let text = String::from_utf8_lossy(&buf[..n]).to_string();
                    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
                    let line = head.lines().next().unwrap_or("").to_string();
                    let tok = head
                        .lines()
                        .find_map(|h| h.strip_prefix("x-paddock-tinker: "))
                        .unwrap_or("")
                        .to_string();
                    let host_ok = head.contains(&format!("Host: 127.0.0.1:{port}"));
                    s2.lock()
                        .unwrap()
                        .push((line.clone(), tok.clone(), body.to_string()));
                    let path = line.split(' ').nth(1).unwrap_or("/");
                    let (code, out) = if !host_ok {
                        (403, "forbidden".to_string())
                    } else if line.starts_with("POST") {
                        if tok != TOKEN {
                            (403, "forbidden".to_string())
                        } else if path == "/mocks/record" {
                            (200, json!({"ok": false, "error": format!("name must be a-z, 0-9, `-` (echo {TOKEN})")}).to_string())
                        } else {
                            (200, json!({"ok": true, "echo": body}).to_string())
                        }
                    } else {
                        fixture(path).unwrap_or((404, "not found".into()))
                    };
                    let _ = write!(
                        c,
                        "HTTP/1.0 {code} X\r\ncontent-length: {}\r\n\r\n{out}",
                        out.len()
                    );
                }
            });
            let dir = std::env::temp_dir().join(format!("paddock-mcp-fake-{port}"));
            std::fs::create_dir_all(&dir).unwrap();
            let tp = token_path.unwrap_or_else(|| dir.join("tinker-token"));
            if !tp.exists() {
                std::fs::write(&tp, format!("{TOKEN}\n")).unwrap();
            }
            Fake {
                port,
                seen,
                _dir: dir,
                token_path: tp,
            }
        }
        fn api(&self) -> Api {
            Api {
                port: self.port,
                token_path: Some(self.token_path.clone()),
            }
        }
    }

    fn all_names() -> Vec<String> {
        read_tools()
            .iter()
            .chain(action_tools().iter())
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn every_read_tool_answers_bounded_json_or_text() {
        let f = Fake::start(None);
        let api = f.api();
        for t in read_tools() {
            let name = t["name"].as_str().unwrap();
            let args = match name {
                "read_log_source" => json!({"source": "daemon", "lines": 50}),
                "get_storage" => json!({"port": 9000, "bucket": "uploads"}),
                _ => json!({}),
            };
            let out = call(&api, name, &args).unwrap_or_else(|e| panic!("{name}: {e:#}"));
            assert!(out.len() <= SOFT_CAP, "{name} is {} bytes", out.len());
            assert!(
                !out.contains("hunter2") && !out.contains("Bearer abc") && !out.contains(TOKEN),
                "{name} leaked a secret"
            );
        }
    }

    #[test]
    fn queries_find_n_plus_one_and_slowest() {
        let f = Fake::start(None);
        let v: Value =
            serde_json::from_str(&call(&f.api(), "get_queries", &json!({"site": "shop"})).unwrap())
                .unwrap();
        assert_eq!(v["queries_seen"], 7, "the blog query is filtered out");
        let r = &v["requests"][0];
        assert_eq!(
            (r["queries"].as_u64(), r["route"].as_str()),
            (Some(7), Some("GET /orders"))
        );
        assert_eq!(r["repeated"][0]["times"], 6);
        assert_eq!(r["repeated"][0]["likely_n_plus_one"], true);
        assert_eq!(v["slowest"][0]["ms"], 250.0);
        assert!(
            v["slowest"][0]["sql"].as_str().unwrap().chars().count() <= 301,
            "long SQL is cut"
        );
    }

    #[test]
    fn exceptions_default_to_open_with_app_frames_only() {
        let f = Fake::start(None);
        let v: Value = serde_json::from_str(
            &call(&f.api(), "get_exceptions", &json!({"site": "shop"})).unwrap(),
        )
        .unwrap();
        assert_eq!(v["matching"], 1);
        let g = &v["groups"][0];
        assert_eq!(g["class"], "RuntimeException");
        assert_eq!(g["app_frames"].as_array().unwrap().len(), 1);
        assert!(g.get("trace").is_none(), "the raw trace is not forwarded");
        let all: Value = serde_json::from_str(
            &call(&f.api(), "get_exceptions", &json!({"status": "all"})).unwrap(),
        )
        .unwrap();
        assert_eq!(all["matching"], 3);
        assert!(call(&f.api(), "get_exceptions", &json!({"site": "nope"}))
            .unwrap()
            .starts_with("No open"));
    }

    #[test]
    fn timeline_picks_latest_and_caps_items() {
        let f = Fake::start(None);
        let v: Value =
            serde_json::from_str(&call(&f.api(), "get_timeline", &json!({})).unwrap()).unwrap();
        assert_eq!(v["items"].as_array().unwrap().len(), 120);
        assert_eq!(v["items_omitted"], 80);
        assert!(v.to_string().find("huge markdown").is_none());
        assert!(call(&f.api(), "get_timeline", &json!({"request": "r1"})).is_ok());
        assert!(call(&f.api(), "get_timeline", &json!({"request": "zzz"})).is_err());
    }

    #[test]
    fn feeds_are_capped_and_secrets_masked() {
        let f = Fake::start(None);
        let w = call(&f.api(), "get_webhooks", &json!({"id": 7})).unwrap();
        assert!(w.len() < 21_000, "body cut at 20 KB: {}", w.len());
        assert!(
            w.contains("***") && !w.contains("Bearer zzz"),
            "header values masked"
        );
        let m: Value =
            serde_json::from_str(&call(&f.api(), "get_mocks", &json!({})).unwrap()).unwrap();
        assert_eq!(m["mocks"][0]["log"].as_array().unwrap().len(), 10);
        let l: Value = serde_json::from_str(
            &call(
                &f.api(),
                "read_log_source",
                &json!({"source": "daemon", "lines": 20}),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(l["lines"].as_array().unwrap().len(), 20);
        assert_eq!(l["lines"][19]["text"], "line 299");
        let s = call(&f.api(), "get_storage", &json!({})).unwrap();
        assert!(s.contains("minio") && !s.contains("hunter2"));
        let snaps: Value = serde_json::from_str(
            &call(&f.api(), "list_snapshots", &json!({"site": "blog"})).unwrap(),
        )
        .unwrap();
        assert_eq!(snaps["rows"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn acting_tools_are_gated_by_the_flag_in_the_listing() {
        use crate::commands::mcp::McpOpts;
        let off = crate::commands::mcp::tool_names(&McpOpts::default());
        let on = crate::commands::mcp::tool_names(&McpOpts {
            allow_actions: true,
            ..Default::default()
        });
        for n in read_tools()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
        {
            assert!(off.contains(&n) && on.contains(&n), "{n}");
        }
        for n in action_tools()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
        {
            assert!(
                !off.contains(&n),
                "{n} must be hidden without --allow-actions"
            );
            assert!(on.contains(&n), "{n}");
        }
        assert_eq!(action_tools().len(), 9);
        assert!(action_tools()
            .iter()
            .all(|t| t["annotations"]["readOnlyHint"] == false));
        assert!(read_tools()
            .iter()
            .all(|t| t["annotations"]["readOnlyHint"] == true));
        assert_eq!(all_names().len(), read_tools().len() + 9);
    }

    #[test]
    fn acting_calls_send_the_token_but_never_print_it() {
        let f = Fake::start(None);
        let api = f.api();
        let out = call(
            &api,
            "flags_set",
            &json!({"site": "shop", "name": "beta", "value": true}),
        )
        .unwrap();
        assert!(!out.contains(TOKEN));
        let out = call(
            &api,
            "run_loadtest",
            &json!({"site": "shop", "duration": 999, "concurrency": 999}),
        )
        .unwrap();
        assert!(!out.contains(TOKEN));
        let sent = f
            .seen
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(l, _, _)| l.contains("/loadtest/start"))
            .cloned()
            .unwrap();
        let (line, tok, body) = &sent;
        assert!(line.starts_with("POST") && tok == TOKEN);
        let b: Value = serde_json::from_str(body).unwrap();
        assert_eq!(
            (b["duration"].as_u64(), b["concurrency"].as_u64()),
            (Some(30), Some(32)),
            "caps enforced client-side"
        );
        // A daemon error that echoes the token is scrubbed before it reaches the model.
        let err = format!(
            "{:#}",
            call(
                &api,
                "mock_add",
                &json!({"name": "BAD NAME", "url": "http://x.test/"})
            )
            .unwrap_err()
        );
        assert!(!err.contains(TOKEN) && err.contains("[redacted]"), "{err}");
        // Reads send no token.
        call(&api, "get_flags", &json!({})).unwrap();
        let seen = f.seen.lock().unwrap();
        assert!(seen
            .iter()
            .filter(|(l, _, _)| l.starts_with("GET"))
            .all(|(_, t, _)| t.is_empty()));
    }

    #[test]
    fn a_wrong_or_missing_token_is_a_clear_error_without_leaking() {
        let f = Fake::start(None);
        std::fs::write(&f.token_path, "wrong-token-value\n").unwrap();
        let e = format!(
            "{:#}",
            call(&f.api(), "flags_unset", &json!({"site": "s", "name": "n"})).unwrap_err()
        );
        assert!(
            e.contains("token was rejected") && !e.contains("wrong-token-value"),
            "{e}"
        );
        let api = Api {
            port: f.port,
            token_path: Some(PathBuf::from("/nonexistent/tinker-token")),
        };
        let e = format!(
            "{:#}",
            call(&api, "flags_unset", &json!({"site": "s", "name": "n"})).unwrap_err()
        );
        assert!(e.contains("token file"), "{e}");
    }

    #[test]
    fn query_values_keep_tilde_but_escape_the_rest() {
        assert_eq!(
            qs(&[
                ("key", Some("demo~r1.a-b_c")),
                ("q", Some("a b&c")),
                ("x", None)
            ]),
            "?key=demo~r1.a-b_c&q=a%20b%26c"
        );
        assert_eq!(qs(&[("x", None)]), "");
    }

    #[test]
    fn acting_args_are_validated() {
        let f = Fake::start(None);
        assert!(call(
            &f.api(),
            "flags_set",
            &json!({"site": "s", "name": "n", "value": 5})
        )
        .is_err());
        assert!(call(
            &f.api(),
            "resolve_exception",
            &json!({"id": "a", "state": "deleted"})
        )
        .is_err());
        assert!(call(&f.api(), "trigger_webhook", &json!({"site": "s"})).is_err());
    }

    #[test]
    fn daemon_down_is_a_clear_error_not_a_crash() {
        // Bind then drop to get a port nothing listens on.
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let api = Api {
            port,
            token_path: None,
        };
        for name in [
            "get_queries",
            "get_exceptions",
            "get_timeline",
            "list_log_sources",
            "get_storage",
        ] {
            let e = format!("{:#}", call(&api, name, &json!({})).unwrap_err());
            assert!(
                e.contains("isn't answering") && e.contains("daemon"),
                "{name}: {e}"
            );
        }
    }

    #[test]
    fn every_tool_has_a_prompt_worthy_description() {
        for t in read_tools().iter().chain(action_tools().iter()) {
            let d = t["description"].as_str().unwrap();
            assert!(d.len() > 60, "{} needs a real description", t["name"]);
            assert_eq!(t["inputSchema"]["type"], "object");
        }
        for t in action_tools() {
            assert!(
                t["description"].as_str().unwrap().contains("Changes state")
                    || t["description"]
                        .as_str()
                        .unwrap()
                        .contains("Changes state:"),
                "{}",
                t["name"]
            );
        }
    }
}
