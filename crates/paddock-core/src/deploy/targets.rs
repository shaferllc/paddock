//! Deploy targets, stored in the project's committable `paddock.toml`:
//!
//! ```toml
//! [deploy]
//! pre = "composer test"          # optional; only run by `preflight --run-pre`
//!
//! [[deploy.targets]]
//! name = "production"
//! provider = "dply-edge"
//! remote = "my-site"             # the platform's site id or slug
//! branch = "main"                # optional
//! host = "https://dply.io"       # optional; https only (loopback http for tests)
//! ```
//!
//! The file is committed, so nothing secret may be in it: there is no token
//! field and unknown keys are rejected rather than ignored.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{CoreError, Result};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeploySpec {
    /// A command to run before deploying (tests, a build). Never run implicitly:
    /// a repo you just cloned must not execute code because you asked for a plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<Target>,
}

impl DeploySpec {
    pub fn is_empty(&self) -> bool {
        self.pre.is_none() && self.targets.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub name: String,
    /// `dply` or `dply-edge` (see [`super::PROVIDERS`]).
    pub provider: String,
    /// The platform's id or slug for the remote site.
    pub remote: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Platform origin, for self-hosted dply. Default: the provider's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

fn word(s: &str, max: usize, extra: &str) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
        && s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
}

/// A platform origin: `https://host[:port]`, or plain `http` only for loopback
/// (local fakes and self-hosted dev). No credentials, path or query: this is
/// where the bearer token is sent, so it must be unambiguous.
pub fn valid_host(h: &str) -> bool {
    let (https, rest) = match h.strip_prefix("https://") {
        Some(r) => (true, r),
        None => match h.strip_prefix("http://") {
            Some(r) => (false, r),
            None => return false,
        },
    };
    let rest = rest.trim_end_matches('/');
    if rest.is_empty()
        || rest.len() > 253
        || !rest
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c))
    {
        return false;
    }
    let host = if let Some(v6) = rest.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        rest.split(':').next().unwrap_or("")
    };
    let loopback = matches!(host, "localhost" | "127.0.0.1" | "::1");
    !host.is_empty() && (https || loopback)
}

impl Target {
    /// Check every field a hostile `paddock.toml` could abuse: the remote id is
    /// spliced into a URL path, the branch into a git ref, the host receives a token.
    pub fn validate(&self) -> std::result::Result<(), String> {
        if !word(&self.name, 40, "._-") {
            return Err(format!(
                "target name `{}`: use letters, digits, `.`, `_` and `-` (max 40)",
                super::clean_text(&self.name, 40)
            ));
        }
        if !super::PROVIDERS.iter().any(|(id, _)| *id == self.provider) {
            let known: Vec<_> = super::PROVIDERS.iter().map(|(i, _)| *i).collect();
            return Err(format!(
                "unknown provider `{}` (known: {})",
                super::clean_text(&self.provider, 40),
                known.join(", ")
            ));
        }
        if !word(&self.remote, 120, "._-") || self.remote.contains("..") {
            return Err("remote site id: use letters, digits, `.`, `_` and `-` only".into());
        }
        if let Some(b) = &self.branch {
            let ok = word(b, 120, "._-/") && !b.contains("..") && !b.ends_with('/');
            if !ok {
                return Err(format!(
                    "branch `{}` isn't a plain git branch name",
                    super::clean_text(b, 60)
                ));
            }
        }
        if let Some(h) = &self.host {
            if !valid_host(h) {
                return Err("host must be an https:// origin (http:// only for localhost), with no credentials or path".into());
            }
        }
        Ok(())
    }

    /// The host with no trailing slash, when one is set.
    pub fn host_origin(&self) -> Option<String> {
        self.host
            .as_ref()
            .map(|h| h.trim_end_matches('/').to_string())
    }
}

/// Load a project's deploy section (empty when the file or section is absent).
pub fn load(dir: &Path) -> Result<DeploySpec> {
    let Some((path, _)) = crate::spec::locate(dir) else {
        return Ok(DeploySpec::default());
    };
    let text = std::fs::read_to_string(&path).map_err(|e| CoreError::io(&path, e))?;
    let spec = crate::spec::SiteSpec::from_toml(&text)
        .map_err(|e| CoreError::Message(format!("{}: {e}", path.display())))?;
    let deploy = spec.deploy.unwrap_or_default();
    for t in &deploy.targets {
        t.validate()
            .map_err(|e| CoreError::Message(format!("{}: {e}", path.display())))?;
    }
    Ok(deploy)
}

fn file_for(dir: &Path) -> PathBuf {
    crate::spec::locate(dir)
        .map(|(p, _)| p)
        .unwrap_or_else(|| dir.join(crate::spec::FILE_NAME))
}

fn edit(dir: &Path, f: impl FnOnce(&mut toml_edit::DocumentMut) -> Result<()>) -> Result<()> {
    let path = file_for(dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(CoreError::io(&path, e)),
    };
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|e| CoreError::Message(format!("{}: {e}", path.display())))?;
    f(&mut doc)?;
    // Mode 0644 is right for a committed project file; atomic_write makes it
    // 0600, so keep the file's existing mode when it had one.
    let before = std::fs::metadata(&path).ok();
    crate::config::atomic_write(&path, doc.to_string().as_bytes())?;
    #[cfg(unix)]
    if let Some(m) = before {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(
            &path,
            std::fs::Permissions::from_mode(m.permissions().mode() & 0o777),
        );
    }
    #[cfg(not(unix))]
    let _ = before;
    Ok(())
}

/// Add a target. The name must be new.
pub fn add(dir: &Path, t: &Target) -> Result<()> {
    t.validate().map_err(CoreError::Message)?;
    if load(dir)?.targets.iter().any(|x| x.name == t.name) {
        return Err(CoreError::Message(format!(
            "there is already a target named `{}`",
            t.name
        )));
    }
    edit(dir, |doc| {
        if !doc.contains_key("deploy") {
            let mut tbl = toml_edit::Table::new();
            tbl.set_implicit(true);
            doc["deploy"] = toml_edit::Item::Table(tbl);
        }
        let deploy = doc["deploy"]
            .as_table_mut()
            .ok_or_else(|| CoreError::Message("`deploy` in paddock.toml isn't a table".into()))?;
        if !deploy.contains_key("targets") {
            deploy["targets"] = toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new());
        }
        let arr = deploy["targets"].as_array_of_tables_mut().ok_or_else(|| {
            CoreError::Message("`deploy.targets` isn't an array of tables".into())
        })?;
        let mut row = toml_edit::Table::new();
        row["name"] = toml_edit::value(&t.name);
        row["provider"] = toml_edit::value(&t.provider);
        row["remote"] = toml_edit::value(&t.remote);
        if let Some(b) = &t.branch {
            row["branch"] = toml_edit::value(b);
        }
        if let Some(h) = &t.host {
            row["host"] = toml_edit::value(h);
        }
        arr.push(row);
        Ok(())
    })
}

/// Remove a target by name. Returns whether one existed.
pub fn remove(dir: &Path, name: &str) -> Result<bool> {
    if !load(dir)?.targets.iter().any(|x| x.name == name) {
        return Ok(false);
    }
    edit(dir, |doc| {
        let deploy = doc["deploy"].as_table_mut();
        if let Some(arr) = deploy.and_then(|d| d["targets"].as_array_of_tables_mut()) {
            let keep: Vec<usize> = (0..arr.len())
                .filter(|i| arr.get(*i).and_then(|t| t["name"].as_str()) == Some(name))
                .collect();
            for i in keep.into_iter().rev() {
                arr.remove(i);
            }
        }
        // Drop the section when nothing is left of it.
        let empty = doc["deploy"].as_table().is_some_and(|d| {
            d.get("targets")
                .and_then(|t| t.as_array_of_tables())
                .is_none_or(|a| a.is_empty())
                && !d.contains_key("pre")
        });
        if empty {
            doc.remove("deploy");
        } else if let Some(d) = doc["deploy"].as_table_mut() {
            if d.get("targets")
                .and_then(|t| t.as_array_of_tables())
                .is_some_and(|a| a.is_empty())
            {
                d.remove("targets");
            }
        }
        Ok(())
    })?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("paddock-targets-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn t(name: &str) -> Target {
        Target {
            name: name.into(),
            provider: "dply-edge".into(),
            remote: "my-site".into(),
            branch: Some("main".into()),
            host: None,
        }
    }

    #[test]
    fn hosts_must_be_https_or_loopback() {
        assert!(valid_host("https://dply.io"));
        assert!(valid_host("https://dply.example.com:8443/"));
        assert!(valid_host("http://127.0.0.1:8080"));
        assert!(valid_host("http://localhost"));
        assert!(!valid_host("http://dply.io"));
        assert!(!valid_host("http://example.com:80"));
        assert!(!valid_host("https://user:pw@dply.io"));
        assert!(!valid_host("https://dply.io/path"));
        assert!(!valid_host("ftp://dply.io"));
        assert!(!valid_host("dply.io"));
        assert!(!valid_host("https://"));
    }

    #[test]
    fn hostile_fields_are_rejected() {
        let mut x = t("prod");
        assert!(x.validate().is_ok());
        x.remote = "../../admin".into();
        assert!(x.validate().is_err());
        x.remote = "a/b".into();
        assert!(x.validate().is_err());
        x.remote = "ok".into();
        x.branch = Some("--upload-pack=evil".into());
        assert!(x.validate().is_err());
        x.branch = Some("feature/x".into());
        assert!(x.validate().is_ok());
        x.provider = "forge".into();
        assert!(x.validate().is_err());
        assert!(t("bad name").validate().is_err());
    }

    #[test]
    fn add_and_remove_keep_the_rest_of_the_file() {
        let d = tmp("edit");
        std::fs::write(d.join("paddock.toml"), "# mine\nphp = \"8.3\"\n").unwrap();
        add(&d, &t("production")).unwrap();
        add(&d, &t("staging")).unwrap();
        assert!(add(&d, &t("staging")).is_err());
        let text = std::fs::read_to_string(d.join("paddock.toml")).unwrap();
        assert!(text.contains("# mine") && text.contains("php = \"8.3\""));
        let spec = load(&d).unwrap();
        assert_eq!(spec.targets.len(), 2);
        assert_eq!(spec.targets[0], t("production"));
        assert!(remove(&d, "production").unwrap());
        assert!(!remove(&d, "production").unwrap());
        assert!(remove(&d, "staging").unwrap());
        let text = std::fs::read_to_string(d.join("paddock.toml")).unwrap();
        assert!(!text.contains("deploy"), "{text}");
        assert!(text.contains("# mine"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_token_field_is_refused() {
        let d = tmp("token");
        std::fs::write(
            d.join("paddock.toml"),
            "[[deploy.targets]]\nname=\"p\"\nprovider=\"dply\"\nremote=\"x\"\ntoken=\"abc\"\n",
        )
        .unwrap();
        assert!(load(&d).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
