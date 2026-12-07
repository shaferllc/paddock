//! Pulse: [`crate::perf`]'s rollups kept over TIME. The same `request`/`query`
//! events are folded into hourly buckets, flushed to `~/.paddock/state/pulse.json`
//! (mode 0600, atomic rename) every minute, and pruned to [`RETAIN_H`] hours.
//! Served at `http://127.0.0.1:9912/pulse`.
//!
//! Bounded: each hour keeps at most [`MAX_KEYS`] routes, [`MAX_KEYS`] query shapes
//! and [`MAX_SITES`] sites (existing rows keep counting, new keys are dropped), so
//! the file stays well under a few MB even on a busy machine.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::perf::{extract, Kind, Stat};

pub const RETAIN_H: u64 = 168;
const MAX_KEYS: usize = 150;
const MAX_SITES: usize = 50;
const SEP: char = '\u{1f}';
const CLASSES: [&str; 5] = ["1xx", "2xx", "3xx", "4xx", "5xx"];

#[derive(Default, Serialize, Deserialize)]
struct SiteStat {
    all: Stat,
    /// Replies per status class (1xx..5xx); only requests that carried a status.
    status: [u64; 5],
}

#[derive(Default, Serialize, Deserialize)]
struct Bucket {
    routes: HashMap<String, Stat>,
    queries: HashMap<String, Stat>,
    sites: HashMap<String, SiteStat>,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Pulse {
    /// Hour number (unix seconds / 3600) -> that hour's rollup.
    buckets: BTreeMap<u64, Bucket>,
    #[serde(skip)]
    dirty: bool,
}

pub fn hour_of(ms: u64) -> u64 {
    ms / 3_600_000
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn bump(map: &mut HashMap<String, Stat>, key: String, ms: f64) {
    if !map.contains_key(&key) && map.len() >= MAX_KEYS {
        return;
    }
    map.entry(key).or_default().add(ms);
}

fn class_of(status: u64) -> Option<usize> {
    (100..600)
        .contains(&status)
        .then(|| (status / 100 - 1) as usize)
}

impl Pulse {
    pub const fn new() -> Self {
        Pulse {
            buckets: BTreeMap::new(),
            dirty: false,
        }
    }

    /// Drop hours outside the retention window (and implausible future ones).
    fn prune(&mut self, now_h: u64) {
        let oldest = now_h.saturating_sub(RETAIN_H - 1);
        self.buckets.retain(|h, _| *h >= oldest && *h <= now_h + 1);
    }

    pub fn observe_at(&mut self, p: &Value, now: u64) {
        let Some((kind, site, name, ms)) = extract(p) else {
            return;
        };
        let h = hour_of(now);
        if !self.buckets.contains_key(&h) {
            self.buckets.insert(h, Bucket::default());
            self.prune(h);
        }
        let b = self.buckets.get_mut(&h).unwrap();
        self.dirty = true;
        match kind {
            Kind::Query => bump(&mut b.queries, format!("{site}{SEP}{name}"), ms),
            Kind::Route => {
                bump(&mut b.routes, format!("{site}{SEP}{name}"), ms);
                if !b.sites.contains_key(&site) && b.sites.len() >= MAX_SITES {
                    return;
                }
                let s = b.sites.entry(site).or_default();
                s.all.add(ms);
                if let Some(c) = p["status"].as_u64().and_then(class_of) {
                    s.status[c] += 1;
                }
            }
        }
    }

    /// Fold a previously saved file into this one (a restart's new hour may share
    /// a bucket with the saved one, so counts add instead of replacing).
    pub fn merge(&mut self, o: Pulse) {
        for (h, ob) in o.buckets {
            let b = self.buckets.entry(h).or_default();
            for (src, dst) in [(ob.routes, &mut b.routes), (ob.queries, &mut b.queries)] {
                for (k, s) in src {
                    if dst.contains_key(&k) || dst.len() < MAX_KEYS {
                        dst.entry(k).or_default().merge(&s);
                    }
                }
            }
            for (k, s) in ob.sites {
                if b.sites.contains_key(&k) || b.sites.len() < MAX_SITES {
                    let d = b.sites.entry(k).or_default();
                    d.all.merge(&s.all);
                    for (a, c) in d.status.iter_mut().zip(s.status) {
                        *a += c;
                    }
                }
            }
        }
        self.dirty = true;
    }

    fn window<'a>(&'a self, from_h: u64, to_h: u64) -> impl Iterator<Item = (&'a u64, &'a Bucket)> {
        self.buckets.range(from_h..=to_h)
    }

    /// `hours` = 1, 24 or 168: the window ends at the current hour.
    pub fn report(&self, hours: u64, now: u64) -> Value {
        let now_h = hour_of(now);
        let hours = hours.clamp(1, RETAIN_H);
        let from = now_h.saturating_sub(hours - 1);
        let sum = |pick: fn(&Bucket) -> &HashMap<String, Stat>, lo: u64, hi: u64| {
            let mut m: HashMap<&str, Stat> = HashMap::new();
            for (_, b) in self.window(lo, hi) {
                for (k, s) in pick(b) {
                    m.entry(k).or_default().merge(s);
                }
            }
            m
        };
        let routes = sum(|b| &b.routes, from, now_h);
        let (cur, prev) = (
            sum(|b| &b.routes, now_h, now_h),
            sum(
                |b| &b.routes,
                now_h.saturating_sub(1),
                now_h.saturating_sub(1),
            ),
        );
        let queries = sum(|b| &b.queries, from, now_h);
        fn split(k: &str) -> (&str, &str) {
            k.split_once(SEP).unwrap_or(("", k))
        }
        let rows = |m: &HashMap<&str, Stat>, by_total: bool, trend: bool| {
            let mut v: Vec<_> = m.iter().collect();
            v.sort_by(|a, b| {
                let k = |s: &Stat| {
                    if by_total {
                        s.total_ms
                    } else {
                        s.quantile(0.95)
                    }
                };
                k(b.1).total_cmp(&k(a.1))
            });
            v.into_iter()
                .take(20)
                .map(|(key, s)| {
                    let (site, name) = split(key);
                    let mut r = json!({"site": site, "name": name, "count": s.count, "avg": s.total_ms / s.count.max(1) as f64,
                        "p50": s.quantile(0.5), "p95": s.quantile(0.95), "max": s.max_ms, "total": s.total_ms});
                    if trend {
                        // `now`/`prev`: this hour vs the previous hour (null when it saw no traffic).
                        let at = |m: &HashMap<&str, Stat>| m.get(*key).filter(|s| s.count > 0).map(|s| json!({"count": s.count, "p95": s.quantile(0.95)}));
                        r["now"] = json!(at(&cur));
                        r["prev"] = json!(at(&prev));
                    }
                    r
                })
                .collect::<Vec<_>>()
        };

        // Per-site rollup + a sparkline series at hourly resolution (>= 24 points).
        let series_h = hours.max(24);
        let series_from = now_h.saturating_sub(series_h - 1);
        let mut names: Vec<&String> = self
            .window(from, now_h)
            .flat_map(|(_, b)| b.sites.keys())
            .collect();
        names.sort();
        names.dedup();
        let agg = |site: &str, lo: u64, hi: u64| {
            let (mut all, mut st) = (Stat::default(), [0u64; 5]);
            for (_, b) in self.window(lo, hi) {
                if let Some(s) = b.sites.get(site) {
                    all.merge(&s.all);
                    st.iter_mut().zip(s.status).for_each(|(a, c)| *a += c);
                }
            }
            (all, st)
        };
        let err_rate = |st: &[u64; 5]| {
            let n: u64 = st.iter().sum();
            if n == 0 {
                0.0
            } else {
                st[4] as f64 / n as f64
            }
        };
        let brief = |lo: u64, hi: u64, site: &str| {
            let (a, st) = agg(site, lo, hi);
            json!({"count": a.count, "p95": a.quantile(0.95), "err_rate": err_rate(&st)})
        };
        let mut total_status = [0u64; 5];
        let mut sites: Vec<Value> = names
            .into_iter()
            .map(|site| {
                let (all, st) = agg(site, from, now_h);
                total_status.iter_mut().zip(st).for_each(|(a, c)| *a += c);
                let series: Vec<Value> = (series_from..=now_h)
                    .map(|h| {
                        let (a, st) = agg(site, h, h);
                        json!({"t": h * 3_600_000, "count": a.count, "p95": a.quantile(0.95), "errors": st[4]})
                    })
                    .collect();
                json!({"site": site, "count": all.count, "avg": all.total_ms / all.count.max(1) as f64, "p95": all.quantile(0.95),
                    "err_rate": err_rate(&st), "status": status_json(&st), "series": series,
                    "now": brief(now_h, now_h, site), "prev": brief(now_h.saturating_sub(1), now_h.saturating_sub(1), site)})
            })
            .collect();
        sites.sort_by(|a, b| b["count"].as_u64().cmp(&a["count"].as_u64()));
        json!({
            "range": hours, "now_h": now_h, "hours_stored": self.buckets.len(), "retain": RETAIN_H,
            "slowest": rows(&routes, false, true), "heaviest": rows(&routes, true, true), "queries": rows(&queries, true, false),
            "sites": sites, "status": status_json(&total_status), "err_rate": err_rate(&total_status),
        })
    }
}

fn status_json(st: &[u64; 5]) -> Value {
    CLASSES
        .iter()
        .zip(st)
        .map(|(k, v)| (k.to_string(), json!(v)))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

// ---- persistence -----------------------------------------------------------------------

/// Write `bytes` to `path` as a 0600 file, atomically (temp file + rename).
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

impl Pulse {
    fn save_to(&mut self, path: &Path) -> std::io::Result<()> {
        write_private(path, &serde_json::to_vec(self)?)?;
        self.dirty = false;
        Ok(())
    }

    /// A missing or corrupt file is an empty history, never an error.
    fn load_from(path: &Path) -> Pulse {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
}

static PULSE: Mutex<Pulse> = Mutex::new(Pulse::new());

fn file() -> Option<std::path::PathBuf> {
    paddock_core::paths::state_dir(None)
        .ok()
        .map(|d| d.join("pulse.json"))
}

/// Called for every ingested event (right beside `perf::observe`).
pub fn observe(p: &Value) {
    PULSE.lock().unwrap().observe_at(p, now_ms());
}

/// Load the saved history, then flush every minute while something changed.
pub async fn run() {
    let Some(path) = file() else { return };
    let saved = Pulse::load_from(&path);
    {
        let mut g = PULSE.lock().unwrap();
        g.merge(saved);
        g.prune(hour_of(now_ms()));
        g.dirty = false;
    }
    let mut tick = tokio::time::interval(Duration::from_secs(60));
    loop {
        tick.tick().await;
        let mut g = PULSE.lock().unwrap();
        if g.dirty {
            g.prune(hour_of(now_ms()));
            if let Err(e) = g.save_to(&path) {
                tracing::warn!(error = %e, "pulse: could not save");
            }
        }
    }
}

// ---- viewer ------------------------------------------------------------------------------

pub const PAGE: &str = include_str!("pulse.html");

pub fn handles(path: &str) -> bool {
    matches!(path, "/pulse" | "/pulse.json")
}

pub async fn handle(
    req: hyper::Request<hyper::body::Incoming>,
) -> hyper::Response<crate::dumps::DumpsBody> {
    use hyper::{Method, StatusCode};
    let hdr = |n: &str| {
        req.headers()
            .get(n)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    if !crate::tinker::same_origin(
        hdr("host").as_deref(),
        hdr("origin").as_deref(),
        crate::dumps::port(),
    ) {
        return crate::tinker::reply(StatusCode::FORBIDDEN, "text/plain", "forbidden");
    }
    match (req.method(), req.uri().path()) {
        (&Method::GET, "/pulse") => {
            crate::tinker::reply(StatusCode::OK, "text/html; charset=utf-8", PAGE)
        }
        (&Method::GET, "/pulse.json") => {
            let hours = match req
                .uri()
                .query()
                .unwrap_or("")
                .split('&')
                .find_map(|kv| kv.strip_prefix("range="))
            {
                Some("1h") => 1,
                Some("7d") => 168,
                _ => 24,
            };
            let body = PULSE.lock().unwrap().report(hours, now_ms()).to_string();
            crate::tinker::reply(StatusCode::OK, "application/json", &body)
        }
        _ => crate::tinker::reply(StatusCode::NOT_FOUND, "text/plain", "not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: u64 = 3_600_000;
    fn req(site: &str, url: &str, status: u64, ms: f64) -> Value {
        json!({"type": "request", "site": site, "method": "GET", "url": url, "status": status, "time_ms": ms})
    }

    #[test]
    fn events_land_in_the_hour_they_happened() {
        assert_eq!(hour_of(0), 0);
        assert_eq!(hour_of(H - 1), 0);
        assert_eq!(hour_of(H), 1);
        let mut p = Pulse::new();
        let t = 100 * H;
        p.observe_at(&req("a", "/x", 200, 10.0), t + 5);
        p.observe_at(&req("a", "/x", 500, 30.0), t + H - 1);
        p.observe_at(&req("a", "/x", 200, 10.0), t + H);
        assert_eq!(p.buckets.len(), 2);
        assert_eq!(p.buckets[&100].sites["a"].all.count, 2);
        assert_eq!(p.buckets[&100].sites["a"].status, [0, 1, 0, 0, 1]);
        // Junk: no duration, absurd status.
        p.observe_at(&json!({"type": "request", "site": "a", "url": "/y"}), t);
        p.observe_at(&req("a", "/z", 999, 1.0), t);
        assert_eq!(p.buckets[&100].sites["a"].status.iter().sum::<u64>(), 2);
    }

    #[test]
    fn old_hours_are_pruned_and_tables_stay_bounded() {
        let mut p = Pulse::new();
        let now = 1000 * H;
        p.observe_at(&req("a", "/old", 200, 1.0), (1000 - RETAIN_H) * H); // exactly one hour too old
        p.observe_at(&req("a", "/edge", 200, 1.0), (1000 - RETAIN_H + 1) * H);
        p.observe_at(&req("a", "/now", 200, 1.0), now);
        assert!(!p.buckets.contains_key(&(1000 - RETAIN_H)));
        assert!(p.buckets.contains_key(&(1000 - RETAIN_H + 1)));
        assert_eq!(p.buckets.len(), 2); // the "old" event pruned itself when "now" arrived
        for i in 0..(MAX_KEYS + 50) {
            p.observe_at(&req("a", &format!("/r{i}"), 200, 1.0), now);
        }
        for i in 0..(MAX_SITES + 20) {
            p.observe_at(&req(&format!("s{i}"), "/", 200, 1.0), now);
        }
        assert!(p.buckets[&1000].routes.len() <= MAX_KEYS);
        assert!(p.buckets[&1000].sites.len() <= MAX_SITES);
    }

    #[test]
    fn restart_merges_the_saved_file_into_the_live_hour() {
        let dir = std::env::temp_dir().join(format!("pulse-test-{}", std::process::id()));
        let path = dir.join("state").join("pulse.json");
        let now = 50 * H;
        let mut before = Pulse::new();
        before.observe_at(&req("a", "/x", 200, 10.0), now);
        before.observe_at(&req("a", "/x", 200, 10.0), now - H);
        before.save_to(&path).unwrap();
        assert!(!before.dirty);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!path.with_extension("json.tmp").exists());

        let mut after = Pulse::new(); // the new daemon already saw one request this hour
        after.observe_at(&req("a", "/x", 500, 900.0), now);
        after.merge(Pulse::load_from(&path));
        assert_eq!(after.buckets[&50].sites["a"].all.count, 2);
        assert_eq!(after.buckets[&50].sites["a"].status, [0, 1, 0, 0, 1]);
        assert_eq!(after.buckets[&50].routes["a\u{1f}GET /x"].max_ms, 900.0);
        assert_eq!(after.buckets[&49].sites["a"].all.count, 1);
        // Corrupt or missing files are an empty history.
        std::fs::write(&path, b"{nope").unwrap();
        assert!(Pulse::load_from(&path).buckets.is_empty());
        assert!(Pulse::load_from(&dir.join("absent.json"))
            .buckets
            .is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rate_percentile_and_error_aggregation_span_the_window() {
        let mut p = Pulse::new();
        let now = 300 * H + 5;
        for _ in 0..95 {
            p.observe_at(&req("a", "/fast", 200, 8.0), now - 2 * H);
        }
        for _ in 0..5 {
            p.observe_at(&req("a", "/slow", 503, 900.0), now - 2 * H);
        }
        p.observe_at(&req("a", "/slow", 200, 400.0), now - H); // previous hour
        p.observe_at(&req("a", "/slow", 200, 100.0), now); // this hour
        p.observe_at(&json!({"type": "query", "site": "a", "sql": "select * from t where id = 1", "time_ms": 50.0}), now);

        let day = p.report(24, now);
        let a = &day["sites"][0];
        assert_eq!(
            (a["site"].as_str(), a["count"].as_u64()),
            (Some("a"), Some(102))
        );
        assert_eq!(a["status"]["5xx"], 5);
        assert!((day["err_rate"].as_f64().unwrap() - 5.0 / 102.0).abs() < 1e-9);
        assert_eq!(a["series"].as_array().unwrap().len(), 24);
        assert_eq!(a["series"][23]["count"], 1);
        assert_eq!(a["series"][21]["count"], 100);
        assert_eq!(a["series"][21]["errors"], 5);
        // p95 of the window sits in the fast bucket's tail; the slow route's p95 is its own.
        assert_eq!(day["slowest"][0]["name"], "GET /slow");
        assert_eq!(day["slowest"][0]["p95"], 900.0);
        assert_eq!(day["heaviest"][0]["name"], "GET /slow"); // 5*900+400+100 beats 95*8
        assert_eq!(day["slowest"][0]["now"]["count"], 1);
        assert_eq!(day["slowest"][0]["prev"]["count"], 1);
        assert_eq!(a["now"]["count"], 1);
        assert_eq!(a["prev"]["count"], 1);
        assert_eq!(day["queries"][0]["count"], 1);
        // The 1h window sees only the current hour; 7d sees everything and has 168 points.
        let hour = p.report(1, now);
        assert_eq!(hour["sites"][0]["count"], 1);
        assert_eq!(hour["sites"][0]["series"].as_array().unwrap().len(), 24);
        assert_eq!(
            p.report(168, now)["sites"][0]["series"]
                .as_array()
                .unwrap()
                .len(),
            168
        );
        assert_eq!(p.report(24, 9999 * H)["sites"].as_array().unwrap().len(), 0);
    }
}
