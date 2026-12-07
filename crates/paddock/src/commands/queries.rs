//! `paddock queries findings` — N+1 and slow queries among the daemon's recent
//! query events.
//!
//! No new daemon verb: the dumps receiver already keeps the last 1000 payloads
//! in a ring that `/dumps/stream` replays, and the pure detector in
//! `paddock_core::querydetect` is deterministic, so the CLI re-runs it over that
//! backfill. The daemon stays untouched and holds no extra state; the cost is that
//! findings cover only what is still in the ring.

use std::collections::HashSet;

use anyhow::Result;
use paddock_core::querydetect::{shape, Finding, QueryDetector};
use serde_json::Value;

/// Findings for `events` (oldest first), optionally for one site. Package-emitted
/// `n1` events are included unless the detector already found the same shape.
pub fn analyze(
    events: &[Value],
    th: paddock_core::querydetect::Thresholds,
    site: Option<&str>,
) -> Vec<Finding> {
    let mut d = QueryDetector::new(th);
    let mut out: Vec<Finding> = events
        .iter()
        .filter(|e| site.is_none_or(|s| e["site"].as_str() == Some(s)))
        .flat_map(|e| d.observe_event(e))
        .filter(|f| matches!(f, Finding::SlowQuery { .. }))
        .collect();
    let mut n1 = d.n1_now();
    let seen: HashSet<(String, String)> = n1
        .iter()
        .filter_map(|f| match f {
            Finding::N1 { site, shape, .. } => Some((site.clone(), shape.clone())),
            _ => None,
        })
        .collect();
    for e in events.iter().filter(|e| e["type"] == "n1") {
        let s = e["site"].as_str().unwrap_or("").to_string();
        let sh = shape(e["sql"].as_str().unwrap_or(""));
        if site.is_some_and(|w| w != s) || sh.is_empty() || seen.contains(&(s.clone(), sh.clone()))
        {
            continue;
        }
        let count = e["count"].as_u64().unwrap_or(0).min(u32::MAX as u64) as u32;
        n1.push(Finding::N1 {
            site: s,
            request: String::new(),
            shape: sh,
            count,
            total_ms: 0.0,
        });
    }
    n1.append(&mut out);
    n1
}

pub fn findings(home: Option<&str>, site: Option<String>, json: bool) -> Result<()> {
    let th = paddock_core::paths::local_config(home)
        .ok()
        .and_then(|p| paddock_core::config::LocalConfig::load(&p).ok())
        .map(|c| c.detector.thresholds())
        .unwrap_or_default();
    let site = site.map(|s| s.to_lowercase());
    let found = analyze(&super::mcp::fetch_dumps()?, th, site.as_deref());
    if json {
        println!("{}", serde_json::to_string_pretty(&found)?);
        return Ok(());
    }
    if found.is_empty() {
        println!(
            "No findings (N+1 at {}+ repeats per request, slow at {} ms+) in the recent query events.",
            th.n1_min_repeats, th.slow_query_ms
        );
    }
    for f in found {
        match f {
            Finding::N1 {
                site,
                request,
                shape,
                count,
                total_ms,
            } => {
                let req = if request.is_empty() {
                    String::new()
                } else {
                    format!(" request {request}")
                };
                println!("N+1   {site}{req}  {count}x  {total_ms:.1} ms  {shape}");
            }
            Finding::SlowQuery {
                site,
                request,
                shape,
                ms,
            } => {
                let req = if request.is_empty() {
                    String::new()
                } else {
                    format!(" request {request}")
                };
                println!("SLOW  {site}{req}  {ms:.1} ms  {shape}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use paddock_core::querydetect::Thresholds;
    use serde_json::json;

    fn q(site: &str, req: &str, i: u32, ms: f64) -> Value {
        json!({"type": "query", "site": site, "request": req, "sql": format!("select * from t where id = {i}"), "time_ms": ms})
    }

    #[test]
    fn findings_cover_n1_slow_and_package_events_without_duplicates() {
        let mut ev: Vec<Value> = (0..12).map(|i| q("a", "r1", i, 1.0)).collect();
        ev.push(q("a", "r2", 1, 250.0));
        ev.push(q("b", "r3", 1, 250.0));
        // Same N+1 as the detector's, and a different one only the package saw.
        ev.push(
            json!({"type": "n1", "site": "a", "sql": "select * from t where id = 9", "count": 12}),
        );
        ev.push(json!({"type": "n1", "site": "a", "sql": "select * from other", "count": 20}));
        ev.push(json!({"type": "alert", "kind": "n1"}));
        let all = analyze(&ev, Thresholds::default(), None);
        assert_eq!(
            all.iter()
                .filter(|f| matches!(f, Finding::N1 { .. }))
                .count(),
            2
        );
        assert_eq!(
            all.iter()
                .filter(|f| matches!(f, Finding::SlowQuery { .. }))
                .count(),
            2
        );
        let a = analyze(&ev, Thresholds::default(), Some("a"));
        assert_eq!(a.len(), 3);
        assert!(analyze(&[], Thresholds::default(), None).is_empty());
    }
}
