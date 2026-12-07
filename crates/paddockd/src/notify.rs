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

use paddock_core::querydetect::{shape, Finding, QueryDetector, Thresholds};
use serde_json::{json, Value};

/// Samples a route needs before its baseline is trusted.
const MIN_SAMPLES: u32 = 10;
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

/// N+1 alerts are keyed by query *shape*, so the same N+1 reported by the
/// pure detector and by the app package (`type:"n1"`) shares one cooldown.
fn n1_key(site: &str, sql: &str) -> String {
    format!(
        "n1:{site}:{}",
        shape(sql).chars().take(120).collect::<String>()
    )
}

pub struct Detector {
    th: Thresholds,
    queries: QueryDetector,
    routes: HashMap<(String, String), Route>,
    last_alert: HashMap<String, Instant>,
}

impl Default for Detector {
    fn default() -> Self {
        Self::new(Thresholds::default())
    }
}

#[derive(Default)]
struct Route {
    mean_ms: f64,
    samples: u32,
}

/// Which environments may raise alerts: `PADDOCK_ALERT_ENVS=production,staging` (default: all).
pub(crate) fn env_alerts(env: &str) -> bool {
    match paddock_core::env::var("PADDOCK_ALERT_ENVS") {
        Some(list) if !list.trim().is_empty() => list
            .split(',')
            .any(|e| paddock_core::ingest::normalize_env(e) == env),
        _ => true,
    }
}

/// `Title · site` becomes `Title · site [production]` for anything not local.
pub(crate) fn tag_title(title: String, env: &str) -> String {
    if env == paddock_core::ingest::LOCAL {
        title
    } else {
        format!("{title} [{env}]")
    }
}

impl Detector {
    pub fn new(th: Thresholds) -> Self {
        Detector {
            th,
            queries: QueryDetector::new(th),
            routes: HashMap::new(),
            last_alert: HashMap::new(),
        }
    }

    /// Look at one received payload; return the alerts it triggers (usually none).
    pub fn observe(&mut self, p: &Value, now: Instant) -> Vec<Value> {
        let str_of = |k: &str| clip(p[k].as_str().unwrap_or(""));
        let site = str_of("site");
        let env = paddock_core::ingest::normalize_env(p["environment"].as_str().unwrap_or(""));
        let mut out = Vec::new();
        let mut alert = |this: &mut Self, key: String, kind: &str, title: String, body: String| {
            let fresh = this
                .last_alert
                .get(&key)
                .map_or(true, |t| now.duration_since(*t) >= COOLDOWN);
            if fresh {
                if this.last_alert.len() >= MAX_ALERT_KEYS {
                    // Expired entries carry no information; drop them, and if
                    // that isn't enough, start over rather than grow.
                    this.last_alert
                        .retain(|_, t| now.duration_since(*t) < COOLDOWN);
                    if this.last_alert.len() >= MAX_ALERT_KEYS {
                        this.last_alert.clear();
                    }
                }
                this.last_alert.insert(key, now);
                if env_alerts(&env) {
                    out.push(json!({"type": "alert", "kind": kind, "site": site, "title": tag_title(title, &env), "body": body, "environment": env}));
                }
            }
        };
        match p["type"].as_str().unwrap_or("") {
            "job"
                if p["status"]
                    .as_str()
                    .is_some_and(|s| s.to_lowercase().contains("fail")) =>
            {
                let name = str_of("name");
                alert(
                    self,
                    format!("job:{site}:{name}"),
                    "job-failed",
                    format!("Job failed · {site}"),
                    name,
                );
            }
            "n1" => {
                let sql: String = str_of("sql").chars().take(120).collect();
                let n = p["count"].as_u64().unwrap_or(0);
                alert(
                    self,
                    n1_key(&site, &sql),
                    "n1",
                    format!("N+1 query · {site}"),
                    format!("{n}× {sql}"),
                );
            }
            "query" => {
                for f in self.queries.observe_event(p) {
                    if let Finding::N1 { shape, count, .. } = f {
                        alert(
                            self,
                            n1_key(&site, &shape),
                            "n1",
                            format!("N+1 query · {site}"),
                            format!("{count}× {shape}"),
                        );
                    }
                }
            }
            "request" => {
                let ms = ["time_ms", "duration_ms", "duration"]
                    .iter()
                    .find_map(|k| p[*k].as_f64());
                let route = if p["route"].as_str().is_some_and(|r| !r.is_empty()) {
                    str_of("route")
                } else {
                    str_of("url")
                };
                // `/users?page=2` and `/users?page=3` are one route.
                let route = route.split(['?', '#']).next().unwrap_or("").to_string();
                let known = self.routes.contains_key(&(site.clone(), route.clone()));
                if let (Some(ms), false) = (
                    ms,
                    route.is_empty() || (!known && self.routes.len() >= MAX_ROUTES),
                ) {
                    let r = self
                        .routes
                        .entry((site.clone(), route.clone()))
                        .or_default();
                    let (mean, trusted) = (r.mean_ms, r.samples >= MIN_SAMPLES);
                    r.mean_ms = if r.samples == 0 {
                        ms
                    } else {
                        mean + EWMA * (ms - mean)
                    };
                    r.samples += 1;
                    if trusted
                        && ms >= self.th.slow_route_floor_ms
                        && ms > mean * self.th.slow_route_factor
                    {
                        // Alert *before* the slow sample drags the baseline up
                        // far enough to hide the next one — it moved only by EWMA.
                        alert(
                            self,
                            format!("slow:{site}:{route}"),
                            "slow-route",
                            format!("Slow route · {site}"),
                            format!("{route} took {ms:.0} ms (usually {mean:.0} ms)"),
                        );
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
        assert!(d
            .observe(&json!({"type": "job", "status": "processed"}), t)
            .is_empty());
        let n1 = json!({"type": "n1", "site": "app", "sql": "select * from users where id = ?", "count": 40});
        assert_eq!(d.observe(&n1, t).len(), 1);
    }

    fn q(i: u32, req: &str) -> Value {
        json!({"type": "query", "site": "app", "request": req, "sql": format!("select * from users where id = {i}"), "time_ms": 1.0})
    }

    #[test]
    fn repeated_queries_raise_one_n1_alert_deduped_against_the_package() {
        let (mut d, t) = (Detector::default(), Instant::now());
        let alerts: Vec<_> = (0..30).flat_map(|i| d.observe(&q(i, "r1"), t)).collect();
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0]["kind"], "n1");
        assert!(alerts[0]["body"]
            .as_str()
            .unwrap()
            .starts_with("10× select * from users where id = ?"));
        // The package reporting the same N+1 (raw SQL, different literals) stays quiet.
        let pkg = json!({"type": "n1", "site": "app", "sql": "select * from users where id = 5", "count": 30});
        assert!(d.observe(&pkg, t).is_empty());
        // And the other order: package first, then the detector.
        let mut d = Detector::default();
        assert_eq!(d.observe(&pkg, t).len(), 1);
        assert!((0..30).all(|i| d.observe(&q(i, "r1"), t).is_empty()));
    }

    #[test]
    fn thresholds_come_from_config() {
        let th = Thresholds {
            n1_min_repeats: 3,
            slow_route_floor_ms: 50.0,
            slow_route_factor: 2.0,
            ..Default::default()
        };
        let (mut d, t) = (Detector::new(th), Instant::now());
        assert_eq!((0..3).flat_map(|i| d.observe(&q(i, "r"), t)).count(), 1);
        for _ in 0..12 {
            d.observe(&req(10.0), t);
        }
        assert_eq!(d.observe(&req(60.0), t).len(), 1);
    }

    #[test]
    fn state_stays_bounded_and_query_strings_collapse() {
        let (mut d, t) = (Detector::default(), Instant::now());
        for i in 0..(MAX_ROUTES + 500) {
            d.observe(
                &json!({"type": "request", "site": "a", "url": format!("/r{i}"), "time_ms": 1.0}),
                t,
            );
            d.observe(
                &json!({"type": "job", "site": "a", "name": format!("J{i}"), "status": "failed"}),
                t,
            );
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
        assert!(d
            .observe(&json!({"type": "alert", "kind": "n1"}), Instant::now())
            .is_empty());
    }

    #[test]
    fn alerts_name_a_non_local_environment() {
        let mut d = Detector::default();
        let a = d.observe(&json!({"type": "job", "site": "shop", "name": "J", "status": "failed", "environment": "Prod"}), Instant::now());
        assert_eq!(
            (a[0]["environment"].as_str(), a[0]["title"].as_str()),
            (Some("production"), Some("Job failed · shop [production]"))
        );
        let a = d.observe(
            &json!({"type": "job", "site": "shop", "name": "K", "status": "failed"}),
            Instant::now(),
        );
        assert_eq!(a[0]["title"], "Job failed · shop");
    }
}
