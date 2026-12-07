//! `/timeline` — one request, end to end (the Telescope / Symfony Profiler idea).
//!
//! Nothing new is captured. This stitches what the daemon already holds in memory, read-only:
//! the proxy's request capture ([`crate::requests`]), the dumps ring (queries, dumps, timers, jobs,
//! and the `request` events the PHP package sends), exception groups ([`crate::exceptions`]) and
//! the mail sink ([`crate::mailview`]).
//!
//! Matching rules (see [`build`]):
//! * A ring event that carries a request id attaches ONLY to the request with that id and site,
//!   however far its time is from the window (and is dropped if that request is not in view).
//! * An event without an id attaches by time: same site, inside `[start - slack, end + slack]`;
//!   when windows overlap the request that started last wins.
//! * Exceptions and mail never carry an id, so they always match by time.
//! * A proxy capture is merged with a ring `request` event of the same site, method and path whose
//!   end time is within [`MATCH_MS`]; the capture then supplies timing and status.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use hyper::{Method, Request, Response, StatusCode};
use paddock_core::reqlog;
use serde_json::{json, Value};

use crate::dumps::{Dumps, DumpsBody};

pub const PAGE: &str = include_str!("timeline.html");

const LIST_MAX: usize = 150;
/// Items kept per kind per request; the counts keep counting past it.
const PER_KIND: usize = 300;
/// A ring event is posted by PHP just before the response ends, so a quarter second covers skew.
const SLACK_MS: u64 = 250;
/// Exception times come from log lines with whole-second resolution.
const EXC_SLACK_MS: u64 = 1000;
const MATCH_MS: u64 = 2000;
const MAIL_MAX: usize = 100;
/// Mail and exceptions are looked up for the last hour only.
const LOOKBACK_MS: u64 = 3_600_000;
const UNATTRIBUTED: &str = "(unattributed)";

/// A request the proxy captured (see `requests::timeline_rows`).
pub struct CapRow {
    pub site: String,
    pub id: u64,
    pub end_ms: u64,
    pub dur_ms: u64,
    pub method: String,
    pub target: String,
    pub status: u16,
}

pub struct ExcHit {
    pub site: String,
    pub id: String,
    pub class: String,
    pub message: String,
    pub at_ms: u64,
}

pub struct MailHit {
    pub id: String,
    pub mailbox: String,
    pub subject: String,
    pub at_ms: u64,
}

struct Item {
    kind: &'static str,
    /// When it ended (ring events are posted when the work is done).
    at: u64,
    dur: u64,
    title: String,
    sub: String,
    id: String,
    /// Filter text for the owning tool's search box.
    q: String,
    shape: String,
    dup: bool,
}

impl Item {
    fn start(&self) -> u64 {
        self.at.saturating_sub(self.dur)
    }
}

pub struct Req {
    key: String,
    site: String,
    method: String,
    path: String,
    status: u16,
    start: u64,
    end: u64,
    request_id: Option<String>,
    capture_id: Option<u64>,
    items: Vec<Item>,
    counts: BTreeMap<&'static str, u64>,
    dup: u64,
}

fn page_of(kind: &str) -> &'static str {
    match kind {
        "query" => "/queries",
        "exception" => "/exceptions",
        "mail" => "/mail",
        "request" => "/requests",
        _ => "/dumps-view",
    }
}

fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn text(p: &Value, k: &str) -> String {
    match &p[k] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn num(p: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter()
        .find_map(|k| p[*k].as_f64())
        .filter(|v| v.is_finite() && *v >= 0.0)
}

/// Request URLs may be absolute; keep path and query.
fn target_of(url: &str) -> String {
    let rest = url
        .split_once("://")
        .map_or(url, |(_, r)| r.find('/').map_or("/", |i| &r[i..]));
    let t = if rest.starts_with('/') {
        rest.to_string()
    } else {
        format!("/{rest}")
    };
    reqlog::redact_target(&clip(&t, 500))
}

fn bare(target: &str) -> &str {
    target.split(['?', '#']).next().unwrap_or("")
}

/// Keys travel in a URL: keep them to unreserved characters. `~` separates site from id.
fn key_of(site: &str, tag: char, id: &str) -> String {
    let safe = |s: &str| {
        clip(s, 64)
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                    c
                } else {
                    '_'
                }
            })
            .collect::<String>()
    };
    format!("{}~{tag}{}", safe(site), safe(id))
}

fn window(reqs: &[Req], ok: impl Fn(&Req) -> bool, at: u64, slack: u64) -> Option<usize> {
    reqs.iter()
        .enumerate()
        .filter(|(_, r)| ok(r) && at + slack >= r.start && at <= r.end + slack)
        .max_by_key(|(_, r)| r.start)
        .map(|(i, _)| i)
}

impl Req {
    fn add(&mut self, it: Item) {
        let n = self.counts.entry(it.kind).or_default();
        *n += 1;
        if *n as usize <= PER_KIND {
            self.items.push(it);
        }
    }

    /// Latest end of the request and everything attached to it, so bars never overflow.
    fn span(&self) -> u64 {
        let end = self.items.iter().map(|i| i.at).fold(self.end, u64::max);
        (end - self.start).max(1)
    }

    pub fn summary(&self) -> Value {
        let c = |k: &str| self.counts.get(k).copied().unwrap_or(0);
        json!({"key": self.key, "site": self.site, "method": self.method, "path": self.path, "status": self.status,
            "start_ms": self.start, "dur_ms": self.end - self.start, "request_id": self.request_id, "capture_id": self.capture_id,
            "counts": {"query": c("query"), "dup": self.dup, "exception": c("exception"), "mail": c("mail"),
                       "job": c("job"), "dump": c("dump"), "timer": c("timer")}})
    }

    pub fn detail(&self) -> Value {
        let mut v = self.summary();
        let items: Vec<Value> = self
            .items
            .iter()
            .map(|i| json!({"kind": i.kind, "id": i.id, "off_ms": i.start() as i64 - self.start as i64, "dur_ms": i.dur,
                "title": i.title, "sub": i.sub, "q": i.q, "dup": i.dup, "page": page_of(i.kind)}))
            .collect();
        v["items"] = json!(items);
        v["span_ms"] = json!(self.span());
        v["request_page"] = json!(page_of("request"));
        v["request_q"] = json!(self.path);
        v["ai"] = json!(self.ai());
        v
    }

    /// The whole request as Markdown for pasting into an AI chat. Query bindings, headers and
    /// bodies are left out on purpose; dump values pass through the secret redactor.
    pub fn ai(&self) -> String {
        let when = chrono::DateTime::from_timestamp_millis(self.start as i64)
            .map(|d| d.to_rfc3339())
            .unwrap_or_default();
        let mut o = format!(
            "# Request timeline: {} {} (site {})\n\nStatus {}, {} ms, started {when}.",
            self.method,
            self.path,
            self.site,
            self.status,
            self.end - self.start
        );
        if let Some(id) = &self.request_id {
            o.push_str(&format!(" Request id {id}."));
        }
        o.push('\n');
        for (kind, label) in [
            ("query", "Queries"),
            ("exception", "Exceptions"),
            ("job", "Jobs"),
            ("mail", "Mail"),
            ("dump", "Dumps"),
            ("timer", "Timers"),
        ] {
            let total = self.counts.get(kind).copied().unwrap_or(0);
            if total == 0 {
                continue;
            }
            o.push_str(&format!(
                "\n## {label} ({total}{})\n",
                if kind == "query" && self.dup > 0 {
                    format!(", {} duplicate executions", self.dup)
                } else {
                    String::new()
                }
            ));
            let mine: Vec<&Item> = self.items.iter().filter(|i| i.kind == kind).collect();
            for i in mine.iter().take(40) {
                let off = i.start() as i64 - self.start as i64;
                o.push_str(&format!(
                    "- +{off} ms ({} ms){} {}{}\n",
                    i.dur,
                    if i.dup { " [repeated]" } else { "" },
                    i.title,
                    if i.sub.is_empty() {
                        String::new()
                    } else {
                        format!(" | {}", i.sub)
                    }
                ));
            }
            if total > 40 {
                o.push_str(&format!("- ... and {} more\n", total - 40));
            }
        }
        o.push_str("\nBindings, headers and bodies are not included.\n");
        o
    }
}

fn ring_item(kind: &'static str, p: &Value, at: u64) -> Item {
    let id = text(p, "id");
    let site = text(p, "site");
    match kind {
        "query" => {
            // `sql` is the parameterized text; `raw_sql` has bindings substituted in, so it is
            // only used after literals are stripped (shape), never verbatim.
            let sql = {
                let s = text(p, "sql");
                if s.is_empty() {
                    paddock_core::querydetect::shape(&text(p, "raw_sql"))
                } else {
                    s
                }
            };
            let shape = text(p, "shape");
            Item {
                kind,
                at,
                dur: num(p, &["time_ms", "duration_ms"]).unwrap_or(0.0).round() as u64,
                q: clip(&sql, 60),
                title: clip(&sql, 200),
                sub: String::new(),
                id,
                shape: if shape.is_empty() {
                    clip(&sql, 200)
                } else {
                    shape
                },
                dup: false,
            }
        }
        "timer" => {
            let name = text(p, "name");
            Item {
                kind,
                at,
                dur: p["elapsed_ms"].as_f64().unwrap_or(0.0).max(0.0).round() as u64,
                q: name.clone(),
                title: name,
                sub: String::new(),
                id,
                shape: String::new(),
                dup: false,
            }
        }
        "job" => {
            let name = text(p, "name");
            Item {
                kind,
                at,
                dur: 0,
                q: name.clone(),
                title: name,
                sub: clip(&text(p, "status"), 60),
                id,
                shape: String::new(),
                dup: false,
            }
        }
        _ => {
            let label = text(p, "label");
            let v = p["value"].to_string();
            let sub = clip(
                &reqlog::redact_body("application/json", &clip(&v, 2000)),
                200,
            );
            let title = if label.is_empty() {
                "dump".to_string()
            } else {
                label
            };
            Item {
                kind,
                at,
                dur: 0,
                q: if title == "dump" { site } else { title.clone() },
                title,
                sub,
                id,
                shape: String::new(),
                dup: false,
            }
        }
    }
}

/// Stitch everything into requests, newest first, at most `limit`. Pure: all inputs are passed in.
pub fn build(
    ring: &[Value],
    caps: &[CapRow],
    exc: &[ExcHit],
    mail: &[MailHit],
    limit: usize,
) -> Vec<Req> {
    let mk = |key: String,
              site: String,
              method: String,
              path: String,
              status: u16,
              end: u64,
              dur: u64,
              rid: Option<String>,
              cap: Option<u64>| Req {
        key,
        site,
        method,
        path,
        status,
        start: end.saturating_sub(dur),
        end,
        request_id: rid,
        capture_id: cap,
        items: Vec::new(),
        counts: BTreeMap::new(),
        dup: 0,
    };
    let mut reqs: Vec<Req> = Vec::new();
    let mut seen = HashSet::new();
    for p in ring.iter().filter(|p| p["type"] == "request") {
        let (site, rid) = (text(p, "site"), text(p, "request"));
        let Some(end) = p["received_at"].as_u64() else {
            continue;
        };
        let key = if rid.is_empty() {
            key_of(&site, 'n', &text(p, "id"))
        } else {
            key_of(&site, 'r', &rid)
        };
        if !seen.insert(key.clone()) {
            continue;
        }
        let method = {
            let m = text(p, "method");
            if m.is_empty() {
                "GET".into()
            } else {
                m.to_uppercase()
            }
        };
        let dur = num(p, &["time_ms", "duration_ms", "duration"])
            .unwrap_or(0.0)
            .round() as u64;
        let status = p["status"].as_u64().unwrap_or(0) as u16;
        reqs.push(mk(
            key,
            site,
            method,
            target_of(&text(p, "url")),
            status,
            end,
            dur,
            (!rid.is_empty()).then_some(rid),
            None,
        ));
    }
    let ring_n = reqs.len();
    let mut merged = vec![false; ring_n];
    for c in caps {
        let hit = (0..ring_n)
            .filter(|&i| {
                !merged[i]
                    && reqs[i].site == c.site
                    && reqs[i].method == c.method
                    && bare(&reqs[i].path) == bare(&c.target)
                    && reqs[i].end.abs_diff(c.end_ms) <= MATCH_MS
            })
            .min_by_key(|&i| reqs[i].end.abs_diff(c.end_ms));
        match hit {
            Some(i) => {
                merged[i] = true;
                let r = &mut reqs[i];
                (r.capture_id, r.status, r.end, r.start) = (
                    Some(c.id),
                    c.status,
                    c.end_ms,
                    c.end_ms.saturating_sub(c.dur_ms),
                );
            }
            None => reqs.push(mk(
                key_of(&c.site, 'c', &c.id.to_string()),
                c.site.clone(),
                c.method.clone(),
                c.target.clone(),
                c.status,
                c.end_ms,
                c.dur_ms,
                None,
                Some(c.id),
            )),
        }
    }
    reqs.sort_by_key(|r| std::cmp::Reverse(r.end));
    reqs.truncate(limit);

    let by_id: HashMap<(String, String), usize> = reqs
        .iter()
        .enumerate()
        .filter_map(|(i, r)| Some(((r.site.clone(), r.request_id.clone()?), i)))
        .collect();
    for p in ring {
        let kind = match p["type"].as_str().unwrap_or("") {
            "query" => "query",
            "dump" => "dump",
            "job" => "job",
            "measure" if p["action"] == "stop" && p["elapsed_ms"].is_number() => "timer",
            _ => continue,
        };
        let (site, rid) = (text(p, "site"), text(p, "request"));
        let Some(at) = p["received_at"].as_u64() else {
            continue;
        };
        let target = if rid.is_empty() {
            window(&reqs, |r| r.site == site, at, SLACK_MS)
        } else {
            by_id.get(&(site, rid)).copied()
        };
        if let Some(i) = target {
            reqs[i].add(ring_item(kind, p, at));
        }
    }
    for h in exc {
        if let Some(i) = window(&reqs, |r| r.site == h.site, h.at_ms, EXC_SLACK_MS) {
            reqs[i].add(Item {
                kind: "exception",
                at: h.at_ms,
                dur: 0,
                title: clip(&h.class, 200),
                sub: clip(&h.message, 200),
                id: h.id.clone(),
                q: clip(&h.class, 60),
                shape: String::new(),
                dup: false,
            });
        }
    }
    for m in mail {
        if let Some(i) = window(
            &reqs,
            |r| r.site == m.mailbox || m.mailbox == UNATTRIBUTED,
            m.at_ms,
            SLACK_MS,
        ) {
            reqs[i].add(Item {
                kind: "mail",
                at: m.at_ms,
                dur: 0,
                title: clip(&m.subject, 200),
                sub: format!("mailbox {}", m.mailbox),
                id: m.id.clone(),
                q: clip(&m.subject, 60),
                shape: String::new(),
                dup: false,
            });
        }
    }
    for r in &mut reqs {
        let mut n: HashMap<&str, u64> = HashMap::new();
        for i in r.items.iter().filter(|i| i.kind == "query") {
            *n.entry(i.shape.as_str()).or_default() += 1;
        }
        let rep: HashSet<String> = n
            .iter()
            .filter(|(_, c)| **c > 1)
            .map(|(s, _)| s.to_string())
            .collect();
        r.dup = n.values().filter(|c| **c > 1).map(|c| c - 1).sum();
        for i in r.items.iter_mut().filter(|i| i.kind == "query") {
            i.dup = rep.contains(&i.shape);
        }
        r.items.sort_by_key(|i| i.start());
    }
    reqs
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn handles(path: &str) -> bool {
    matches!(path, "/timeline" | "/timeline.json")
}

pub async fn handle(req: Request<hyper::body::Incoming>, dumps: &Dumps) -> Response<DumpsBody> {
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
    if req.method() != Method::GET {
        return plain(StatusCode::NOT_FOUND, "not found");
    }
    if req.uri().path() == "/timeline" {
        return crate::tinker::reply(StatusCode::OK, "text/html; charset=utf-8", PAGE);
    }
    let key = req
        .uri()
        .query()
        .and_then(|q| q.split('&').find_map(|p| p.strip_prefix("key=")))
        .map(str::to_string);
    let since = now_ms().saturating_sub(LOOKBACK_MS);
    let found = build(
        &dumps.snapshot(),
        &crate::requests::timeline_rows(500),
        &crate::exceptions::hits_since(since),
        &crate::mailview::since(since, MAIL_MAX),
        LIST_MAX,
    );
    let body = match key {
        Some(k) => match found.iter().find(|r| r.key == k) {
            Some(r) => r.detail(),
            None => return plain(StatusCode::NOT_FOUND, "not found"),
        },
        None => json!({"requests": found.iter().map(Req::summary).collect::<Vec<_>>()}),
    };
    crate::tinker::reply(StatusCode::OK, "application/json", &body.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A request event received (= ended) at `end`, running `dur` ms.
    fn request(site: &str, rid: &str, url: &str, end: u64, dur: u64) -> Value {
        json!({"type": "request", "site": site, "request": rid, "method": "get", "url": url, "status": 200, "time_ms": dur, "received_at": end, "id": end})
    }
    fn query(site: &str, rid: &str, sql: &str, at: u64, ms: u64) -> Value {
        json!({"type": "query", "site": site, "request": rid, "sql": sql, "shape": sql, "time_ms": ms, "received_at": at, "id": at})
    }
    fn only(r: &[Req]) -> &Req {
        assert_eq!(r.len(), 1, "expected exactly one request");
        &r[0]
    }
    fn n(r: &Req, k: &str) -> u64 {
        r.counts.get(k).copied().unwrap_or(0)
    }

    #[test]
    fn id_match_wins_over_time_and_never_falls_back_to_the_window() {
        let ring = vec![
            request("a", "r1", "/x", 10_000, 1000),
            request("a", "r2", "/y", 10_500, 400),
            // Belongs to r1 although it arrived long after r1 ended.
            query("a", "r1", "select 1", 60_000, 1),
            // Inside r2's window, but names r3, which is not in view: dropped, not misfiled.
            query("a", "r3", "select 2", 10_400, 1),
        ];
        let out = build(&ring, &[], &[], &[], 10);
        let r1 = out
            .iter()
            .find(|r| r.request_id.as_deref() == Some("r1"))
            .unwrap();
        let r2 = out
            .iter()
            .find(|r| r.request_id.as_deref() == Some("r2"))
            .unwrap();
        assert_eq!((n(r1, "query"), n(r2, "query")), (1, 0));
    }

    #[test]
    fn window_match_respects_site_and_both_bounds() {
        let caps = [CapRow {
            site: "a".into(),
            id: 1,
            end_ms: 10_000,
            dur_ms: 1000,
            method: "GET".into(),
            target: "/p".into(),
            status: 200,
        }];
        let ring = vec![
            query("a", "", "in", 9_500, 1),                     // inside
            query("a", "", "just before", 9_000 - SLACK_MS, 1), // start 9000, slack edge: in
            query("a", "", "too early", 9_000 - SLACK_MS - 1, 1),
            query("a", "", "just after", 10_000 + SLACK_MS, 1), // edge: in
            query("a", "", "too late", 10_000 + SLACK_MS + 1, 1),
            query("b", "", "other site", 9_500, 1),
        ];
        let out = build(&ring, &caps, &[], &[], 10);
        let r = only(&out);
        let titles: Vec<_> = r.items.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(titles.len(), 3, "{titles:?}");
        assert!(
            titles.contains(&"in")
                && titles.contains(&"just before")
                && titles.contains(&"just after")
        );
    }

    #[test]
    fn overlapping_windows_pick_the_request_that_started_last() {
        let caps = [
            CapRow {
                site: "a".into(),
                id: 1,
                end_ms: 10_000,
                dur_ms: 5000,
                method: "GET".into(),
                target: "/slow".into(),
                status: 200,
            },
            CapRow {
                site: "a".into(),
                id: 2,
                end_ms: 9_000,
                dur_ms: 500,
                method: "GET".into(),
                target: "/fast".into(),
                status: 200,
            },
        ];
        let out = build(&[query("a", "", "q", 8_800, 1)], &caps, &[], &[], 10);
        let fast = out.iter().find(|r| r.path == "/fast").unwrap();
        let slow = out.iter().find(|r| r.path == "/slow").unwrap();
        assert_eq!((n(fast, "query"), n(slow, "query")), (1, 0));
    }

    #[test]
    fn capture_merges_with_the_ring_request_within_bounds_only() {
        let ring = vec![request(
            "a",
            "r1",
            "https://a.test/orders?id=5&token=abc",
            10_000,
            800,
        )];
        let cap = |end, path: &str, id| CapRow {
            site: "a".into(),
            id,
            end_ms: end,
            dur_ms: 900,
            method: "GET".into(),
            target: path.into(),
            status: 500,
        };
        // Same site/method/path, 1.5 s apart: merged, capture supplies status and timing.
        let out = build(&ring, &[cap(11_500, "/orders?id=5", 7)], &[], &[], 10);
        let r = only(&out);
        assert_eq!(
            (
                r.capture_id,
                r.request_id.as_deref(),
                r.status,
                r.end,
                r.start
            ),
            (Some(7), Some("r1"), 500, 11_500, 10_600)
        );
        assert!(
            r.path.contains("token=%5BREDACTED%5D") || r.path.contains("[REDACTED]"),
            "{}",
            r.path
        );
        // Too far apart, or a different path: two separate requests.
        assert_eq!(
            build(
                &ring,
                &[cap(10_000 + MATCH_MS + 1, "/orders", 8)],
                &[],
                &[],
                10
            )
            .len(),
            2
        );
        assert_eq!(
            build(&ring, &[cap(10_000, "/other", 9)], &[], &[], 10).len(),
            2
        );
    }

    #[test]
    fn exceptions_and_mail_match_by_time_and_site() {
        let ring = vec![request("a", "r1", "/x", 10_000, 1000)];
        let exc = vec![
            ExcHit {
                site: "a".into(),
                id: "g1".into(),
                class: "Boom".into(),
                message: "bad".into(),
                at_ms: 9_500,
            },
            ExcHit {
                site: "a".into(),
                id: "g2".into(),
                class: "Old".into(),
                message: "x".into(),
                at_ms: 9_000 - EXC_SLACK_MS - 1,
            },
            ExcHit {
                site: "b".into(),
                id: "g3".into(),
                class: "Other".into(),
                message: "x".into(),
                at_ms: 9_500,
            },
        ];
        let mail = vec![
            MailHit {
                id: "1-1".into(),
                mailbox: "a".into(),
                subject: "Receipt".into(),
                at_ms: 9_900,
            },
            MailHit {
                id: "2-1".into(),
                mailbox: UNATTRIBUTED.into(),
                subject: "Loose".into(),
                at_ms: 9_900,
            },
            MailHit {
                id: "3-1".into(),
                mailbox: "b".into(),
                subject: "Not mine".into(),
                at_ms: 9_900,
            },
            MailHit {
                id: "4-1".into(),
                mailbox: "a".into(),
                subject: "Later".into(),
                at_ms: 10_000 + SLACK_MS + 1,
            },
        ];
        let out = build(&ring, &[], &exc, &mail, 10);
        let r = only(&out);
        assert_eq!((n(r, "exception"), n(r, "mail")), (1, 2));
        assert_eq!(
            r.items
                .iter()
                .find(|i| i.kind == "exception")
                .unwrap()
                .title,
            "Boom"
        );
    }

    #[test]
    fn queries_count_duplicates_by_shape_and_timers_use_elapsed() {
        let mut ring = vec![request("a", "r1", "/x", 10_000, 1000)];
        for i in 0..4 {
            ring.push(query(
                "a",
                "r1",
                "select * from users where id = ?",
                9_000 + i,
                2,
            ));
        }
        ring.push(query("a", "r1", "select 1", 9_100, 1));
        ring.push(json!({"type": "measure", "site": "a", "request": "r1", "name": "import", "action": "start", "received_at": 8_000}));
        ring.push(json!({"type": "measure", "site": "a", "request": "r1", "name": "import", "action": "stop", "elapsed_ms": 250.0, "received_at": 9_800}));
        ring.push(json!({"type": "job", "site": "a", "request": "r1", "name": "SendMail", "status": "queued", "received_at": 9_700}));
        let out = build(&ring, &[], &[], &[], 10);
        let r = only(&out);
        assert_eq!(
            (n(r, "query"), r.dup, n(r, "timer"), n(r, "job")),
            (5, 3, 1, 1)
        );
        assert_eq!(r.items.iter().filter(|i| i.dup).count(), 4);
        let t = r.items.iter().find(|i| i.kind == "timer").unwrap();
        assert_eq!((t.start(), t.dur), (9_550, 250));
        // Sorted by start time.
        assert!(r.items.windows(2).all(|w| w[0].start() <= w[1].start()));
    }

    #[test]
    fn per_kind_cap_bounds_memory_but_counts_stay_true() {
        let mut ring = vec![request("a", "r1", "/x", 10_000, 1000)];
        for i in 0..(PER_KIND as u64 + 20) {
            ring.push(query("a", "r1", "select 1", 9_000, i % 3));
        }
        let out = build(&ring, &[], &[], &[], 10);
        let r = only(&out);
        assert_eq!(n(r, "query"), PER_KIND as u64 + 20);
        assert_eq!(r.items.len(), PER_KIND);
    }

    #[test]
    fn limit_keeps_the_newest_and_ids_missing_from_ring_are_ignored() {
        let ring = vec![
            request("a", "old", "/o", 1_000, 10),
            request("a", "new", "/n", 9_000, 10),
            json!({"type": "query", "site": "a", "sql": "no time"}),
        ];
        let out = build(&ring, &[], &[], &[], 1);
        assert_eq!(only(&out).request_id.as_deref(), Some("new"));
    }

    #[test]
    fn keys_are_url_safe_and_distinct_per_kind() {
        assert_eq!(key_of("my site", 'r', "a/b?c=d&e"), "my_site~ra_b_c_d_e");
        assert_ne!(key_of("a", 'r', "1"), key_of("a", 'c', "1"));
        assert!(key_of("a", 'r', &"x".repeat(500)).len() < 100);
    }

    #[test]
    fn ai_text_has_the_findings_and_leaves_secrets_and_bindings_out() {
        let mut ring = vec![request("a", "r1", "/orders", 10_000, 812)];
        let mut q = query("a", "r1", "select * from users where id = ?", 9_000, 2);
        q["bindings"] = json!(["s3cret-binding"]);
        ring.push(q.clone());
        ring.push(q);
        ring.push(json!({"type": "dump", "site": "a", "request": "r1", "label": "cfg", "value": {"api_key": "sk_live_123", "n": 1}, "received_at": 9_500}));
        let exc = [ExcHit {
            site: "a".into(),
            id: "g".into(),
            class: "QueryException".into(),
            message: "boom".into(),
            at_ms: 9_900,
        }];
        let out = build(&ring, &[], &exc, &[], 10);
        let ai = only(&out).ai();
        assert!(
            ai.starts_with("# Request timeline: GET /orders (site a)"),
            "{ai}"
        );
        assert!(ai.contains("Status 200, 812 ms") && ai.contains("Request id r1"));
        assert!(ai.contains("## Queries (2, 1 duplicate executions)") && ai.contains("[repeated]"));
        assert!(ai.contains("QueryException | boom"));
        assert!(
            !ai.contains("s3cret-binding") && !ai.contains("sk_live_123"),
            "{ai}"
        );
        let d = only(&out).detail();
        assert_eq!(d["items"].as_array().unwrap().len(), 4);
        assert!(d["items"][0]["page"].as_str().is_some());
    }
}
