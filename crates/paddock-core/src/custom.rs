//! User-defined services: `[[services.custom]]` in `~/.paddock/config.toml`.
//!
//! The built-in [`catalog`](crate::catalog) is a static table, so it cannot be
//! extended by config. This is the first piece of a plugin API: a declarative
//! description of a service (name, versions, port, how to start it, how to tell
//! it is up, which `.env` keys an app needs) that is parsed and validated here.
//!
//! Status: the daemon does not supervise custom services yet. Today they are
//! validated, listed (`paddock services custom`) and usable as `paddock wire`
//! targets.
//!
//! ```toml
//! [[services.custom]]
//! name = "mailpit"
//! versions = ["1.21"]
//! port = 8025
//! start = ["mailpit", "--listen", "127.0.0.1:{port}", "--db-file", "{data}/mailpit.db"]
//! health = "http:/livez"
//! [services.custom.env]
//! MAILPIT_URL = "http://{host}:{port}"
//! ```

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::catalog;

/// The `[services]` table of the config file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServicesSection {
    pub custom: Vec<CustomService>,
}

impl ServicesSection {
    pub fn is_empty(&self) -> bool {
        self.custom.is_empty()
    }
}

/// `paddock wire` target names; a custom service with one could never be wired.
const RESERVED: &[&str] = &[
    "all", "mail", "s3", "redis", "cache", "search", "database", "db",
];

/// How a custom service is health-checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomHealth {
    /// The port accepts a TCP connection.
    Tcp,
    /// `GET <path>` on the port answers 2xx.
    Http(String),
}

/// One user-defined service.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomService {
    /// Lowercase `[a-z0-9-]`; must not collide with a built-in engine or alias.
    pub name: String,
    /// Known versions, newest first. Informational (at least one required).
    pub versions: Vec<String>,
    /// Default port.
    pub port: u16,
    /// Start command as an argv list. Tokens: `{port}`, `{data}`, `{version}`.
    pub start: Vec<String>,
    /// `"tcp"` (default) or `"http:/path"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health: Option<String>,
    /// `.env` keys an app needs, as `KEY = "template"`. Tokens: `{host}`, `{port}`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

impl CustomService {
    pub fn health_check(&self) -> Result<CustomHealth, String> {
        match self.health.as_deref().map(str::trim) {
            None | Some("") | Some("tcp") => Ok(CustomHealth::Tcp),
            Some(h) => match h.strip_prefix("http:") {
                Some(p) if p.starts_with('/') && !p.contains(char::is_whitespace) => {
                    Ok(CustomHealth::Http(p.to_string()))
                }
                _ => Err(format!(
                    "health `{h}` must be \"tcp\" or \"http:/path\" (e.g. \"http:/livez\")"
                )),
            },
        }
    }

    /// Everything wrong with this definition (empty = valid).
    pub fn validate(&self) -> Vec<String> {
        let mut errs = Vec::new();
        let n = &self.name;
        if n.is_empty() {
            errs.push("name is required".to_string());
        } else {
            let ok = n
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                && !n.starts_with('-')
                && !n.ends_with('-');
            if !ok {
                errs.push(format!(
                    "name `{n}` must be lowercase letters, digits and `-`"
                ));
            }
            if RESERVED.contains(&n.as_str()) {
                errs.push(format!(
                    "name `{n}` is reserved (it is a `paddock wire` target)"
                ));
            }
            if catalog::find(n).is_some() {
                errs.push(format!("name `{n}` is already a built-in service"));
            }
        }
        let who = |m: String| {
            if n.is_empty() {
                m
            } else {
                format!("{n}: {m}")
            }
        };
        if self.versions.is_empty() || self.versions.iter().any(|v| v.trim().is_empty()) {
            errs.push(who("versions needs at least one non-empty version".into()));
        }
        if self.port == 0 {
            errs.push(who("port must be 1-65535".into()));
        }
        if self.start.is_empty() || self.start[0].trim().is_empty() {
            errs.push(who(
                "start must be a non-empty command, e.g. [\"mybin\", \"--port\", \"{port}\"]"
                    .into(),
            ));
        }
        if let Err(e) = self.health_check() {
            errs.push(who(e));
        }
        for k in self.env.keys() {
            let ok = !k.is_empty()
                && !k.starts_with(|c: char| c.is_ascii_digit())
                && k.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
            if !ok {
                errs.push(who(format!(
                    "env key `{k}` must be UPPER_SNAKE_CASE (letters, digits, `_`)"
                )));
            }
        }
        errs
    }

    /// `.env` values for an instance on `port`.
    pub fn env_vars(&self, port: u16) -> BTreeMap<String, String> {
        self.env
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    v.replace("{host}", "127.0.0.1")
                        .replace("{port}", &port.to_string()),
                )
            })
            .collect()
    }

    /// Start argv with tokens substituted.
    pub fn start_args(&self, data: &str, port: u16, version: &str) -> Vec<String> {
        self.start
            .iter()
            .map(|a| {
                a.replace("{port}", &port.to_string())
                    .replace("{data}", data)
                    .replace("{version}", version)
            })
            .collect()
    }
}

/// Validate a whole list: each definition plus duplicate names.
pub fn validate_all(list: &[CustomService]) -> Vec<String> {
    let mut errs: Vec<String> = list.iter().flat_map(|s| s.validate()).collect();
    let mut seen = std::collections::BTreeSet::new();
    for s in list {
        if !s.name.is_empty() && !seen.insert(&s.name) {
            errs.push(format!("duplicate custom service name `{}`", s.name));
        }
    }
    errs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LocalConfig;

    fn good() -> CustomService {
        CustomService {
            name: "mailpit".into(),
            versions: vec!["1.21".into()],
            port: 8025,
            start: vec![
                "mailpit".into(),
                "--listen".into(),
                "127.0.0.1:{port}".into(),
            ],
            health: Some("http:/livez".into()),
            env: BTreeMap::from([("MAILPIT_URL".into(), "http://{host}:{port}".into())]),
        }
    }

    #[test]
    fn valid_definition_passes_and_substitutes() {
        let s = good();
        assert!(s.validate().is_empty(), "{:?}", s.validate());
        assert_eq!(
            s.health_check().unwrap(),
            CustomHealth::Http("/livez".into())
        );
        assert_eq!(s.env_vars(9000)["MAILPIT_URL"], "http://127.0.0.1:9000");
        assert_eq!(s.start_args("/d", 9000, "1.21")[2], "127.0.0.1:9000");
    }

    #[test]
    fn rejects_bad_fields() {
        let mut s = good();
        s.name = "Bad Name".into();
        s.versions.clear();
        s.port = 0;
        s.start.clear();
        s.health = Some("ping".into());
        s.env.insert("lower".into(), "x".into());
        let errs = s.validate().join("\n");
        for needle in [
            "name `Bad Name`",
            "versions",
            "port",
            "start",
            "health",
            "env key `lower`",
        ] {
            assert!(errs.contains(needle), "missing {needle} in {errs}");
        }
    }

    #[test]
    fn builtin_names_and_aliases_collide() {
        for n in ["redis", "pg", "postgres"] {
            let mut s = good();
            s.name = n.into();
            assert!(s.validate().iter().any(|e| e.contains("built-in")), "{n}");
        }
    }

    #[test]
    fn wire_target_names_are_reserved() {
        for n in ["all", "mail", "s3", "cache", "search", "database", "db"] {
            let mut s = good();
            s.name = n.into();
            assert!(s.validate().iter().any(|e| e.contains("reserved")), "{n}");
        }
    }

    #[test]
    fn duplicates_are_reported() {
        let errs = validate_all(&[good(), good()]);
        assert!(errs.iter().any(|e| e.contains("duplicate")));
    }

    #[test]
    fn health_defaults_to_tcp() {
        let mut s = good();
        s.health = None;
        assert_eq!(s.health_check().unwrap(), CustomHealth::Tcp);
        s.health = Some("http:nopath".into());
        assert!(s.health_check().is_err());
    }

    #[test]
    fn parses_from_config_toml_and_round_trips() {
        let raw = r#"
[[services.custom]]
name = "mailpit"
versions = ["1.21", "1.20"]
port = 8025
start = ["mailpit", "--listen", "127.0.0.1:{port}"]
health = "http:/livez"
[services.custom.env]
MAILPIT_URL = "http://{host}:{port}"

[[services.custom]]
name = "litellm"
versions = ["0.5"]
port = 11434
start = ["litellm", "serve"]
"#;
        let cfg: LocalConfig = toml::from_str(raw).unwrap();
        assert_eq!(cfg.services.custom.len(), 2);
        assert!(validate_all(&cfg.services.custom).is_empty());
        let out = toml::to_string_pretty(&cfg).unwrap();
        let back: LocalConfig = toml::from_str(&out).unwrap();
        assert_eq!(back.services, cfg.services);
    }

    /// Every ```toml block in docs/site-types.md must parse and validate, so the
    /// copy-paste examples cannot rot.
    #[test]
    fn docs_examples_are_valid() {
        let md = include_str!("../../../docs/site-types.md");
        let mut blocks = Vec::new();
        let mut cur: Option<String> = None;
        for line in md.lines() {
            match (&mut cur, line.trim_end()) {
                (None, "```toml") => cur = Some(String::new()),
                (Some(_), "```") => blocks.push(cur.take().unwrap()),
                (Some(b), l) => {
                    b.push_str(l);
                    b.push('\n');
                }
                _ => {}
            }
        }
        assert!(blocks.len() >= 5, "found {} toml blocks", blocks.len());
        let (mut adapters, mut customs) = (0, 0);
        for b in blocks {
            let cfg: LocalConfig = toml::from_str(&b).unwrap_or_else(|e| panic!("{e}\n{b}"));
            for (name, a) in &cfg.adapters {
                a.validate(name).unwrap();
                assert!(!a.detect.files.is_empty() || !a.detect.any.is_empty());
                adapters += 1;
            }
            assert!(validate_all(&cfg.services.custom).is_empty());
            customs += cfg.services.custom.len();
        }
        assert_eq!((adapters, customs), (4, 1));
    }
}
