//! The rich Dumps page (`/dumps-view`): colors, labels, grouping, `measure`
//! timers, screens and a real server-side hold for dumps marked `pause`.
//!
//! Ingest stays backwards compatible: every field here is optional and a plain
//! dump is untouched. A dump with `"pause": true` keeps the posting client's
//! HTTP request open until Continue is clicked (token required) or 60 s pass.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use hyper::body::Incoming;
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{json, Map, Value};
use tokio::sync::oneshot;

use crate::dumps::DumpsBody;
use crate::tinker::{reply, same_origin, token_ok};

const PAGE: &str = include_str!("dumpview.html");
const HOLD_SECS: u64 = 60;
const MAX_HOLDS: usize = 64;
const MAX_TIMERS: usize = 256;
const COLORS: [&str; 6] = ["red", "green", "blue", "orange", "purple", "gray"];

pub fn handles(path: &str) -> bool {
    matches!(
        path,
        "/dumps-view" | "/dumps-view/holds" | "/dumps-view/continue"
    )
}

static HOLDS: OnceLock<Mutex<HashMap<u64, oneshot::Sender<()>>>> = OnceLock::new();
static TIMERS: Mutex<Option<Timers>> = Mutex::new(None);

fn holds() -> &'static Mutex<HashMap<u64, oneshot::Sender<()>>> {
    HOLDS.get_or_init(Default::default)
}

/// Open timers: (key, server ms, client ms, client memory), oldest first.
#[derive(Default)]
struct Timers(VecDeque<(String, f64, Option<f64>, Option<f64>)>);

impl Timers {
    fn start(&mut self, key: String, server: f64, client: Option<f64>, mem: Option<f64>) {
        self.0.retain(|e| e.0 != key);
        if self.0.len() >= MAX_TIMERS {
            self.0.pop_front();
        }
        self.0.push_back((key, server, client, mem));
    }

    /// (elapsed ms, memory delta in bytes) for the matching start, which is consumed.
    fn stop(
        &mut self,
        key: &str,
        server: f64,
        client: Option<f64>,
        mem: Option<f64>,
    ) -> Option<(f64, Option<f64>)> {
        let i = self.0.iter().position(|e| e.0 == key)?;
        let (_, s0, c0, m0) = self.0.remove(i)?;
        let ms = match (c0, client) {
            (Some(a), Some(b)) => b - a,
            _ => server - s0,
        };
        Some((ms.max(0.0), m0.zip(mem).map(|(a, b)| b - a)))
    }
}

/// Normalize optional fields on an incoming payload (called from `Dumps::push`).
pub(crate) fn enrich(map: &mut Map<String, Value>, now_ms: u64) {
    if let Some(c) = map.get("color").and_then(Value::as_str) {
        if !COLORS.contains(&c) {
            map.remove("color");
        }
    }
    if map.get("type").and_then(Value::as_str) != Some("measure") {
        return;
    }
    let s = |k: &str| {
        map.get(k)
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| v.to_string())
            })
            .unwrap_or_default()
    };
    let key = format!("{}\0{}\0{}", s("site"), s("request"), s("name"));
    let (client, mem) = (
        map.get("time_ms").and_then(Value::as_f64),
        map.get("memory").and_then(Value::as_f64),
    );
    let mut t = TIMERS.lock().unwrap();
    let t = t.get_or_insert_with(Default::default);
    match map.get("action").and_then(Value::as_str) {
        Some("start") => t.start(key, now_ms as f64, client, mem),
        Some("stop") => {
            if let Some((ms, delta)) = t.stop(&key, now_ms as f64, client, mem) {
                map.insert("elapsed_ms".into(), json!(ms));
                if let Some(d) = delta {
                    map.insert("memory_delta".into(), json!(d));
                }
            }
        }
        _ => {}
    }
}

/// Does this ingested payload ask to hold the poster's request?
pub(crate) fn wants_pause(payload: &Value) -> bool {
    payload["pause"] == true
}

/// Hold the caller until Continue or the timeout. Returns false when the hold
/// table is full (the dump is shown, the client is not held).
pub(crate) async fn hold(id: u64) -> bool {
    let rx = {
        let mut h = holds().lock().unwrap();
        if h.len() >= MAX_HOLDS {
            return false;
        }
        let (tx, rx) = oneshot::channel();
        h.insert(id, tx);
        rx
    };
    let _ = tokio::time::timeout(Duration::from_secs(HOLD_SECS), rx).await;
    holds().lock().unwrap().remove(&id);
    true
}

pub async fn handle(req: Request<Incoming>) -> Response<DumpsBody> {
    let hdr = |n: &str| {
        req.headers()
            .get(n)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    if !same_origin(
        hdr("host").as_deref(),
        hdr("origin").as_deref(),
        crate::dumps::port(),
    ) {
        return reply(StatusCode::FORBIDDEN, "text/plain", "forbidden");
    }
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    match (&method, path.as_str()) {
        (&Method::GET, "/dumps-view") => reply(StatusCode::OK, "text/html; charset=utf-8", PAGE),
        (&Method::GET, "/dumps-view/holds") => {
            let mut ids: Vec<u64> = holds().lock().unwrap().keys().copied().collect();
            ids.sort_unstable();
            reply(StatusCode::OK, "application/json", &json!(ids).to_string())
        }
        (&Method::POST, "/dumps-view/continue") => {
            if !token_ok(hdr("x-paddock-tinker").as_deref()) {
                return reply(StatusCode::FORBIDDEN, "text/plain", "forbidden");
            }
            let id = req
                .uri()
                .query()
                .unwrap_or("")
                .split('&')
                .find_map(|p| p.strip_prefix("id=")?.parse::<u64>().ok());
            match id.and_then(|i| holds().lock().unwrap().remove(&i)) {
                Some(tx) => {
                    let _ = tx.send(());
                    reply(StatusCode::OK, "text/plain", "ok")
                }
                None => reply(StatusCode::NOT_FOUND, "text/plain", "not held"),
            }
        }
        _ => reply(StatusCode::NOT_FOUND, "text/plain", "not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timers_measure_server_or_client_clocks() {
        let mut t = Timers::default();
        t.start("a".into(), 1000.0, None, None);
        assert_eq!(t.stop("a", 1250.0, None, None), Some((250.0, None)));
        assert_eq!(t.stop("a", 1300.0, None, None), None); // consumed
        t.start("b".into(), 0.0, Some(5.0), Some(1000.0));
        assert_eq!(
            t.stop("b", 99999.0, Some(17.5), Some(4096.0)),
            Some((12.5, Some(3096.0)))
        );
        t.start("c".into(), 0.0, Some(5.0), Some(10.0)); // client clock on one side only: server time
        assert_eq!(t.stop("c", 40.0, None, None), Some((40.0, None)));
    }

    #[test]
    fn timers_are_bounded() {
        let mut t = Timers::default();
        for i in 0..MAX_TIMERS + 10 {
            t.start(i.to_string(), 0.0, None, None);
        }
        assert_eq!(t.0.len(), MAX_TIMERS);
        assert!(t.stop("0", 1.0, None, None).is_none()); // evicted
    }

    #[test]
    fn enrich_keeps_known_colors_and_pairs_measures() {
        let mut m = json!({"color": "red"}).as_object().unwrap().clone();
        enrich(&mut m, 1);
        assert_eq!(m["color"], "red");
        let mut m = json!({"color": "<script>"}).as_object().unwrap().clone();
        enrich(&mut m, 1);
        assert!(!m.contains_key("color"));
        let mk = |a: &str| {
            json!({"type": "measure", "site": "dv-test", "name": "q", "action": a})
                .as_object()
                .unwrap()
                .clone()
        };
        enrich(&mut mk("start"), 100);
        let mut stop = mk("stop");
        enrich(&mut stop, 160);
        assert_eq!(stop["elapsed_ms"], 60.0);
    }

    #[test]
    fn pause_flag_is_strictly_true() {
        assert!(wants_pause(&json!({"pause": true})));
        assert!(!wants_pause(&json!({"pause": "yes"})));
        assert!(!wants_pause(&json!({})));
    }

    #[tokio::test]
    async fn hold_releases_on_continue() {
        let h = tokio::spawn(hold(900_001));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(holds().lock().unwrap().contains_key(&900_001));
        holds()
            .lock()
            .unwrap()
            .remove(&900_001)
            .unwrap()
            .send(())
            .unwrap();
        assert!(h.await.unwrap());
    }
}
