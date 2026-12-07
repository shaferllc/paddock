//! Traces + Sentry-compatible events, kept in memory only.
//!
//! * **Ingest** — its own loopback listener (default 127.0.0.1:4318, the OTLP/HTTP
//!   default; `PADDOCK_TRACES_PORT`):
//!   - `POST /v1/traces`: OTLP/HTTP JSON or protobuf (small hand-written wire
//!     decoder, no dependency); protobuf is answered with an empty protobuf body.
//!     gzip is refused (415): flate2 is not a dependency.
//!   - `POST /api/<id>/envelope/`: a Sentry envelope, so an app can set its DSN to
//!     `http://key@127.0.0.1:4318/1`. Error events and transactions are kept;
//!     every other item type is ignored. gzip bodies are refused (415).
//!   Requests over 1 MB are refused, and a non-loopback `Host` is a 403 (DNS
//!   rebinding). If the port is taken the daemon logs and skips it.
//! * **Viewer** — `GET /traces`, `GET /traces.json[?trace=ID|event=N]` on the dumps
//!   listener; `POST /traces/clear` needs the access token.
//!
//! Memory: a ring of 500 spans and a ring of 500 events, every string, attribute
//! list, frame list and breadcrumb list clamped.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

use crate::dumps::DumpsBody;

pub const DEFAULT_PORT: u16 = 4318;
pub const PAGE: &str = include_str!("traces.html");

pub const MAX_BODY: usize = 1024 * 1024;
const RING: usize = 500;
const MAX_ATTRS: usize = 32;
const MAX_STR: usize = 512;
const MAX_FRAMES: usize = 50;
const MAX_EXC: usize = 4;
const MAX_CRUMBS: usize = 50;
const MAX_TAGS: usize = 50;
const MAX_TX_SPANS: usize = 100;
const MAX_CONNS: usize = 64;
const CONN_TIMEOUT: Duration = Duration::from_secs(20);

pub fn port() -> u16 {
    paddock_core::env::var("PADDOCK_TRACES_PORT")
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_PORT)
}

fn clamp(s: &str) -> String {
    if s.len() <= MAX_STR {
        return s.to_string();
    }
    let mut end = MAX_STR;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---- model -------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub trace_id: String,
    pub span_id: String,
    pub parent: String,
    pub name: String,
    pub service: String,
    pub start_ns: u64,
    pub end_ns: u64,
    pub error: bool,
    pub status: String,
    pub attrs: Vec<(String, String)>,
    /// Normalised environment (`local` unless the exporter or the ingest token says otherwise).
    pub environment: String,
}

#[derive(Default)]
pub struct Store {
    spans: VecDeque<Span>,
    events: VecDeque<Value>,
    next_event: u64,
}

impl Store {
    pub fn add_spans(&mut self, spans: Vec<Span>) {
        for s in spans {
            self.spans.push_back(s);
            while self.spans.len() > RING {
                self.spans.pop_front();
            }
        }
    }

    /// Store an event, stamping it with a local id (the viewer's handle for it).
    pub fn add_event(&mut self, mut ev: Value) {
        self.next_event += 1;
        ev["id"] = json!(self.next_event);
        ev["received_ms"] = json!(now_ms());
        self.events.push_back(ev);
        while self.events.len() > RING {
            self.events.pop_front();
        }
    }

    /// Traces newest first: spans grouped by trace id.
    pub fn traces(&self) -> Vec<Value> {
        let mut by: HashMap<&str, Vec<&Span>> = HashMap::new();
        for s in &self.spans {
            by.entry(&s.trace_id).or_default().push(s);
        }
        let mut out: Vec<(u64, Value)> = by
            .into_iter()
            .map(|(id, spans)| {
                let start = spans.iter().map(|s| s.start_ns).min().unwrap_or(0);
                let end = spans.iter().map(|s| s.end_ns).max().unwrap_or(0);
                // The root is the span whose parent isn't in this trace (earliest wins).
                let ids: Vec<&str> = spans.iter().map(|s| s.span_id.as_str()).collect();
                let root = spans
                    .iter()
                    .filter(|s| s.parent.is_empty() || !ids.contains(&s.parent.as_str()))
                    .min_by_key(|s| s.start_ns)
                    .or(spans.first())
                    .unwrap();
                let mut services: Vec<&str> = spans.iter().map(|s| s.service.as_str()).collect();
                services.sort();
                services.dedup();
                (
                    start,
                    json!({"trace_id": id, "name": root.name, "service": root.service, "services": services,
                        "environment": root.environment, "spans": spans.len(), "errors": spans.iter().filter(|s| s.error).count(),
                        "start_ms": start / 1_000_000, "duration_ms": end.saturating_sub(start) as f64 / 1e6}),
                )
            })
            .collect();
        out.sort_by_key(|(start, _)| std::cmp::Reverse(*start));
        out.into_iter().take(200).map(|(_, v)| v).collect()
    }

    pub fn trace(&self, id: &str) -> Vec<Value> {
        let mut spans: Vec<&Span> = self.spans.iter().filter(|s| s.trace_id == id).collect();
        spans.sort_by_key(|s| s.start_ns);
        spans
            .into_iter()
            .map(|s| {
                json!({"span_id": s.span_id, "parent": s.parent, "name": s.name, "service": s.service, "environment": s.environment,
                    "start_ns": s.start_ns, "end_ns": s.end_ns, "error": s.error, "status": s.status,
                    "attrs": s.attrs})
            })
            .collect()
    }

    /// One-line summaries, newest first.
    pub fn event_list(&self) -> Vec<Value> {
        self.events
            .iter()
            .rev()
            .map(|e| {
                json!({"id": e["id"], "kind": e["kind"], "level": e["level"], "title": e["title"], "message": e["message"],
                    "transaction": e["transaction"], "environment": e["environment"], "platform": e["platform"], "received_ms": e["received_ms"],
                    "duration_ms": e["duration_ms"], "trace_id": e["trace_id"]})
            })
            .collect()
    }

    pub fn event(&self, id: u64) -> Option<Value> {
        self.events
            .iter()
            .find(|e| e["id"].as_u64() == Some(id))
            .cloned()
    }

    pub fn clear(&mut self) {
        self.spans.clear();
        self.events.clear();
    }
}

fn store() -> &'static Mutex<Store> {
    static S: OnceLock<Mutex<Store>> = OnceLock::new();
    S.get_or_init(Default::default)
}

// ---- OTLP/JSON ---------------------------------------------------------------------

/// An OTLP `AnyValue` as display text.
fn any_value(v: &Value) -> String {
    for k in ["stringValue", "intValue", "doubleValue", "boolValue"] {
        if let Some(x) = v.get(k) {
            return clamp(&match x {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            });
        }
    }
    clamp(&v.to_string())
}

fn attr_list(v: &Value) -> Vec<(String, String)> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|kv| Some((clamp(kv["key"].as_str()?), any_value(&kv["value"]))))
                .take(MAX_ATTRS)
                .collect()
        })
        .unwrap_or_default()
}

/// Nanosecond timestamps arrive as strings (proto3 JSON uint64) or numbers.
fn nanos(v: &Value) -> u64 {
    v.as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| v.as_u64())
        .unwrap_or(0)
}

/// `status.code` is `2`, `"STATUS_CODE_ERROR"` or `"ERROR"` for an error.
fn is_error(code: &Value) -> bool {
    code.as_u64() == Some(2) || code.as_str().is_some_and(|s| s.ends_with("ERROR"))
}

/// Parse an `ExportTraceServiceRequest` JSON body into spans.
pub fn parse_otlp(body: &[u8]) -> Result<Vec<Span>, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("invalid JSON: {e}"))?;
    parse_otlp_value(&v)
}

fn parse_otlp_value(v: &Value) -> Result<Vec<Span>, String> {
    let rs = v["resourceSpans"]
        .as_array()
        .ok_or("missing resourceSpans")?;
    let mut out = Vec::new();
    for r in rs {
        let res = attr_list(&r["resource"]["attributes"]);
        let environment = paddock_core::ingest::normalize_env(
            res.iter()
                .find(|(k, _)| k == "deployment.environment.name")
                .or_else(|| res.iter().find(|(k, _)| k == "deployment.environment"))
                .map_or("", |(_, v)| v.as_str()),
        );
        let service = res
            .iter()
            .find(|(k, _)| k == "service.name")
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| "unknown".into());
        // Newer exporters say `scopeSpans`, older ones `instrumentationLibrarySpans`.
        for scope in r["scopeSpans"]
            .as_array()
            .into_iter()
            .chain(r["instrumentationLibrarySpans"].as_array())
            .flatten()
        {
            for s in scope["spans"].as_array().into_iter().flatten() {
                let (Some(trace_id), Some(span_id)) = (s["traceId"].as_str(), s["spanId"].as_str())
                else {
                    continue;
                };
                let start = nanos(&s["startTimeUnixNano"]);
                let end = nanos(&s["endTimeUnixNano"]).max(start);
                let error = is_error(&s["status"]["code"]);
                let mut attrs = attr_list(&s["attributes"]);
                attrs.extend(
                    res.iter()
                        .filter(|(k, _)| k != "service.name")
                        .take(MAX_ATTRS.saturating_sub(attrs.len()))
                        .cloned(),
                );
                out.push(Span {
                    trace_id: clamp(trace_id),
                    span_id: clamp(span_id),
                    parent: clamp(s["parentSpanId"].as_str().unwrap_or("")),
                    name: clamp(s["name"].as_str().unwrap_or("(unnamed)")),
                    service: service.clone(),
                    start_ns: start,
                    end_ns: end,
                    error,
                    status: clamp(s["status"]["message"].as_str().unwrap_or("")),
                    attrs,
                    environment: environment.clone(),
                });
            }
        }
    }
    Ok(out)
}

// ---- OTLP/protobuf -----------------------------------------------------------------

/// One decoded protobuf field.
enum Pb<'a> {
    Num(u64), // varint, fixed32 or fixed64
    Bytes(&'a [u8]),
}

/// Walk a message's fields. Errors on truncation or an unknown wire type.
fn pb_fields(mut b: &[u8]) -> Result<Vec<(u32, Pb<'_>)>, String> {
    fn varint(b: &mut &[u8]) -> Result<u64, String> {
        let mut v = 0u64;
        for i in 0..10 {
            let (&c, rest) = b.split_first().ok_or("truncated protobuf")?;
            *b = rest;
            v |= ((c & 0x7f) as u64) << (7 * i);
            if c & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err("bad varint".into())
    }
    fn take<'a>(b: &mut &'a [u8], n: usize) -> Result<&'a [u8], String> {
        if n > b.len() {
            return Err("truncated protobuf".into());
        }
        let (h, t) = b.split_at(n);
        *b = t;
        Ok(h)
    }
    let mut out = Vec::new();
    while !b.is_empty() {
        let tag = varint(&mut b)?;
        let f = (tag >> 3) as u32;
        out.push((
            f,
            match tag & 7 {
                0 => Pb::Num(varint(&mut b)?),
                1 => Pb::Num(u64::from_le_bytes(take(&mut b, 8)?.try_into().unwrap())),
                2 => {
                    let n = varint(&mut b)?;
                    Pb::Bytes(take(&mut b, usize::try_from(n).map_err(|_| "bad length")?)?)
                }
                5 => Pb::Num(u32::from_le_bytes(take(&mut b, 4)?.try_into().unwrap()) as u64),
                w => return Err(format!("unsupported protobuf wire type {w}")),
            },
        ));
    }
    Ok(out)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn pb_str(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn pb_any(b: &[u8]) -> Result<Value, String> {
    let mut v = json!({});
    for (f, x) in pb_fields(b)? {
        match (f, x) {
            (1, Pb::Bytes(s)) => v["stringValue"] = json!(pb_str(s)),
            (2, Pb::Num(n)) => v["boolValue"] = json!(n != 0),
            (3, Pb::Num(n)) => v["intValue"] = json!((n as i64).to_string()),
            (4, Pb::Num(n)) => v["doubleValue"] = json!(f64::from_bits(n)),
            _ => {} // arrays, kvlists, bytes: not shown
        }
    }
    Ok(v)
}

fn pb_attrs(b: &[u8], into: &mut Vec<Value>) -> Result<(), String> {
    if into.len() >= MAX_ATTRS {
        return Ok(()); // bound allocation while decoding, not after
    }
    let (mut key, mut val) = (String::new(), json!({}));
    for (f, x) in pb_fields(b)? {
        match (f, x) {
            (1, Pb::Bytes(k)) => key = pb_str(k),
            (2, Pb::Bytes(a)) => val = pb_any(a)?,
            _ => {}
        }
    }
    into.push(json!({"key": key, "value": val}));
    Ok(())
}

/// Decode an `ExportTraceServiceRequest` into the OTLP/JSON shape `parse_otlp_value` reads.
pub fn pb_to_json(body: &[u8]) -> Result<Value, String> {
    let (mut rspans, mut total) = (Vec::new(), 0usize);
    for (f, x) in pb_fields(body)? {
        let (1, Pb::Bytes(rs)) = (f, x) else { continue };
        let (mut res_attrs, mut spans) = (Vec::new(), Vec::new());
        for (f, x) in pb_fields(rs)? {
            match (f, x) {
                (1, Pb::Bytes(r)) => {
                    for (f, x) in pb_fields(r)? {
                        if let (1, Pb::Bytes(kv)) = (f, x) {
                            pb_attrs(kv, &mut res_attrs)?;
                        }
                    }
                }
                (2, Pb::Bytes(ss)) => {
                    for (f, x) in pb_fields(ss)? {
                        let (2, Pb::Bytes(sp)) = (f, x) else { continue };
                        total += 1;
                        if total > RING {
                            break; // the store keeps RING spans anyway
                        }
                        let mut s = json!({});
                        let mut attrs = Vec::new();
                        for (f, x) in pb_fields(sp)? {
                            match (f, x) {
                                (1, Pb::Bytes(b)) => s["traceId"] = json!(hex(b)),
                                (2, Pb::Bytes(b)) => s["spanId"] = json!(hex(b)),
                                (4, Pb::Bytes(b)) => s["parentSpanId"] = json!(hex(b)),
                                (5, Pb::Bytes(b)) => s["name"] = json!(pb_str(b)),
                                (6, Pb::Num(n)) => s["kind"] = json!(n),
                                (7, Pb::Num(n)) => s["startTimeUnixNano"] = json!(n.to_string()),
                                (8, Pb::Num(n)) => s["endTimeUnixNano"] = json!(n.to_string()),
                                (9, Pb::Bytes(kv)) => pb_attrs(kv, &mut attrs)?,
                                (15, Pb::Bytes(st)) => {
                                    for (f, x) in pb_fields(st)? {
                                        match (f, x) {
                                            (2, Pb::Bytes(m)) => {
                                                s["status"]["message"] = json!(pb_str(m))
                                            }
                                            (3, Pb::Num(c)) => s["status"]["code"] = json!(c),
                                            _ => {}
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        s["attributes"] = Value::Array(attrs);
                        spans.push(s);
                    }
                }
                _ => {}
            }
        }
        rspans
            .push(json!({"resource": {"attributes": res_attrs}, "scopeSpans": [{"spans": spans}]}));
    }
    Ok(json!({"resourceSpans": rspans}))
}

// ---- Sentry envelopes --------------------------------------------------------------

/// Split an envelope into `(item type, payload)` pairs. Line 1 is the envelope
/// header; each item is a header line followed by `length` bytes (or, without a
/// length, everything up to the next newline).
pub fn parse_envelope(body: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let line_end = |b: &[u8]| b.iter().position(|&c| c == b'\n').unwrap_or(b.len());
    let n = line_end(body);
    serde_json::from_slice::<Value>(&body[..n]).map_err(|e| format!("bad envelope header: {e}"))?;
    let mut rest = body.get(n + 1..).unwrap_or(&[]);
    let mut items = Vec::new();
    while !rest.is_empty() {
        let n = line_end(rest);
        if rest[..n].iter().all(u8::is_ascii_whitespace) {
            rest = rest.get(n + 1..).unwrap_or(&[]);
            continue;
        }
        let h: Value =
            serde_json::from_slice(&rest[..n]).map_err(|e| format!("bad item header: {e}"))?;
        rest = rest.get(n + 1..).unwrap_or(&[]);
        let len = match h["length"].as_u64() {
            Some(l) => {
                let l = l as usize;
                if l > rest.len() {
                    return Err("item length runs past the end of the envelope".into());
                }
                l
            }
            None => line_end(rest),
        };
        items.push((
            h["type"].as_str().unwrap_or("").to_string(),
            rest[..len].to_vec(),
        ));
        rest = rest.get(len + 1..).unwrap_or(&[]);
    }
    Ok(items)
}

/// Sentry timestamps are float seconds or an RFC 3339 string; returns nanoseconds.
fn sentry_ts(v: &Value) -> u64 {
    if let Some(f) = v.as_f64() {
        return (f * 1e9) as u64;
    }
    v.as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp_nanos_opt().unwrap_or(0).max(0) as u64)
        .unwrap_or(0)
}

fn sentry_map(v: &Value) -> Vec<(String, String)> {
    let s = |x: &Value| {
        x.as_str()
            .map(clamp)
            .unwrap_or_else(|| clamp(&x.to_string()))
    };
    match v {
        Value::Object(m) => m
            .iter()
            .filter(|(_, x)| !x.is_null())
            .take(MAX_TAGS)
            .map(|(k, x)| (clamp(k), s(x)))
            .collect(),
        Value::Array(a) => a
            .iter()
            .filter_map(|p| Some((s(p.get(0)?), s(p.get(1)?))))
            .take(MAX_TAGS)
            .collect(),
        _ => vec![],
    }
}

/// Turn a Sentry event payload into the stored/shown shape. `None` for
/// something that isn't an object.
pub fn parse_event(p: &[u8], transaction: bool) -> Option<Value> {
    let v: Value = serde_json::from_slice(p).ok().filter(Value::is_object)?;
    let text = |x: &Value| x.as_str().map(clamp).unwrap_or_default();
    // `exception` is `{values:[…]}` or a bare list.
    let exc_vals = v["exception"]["values"]
        .as_array()
        .or(v["exception"].as_array());
    let exceptions: Vec<Value> = exc_vals
        .into_iter()
        .flatten()
        .take(MAX_EXC)
        .map(|e| {
            let fr = e["stacktrace"]["frames"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            // Frames run oldest to newest; keep the newest and show them newest first.
            let frames: Vec<Value> = fr
                .iter()
                .rev()
                .take(MAX_FRAMES)
                .map(|f| {
                    // sentry-go and sentry-rust omit `in_app`, `lineno` or `function` on some frames.
                    let file = text(if f["filename"].is_null() {
                        &f["abs_path"]
                    } else {
                        &f["filename"]
                    });
                    let func = if f["function"].is_string() {
                        text(&f["function"])
                    } else {
                        text(&f["symbol"])
                    };
                    let in_app = f["in_app"]
                        .as_bool()
                        .unwrap_or_else(|| !crate::langtrace::vendor_path(&file));
                    let line = f["lineno"]
                        .as_u64()
                        .or_else(|| f["lineno"].as_f64().map(|n| n.max(0.0) as u64))
                        .unwrap_or(0);
                    json!({"file": file, "line": line, "func": func, "in_app": in_app})
                })
                .collect();
            json!({"type": text(&e["type"]), "value": text(&e["value"]), "frames": frames})
        })
        .collect();
    let crumbs: Vec<Value> = v["breadcrumbs"]["values"]
        .as_array()
        .or(v["breadcrumbs"].as_array())
        .into_iter()
        .flatten()
        .rev()
        .take(MAX_CRUMBS)
        .map(|b| json!({"ts_ms": sentry_ts(&b["timestamp"]) / 1_000_000, "category": text(&b["category"]), "level": text(&b["level"]),
            "message": text(&b["message"]), "type": text(&b["type"])}))
        .collect();
    let message = if v["message"].is_string() {
        text(&v["message"])
    } else if v["logentry"]["formatted"].is_string() {
        text(&v["logentry"]["formatted"])
    } else {
        text(&v["logentry"]["message"])
    };
    let (start, end) = (sentry_ts(&v["start_timestamp"]), sentry_ts(&v["timestamp"]));
    let level = if transaction {
        "info".to_string()
    } else {
        v["level"]
            .as_str()
            .map(clamp)
            .unwrap_or_else(|| "error".into())
    };
    let title = match exceptions.first() {
        Some(e) if !transaction => format!(
            "{}: {}",
            e["type"].as_str().unwrap_or(""),
            e["value"].as_str().unwrap_or("")
        ),
        _ if transaction => text(&v["transaction"]),
        _ => message.clone(),
    };
    let tags = sentry_map(&v["tags"]);
    let server = text(&v["server_name"]);
    let ctx = &v["contexts"]["trace"];
    let mut spans = Vec::new();
    if transaction {
        let svc = if server.is_empty() {
            "sentry".to_string()
        } else {
            server.clone()
        };
        let trace_id = text(&ctx["trace_id"]);
        if !trace_id.is_empty() {
            spans.push(json!({"span_id": text(&ctx["span_id"]), "parent": text(&ctx["parent_span_id"]), "name": text(&v["transaction"]), "service": svc,
                "start_ns": start, "end_ns": end.max(start), "error": false, "status": text(&ctx["status"]), "attrs": sentry_map(&json!({"op": ctx["op"]}))}));
            for s in v["spans"]
                .as_array()
                .into_iter()
                .flatten()
                .take(MAX_TX_SPANS)
            {
                let (st, en) = (sentry_ts(&s["start_timestamp"]), sentry_ts(&s["timestamp"]));
                let name = [text(&s["op"]), text(&s["description"])]
                    .iter()
                    .filter(|x| !x.is_empty())
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" ");
                spans.push(json!({"span_id": text(&s["span_id"]), "parent": text(&s["parent_span_id"]), "name": name, "service": svc,
                    "start_ns": st, "end_ns": en.max(st), "error": s["status"].as_str().is_some_and(|x| x != "ok"), "status": text(&s["status"]),
                    "attrs": sentry_map(&s["data"])}));
            }
        }
    }
    Some(json!({
        "kind": if transaction { "transaction" } else { "error" },
        "event_id": text(&v["event_id"]), "level": level, "title": title, "message": message,
        "platform": text(&v["platform"]), "environment": paddock_core::ingest::normalize_env(v["environment"].as_str().unwrap_or("")), "release": text(&v["release"]),
        "server_name": server, "transaction": text(&v["transaction"]), "trace_id": text(&ctx["trace_id"]),
        "duration_ms": if transaction { json!(end.saturating_sub(start) as f64 / 1e6) } else { Value::Null },
        "timestamp_ms": end / 1_000_000,
        "exceptions": exceptions, "breadcrumbs": crumbs, "tags": tags,
        "_spans": spans,
    }))
}

/// Parse and store an envelope; returns the event id to echo back.
#[cfg(test)]
pub fn ingest_envelope(body: &[u8], st: &mut Store) -> Result<String, String> {
    ingest_envelope_with(body, st, &mut |_| {})
}

/// The site an envelope belongs to: the DSN's public key (`SENTRY_DSN=http://<site>@127.0.0.1:PORT/1`),
/// from the envelope header or `X-Sentry-Auth`. Anything that is not a valid site name is `sentry`.
pub fn site_of(body: &[u8], auth: Option<&str>) -> String {
    let hdr = body.split(|&c| c == b'\n').next().unwrap_or(&[]);
    let from_dsn = serde_json::from_slice::<Value>(hdr).ok().and_then(|h| {
        let dsn = h["dsn"].as_str()?;
        Some(
            dsn.split_once("://")?
                .1
                .split_once('@')?
                .0
                .split(':')
                .next()?
                .to_string(),
        )
    });
    let from_auth = auth.and_then(|a| {
        a.split([',', ' '])
            .find_map(|p| p.trim().strip_prefix("sentry_key="))
            .map(str::to_string)
    });
    from_dsn
        .or(from_auth)
        .map(|k| k.to_lowercase())
        .filter(|k| paddock_core::debugbar::valid_site(k))
        .unwrap_or_else(|| "sentry".into())
}

/// [`ingest_envelope`], calling `on_error` with each parsed error event (not transactions).
pub fn ingest_envelope_with(
    body: &[u8],
    st: &mut Store,
    on_error: &mut dyn FnMut(&Value),
) -> Result<String, String> {
    ingest_envelope_tagged(body, st, &mut |_| {}, on_error)
}

/// [`ingest_envelope_with`], letting `tag` adjust each parsed event (its environment) before it is stored.
pub fn ingest_envelope_tagged(
    body: &[u8],
    st: &mut Store,
    tag: &mut dyn FnMut(&mut Value),
    on_error: &mut dyn FnMut(&Value),
) -> Result<String, String> {
    let items = parse_envelope(body)?;
    // The envelope header's event_id is what the SDK expects echoed back.
    let hdr = body.split(|&c| c == b'\n').next().unwrap_or(&[]);
    let mut first = serde_json::from_slice::<Value>(hdr)
        .ok()
        .and_then(|h| h["event_id"].as_str().map(clamp))
        .unwrap_or_default();
    for (ty, payload) in items {
        let tx = match ty.as_str() {
            "event" => false,
            "transaction" => true,
            _ => continue,
        };
        let Some(mut ev) = parse_event(&payload, tx) else {
            continue;
        };
        tag(&mut ev);
        if first.is_empty() {
            first = ev["event_id"].as_str().unwrap_or("").to_string();
        }
        if !tx {
            on_error(&ev);
        }
        let spans = ev["_spans"].take();
        ev.as_object_mut().map(|m| m.remove("_spans"));
        st.add_spans(
            spans
                .as_array()
                .into_iter()
                .flatten()
                .map(|s| Span {
                    trace_id: ev["trace_id"].as_str().unwrap_or("").to_string(),
                    span_id: s["span_id"].as_str().unwrap_or("").to_string(),
                    parent: s["parent"].as_str().unwrap_or("").to_string(),
                    name: s["name"].as_str().unwrap_or("").to_string(),
                    service: s["service"].as_str().unwrap_or("").to_string(),
                    start_ns: s["start_ns"].as_u64().unwrap_or(0),
                    end_ns: s["end_ns"].as_u64().unwrap_or(0),
                    error: s["error"].as_bool().unwrap_or(false),
                    status: s["status"].as_str().unwrap_or("").to_string(),
                    attrs: s["attrs"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|p| {
                            Some((p[0].as_str()?.to_string(), p[1].as_str()?.to_string()))
                        })
                        .collect(),
                    environment: ev["environment"].as_str().unwrap_or("local").to_string(),
                })
                .collect(),
        );
        st.add_event(ev);
    }
    Ok(first)
}

// ---- ingest listener ---------------------------------------------------------------

/// Only a loopback `Host` may reach the ingest port (DNS rebinding).
pub fn host_ok(host: Option<&str>) -> bool {
    let Some(h) = host else { return false };
    let name = if let Some(rest) = h.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        h.rsplit_once(':').map_or(h, |(n, _)| n)
    };
    matches!(name, "127.0.0.1" | "localhost" | "::1")
}

/// Where an event's environment comes from. `forced` (a remote ingest token's environment) beats
/// anything the payload claims; `fallback` (the `X-Paddock-Env` header) only fills a gap.
#[derive(Clone, Copy)]
pub struct Origin<'a> {
    pub forced: Option<&'a str>,
    pub fallback: Option<&'a str>,
}

/// Store one OTLP or Sentry body. Shared by the loopback listener and the token-gated remote one.
pub fn process(
    body: &[u8],
    otlp: bool,
    proto: bool,
    site: &str,
    origin: Origin,
) -> Result<Value, String> {
    let local = paddock_core::ingest::LOCAL;
    let fb = origin
        .fallback
        .map(paddock_core::ingest::normalize_env)
        .filter(|e| e != local);
    if otlp {
        let mut spans = if proto {
            pb_to_json(body).and_then(|v| parse_otlp_value(&v))
        } else {
            parse_otlp(body)
        }?;
        for s in &mut spans {
            if let Some(f) = origin.forced {
                s.environment = f.to_string();
            } else if s.environment == local {
                s.environment = fb.clone().unwrap_or_else(|| local.to_string());
            }
        }
        store().lock().unwrap().add_spans(spans);
        return Ok(json!({}));
    }
    let sink = crate::dumps::global().map(|d| d.as_ref());
    let mut st = store().lock().unwrap();
    let mut tag = |ev: &mut Value| {
        let claimed = ev["environment"].as_str().unwrap_or(local).to_string();
        let env = origin
            .forced
            .map(str::to_string)
            .or_else(|| (claimed == local).then(|| fb.clone()).flatten())
            .unwrap_or(claimed);
        ev["environment"] = json!(env);
    };
    ingest_envelope_tagged(body, &mut st, &mut tag, &mut |ev| {
        crate::exceptions::ingest_sentry(sink, site, ev)
    })
    .map(|id| json!({"id": id}))
}

/// `/api/<digits>/envelope[/]`
pub(crate) fn is_envelope_path(p: &str) -> bool {
    p.strip_prefix("/api/")
        .and_then(|r| {
            r.strip_suffix("/envelope/")
                .or_else(|| r.strip_suffix("/envelope"))
        })
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

pub async fn serve() -> Result<()> {
    if port() == crate::dumps::port() || port() == crate::webhooks::port() {
        anyhow::bail!("PADDOCK_TRACES_PORT must differ from the dumps and webhook ports");
    }
    let addr = SocketAddr::from(([127, 0, 0, 1], port()));
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding traces on {addr}"))?;
    tracing::info!(port = port(), "trace ingest listening");
    serve_on(listener).await
}

pub async fn serve_on(listener: TcpListener) -> Result<()> {
    let slots = Arc::new(Semaphore::new(MAX_CONNS));
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            continue;
        };
        tokio::spawn(async move {
            let conn = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(5))
                .max_buf_size(32 * 1024)
                .keep_alive(false)
                .serve_connection(TokioIo::new(stream), service_fn(ingest));
            let _ = tokio::time::timeout(CONN_TIMEOUT, conn).await;
            drop(permit);
        });
    }
}

fn reply(status: StatusCode, v: Value) -> Response<DumpsBody> {
    crate::tinker::reply(status, "application/json", &v.to_string())
}

async fn ingest(req: Request<Incoming>) -> Result<Response<DumpsBody>, std::convert::Infallible> {
    let (parts, body) = req.into_parts();
    let hdr = |n: &str| parts.headers.get(n).and_then(|v| v.to_str().ok());
    if !host_ok(hdr("host")) {
        return Ok(reply(
            StatusCode::FORBIDDEN,
            json!({"error": "loopback Host only"}),
        ));
    }
    let path = parts.uri.path();
    let otlp = path == "/v1/traces";
    if !(otlp || is_envelope_path(path)) {
        return Ok(reply(
            StatusCode::NOT_FOUND,
            json!({"error": "POST /v1/traces (OTLP JSON) or /api/<id>/envelope/ (Sentry)"}),
        ));
    }
    if parts.method != Method::POST {
        return Ok(reply(
            StatusCode::METHOD_NOT_ALLOWED,
            json!({"error": "POST only"}),
        ));
    }
    if hdr("content-encoding").is_some_and(|e| !e.eq_ignore_ascii_case("identity")) {
        return Ok(reply(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            json!({"error": "compressed bodies are not supported; disable compression"}),
        ));
    }
    let proto = otlp && hdr("content-type").is_some_and(|c| c.contains("protobuf"));
    let Ok(body) = Limited::new(body, MAX_BODY)
        .collect()
        .await
        .map(|c| c.to_bytes())
    else {
        return Ok(reply(
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({"error": "body over 1 MB"}),
        ));
    };
    let site = site_of(&body, hdr("x-sentry-auth"));
    let res = process(
        &body,
        otlp,
        proto,
        &site,
        Origin {
            forced: None,
            fallback: hdr("x-paddock-env"),
        },
    );
    Ok(match res {
        Ok(_) if proto => crate::tinker::reply(StatusCode::OK, "application/x-protobuf", ""),
        Ok(v) => reply(StatusCode::OK, v),
        Err(e) => reply(StatusCode::BAD_REQUEST, json!({"error": e})),
    })
}

// ---- viewer (dumps listener) -------------------------------------------------------

pub fn handles(path: &str) -> bool {
    matches!(path, "/traces" | "/traces.json" | "/traces/clear")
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
    let q = req.uri().query().unwrap_or("").to_string();
    let param = |k: &str| {
        q.split('&')
            .find_map(|p| p.strip_prefix(k)?.strip_prefix('='))
            .map(str::to_string)
    };
    match (req.method().clone(), req.uri().path()) {
        (Method::GET, "/traces") => {
            crate::tinker::reply(StatusCode::OK, "text/html; charset=utf-8", PAGE)
        }
        (Method::GET, "/traces.json") => {
            let st = store().lock().unwrap();
            if let Some(id) = param("trace") {
                return reply(StatusCode::OK, json!({"spans": st.trace(&id)}));
            }
            if let Some(id) = param("event").and_then(|s| s.parse().ok()) {
                return match st.event(id) {
                    Some(e) => reply(StatusCode::OK, e),
                    None => plain(StatusCode::NOT_FOUND, "gone"),
                };
            }
            let p = port();
            reply(
                StatusCode::OK,
                json!({"traces": st.traces(), "events": st.event_list(), "ring": RING,
                "otlp": format!("http://127.0.0.1:{p}/v1/traces"), "dsn": format!("http://paddock@127.0.0.1:{p}/1")}),
            )
        }
        (Method::POST, "/traces/clear") => {
            if !crate::tinker::token_ok(hdr("x-paddock-tinker").as_deref()) {
                return plain(StatusCode::FORBIDDEN, "forbidden");
            }
            store().lock().unwrap().clear();
            reply(StatusCode::OK, json!({"ok": true}))
        }
        _ => plain(StatusCode::NOT_FOUND, "not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OTLP: &str = r#"{"resourceSpans":[
      {"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"web"}},{"key":"host.name","value":{"stringValue":"mbp"}}]},
       "scopeSpans":[{"scope":{"name":"x"},"spans":[
         {"traceId":"5b8efff798038103d269b633813fc60c","spanId":"eee19b7ec3c1b174","name":"GET /orders","kind":2,
          "startTimeUnixNano":"1700000000000000000","endTimeUnixNano":"1700000000250000000",
          "attributes":[{"key":"http.status_code","value":{"intValue":"200"}},{"key":"http.sampled","value":{"boolValue":true}}],"status":{"code":1}}]}]},
      {"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"billing"}}]},
       "scopeSpans":[{"spans":[
         {"traceId":"5b8efff798038103d269b633813fc60c","spanId":"aaaa000000000001","parentSpanId":"eee19b7ec3c1b174","name":"charge",
          "startTimeUnixNano":"1700000000050000000","endTimeUnixNano":"1700000000200000000","status":{"code":2,"message":"card declined"}}]}]}]}"#;

    #[test]
    fn otlp_json_becomes_spans_with_service_lanes_and_errors() {
        let spans = parse_otlp(OTLP.as_bytes()).unwrap();
        assert_eq!(spans.len(), 2);
        assert_eq!(
            (
                spans[0].service.as_str(),
                spans[0].name.as_str(),
                spans[0].error
            ),
            ("web", "GET /orders", false)
        );
        assert_eq!(spans[0].end_ns - spans[0].start_ns, 250_000_000);
        assert!(spans[0]
            .attrs
            .contains(&("http.status_code".into(), "200".into())));
        assert!(spans[0]
            .attrs
            .contains(&("http.sampled".into(), "true".into())));
        assert!(
            spans[0].attrs.contains(&("host.name".into(), "mbp".into())),
            "resource attrs ride along"
        );
        assert_eq!(
            (
                spans[1].service.as_str(),
                spans[1].error,
                spans[1].status.as_str()
            ),
            ("billing", true, "card declined")
        );
        let mut st = Store::default();
        st.add_spans(spans);
        let t = st.traces();
        assert_eq!(t.len(), 1);
        assert_eq!(
            (
                t[0]["name"].as_str(),
                t[0]["spans"].as_u64(),
                t[0]["errors"].as_u64()
            ),
            (Some("GET /orders"), Some(2), Some(1))
        );
        assert_eq!(t[0]["services"], json!(["billing", "web"]));
        assert_eq!(t[0]["duration_ms"].as_f64(), Some(250.0));
        assert_eq!(st.trace("5b8efff798038103d269b633813fc60c").len(), 2);
    }

    #[test]
    fn otlp_rejects_garbage_and_skips_spans_without_ids() {
        assert!(parse_otlp(b"not json").is_err());
        assert!(parse_otlp(b"{}").is_err());
        let v =
            parse_otlp(br#"{"resourceSpans":[{"scopeSpans":[{"spans":[{"name":"no ids"}]}]}]}"#)
                .unwrap();
        assert!(v.is_empty());
        // Error status as an enum name, and a missing service name.
        let v = parse_otlp(br#"{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"t","spanId":"s","name":"n","status":{"code":"STATUS_CODE_ERROR"}}]}]}]}"#).unwrap();
        assert!(v[0].error && v[0].service == "unknown");
    }

    fn ld(f: u32, b: &[u8]) -> Vec<u8> {
        let mut o = vec![((f << 3) | 2) as u8];
        let mut n = b.len();
        while n >= 0x80 {
            o.push((n & 0x7f) as u8 | 0x80);
            n >>= 7;
        }
        o.push(n as u8);
        o.extend(b);
        o
    }
    fn kv(k: &str, any: Vec<u8>) -> Vec<u8> {
        [ld(1, k.as_bytes()), ld(2, &any)].concat()
    }
    fn pb_request(svc: &str) -> Vec<u8> {
        let res = ld(1, &kv("service.name", ld(1, svc.as_bytes())));
        let mut span = [
            ld(1, &[0xab; 16]),
            ld(2, &[0xcd; 8]),
            ld(4, &[0xef; 8]),
            ld(5, b"GET /pb"),
        ]
        .concat();
        span.extend([0x30, 2]); // kind = 2
        span.push(0x39);
        span.extend(1_700_000_000_000_000_000u64.to_le_bytes());
        span.push(0x41);
        span.extend(1_700_000_000_250_000_000u64.to_le_bytes());
        span.extend(ld(9, &kv("http.status_code", vec![0x18, 200, 1]))); // intValue 200
        span.extend(ld(9, &kv("ok", vec![0x10, 1]))); // boolValue
        span.extend(ld(
            9,
            &kv(
                "ratio",
                [vec![0x21], 0.5f64.to_le_bytes().to_vec()].concat(),
            ),
        ));
        span.extend(ld(15, &[ld(2, b"boom"), vec![0x18, 2]].concat()));
        ld(1, &[ld(1, &res), ld(2, &ld(2, &span))].concat())
    }

    #[test]
    fn otlp_protobuf_decodes_to_the_same_spans() {
        let spans = parse_otlp_value(&pb_to_json(&pb_request("go-api")).unwrap()).unwrap();
        assert_eq!(spans.len(), 1);
        let s = &spans[0];
        assert_eq!(
            (
                s.service.as_str(),
                s.name.as_str(),
                s.error,
                s.status.as_str()
            ),
            ("go-api", "GET /pb", true, "boom")
        );
        assert_eq!(s.trace_id, "ab".repeat(16));
        assert_eq!(
            (s.span_id.as_str(), s.parent.as_str()),
            ("cdcdcdcdcdcdcdcd", "efefefefefefefef")
        );
        assert_eq!(s.end_ns - s.start_ns, 250_000_000);
        assert!(s.attrs.contains(&("http.status_code".into(), "200".into())));
        assert!(s.attrs.contains(&("ok".into(), "true".into())));
        assert!(s.attrs.contains(&("ratio".into(), "0.5".into())));
    }

    #[test]
    fn truncated_protobuf_never_panics() {
        let full = pb_request("x");
        assert!(pb_to_json(&full).is_ok());
        for n in 0..full.len() {
            let _ = pb_to_json(&full[..n]).and_then(|v| parse_otlp_value(&v));
        }
        assert!(pb_to_json(&full[..full.len() - 1]).is_err());
        assert!(pb_to_json(&[0x0b]).is_err(), "group wire type");
        assert!(pb_to_json(&[0xff; 12]).is_err());
    }

    #[test]
    fn rings_are_bounded() {
        let mut st = Store::default();
        let mk = |i: usize| Span {
            trace_id: format!("t{}", i % 7),
            span_id: i.to_string(),
            parent: String::new(),
            name: "n".into(),
            service: "s".into(),
            start_ns: i as u64,
            end_ns: i as u64 + 1,
            error: false,
            status: String::new(),
            attrs: vec![],
            environment: "local".into(),
        };
        st.add_spans((0..RING + 123).map(mk).collect());
        assert_eq!(st.spans.len(), RING);
        assert_eq!(st.spans.front().unwrap().span_id, "123", "oldest go first");
        for i in 0..RING + 5 {
            st.add_event(json!({"kind": "error", "title": i.to_string()}));
        }
        assert_eq!(st.events.len(), RING);
        assert_eq!(st.event_list()[0]["title"], (RING + 4).to_string());
        assert!(st.event(1).is_none() && st.event(RING as u64 + 5).is_some());
        assert!(
            clamp(&"é".repeat(2000)).len() < MAX_STR + 8,
            "clamp is char-boundary safe"
        );
    }

    fn envelope(items: &[(&str, &str)], with_len: bool) -> Vec<u8> {
        let mut out = String::from("{\"event_id\":\"9ec79c33ec9942ab8353589fcb2e04dc\",\"dsn\":\"http://k@127.0.0.1:4318/1\",\"sent_at\":\"2026-12-04T10:00:00Z\"}\n");
        for (ty, p) in items {
            if with_len {
                out += &format!("{{\"type\":\"{ty}\",\"length\":{}}}\n{p}\n", p.len());
            } else {
                out += &format!("{{\"type\":\"{ty}\"}}\n{p}\n");
            }
        }
        out.into_bytes()
    }

    const ERR: &str = r#"{"event_id":"9ec79c33ec9942ab8353589fcb2e04dc","level":"error","platform":"javascript","environment":"local","release":"web@1.2.3",
      "server_name":"mbp","transaction":"/checkout","timestamp":1700000000.5,
      "tags":{"browser":"Chrome","runtime":"node 22"},
      "exception":{"values":[{"type":"TypeError","value":"Cannot read properties of undefined (reading 'id')",
        "stacktrace":{"frames":[{"filename":"node_modules/x/index.js","lineno":10,"function":"dispatch","in_app":false},
                                {"filename":"app/cart.js","lineno":42,"function":"total","in_app":true}]}}]},
      "breadcrumbs":{"values":[{"timestamp":1700000000.1,"category":"ui.click","message":"button#pay","level":"info"},
                               {"timestamp":1700000000.3,"category":"xhr","message":"POST /api/pay","level":"warning"}]}}"#;

    const TX: &str = r#"{"type":"transaction","event_id":"aaaa","transaction":"GET /orders","server_name":"web","start_timestamp":1700000000.0,"timestamp":1700000000.25,
      "contexts":{"trace":{"trace_id":"5b8efff798038103d269b633813fc60c","span_id":"eee19b7ec3c1b174","op":"http.server","status":"ok"}},
      "spans":[{"span_id":"bbbb000000000001","parent_span_id":"eee19b7ec3c1b174","op":"db.query","description":"select * from orders","start_timestamp":1700000000.01,"timestamp":1700000000.2,"status":"ok"}]}"#;

    #[test]
    fn envelope_with_error_and_transaction_is_stored_with_trace_and_crumbs() {
        for with_len in [true, false] {
            let body = envelope(
                &[
                    ("event", &ERR.replace('\n', " ")),
                    ("attachment", "ignored"),
                    ("transaction", &TX.replace('\n', " ")),
                ],
                with_len,
            );
            let mut st = Store::default();
            assert_eq!(
                ingest_envelope(&body, &mut st).unwrap(),
                "9ec79c33ec9942ab8353589fcb2e04dc"
            );
            assert_eq!(st.events.len(), 2, "attachment is ignored (len={with_len})");
            let e = st.event(1).unwrap();
            assert_eq!(e["kind"], "error");
            assert_eq!(
                e["title"],
                "TypeError: Cannot read properties of undefined (reading 'id')"
            );
            assert_eq!(
                e["exceptions"][0]["frames"][0]["file"], "app/cart.js",
                "newest frame first"
            );
            assert_eq!(
                (
                    e["exceptions"][0]["frames"][0]["line"].as_u64(),
                    e["exceptions"][0]["frames"][0]["in_app"].as_bool()
                ),
                (Some(42), Some(true))
            );
            assert_eq!(
                e["breadcrumbs"][0]["category"], "xhr",
                "newest breadcrumb first"
            );
            assert!(e["tags"]
                .as_array()
                .unwrap()
                .contains(&json!(["browser", "Chrome"])));
            assert_eq!(
                (e["release"].as_str(), e["environment"].as_str()),
                (Some("web@1.2.3"), Some("local"))
            );
            let t = st.event(2).unwrap();
            assert_eq!(
                (
                    t["kind"].as_str(),
                    t["duration_ms"].as_f64().map(f64::round)
                ),
                (Some("transaction"), Some(250.0))
            );
            let spans = st.trace("5b8efff798038103d269b633813fc60c");
            assert_eq!(spans.len(), 2);
            assert_eq!(spans[1]["name"], "db.query select * from orders");
        }
    }

    #[test]
    fn malformed_envelopes_error_cleanly() {
        assert!(parse_envelope(b"").is_err());
        assert!(parse_envelope(b"not json\n").is_err());
        assert!(parse_envelope(b"{}\n{\"type\":\"event\",\"length\":999}\n{}\n").is_err());
        assert!(parse_envelope(b"{}\nnot an item header\n{}\n").is_err());
        // Header only is valid and empty; a non-object payload is skipped, not fatal.
        assert!(parse_envelope(b"{}\n").unwrap().is_empty());
        let mut st = Store::default();
        assert_eq!(
            ingest_envelope(
                b"{}\n{\"type\":\"event\"}\n[1,2]\n{\"type\":\"event\"}\nnope\n",
                &mut st
            )
            .unwrap(),
            ""
        );
        assert!(st.events.is_empty());
        // A sparse event still lands.
        ingest_envelope(b"{}\n{\"type\":\"event\"}\n{\"message\":\"hi\"}\n", &mut st).unwrap();
        assert_eq!(st.event(1).unwrap()["title"], "hi");
    }

    #[test]
    fn host_and_path_rules() {
        for h in [
            "127.0.0.1:4318",
            "localhost:4318",
            "[::1]:4318",
            "127.0.0.1",
        ] {
            assert!(host_ok(Some(h)), "{h}");
        }
        for h in [
            "evil.example:4318",
            "127.0.0.1.evil.com",
            "10.0.0.5:4318",
            "",
        ] {
            assert!(!host_ok(Some(h)), "{h}");
        }
        assert!(!host_ok(None));
        for p in ["/api/1/envelope/", "/api/42/envelope"] {
            assert!(is_envelope_path(p), "{p}");
        }
        for p in [
            "/api//envelope/",
            "/api/x/envelope/",
            "/api/1/store/",
            "/v1/traces",
        ] {
            assert!(!is_envelope_path(p), "{p}");
        }
    }

    /// Raw HTTP/1.1 round trip against the real ingest service on an ephemeral port.
    async fn post(
        addr: SocketAddr,
        host: &str,
        path: &str,
        extra: &str,
        body: &[u8],
    ) -> (u16, String) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let head = format!("POST {path} HTTP/1.1\r\nHost: {host}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
        s.write_all(head.as_bytes()).await.unwrap();
        let _ = s.write_all(body).await; // the server may answer 413 before reading it all
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out).await;
        let t = String::from_utf8_lossy(&out).into_owned();
        (
            t.split_whitespace()
                .nth(1)
                .and_then(|c| c.parse().ok())
                .unwrap_or(0),
            t,
        )
    }

    #[tokio::test]
    async fn ingest_listener_enforces_host_size_and_encoding() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(serve_on(l));
        let h = format!("127.0.0.1:{}", addr.port());
        let body = OTLP.replace("web", "route-test-svc");
        assert_eq!(
            post(
                addr,
                &h,
                "/v1/traces",
                "Content-Type: application/json\r\n",
                body.as_bytes()
            )
            .await
            .0,
            200
        );
        assert!(store()
            .lock()
            .unwrap()
            .spans
            .iter()
            .any(|s| s.service == "route-test-svc"));
        assert_eq!(
            post(addr, "evil.example", "/v1/traces", "", body.as_bytes())
                .await
                .0,
            403
        );
        assert_eq!(
            post(
                addr,
                &h,
                "/v1/traces",
                "Content-Type: application/x-protobuf\r\n",
                b"\x0a\x02"
            )
            .await
            .0,
            400
        );
        let (code, t) = post(
            addr,
            &h,
            "/v1/traces",
            "Content-Type: application/x-protobuf\r\n",
            &pb_request("route-pb-svc"),
        )
        .await;
        assert_eq!(code, 200, "{t}");
        assert!(t.to_lowercase().contains("application/x-protobuf"));
        assert!(store()
            .lock()
            .unwrap()
            .spans
            .iter()
            .any(|s| s.service == "route-pb-svc"));
        assert_eq!(
            post(
                addr,
                &h,
                "/v1/traces",
                "Content-Encoding: gzip\r\n",
                b"\x1f\x8b"
            )
            .await
            .0,
            415
        );
        assert_eq!(post(addr, &h, "/v1/traces", "", b"{oops").await.0, 400);
        assert_eq!(
            post(addr, &h, "/v1/traces", "", &vec![b' '; MAX_BODY + 1])
                .await
                .0,
            413
        );
        assert_eq!(post(addr, &h, "/nope", "", b"{}").await.0, 404);
        let (code, t) = post(
            addr,
            &h,
            "/api/1/envelope/",
            "",
            &envelope(&[("event", "{\"message\":\"route-test-event\"}")], true),
        )
        .await;
        assert_eq!(code, 200, "{t}");
        assert!(t.contains("9ec79c33ec9942ab8353589fcb2e04dc"));
        assert!(store()
            .lock()
            .unwrap()
            .events
            .iter()
            .any(|e| e["title"] == "route-test-event"));
        assert_eq!(
            post(addr, &h, "/api/1/envelope/", "", b"garbage").await.0,
            400
        );
    }

    #[test]
    fn the_site_comes_from_the_dsn_key_or_auth_header_and_is_validated() {
        let env = |h: &str| format!("{h}\n{{\"type\":\"event\"}}\n{{}}\n").into_bytes();
        assert_eq!(
            site_of(&env(r#"{"dsn":"http://Shop@127.0.0.1:9913/1"}"#), None),
            "shop"
        );
        assert_eq!(
            site_of(
                &env(r#"{"dsn":"http://shop:secret@127.0.0.1:9913/1"}"#),
                None
            ),
            "shop"
        );
        assert_eq!(
            site_of(
                &env("{}"),
                Some("Sentry sentry_version=7, sentry_key=blog, sentry_client=x/1")
            ),
            "blog"
        );
        // Header beats auth; junk and traversal fall back to `sentry`.
        assert_eq!(
            site_of(
                &env(r#"{"dsn":"http://a@h/1"}"#),
                Some("Sentry sentry_key=b")
            ),
            "a"
        );
        for bad in ["../x", "a b", "A/B", ""] {
            assert_eq!(
                site_of(&env(&format!(r#"{{"dsn":"http://{bad}@h/1"}}"#)), None),
                "sentry",
                "{bad}"
            );
        }
        assert_eq!(site_of(b"not json", None), "sentry");
    }

    #[test]
    fn the_error_hook_sees_errors_but_not_transactions() {
        let body = envelope(
            &[
                ("event", &ERR.replace('\n', " ")),
                ("transaction", &TX.replace('\n', " ")),
            ],
            true,
        );
        let mut st = Store::default();
        let mut seen = Vec::new();
        ingest_envelope_with(&body, &mut st, &mut |ev| {
            seen.push(ev["kind"].as_str().unwrap().to_string())
        })
        .unwrap();
        assert_eq!(seen, ["error"]);
    }

    #[test]
    fn environment_comes_from_the_resource_the_event_or_the_token() {
        let otlp = OTLP.replace(r#"{"key":"host.name""#, r#"{"key":"deployment.environment.name","value":{"stringValue":"prod"}},{"key":"host.name""#);
        let o = |forced, fallback| Origin { forced, fallback };
        process(otlp.as_bytes(), true, false, "s", o(None, None)).unwrap();
        process(OTLP.as_bytes(), true, false, "s", o(None, Some("STAGE"))).unwrap();
        process(
            OTLP.as_bytes(),
            true,
            false,
            "s",
            o(Some("qa"), Some("production")),
        )
        .unwrap();
        let st = store().lock().unwrap();
        let envs: Vec<(&str, &str)> = st
            .spans
            .iter()
            .filter(|s| s.name == "GET /orders")
            .map(|s| (s.service.as_str(), s.environment.as_str()))
            .collect();
        assert!(envs.contains(&("web", "production")), "{envs:?}");
        assert!(
            envs.contains(&("web", "staging")) && envs.contains(&("web", "qa")),
            "{envs:?}"
        );
        assert!(st
            .spans
            .iter()
            .filter(|s| s.service == "billing")
            .any(|s| s.environment == "staging"));
    }

    #[test]
    fn a_token_overrides_what_a_sentry_event_claims() {
        let ev = br#"{"event_id":"abc","environment":"production","level":"error","exception":{"values":[{"type":"E","value":"v"}]}}"#;
        let body = format!(
            "{{\"event_id\":\"abc\"}}\n{{\"type\":\"event\"}}\n{}\n",
            String::from_utf8_lossy(ev)
        );
        let mut seen = Vec::new();
        let mut st = Store::default();
        let mut tag = |e: &mut Value| e["environment"] = json!("staging");
        ingest_envelope_tagged(body.as_bytes(), &mut st, &mut tag, &mut |e| {
            seen.push(e["environment"].as_str().unwrap().to_string())
        })
        .unwrap();
        assert_eq!(seen, ["staging"]);
        let mut st = Store::default();
        ingest_envelope_with(body.as_bytes(), &mut st, &mut |e| {
            seen.push(e["environment"].as_str().unwrap().to_string())
        })
        .unwrap();
        assert_eq!(seen[1], "production");
    }
}
