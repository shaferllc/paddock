//! Local feature flags: per site, optionally per git branch.
//!
//! Stored in `~/.paddock/flags.json` (never in the project, never in its `.env`)
//! and injected by the proxy as `PADDOCK_FLAG_<NAME>` FastCGI params, so PHP sees
//! them in `getenv()` / `$_SERVER` on the very next request. A flag is a boolean
//! (injected as `true`/`false`, which Laravel's `env()` casts) or a string. A
//! branch-scoped flag overrides the site-wide flag of the same name while that
//! branch is checked out.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Result;

pub const PREFIX: &str = "PADDOCK_FLAG_";
const MAX_VALUE: usize = 1024;
const MAX_FLAGS: usize = 500;

/// site -> scope (`""` = every branch, else a branch name) -> NAME -> bool|string.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Flags(pub BTreeMap<String, BTreeMap<String, BTreeMap<String, Value>>>);

pub fn path(override_home: Option<&str>) -> Result<PathBuf> {
    Ok(crate::paths::paddock_dir(override_home)?.join("flags.json"))
}

/// `new-checkout` / `New Checkout` -> `NEW_CHECKOUT`. Letters, digits, `_`, `-`, space only.
pub fn normalize_name(raw: &str) -> std::result::Result<String, String> {
    let n: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c == '-' || c == ' ' {
                '_'
            } else {
                c.to_ascii_uppercase()
            }
        })
        .collect();
    let n = n.strip_prefix(PREFIX).unwrap_or(&n).to_string();
    let ok = !n.is_empty()
        && n.len() <= 64
        && !n.starts_with(|c: char| c.is_ascii_digit())
        && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if ok {
        Ok(n)
    } else {
        Err(format!(
            "invalid flag name `{raw}` (letters, digits, `_`; max 64; no leading digit)"
        ))
    }
}

/// `on|off|true|false` -> bool, anything else a string.
pub fn parse_value(raw: &str) -> std::result::Result<Value, String> {
    if raw.len() > MAX_VALUE || raw.contains('\0') || raw.contains('\n') {
        return Err("value too long, or contains a newline/NUL".into());
    }
    Ok(match raw.to_ascii_lowercase().as_str() {
        "on" | "true" => Value::Bool(true),
        "off" | "false" => Value::Bool(false),
        _ => Value::String(raw.to_string()),
    })
}

/// The env value a flag is injected with.
pub fn render(v: &Value) -> String {
    match v {
        Value::Bool(b) => b.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

impl Flags {
    pub fn load(p: &Path) -> Flags {
        std::fs::read(p)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, p: &Path) -> Result<()> {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        crate::config::atomic_write(
            p,
            serde_json::to_string_pretty(self)
                .unwrap_or_default()
                .as_bytes(),
        )
    }

    /// Set (`Some`) or remove (`None`) a flag. Returns whether anything changed.
    pub fn apply(
        &mut self,
        site: &str,
        branch: Option<&str>,
        name: &str,
        value: Option<Value>,
    ) -> std::result::Result<bool, String> {
        let (site, scope) = (site.to_lowercase(), branch.unwrap_or("").to_string());
        if scope.len() > 200 || site.is_empty() || site.len() > 200 {
            return Err("bad site or branch".into());
        }
        match value {
            Some(v) => {
                if !matches!(v, Value::Bool(_) | Value::String(_)) {
                    return Err("a flag is a boolean or a string".into());
                }
                let total: usize = self
                    .0
                    .values()
                    .flat_map(|s| s.values())
                    .map(|m| m.len())
                    .sum();
                let cur = self.0.entry(site).or_default().entry(scope).or_default();
                if !cur.contains_key(name) && total >= MAX_FLAGS {
                    return Err(format!("too many flags (max {MAX_FLAGS})"));
                }
                Ok(cur.insert(name.to_string(), v.clone()).as_ref() != Some(&v))
            }
            None => {
                let Some(scopes) = self.0.get_mut(&site) else {
                    return Ok(false);
                };
                let removed = scopes
                    .get_mut(&scope)
                    .map(|m| m.remove(name).is_some())
                    .unwrap_or(false);
                scopes.retain(|_, m| !m.is_empty());
                if scopes.is_empty() {
                    self.0.remove(&site);
                }
                Ok(removed)
            }
        }
    }

    /// The effective flags for a site on a branch: site-wide, then branch overrides.
    pub fn effective(&self, site: &str, branch: Option<&str>) -> BTreeMap<String, Value> {
        let mut out = BTreeMap::new();
        if let Some(scopes) = self.0.get(&site.to_lowercase()) {
            for scope in ["", branch.unwrap_or("\0")] {
                if let Some(m) = scopes.get(scope) {
                    out.extend(m.iter().map(|(k, v)| (k.clone(), v.clone())));
                }
            }
        }
        out
    }

    /// `PADDOCK_FLAG_<NAME>` -> value pairs, ready to hand to FastCGI.
    pub fn env(&self, site: &str, branch: Option<&str>) -> Vec<(String, String)> {
        self.effective(site, branch)
            .iter()
            .map(|(k, v)| (format!("{PREFIX}{k}"), render(v)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_normalise_and_reject() {
        assert_eq!(normalize_name("new-checkout").unwrap(), "NEW_CHECKOUT");
        assert_eq!(normalize_name("PADDOCK_FLAG_x").unwrap(), "X");
        for bad in ["", "1a", "a.b", "a=b", "a\nb", &"x".repeat(65)] {
            assert!(normalize_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn values_parse() {
        assert_eq!(parse_value("ON").unwrap(), Value::Bool(true));
        assert_eq!(parse_value("false").unwrap(), Value::Bool(false));
        assert_eq!(parse_value("beta").unwrap(), Value::String("beta".into()));
        assert!(parse_value("a\nb").is_err());
    }

    #[test]
    fn branch_overrides_site_and_unset_cleans_up() {
        let mut f = Flags::default();
        f.apply("Shop", None, "A", Some(Value::Bool(false)))
            .unwrap();
        f.apply("shop", None, "B", Some("x".into())).unwrap();
        assert!(f
            .apply("shop", Some("feat/a"), "A", Some(Value::Bool(true)))
            .unwrap());
        assert!(!f.apply("shop", None, "B", Some("x".into())).unwrap());
        let on = f.env("shop", Some("feat/a"));
        assert_eq!(
            on,
            vec![
                ("PADDOCK_FLAG_A".into(), "true".into()),
                ("PADDOCK_FLAG_B".into(), "x".into())
            ]
        );
        assert_eq!(f.env("shop", Some("main"))[0].1, "false");
        assert_eq!(f.env("shop", None)[0].1, "false");
        assert!(f.env("other", None).is_empty());
        assert!(f.apply("shop", Some("feat/a"), "A", None).unwrap());
        assert!(!f.apply("shop", Some("feat/a"), "A", None).unwrap());
        f.apply("shop", None, "A", None).unwrap();
        f.apply("shop", None, "B", None).unwrap();
        assert!(f.0.is_empty());
    }

    #[test]
    fn roundtrips_on_disk() {
        let p = std::env::temp_dir().join(format!("paddock-flags-{}.json", std::process::id()));
        let mut f = Flags::default();
        f.apply("s", Some("b"), "N", Some(Value::Bool(true)))
            .unwrap();
        f.save(&p).unwrap();
        assert_eq!(Flags::load(&p), f);
        let _ = std::fs::remove_file(&p);
        assert_eq!(Flags::load(&p), Flags::default());
    }
}
