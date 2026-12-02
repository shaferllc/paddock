//! `paddock history` — the daemon's recorded health events and an uptime summary.
//!
//! Reads `~/.paddock/state/events.jsonl` straight from disk, so it works with the
//! daemon down — which is exactly when you want to know why.

use anyhow::{Context, Result};
use paddock_core::events;

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn stamp(ts: u64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(ts as i64, 0)
        .single()
        .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| ts.to_string())
}

pub fn run(
    home: Option<&str>,
    since: Option<String>,
    site: Option<String>,
    json: bool,
) -> Result<()> {
    let window = match since.as_deref() {
        Some(s) => events::parse_duration(s)
            .with_context(|| format!("bad --since `{s}` (try 90m, 24h, 7d)"))?,
        None => 86_400,
    };
    let path = events::events_path(home)?;
    let all = events::read_all(&path);
    let t = now();
    let week = events::uptime(&all, t, 7 * 86_400);
    let shown = events::filter(
        all,
        Some(t.saturating_sub(window)),
        site.as_deref().map(|s| s.to_lowercase()).as_deref(),
    );

    if json {
        let mut up = serde_json::to_value(&week)?;
        up["summary"] = week.summary("7d").into();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "uptime": up, "events": shown }))?
        );
        return Ok(());
    }

    println!("{}\n", week.summary("7d"));
    if shown.is_empty() {
        println!(
            "No events in the last {}.",
            since.as_deref().unwrap_or("24h")
        );
        return Ok(());
    }
    for e in &shown {
        let site = e
            .site
            .as_deref()
            .map(|s| format!(" [{s}]"))
            .unwrap_or_default();
        println!("{}  {:<20}{} {}", stamp(e.ts), e.kind, site, e.msg);
    }
    Ok(())
}
