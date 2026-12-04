//! Performance rollups (Laravel Pulse style): per-route latency and the
//! costliest query shapes, aggregated from the `request` and `query` events the
//! dumps receiver already sees. Served at `http://127.0.0.1:9912/performance`.
//!
//! Everything is in memory since daemon start, and bounded: keys come from any
//! local process, so each table is capped (see [`MAX_ROUTES`], [`MAX_QUERIES`]).
//! Percentiles come from a fixed log-spaced histogram, so a route costs a few
//! hundred bytes however many requests it serves.

use std::collections::HashMap;

use serde_json::{json, Value};

const MAX_ROUTES: usize = 1000;
const MAX_QUERIES: usize = 1000;
const MAX_KEY: usize = 200;
/// Upper bounds (ms) of the latency buckets; the last bucket is open-ended.
const BOUNDS: [f64; 11] = [5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1000.0, 2500.0, 5000.0, f64::INFINITY];

#[derive(Default, Clone)]
struct Stat {
    count: u64,
    total_ms: f64,
    max_ms: f64,
    buckets: [u64; BOUNDS.len()],
}

impl Stat {
    fn add(&mut self, ms: f64) {
        self.count += 1;
        self.total_ms += ms;
        self.max_ms = self.max_ms.max(ms);
        let i = BOUNDS.iter().position(|b| ms <= *b).unwrap_or(BOUNDS.len() - 1);
        self.buckets[i] += 1;
    }

    /// Upper bound of the bucket holding the `q`th quantile (an over-estimate by
    /// at most one bucket, capped at the observed max).
    fn quantile(&self, q: f64) -> f64 {
        let want = (self.count as f64 * q).ceil().max(1.0) as u64;
        let mut seen = 0;
        for (i, n) in self.buckets.iter().enumerate() {
            seen += n;
            if seen >= want {
                return BOUNDS[i].min(self.max_ms);
            }
        }
        self.max_ms
    }
}

#[derive(Default)]
pub struct Perf {
    routes: HashMap<(String, String), Stat>,
    queries: HashMap<(String, String), Stat>,
}

/// Collapse a query to its shape: whitespace squeezed, literals and digit runs
/// replaced by `?`, so the same statement with different values is one row.
fn shape(sql: &str) -> String {
    let mut out = String::new();
    let mut chars = sql.chars().peekable();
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

fn bump(map: &mut HashMap<(String, String), Stat>, cap: usize, key: (String, String), ms: f64) {
    if !map.contains_key(&key) && map.len() >= cap {
        return; // table full: existing rows keep counting, new shapes are dropped
    }
    map.entry(key).or_default().add(ms);
}

impl Perf {
    pub fn observe(&mut self, p: &Value) {
        let s = |k: &str| p[k].as_str().unwrap_or("").chars().take(MAX_KEY).collect::<String>();
        let ms = ["time_ms", "duration_ms", "duration"].iter().find_map(|k| p[*k].as_f64());
        let Some(ms) = ms.filter(|m| m.is_finite() && *m >= 0.0) else { return };
        let site = s("site");
        match p["type"].as_str().unwrap_or("") {
            "request" => {
                let route = if p["route"].as_str().is_some_and(|r| !r.is_empty()) { s("route") } else { s("url") };
                let route = route.split(['?', '#']).next().unwrap_or("").to_string();
                if !route.is_empty() {
                    let method = s("method");
                    let key = if method.is_empty() { route } else { format!("{method} {route}") };
                    bump(&mut self.routes, MAX_ROUTES, (site, key), ms);
                }
            }
            "query" => {
                let sql = shape(p["sql"].as_str().or_else(|| p["raw_sql"].as_str()).unwrap_or(""));
                if !sql.is_empty() {
                    bump(&mut self.queries, MAX_QUERIES, (site, sql), ms);
                }
            }
            _ => {}
        }
    }

    pub fn json(&self) -> Value {
        let rows = |m: &HashMap<(String, String), Stat>, by_total: bool| {
            let mut v: Vec<_> = m.iter().collect();
            v.sort_by(|a, b| {
                let k = |s: &Stat| if by_total { s.total_ms } else { s.quantile(0.95) };
                k(b.1).total_cmp(&k(a.1))
            });
            v.into_iter()
                .take(50)
                .map(|((site, name), s)| {
                    json!({"site": site, "name": name, "count": s.count,
                           "avg": s.total_ms / s.count as f64, "p50": s.quantile(0.5),
                           "p95": s.quantile(0.95), "max": s.max_ms, "total": s.total_ms})
                })
                .collect::<Vec<_>>()
        };
        json!({"routes": rows(&self.routes, false), "queries": rows(&self.queries, true)})
    }
}

pub const PAGE: &str = include_str!("performance.html");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_shapes_ignore_literals_and_whitespace() {
        assert_eq!(
            shape("select  * from users where id = 42 and name = 'bob' and t1.x > 3.5"),
            "select * from users where id = ? and name = ? and t1.x > ?"
        );
        assert_eq!(shape("select * from users where id = 7"), shape("select *  from users where id = 99"));
    }

    #[test]
    fn percentiles_come_from_the_histogram() {
        let mut s = Stat::default();
        for _ in 0..95 {
            s.add(8.0);
        }
        for _ in 0..5 {
            s.add(900.0);
        }
        assert_eq!(s.quantile(0.5), 10.0);
        assert_eq!(s.quantile(0.95), 10.0);
        assert_eq!(s.quantile(0.99), 900.0); // capped at the observed max
    }

    #[test]
    fn routes_group_by_method_and_path_and_tables_stay_bounded() {
        let mut p = Perf::default();
        p.observe(&json!({"type": "request", "site": "a", "method": "GET", "url": "/u?page=1", "time_ms": 10.0}));
        p.observe(&json!({"type": "request", "site": "a", "method": "GET", "url": "/u?page=2", "time_ms": 30.0}));
        let j = p.json();
        assert_eq!(j["routes"].as_array().unwrap().len(), 1);
        assert_eq!(j["routes"][0]["count"], 2);
        for i in 0..(MAX_ROUTES + 200) {
            p.observe(&json!({"type": "request", "site": "a", "url": format!("/r{i}"), "time_ms": 1.0}));
        }
        assert!(p.routes.len() <= MAX_ROUTES);
        // Junk durations are ignored, not counted.
        p.observe(&json!({"type": "request", "site": "z", "url": "/x", "time_ms": -5.0}));
        assert!(!p.routes.contains_key(&("z".to_string(), "/x".to_string())));
    }
}
