//! Projects, groups and per-site links.
//!
//! A site belongs to at most one **project** (a client or product) and at most
//! one **group** (a folder: "internal tools", "archive"). They are independent:
//! a group can sit inside a project (the app nests it) or stand alone as a
//! collection across projects. Both are just names, normalised like tags, and
//! both exist only while a site uses them: there is no separate list to dangle.
//!
//! Links are where a site lives beyond this Mac: production, staging, repo, CI…
//! Every URL is validated here, once, and again wherever it is read back.

use serde::{Deserialize, Serialize};

pub const MAX_NAME: usize = 40;
pub const MAX_URL: usize = 2048;
pub const MAX_TEXT: usize = 2000;
pub const MAX_OWNER: usize = 120;
pub const MAX_LABEL: usize = 40;
pub const MAX_CUSTOM: usize = 20;

/// Project / group name: lowercase, hyphenated, at most [`MAX_NAME`] chars.
pub fn normalize_name(raw: &str) -> Option<String> {
    let n = crate::config::normalize_tags([raw]).into_iter().next()?;
    (n.chars().count() <= MAX_NAME).then_some(n)
}

/// Accept only `http(s)://host[...]`: no other scheme, no whitespace/control
/// characters, no `user:pass@` (it hides the real host), bounded length.
pub fn validate_url(raw: &str) -> Result<String, String> {
    let u = raw.trim();
    if u.len() > MAX_URL {
        return Err(format!("URL is longer than {MAX_URL} characters"));
    }
    if u.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("URL must not contain spaces or control characters".into());
    }
    let lower = u.to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &u[8..]
    } else if lower.starts_with("http://") {
        &u[7..]
    } else {
        return Err("URL must start with http:// or https://".into());
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.starts_with(':') {
        return Err("URL has no host".into());
    }
    if authority.contains('@') {
        return Err("URL must not contain credentials (user@host)".into());
    }
    Ok(u.to_string())
}

fn text(raw: &str, max: usize, what: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.chars().count() > max {
        return Err(format!("{what} is longer than {max} characters"));
    }
    if t.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return Err(format!("{what} contains control characters"));
    }
    Ok(t.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomLink {
    pub label: String,
    pub url: String,
}

macro_rules! links {
    ($($f:ident),*) => {
        #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct SiteLinks {
            $(#[serde(skip_serializing_if = "Option::is_none")] pub $f: Option<String>,)*
            #[serde(skip_serializing_if = "Option::is_none")]
            pub owner: Option<String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            pub notes: Option<String>,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            pub custom: Vec<CustomLink>,
        }
        /// URL-valued keys, in display order.
        pub const URL_KEYS: &[&str] = &[$(stringify!($f)),*];
        impl SiteLinks {
            fn url_slot(&mut self, key: &str) -> Option<&mut Option<String>> {
                match key { $(stringify!($f) => Some(&mut self.$f),)* _ => None }
            }
            /// Current value of a URL key.
            pub fn url(&self, key: &str) -> Option<&str> {
                match key { $(stringify!($f) => self.$f.as_deref(),)* _ => None }
            }
        }
    };
}
links!(production, staging, preview, repo, ci, monitoring, issues, hosting, health);

/// Friendly aliases accepted on the CLI.
pub fn canonical_key(k: &str) -> String {
    let k = k.trim().to_lowercase();
    match k.as_str() {
        "prod" | "live" => "production",
        "stage" => "staging",
        "dev" | "development" => "preview",
        "git" | "github" | "repository" => "repo",
        "dashboard" | "monitor" | "uptime" => "monitoring",
        "issue" | "tracker" => "issues",
        "host" | "provider" => "hosting",
        "healthcheck" | "health-check" => "health",
        "client" => "owner",
        "note" => "notes",
        other => other,
    }
    .to_string()
}

impl SiteLinks {
    pub fn is_empty(&self) -> bool {
        *self == SiteLinks::default()
    }

    /// Set one key (URL keys validated; `owner`/`notes` are plain text). An
    /// empty value clears it.
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), String> {
        let key = canonical_key(key);
        let value = value.trim();
        if key == "owner" || key == "notes" {
            let (max, what) = if key == "owner" {
                (MAX_OWNER, "owner")
            } else {
                (MAX_TEXT, "notes")
            };
            let v = text(value, max, what)?;
            let v = (!v.is_empty()).then_some(v);
            if key == "owner" {
                self.owner = v
            } else {
                self.notes = v
            }
            return Ok(());
        }
        let Some(slot) = self.url_slot(&key) else {
            return Err(format!(
                "unknown link `{key}` (one of: {}, owner, notes)",
                URL_KEYS.join(", ")
            ));
        };
        *slot = if value.is_empty() {
            None
        } else {
            Some(validate_url(value).map_err(|e| format!("{key}: {e}"))?)
        };
        Ok(())
    }

    /// Add or replace a custom labelled link.
    pub fn add_custom(&mut self, label: &str, url: &str) -> Result<(), String> {
        let label = text(label, MAX_LABEL, "label")?;
        if label.is_empty() || label.contains('\n') {
            return Err("a custom link needs a one-line label".into());
        }
        let url = validate_url(url).map_err(|e| format!("{label}: {e}"))?;
        match self
            .custom
            .iter_mut()
            .find(|c| c.label.eq_ignore_ascii_case(&label))
        {
            Some(c) => c.url = url,
            None => {
                if self.custom.len() >= MAX_CUSTOM {
                    return Err(format!("at most {MAX_CUSTOM} custom links per site"));
                }
                self.custom.push(CustomLink { label, url });
            }
        }
        Ok(())
    }

    /// Remove a key, or a custom link by label. Returns whether anything went.
    pub fn unset(&mut self, key: &str) -> bool {
        let before = self.clone();
        let canon = canonical_key(key);
        if canon == "owner" {
            self.owner = None
        } else if canon == "notes" {
            self.notes = None
        } else if let Some(slot) = self.url_slot(&canon) {
            *slot = None
        }
        self.custom
            .retain(|c| !c.label.eq_ignore_ascii_case(key.trim()));
        *self != before
    }

    /// Validate a whole set (an untrusted request).
    pub fn validated(&self) -> Result<SiteLinks, String> {
        let mut out = SiteLinks::default();
        for k in URL_KEYS {
            if let Some(v) = self.url(k) {
                out.set(k, v)?;
            }
        }
        out.set("owner", self.owner.as_deref().unwrap_or(""))?;
        out.set("notes", self.notes.as_deref().unwrap_or(""))?;
        for c in &self.custom {
            out.add_custom(&c.label, &c.url)?;
        }
        Ok(out)
    }

    /// Like [`validated`](Self::validated) but drops what fails instead of
    /// erroring: for *reading* a config someone may have edited by hand.
    pub fn sanitized(&self) -> SiteLinks {
        let mut out = SiteLinks::default();
        for k in URL_KEYS {
            if let Some(v) = self.url(k) {
                let _ = out.set(k, v);
            }
        }
        let _ = out.set("owner", self.owner.as_deref().unwrap_or(""));
        let _ = out.set("notes", self.notes.as_deref().unwrap_or(""));
        for c in &self.custom {
            let _ = out.add_custom(&c.label, &c.url);
        }
        out
    }

    /// Every URL with a label: known keys first, then custom links.
    pub fn urls(&self) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = URL_KEYS
            .iter()
            .filter_map(|k| self.url(k).map(|u| (k.to_string(), u.to_string())))
            .collect();
        v.extend(self.custom.iter().map(|c| (c.label.clone(), c.url.clone())));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_normalise_and_cap() {
        assert_eq!(normalize_name("Acme  Corp"), Some("acme-corp".into()));
        assert_eq!(normalize_name("  "), None);
        assert_eq!(normalize_name(&"x".repeat(41)), None);
    }

    #[test]
    fn urls_are_http_only() {
        assert!(validate_url("https://example.com/a?b=1").is_ok());
        assert!(validate_url(" HTTP://example.com ").is_ok());
        for bad in [
            "javascript:alert(1)",
            "data:text/html,hi",
            "ftp://x.com",
            "file:///etc/passwd",
            "https://",
            "https://user:pw@evil.com",
            "https://good.com@evil.com",
            "https://a b.com",
            "//example.com",
            "example.com",
            "https://x.com/\u{7}",
        ] {
            assert!(validate_url(bad).is_err(), "{bad}");
        }
        assert!(validate_url(&format!("https://x.com/{}", "a".repeat(MAX_URL))).is_err());
    }

    #[test]
    fn set_unset_and_aliases() {
        let mut l = SiteLinks::default();
        l.set("prod", "https://example.com").unwrap();
        l.set("Stage", "https://stg.example.com").unwrap();
        l.set("owner", "Acme Ltd").unwrap();
        assert_eq!(l.production.as_deref(), Some("https://example.com"));
        assert!(l.set("nope", "https://x.com").is_err());
        assert!(l.set("repo", "javascript:1").is_err());
        l.add_custom("Figma", "https://figma.com/x").unwrap();
        l.add_custom("figma", "https://figma.com/y").unwrap();
        assert_eq!(l.custom.len(), 1);
        assert!(l.unset("figma") && l.unset("live") && !l.unset("live"));
        l.set("staging", "").unwrap();
        l.set("owner", "").unwrap();
        assert!(l.is_empty());
    }

    #[test]
    fn untrusted_sets_are_checked_or_cleaned() {
        let bad = SiteLinks {
            repo: Some("javascript:alert(1)".into()),
            production: Some("https://ok.com".into()),
            ..Default::default()
        };
        assert!(bad.validated().is_err());
        let clean = bad.sanitized();
        assert_eq!(clean.repo, None);
        assert_eq!(clean.production.as_deref(), Some("https://ok.com"));
        let many = SiteLinks {
            custom: (0..30)
                .map(|i| CustomLink {
                    label: format!("l{i}"),
                    url: "https://x.com".into(),
                })
                .collect(),
            ..Default::default()
        };
        assert!(many.validated().is_err());
        assert_eq!(many.sanitized().custom.len(), MAX_CUSTOM);
    }
}
