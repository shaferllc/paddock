//! Shared plumbing for the debug tools that can probe a real staging or production site
//! (page-speed audit, webhook replay): which URL a site's environment link names, the
//! refusals every remote target gets, a small rate window and the audit line.
//!
//! The URL always comes from the daemon's own config (`paddock links`) or is typed by the
//! caller; the page never gets to claim "this is the site's staging link". Connecting is
//! done by the callers through [`crate::apiclient::checked_addr`] (resolve once, public
//! addresses only, connect to exactly that address).

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use paddock_core::ingest::{normalize_env, valid_remote_env};
use paddock_core::target::Target;
use serde_json::{json, Value};

/// A remote target after every refusal that needs no network.
#[derive(Debug)]
pub struct Resolved {
    /// `staging`, `production` or a custom name; never `local`.
    pub env: String,
    pub t: Target,
    /// The registry site the link belongs to, if any.
    pub site: Option<String>,
    /// The URL came from the site's own link (not typed).
    #[allow(dead_code)] // only the tests read it
    pub from_link: bool,
}

fn site_links(site: &str) -> Option<paddock_core::organize::SiteLinks> {
    let p = paddock_core::paths::local_config(None).ok()?;
    paddock_core::config::LocalConfig::load(&p)
        .ok()?
        .site_links
        .get(site)
        .cloned()
}

/// The origin of each site's staging and production link (never the path or query), for pages.
pub fn links_overview() -> Value {
    let Some(cfg) = paddock_core::paths::local_config(None)
        .ok()
        .and_then(|p| paddock_core::config::LocalConfig::load(&p).ok())
    else {
        return json!({});
    };
    let mut out = serde_json::Map::new();
    for (site, l) in &cfg.site_links {
        let mut m = serde_json::Map::new();
        for env in ["staging", "production"] {
            if let Some(t) = l
                .url(env)
                .and_then(|u| Target::parse(u).ok())
                .filter(|t| !t.is_local())
            {
                m.insert(env.into(), json!(t.origin()));
            }
        }
        if !m.is_empty() {
            out.insert(site.clone(), Value::Object(m));
        }
    }
    Value::Object(out)
}

/// Pick the target: `url` (typed) with a named environment, or `site`'s `env` link.
/// Local addresses are refused here; the caller handles `local` before getting this far.
pub fn resolve(site: &str, env: &str, url: Option<&str>) -> Result<Resolved, String> {
    let env = normalize_env(env);
    if !valid_remote_env(&env) {
        return Err(
            "name the environment: staging, production or a short custom name (not local)".into(),
        );
    }
    let site = site.trim().to_lowercase();
    let (t, from_link) = match url.map(str::trim).filter(|u| !u.is_empty()) {
        Some(u) => (Target::parse(u)?, false),
        None => {
            if site.is_empty() {
                return Err("name a site, or give a URL".into());
            }
            if env != "staging" && env != "production" {
                return Err(format!("only the staging and production links are stored per site; give a URL for `{env}`"));
            }
            let link = site_links(&site).and_then(|l| l.url(&env).map(str::to_string)).ok_or_else(|| {
                format!("`{site}` has no {env} link. Set one: paddock links set {site} {env} https://...")
            })?;
            (Target::parse(&link)?, true)
        }
    };
    if t.is_local() {
        return Err(format!(
            "{} is a local address; use the local mode (the default) for sites this machine serves",
            t.origin()
        ));
    }
    Ok(Resolved {
        env,
        t,
        site: (!site.is_empty()).then_some(site),
        from_link,
    })
}

/// At most `max` hits in any `within` window.
pub struct Window(Mutex<VecDeque<Instant>>);

impl Window {
    pub const fn new() -> Window {
        Window(Mutex::new(VecDeque::new()))
    }

    pub fn allow(&self, max: usize, within: Duration) -> bool {
        let now = Instant::now();
        let mut h = self.0.lock().unwrap_or_else(|e| e.into_inner());
        while h.front().is_some_and(|t| now.duration_since(*t) >= within) {
            h.pop_front();
        }
        if h.len() >= max {
            return false;
        }
        h.push_back(now);
        true
    }
}

/// One line for the daemon log: what was sent where, never a header value, query string or body.
pub fn audit_line(kind: &str, env: &str, origin: &str, detail: &str) -> String {
    format!("remote {kind} env={env} target={origin} {detail}")
}

pub fn audit(kind: &str, env: &str, origin: &str, detail: &str) {
    tracing::info!(target: "paddock::audit", "{}", audit_line(kind, env, origin, detail));
}

/// Cut every `?query` out of free text (asset URLs in findings can carry signed tokens).
pub fn strip_queries(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut skipping = false;
    for c in s.chars() {
        if c == '?' {
            skipping = true;
        } else if skipping && (c.is_whitespace() || c == ',' || c == ')' || c == '"' || c == '\'') {
            skipping = false;
        }
        if !skipping {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_urls_need_a_remote_environment_and_must_not_be_local() {
        let r = resolve("", "prod", Some("https://Staging.Example.com/a?x=1")).unwrap();
        assert_eq!(
            (r.env.as_str(), r.t.host.as_str(), r.from_link),
            ("production", "staging.example.com", false)
        );
        assert_eq!(r.t.origin(), "https://staging.example.com");
        assert!(resolve("", "local", Some("https://x.example.com")).is_err());
        assert!(resolve("", "", Some("https://x.example.com")).is_err());
        assert!(
            resolve("", "staging", Some("https://u:p@x.example.com")).is_err(),
            "credentials in the URL"
        );
        assert!(resolve("", "staging", Some("ftp://x.example.com")).is_err());
        for local in [
            "http://127.0.0.1:8080/",
            "http://demo.test/",
            "http://localhost/",
        ] {
            assert!(
                resolve("", "staging", Some(local))
                    .unwrap_err()
                    .contains("local"),
                "{local}"
            );
        }
        assert!(
            resolve("", "staging", None).is_err(),
            "neither a site nor a URL"
        );
        assert!(resolve("nosuchsite", "qa", None)
            .unwrap_err()
            .contains("give a URL"));
    }

    #[test]
    fn window_caps_hits() {
        let w = Window::new();
        assert!([(); 3].iter().all(|_| w.allow(3, Duration::from_secs(60))));
        assert!(!w.allow(3, Duration::from_secs(60)));
        assert!(
            w.allow(3, Duration::ZERO),
            "old hits fall out of the window"
        );
    }

    #[test]
    fn queries_and_secrets_stay_out_of_text_and_audit_lines() {
        assert_eq!(
            strip_queries("Add defer: /a.js?sig=SECRET&x=1, /b.js (was /c.css?t=1)"),
            "Add defer: /a.js, /b.js (was /c.css)"
        );
        let l = audit_line(
            "replay",
            "production",
            "https://shop.example.com",
            "capture=7 status=200",
        );
        assert!(l.contains("production") && l.contains("shop.example.com") && !l.contains('?'));
    }
}
