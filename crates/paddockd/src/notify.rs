//! Notification detection: turns the dumps stream into a handful of alerts worth
//! interrupting someone for — a failed job, an N+1 query, a route that just got
//! much slower than it usually is.
//!
//! Detection lives here, in the daemon, because it needs memory across requests
//! (a per-route baseline). Delivery does not: alerts are pushed back into the
//! dumps stream as `type:"alert"` events, and the app turns them into native
//! notifications. (The daemon runs under launchd, outside the GUI session, so it
//! can't reliably post them itself.)

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// Samples a route needs before its baseline is trusted.
const MIN_SAMPLES: u32 = 10;
/// A request is slow when it takes this many times its baseline…
const SLOW_FACTOR: f64 = 3.0;
/// …and at least this long, so a 2ms route going to 8ms stays quiet.
const SLOW_FLOOR_MS: f64 = 500.0;
/// Weight of the newest sample in the moving average.
const EWMA: f64 = 0.1;
/// The same alert for the same thing is shown at most this often.
const COOLDOWN: Duration = Duration::from_secs(300);

/// Hard caps on detector memory. Payloads come from any local process, so keys
/// (site, route, SQL) are attacker-shaped: bound the maps and the key length.
const MAX_ROUTES: usize = 2000;
const MAX_ALERT_KEYS: usize = 1000;
const MAX_KEY_PART: usize = 200;

fn clip(s: &str) -> String {
    s.chars().take(MAX_KEY_PART).collect()
}

#[derive(Default)]
pub struct Detector {
    routes: HashMap<(String, String), Route>,
    last_alert: HashMap<String, Instant>,
}

#[derive(Default)]
struct Route {
    mean_ms: f64,
    samples: u32,
}

impl Detector {
    /// Look at one received payload; return the alerts it triggers (usually none).
    pub fn observe(&mut self, p: &Value, now: Instant) -> Vec<Value> {
        let str_of = |k: &str| clip(p[k].as_str().unwrap_or(""));
        let site = str_of("site");
        let mut out = Vec::new();
        let mut alert = |this: &mut Self, key: String, kind: &str, title: String, body: String| {
            let fresh = this.last_alert.get(&key).map_or(true, |t| now.duration_since(*t) >= COOLDOWN);
            if fresh {
                if this.last_alert.len() >= MAX_ALERT_KEYS {
                    // Expired entries carry no information; drop them, and if
                    // that isn't enough, start over rather than grow.
                    this.last_alert.retain(|_, t| now.duration_since(*t) < COOLDOWN);
                    if this.last_alert.len() >= MAX_ALERT_KEYS {
                        this.last_alert.clear();
                    }
                }
                this.last_alert.insert(key, now);
                out.push(json!({"type": "alert", "kind": kind, "site": site, "title": title, "body": body}));
            }
        };
        match p["type"].as_str().unwrap_or("") {
            "job" if p["status"].as_str().is_some_and(|s| s.to_lowercase().contains("fail")) => {
                let name = str_of("name");
                alert(self, format!("job:{site}:{name}"), "job-failed", format!("Job failed · {site}"), name);
            }
            "n1" => {
                let sql: String = str_of("sql").chars().take(120).collect();
                let n = p["count"].as_u64().unwrap_or(0);
                alert(self, format!("n1:{site}:{sql}"), "n1", format!("N+1 query · {site}"), format!("{n}× {sql}"));
            }
            "request" => {
                let ms = ["time_ms", "duration_ms", "duration"].iter().find_map(|k| p[*k].as_f64());
                let route = if p["route"].as_str().is_some_and(|r| !r.is_empty()) { str_of("route") } else { str_of("url") };
                // `/users?page=2` and `/users?page=3` are one route.
                let route = route.split(['?', '#']).next().unwrap_or("").to_string();
                let known = self.routes.contains_key(&(site.clone(), route.clone()));
                if let (Some(ms), false) = (ms, route.is_empty() || (!known && self.routes.len() >= MAX_ROUTES)) {
                    let r = self.routes.entry((site.clone(), route.clone())).or_default();
                    let (mean, trusted) = (r.mean_ms, r.samples >= MIN_SAMPLES);
                    r.mean_ms = if r.samples == 0 { ms } else { mean + EWMA * (ms - mean) };
                    r.samples += 1;
                    if trusted && ms >= SLOW_FLOOR_MS && ms > mean * SLOW_FACTOR {
                        // Alert *before* the slow sample drags the baseline up
                        // far enough to hide the next one — it moved only by EWMA.
                        alert(self, format!("slow:{site}:{route}"), "slow-route", format!("Slow route · {site}"),
                            format!("{route} took {ms:.0} ms (usually {mean:.0} ms)"));
                    }
                }
            }
            _ => {}
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(ms: f64) -> Value {
        json!({"type": "request", "site": "app", "route": "/home", "time_ms": ms})
    }

    #[test]
    fn a_route_must_be_slow_against_its_own_baseline() {
        let (mut d, t) = (Detector::default(), Instant::now());
        for _ in 0..12 {
            assert!(d.observe(&req(100.0), t).is_empty());
        }
        // 3× baseline but under the floor: stay quiet.
        assert!(d.observe(&req(400.0), t).is_empty());
        let alerts = d.observe(&req(900.0), t);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0]["kind"], "slow-route");
        // Cooldown: the same route doesn't re-alert straight away.
        assert!(d.observe(&req(900.0), t).is_empty());
    }

    #[test]
    fn a_new_route_has_no_baseline_yet() {
        let (mut d, t) = (Detector::default(), Instant::now());
        assert!(d.observe(&req(5000.0), t).is_empty());
    }

    #[test]
    fn failed_jobs_and_n1_alert_once_per_cooldown() {
        let (mut d, t) = (Detector::default(), Instant::now());
        let job = json!({"type": "job", "site": "app", "name": "SendMail", "status": "Failed"});
        assert_eq!(d.observe(&job, t).len(), 1);
        assert!(d.observe(&job, t).is_empty());
        assert_eq!(d.observe(&job, t + COOLDOWN).len(), 1);
        assert!(d.observe(&json!({"type": "job", "status": "processed"}), t).is_empty());
        let n1 = json!({"type": "n1", "site": "app", "sql": "select * from users where id = ?", "count": 40});
        assert_eq!(d.observe(&n1, t).len(), 1);
    }

    #[test]
    fn state_stays_bounded_and_query_strings_collapse() {
        let (mut d, t) = (Detector::default(), Instant::now());
        for i in 0..(MAX_ROUTES + 500) {
            d.observe(&json!({"type": "request", "site": "a", "url": format!("/r{i}"), "time_ms": 1.0}), t);
            d.observe(&json!({"type": "job", "site": "a", "name": format!("J{i}"), "status": "failed"}), t);
        }
        assert!(d.routes.len() <= MAX_ROUTES);
        assert!(d.last_alert.len() <= MAX_ALERT_KEYS);
        let mut d = Detector::default();
        for i in 0..5 {
            d.observe(&json!({"type": "request", "site": "a", "url": format!("/users?page={i}"), "time_ms": 1.0}), t);
        }
        assert_eq!(d.routes.len(), 1);
    }

    #[test]
    fn alerts_never_trigger_alerts() {
        let mut d = Detector::default();
        assert!(d.observe(&json!({"type": "alert", "kind": "n1"}), Instant::now()).is_empty());
    }
}
