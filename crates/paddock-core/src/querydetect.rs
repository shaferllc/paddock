//! N+1 and slow-query detection, as a pure state machine (no I/O, no clock).
//!
//! Feed it one query at a time; it groups them by (site, request id) and by SQL
//! *shape* ([`shape`]), and reports a shape run [`Thresholds::n1_min_repeats`]
//! times inside one request as an N+1, and any single query at or over
//! [`Thresholds::slow_query_ms`] as slow. Payloads come from any local process,
//! so every key is clipped and every table capped; the oldest request is evicted.

use std::collections::{HashMap, VecDeque};

use serde::Serialize;
use serde_json::Value;

/// Requests tracked at once; the oldest is evicted past this.
pub const MAX_REQUESTS: usize = 512;
/// Distinct shapes tracked per request; new shapes past this are ignored.
pub const MAX_SHAPES: usize = 64;
/// Longest shape / site / request id kept, in chars.
pub const MAX_KEY: usize = 200;
/// Only this much of a statement is ever scanned.
const MAX_SQL: usize = 8192;

/// Detector thresholds, already clamped to sane ranges (see `DetectorConfig`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    pub n1_min_repeats: u32,
    pub slow_query_ms: f64,
    pub slow_route_floor_ms: f64,
    pub slow_route_factor: f64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Thresholds {
            n1_min_repeats: 10,
            slow_query_ms: 100.0,
            slow_route_floor_ms: 500.0,
            slow_route_factor: 3.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Finding {
    N1 {
        site: String,
        request: String,
        shape: String,
        count: u32,
        total_ms: f64,
    },
    SlowQuery {
        site: String,
        request: String,
        shape: String,
        ms: f64,
    },
}

/// Collapse a query to its shape: whitespace squeezed, literals and digit runs
/// replaced by `?`, so the same statement with different values is one row.
pub fn shape(sql: &str) -> String {
    let mut out = String::new();
    let mut chars = sql.chars().take(MAX_SQL).peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' => {
                for d in chars.by_ref() {
                    if d == c {
                        break;
                    }
                }
                out.push('?');
            }
            c if c.is_ascii_digit() => {
                if out.ends_with(|p: char| p.is_alphanumeric() || p == '_') {
                    out.push(c); // part of an identifier like `t1`
                } else {
                    // A numeric literal: digits, and a `.` only when digits follow.
                    loop {
                        match chars.peek() {
                            Some(d) if d.is_ascii_digit() => {
                                chars.next();
                            }
                            Some('.') => {
                                let mut ahead = chars.clone();
                                ahead.next();
                                if ahead.peek().is_some_and(|d| d.is_ascii_digit()) {
                                    chars.next();
                                } else {
                                    break;
                                }
                            }
                            _ => break,
                        }
                    }
                    out.push('?');
                }
            }
            c if c.is_whitespace() => {
                if !out.ends_with(' ') && !out.is_empty() {
                    out.push(' ');
                }
            }
            c => out.push(c),
        }
        if out.chars().count() >= MAX_KEY {
            break;
        }
    }
    out.trim_end().to_string()
}

fn clip(s: &str) -> String {
    s.chars().take(MAX_KEY).collect()
}

#[derive(Default)]
struct Shape {
    count: u32,
    total_ms: f64,
}

pub struct QueryDetector {
    th: Thresholds,
    requests: HashMap<(String, String), HashMap<String, Shape>>,
    order: VecDeque<(String, String)>,
}

impl Default for QueryDetector {
    fn default() -> Self {
        Self::new(Thresholds::default())
    }
}

impl QueryDetector {
    pub fn new(th: Thresholds) -> Self {
        QueryDetector {
            th,
            requests: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    /// Observe one query. An empty `request` can't be grouped, so it is only
    /// checked for slowness. Returns what this query newly makes true: a slow
    /// query, and/or an N+1 the moment a shape reaches the repeat threshold
    /// (once per shape per request).
    pub fn observe(&mut self, site: &str, request: &str, sql: &str, ms: f64) -> Vec<Finding> {
        let shape_s = shape(sql);
        if shape_s.is_empty() {
            return Vec::new();
        }
        let (site, request) = (clip(site), clip(request));
        let ms = if ms.is_finite() && ms >= 0.0 { ms } else { 0.0 };
        let mut out = Vec::new();
        if ms >= self.th.slow_query_ms {
            out.push(Finding::SlowQuery {
                site: site.clone(),
                request: request.clone(),
                shape: shape_s.clone(),
                ms,
            });
        }
        if request.is_empty() {
            return out;
        }
        let key = (site.clone(), request.clone());
        if !self.requests.contains_key(&key) {
            if self.order.len() >= MAX_REQUESTS {
                if let Some(old) = self.order.pop_front() {
                    self.requests.remove(&old);
                }
            }
            self.order.push_back(key.clone());
        }
        let shapes = self.requests.entry(key).or_default();
        if !shapes.contains_key(&shape_s) && shapes.len() >= MAX_SHAPES {
            return out;
        }
        let s = shapes.entry(shape_s.clone()).or_default();
        s.count = s.count.saturating_add(1);
        s.total_ms += ms;
        if s.count == self.th.n1_min_repeats {
            out.push(Finding::N1 {
                site,
                request,
                shape: shape_s,
                count: s.count,
                total_ms: s.total_ms,
            });
        }
        out
    }

    /// Feed a dumps-stream payload; non-`query` payloads are ignored. The one
    /// place that knows the event's field names (`request`, `sql`/`raw_sql`,
    /// `time_ms`).
    pub fn observe_event(&mut self, p: &Value) -> Vec<Finding> {
        if p["type"] != "query" {
            return Vec::new();
        }
        let sql = p["sql"]
            .as_str()
            .or_else(|| p["raw_sql"].as_str())
            .unwrap_or("");
        let request = match &p["request"] {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        };
        let ms = ["time_ms", "duration_ms"]
            .iter()
            .find_map(|k| p[*k].as_f64())
            .unwrap_or(0.0);
        self.observe(p["site"].as_str().unwrap_or(""), &request, sql, ms)
    }

    /// Every shape currently at or over the repeat threshold, with its running
    /// count (unlike [`Self::observe`], which reports the crossing).
    pub fn n1_now(&self) -> Vec<Finding> {
        let mut v: Vec<_> = self
            .requests
            .iter()
            .flat_map(|((site, request), shapes)| {
                shapes
                    .iter()
                    .filter(|(_, s)| s.count >= self.th.n1_min_repeats)
                    .map(move |(sh, s)| Finding::N1 {
                        site: site.clone(),
                        request: request.clone(),
                        shape: sh.clone(),
                        count: s.count,
                        total_ms: s.total_ms,
                    })
            })
            .collect();
        v.sort_by_key(|f| match f {
            Finding::N1 { count, .. } => std::cmp::Reverse(*count),
            _ => std::cmp::Reverse(0),
        });
        v
    }

    pub fn tracked_requests(&self) -> usize {
        self.requests.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn query_shapes_ignore_literals_and_whitespace() {
        assert_eq!(
            shape("select  * from users where id = 42 and name = 'bob' and t1.x > 3.5"),
            "select * from users where id = ? and name = ? and t1.x > ?"
        );
        assert_eq!(
            shape("select * from users where id = 7"),
            shape("select *  from users where id = 99")
        );
    }

    #[test]
    fn a_shape_repeated_in_one_request_is_flagged_once() {
        let mut d = QueryDetector::default();
        let mut n1 = 0;
        for i in 0..25 {
            n1 += d
                .observe(
                    "app",
                    "r1",
                    &format!("select * from users where id = {i}"),
                    1.0,
                )
                .len();
        }
        assert_eq!(n1, 1);
        assert!(matches!(&d.n1_now()[0], Finding::N1 { count: 25, .. }));
        // Same shape spread over requests, or below the threshold: nothing.
        let mut d = QueryDetector::default();
        for i in 0..40 {
            assert!(d
                .observe("app", &format!("r{i}"), "select 1 from t", 1.0)
                .is_empty());
        }
        for _ in 0..9 {
            assert!(d.observe("app", "x", "select * from a", 1.0).is_empty());
        }
        assert!(d.n1_now().is_empty());
    }

    #[test]
    fn slow_queries_need_no_request_id() {
        let mut d = QueryDetector::default();
        assert!(d.observe("a", "", "select 1", 99.9).is_empty());
        assert!(matches!(
            &d.observe("a", "", "select 2", 100.0)[..],
            [Finding::SlowQuery { .. }]
        ));
    }

    #[test]
    fn events_are_parsed_and_non_queries_ignored() {
        let mut d = QueryDetector::new(Thresholds {
            n1_min_repeats: 2,
            ..Default::default()
        });
        let q = json!({"type": "query", "site": "s", "request": 7, "raw_sql": "select 1", "time_ms": 150.0});
        let f = d.observe_event(&q);
        assert!(matches!(&f[..], [Finding::SlowQuery { request, .. }] if request == "7"));
        assert!(matches!(
            &d.observe_event(&q)[..],
            [Finding::SlowQuery { .. }, Finding::N1 { count: 2, .. }]
        ));
        assert!(d
            .observe_event(&json!({"type": "request", "sql": "select 1"}))
            .is_empty());
        assert!(d.observe_event(&json!("junk")).is_empty());
        assert!(d
            .observe_event(&json!({"type": "query", "sql": 5, "request": [1]}))
            .is_empty());
    }

    #[test]
    fn hostile_input_stays_bounded() {
        let mut d = QueryDetector::default();
        for i in 0..(MAX_REQUESTS * 3) {
            d.observe("s", &format!("req-{i}"), "select 1", f64::NAN);
        }
        assert_eq!(d.tracked_requests(), MAX_REQUESTS);
        for i in 0..(MAX_SHAPES * 3) {
            d.observe("s", "one", &format!("select c{i}x from t{i}x"), -5.0);
        }
        assert!(d.requests[&("s".to_string(), "one".to_string())].len() <= MAX_SHAPES);
        // Huge keys and statements are clipped, not stored whole.
        let big = "x".repeat(1_000_000);
        d.observe(&big, &big, &format!("select '{big}"), 1.0);
        assert!(d
            .requests
            .keys()
            .all(|(a, b)| a.len() <= MAX_KEY && b.len() <= MAX_KEY));
        assert!(
            shape(&format!("select {}", "a ".repeat(1_000_000)))
                .chars()
                .count()
                <= MAX_KEY + 1
        );
        // Non-finite / negative durations are never slow.
        assert!(d.observe("s", "z", "select 9", f64::INFINITY).is_empty());
    }

    #[test]
    fn the_threshold_is_configurable() {
        let mut d = QueryDetector::new(Thresholds {
            n1_min_repeats: 3,
            slow_query_ms: 5.0,
            ..Default::default()
        });
        d.observe("a", "r", "select 1 from t", 1.0);
        d.observe("a", "r", "select 2 from t", 1.0);
        assert!(matches!(
            &d.observe("a", "r", "select 3 from t", 6.0)[..],
            [Finding::SlowQuery { .. }, Finding::N1 { .. }]
        ));
    }
}
